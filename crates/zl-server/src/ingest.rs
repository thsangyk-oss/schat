//! Receiving: Zalo WebSocket (+ HTTP reconciliation) → `zl.db` → live broadcast to clients.
//!
//! Every frame is written to `raw_frames` before it is parsed, so a parser gap never loses
//! data. Parsing reuses zalo-core's `chat::merge_previews` (the same path its GUI and its
//! background-account listener use). Each message not seen before becomes one `event_log` entry
//! with a new `seq`, broadcast to connected clients; duplicates from overlapping sources
//! (push, offline queue, reconciliation, our own sends echoing back) are dropped by `msg_id`.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;
use tokio::sync::{broadcast, Notify};
use tracing::{debug, info, warn};
use zalo_core::chat::{self, Thread};
use zalo_core::session::Session;
use zalo_core::socket::{self, WsEvent};
use zl_proto::{AccountState, Event, Seq};

use crate::account::ZaloAccount;
use crate::convert;
use crate::db::Db;
use crate::media::{self, MediaMode};

/// Periodic HTTP reconciliation on top of the WebSocket.
const RECONCILE_EVERY: Duration = Duration::from_secs(600);
/// Give up resolving names for new threads after this long (placeholder names are kept).
const NAME_RESOLVE_TIMEOUT: Duration = Duration::from_secs(8);

/// Shared by ingest (producer) and client connections (consumers).
pub struct Hub {
    pub db: Db,
    pub live: broadcast::Sender<(Seq, Event)>,
    /// Originals are deferred (metered network or setting); see `media::apply_policy`.
    pub thumbs_only: AtomicBool,
    /// Last network reading: 0 = not metered, 1 = metered, 2 = unknown.
    pub metered: AtomicU8,
    /// Wakes the media worker (new item, forced item, policy change).
    pub media_wake: Notify,
}

impl Hub {
    pub fn new(db: Db) -> Arc<Self> {
        let (live, _) = broadcast::channel(1024);
        Arc::new(Self {
            db,
            live,
            thumbs_only: AtomicBool::new(true),
            metered: AtomicU8::new(2),
            media_wake: Notify::new(),
        })
    }

    pub async fn media_mode(&self) -> MediaMode {
        self.db
            .run(|db| db.setting("media_mode"))
            .await
            .ok()
            .flatten()
            .and_then(|v| MediaMode::parse(&v))
            .unwrap_or(MediaMode::Auto)
    }

    /// Append a non-message event and broadcast it.
    pub async fn publish(&self, event: Event) -> Result<Seq> {
        let ev = event.clone();
        let seq = self.db.run(move |db| db.record_event(&ev)).await?;
        let _ = self.live.send((seq, event));
        Ok(seq)
    }

    /// Mark `target` recalled (someone took their message back) and tell clients.
    pub async fn apply_recall(&self, thread: &str, target: &str) -> Result<()> {
        let id = target.to_string();
        let changed = self
            .db
            .run(move |db| {
                let Some(mut msg) = db.message_proto(&id)? else { return Ok(None) };
                if msg.recalled {
                    return Ok(None);
                }
                msg.recalled = true;
                msg.body = zl_proto::MessageBody::Text { text: String::new(), mentions: vec![] };
                db.replace_proto(&msg)?;
                Ok(Some(msg.thread))
            })
            .await?;
        if let Some(t) = changed {
            let t = if t.is_empty() { thread.to_string() } else { t };
            self.publish(Event::MessageRecalled(zl_proto::MsgRef { thread: t, msg_id: target.to_string() })).await?;
        }
        Ok(())
    }

