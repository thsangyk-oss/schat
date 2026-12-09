//! Extension features (protocol v10): every feature is reached through one command,
//! `Command::Ext { name: "<feature>.<action>", args: JSON }`, answered with `RespData::Json`, and
//! pushes changes as `Event::Ext { name, json }`. Each feature can be switched off from the app
//! (Settings → Tính năng mở rộng); the switches live here, on the server, so every device
//! shares them and features that run in the background obey them too.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tracing::warn;
use zl_proto::{ApiError, Event, RespData};

use crate::config::AiConfig;
use crate::send::{internal, ApiResult, Sender};

pub mod ai;
mod doc_extract;
mod docs;
pub mod history;
pub mod jobs;
pub mod mcp;
mod notes;
mod pcimport;
mod scripts;
mod search;
mod social;
mod voice;
pub mod watch;

/// Every feature with its default state. Features that act on their own (automation, privacy,
/// AI) start off; the rest start on.
pub const FEATURES: &[(&str, bool)] = &[
    ("history", true),
    ("pcimport", true),
    ("schedule", true),
    ("reminder", true),
    ("voice", true),
    ("presence", true),
    ("edit", true),
    ("linkpreview", true),
    ("friends", true),
    ("hidden", false),
    ("privacy_seen", false),
    ("privacy_typing", false),
    ("stickersuggest", true),
    ("drafts", true),
    ("saved", true),
    ("groupnote", true),
    ("advsearch", true),
    ("watch", false),
    ("groupcall", true),
    ("docpreview", true),
    ("ai", false),
    ("translate", false),
    ("autoreply", false),
    ("mcp", false),
    ("scripts", false),
    ("vanish", false),
    ("groupstats", true),
    ("pwlogin", false),
];

static FLAGS: RwLock<Option<HashMap<String, bool>>> = RwLock::new(None);
static AI: OnceLock<Option<AiConfig>> = OnceLock::new();

/// Whether a feature is on.
pub fn on(key: &str) -> bool {
    if let Some(v) = FLAGS.read().ok().and_then(|f| f.as_ref().and_then(|m| m.get(key).copied())) {
        return v;
    }
    FEATURES.iter().find(|(k, _)| *k == key).map(|(_, d)| *d).unwrap_or(false)
}

fn flags_json() -> Value {
    let map: serde_json::Map<String, Value> = FEATURES.iter().map(|(k, _)| (k.to_string(), Value::Bool(on(k)))).collect();
    json!({ "flags": map, "ai_configured": ai_config().is_some() })
}

pub(crate) fn ai_config() -> Option<&'static AiConfig> {
    AI.get().and_then(|c| c.as_ref())
}

/// Load the switches and start the background parts (scheduled sends, reminders, keyword
/// watch, auto-reply, scripts, vanishing messages).
pub async fn start(sender: Arc<Sender>, ai: Option<AiConfig>) {
    let _ = AI.set(ai);
    let db = sender.hub.db.clone();
    if let Err(e) = db.run(|db| db.init_ext()).await {
        warn!("không tạo được bảng ext_items: {e:#}");
    }
    let stored = db.run(|db| db.setting("features")).await.ok().flatten();
    let map: HashMap<String, bool> = stored.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    *FLAGS.write().unwrap() = Some(map);
    tokio::spawn(jobs::run(sender.clone()));
    tokio::spawn(watch::run(sender.clone()));
}

pub(crate) fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::Internal(msg.into())
}

pub(crate) fn args<T: DeserializeOwned>(v: &Value) -> ApiResult<T> {
    serde_json::from_value(v.clone()).map_err(|e| bad(format!("tham số không hợp lệ: {e}")))
}

fn need(key: &str) -> ApiResult<()> {
    if on(key) {
        Ok(())
    } else {
        Err(bad("Tính năng này đang tắt (Cài đặt → Tính năng mở rộng)"))
    }
}

/// Tell every device about a change.
pub(crate) async fn push(sender: &Sender, name: &str, payload: Value) {
    let ev = Event::Ext { name: name.to_string(), json: payload.to_string() };
    if let Err(e) = sender.hub.publish(ev).await {
        warn!("không phát được sự kiện {name}: {e:#}");
    }
}

