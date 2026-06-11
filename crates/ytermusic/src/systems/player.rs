use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use common_structs::MusicDownloadStatus;
use flume::{unbounded, Receiver, Sender};
use log::error;
use player::{PlayError, Player, PlayerOptions};

use ytpapi2::{YoutubeMusicInstance, YoutubeMusicVideoRef};

use crate::{
    consts::{CACHE_DIR, CONFIG},
    errors::{handle_error, handle_error_option},
    structures::{media::Media, sound_action::SoundAction},
    systems::DOWNLOAD_MANAGER,
    term::{list_selector::ListSelector, ManagerMessage, Screens},
    DATABASE,
};

/// True while a song is loaded in the player. Lives here (rather than on the
/// removed playlist screen) so other systems can cheaply check playback state.
pub static PLAYER_RUNNING: AtomicBool = AtomicBool::new(false);

pub struct PlayerState {
    pub goto: Screens,
    pub list: Vec<YoutubeMusicVideoRef>,
    pub current: usize,
    pub rtcurrent: Option<YoutubeMusicVideoRef>,
    pub music_status: HashMap<String, MusicDownloadStatus>,
    pub list_selector: ListSelector,
    pub controls: Media,
    pub sink: Player,
    pub updater: Sender<ManagerMessage>,
    pub soundaction_sender: Sender<SoundAction>,
    pub soundaction_receiver: Receiver<SoundAction>,
    pub stream_error_receiver: Receiver<PlayError>,
    last_download_list: Vec<String>,
    /// Smoothed equalizer bar heights in `[0.0, 1.0]`, driven by `update_equalizer`.
    pub eq_bars: Vec<f32>,
    /// Reference instant used to animate the equalizer independently of frame rate.
    eq_start: std::time::Instant,
    /// Shared YouTube Music client used to fetch autoplay/radio songs.
    pub radio_api: Option<Arc<YoutubeMusicInstance>>,
    /// When true, the queue is auto-extended with similar songs as it nears its end.
    pub radio_enabled: bool,
    /// Guard so only one radio fetch is in flight at a time.
    radio_fetching: Arc<AtomicBool>,
}

