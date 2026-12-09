//! Things that happen at a time: scheduled sends, personal reminders, saved-message reminders,
//! and vanishing messages. The server runs 24/7, so they fire even when every device is off.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tracing::{info, warn};
use uuid::Uuid;
use zl_proto::{Event, MsgRef};

use super::{args, bad, on, push};
use crate::db::now_ms;
use crate::send::{internal, ApiResult, Sender};

const TICK: Duration = Duration::from_secs(15);
const VANISH_EVERY: Duration = Duration::from_secs(60);

/// `schedule.add {thread, text, due_ms}` / `schedule.list {thread?}` / `schedule.cancel {id}`.
pub async fn schedule(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    let db = &sender.hub.db;
    match name {
        "schedule.add" => {
            #[derive(Deserialize)]
            struct S {
                thread: String,
                text: String,
                due_ms: i64,
            }
            let s: S = args(a)?;
            if s.text.trim().is_empty() {
                return Err(bad("tin nhắn trống"));
            }
            if s.due_ms < now_ms() + 30_000 {
                return Err(bad("Chọn thời điểm ít nhất 1 phút sau bây giờ"));
            }
            let id = Uuid::new_v4().to_string();
            let j = json!({ "thread": s.thread, "text": s.text }).to_string();
            db.run(move |db| db.ext_put("schedule", &id, &j, s.due_ms)).await.map_err(internal)?;
        }
        "schedule.cancel" => {
            #[derive(Deserialize)]
            struct C {
                id: String,
            }
            let c: C = args(a)?;
            db.run(move |db| db.ext_delete("schedule", &c.id)).await.map_err(internal)?;
        }
        "schedule.list" => {}
        _ => return Err(bad(format!("không có lệnh {name}"))),
    }
    let list = list_of(sender, "schedule").await?;
    if name != "schedule.list" {
        push(sender, "schedule", list.clone()).await;
    }
    Ok(list)
}

/// `reminder.add {text, due_ms, thread?}` / `reminder.list` / `reminder.cancel {id}`.
pub async fn reminder(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    let db = &sender.hub.db;
    match name {
        "reminder.add" => {
            #[derive(Deserialize)]
            struct R {
                text: String,
                due_ms: i64,
                #[serde(default)]
                thread: String,
            }
            let r: R = args(a)?;
            if r.text.trim().is_empty() {
                return Err(bad("nội dung trống"));
            }
            if r.due_ms <= now_ms() {
                return Err(bad("Chọn thời điểm trong tương lai"));
            }
            let id = Uuid::new_v4().to_string();
            let j = json!({ "text": r.text, "thread": r.thread }).to_string();
            db.run(move |db| db.ext_put("reminder", &id, &j, r.due_ms)).await.map_err(internal)?;
        }
        "reminder.cancel" => {
            #[derive(Deserialize)]
            struct C {
                id: String,
            }
            let c: C = args(a)?;
            db.run(move |db| db.ext_delete("reminder", &c.id)).await.map_err(internal)?;
        }
        "reminder.list" => {}
        _ => return Err(bad(format!("không có lệnh {name}"))),
    }
    let list = list_of(sender, "reminder").await?;
    if name != "reminder.list" {
        push(sender, "reminder", list.clone()).await;
    }
    Ok(list)
}

/// `vanish.get {thread}` / `vanish.set {thread, seconds}` (0 = off): this account's copy of the
/// thread's messages disappears after that long (Zalo keeps them for the other side).
pub async fn vanish(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    #[derive(Deserialize)]
    struct V {
        thread: String,
        #[serde(default)]
        seconds: i64,
    }
    let v: V = args(a)?;
    let db = &sender.hub.db;
    if name == "vanish.set" {
        let (t, secs) = (v.thread.clone(), v.seconds.max(0));
        let j = json!({ "seconds": secs, "since": now_ms() }).to_string();
        db.run(move |db| if secs == 0 { db.ext_delete("vanish", &t).map(|_| ()) } else { db.ext_put("vanish", &t, &j, 0) })
            .await
            .map_err(internal)?;
        push(sender, "vanish", json!({ "thread": v.thread, "seconds": secs })).await;
    }
    let t = v.thread.clone();
    let j = db.run(move |db| db.ext_get("vanish", &t)).await.map_err(internal)?;
    let secs = j.and_then(|j| serde_json::from_str::<Value>(&j).ok()).and_then(|v| v["seconds"].as_i64()).unwrap_or(0);
    Ok(json!({ "thread": v.thread, "seconds": secs }))
}

