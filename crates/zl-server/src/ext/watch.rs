//! Reacting to new messages: keyword alerts in groups, auto-replies and per-thread scripts.
//! Listens to the hub's live events, so nothing in ingest has to know about it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;
use tracing::{info, warn};
use uuid::Uuid;
use zl_proto::{Event, Message, MessageBody};

use super::{args, bad, on, push};
use crate::send::{internal, ApiResult, Sender};

/// One auto-reply has to wait this long before it answers the same conversation again.
const AUTOREPLY_GAP: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WatchSettings {
    /// Words or phrases (matched without diacritics, case-insensitive).
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Also alert in 1-1 chats (default: groups only).
    #[serde(default)]
    pub include_direct: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutoReplyRule {
    /// A thread id, or empty for every 1-1 chat (groups only when named).
    #[serde(default)]
    pub thread: String,
    /// Only when the message contains this (empty: any message).
    #[serde(default)]
    pub keyword: String,
    /// The reply; with `ai` it is the instruction for the AI instead.
    #[serde(default)]
    pub reply: String,
    #[serde(default)]
    pub ai: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutoReplySettings {
    #[serde(default)]
    pub rules: Vec<AutoReplyRule>,
}

async fn load<T: Default + for<'de> Deserialize<'de>>(sender: &Sender, key: &'static str) -> T {
    let s = sender.hub.db.run(move |db| db.setting(key)).await.ok().flatten();
    s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

async fn store<T: Serialize>(sender: &Sender, key: &'static str, v: &T) -> ApiResult<()> {
    let j = serde_json::to_string(v).map_err(|e| bad(e.to_string()))?;
    sender.hub.db.run(move |db| db.set_setting(key, &j)).await.map_err(internal)
}

/// `watch.get` / `watch.set {keywords, include_direct}`.
pub async fn settings(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    if name == "watch.set" {
        let mut w: WatchSettings = args(a)?;
        w.keywords = w.keywords.into_iter().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect();
        store(sender, "ext_watch", &w).await?;
    }
    let w: WatchSettings = load(sender, "ext_watch").await;
    Ok(serde_json::to_value(w).unwrap_or_default())
}

/// `autoreply.get` / `autoreply.set {rules}`.
pub async fn autoreply_settings(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    if name == "autoreply.set" {
        let s: AutoReplySettings = args(a)?;
        store(sender, "ext_autoreply", &s).await?;
    }
    let s: AutoReplySettings = load(sender, "ext_autoreply").await;
    Ok(serde_json::to_value(s).unwrap_or_default())
}

fn text_of(m: &Message) -> String {
    match &m.body {
        MessageBody::Text { text, .. } => text.clone(),
        MessageBody::Media { caption, .. } => caption.clone(),
        MessageBody::Link { url, title, .. } => format!("{title} {url}"),
        _ => String::new(),
    }
}

/// The live loop.
pub async fn run(sender: Arc<Sender>) {
    let mut rx = sender.hub.live.subscribe();
    let mut replied: HashMap<String, Instant> = HashMap::new();
    let started = crate::db::now_ms();
    loop {
        let ev = match rx.recv().await {
            Ok((_, ev)) => ev,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        let Event::MessageNew(m) = ev else { continue };
        // Old messages arriving on reconnect are not news.
        if m.outgoing || m.recalled || m.ts_ms < started - 10 * 60_000 || m.ts_ms < crate::db::now_ms() - 30 * 60_000 {
            continue;
        }
        let text = text_of(&m);
        let is_group = sender.is_group(&m.thread).await.unwrap_or(false);
        if on("watch") && !text.is_empty() {
            watch_message(&sender, &m, &text, is_group).await;
        }
        if on("autoreply") {
            autoreply(&sender, &m, &text, is_group, &mut replied).await;
        }
        if on("scripts") {
            super::scripts::on_message(&sender, &m, &text, is_group).await;
        }
    }
}

async fn watch_message(sender: &Sender, m: &Message, text: &str, is_group: bool) {
    let w: WatchSettings = load(sender, "ext_watch").await;
    if !is_group && !w.include_direct {
        return;
    }
    let folded = zl_proto::fold(text);
    let Some(hit) = w.keywords.iter().find(|k| folded.contains(&zl_proto::fold(k))) else { return };
    let t = m.thread.clone();
    let name = sender.hub.db.run(move |db| db.thread(&t)).await.ok().flatten().map(|t| t.name).unwrap_or_default();
    info!("từ khóa \"{hit}\" xuất hiện trong {}", m.thread);
    push(
        sender,
        "watch.hit",
        json!({ "thread": m.thread, "thread_name": name, "msg_id": m.id, "keyword": hit, "sender": m.sender_name, "text": text }),
    )
    .await;
}

async fn autoreply(sender: &Sender, m: &Message, text: &str, is_group: bool, replied: &mut HashMap<String, Instant>) {
    let s: AutoReplySettings = load(sender, "ext_autoreply").await;
    let folded = zl_proto::fold(text);
    let rule = s.rules.iter().find(|r| {
        let thread_ok = if r.thread.is_empty() { !is_group } else { r.thread == m.thread };
        thread_ok && (r.keyword.trim().is_empty() || folded.contains(&zl_proto::fold(&r.keyword)))
    });
    let Some(rule) = rule else { return };
    if replied.get(&m.thread).is_some_and(|t| t.elapsed() < AUTOREPLY_GAP) {
        return;
    }
    let reply = if rule.ai {
        match super::ai::auto_reply(sender, &m.thread, &rule.reply).await {
            Ok(r) => r,
            Err(e) => {
                warn!("AI trả lời tự động lỗi: {e:#}");
                return;
            }
        }
    } else {
        rule.reply.clone()
    };
    if reply.trim().is_empty() {
        return;
    }
    replied.insert(m.thread.clone(), Instant::now());
    match sender.send_text(m.thread.clone(), Uuid::new_v4(), reply, vec![], None).await {
        Ok(_) => info!("đã tự trả lời {}", m.thread),
        Err(e) => warn!("tự trả lời lỗi: {e}"),
    }
}