    /// Persist one upstream message and broadcast it if it is new. Returns its seq when new.
    pub async fn ingest_message(&self, thread: &Thread, m: &chat::ChatMessage) -> Result<Option<Seq>> {
        // A recall arrives as its own "chat.undo" message pointing at the original.
        if let Some(target) = undo_target(m) {
            self.apply_recall(&thread.id, &target).await?;
            return Ok(None);
        }
        let mut m = m.clone();
        if m.id.is_empty() {
            // Same fallback id as zalo-core's store, so both agree on identity.
            m.id = format!("{}_{}", thread.id, m.ts);
        }
        let mut msg = convert::message(&thread.id, &m);
        let wants = media::wanted(&m);
        let thumbs_only = self.thumbs_only.load(Ordering::Relaxed);
        media::initial_states(&mut msg, &wants, thumbs_only);
        let summary = convert::thread_summary(thread, &msg);
        let chat_json = serde_json::to_string(&m)?;
        let event_msg = msg.clone();
        let (msg_id, thread_id, kind) = (m.id.clone(), thread.id.clone(), format!("{:?}", m.kind));
        let seq = self
            .db
            .run(move |db| {
                let seq = db.record_message(&summary, &msg, &chat_json)?;
                if seq.is_some() {
                    for w in &wants {
                        let state = if w.role == "original" && thumbs_only && !w.always { "WaitingForWifi" } else { "Pending" };
                        db.enqueue_media(&msg_id, w.role, &thread_id, &kind, &w.url, w.always, state)?;
                    }
                }
                Ok(seq)
            })
            .await?;
        if let Some(seq) = seq {
            // No receiver connected is fine: clients replay from the event log.
            let _ = self.live.send((seq, Event::MessageNew(event_msg)));
            self.media_wake.notify_one();
        } else if m.kind != zalo_core::message_model::MessageKind::Unknown {
            self.upgrade_placeholder(&thread.id, &m).await?;
        }
        Ok(seq)
    }

    /// Store an old message (history from Zalo's cloud): no unread count, no event; clients see
    /// it when they load history. Returns whether it was new.
    pub async fn import_old(&self, thread_id: &str, m: &chat::ChatMessage) -> Result<bool> {
        if undo_target(m).is_some() {
            return Ok(false);
        }
        let mut m = m.clone();
        if m.id.is_empty() {
            m.id = format!("{}_{}", thread_id, m.ts);
        }
        let mut msg = convert::message(thread_id, &m);
        let wants = media::wanted(&m);
        // Old media: thumbnails now, originals on demand.
        media::initial_states(&mut msg, &wants, true);
        let chat_json = serde_json::to_string(&m)?;
        let (msg_id, thread, kind) = (m.id.clone(), thread_id.to_string(), format!("{:?}", m.kind));
        let new = self
            .db
            .run(move |db| {
                let new = db.import_message(&msg, &chat_json)?;
                if new {
                    for w in &wants {
                        let state = if w.role == "original" && !w.always { "WaitingForWifi" } else { "Pending" };
                        db.enqueue_media(&msg_id, w.role, &thread, &kind, &w.url, w.always, state)?;
                    }
                }
                Ok(new)
            })
            .await?;
        if new {
            self.media_wake.notify_one();
        }
        Ok(new)
    }

    /// A message we stored as a placeholder (our own send: zalo-core's local echo has kind
    /// "unknown") arrived again in full, e.g. Zalo's 501/521 echo: store the full one, fetch its
    /// media and tell clients.
    pub async fn upgrade_placeholder(&self, thread: &str, m: &chat::ChatMessage) -> Result<bool> {
        let id = m.id.clone();
        let stored = self.db.run(move |db| db.chat_json(&id)).await?;
        let weak = stored
            .as_deref()
            .and_then(|j| serde_json::from_str::<Value>(j).ok())
            .is_some_and(|v| v.get("kind").and_then(Value::as_str) == Some("unknown"));
        if !weak {
            return Ok(false);
        }
        let mut msg = convert::message(thread, m);
        let wants = media::wanted(m);
        let thumbs_only = self.thumbs_only.load(Ordering::Relaxed);
        media::initial_states(&mut msg, &wants, thumbs_only);
        let chat_json = serde_json::to_string(m)?;
        let (stored_msg, msg_id, thread_id, kind) = (msg.clone(), m.id.clone(), thread.to_string(), format!("{:?}", m.kind));
        self.db
            .run(move |db| {
                db.replace_message(&stored_msg, &chat_json)?;
                for w in &wants {
                    let state = if w.role == "original" && thumbs_only && !w.always { "WaitingForWifi" } else { "Pending" };
                    db.enqueue_media(&msg_id, w.role, &thread_id, &kind, &w.url, w.always, state)?;
                }
                Ok(())
            })
            .await?;
        self.publish(Event::MessageUpdated(msg)).await?;
        self.media_wake.notify_one();
        Ok(true)
    }
}

