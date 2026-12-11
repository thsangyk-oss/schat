//! Telegram tab (feature "telegram", this device only): the app signs in to the user's own
//! Telegram account with MTProto (grammers) and talks to Telegram directly; the zl-sv server is
//! not involved. Telegram chats get their own folder ("Telegram") and use the same chat pane:
//! thread ids are "tg:<bot-API dialog id>", message ids "tg:<dialog>:<message id>".
//!
//! Each device has its own Telegram session (`telegram-session.json` in the config folder,
//! private) and needs the user's API id/hash from https://my.telegram.org.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use grammers_client::client::{LoginToken, PasswordToken};
use grammers_client::media::Media;
use grammers_client::message::Message as TgMessage;
use grammers_client::peer::Peer;
use grammers_client::sender::UpdatesConfiguration;
use grammers_client::session::types::{ChannelState, DcOption, PeerId, PeerInfo, PeerRef, UpdateState, UpdatesState};
use grammers_client::session::{Session, SessionData};
use grammers_client::update::Update;
use grammers_client::{tl, Client, SenderPool, SignInError};
use serde::{Deserialize, Serialize};
use slint::Image;
use zl_client_core::zl_proto::{MediaInfo, MediaKind, MediaState, Message, MessageBody, ThreadSummary};

use crate::{on_ui, util, App};

pub const PREFIX: &str = "tg:";
const PAGE: usize = 40;
const MAX_DIALOGS: usize = 300;

pub fn is_tg(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// The chat of a thread id: "tg:<dialog>" for both the chat and its forum topics
/// ("tg:<dialog>/<topic id>").
pub fn base_of(thread: &str) -> &str {
    thread.split_once('/').map_or(thread, |(b, _)| b)
}

/// The forum topic of a thread id, if it is one.
pub fn topic_of(thread: &str) -> Option<i32> {
    thread.split_once('/')?.1.parse().ok()
}

pub fn topic_thread(base: &str, topic: i32) -> String {
    format!("{base}/{topic}")
}

/// What a Telegram chat is: decides where it sits in the Telegram folder (spaces).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    User,
    Bot,
    Group,
    /// A group with topics.
    Forum,
    /// A broadcast channel.
    Channel,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Step {
    #[default]
    Off,
    /// Needs the API id/hash.
    Config,
    Connecting,
    Phone,
    /// Showing a QR code to scan with Telegram on a phone (Settings → Devices → Link Desktop Device).
    Qr,
    Code,
    Password(String),
    Ready,
    Error(String),
}

#[derive(Default)]
pub(crate) struct TgUi {
    pub step: Step,
    pub client: Option<Client>,
    pub session: Option<Arc<FileSession>>,
    /// The QR code being shown (Step::Qr).
    pub qr: Option<Image>,
    pub me_name: String,
    pub login: Option<Arc<LoginToken>>,
    pub password: Option<Arc<Mutex<Option<PasswordToken>>>>,
    /// Access references of the chats, by thread id.
    pub peers: HashMap<String, PeerRef>,
    pub threads: Vec<ThreadSummary>,
    pub photos_loading: std::collections::HashSet<String>,
    pub kinds: HashMap<String, Kind>,
    /// Forum topics by chat thread id (tg_spaces.rs); their summaries use topic thread ids.
    pub topics: HashMap<String, Vec<ThreadSummary>>,
    pub topics_loading: std::collections::HashSet<String>,
    /// The space shown in the Telegram folder ("home" or a chat thread id), collapsed sections.
    pub space: String,
    pub collapsed: std::collections::HashSet<String>,
}

#[derive(Serialize, Deserialize, Default, Clone)]
struct TgConfig {
    api_id: i32,
    api_hash: String,
}

fn config_path() -> std::path::PathBuf {
    zl_client_core::config_dir().join("telegram.json")
}
fn session_path() -> std::path::PathBuf {
    zl_client_core::config_dir().join("telegram-session.json")
}

fn load_config() -> Option<TgConfig> {
    let c: TgConfig = serde_json::from_str(&std::fs::read_to_string(config_path()).ok()?).ok()?;
    (c.api_id > 0 && !c.api_hash.is_empty()).then_some(c)
}

fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
    }
    #[cfg(not(unix))]
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

// -- session stored in a file ---------------------------------------------------------------------

#[derive(Serialize, Deserialize, Default)]
struct StoredSession {
    home_dc: i32,
    dc_options: Vec<DcOption>,
    peers: Vec<PeerInfo>,
    updates: UpdatesState,
}

/// The grammers session kept in memory and written to `telegram-session.json` on every change.
pub struct FileSession(Mutex<SessionData>);

#[derive(Debug)]
pub struct FileSessionError(String);
impl std::fmt::Display for FileSessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for FileSessionError {}

impl FileSession {
    fn load() -> Self {
        let mut data = SessionData::default();
        if let Some(s) = std::fs::read_to_string(session_path()).ok().and_then(|t| serde_json::from_str::<StoredSession>(&t).ok()) {
            data.home_dc = s.home_dc;
            for o in s.dc_options {
                data.dc_options.insert(o.id, o);
            }
            for p in s.peers {
                data.peer_infos.insert(p.id(), p);
            }
            data.updates_state = s.updates;
        }
        Self(Mutex::new(data))
    }

    fn save(&self, d: &SessionData) {
        let s = StoredSession {
            home_dc: d.home_dc,
            dc_options: d.dc_options.values().cloned().collect(),
            peers: d.peer_infos.values().cloned().collect(),
            updates: d.updates_state.clone(),
        };
        if let Ok(j) = serde_json::to_vec(&s) {
            let _ = write_private(&session_path(), &j);
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut SessionData) -> T, persist: bool) -> Result<T, FileSessionError> {
        let mut g = self.0.lock().map_err(|_| FileSessionError("session lock".into()))?;
        let out = f(&mut g);
        if persist {
            self.save(&g);
        }
        Ok(out)
    }
}

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

impl Session for FileSession {
    type Error = FileSessionError;

