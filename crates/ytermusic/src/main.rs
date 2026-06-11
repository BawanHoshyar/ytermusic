use consts::{CACHE_DIR, CONFIG, INTRODUCTION};
use flume::{Receiver, Sender};
use log::{error, info};
use once_cell::sync::Lazy;
use structures::performance::STARTUP_TIME;
use term::{Manager, ManagerMessage, Screens};
use tokio::select;
use ytpapi2::{HeaderMap, HeaderValue, YoutubeMusicInstance};

use std::{
    future::Future,
    panic,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, RwLock},
};
use systems::{logger::init, player::player_system};

use crate::{
    consts::HEADER_TUTORIAL,
    structures::{media::run_window_handler, sound_action::download_manager_handler},
    systems::{logger::get_log_file_path, DOWNLOAD_MANAGER},
    utils::get_project_dirs,
};

mod config;
mod consts;
mod database;
mod errors;
mod shutdown;
mod structures;
mod systems;
mod term;
mod utils;
pub use shutdown::{is_shutdown_sent, shutdown, ShutdownSignal};
mod tasks;

pub use database::DATABASE;

use mimalloc::MiMalloc;

// Changes the allocator to improve performance especially on Windows
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn run_service<T>(future: T) -> tokio::task::JoinHandle<()>
where
    T: Future + Send + 'static,
{
    tokio::task::spawn(async move {
        select! {
            _ = future => {},
            _ = ShutdownSignal => {},
        }
    })
}

static COOKIES: Lazy<RwLock<Option<String>>> = Lazy::new(|| RwLock::new(None));

pub fn try_get_cookies() -> Option<String> {
    let cookies = COOKIES.read().unwrap();
    cookies.clone()
}

fn main() {
    // Check if the first param is --files
    if let Some(arg) = std::env::args().nth(1) {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{}", INTRODUCTION);
                return;
            }
            "--files" => {
                println!("# Location of ytermusic files");
                println!(" - Logs: {}", get_log_file_path().display());
                println!(" - Headers: {}", get_header_file().unwrap().1.display());
                println!(" - Cache: {}", CACHE_DIR.display());
                return;
            }
            "--fix-db" => {
                DATABASE.fix_db();
                DATABASE.write();
                println!("[INFO] Database fixed");
                return;
            }
            "--clear-cache" => {
                match std::fs::remove_dir_all(&*CACHE_DIR) {
                    Ok(_) => {
                        println!("[INFO] Cache cleared");
                    }
                    Err(e) => {
                        println!("[ERROR] Can't clear cache: {e}");
                    }
                }
                return;
            }
            "--with-auto-cookies" => {
                std::fs::write(get_log_file_path(), "# YTerMusic log file\n\n").unwrap();
                init().expect("Failed to initialize logger");
                let param = std::env::args().nth(2);
                if let Some(cookies) = cookies(param) {
                    let mut cookies_guard = COOKIES.write().unwrap();
                    info!("Cookies: {cookies}");
                    *cookies_guard = Some(cookies);
                    info!("Cookies loaded");
                } else {
                    error!("Can't load cookies");
                    error!("Maybe rookie didn't find any cookies or any browser");
                    error!("Please make sure you have cookies in your browser");
                    return;
                }
            }
            e => {
                println!("Unknown argument `{e}`");
                println!("Here are the available arguments:");
                println!(" - --files: Show the location of the ytermusic files");
                println!(" - --clear-cache: Erase all the files in cache");
                println!(" - --fix-db: Fix the database");
                return;
            }
        }
    } else {
        std::fs::write(get_log_file_path(), "# YTerMusic log file\n\n").unwrap();
        init().expect("Failed to initialize logger");
    }
    panic::set_hook(Box::new(|e| {
        println!("{e}");
        error!("{e}");
        shutdown();
    }));
    app_start();
}

fn cookies(specific_browser: Option<String>) -> Option<String> {
    let loaded = match specific_browser {
        Some(browser) => match browser.as_str() {
            "all" => rookie::load,
            "firefox" => rookie::firefox,
            "chrome" => rookie::chrome,
            "edge" => rookie::edge,
            "opera" => rookie::opera,
            "brave" => rookie::brave,
            "vivaldi" => rookie::vivaldi,
            "chromium" => rookie::chromium,
            #[cfg(target_os = "macos")]
            "safari" => rookie::safari,
            "arc" => rookie::arc,
            "librewolf" => rookie::librewolf,
            "opera-gx" | "opera_gx" => rookie::opera_gx,
            #[cfg(target_os = "windows")]
            "internet_explorer" | "internet-explorer" | "ie" => rookie::internet_explorer,
            #[cfg(target_os = "windows")]
            "octo_browser" | "octo-browser" => rookie::octo_browser,
            _ => {
                println!("Unknown browser `{browser}`");
                error!("Unknown browser `{browser}`");
                return None;
            }
        },
        None => rookie::load,
    }(Some(vec!["youtube.com".to_string()]))
    .unwrap();
    let mut cookies = Vec::new();
    let current_timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for cookie in loaded {
        if cookie.domain != ".youtube.com" && cookie.domain != "music.youtube.com" {
            continue;
        }
        if cookie
            .expires
            .map(|e| e < current_timestamp)
            .unwrap_or(false)
        {
            continue;
        }
        if cookies.iter().any(|(name, _)| name == &cookie.name) {
            continue;
        }
        cookies.push((cookie.name, cookie.value));
    }
    let cookies = cookies
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>();
    let cookies = cookies.join("; ");
    Some(cookies)
}