/// Original message id of a `chat.undo` (recall) message.
pub fn undo_target(m: &chat::ChatMessage) -> Option<String> {
    let f = &m.wire_ref.fields;
    if f.get("msgType").and_then(Value::as_str) != Some("chat.undo") {
        return None;
    }
    let content = f.get("content")?;
    let content = match content {
        Value::String(s) => serde_json::from_str(s).ok()?,
        v => v.clone(),
    };
    match content.get("globalMsgId")? {
        Value::String(s) if !s.is_empty() && s != "0" => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Recalls stored as plain messages by earlier versions: apply them and hide the stand-ins.
async fn fix_stored_undos(hub: &Hub) -> Result<()> {
    let rows = hub.db.run(|db| db.undo_messages()).await?;
    for (id, thread, json) in rows {
        let Ok(m) = serde_json::from_str::<chat::ChatMessage>(&json) else { continue };
        let Some(target) = undo_target(&m) else { continue };
        hub.apply_recall(&thread, &target).await?;
        let i = id.clone();
        if hub.db.run(move |db| db.delete_for_me(&i)).await? {
            hub.publish(Event::MessageDeleted(zl_proto::MsgRef { thread, msg_id: id })).await?;
        }
    }
    Ok(())
}

/// Call log entries stored before calls were modelled showed up as unsupported links.
/// Photos we sent that were stored as "unknown" placeholders (before placeholders were
/// upgraded): they carry the image URL, so make them photos.
async fn fix_own_placeholders(hub: &Hub) -> Result<()> {
    let rows = hub.db.run(|db| db.unknown_own_messages()).await?;
    let mut fixed = 0;
    for (thread, json) in rows {
        let Ok(mut m) = serde_json::from_str::<chat::ChatMessage>(&json) else { continue };
        if !crate::send::looks_like_sent_photo(&m) {
            continue;
        }
        m.kind = zalo_core::message_model::MessageKind::Photo;
        if hub.upgrade_placeholder(&thread, &m).await? {
            fixed += 1;
        }
    }
    if fixed > 0 {
        info!(fixed, "đã sửa ảnh tự gửi bị lưu thiếu");
    }
    Ok(())
}

/// Poll events stored before polls were modelled: give them their poll body.
async fn fix_stored_polls(hub: &Hub) -> Result<()> {
    let rows = hub.db.run(|db| db.poll_messages()).await?;
    let mut fixed = 0;
    for (mut msg, json) in rows {
        let Ok(m) = serde_json::from_str::<chat::ChatMessage>(&json) else { continue };
        let Some(poll) = crate::convert::poll_ref(&m) else { continue };
        let body = poll.to_body();
        if msg.body == body || msg.recalled {
            continue;
        }
        msg.body = body;
        let m2 = msg.clone();
        hub.db.run(move |db| db.replace_proto(&m2)).await?;
        hub.publish(Event::MessageUpdated(msg)).await?;
        fixed += 1;
    }
    if fixed > 0 {
        info!(fixed, "đã chuyển tin bình chọn cũ sang dạng bình chọn");
    }
    Ok(())
}

async fn fix_stored_calls(hub: &Hub) -> Result<()> {
    let rows = hub.db.run(|db| db.call_log_messages()).await?;
    let mut fixed = 0;
    for (mut msg, json) in rows {
        let Ok(m) = serde_json::from_str::<chat::ChatMessage>(&json) else { continue };
        let Some(call) = crate::convert::call_info(&m) else { continue };
        let body = call.to_body();
        if msg.body == body {
            continue;
        }
        msg.body = body;
        let m2 = msg.clone();
        hub.db.run(move |db| db.replace_proto(&m2)).await?;
        hub.publish(Event::MessageUpdated(msg)).await?;
        fixed += 1;
    }
    if fixed > 0 {
        info!(fixed, "đã chuyển tin cuộc gọi cũ sang dạng cuộc gọi");
    }
    Ok(())
}

/// Contact cards stored before they were understood (as links showing raw JSON).
async fn fix_stored_contacts(hub: &Hub) -> Result<()> {
    let rows = hub.db.run(|db| db.contact_card_messages()).await?;
    let mut fixed = 0;
    for (mut msg, json) in rows {
        let Ok(m) = serde_json::from_str::<chat::ChatMessage>(&json) else { continue };
        let Some(card) = crate::convert::contact_card(&m) else { continue };
        let body = card.to_body();
        if msg.body == body || msg.recalled {
            continue;
        }
        msg.body = body;
        let m2 = msg.clone();
        hub.db.run(move |db| db.replace_proto(&m2)).await?;
        hub.publish(Event::MessageUpdated(msg)).await?;
        fixed += 1;
    }
    if fixed > 0 {
        info!(fixed, "đã chuyển danh thiếp cũ sang dạng danh thiếp");
    }
    Ok(())
}

/// Reactions by anyone (including this account from another device), from `chat.reaction`
/// frames. Zalo replays its reaction queues, so each event is applied once by id.
async fn apply_reactions(hub: &Hub, me: &str, payload: &Value) {
    let node = payload.get("data").unwrap_or(payload);
    let parsed;
    let node = match node {
        Value::String(s) => {
            parsed = serde_json::from_str::<Value>(s).unwrap_or(Value::Null);
            parsed.get("data").unwrap_or(&parsed)
        }
        v => v,
    };
    for ev in zalo_core::reactions::parse_reaction_events(node) {
        let msg_id = if ev.message_id.is_empty() { ev.client_message_id.clone() } else { ev.message_id.clone() };
        let event_id = if ev.event_id.is_empty() { format!("{}:{}:{}", msg_id, ev.sender_id, ev.ts) } else { ev.event_id.clone() };
        let mine = ev.sender_id == me;
        let reaction = (ev.r_type != -1).then(|| ev.emoji.clone());
        let res = hub
            .db
            .run(move |db| {
                if !db.reaction_event_new(&event_id)? {
                    return Ok(None);
                }
                db.apply_reaction(&msg_id, &ev.sender_id, reaction.as_deref(), mine)
            })
            .await;
        match res {
            Ok(Some(msg)) => {
                let r = zl_proto::MsgRef { thread: msg.thread.clone(), msg_id: msg.id.clone() };
                let _ = hub.publish(Event::ReactionsChanged { msg: r, reactions: msg.reactions }).await;
            }
            Ok(None) => {}
            Err(e) => warn!("không áp được reaction: {e:#}"),
        }
    }
}

/// "Someone is typing" controls → ephemeral events (seq 0, not logged).
fn forward_typing(hub: &Hub, me: &str, payload: &Value) {
    let node = payload.get("data").unwrap_or(payload);
    let parsed;
    let node = match node {
        Value::String(s) => {
            parsed = serde_json::from_str::<Value>(s).unwrap_or(Value::Null);
            parsed.get("data").unwrap_or(&parsed)
        }
        v => v,
    };
    for a in node.get("actions").and_then(Value::as_array).into_iter().flatten() {
        if a.get("act_type").and_then(Value::as_str) != Some("typing") {
            continue;
        }
        // `data` is a JSON object body without its braces.
        let raw = a.get("data").and_then(Value::as_str).unwrap_or("").trim();
        let body = if raw.starts_with('{') { raw.to_string() } else { format!("{{{raw}}}") };
        let Ok(d) = serde_json::from_str::<Value>(&body) else { continue };
        let get = |k: &str| d.get(k).and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string())));
        let Some(uid) = get("uid") else { continue };
        if uid == me {
            continue;
        }
        let thread = get("gid").unwrap_or_else(|| uid.clone());
        let _ = hub.live.send((0, Event::Typing { thread, user: uid }));
    }
}