    fn home_dc_id(&self) -> Result<i32, FileSessionError> {
        self.with(|d| d.home_dc, false)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), FileSessionError>> {
        Box::pin(async move { self.with(|d| d.home_dc = dc_id, true) })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, FileSessionError> {
        self.with(|d| d.dc_options.get(&dc_id).cloned(), false)
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), FileSessionError>> {
        let o = dc_option.clone();
        Box::pin(async move {
            self.with(
                |d| {
                    d.dc_options.insert(o.id, o);
                },
                true,
            )
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, FileSessionError>> {
        Box::pin(async move { self.with(|d| d.peer_infos.get(&peer).cloned(), false) })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), FileSessionError>> {
        Box::pin(async move {
            self.with(
                |d| {
                    d.peer_infos.entry(peer.id()).or_insert_with(|| peer.clone()).extend_info(&peer);
                },
                false,
            )
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, FileSessionError>> {
        Box::pin(async move { self.with(|d| d.updates_state.clone(), false) })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), FileSessionError>> {
        Box::pin(async move {
            self.with(
                |d| match update {
                    UpdateState::All(s) => d.updates_state = s,
                    UpdateState::Primary { pts, date, seq } => {
                        d.updates_state.pts = pts;
                        d.updates_state.date = date;
                        d.updates_state.seq = seq;
                    }
                    UpdateState::Secondary { qts } => d.updates_state.qts = qts,
                    UpdateState::Channel { id, pts } => {
                        d.updates_state.channels.retain(|c| c.id != id);
                        d.updates_state.channels.push(ChannelState { id, pts });
                    }
                },
                true,
            )
        })
    }
}

// -- conversions ----------------------------------------------------------------------------------

fn thread_id(peer: PeerId) -> String {
    format!("{PREFIX}{peer}")
}

fn msg_id(thread: &str, id: i32) -> String {
    format!("{thread}:{id}")
}

/// The Telegram message number of one of our message ids.
fn tg_msg_number(id: &str) -> Option<i32> {
    id.rsplit(':').next()?.parse().ok()
}

fn peer_name(p: &Peer) -> String {
    p.name().map(str::to_string).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "Telegram".into())
}

fn convert(m: &TgMessage, thread: &str) -> Message {
    let text = m.text().to_string();
    let body = match m.media() {
        Some(Media::Photo(_)) => MessageBody::Media {
            caption: if text.is_empty() { "[Ảnh]".into() } else { text.clone() },
            items: vec![MediaInfo {
                id: msg_id(thread, m.id()),
                kind: MediaKind::Photo,
                file_name: None,
                size_bytes: None,
                width: None,
                height: None,
                thumb: MediaState::Ready,
                original: MediaState::Ready,
            }],
        },
        Some(Media::Sticker(s)) => MessageBody::Text { text: format!("[Nhãn dán{}]", { let e = s.emoji(); if e.is_empty() { String::new() } else { format!(" {e}") } }), mentions: vec![] },
        Some(Media::Document(d)) => {
            let mime = d.mime_type().unwrap_or("").to_string();
            let voice = mime.starts_with("audio/ogg");
            let name = d.name().map(str::to_string).filter(|n| !n.is_empty());
            file_body(thread, m.id(), &text, file_name(name, &mime, voice), d.size().map(|s| s as u64))
        }
        Some(Media::Poll(_)) => MessageBody::Text { text: format!("[Bình chọn] {text}"), mentions: vec![] },
        Some(Media::Contact(_)) => MessageBody::Text { text: "[Danh thiếp]".into(), mentions: vec![] },
        Some(Media::Geo(_)) | Some(Media::Venue(_)) => MessageBody::Text { text: "[Vị trí]".into(), mentions: vec![] },
        Some(_) if text.is_empty() => MessageBody::Text { text: "[Nội dung Telegram]".into(), mentions: vec![] },
        _ if text.is_empty() && m.action().is_some() => MessageBody::Unsupported { kind: "Telegram".into(), raw_json: String::new() },
        _ => MessageBody::Text { text: text.clone(), mentions: vec![] },
    };
    let sender_name = m.sender().map(peer_name).unwrap_or_default();
    Message {
        id: msg_id(thread, m.id()),
        thread: thread.to_string(),
        sender: m.sender_id().map(|p| p.to_string()).unwrap_or_default(),
        sender_name,
        outgoing: m.outgoing(),
        ts_ms: m.date().as_millisecond(),
        body,
        reply_to: None,
        reactions: vec![],
        recalled: false,
    }
}

fn preview_of(m: &Message) -> String {
    let p = util::preview(m);
    if m.outgoing { format!("Bạn: {p}") } else { p }
}

impl App {
    pub(crate) fn tg_on(&self) -> bool {
        self.feature_on("telegram")
    }

    /// At start-up and when the feature is switched on.
    pub(crate) fn tg_start(&mut self) {
        self.ui.set_tg_tab(self.tg_on());
        if !self.tg_on() || self.tg.client.is_some() {
            return;
        }
        let Some(cfg) = load_config() else {
            self.tg.step = Step::Config;
            return;
        };
        self.tg.step = Step::Connecting;
        let session = Arc::new(FileSession::load());
        self.tg.session = Some(session.clone());
        self.rt.spawn(async move {
            let SenderPool { runner, handle, updates } = SenderPool::new(session, cfg.api_id);
            let client = Client::new(handle);
            tokio::spawn(runner.run());
            let authorized = client.is_authorized().await;
            on_ui(move |a| {
                a.tg.client = Some(client.clone());
                match authorized {
                    Ok(true) => {
                        a.tg.step = Step::Ready;
                        a.tg_after_login(Some(updates));
                    }
                    Ok(false) => {
                        a.tg.step = Step::Phone;
                        // Keep the receiver for after the login.
                        a.tg_pending_updates(updates);
                    }
                    Err(e) => a.tg.step = Step::Error(e.to_string()),
                }
                a.tg_refresh_page();
            });
        });
    }

    /// After connecting to the server: the API ID/hash is entered once and shared. A device
    /// without it takes the server's copy; a device that has it fills an empty server.
    pub(crate) fn tg_sync_config(&mut self) {
        self.ext_call("telegram.get", serde_json::Value::Null, |a, res| {
            let Ok(v) = res else { return };
            let local = load_config();
            let remote = serde_json::from_value::<TgConfig>(v).ok().filter(|c| c.api_id > 0 && !c.api_hash.is_empty());
            match (local, remote) {
                (None, Some(r)) => {
                    let j = serde_json::to_vec(&r).unwrap_or_default();
                    if write_private(&config_path(), &j).is_ok() && a.tg.client.is_none() {
                        a.tg_start();
                        a.tg_refresh_page();
                    }
                }
                (Some(l), None) => {
                    a.ext_call("telegram.set", serde_json::json!({ "api_id": l.api_id, "api_hash": l.api_hash }), |_, _| {});
                }
                _ => {}
            }
        });
    }

    fn tg_pending_updates(&mut self, updates: tokio::sync::mpsc::Receiver<grammers_client::session::updates::UpdatesLike>) {
        TG_UPDATES.with(|u| *u.borrow_mut() = Some(updates));
    }

    fn tg_after_login(&mut self, updates: Option<tokio::sync::mpsc::Receiver<grammers_client::session::updates::UpdatesLike>>) {
        let Some(client) = self.tg.client.clone() else { return };
        let updates = updates.or_else(|| TG_UPDATES.with(|u| u.borrow_mut().take()));
        // Who am I, the chats, then live updates.
        let c = client.clone();
        self.rt.spawn(async move {
            let me = c.get_me().await.ok().map(|u| u.full_name());
            on_ui(move |a| {
                a.tg.me_name = me.unwrap_or_default();
                a.tg_refresh_page();
            });
        });
        self.tg_load_dialogs();
        if let Some(rx) = updates {
            let c = client.clone();
            self.rt.spawn(async move {
                let Ok(mut stream) = c.stream_updates(rx, UpdatesConfiguration { catch_up: true }).await else { return };
                loop {
                    match stream.next().await {
                        Ok(Update::NewMessage(m)) => {
                            let thread = thread_id(m.peer_id());
                            let msg = convert(&m, &thread);
                            let name = m.peer().map(peer_name);
                            let peer_ref = m.peer_ref().await.ok().flatten();
                            let info = Incoming { topic: raw_topic(&(*m).raw), mentioned: raw_mentioned(&(*m).raw) };
                            on_ui(move |a| a.tg_incoming(msg, name, peer_ref, info));
                        }
                        // Pins changed (here or on another device): reload what is shown.
                        Ok(Update::Raw(r)) => match &r.raw {
                            tl::enums::Update::PinnedMessages(_) | tl::enums::Update::PinnedChannelMessages(_) => {
                                on_ui(|a| {
                                    if a.current.as_deref().is_some_and(is_tg) {
                                        a.tg_load_pinned();
                                    }
                                })
                            }
                            tl::enums::Update::DialogPinned(_) | tl::enums::Update::PinnedDialogs(_) => on_ui(|a| a.tg_load_dialogs()),
                            tl::enums::Update::PinnedForumTopic(_) | tl::enums::Update::PinnedForumTopics(_) => on_ui(|a| {
                                let forums: Vec<String> = a.tg.topics.keys().cloned().collect();
                                for f in forums {
                                    a.tg_load_topics(f);
                                }
                            }),
                            _ => {}
                        },
                        Ok(Update::MessageEdited(m)) => {
                            let thread = thread_id(m.peer_id());
                            let msg = convert(&m, &thread);
                            on_ui(move |a| a.replace_message(msg));
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            });
        }
    }

    pub(crate) fn tg_load_dialogs(&mut self) {
        let Some(c) = self.tg.client.clone() else { return };
        self.rt.spawn(async move {
            let mut it = c.iter_dialogs();
            let mut out: Vec<(ThreadSummary, PeerRef, Kind)> = Vec::new();
            while let Ok(Some(d)) = it.next().await {
                let peer = d.peer();
                let id = thread_id(peer.id());
                let (unread, pinned, muted) = match &d.raw {
                    tl::enums::Dialog::Dialog(x) => {
                        let muted = match &x.notify_settings {
                            tl::enums::PeerNotifySettings::Settings(s) => s.mute_until.is_some_and(|t| i64::from(t) * 1000 > util::now_ms()),
                        };
                        (x.unread_count.max(0) as u32, x.pinned, muted)
                    }
                    _ => (0, false, false),
                };
                let last = d.last_message.as_ref().map(|m| convert(m, &id));
                let t = ThreadSummary {
                    id: id.clone(),
                    name: peer_name(peer),
                    is_group: !matches!(peer, Peer::User(_)),
                    avatar_media: None,
                    last_msg_preview: last.as_ref().map(preview_of).unwrap_or_default(),
                    last_msg_ts_ms: last.as_ref().map(|m| m.ts_ms).unwrap_or(0),
                    unread,
                    pinned,
                    muted,
                };
                let kind = match peer {
                    Peer::User(u) if u.is_bot() => Kind::Bot,
                    Peer::User(_) => Kind::User,
                    Peer::Group(g) => match &g.raw {
                        tl::enums::Chat::Channel(c) if c.forum => Kind::Forum,
                        _ => Kind::Group,
                    },
                    Peer::Channel(c) if c.raw.forum => Kind::Forum,
                    Peer::Channel(_) => Kind::Channel,
                    _ => Kind::Group,
                };
                out.push((t, d.peer_ref(), kind));
                if out.len() >= MAX_DIALOGS {
                    break;
                }
            }
            on_ui(move |a| {
                a.tg.threads = out.iter().map(|(t, _, _)| t.clone()).collect();
                a.tg.kinds = out.iter().map(|(t, _, k)| (t.id.clone(), *k)).collect();
                a.tg.peers = out.into_iter().map(|(t, r, _)| (t.id, r)).collect();
                // Topics of forums already shown are refreshed too.
                let forums: Vec<String> = a.tg.topics.keys().cloned().collect();
                for f in forums {
                    a.tg_load_topics(f);
                }
                a.rebuild_threads();
                if a.current.as_deref().is_some_and(is_tg) {
                    a.refresh_header();
                }
            });
        });
    }

    /// A new message (live update, or one we sent). `msg` may already belong to a topic thread.
    fn tg_incoming(&mut self, msg: Message, name: Option<String>, peer_ref: Option<PeerRef>, info: Incoming) {
        let base = base_of(&msg.thread).to_string();
        if let Some(r) = peer_ref {
            self.tg.peers.insert(base.clone(), r);
        }
        let forum = self.tg.kinds.get(&base) == Some(&Kind::Forum);
        // The message as seen in the whole chat, and in its topic (forums).
        let whole = retarget(&msg, &base);
        let topic = topic_of(&msg.thread).or(info.topic).or(forum.then_some(1));
        let in_topic = topic.filter(|_| forum).map(|t| retarget(&msg, &topic_thread(&base, t)));
        let cur = self.current.clone().unwrap_or_default();
        let open = cur == base || in_topic.as_ref().is_some_and(|m| m.thread == cur);
        match self.tg.threads.iter_mut().find(|t| t.id == base) {
            Some(t) => {
                t.last_msg_preview = preview_of(&msg);
                t.last_msg_ts_ms = msg.ts_ms;
                if !msg.outgoing && !open {
                    t.unread += 1;
                }
            }
            None => self.tg.threads.push(ThreadSummary {
                id: base.clone(),
                name: name.clone().unwrap_or_else(|| "Telegram".into()),
                is_group: base.contains('-'),
                avatar_media: None,
                last_msg_preview: preview_of(&msg),
                last_msg_ts_ms: msg.ts_ms,
                unread: u32::from(!msg.outgoing && !open),
                pinned: false,
                muted: false,
            }),
        }
        self.tg.threads.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.last_msg_ts_ms.cmp(&a.last_msg_ts_ms)));
        let mut topic_muted = false;
        if let Some(tm) = &in_topic {
            let loaded = self.tg.topics.contains_key(&base);
            match self.tg.topics.get_mut(&base).and_then(|l| l.iter_mut().find(|t| t.id == tm.thread)) {
                Some(t) => {
                    t.last_msg_preview = preview_of(tm);
                    t.last_msg_ts_ms = tm.ts_ms;
                    if !tm.outgoing && !open {
                        t.unread += 1;
                    }
                    topic_muted = t.muted;
                }
                // A topic we do not know yet (new, or the list is not loaded).
                None if loaded => self.tg_load_topics(base.clone()),
                None => {}
            }
        }
        if open {
            let shown = if cur == base { whole.clone() } else { in_topic.clone().unwrap_or_else(|| whole.clone()) };
            if !self.messages.iter().any(|m| m.id == shown.id) {
                self.messages.push(shown.clone());
                self.rebuild_messages();
                self.tg_fetch_photo(&shown);
                if self.at_bottom {
                    self.scroll_to_bottom();
                }
                self.tg_mark_read();
            }
        }
        let kind = self.tg.kinds.get(&base).copied().unwrap_or(if base.contains('-') { Kind::Group } else { Kind::User });
        let muted = topic_muted || self.tg.threads.iter().find(|t| t.id == base).is_some_and(|t| t.muted);
        if !msg.outgoing && !muted && self.tg_should_notify(kind, info.mentioned) && !(open && self.window_focused()) {
            let chat = self.tg.threads.iter().find(|t| t.id == base).map(|t| t.name.clone()).or(name).unwrap_or_default();
            let target = in_topic.as_ref().map(|m| m.thread.clone()).unwrap_or_else(|| base.clone());
            let title = match self.thread(&target).filter(|_| target != base) {
                Some(t) => format!("{chat} › {}", t.name),
                None => chat,
            };
            let n = &self.settings.tg;
            let (sender, text) = if !n.preview {
                (String::new(), "Tin nhắn mới".to_string())
            } else if kind == Kind::User || kind == Kind::Bot || msg.sender_name.is_empty() {
                (String::new(), util::preview_plain(&msg))
            } else {
                (msg.sender_name.clone(), util::preview_plain(&msg))
            };
            let silent = !n.sound;
            self.notice(crate::notice::Notice { thread: target, source: crate::notice::Source::Telegram, chat: title, sender, text, silent });
        }
        self.rebuild_threads();
    }

    /// Telegram's own notification settings (Settings → Telegram → Thông báo).
    fn tg_should_notify(&self, kind: Kind, mentioned: bool) -> bool {
        let n = &self.settings.tg;
        if !n.notify || !self.settings.notify || self.settings.snooze_until > util::now_ms() {
            return false;
        }
        if !self.settings.when_focused && self.window_focused() {
            return false;
        }
        match kind {
            Kind::User | Kind::Bot => true,
            Kind::Channel => n.channels,
            Kind::Group | Kind::Forum => match n.groups {
                0 => true,
                1 => mentioned,
                _ => false,
            },
        }
    }

    /// Messages of an open Telegram chat (older than `before` when set).
    pub(crate) fn tg_load_history(&mut self, thread: String, before: Option<String>) {
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(base_of(&thread)).cloned()) else {
            self.toast("Chưa kết nối Telegram".into());
            return;
        };
        let older = before.is_some();
        let offset = before.as_deref().and_then(tg_msg_number).unwrap_or(0);
        self.ui.set_loading(true);
        if let Some(topic) = topic_of(&thread) {
            self.rt.spawn(async move {
                let res = topic_history(&c, &peer, topic, offset, &thread).await;
                on_ui(move |a| match res {
                    Ok(list) => a.tg_history_loaded(thread, list, older, None),
                    Err(e) => a.tg_history_loaded(thread, Vec::new(), older, Some(e.to_string())),
                });
            });
            return;
        }
        self.rt.spawn(async move {
            let mut it = c.iter_messages(peer).limit(PAGE);
            if offset > 0 {
                it = it.offset_id(offset);
            }
            let mut list = Vec::new();
            let mut err = None;
            loop {
                match it.next().await {
                    Ok(Some(m)) => list.push(convert(&m, &thread)),
                    Ok(None) => break,
                    Err(e) => {
                        err = Some(e.to_string());
                        break;
                    }
                }
            }
            list.reverse();
            on_ui(move |a| a.tg_history_loaded(thread, list, older, err));
        });
    }

    fn tg_history_loaded(&mut self, thread: String, list: Vec<Message>, older: bool, err: Option<String>) {
        if self.current.as_deref() != Some(thread.as_str()) {
            return;
        }
        self.ui.set_loading(false);
        if let Some(e) = err {
            self.toast(format!("Telegram: {e}"));
        }
        self.ui.set_has_more(list.len() >= PAGE);
        let added = list.len();
        if older {
            let mut merged = list;
            merged.retain(|m| !self.messages.iter().any(|x| x.id == m.id));
            merged.append(&mut self.messages);
            self.messages = merged;
        } else {
            self.messages = list;
        }
        self.rebuild_messages();
        for m in self.messages.clone() {
            self.tg_fetch_photo(&m);
        }
        if older {
            let total = self.messages.len().max(1);
            self.ui.set_jump_center(false);
            self.ui.set_jump_fraction(added as f32 / total as f32);
            self.ui.set_jump_tick(self.ui.get_jump_tick().wrapping_add(1));
        } else {
            self.scroll_to_bottom();
            self.tg_mark_read();
        }
    }

    fn tg_fetch_photo(&mut self, m: &Message) {
        let MessageBody::Media { items, .. } = &m.body else { return };
        if items.first().is_none_or(|i| i.kind != MediaKind::Photo) || self.thumbs.contains_key(&m.id) {
            return;
        }
        if !self.tg.photos_loading.insert(m.id.clone()) {
            return;
        }
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(base_of(&m.thread)).cloned()) else { return };
        let Some(num) = tg_msg_number(&m.id) else { return };
        let id = m.id.clone();
        let path = tg_photo_path(&id);
        self.rt.spawn(async move {
            let ok = path.exists()
                || match c.get_messages_by_id(peer, &[num]).await {
                    Ok(list) => match list.into_iter().flatten().next().and_then(|m| m.photo()) {
                        Some(p) => {
                            let _ = std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new(".")));
                            c.download_media(&p, &path).await.is_ok()
                        }
                        None => false,
                    },
                    Err(_) => false,
                };
            let decoded = if ok { tokio::task::spawn_blocking(move || crate::images::decode_file(&path, 640)).await.ok().flatten() } else { None };
            on_ui(move |a| {
                a.tg.photos_loading.remove(&id);
                if let Some((buf, w, h)) = decoded {
                    a.thumbs.insert(id.clone(), (Image::from_rgba8(buf), w, h));
                    a.update_message(&id, |_| {});
                }
            });
        });
    }

    /// Download a Telegram message's file (once), then open it (desktop) or save it to Downloads.
    pub(crate) fn tg_open_file(&mut self, id: String, info: MediaInfo, open: bool) {
        let thread = id.rsplit_once(':').map(|(t, _)| t.to_string()).unwrap_or_default();
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(base_of(&thread)).cloned()) else {
            self.toast("Chưa kết nối Telegram".into());
            return;
        };
        let Some(num) = tg_msg_number(&id) else { return };
        let name = info.file_name.clone().unwrap_or_else(|| if info.kind == MediaKind::Photo { "anh.jpg".into() } else { "tep".into() });
        let path = if info.kind == MediaKind::Photo { tg_photo_path(&id) } else { tg_file_path(&id, &name) };
        let size = info.size_bytes.map(|s| format!(" ({})", crate::util::size_text(s))).unwrap_or_default();
        if !path.exists() {
            self.toast(format!("Đang tải {name}{size} từ Telegram…"));
        }
        self.rt.spawn(async move {
            let got: Result<(), String> = if path.exists() {
                Ok(())
            } else {
                let _ = std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new(".")));
                let part = path.with_extension("part");
                match c.get_messages_by_id(peer, &[num]).await {
                    Ok(list) => match list.into_iter().flatten().next() {
                        Some(m) => match m.download_media(&part).await {
                            Ok(true) => std::fs::rename(&part, &path).map_err(|e| e.to_string()),
                            Ok(false) => Err("tin không có tệp".into()),
                            Err(e) => Err(e.to_string()),
                        },
                        None => Err("không thấy tin".into()),
                    },
                    Err(e) => Err(e.to_string()),
                }
            };
            let res = got.and_then(|_| {
                if open && !cfg!(target_os = "android") {
                    crate::util::open_file(&path).map(|_| None).map_err(|e| e.to_string())
                } else {
                    crate::platform::save_to_downloads(&path, &name, open).map(Some).map_err(|e| e.to_string())
                }
            });
            on_ui(move |a| match res {
                Ok(Some(saved)) => a.toast(format!("Đã lưu: {saved}")),
                Ok(None) => {}
                Err(e) => a.toast(format!("Không tải được tệp Telegram: {e}")),
            });
        });
    }