async fn list_of(sender: &Sender, kind: &'static str) -> ApiResult<Value> {
    let items = sender.hub.db.run(move |db| db.ext_list(kind)).await.map_err(internal)?;
    let mut list: Vec<Value> = items
        .into_iter()
        .map(|i| {
            let mut v: Value = serde_json::from_str(&i.json).unwrap_or_default();
            v["id"] = json!(i.id);
            v["due_ms"] = json!(i.due_ms);
            v
        })
        .collect();
    list.sort_by_key(|v| v["due_ms"].as_i64().unwrap_or(0));
    Ok(json!({ "items": list }))
}

/// The timer loop.
pub async fn run(sender: Arc<Sender>) {
    let mut last_vanish = std::time::Instant::now();
    loop {
        tokio::time::sleep(TICK).await;
        if let Err(e) = tick(&sender).await {
            warn!("ext jobs: {e:#}");
        }
        if last_vanish.elapsed() >= VANISH_EVERY {
            last_vanish = std::time::Instant::now();
            if on("vanish") {
                if let Err(e) = sweep_vanish(&sender).await {
                    warn!("tin tự ẩn: {e:#}");
                }
            }
        }
    }
}

async fn tick(sender: &Sender) -> anyhow::Result<()> {
    let due = sender.hub.db.run(|db| db.ext_due(now_ms())).await?;
    for item in due {
        let v: Value = serde_json::from_str(&item.json).unwrap_or_default();
        match item.kind.as_str() {
            "schedule" => {
                if !on("schedule") {
                    continue;
                }
                if sender.ensure_online().is_err() {
                    continue; // try again on the next tick
                }
                let thread = v["thread"].as_str().unwrap_or_default().to_string();
                let text = v["text"].as_str().unwrap_or_default().to_string();
                // A stable client id: a crash between sending and deleting cannot send twice.
                let cid = Uuid::parse_str(&item.id).unwrap_or_else(|_| Uuid::new_v4());
                match sender.send_text(thread.clone(), cid, text, vec![], None).await {
                    Ok(_) => info!("đã gửi tin hẹn giờ vào {thread}"),
                    Err(e) => {
                        warn!("gửi tin hẹn giờ lỗi: {e}");
                        push(sender, "schedule.failed", json!({ "thread": thread, "error": e.to_string() })).await;
                    }
                }
                let id = item.id.clone();
                sender.hub.db.run(move |db| db.ext_delete("schedule", &id)).await?;
                let list = list_of(sender, "schedule").await.unwrap_or_default();
                push(sender, "schedule", list).await;
            }
            "reminder" => {
                if on("reminder") {
                    push(sender, "reminder.due", json!({ "id": item.id, "text": v["text"], "thread": v["thread"] })).await;
                }
                let id = item.id.clone();
                sender.hub.db.run(move |db| db.ext_delete("reminder", &id)).await?;
                let list = list_of(sender, "reminder").await.unwrap_or_default();
                push(sender, "reminder", list).await;
            }
            "saved" => {
                if on("saved") {
                    push(sender, "saved.due", json!({ "msg_id": item.id, "note": v["note"], "thread": v["thread"], "message": v["message"] })).await;
                }
                // Keep the bookmark, drop the reminder.
                let (id, j) = (item.id.clone(), item.json.clone());
                sender.hub.db.run(move |db| db.ext_put("saved", &id, &j, 0)).await?;
            }
            _ => {
                let (kind, id) = (item.kind.clone(), item.id.clone());
                sender.hub.db.run(move |db| db.ext_put(&kind, &id, "{}", 0)).await?;
            }
        }
    }
    Ok(())
}

async fn sweep_vanish(sender: &Sender) -> anyhow::Result<()> {
    let items = sender.hub.db.run(|db| db.ext_list("vanish")).await?;
    for i in items {
        let v: Value = serde_json::from_str(&i.json).unwrap_or_default();
        let secs = v["seconds"].as_i64().unwrap_or(0);
        if secs <= 0 {
            continue;
        }
        // Only messages since the setting was turned on.
        let since = v["since"].as_i64().unwrap_or(0);
        let cutoff = now_ms() - secs * 1000;
        let thread = i.id.clone();
        let ids = sender.hub.db.run(move |db| db.visible_between(&thread, since, cutoff)).await?;
        for id in ids {
            let mid = id.clone();
            if sender.hub.db.run(move |db| db.delete_for_me(&mid)).await? {
                sender.hub.publish(Event::MessageDeleted(MsgRef { thread: i.id.clone(), msg_id: id })).await?;
            }
        }
    }
    Ok(())
}