/// Pinned/muted state and avatars, kept in step with Zalo (run at connect and every reconcile).
pub async fn sync_thread_meta(hub: &Hub, session: &Session) {
    let rows = match hub.db.run(|db| db.thread_flags()).await {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut shells: Vec<Thread> =
        rows.iter().map(|(id, g, ..)| Thread { id: id.clone(), is_group: *g, ..Default::default() }).collect();
    let pins = chat::get_pinned(session).await.map(|r| chat::parse_pinned_conversations(&r));
    let mutes = chat::get_mute_conversations(session).await;
    if let Ok(p) = &pins {
        chat::apply_pinned_threads(&mut shells, p);
    }
    if let Ok(m) = &mutes {
        zalo_core::unread::merge_mute_metadata(&mut shells, m);
    }
    let mut changed: Vec<String> = Vec::new();
    for (t, (id, _, pinned, muted, _)) in shells.iter().zip(rows.iter()) {
        let mut flags = Vec::new();
        if pins.is_ok() && t.presentation.pinned != *pinned {
            flags.push(("pinned", t.presentation.pinned));
        }
        if mutes.is_ok() && t.presentation.muted != *muted {
            flags.push(("muted", t.presentation.muted));
        }
        for (flag, v) in flags {
            let i = id.clone();
            if hub.db.run(move |db| db.set_thread_flag(&i, flag, v)).await.unwrap_or(false) && !changed.contains(id) {
                changed.push(id.clone());
            }
        }
    }
    // Avatars (and real names) for threads that have none yet.
    let users: Vec<String> = rows.iter().filter(|r| !r.1 && r.4.is_none()).map(|r| r.0.clone()).collect();
    let groups: Vec<String> = rows.iter().filter(|r| r.1 && r.4.is_none()).map(|r| r.0.clone()).collect();
    let mut profiles: Vec<(String, Option<String>, Option<String>)> = Vec::new();
    for chunk in users.chunks(50) {
        if let Ok(map) = chat::get_mini_profiles(session, chunk).await {
            for (uid, p) in map {
                let name = ["displayName", "zaloName"].iter().find_map(|k| p.get(*k).and_then(Value::as_str)).map(str::to_string);
                let avatar = p.get("avatar").and_then(Value::as_str).filter(|a| a.starts_with("http")).map(str::to_string);
                profiles.push((uid, name, avatar));
            }
        }
    }
    for chunk in groups.chunks(50) {
        if let Ok((map, _)) = chat::fetch_group_profiles(session, chunk).await {
            for (gid, info) in map {
                let name = info.get("name").and_then(Value::as_str).map(str::to_string);
                let avatar = ["fullAvt", "avt"]
                    .iter()
                    .find_map(|k| info.get(*k).and_then(Value::as_str))
                    .filter(|a| a.starts_with("http") && !a.ends_with("/default"))
                    .map(str::to_string);
                profiles.push((gid, name, avatar));
            }
        }
    }
    for (id, name, avatar) in profiles {
        let i = id.clone();
        // Only fill a name the thread does not have; never override a real one with a profile name.
        let updated = hub
            .db
            .run(move |db| {
                let has_name = db.thread(&i)?.is_some_and(|t| !t.name.is_empty() && !t.name.chars().all(|c| c.is_ascii_digit()));
                db.set_thread_profile(&i, if has_name { None } else { name.as_deref() }, avatar.as_deref())
            })
            .await
            .unwrap_or(false);
        if updated && !changed.contains(&id) {
            changed.push(id);
        }
    }
    for id in changed {
        if let Ok(Some(t)) = hub.db.run(move |db| db.thread(&id)).await {
            let _ = hub.publish(Event::ThreadUpdated(t)).await;
        }
    }
}

/// Runs for the whole process: listens while the account is online, idles otherwise.
pub async fn run(hub: Arc<Hub>, account: Arc<ZaloAccount>) {
    let mut view = account.subscribe();
    loop {
        // Wait until signed in.
        while view.borrow_and_update().state != AccountState::Online {
            if view.changed().await.is_err() {
                return;
            }
        }
        let session = account.session().await;
        info!("bắt đầu nhận tin qua WebSocket Zalo");
        tokio::select! {
            res = listen(&hub, &account, session) => {
                if let Err(e) = res {
                    warn!("ngừng nhận tin: {e:#}");
                }
            }
            _ = wait_until_not_online(&mut view) => {
                info!("tài khoản không còn đăng nhập; dừng nhận tin");
            }
        }
        // Do not spin if listen() ended on its own while still online.
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn wait_until_not_online(view: &mut tokio::sync::watch::Receiver<crate::account::AccountView>) {
    loop {
        if view.changed().await.is_err() || view.borrow_and_update().state != AccountState::Online {
            return;
        }
    }
}

/// `(thread, last read msg id)` from a frame's `data.clearUnreads` (cmd 504 for 1-1, 524 for
/// groups): Zalo tells every device of the account that a conversation was read on one of them.
pub fn clear_unreads(payload: &Value) -> Vec<(String, String)> {
    let s = |v: Option<&Value>| v.and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_i64().map(|n| n.to_string()))).unwrap_or_default();
    payload
        .get("data")
        .and_then(|d| d.get("clearUnreads"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|i| (s(i.get("idTo")), s(i.get("lastMsgId"))))
                .filter(|(t, _)| !t.is_empty() && t != "-1" && t != "0")
                .collect()
        })
        .unwrap_or_default()
}