    /// Viewer: the full-size Telegram photo (downloaded with the chat's preview).
    pub(crate) fn tg_viewer_original(&mut self, id: String) {
        let path = tg_photo_path(&id);
        self.rt.spawn(async move {
            let decoded = tokio::task::spawn_blocking(move || crate::images::decode_file(&path, crate::images::VIEWER_MAX)).await.ok().flatten();
            on_ui(move |a| {
                if a.viewer_msg.as_deref() != Some(id.as_str()) {
                    return;
                }
                if let Some((buf, _, _)) = decoded {
                    a.ui.set_viewer_image(Image::from_rgba8(buf));
                    a.ui.set_viewer_has_image(true);
                }
            });
        });
    }

    pub(crate) fn tg_send(&mut self, text: String) {
        let Some(thread) = self.current.clone() else { return };
        self.tg_send_to(thread, text, true);
    }

    /// Send text to a Telegram chat or topic; `from_composer`: put it back there on failure.
    pub(crate) fn tg_send_to(&mut self, thread: String, text: String, from_composer: bool) {
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(base_of(&thread)).cloned()) else {
            self.toast("Chưa kết nối Telegram".into());
            return;
        };
        if from_composer {
            self.ui.set_draft("".into());
        }
        let reply = topic_of(&thread).filter(|t| *t != 1);
        self.rt.spawn(async move {
            let res = c.send_message(peer, grammers_client::message::InputMessage::new().text(text.as_str()).reply_to(reply)).await;
            on_ui(move |a| match res {
                Ok(m) => {
                    let msg = convert(&m, &thread);
                    a.tg_incoming(msg, None, None, Incoming::default());
                }
                Err(e) => {
                    if from_composer && a.ui.get_draft().is_empty() {
                        a.ui.set_draft(text.into());
                    }
                    a.toast(format!("Telegram chưa gửi được: {e}"));
                }
            });
        });
    }

    /// Files from the composer, one message each.
    pub(crate) fn tg_send_files(&mut self, paths: Vec<std::path::PathBuf>) {
        let Some(thread) = self.current.clone() else { return };
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(base_of(&thread)).cloned()) else { return };
        let reply = topic_of(&thread).filter(|t| *t != 1);
        let total = paths.len();
        if total == 0 {
            return;
        }
        self.toast(if total == 1 { "Đang gửi tệp lên Telegram…".into() } else { format!("Đang gửi {total} tệp lên Telegram…") });
        self.rt.spawn(async move {
            for p in paths {
                let photo = matches!(p.extension().and_then(|e| e.to_str()).map(str::to_lowercase).as_deref(), Some("jpg" | "jpeg" | "png" | "webp"));
                let res = match c.upload_file(&p).await {
                    Ok(up) => {
                        let msg = grammers_client::message::InputMessage::new().text("").reply_to(reply);
                        let msg = if photo { msg.photo(up) } else { msg.document(up) };
                        c.send_message(peer, msg).await.map_err(|e| e.to_string())
                    }
                    Err(e) => Err(e.to_string()),
                };
                let th = thread.clone();
                on_ui(move |a| match res {
                    Ok(m) => {
                        let msg = convert(&m, &th);
                        a.tg_incoming(msg, None, None, Incoming::default());
                    }
                    Err(e) => a.toast(format!("Telegram chưa gửi được tệp: {e}")),
                });
            }
        });
    }

    pub(crate) fn tg_mark_read(&mut self) {
        let Some(thread) = self.current.clone() else { return };
        let base = base_of(&thread).to_string();
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(&base).cloned()) else { return };
        if let Some(topic) = topic_of(&thread) {
            let Some(t) = self.tg.topics.get_mut(&base).and_then(|l| l.iter_mut().find(|t| t.id == thread)) else { return };
            if t.unread == 0 {
                return;
            }
            let n = std::mem::take(&mut t.unread);
            if let Some(b) = self.tg.threads.iter_mut().find(|t| t.id == base) {
                b.unread = b.unread.saturating_sub(n);
            }
            let last = self.messages.iter().filter_map(|m| tg_msg_number(&m.id)).max().unwrap_or(0);
            self.rebuild_threads();
            self.rt.spawn(async move {
                let _ = c.invoke(&tl::functions::messages::ReadDiscussion { peer: (&peer).into(), msg_id: topic, read_max_id: last }).await;
            });
            return;
        }
        let Some(t) = self.tg.threads.iter_mut().find(|t| t.id == thread) else { return };
        if t.unread == 0 {
            return;
        }
        t.unread = 0;
        if let Some(l) = self.tg.topics.get_mut(&base) {
            l.iter_mut().for_each(|t| t.unread = 0);
        }
        self.rebuild_threads();
        self.rt.spawn(async move {
            let _ = c.mark_as_read(peer).await;
        });
    }

    /// Pinned messages of the open Telegram chat or topic (newest first, like Telegram's bar).
    pub(crate) fn tg_load_pinned(&self) {
        let Some(thread) = self.current.clone() else { return };
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(base_of(&thread)).cloned()) else { return };
        self.rt.spawn(async move {
            let res = search_raw(&c, &peer, topic_of(&thread), tl::enums::MessagesFilter::InputMessagesFilterPinned, 0, 50, &thread).await;
            on_ui(move |a| {
                if a.current.as_deref() != Some(thread.as_str()) {
                    return;
                }
                let Ok(mut list) = res else { return };
                list.sort_by_key(|m| std::cmp::Reverse(tg_msg_number(&m.id).unwrap_or(0)));
                a.ui.set_pinned_count(list.len() as i32);
                a.ui.set_pinned_text(list.first().map(util::preview_plain).unwrap_or_default().into());
                a.pinned = list;
                a.rebuild_messages();
                if a.ui.get_panel() == "pinned" {
                    a.show_pinned_list();
                }
            });
        });
    }

    /// Pin or unpin a message of the open chat (for everyone, silently).
    pub(crate) fn tg_pin_message(&mut self, id: &str, pin: bool) {
        let Some(thread) = self.current.clone() else { return };
        let (Some(c), Some(peer), Some(num)) = (self.tg.client.clone(), self.tg.peers.get(base_of(&thread)).cloned(), tg_msg_number(id)) else { return };
        self.rt.spawn(async move {
            let res = if pin { c.pin_message(peer, num).await } else { c.unpin_message(peer, num).await };
            on_ui(move |a| match res {
                Ok(()) => {
                    a.toast(if pin { "Đã ghim tin" } else { "Đã bỏ ghim tin" }.into());
                    a.tg_load_pinned();
                }
                Err(e) if e.is("CHAT_ADMIN_REQUIRED") => a.toast("Chỉ quản trị viên mới ghim được tin ở đây".into()),
                Err(e) => a.toast(format!("Telegram: không ghim được: {e}")),
            });
        });
    }

    /// Pin or unpin a chat, group, channel (dialog list) or forum topic.
    pub(crate) fn tg_pin_chat(&mut self, thread: &str) {
        let base = base_of(thread).to_string();
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(&base).cloned()) else { return };
        let Some(pinned) = self.thread(thread).map(|t| t.pinned) else { return };
        let pin = !pinned;
        let topic = topic_of(thread);
        let thread = thread.to_string();
        self.rt.spawn(async move {
            let res = match topic {
                Some(t) => c
                    .invoke(&tl::functions::messages::UpdatePinnedForumTopic { peer: (&peer).into(), topic_id: t, pinned: pin })
                    .await
                    .map(drop),
                None => c
                    .invoke(&tl::functions::messages::ToggleDialogPin {
                        pinned: pin,
                        peer: tl::types::InputDialogPeer { peer: (&peer).into() }.into(),
                    })
                    .await
                    .map(drop),
            };
            on_ui(move |a| match res {
                Ok(()) => {
                    let list = match topic {
                        Some(_) => a.tg.topics.get_mut(&base),
                        None => Some(&mut a.tg.threads),
                    };
                    if let Some(t) = list.and_then(|l| l.iter_mut().find(|t| t.id == thread)) {
                        t.pinned = pin;
                    }
                    a.tg.threads.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.last_msg_ts_ms.cmp(&a.last_msg_ts_ms)));
                    if let Some(l) = a.tg.topics.get_mut(&base) {
                        l.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.last_msg_ts_ms.cmp(&a.last_msg_ts_ms)));
                    }
                    a.rebuild_threads();
                    a.toast(if pin { "Đã ghim lên đầu" } else { "Đã bỏ ghim" }.into());
                }
                Err(e) if e.is("PINNED_DIALOGS_TOO_MUCH") => a.toast("Telegram giới hạn số chat ghim (5, Premium 10)".into()),
                Err(e) => a.toast(format!("Telegram: không ghim được: {e}")),
            });
        });
    }

    /// Mark a whole Telegram chat read (thread menu).
    pub(crate) fn tg_mark_chat_read(&mut self, thread: &str) {
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(thread).cloned()) else { return };
        if let Some(t) = self.tg.threads.iter_mut().find(|t| t.id == thread) {
            t.unread = 0;
        }
        if let Some(l) = self.tg.topics.get_mut(thread) {
            l.iter_mut().for_each(|t| t.unread = 0);
        }
        self.rebuild_threads();
        self.rt.spawn(async move {
            let _ = c.mark_as_read(peer).await;
        });
    }

    /// The topics of a forum group (tg_spaces.rs shows them).
    pub(crate) fn tg_load_topics(&mut self, base: String) {
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(&base).cloned()) else { return };
        if !self.tg.topics_loading.insert(base.clone()) {
            return;
        }
        self.rt.spawn(async move {
            let res = forum_topics(&c, &peer, &base).await;
            on_ui(move |a| {
                a.tg.topics_loading.remove(&base);
                match res {
                    Ok(list) => {
                        a.tg.topics.insert(base, list);
                        a.rebuild_threads();
                        if a.current.as_deref().is_some_and(is_tg) {
                            a.refresh_header();
                        }
                    }
                    Err(e) => a.toast(format!("Telegram: không tải được chủ đề: {e}")),
                }
            });
        });
    }

    // -- login page (features.rs, Page::Telegram) ---------------------------------------------

    pub(crate) fn tg_refresh_page(&mut self) {
        if self.ext.page == Some(crate::features::Page::Telegram) {
            self.render_page();
        }
    }

    pub(crate) fn tg_status_text(&self) -> String {
        match &self.tg.step {
            Step::Off => "Đang tắt".into(),
            Step::Config => "Cần API ID và API hash".into(),
            Step::Connecting => "Đang kết nối…".into(),
            Step::Phone => "Chưa đăng nhập".into(),
            Step::Qr => "Chờ quét mã QR".into(),
            Step::Code => "Chờ mã xác nhận".into(),
            Step::Password(_) => "Cần mật khẩu 2 lớp".into(),
            Step::Ready => format!("Đã đăng nhập {}", self.tg.me_name),
            Step::Error(e) => format!("Lỗi: {e}"),
        }
    }

    /// Buttons of the Telegram page.
    pub(crate) fn tg_action(&mut self, id: &str, form: &HashMap<String, String>) {
        let get = |k: &str| form.get(k).map(|s| s.trim().to_string()).unwrap_or_default();
        match id {
            "tg-config" => {
                let api_id: i32 = get("api_id").parse().unwrap_or(0);
                let api_hash = get("api_hash");
                if api_id <= 0 || api_hash.len() < 16 {
                    self.toast("API ID là số, API hash là chuỗi 32 ký tự (lấy ở my.telegram.org)".into());
                    return;
                }
                let j = serde_json::to_vec(&TgConfig { api_id, api_hash }).unwrap_or_default();
                if let Err(e) = write_private(&config_path(), &j) {
                    self.toast(format!("Không lưu được: {e}"));
                    return;
                }
                // Share the pair with the other devices (server keeps it).
                self.ext_call("telegram.set", serde_json::json!({ "api_id": api_id, "api_hash": get("api_hash") }), |a, res| {
                    if let Err(e) = res {
                        a.toast(format!("Chưa lưu được API lên server: {e}"));
                    }
                });
                self.tg.client = None;
                self.tg_start();
                self.tg_refresh_page();
            }
            "tg-phone" => {
                let phone = get("phone");
                let (Some(c), Some(cfg)) = (self.tg.client.clone(), load_config()) else { return };
                if phone.len() < 8 {
                    self.toast("Nhập số điện thoại dạng quốc tế, ví dụ +84912345678".into());
                    return;
                }
                self.ui.set_ext_busy(true);
                self.rt.spawn(async move {
                    let res = c.request_login_code(&phone, &cfg.api_hash).await;
                    on_ui(move |a| {
                        a.ui.set_ext_busy(false);
                        match res {
                            Ok(t) => {
                                a.tg.login = Some(Arc::new(t));
                                a.tg.step = Step::Code;
                            }
                            Err(e) => a.toast(format!("Telegram: {e}")),
                        }
                        a.tg_refresh_page();
                    });
                });
            }
            "tg-code" => {
                let code = get("code");
                let (Some(c), Some(token)) = (self.tg.client.clone(), self.tg.login.clone()) else { return };
                self.ui.set_ext_busy(true);
                self.rt.spawn(async move {
                    let res = c.sign_in(&token, &code).await;
                    on_ui(move |a| {
                        a.ui.set_ext_busy(false);
                        match res {
                            Ok(_) => {
                                a.tg.step = Step::Ready;
                                a.tg_after_login(None);
                            }
                            Err(SignInError::PasswordRequired(pt)) => {
                                let hint = pt.hint().unwrap_or("").to_string();
                                a.tg.password = Some(Arc::new(Mutex::new(Some(pt))));
                                a.tg.step = Step::Password(hint);
                            }
                            Err(SignInError::SignUpRequired) => a.toast("Số này chưa có tài khoản Telegram".into()),
                            Err(e) => a.toast(format!("Telegram: {e}")),
                        }
                        a.tg_refresh_page();
                    });
                });
            }
            "tg-password" => {
                let pw = get("password");
                let (Some(c), Some(slot)) = (self.tg.client.clone(), self.tg.password.clone()) else { return };
                let Some(pt) = slot.lock().unwrap().take() else { return };
                self.ui.set_ext_busy(true);
                self.rt.spawn(async move {
                    let res = c.check_password(pt, pw.as_bytes()).await;
                    on_ui(move |a| {
                        a.ui.set_ext_busy(false);
                        match res {
                            Ok(_) => {
                                a.tg.step = Step::Ready;
                                a.tg_after_login(None);
                            }
                            Err(e) => {
                                a.toast(format!("Sai mật khẩu hoặc lỗi: {e}"));
                                // A new token is needed after a failed attempt: start over.
                                a.tg.step = Step::Phone;
                            }
                        }
                        a.tg_refresh_page();
                    });
                });
            }
            "tg-logout" => {
                if let Some(c) = self.tg.client.take() {
                    self.rt.spawn(async move {
                        let _ = c.sign_out().await;
                        c.disconnect();
                    });
                }
                let _ = std::fs::remove_file(session_path());
                self.tg = TgUi::default();
                self.tg.step = Step::Config;
                if load_config().is_some() {
                    self.tg_start();
                }
                self.rebuild_threads();
                self.tg_refresh_page();
            }
            "tg-reload" => self.tg_load_dialogs(),
            "tg-qr" => self.tg_qr_start(),
            "tg-qr-cancel" => {
                QR_GEN.fetch_add(1, Ordering::SeqCst);
                self.tg.qr = None;
                if self.tg.step == Step::Qr {
                    self.tg.step = Step::Phone;
                }
                self.tg_refresh_page();
            }
            _ => {}
        }
    }

}

