//! Per-thread scripts (rhai): run on every new incoming message of their conversation.
//!
//! A script sees `text`, `sender`, `thread`, `is_group` and can call `reply("…")` (at most three
//! replies per message). Example:
//!
//! ```text
//! if text.contains("giá") { reply("Bảng giá: …"); }
//! ```

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};
use uuid::Uuid;
use zl_proto::Message;

use super::{args, bad};
use crate::db::now_ms;
use crate::send::{internal, ApiResult, Sender};

const MAX_REPLIES: usize = 3;
const MAX_OPERATIONS: u64 = 200_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Script {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub enabled: bool,
    /// Last run's error ("" when it went fine).
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub last_run_ms: i64,
}

/// `scripts.get {thread}` / `scripts.set {thread, code, enabled}` / `scripts.list` /
/// `scripts.test {code, text}` (dry run: returns the replies, sends nothing).
pub async fn settings(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    let db = &sender.hub.db;
    match name {
        "scripts.set" => {
            #[derive(Deserialize)]
            struct S {
                thread: String,
                code: String,
                enabled: bool,
            }
            let s: S = args(a)?;
            if !s.code.trim().is_empty() {
                if let Err(e) = rhai::Engine::new().compile(&s.code) {
                    return Err(bad(format!("Script lỗi cú pháp: {e}")));
                }
            }
            let script = Script { code: s.code.clone(), enabled: s.enabled, ..Default::default() };
            let j = serde_json::to_string(&script).unwrap_or_default();
            let t = s.thread.clone();
            db.run(move |db| if script.code.trim().is_empty() { db.ext_delete("script", &t).map(|_| ()) } else { db.ext_put("script", &t, &j, 0) })
                .await
                .map_err(internal)?;
            Ok(json!({ "thread": s.thread, "script": serde_json::from_str::<Value>(&serde_json::to_string(&Script { code: s.code, enabled: s.enabled, ..Default::default() }).unwrap_or_default()).unwrap_or_default() }))
        }
        "scripts.get" => {
            #[derive(Deserialize)]
            struct G {
                thread: String,
            }
            let g: G = args(a)?;
            let t = g.thread.clone();
            let j = db.run(move |db| db.ext_get("script", &t)).await.map_err(internal)?;
            let s: Script = j.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
            Ok(json!({ "thread": g.thread, "script": s }))
        }
        "scripts.list" => {
            let items = db.run(|db| db.ext_list("script")).await.map_err(internal)?;
            let list: Vec<Value> = items
                .into_iter()
                .map(|i| json!({ "thread": i.id, "script": serde_json::from_str::<Value>(&i.json).unwrap_or_default() }))
                .collect();
            Ok(json!({ "scripts": list }))
        }
        "scripts.test" => {
            #[derive(Deserialize)]
            struct T {
                code: String,
                #[serde(default)]
                text: String,
            }
            let t: T = args(a)?;
            let ctx = Ctx { text: t.text, sender: "Thử".into(), thread: String::new(), is_group: false };
            let res = tokio::task::spawn_blocking(move || run_script(&t.code, ctx)).await.map_err(|e| bad(e.to_string()))?;
            match res {
                Ok(replies) => Ok(json!({ "replies": replies })),
                Err(e) => Ok(json!({ "error": e })),
            }
        }
        _ => Err(bad(format!("không có lệnh {name}"))),
    }
}

struct Ctx {
    text: String,
    sender: String,
    thread: String,
    is_group: bool,
}

fn run_script(code: &str, ctx: Ctx) -> Result<Vec<String>, String> {
    let replies: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut engine = rhai::Engine::new();
    engine.set_max_operations(MAX_OPERATIONS);
    engine.set_max_string_size(10_000);
    engine.set_max_array_size(1_000);
    let r = replies.clone();
    engine.register_fn("reply", move |s: &str| {
        let mut g = r.lock().unwrap();
        if g.len() < MAX_REPLIES && !s.trim().is_empty() {
            g.push(s.to_string());
        }
    });
    let mut scope = rhai::Scope::new();
    scope.push("text", ctx.text);
    scope.push("sender", ctx.sender);
    scope.push("thread", ctx.thread);
    scope.push("is_group", ctx.is_group);
    engine.run_with_scope(&mut scope, code).map_err(|e| e.to_string())?;
    let out = replies.lock().unwrap().clone();
    Ok(out)
}

/// A new incoming message: run the thread's script, if any.
pub async fn on_message(sender: &Sender, m: &Message, text: &str, is_group: bool) {
    let t = m.thread.clone();
    let Ok(Some(j)) = sender.hub.db.run(move |db| db.ext_get("script", &t)).await else { return };
    let Ok(mut script) = serde_json::from_str::<Script>(&j) else { return };
    if !script.enabled || script.code.trim().is_empty() {
        return;
    }
    let ctx = Ctx { text: text.to_string(), sender: m.sender_name.clone(), thread: m.thread.clone(), is_group };
    let code = script.code.clone();
    let res = tokio::time::timeout(Duration::from_secs(5), tokio::task::spawn_blocking(move || run_script(&code, ctx))).await;
    let replies = match res {
        Ok(Ok(Ok(r))) => {
            script.last_error.clear();
            r
        }
        Ok(Ok(Err(e))) => {
            script.last_error = e;
            vec![]
        }
        _ => {
            script.last_error = "chạy quá 5 giây".into();
            vec![]
        }
    };
    script.last_run_ms = now_ms();
    let (t, j) = (m.thread.clone(), serde_json::to_string(&script).unwrap_or_default());
    let _ = sender.hub.db.run(move |db| db.ext_put("script", &t, &j, 0)).await;
    for r in replies {
        match sender.send_text(m.thread.clone(), Uuid::new_v4(), r, vec![], None).await {
            Ok(_) => info!("script đã trả lời {}", m.thread),
            Err(e) => warn!("script gửi lỗi: {e}"),
        }
    }
}