/// The user read `thread` up to `last` elsewhere: clear our unread count unless a newer
/// message came after it.
async fn apply_read_elsewhere(hub: &Arc<Hub>, thread: String, last: String) {
    let (t, l) = (thread.clone(), last.clone());
    let res = hub
        .db
        .run(move |db| {
            let Some(summary) = db.thread(&t)? else { return Ok(None) };
            if summary.unread == 0 {
                return Ok(None);
            }
            // Message ids grow over time: a newer incoming message stays unread.
            let (newest, _) = db.history(&t, None, 1)?;
            let newer = newest.first().is_some_and(|m| !m.outgoing && id_num(&m.id) > id_num(&l) && id_num(&l) > 0);
            if newer {
                return Ok(None);
            }
            db.mark_read(&t, &l).map(Some)
        })
        .await;
    match res {
        Ok(Some(seq)) => {
            debug!(thread, "đã đọc trên thiết bị khác");
            let _ = hub.live.send((seq, Event::ReadUpTo { thread, msg: last }));
        }
        Ok(None) => {}
        Err(e) => warn!("không áp được trạng thái đã đọc: {e:#}"),
    }
}

fn id_num(id: &str) -> u64 {
    id.parse().unwrap_or(0)
}

/// Reads done on other devices while we did not handle them yet (before this was added, or
/// frames from the last week): apply the newest per thread.
async fn fix_read_elsewhere(hub: &Arc<Hub>) -> Result<()> {
    let since = chrono_like_now_ms() - 7 * 24 * 3600 * 1000;
    let frames = hub.db.run(move |db| db.frames_with(&[504, 524], since)).await?;
    let mut newest: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for payload in frames {
        let Ok(v) = serde_json::from_str::<Value>(&payload) else { continue };
        for (t, l) in clear_unreads(&v) {
            let e = newest.entry(t).or_default();
            if id_num(&l) >= id_num(e) {
                *e = l;
            }
        }
    }
    for (t, l) in newest {
        apply_read_elsewhere(hub, t, l).await;
    }
    Ok(())
}