thread_local! {
    static TG_UPDATES: std::cell::RefCell<Option<tokio::sync::mpsc::Receiver<grammers_client::session::updates::UpdatesLike>>> =
        const { std::cell::RefCell::new(None) };
}

// -- QR login ------------------------------------------------------------------------------------
//
// auth.exportLoginToken gives a token shown as `tg://login?token=<base64url>`; the user scans it
// with Telegram on a phone. Telegram then sends updateLoginToken to this (still unauthorised)
// session and exporting again returns the authorisation (or SESSION_PASSWORD_NEEDED with 2FA, or
// MigrateTo when the account lives on another DC). Tokens expire after ~30 s: export again then.

/// Bumped to stop the running QR loop (cancel, a new attempt).
static QR_GEN: AtomicU64 = AtomicU64::new(0);
/// Give up after this long without a scan.
const QR_TIMEOUT: Duration = Duration::from_secs(300);

type UpdatesRx = tokio::sync::mpsc::Receiver<grammers_client::session::updates::UpdatesLike>;

enum QrStep {
    Show(Vec<u8>, i32),
    Done(tl::enums::auth::Authorization),
    /// Nothing to show yet: export again shortly.
    Again,
}

impl App {
    fn tg_qr_start(&mut self) {
        let (Some(c), Some(cfg), Some(session)) = (self.tg.client.clone(), load_config(), self.tg.session.clone()) else { return };
        let gen = QR_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let rx = TG_UPDATES.with(|u| u.borrow_mut().take());
        self.tg.step = Step::Qr;
        self.tg.qr = None;
        self.tg_refresh_page();
        self.rt.spawn(async move {
            let (res, rx) = qr_loop(&c, &session, &cfg, gen, rx).await;
            on_ui(move |a| {
                if let Some(rx) = rx {
                    TG_UPDATES.with(|u| *u.borrow_mut() = Some(rx));
                }
                a.tg.qr = None;
                if QR_GEN.load(Ordering::SeqCst) != gen {
                    return; // cancelled or replaced
                }
                match res {
                    Ok(QrEnd::LoggedIn) => {
                        a.tg.step = Step::Ready;
                        a.tg_after_login(None);
                    }
                    Ok(QrEnd::Password(pt)) => {
                        let hint = pt.hint().unwrap_or("").to_string();
                        a.tg.password = Some(Arc::new(Mutex::new(Some(pt))));
                        a.tg.step = Step::Password(hint);
                    }
                    Ok(QrEnd::Timeout) => {
                        a.tg.step = Step::Phone;
                        a.toast("Hết thời gian chờ quét mã QR".into());
                    }
                    Err(e) => {
                        a.tg.step = Step::Phone;
                        a.toast(format!("Telegram: {e}"));
                    }
                }
                a.tg_refresh_page();
            });
        });
    }
}

