use std::sync::{Arc, RwLock};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use flume::Sender;
use log::error;
use ratatui::{
    layout::{Alignment, Rect},
    style::Style,
    widgets::{Block, BorderType, Borders, Paragraph},
    Frame,
};
use tokio::task::JoinHandle;
use ytpapi2::{SearchResults, YoutubeMusicInstance, YoutubeMusicVideoRef};

use crate::{
    consts::CONFIG,
    run_service,
    structures::sound_action::{download_manager_handler, SoundAction},
    systems::DOWNLOAD_MANAGER,
    utils::{invert, to_bidi_string},
    ShutdownSignal, DATABASE,
};

use super::{
    item_list::{ListItem, ListItemAction},
    split_y_start, EventResponse, ManagerMessage, Screen, Screens,
};

pub struct Search {
    pub text: String,
    pub goto: Screens,
    pub list: Arc<RwLock<ListItem<Status>>>,
    pub search_handle: Option<JoinHandle<()>>,
    pub api: Option<Arc<YoutubeMusicInstance>>,
    pub action_sender: Sender<SoundAction>,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Local(YoutubeMusicVideoRef),
    Unknown(YoutubeMusicVideoRef),
}
impl ListItemAction for Status {
    fn render_style(&self, _: &str, selected: bool) -> Style {
        let k = match self {
            Self::Local(_) => CONFIG.player.text_next_style,
            Self::Unknown(_) => CONFIG.player.text_downloading_style,
        };
        if selected {
            invert(k)
        } else {
            k
        }
    }
}

/// Ranking weight for a search result: lower sorts higher. Prefers official
/// catalog audio over plain user uploads, and demotes live takes, covers,
/// remixes and similar — without dropping any of them from the results.
fn ranking_penalty(video: &YoutubeMusicVideoRef) -> u8 {
    let hay = format!("{} {}", video.title, video.author).to_lowercase();
    // Whole-word match so "live" doesn't fire on "alive"/"believe".
    let words: Vec<&str> = hay
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    const DEMOTE_WORDS: &[&str] = &[
        "live",
        "cover",
        "covered",
        "remix",
        "karaoke",
        "tribute",
        "fanmade",
        "concert",
        "acoustic",
        "instrumental",
        "mashup",
        "medley",
        "reaction",
        "slowed",
        "reverb",
        "nightcore",
        "8d",
    ];
    const DEMOTE_PHRASES: &[&str] = &["sped up", "live at", "live in", "in concert"];
    let demoted = DEMOTE_WORDS.iter().any(|w| words.contains(w))
        || DEMOTE_PHRASES.iter().any(|p| hay.contains(p));

    // Official YouTube Music catalog entries credit the artist with " • "
    // separators and/or carry an album; user uploads usually have neither.
    let official = video.author.contains('•') || !video.album.trim().is_empty();

    let mut penalty: u8 = if official { 0 } else { 1 };
    if demoted {
        penalty += 2;
    }
    penalty
}

impl Screen for Search {
    fn on_mouse_press(
        &mut self,
        mouse_event: crossterm::event::MouseEvent,
        frame_data: &Rect,
    ) -> EventResponse {
        let splitted = split_y_start(*frame_data, 3);
        if let Some(e) = self
            .list
            .write()
            .unwrap()
            .on_mouse_press(mouse_event, &splitted[1])
        {
            self.execute_status(e, mouse_event.modifiers)
        } else {
            EventResponse::None
        }
    }