fn chrono_like_now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Nicknames the user gave contacts in Zalo: thread names show them (see `THREAD_COLS`).
async fn refresh_aliases(hub: &Arc<Hub>, session: &Session) -> Result<()> {
    let list = crate::zapi::alias_list(session).await?;
    let n = list.len();
    let changed = hub.db.run(move |db| db.set_aliases(&list)).await?;
    for uid in &changed {
        let id = uid.clone();
        if let Some(t) = hub.db.run(move |db| db.thread(&id)).await? {
            hub.publish(Event::ThreadUpdated(t)).await?;
        }
    }
    info!(aliases = n, changed = changed.len(), "đã đồng bộ biệt danh");
    Ok(())
}

async fn listen(hub: &Arc<Hub>, account: &ZaloAccount, session: Session) -> Result<()> {
    // Diagnostics: ZL_PROBE_FRIEND=<uid> logs the name fields Zalo's friend list has for one user.
    if let Ok(uid) = std::env::var("ZL_PROBE_FRIEND") {
        match crate::zapi::friends_raw(&session).await {
            Ok(list) => {
                let hit = list.iter().find(|f| f.get("userId").map(|v| v.to_string().trim_matches('"') == uid).unwrap_or(false));
                let names: Vec<String> = hit
                    .and_then(Value::as_object)
                    .map(|o| o.iter().filter(|(k, _)| k.to_lowercase().contains("name") || k.to_lowercase().contains("alias")).map(|(k, v)| format!("{k}={v}")).collect())
                    .unwrap_or_default();
                info!(friends = list.len(), found = hit.is_some(), ?names, "thăm dò bạn bè");
            }
            Err(e) => warn!("thăm dò bạn bè lỗi: {e:#}"),
        }
    }
    if let Err(e) = refresh_aliases(hub, &session).await {
        warn!("không lấy được biệt danh: {e:#}");
    }
    if let Err(e) = fix_read_elsewhere(hub).await {
        warn!("không áp được trạng thái đã đọc cũ: {e:#}");
    }
    if let Err(e) = fix_stored_undos(hub).await {
        warn!("không xử lý được tin thu hồi cũ: {e:#}");
    }
    if let Err(e) = fix_own_placeholders(hub).await {
        warn!("không sửa được ảnh tự gửi: {e:#}");
    }
    if let Err(e) = fix_stored_polls(hub).await {
        warn!("không xử lý được tin bình chọn cũ: {e:#}");
    }
    // Diagnostics: ZL_PROBE_POLL=<poll id> reads one poll at start (read-only) and logs a summary.
    if let Some(id) = std::env::var("ZL_PROBE_POLL").ok().and_then(|v| v.parse::<i64>().ok()) {
        match crate::zapi::poll_detail(&session, id).await {
            Ok(v) => {
                let me = session.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
                let p = crate::zapi::parse_poll(&v, &me);
                let keys: Vec<String> = v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
                info!(poll = id, options = p.options.len(), voters = p.voters, closed = p.closed, ?keys, "thăm dò bình chọn: OK");
            }
            Err(e) => warn!(poll = id, "thăm dò bình chọn lỗi: {e:#}"),
        }
    }
    if let Err(e) = fix_stored_calls(hub).await {
        warn!("không chuyển được tin cuộc gọi cũ: {e:#}");
    }
    if let Err(e) = fix_stored_contacts(hub).await {
        warn!("không chuyển được danh thiếp cũ: {e:#}");
    }
    let mut known = known_threads(hub).await?;
    // Resume Zalo's offline queues where the last run durably stopped.
    let cursors = hub.db.run(|db| db.load_cursors()).await?;
    info!(queues = cursors.len(), "tiếp tục hàng đợi offline từ cursor đã lưu");
    replay_unparsed(hub, &session, &mut known).await?;
    let mut events = socket::spawn_with_cursors(session.clone(), cursors);
    let mut reconcile = tokio::time::interval(RECONCILE_EVERY);
    reconcile.tick().await; // the first reconcile runs on AUTHEN instead

    loop {
        tokio::select! {
            ev = events.recv() => {
                let Some(ev) = ev else { anyhow::bail!("WebSocket task ended") };
                handle_frame(hub, account, &session, &mut known, ev).await;
            }
            _ = reconcile.tick() => {
                reconcile_recent(hub, account, &session, &mut known).await;
            }
        }
    }
}