enum QrEnd {
    LoggedIn,
    Password(PasswordToken),
    Timeout,
}

async fn qr_loop(c: &Client, session: &FileSession, cfg: &TgConfig, gen: u64, mut rx: Option<UpdatesRx>) -> (anyhow::Result<QrEnd>, Option<UpdatesRx>) {
    let started = Instant::now();
    loop {
        if QR_GEN.load(Ordering::SeqCst) != gen {
            return (Ok(QrEnd::Timeout), rx);
        }
        if started.elapsed() > QR_TIMEOUT {
            return (Ok(QrEnd::Timeout), rx);
        }
        let step = match qr_export(c, session, cfg).await {
            Ok(s) => s,
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                let res = c.invoke(&tl::functions::account::GetPassword {}).await;
                return (res.map(|p| QrEnd::Password(PasswordToken::new(p.into()))).map_err(Into::into), rx);
            }
            Err(e) => return (Err(e.into()), rx),
        };
        match step {
            QrStep::Done(auth) => return (complete_login(c, session, auth).await.map(|_| QrEnd::LoggedIn), rx),
            QrStep::Again => tokio::time::sleep(Duration::from_secs(2)).await,
            QrStep::Show(token, expires) => {
                let url = format!("tg://login?token={}", base64url(&token));
                if let Some(img) = qr_pixels(&url) {
                    on_ui(move |a| {
                        if QR_GEN.load(Ordering::SeqCst) == gen && a.tg.step == Step::Qr {
                            a.tg.qr = Some(Image::from_rgba8(img));
                            a.tg_refresh_page();
                        }
                    });
                }
                // Wait for the scan (an update arrives) or the token's expiry, whichever first.
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                let wait = Duration::from_secs((expires as i64 - now).clamp(5, 30) as u64);
                let deadline = tokio::time::Instant::now() + wait;
                loop {
                    if QR_GEN.load(Ordering::SeqCst) != gen {
                        return (Ok(QrEnd::Timeout), rx);
                    }
                    let tick = tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + Duration::from_secs(1)));
                    match &mut rx {
                        Some(r) => tokio::select! {
                            u = r.recv() => match u {
                                Some(_) => break, // most likely updateLoginToken: export again
                                None => rx = None,
                            },
                            _ = tick => {}
                        },
                        None => tick.await,
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                }
            }
        }
    }
}