/// `Command::Ext`.
pub async fn handle(sender: &Arc<Sender>, name: &str, args_json: &str) -> ApiResult<RespData> {
    let a: Value = if args_json.trim().is_empty() { Value::Null } else { serde_json::from_str(args_json).map_err(|e| bad(e.to_string()))? };
    let feature = name.split('.').next().unwrap_or("");
    let out = match feature {
        "features" => features(sender, name, &a).await?,
        "presence" => {
            need("presence")?;
            social::presence(sender, &a).await?
        }
        "friends" => {
            need("friends")?;
            social::friends(sender, name, &a).await?
        }
        "hidden" => {
            need("hidden")?;
            social::hidden(sender, name, &a).await?
        }
        "link" => {
            need("linkpreview")?;
            social::link_preview(sender, &a).await?
        }
        "stickers" => {
            need("stickersuggest")?;
            social::sticker_keywords(sender).await?
        }
        "edit" => {
            need("edit")?;
            social::edit(sender, &a).await?
        }
        "drafts" => {
            need("drafts")?;
            notes::drafts(sender, name, &a).await?
        }
        "saved" => {
            need("saved")?;
            notes::saved(sender, name, &a).await?
        }
        "note" => {
            need("groupnote")?;
            notes::group_note(sender, name, &a).await?
        }
        "schedule" => {
            need("schedule")?;
            jobs::schedule(sender, name, &a).await?
        }
        "reminder" => {
            need("reminder")?;
            jobs::reminder(sender, name, &a).await?
        }
        "vanish" => {
            need("vanish")?;
            jobs::vanish(sender, name, &a).await?
        }
        "search" => {
            need("advsearch")?;
            search::advanced(sender, &a).await?
        }
        "stats" => {
            need("groupstats")?;
            search::group_stats(sender, &a).await?
        }
        "watch" => watch::settings(sender, name, &a).await?,
        "autoreply" => watch::autoreply_settings(sender, name, &a).await?,
        "scripts" => scripts::settings(sender, name, &a).await?,
        "voice" => {
            need("voice")?;
            voice::send(sender, &a).await?
        }
        "doc" => {
            need("docpreview")?;
            docs::preview(sender, &a).await?
        }
        "history" => {
            need("history")?;
            history::command(sender, name, &a).await?
        }
        "pcimport" => {
            need("pcimport")?;
            pcimport::run(sender, &a).await?
        }
        "ai" => {
            need("ai")?;
            ai::command(sender, name, &a).await?
        }
        "mcp" => {
            need("mcp")?;
            let token = mcp::token().map_err(|e| bad(e.to_string()))?;
            json!({ "token": token, "url": "http://127.0.0.1:7788/mcp" })
        }
        "translate" => {
            need("translate")?;
            ai::translate(&a).await?
        }
        "telegram" => telegram_api(sender, name, &a).await?,
        _ => return Err(bad(format!("không có tính năng {name}"))),
    };
    Ok(RespData::Json(out.to_string()))
}

/// The Telegram API ID/hash, entered once on one device and fetched by the others (the
/// Telegram connection itself stays on each device; only this pair is shared).
async fn telegram_api(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    let db = sender.hub.db.clone();
    if name == "telegram.set" {
        let id = a.get("api_id").and_then(Value::as_i64).unwrap_or(0);
        let hash = a.get("api_hash").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if id <= 0 || hash.len() < 16 || !hash.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(bad("API ID/hash không hợp lệ"));
        }
        let saved = json!({ "api_id": id, "api_hash": hash }).to_string();
        db.run(move |db| db.set_setting("telegram_api", &saved)).await.map_err(internal)?;
    }
    let stored = db.run(|db| db.setting("telegram_api")).await.map_err(internal)?;
    Ok(stored.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null))
}

async fn features(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    if name == "features.set" {
        #[derive(serde::Deserialize)]
        struct Set {
            key: String,
            on: bool,
        }
        let s: Set = args(a)?;
        if !FEATURES.iter().any(|(k, _)| *k == s.key) {
            return Err(bad(format!("không có tính năng {}", s.key)));
        }
        let saved = {
            let mut g = FLAGS.write().unwrap();
            let m = g.get_or_insert_with(HashMap::new);
            m.insert(s.key, s.on);
            serde_json::to_string(m).unwrap_or_default()
        };
        sender.hub.db.run(move |db| db.set_setting("features", &saved)).await.map_err(internal)?;
        push(sender, "features", flags_json()).await;
    }
    Ok(flags_json())
}