async fn handle_frame(hub: &Arc<Hub>, account: &ZaloAccount, session: &Session, known: &mut Vec<Thread>, ev: WsEvent) {
    match ev.cmd {
        // The AUTHEN payload carries this connection's cipher key: never persist it.
        socket::CMD_AUTHEN => {
            info!("WebSocket Zalo đã xác thực");
            reconcile_recent(hub, account, session, known).await;
            return;
        }
        socket::CMD_PING => return,
        _ => {}
    }
    // Call invites/answers ride along in the same frames.
    if let Some(calls) = crate::calls::Calls::get() {
        calls.on_ws_payload(&ev.payload);
    }
    // Async file uploads (our own SendAttachments) wait for their `file_done` control event.
    chat::dispatch_file_done_controls(ev.payload.get("data").unwrap_or(&ev.payload));
    let (cmd, sub_cmd) = (ev.cmd, ev.sub_cmd);
    let text = ev.payload.to_string();
    let cursor = ev.cursor.clone();
    // The raw frame and the queue cursor it advances commit together: after a crash the next
    // run resumes exactly after the last frame that is on disk.
    let stored = hub
        .db
        .run(move |db| db.insert_raw_frame(cmd, sub_cmd, &text, cursor.as_ref()))
        .await;
    let frame_id = match stored {
        Ok(id) => Some(id),
        Err(e) => {
            warn!("không ghi được frame thô {cmd}_{sub_cmd}: {e:#}");
            None
        }
    };
    if ev.is_chat_ish() {
        let n = ingest_payload(hub, session, known, &ev.payload).await;
        debug!(cmd, sub_cmd, new = n, "frame tin nhắn");
    }
    let me = session.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
    if zalo_core::reactions::payload_mentions_reaction(&ev.payload) {
        apply_reactions(hub, &me, &ev.payload).await;
    }
    if ev.cmd == socket::CMD_CTRL_ACTION {
        forward_typing(hub, &me, &ev.payload);
    }
    // Read on another device of this account (the phone's Zalo app): 504/524 `clearUnreads`.
    for (thread, last) in clear_unreads(&ev.payload) {
        apply_read_elsewhere(hub, thread, last).await;
    }
    if let Some(id) = frame_id {
        let _ = hub.db.run(move |db| db.mark_parsed(id)).await;
    }
}