async fn qr_export(c: &Client, session: &FileSession, cfg: &TgConfig) -> Result<QrStep, grammers_client::InvocationError> {
    use tl::enums::auth::LoginToken as T;
    let req = tl::functions::auth::ExportLoginToken { api_id: cfg.api_id, api_hash: cfg.api_hash.clone(), except_ids: Vec::new() };
    match c.invoke(&req).await? {
        T::Token(t) => Ok(QrStep::Show(t.token, t.expires)),
        T::Success(s) => Ok(QrStep::Done(s.authorization)),
        T::MigrateTo(m) => {
            // The account lives on another DC: it becomes home, and the token is imported there.
            let _ = session.set_home_dc_id(m.dc_id).await;
            match c.invoke(&tl::functions::auth::ImportLoginToken { token: m.token }).await? {
                T::Success(s) => Ok(QrStep::Done(s.authorization)),
                T::Token(t) => Ok(QrStep::Show(t.token, t.expires)),
                T::MigrateTo(_) => Ok(QrStep::Again),
            }
        }
    }
}

/// What grammers does after a code login (private there): remember who we are and the update state.
async fn complete_login(c: &Client, session: &FileSession, auth: tl::enums::auth::Authorization) -> anyhow::Result<()> {
    let tl::enums::auth::Authorization::Authorization(x) = auth else {
        anyhow::bail!("tài khoản Telegram chưa đăng ký");
    };
    let state = c.invoke(&tl::functions::updates::GetState {}).await.ok();
    let user = grammers_client::peer::User::from_raw(c, x.user);
    if let Some(r) = user.to_ref().await.map_err(|e| anyhow::anyhow!("{e}"))? {
        session
            .cache_peer(PeerInfo::User { id: user.id().bare_id_unchecked(), auth: Some(r.auth), bot: Some(user.is_bot()), is_self: Some(true) })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    if let Some(tl::enums::updates::State::State(st)) = state {
        session
            .set_update_state(UpdateState::All(UpdatesState { pts: st.pts, qts: st.qts, date: st.date, seq: st.seq, channels: Vec::new() }))
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    Ok(())
}

fn base64url(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut s = String::with_capacity(b.len() * 4 / 3 + 3);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    s
}

/// The QR code of `text` as black modules on white, 4-module quiet zone.
fn qr_pixels(text: &str) -> Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M).ok()?;
    let w = code.width();
    let colors = code.to_colors();
    let size = (w + 8) as u32;
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(size, size);
    let px = buf.make_mut_slice();
    for y in 0..size as usize {
        for x in 0..size as usize {
            let dark = x >= 4 && y >= 4 && x < w + 4 && y < w + 4 && colors[(y - 4) * w + (x - 4)] == qrcode::Color::Dark;
            let v = if dark { 0 } else { 255 };
            px[y * size as usize + x] = slint::Rgba8Pixel { r: v, g: v, b: v, a: 255 };
        }
    }
    Some(buf)
}