    fn on_key_press(&mut self, key: KeyEvent, _: &Rect) -> EventResponse {
        if KeyCode::Esc == key.code {
            return ManagerMessage::ChangeState(self.goto).event();
        }
        if let Some(e) = self.list.write().unwrap().on_key_press(key) {
            return self.execute_status(e.clone(), key.modifiers);
        }
        let textbefore = self.text.trim().to_owned();
        match key.code {
            KeyCode::Delete | KeyCode::Backspace => {
                self.text.pop();
            }
            KeyCode::Char(a) => {
                self.text.push(a);
            }
            _ => {}
        }
        if textbefore == self.text.trim() {
            return EventResponse::None;
        }

        if let Some(handle) = self.search_handle.take() {
            handle.abort();
        }

        let text = self.text.to_lowercase();

        let local = DATABASE
            .read()
            .unwrap()
            .iter()
            .filter(|x| {
                x.title.to_lowercase().contains(&text) || x.author.to_lowercase().contains(&text)
            })
            .cloned()
            .map(|video| {
                (
                    format!(" {} ", to_bidi_string(&video.to_string())),
                    Status::Local(video),
                )
            })
            .take(100)
            .collect::<Vec<_>>();
        self.list.write().unwrap().update_contents(local.clone());

        if let Some(api) = self.api.clone() {
            let text = self.text.clone();
            let items = self.list.clone();
            self.search_handle = Some(run_service(async move {
                // Sleep to prevent spamming the api
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                let mut item = Vec::new();
                match api
                    .search(&text.replace('\\', "\\\\").replace('\"', "\\\""), 0)
                    .await
                {
                    Ok(SearchResults { videos: e, .. }) => {
                        let mut ranked: Vec<(u8, (String, Status))> = Vec::new();
                        for video in e.into_iter() {
                            let id = video.video_id.clone();
                            let penalty = ranking_penalty(&video);
                            let display = format!(" {} ", to_bidi_string(&video.to_string()));
                            let status =
                                if DATABASE.read().unwrap().iter().any(|x| x.video_id == id) {
                                    Status::Local(video)
                                } else {
                                    Status::Unknown(video)
                                };
                            ranked.push((penalty, (display, status)));
                        }
                        // Stable sort keeps YouTube's order within each tier, so
                        // official audio rises above covers/live while they stay
                        // in the results.
                        ranked.sort_by_key(|(penalty, _)| *penalty);
                        item.extend(ranked.into_iter().map(|(_, entry)| entry));
                    }
                    Err(e) => {
                        error!("{e:?}");
                    }
                }
                let mut local = local;
                local.append(&mut item);
                items.write().unwrap().update_contents(local);
            }));
        }

        EventResponse::None
    }

    fn render(&mut self, frame: &mut Frame) {
        let splitted = split_y_start(frame.size(), 3);
        frame.render_widget(
            Paragraph::new(self.text.clone())
                .style(CONFIG.player.text_searching_style)
                .alignment(Alignment::Center)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .style(CONFIG.player.text_next_style)
                        .title(" Search ")
                        .border_type(BorderType::Plain),
                ),
            splitted[0],
        );
        //  Select the playlist to play
        let items = self.list.read().unwrap();
        frame.render_widget(&*items, splitted[1]);
    }

    fn handle_global_message(&mut self, _: super::ManagerMessage) -> EventResponse {
        EventResponse::None
    }

    fn close(&mut self, _: Screens) -> EventResponse {
        EventResponse::None
    }

    fn open(&mut self) -> EventResponse {
        EventResponse::None
    }
}
impl Search {
    pub async fn new(
        action_sender: Sender<SoundAction>,
        api: Option<Arc<YoutubeMusicInstance>>,
    ) -> Self {
        Self {
            text: String::new(),
            list: Arc::new(RwLock::new(ListItem::new(
                "Select a song to play".to_string(),
            ))),
            goto: Screens::MusicPlayer,
            search_handle: None,
            api,
            action_sender,
        }
    }

    pub fn execute_status(&self, e: Status, modifiers: KeyModifiers) -> EventResponse {
        let (Status::Local(e) | Status::Unknown(e)) = e;
        DOWNLOAD_MANAGER.start_task_unary(
            download_manager_handler(self.action_sender.clone()),
            e.clone(),
            ShutdownSignal,
        );
        if modifiers.contains(KeyModifiers::CONTROL) {
            // Ctrl: append to the currently-playing queue, keep the radio going.
            self.action_sender
                .send(SoundAction::AddVideoUnary(e))
                .unwrap();
            EventResponse::None
        } else {
            // Plain: clear the queue, play this song, start a fresh radio.
            self.action_sender
                .send(SoundAction::StartRadio(e))
                .unwrap();
            ManagerMessage::PlayerFrom(Screens::Search).event()
        }
    }
}