/// Parse frames a previous run stored but did not finish parsing (crash in between).
async fn replay_unparsed(hub: &Arc<Hub>, session: &Session, known: &mut Vec<Thread>) -> Result<()> {
    let frames = hub.db.run(|db| db.unparsed_frames()).await?;
    if frames.is_empty() {
        return Ok(());
    }
    info!(frames = frames.len(), "tách lại các frame chưa xử lý");
    for (id, cmd, sub_cmd, payload) in frames {
        let ev = WsEvent { cmd, sub_cmd, version: 0, payload: serde_json::from_str(&payload).unwrap_or(Value::Null), cursor: None };
        if ev.is_chat_ish() {
            ingest_payload(hub, session, known, &ev.payload).await;
        }
        hub.db.run(move |db| db.mark_parsed(id)).await?;
    }
    Ok(())
}

/// Fold one upstream payload (WS frame or HTTP response) into stored messages.
/// Returns how many messages were new.
async fn ingest_payload(hub: &Arc<Hub>, session: &Session, known: &mut Vec<Thread>, payload: &Value) -> usize {
    let mut touched = known.clone();
    chat::merge_previews(&mut touched, payload);
    touched.retain(|t| !t.messages.is_empty());
    if touched.is_empty() {
        return 0;
    }
    if touched.iter().any(|t| !known.iter().any(|k| k.id == t.id)) {
        let _ = tokio::time::timeout(NAME_RESOLVE_TIMEOUT, chat::resolve_thread_names(session, &mut touched)).await;
    }
    let mut new = 0;
    for t in &touched {
        let mut msgs: Vec<_> = t.messages.iter().filter(|m| m.text != "sendBubbleMessage").collect();
        msgs.sort_by_key(|m| m.ts);
        for m in msgs {
            match hub.ingest_message(t, m).await {
                Ok(Some(_)) => new += 1,
                Ok(None) => {}
                Err(e) => warn!(thread = %t.id, msg = %m.id, "không lưu được tin: {e:#}"),
            }
        }
        match known.iter_mut().find(|k| k.id == t.id) {
            Some(k) if !t.name.is_empty() => k.name = t.name.clone(),
            Some(_) => {}
            None => {
                let mut shell = t.clone();
                shell.messages.clear();
                known.push(shell);
            }
        }
    }
    if new > 0 {
        info!("đã lưu {new} tin mới");
    }
    new
}

/// Pull the latest message of every recent conversation over HTTP and fold it in, to catch
/// anything the socket missed while it was down.
async fn reconcile_recent(hub: &Arc<Hub>, account: &ZaloAccount, session: &Session, known: &mut Vec<Thread>) {
    match chat::get_last_msgs(session, &[]).await {
        Ok(resp) => {
            let n = ingest_payload(hub, session, known, &resp).await;
            info!("đối soát HTTP xong: {n} tin mới");
            sync_thread_meta(hub, session).await;
        }
        Err(e) => {
            warn!("đối soát HTTP thất bại: {}", zalo_core::session::redact_secret(&format!("{e:#}")));
            if is_auth_error(&e) {
                account.on_auth_error().await;
            }
        }
    }
}

/// Zalo's "session gone" codes (600 / -102).
pub fn is_auth_error(e: &anyhow::Error) -> bool {
    e.downcast_ref::<zalo_core::session::SessionError>()
        .is_some_and(|se| zalo_core::session::AUTH_ERROR_CODES.contains(&se.code))
}

/// Thread shells (id, name, group flag) already known, so frames get proper names.
async fn known_threads(hub: &Arc<Hub>) -> Result<Vec<Thread>> {
    let summaries = hub.db.run(|db| db.threads(0, 100_000)).await?;
    Ok(summaries
        .into_iter()
        .map(|s| Thread { id: s.id, name: s.name, is_group: s.is_group, ..Default::default() })
        .collect())
}

#[cfg(test)]
mod read_elsewhere_tests {
    #[test]
    fn parses_clear_unreads() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"data":{"clearUnreads":[{"idTo":"-1","isGroup":0,"lastMsgId":"1"},{"idTo":"8988","isGroup":1,"lastMsgId":"8563084344662"},{"idTo":42,"lastMsgId":7}]}}"#,
        )
        .unwrap();
        assert_eq!(
            super::clear_unreads(&v),
            vec![("8988".to_string(), "8563084344662".to_string()), ("42".to_string(), "7".to_string())]
        );
    }
}