#[cfg(test)]
mod qr_tests {
    #[test]
    fn base64url_matches_rfc4648() {
        assert_eq!(super::base64url(b""), "");
        assert_eq!(super::base64url(b"f"), "Zg");
        assert_eq!(super::base64url(b"fo"), "Zm8");
        assert_eq!(super::base64url(b"foo"), "Zm9v");
        assert_eq!(super::base64url(b"foob"), "Zm9vYg");
        assert_eq!(super::base64url(&[0xfb, 0xff]), "-_8");
        assert!(super::qr_pixels("tg://login?token=abc").is_some());
    }
}

// -- forum topics, raw messages ----------------------------------------------------------------

/// Extra facts about a live message that `Message` does not keep.
#[derive(Default, Clone, Copy)]
pub(crate) struct Incoming {
    /// Forum topic (None: General, or not a forum).
    pub topic: Option<i32>,
    /// We are mentioned (or replied to).
    pub mentioned: bool,
}

fn reply_topic(r: Option<&tl::enums::MessageReplyHeader>) -> Option<i32> {
    match r? {
        tl::enums::MessageReplyHeader::Header(h) if h.forum_topic => h.reply_to_top_id.or(h.reply_to_msg_id),
        _ => None,
    }
}

/// The forum topic of a raw message (None: General or not in a forum).
fn raw_topic(m: &tl::enums::Message) -> Option<i32> {
    match m {
        tl::enums::Message::Message(x) => reply_topic(x.reply_to.as_ref()),
        tl::enums::Message::Service(x) => match &x.action {
            tl::enums::MessageAction::TopicCreate(_) => Some(x.id),
            _ => reply_topic(x.reply_to.as_ref()),
        },
        tl::enums::Message::Empty(_) => None,
    }
}

fn raw_mentioned(m: &tl::enums::Message) -> bool {
    match m {
        tl::enums::Message::Message(x) => x.mentioned,
        tl::enums::Message::Service(x) => x.mentioned,
        tl::enums::Message::Empty(_) => false,
    }
}

/// The same message under another thread id (a chat ↔ one of its topics).
fn retarget(m: &Message, thread: &str) -> Message {
    if m.thread == thread {
        return m.clone();
    }
    let mut m = m.clone();
    if let Some(n) = tg_msg_number(&m.id) {
        m.id = msg_id(thread, n);
    }
    if let MessageBody::Media { items, .. } = &mut m.body {
        for i in items {
            if let Some(n) = tg_msg_number(&i.id) {
                i.id = msg_id(thread, n);
            }
        }
    }
    m.thread = thread.to_string();
    m
}

fn raw_peer_id(p: &tl::enums::Peer) -> PeerId {
    match p {
        tl::enums::Peer::User(u) => PeerId::user_unchecked(u.user_id),
        tl::enums::Peer::Chat(c) => PeerId::chat_unchecked(c.chat_id),
        tl::enums::Peer::Channel(c) => PeerId::channel_unchecked(c.channel_id),
    }
}

/// Names of the users and chats sent along with raw messages, by bot-API id.
fn names_of(users: &[tl::enums::User], chats: &[tl::enums::Chat]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for u in users {
        if let tl::enums::User::User(u) = u {
            let name = [u.first_name.as_deref(), u.last_name.as_deref()].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
            out.insert(PeerId::user_unchecked(u.id).to_string(), name);
        }
    }
    for c in chats {
        let (id, title) = match c {
            tl::enums::Chat::Chat(c) => (PeerId::chat_unchecked(c.id), c.title.clone()),
            tl::enums::Chat::Forbidden(c) => (PeerId::chat_unchecked(c.id), c.title.clone()),
            tl::enums::Chat::Channel(c) => (PeerId::channel_unchecked(c.id), c.title.clone()),
            tl::enums::Chat::ChannelForbidden(c) => (PeerId::channel_unchecked(c.id), c.title.clone()),
            _ => continue,
        };
        out.insert(id.to_string(), title);
    }
    out
}

/// A Telegram document (file, video, voice…) as a file card; opened by downloading it (`tg_open_file`).
fn file_body(thread: &str, id: i32, text: &str, name: String, size: Option<u64>) -> MessageBody {
    MessageBody::Media {
        caption: if text.is_empty() { "[Tệp]".into() } else { text.to_string() },
        items: vec![MediaInfo {
            id: msg_id(thread, id),
            kind: MediaKind::File,
            file_name: Some(name),
            size_bytes: size,
            width: None,
            height: None,
            thumb: MediaState::Failed,
            original: MediaState::Ready,
        }],
    }
}

/// A name to show and save a document under (voice notes and videos often have none).
fn file_name(name: Option<String>, mime: &str, voice: bool) -> String {
    if let Some(n) = name.filter(|n| !n.trim().is_empty()) {
        return n;
    }
    let ext = match mime {
        _ if voice => "ogg",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        "audio/mpeg" => "mp3",
        "audio/mp4" | "audio/m4a" => "m4a",
        "audio/ogg" => "ogg",
        "application/pdf" => "pdf",
        "image/gif" => "gif",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "application/zip" => "zip",
        _ => "bin",
    };
    let stem = if voice {
        "tin-nhan-thoai"
    } else if mime.starts_with("video/") {
        "video"
    } else if mime.starts_with("audio/") {
        "am-thanh"
    } else {
        "tep"
    };
    format!("{stem}.{ext}")
}