fn get_header_file() -> Result<(String, PathBuf), (std::io::Error, PathBuf)> {
    let fp = PathBuf::from_str("headers.txt").unwrap();
    if let Ok(e) = std::fs::read_to_string(&fp) {
        return Ok((e, fp));
    }
    let fp = get_project_dirs()
        .ok_or_else(|| {
            (
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Can't find project dir. This is a `directories` crate issue",
                ),
                Path::new("./").to_owned(),
            )
        })?
        .config_dir()
        .to_owned();
    if let Err(e) = std::fs::create_dir_all(&fp) {
        println!("Can't create app directory {e} in `{}`", fp.display());
    }
    let fp = fp.join("headers.txt");
    std::fs::read_to_string(&fp).map_or_else(|e| Err((e, fp.clone())), |e| Ok((e, fp.clone())))
}

async fn app_start_main(updater_r: Receiver<ManagerMessage>, updater_s: Sender<ManagerMessage>) {
    STARTUP_TIME.log("Init");

    std::fs::create_dir_all(CACHE_DIR.join("downloads")).unwrap();

    if CONFIG.global.downloader == crate::config::DownloaderConfig::Ytdlp {
        match std::process::Command::new("yt-dlp")
            .arg("--version")
            .output()
        {
            Ok(out) if out.status.success() => {
                info!(
                    "yt-dlp found: {}",
                    String::from_utf8_lossy(&out.stdout).trim()
                );
            }
            _ => {
                println!("yt-dlp not found in PATH");
                println!("get it at https://github.com/yt-dlp/yt-dlp or set downloader = \"rusty_ytdl\" in config");
                std::io::stdin().read_line(&mut String::new()).unwrap();
                return;
            }
        }
    }

    if try_get_cookies().is_none() {
        if let Err((error, filepath)) = get_header_file() {
            println!("Can't read or find `{}`", filepath.display());
            println!("Error: {error}");
            println!("{HEADER_TUTORIAL}");
            // prevent console window closing on windows, does nothing on linux
            std::io::stdin().read_line(&mut String::new()).unwrap();
            return;
        }
    }

    STARTUP_TIME.log("Startup");

    // Spawn the clean task
    tasks::clean::spawn_clean_task();

    STARTUP_TIME.log("Spawned clean task");
    // Spawn the player task
    let (sa, player) = player_system(updater_s.clone());
    // Spawn the downloader system
    DOWNLOAD_MANAGER.spawn_system(ShutdownSignal, download_manager_handler(sa.clone()));
    STARTUP_TIME.log("Spawned system task");
    // Spawn the database getter task
    tasks::local_musics::spawn_local_musics_task();

    // Build the shared YouTube Music client used for search and autoplay/radio.
    let api = build_api(&updater_s).await;
    STARTUP_TIME.log("Built API client");

    STARTUP_TIME.log("Running manager");
    let mut manager = Manager::new(sa, player, api).await;
    manager.run(&updater_r).unwrap();
}

fn cookies_expired_message() -> String {
    let (Ok((_, path)) | Err((_, path))) = get_header_file();
    format!(
        "The `{}` file is not configured correctly. \nThe cookies are expired or invalid.",
        path.display()
    )
}

/// Creates the shared YouTube Music client from auto-loaded cookies or the
/// `headers.txt` file. On invalid/expired credentials it surfaces the error on
/// the DeviceLost screen and quits; other errors leave the app running without
/// online search/radio.
async fn build_api(updater_s: &Sender<ManagerMessage>) -> Option<Arc<YoutubeMusicInstance>> {
    let result = if let Some(cookies) = try_get_cookies() {
        let mut headermap = HeaderMap::new();
        headermap.insert("cookie", HeaderValue::from_str(&cookies).unwrap());
        headermap.insert(
            "user-agent",
            HeaderValue::from_static("Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0"),
        );
        YoutubeMusicInstance::new(headermap, None).await
    } else {
        YoutubeMusicInstance::from_header_file(get_header_file().unwrap().1.as_path()).await
    };
    match result {
        Ok(api) => Some(Arc::new(api)),
        Err(e) => {
            match &e {
                ytpapi2::YoutubeMusicError::NoCookieAttribute
                | ytpapi2::YoutubeMusicError::NoSapsidInCookie
                | ytpapi2::YoutubeMusicError::InvalidCookie(_)
                | ytpapi2::YoutubeMusicError::NeedToLogin
                | ytpapi2::YoutubeMusicError::CantFindInnerTubeApiKey(_)
                | ytpapi2::YoutubeMusicError::CantFindInnerTubeClientVersion(_)
                | ytpapi2::YoutubeMusicError::CantFindVisitorData(_)
                | ytpapi2::YoutubeMusicError::IoError(_) => {
                    error!("{}", cookies_expired_message());
                    error!("{e:?}");
                    updater_s
                        .send(
                            ManagerMessage::Error(
                                cookies_expired_message(),
                                Box::new(Some(ManagerMessage::Quit)),
                            )
                            .pass_to(Screens::DeviceLost),
                        )
                        .unwrap();
                }
                e => error!("{e:?}"),
            }
            None
        }
    }
}

fn app_start() {
    let (updater_s, updater_r) = flume::unbounded::<ManagerMessage>();
    let updater_s_c = updater_s.clone();
    ctrlc::set_handler(move || {
        info!("CTRL-C received");
        shutdown()
    })
    .expect("Error setting Ctrl-C handler");
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("Failed to build runtime")
            .block_on(async move {
                select! {
                    _ = app_start_main(updater_r, updater_s) => {},
                    _ = ShutdownSignal => {},
                };
            });
        info!("Runtime closed");
    });
    run_window_handler(&updater_s_c);
}
