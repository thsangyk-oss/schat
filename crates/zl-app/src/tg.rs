//! Telegram tab (feature "telegram", this device only): the app signs in to the user's own
//! Telegram account with MTProto (grammers) and talks to Telegram directly; the zl-sv server is
//! not involved. Telegram chats get their own folder ("Telegram") and use the same chat pane:
//! thread ids are "tg:<bot-API dialog id>", message ids "tg:<dialog>:<message id>".
//!
//! Each device has its own Telegram session (`telegram-session.json` in the config folder,
//! private) and needs the user's API id/hash from https://my.telegram.org.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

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

use crate::{on_ui, platform, util, App};

pub const PREFIX: &str = "tg:";
const PAGE: usize = 40;
const MAX_DIALOGS: usize = 300;

pub fn is_tg(id: &str) -> bool {
    id.starts_with(PREFIX)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Step {
    #[default]
    Off,
    /// Needs the API id/hash.
    Config,
    Connecting,
    Phone,
    Code,
    Password(String),
    Ready,
    Error(String),
}

#[derive(Default)]
pub(crate) struct TgUi {
    pub step: Step,
    pub client: Option<Client>,
    pub me_name: String,
    pub login: Option<Arc<LoginToken>>,
    pub password: Option<Arc<Mutex<Option<PasswordToken>>>>,
    /// Access references of the chats, by thread id.
    pub peers: HashMap<String, PeerRef>,
    pub threads: Vec<ThreadSummary>,
    pub photos_loading: std::collections::HashSet<String>,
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
            let name = d.name().map(str::to_string).filter(|n| !n.is_empty()).unwrap_or_else(|| "tệp".into());
            let what = match d.mime_type().unwrap_or("") {
                t if t.starts_with("audio/ogg") => "Tin nhắn thoại".to_string(),
                t if t.starts_with("video/") => "Video".to_string(),
                _ => format!("Tệp {name}"),
            };
            MessageBody::Text { text: if text.is_empty() { format!("[{what}]") } else { format!("[{what}] {text}") }, mentions: vec![] }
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
        self.rt.spawn(async move {
            let session = Arc::new(FileSession::load());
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
                            on_ui(move |a| a.tg_incoming(msg, name, peer_ref));
                        }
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

    fn tg_load_dialogs(&mut self) {
        let Some(c) = self.tg.client.clone() else { return };
        self.rt.spawn(async move {
            let mut it = c.iter_dialogs();
            let mut out: Vec<(ThreadSummary, PeerRef)> = Vec::new();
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
                out.push((t, d.peer_ref()));
                if out.len() >= MAX_DIALOGS {
                    break;
                }
            }
            on_ui(move |a| {
                a.tg.threads = out.iter().map(|(t, _)| t.clone()).collect();
                a.tg.peers = out.into_iter().map(|(t, r)| (t.id, r)).collect();
                a.rebuild_threads();
                if a.current.as_deref().is_some_and(is_tg) {
                    a.refresh_header();
                }
            });
        });
    }

    fn tg_incoming(&mut self, msg: Message, name: Option<String>, peer_ref: Option<PeerRef>) {
        let thread = msg.thread.clone();
        if let Some(r) = peer_ref {
            self.tg.peers.insert(thread.clone(), r);
        }
        let open = self.current.as_deref() == Some(thread.as_str());
        match self.tg.threads.iter_mut().find(|t| t.id == thread) {
            Some(t) => {
                t.last_msg_preview = preview_of(&msg);
                t.last_msg_ts_ms = msg.ts_ms;
                if !msg.outgoing && !open {
                    t.unread += 1;
                }
            }
            None => self.tg.threads.push(ThreadSummary {
                id: thread.clone(),
                name: name.clone().unwrap_or_else(|| "Telegram".into()),
                is_group: thread.contains('-'),
                avatar_media: None,
                last_msg_preview: preview_of(&msg),
                last_msg_ts_ms: msg.ts_ms,
                unread: u32::from(!msg.outgoing && !open),
                pinned: false,
                muted: false,
            }),
        }
        self.tg.threads.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.last_msg_ts_ms.cmp(&a.last_msg_ts_ms)));
        if open {
            if !self.messages.iter().any(|m| m.id == msg.id) {
                self.messages.push(msg.clone());
                self.rebuild_messages();
                self.tg_fetch_photo(&msg);
                if self.at_bottom {
                    self.scroll_to_bottom();
                }
                self.tg_mark_read();
            }
        }
        let muted = self.tg.threads.iter().find(|t| t.id == thread).is_some_and(|t| t.muted);
        if !msg.outgoing && !muted && self.settings.notify && !(open && self.window_focused()) {
            let title = self.tg.threads.iter().find(|t| t.id == thread).map(|t| t.name.clone()).or(name).unwrap_or_default();
            let body = if self.settings.preview { util::preview_plain(&msg) } else { "Tin nhắn mới".into() };
            platform::notify(&thread, &format!("✈ {title}"), &body, !self.settings.sound);
        }
        self.rebuild_threads();
    }

    /// Messages of an open Telegram chat (older than `before` when set).
    pub(crate) fn tg_load_history(&mut self, thread: String, before: Option<String>) {
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(&thread).cloned()) else {
            self.toast("Chưa kết nối Telegram".into());
            return;
        };
        let older = before.is_some();
        let offset = before.as_deref().and_then(tg_msg_number).unwrap_or(0);
        self.ui.set_loading(true);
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
            on_ui(move |a| {
                if a.current.as_deref() != Some(thread.as_str()) {
                    return;
                }
                a.ui.set_loading(false);
                if let Some(e) = err {
                    a.toast(format!("Telegram: {e}"));
                }
                a.ui.set_has_more(list.len() >= PAGE);
                let added = list.len();
                if older {
                    let mut merged = list;
                    merged.retain(|m| !a.messages.iter().any(|x| x.id == m.id));
                    merged.append(&mut a.messages);
                    a.messages = merged;
                } else {
                    a.messages = list;
                }
                a.rebuild_messages();
                for m in a.messages.clone() {
                    a.tg_fetch_photo(&m);
                }
                if older {
                    let total = a.messages.len().max(1);
                    a.ui.set_jump_center(false);
                    a.ui.set_jump_fraction(added as f32 / total as f32);
                    a.ui.set_jump_tick(a.ui.get_jump_tick().wrapping_add(1));
                } else {
                    a.scroll_to_bottom();
                    a.tg_mark_read();
                }
            });
        });
    }

    fn tg_fetch_photo(&mut self, m: &Message) {
        let MessageBody::Media { items, .. } = &m.body else { return };
        if items.first().is_none_or(|i| i.kind != MediaKind::Photo) || self.thumbs.contains_key(&m.id) {
            return;
        }
        if !self.tg.photos_loading.insert(m.id.clone()) {
            return;
        }
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(&m.thread).cloned()) else { return };
        let Some(num) = tg_msg_number(&m.id) else { return };
        let id = m.id.clone();
        let path = zl_client_core::cache_dir().join("telegram").join(format!("{}.jpg", id.replace(':', "_")));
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

    pub(crate) fn tg_send(&mut self, text: String) {
        let Some(thread) = self.current.clone() else { return };
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(&thread).cloned()) else {
            self.toast("Chưa kết nối Telegram".into());
            return;
        };
        self.ui.set_draft("".into());
        self.rt.spawn(async move {
            let res = c.send_message(peer, text.as_str()).await;
            on_ui(move |a| match res {
                Ok(m) => {
                    let msg = convert(&m, &thread);
                    a.tg_incoming(msg, None, None);
                }
                Err(e) => {
                    if a.ui.get_draft().is_empty() {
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
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(&thread).cloned()) else { return };
        self.rt.spawn(async move {
            for p in paths {
                let photo = matches!(p.extension().and_then(|e| e.to_str()).map(str::to_lowercase).as_deref(), Some("jpg" | "jpeg" | "png" | "webp"));
                let res = match c.upload_file(&p).await {
                    Ok(up) => {
                        let msg = grammers_client::message::InputMessage::new().text("");
                        let msg = if photo { msg.photo(up) } else { msg.document(up) };
                        c.send_message(peer, msg).await.map_err(|e| e.to_string())
                    }
                    Err(e) => Err(e.to_string()),
                };
                let th = thread.clone();
                on_ui(move |a| match res {
                    Ok(m) => {
                        let msg = convert(&m, &th);
                        a.tg_incoming(msg, None, None);
                    }
                    Err(e) => a.toast(format!("Telegram chưa gửi được tệp: {e}")),
                });
            }
        });
    }

    pub(crate) fn tg_mark_read(&mut self) {
        let Some(thread) = self.current.clone() else { return };
        let Some(t) = self.tg.threads.iter_mut().find(|t| t.id == thread) else { return };
        if t.unread == 0 {
            return;
        }
        t.unread = 0;
        self.rebuild_threads();
        let (Some(c), Some(peer)) = (self.tg.client.clone(), self.tg.peers.get(&thread).cloned()) else { return };
        self.rt.spawn(async move {
            let _ = c.mark_as_read(peer).await;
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
            _ => {}
        }
    }

}

thread_local! {
    static TG_UPDATES: std::cell::RefCell<Option<tokio::sync::mpsc::Receiver<grammers_client::session::updates::UpdatesLike>>> =
        const { std::cell::RefCell::new(None) };
}