/// Where a Telegram message's file is kept once downloaded.
fn tg_file_path(id: &str, name: &str) -> std::path::PathBuf {
    let safe: String = name.chars().map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    zl_client_core::cache_dir().join("telegram").join("files").join(id.replace([':', '/'], "_")).join(safe)
}

/// Where a Telegram photo is kept (the full size; the chat shows it shrunk).
fn tg_photo_path(id: &str) -> std::path::PathBuf {
    zl_client_core::cache_dir().join("telegram").join(format!("{}.jpg", id.replace([':', '/'], "_")))
}

fn label(text: &str, what: &str) -> MessageBody {
    MessageBody::Text { text: if text.is_empty() { format!("[{what}]") } else { format!("[{what}] {text}") }, mentions: vec![] }
}

/// A raw message (messages.search, forum topics) as our Message, like `convert`.
fn convert_raw(raw: &tl::enums::Message, thread: &str, names: &HashMap<String, String>) -> Option<Message> {
    use tl::enums::MessageMedia as M;
    let (id, out, date, from, chat, text, media) = match raw {
        tl::enums::Message::Message(x) => (x.id, x.out, x.date, x.from_id.as_ref(), &x.peer_id, x.message.clone(), x.media.as_ref()),
        tl::enums::Message::Service(x) => (x.id, x.out, x.date, x.from_id.as_ref(), &x.peer_id, String::new(), None),
        tl::enums::Message::Empty(_) => return None,
    };
    let body = match (raw, media) {
        (tl::enums::Message::Service(x), _) => match &x.action {
            tl::enums::MessageAction::TopicCreate(t) => MessageBody::Text { text: format!("[Đã tạo chủ đề {}]", t.title), mentions: vec![] },
            _ => MessageBody::Unsupported { kind: "Telegram".into(), raw_json: String::new() },
        },
        (_, Some(M::Photo(_))) => MessageBody::Media {
            caption: if text.is_empty() { "[Ảnh]".into() } else { text.clone() },
            items: vec![MediaInfo {
                id: msg_id(thread, id),
                kind: MediaKind::Photo,
                file_name: None,
                size_bytes: None,
                width: None,
                height: None,
                thumb: MediaState::Ready,
                original: MediaState::Ready,
            }],
        },
        (_, Some(M::Document(d))) => {
            let doc = match &d.document {
                Some(tl::enums::Document::Document(doc)) => Some(doc),
                _ => None,
            };
            let attrs = doc.map(|d| d.attributes.as_slice()).unwrap_or(&[]);
            let sticker = attrs.iter().find_map(|a| match a {
                tl::enums::DocumentAttribute::Sticker(s) => Some(s.alt.clone()),
                _ => None,
            });
            let name = attrs.iter().find_map(|a| match a {
                tl::enums::DocumentAttribute::Filename(f) => Some(f.file_name.clone()),
                _ => None,
            });
            let voice = d.voice || attrs.iter().any(|a| matches!(a, tl::enums::DocumentAttribute::Audio(x) if x.voice));
            let mime = doc.map(|d| d.mime_type.clone()).unwrap_or_default();
            match sticker {
                Some(e) => MessageBody::Text { text: if e.is_empty() { "[Nhãn dán]".into() } else { format!("[Nhãn dán {e}]") }, mentions: vec![] },
                None => file_body(thread, id, &text, file_name(name, &mime, voice), doc.map(|d| d.size.max(0) as u64)),
            }
        }
        (_, Some(M::Poll(_))) => label(&text, "Bình chọn"),
        (_, Some(M::Contact(_))) => label("", "Danh thiếp"),
        (_, Some(M::Geo(_) | M::GeoLive(_) | M::Venue(_))) => label("", "Vị trí"),
        (_, Some(M::WebPage(_))) | (_, None) | (_, Some(M::Empty)) => MessageBody::Text { text: text.clone(), mentions: vec![] },
        (_, Some(_)) if text.is_empty() => label("", "Nội dung Telegram"),
        _ => MessageBody::Text { text: text.clone(), mentions: vec![] },
    };
    let sender = from.map(raw_peer_id).unwrap_or_else(|| raw_peer_id(chat)).to_string();
    Some(Message {
        id: msg_id(thread, id),
        thread: thread.to_string(),
        sender_name: names.get(&sender).cloned().unwrap_or_default(),
        sender,
        outgoing: out,
        ts_ms: i64::from(date) * 1000,
        body,
        reply_to: None,
        reactions: vec![],
        recalled: false,
    })
}

fn raw_messages(r: tl::enums::messages::Messages) -> (Vec<tl::enums::Message>, Vec<tl::enums::User>, Vec<tl::enums::Chat>) {
    match r {
        tl::enums::messages::Messages::Messages(x) => (x.messages, x.users, x.chats),
        tl::enums::messages::Messages::Slice(x) => (x.messages, x.users, x.chats),
        tl::enums::messages::Messages::ChannelMessages(x) => (x.messages, x.users, x.chats),
        tl::enums::messages::Messages::NotModified(_) => (Vec::new(), Vec::new(), Vec::new()),
    }
}

/// One page of a forum topic, oldest first (before message `offset` when non-zero).
async fn topic_history(c: &Client, peer: &PeerRef, topic: i32, offset: i32, thread: &str) -> Result<Vec<Message>, grammers_client::InvocationError> {
    search_raw(c, peer, Some(topic), tl::enums::MessagesFilter::InputMessagesFilterEmpty, offset, PAGE as i32, thread).await
}

/// messages.search in a chat (or one forum topic), oldest first.
async fn search_raw(
    c: &Client,
    peer: &PeerRef,
    topic: Option<i32>,
    filter: tl::enums::MessagesFilter,
    offset: i32,
    limit: i32,
    thread: &str,
) -> Result<Vec<Message>, grammers_client::InvocationError> {
    let req = tl::functions::messages::Search {
        peer: peer.into(),
        q: String::new(),
        from_id: None,
        saved_peer_id: None,
        saved_reaction: None,
        top_msg_id: topic,
        filter,
        min_date: 0,
        max_date: 0,
        offset_id: offset,
        add_offset: 0,
        limit,
        max_id: 0,
        min_id: 0,
        hash: 0,
    };
    let (msgs, users, chats) = raw_messages(c.invoke(&req).await?);
    let names = names_of(&users, &chats);
    let mut list: Vec<Message> = msgs.iter().filter_map(|m| convert_raw(m, thread, &names)).collect();
    list.sort_by_key(|m| tg_msg_number(&m.id).unwrap_or(0));
    Ok(list)
}

/// The topics of a forum (up to 100), as conversation summaries with topic thread ids.
async fn forum_topics(c: &Client, peer: &PeerRef, base: &str) -> Result<Vec<ThreadSummary>, grammers_client::InvocationError> {
    let req = tl::functions::messages::GetForumTopics { peer: peer.into(), q: None, offset_date: 0, offset_id: 0, offset_topic: 0, limit: 100 };
    let tl::enums::messages::ForumTopics::Topics(r) = c.invoke(&req).await?;
    let names = names_of(&r.users, &r.chats);
    let last: HashMap<i32, Message> = r
        .messages
        .iter()
        .filter_map(|m| convert_raw(m, base, &names))
        .filter_map(|m| Some((tg_msg_number(&m.id)?, m)))
        .collect();
    let now = util::now_ms();
    let mut out = Vec::new();
    for t in &r.topics {
        let tl::enums::ForumTopic::Topic(t) = t else { continue };
        if t.hidden && t.id != 1 {
            continue;
        }
        let m = last.get(&t.top_message);
        let muted = match &t.notify_settings {
            tl::enums::PeerNotifySettings::Settings(s) => s.mute_until.is_some_and(|u| i64::from(u) * 1000 > now),
        };
        out.push(ThreadSummary {
            id: topic_thread(base, t.id),
            name: if t.closed { format!("{} 🔒", t.title) } else { t.title.clone() },
            is_group: true,
            avatar_media: None,
            last_msg_preview: m.map(preview_of).unwrap_or_default(),
            last_msg_ts_ms: m.map(|m| m.ts_ms).unwrap_or(i64::from(t.date) * 1000),
            unread: t.unread_count.max(0) as u32,
            pinned: t.pinned,
            muted,
        });
    }
    out.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.last_msg_ts_ms.cmp(&a.last_msg_ts_ms)));
    Ok(out)
}
