//! Drafts shared by all devices, saved (bookmarked) messages with an optional reminder, and a
//! private note per group.

use serde::Deserialize;
use serde_json::{json, Value};

use super::{args, bad, push};
use crate::db::now_ms;
use crate::send::{internal, ApiResult, Sender};

#[derive(Deserialize)]
struct Thread {
    thread: String,
}

/// `drafts.get {thread}` / `drafts.set {thread, text, device?}` / `drafts.list`.
pub async fn drafts(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    let db = &sender.hub.db;
    match name {
        "drafts.set" => {
            #[derive(Deserialize)]
            struct D {
                thread: String,
                text: String,
                #[serde(default)]
                device: String,
            }
            let d: D = args(a)?;
            let (t, text) = (d.thread.clone(), d.text.clone());
            let j = json!({ "text": text, "at": now_ms() }).to_string();
            db.run(move |db| if text.trim().is_empty() { db.ext_delete("draft", &t).map(|_| ()) } else { db.ext_put("draft", &t, &j, 0) })
                .await
                .map_err(internal)?;
            push(sender, "draft", json!({ "thread": d.thread, "text": d.text, "device": d.device })).await;
            Ok(json!({}))
        }
        "drafts.get" => {
            let t: Thread = args(a)?;
            let j = db.run(move |db| db.ext_get("draft", &t.thread)).await.map_err(internal)?;
            let v: Value = j.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or(json!({ "text": "" }));
            Ok(v)
        }
        "drafts.list" => {
            let items = db.run(|db| db.ext_list("draft")).await.map_err(internal)?;
            let list: Vec<Value> = items
                .into_iter()
                .map(|i| {
                    let v: Value = serde_json::from_str(&i.json).unwrap_or_default();
                    json!({ "thread": i.id, "text": v["text"] })
                })
                .collect();
            Ok(json!({ "drafts": list }))
        }
        _ => Err(bad(format!("không có lệnh {name}"))),
    }
}

/// `saved.add {thread, msg_id, note?, due_ms?}` / `saved.remove {msg_id}` / `saved.list`.
/// A due time makes the server remind every device (`saved.due` event).
pub async fn saved(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    let db = &sender.hub.db;
    match name {
        "saved.add" => {
            #[derive(Deserialize)]
            struct S {
                thread: String,
                msg_id: String,
                #[serde(default)]
                note: String,
                #[serde(default)]
                due_ms: i64,
            }
            let s: S = args(a)?;
            let id = s.msg_id.clone();
            let msg = db.run(move |db| db.message_proto(&id)).await.map_err(internal)?.ok_or(zl_proto::ApiError::NotFound)?;
            let j = json!({ "thread": s.thread, "note": s.note, "saved_at": now_ms(), "message": msg }).to_string();
            let (id, due) = (s.msg_id.clone(), s.due_ms.max(0));
            db.run(move |db| db.ext_put("saved", &id, &j, due)).await.map_err(internal)?;
        }
        "saved.remove" => {
            #[derive(Deserialize)]
            struct R {
                msg_id: String,
            }
            let r: R = args(a)?;
            db.run(move |db| db.ext_delete("saved", &r.msg_id)).await.map_err(internal)?;
        }
        "saved.list" => {}
        _ => return Err(bad(format!("không có lệnh {name}"))),
    }
    let list = saved_list(sender).await?;
    if name != "saved.list" {
        push(sender, "saved", list.clone()).await;
    }
    Ok(list)
}

pub(super) async fn saved_list(sender: &Sender) -> ApiResult<Value> {
    let items = sender.hub.db.run(|db| db.ext_list("saved")).await.map_err(internal)?;
    let list: Vec<Value> = items
        .into_iter()
        .map(|i| {
            let mut v: Value = serde_json::from_str(&i.json).unwrap_or_default();
            v["msg_id"] = json!(i.id);
            v["due_ms"] = json!(i.due_ms);
            v
        })
        .collect();
    Ok(json!({ "items": list }))
}

/// `note.get {thread}` / `note.set {thread, text}`: a private note kept with a group.
pub async fn group_note(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    let db = &sender.hub.db;
    match name {
        "note.set" => {
            #[derive(Deserialize)]
            struct N {
                thread: String,
                text: String,
            }
            let n: N = args(a)?;
            let (t, text) = (n.thread.clone(), n.text.clone());
            let j = json!({ "text": text, "at": now_ms() }).to_string();
            db.run(move |db| if text.trim().is_empty() { db.ext_delete("note", &t).map(|_| ()) } else { db.ext_put("note", &t, &j, 0) })
                .await
                .map_err(internal)?;
            push(sender, "note", json!({ "thread": n.thread, "text": n.text })).await;
            Ok(json!({ "text": n.text }))
        }
        "note.get" => {
            let t: Thread = args(a)?;
            let j = db.run(move |db| db.ext_get("note", &t.thread)).await.map_err(internal)?;
            Ok(j.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or(json!({ "text": "" })))
        }
        _ => Err(bad(format!("không có lệnh {name}"))),
    }
}
