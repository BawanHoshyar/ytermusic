use log::info;
use ytpapi2::YoutubeMusicVideoRef;

use crate::{consts::CACHE_DIR, run_service, structures::performance, DATABASE};

/// Loads the local downloaded-music database into memory so it can be searched
/// and played offline.
pub fn spawn_local_musics_task() {
    run_service(async move {
        info!("Database getter task on");
        let guard = performance::guard("Local musics");
        if let Some(videos) = DATABASE.read() {
            DATABASE.clone_from(&videos);
        } else {
            let mut videos: Vec<YoutubeMusicVideoRef> = Vec::new();
            for files in std::fs::read_dir(CACHE_DIR.join("downloads")).unwrap() {
                let path = files.unwrap().path();
                if path.as_os_str().to_string_lossy().ends_with(".json") {
                    let video =
                        serde_json::from_str(std::fs::read_to_string(path).unwrap().as_str())
                            .unwrap();
                    videos.push(video);
                }
            }
            DATABASE.clone_from(&videos);
            DATABASE.write();
        }
        drop(guard);
    });
}