impl PlayerState {
    fn new(
        soundaction_sender: Sender<SoundAction>,
        soundaction_receiver: Receiver<SoundAction>,
        updater: Sender<ManagerMessage>,
    ) -> Self {
        let (stream_error_sender, stream_error_receiver) = unbounded::<PlayError>();
        let sink = handle_error_option(
            &updater,
            "player creation error",
            Player::new(
                stream_error_sender,
                PlayerOptions::new(CONFIG.player.initial_volume),
            ),
        )
        .unwrap();
        Self {
            controls: Media::new(updater.clone(), soundaction_sender.clone()),
            soundaction_receiver,
            list_selector: ListSelector::default(),
            music_status: HashMap::new(),
            updater,
            stream_error_receiver,
            soundaction_sender,
            sink,
            goto: Screens::Search,
            list: Vec::new(),
            current: 0,
            rtcurrent: None,
            last_download_list: Vec::new(),
            eq_bars: Vec::new(),
            eq_start: std::time::Instant::now(),
            radio_api: None,
            radio_enabled: false,
            radio_fetching: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Advance the equalizer animation toward new targets and return the current
    /// smoothed bar heights. When `playing` is false the bars decay to a flat
    /// resting line. `count` is the number of bars to render.
    pub fn update_equalizer(&mut self, count: usize, playing: bool) -> &[f32] {
        if self.eq_bars.len() != count {
            self.eq_bars.resize(count, 0.0);
        }
        let t = self.eq_start.elapsed().as_secs_f32();
        for (i, bar) in self.eq_bars.iter_mut().enumerate() {
            let target = if playing {
                let fi = i as f32;
                // Layer a few sines at different rates so neighbouring bars move
                // out of phase and the whole row looks organic rather than uniform.
                let a = (t * 3.0 + fi * 0.7).sin();
                let b = (t * 5.3 + fi * 1.3).sin();
                let c = (t * 8.1 + fi * 0.45).sin();
                (0.5 + 0.25 * a + 0.15 * b + 0.1 * c).clamp(0.06, 1.0)
            } else {
                0.04
            };
            // Smooth toward the target for fluid motion.
            *bar += (target - *bar) * 0.35;
        }
        &self.eq_bars
    }

    pub fn current(&self) -> Option<&YoutubeMusicVideoRef> {
        self.relative_current(0)
    }

    pub fn relative_current(&self, n: isize) -> Option<&YoutubeMusicVideoRef> {
        self.list.get(self.current.saturating_add_signed(n))
    }

    pub fn set_relative_current(&mut self, n: isize) {
        self.current = self.current.saturating_add_signed(n);
    }

    pub fn is_current_download_failed(&self) -> bool {
        self.current()
            .as_ref()
            .map(|x| {
                self.music_status.get(&x.video_id) == Some(&MusicDownloadStatus::DownloadFailed)
            })
            .unwrap_or(false)
    }

    pub fn is_current_downloaded(&self) -> bool {
        self.current()
            .as_ref()
            .map(|x| self.music_status.get(&x.video_id) == Some(&MusicDownloadStatus::Downloaded))
            .unwrap_or(false)
    }

    pub fn update(&mut self) {
        PLAYER_RUNNING.store(self.current().is_some(), Ordering::SeqCst);
        self.maybe_extend_radio();
        self.update_controls();
        self.handle_stream_errors();
        if self.current > self.list.len() {
            self.current = self.list.len();
        }
        while let Ok(e) = self.soundaction_receiver.try_recv() {
            e.apply_sound_action(self);
        }
        if self.is_current_download_failed() {
            SoundAction::Next(1).apply_sound_action(self);
        }
        if self.sink.is_finished() {
            if self.is_current_downloaded() && self.rtcurrent.as_ref() == self.current() {
                self.set_relative_current(1);
            }
            self.handle_stream_errors();
            self.update_controls();
            // If the current song is finished, we play the next one but if the next one has failed to download, we skip it
            // TODO(optimize this)
            while self
                .current()
                .map(|x| {
                    self.music_status.get(&x.video_id) == Some(&MusicDownloadStatus::DownloadFailed)
                })
                .unwrap_or(false)
            {
                self.set_relative_current(1);
            }

            if self.is_current_downloaded() {
                if let Some(video) = self.current().cloned() {
                    let k = CACHE_DIR.join(format!("downloads/{}.mp4", &video.video_id));
                    if let Err(e) = self.sink.play(k.as_path()) {
                        if matches!(e, PlayError::DecoderError(_)) {
                            // Cleaning the file

                            DATABASE.remove_video(&video);
                            handle_error(
                                &self.updater,
                                "invalid cleaning MP4",
                                std::fs::remove_file(k),
                            );
                            handle_error(
                                &self.updater,
                                "invalid cleaning JSON",
                                std::fs::remove_file(
                                    CACHE_DIR.join(format!("downloads/{}.json", &video.video_id)),
                                ),
                            );
                            self.current = 0;
                            DATABASE.write();
                        } else {
                            self.updater
                                .send(ManagerMessage::PassTo(
                                    Screens::DeviceLost,
                                    Box::new(ManagerMessage::Error(
                                        format!("{e:?}"),
                                        Box::new(None),
                                    )),
                                ))
                                .unwrap();
                        }
                    }
                }
            }
        } else {
            self.rtcurrent = self.current().cloned();
        }
        let to_download = self
            .list
            .iter()
            .skip(self.current)
            .chain(self.list.iter().take(self.current).rev())
            .filter(|x| {
                self.music_status.get(&x.video_id) == Some(&MusicDownloadStatus::NotDownloaded)
            })
            .take(12)
            .cloned()
            .collect::<VecDeque<_>>();
        let new_ids: Vec<String> = to_download.iter().map(|v| v.video_id.clone()).collect();
        if new_ids != self.last_download_list {
            self.last_download_list = new_ids;
            DOWNLOAD_MANAGER.set_download_list(to_download);
        }
    }

    /// When autoplay is on and the queue is running low, fetch more similar
    /// songs (YouTube Music radio) seeded from the current track and append
    /// them. Re-seeding from the current song each time keeps autoplay endless
    /// without tracking continuation state. Retries a few times, then gives up.
    fn maybe_extend_radio(&self) {
        if !self.radio_enabled {
            return;
        }
        let Some(api) = self.radio_api.clone() else {
            return;
        };
        if self.list.len().saturating_sub(self.current) > 3 {
            return;
        }
        if self.radio_fetching.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(seed) = self.current().map(|v| v.video_id.clone()) else {
            self.radio_fetching.store(false, Ordering::SeqCst);
            return;
        };
        let sender = self.soundaction_sender.clone();
        let fetching = self.radio_fetching.clone();
        tokio::task::spawn(async move {
            let mut songs = None;
            for _ in 0..3 {
                match api.get_radio(&seed, 0).await {
                    Ok(v) if !v.is_empty() => {
                        songs = Some(v);
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => error!("radio fetch error: {e:?}"),
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            if let Some(v) = songs {
                let _ = sender.send(SoundAction::AddRadioContinuation(v));
            }
            fetching.store(false, Ordering::SeqCst);
        });
    }

    fn handle_stream_errors(&self) {
        while let Ok(e) = self.stream_error_receiver.try_recv() {
            error!("Stream error: {:?}", e);
            handle_error(&self.updater, "audio device stream error", Err(e));
        }
    }
    fn update_controls(&mut self) {
        let current = self.current().cloned();
        let result = self
            .controls
            .update(current, &self.sink)
            .map_err(|x| format!("{x:?}"));
        handle_error::<String>(&self.updater, "Can't update finished media control", result);
    }
}

pub fn player_system(updater: Sender<ManagerMessage>) -> (Sender<SoundAction>, PlayerState) {
    let (tx, rx) = flume::unbounded::<SoundAction>();
    (tx.clone(), PlayerState::new(tx, rx, updater))
}
