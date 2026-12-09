//! Online status, friend requests, hidden chats, link previews, sticker keywords, editing.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;
use zalo_core::chat::{self, FriendshipStatus};
use zl_proto::{MsgRef, RespData};

use super::{args, bad, push};
use crate::db::now_ms;
use crate::send::{internal, ApiResult, Sender};

#[derive(Deserialize)]
struct Uid {
    uid: String,
}

/// `presence.get {uid}` → `{online, label}` ("Đang hoạt động", "Truy cập 5 phút trước", …).
pub async fn presence(sender: &Sender, a: &Value) -> ApiResult<Value> {
    sender.ensure_online()?;
    let u: Uid = args(a)?;
    let session = sender.account.session().await;
    let (online, label) = chat::get_user_online_status(&session, &u.uid).await.map_err(|e| sender.zalo(e))?;
    Ok(json!({ "online": online, "label": label }))
}

/// `friends.status|send|accept|reject|undo {uid, msg?}`.
pub async fn friends(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    sender.ensure_online()?;
    #[derive(Deserialize)]
    struct F {
        uid: String,
        #[serde(default)]
        msg: String,
    }
    let f: F = args(a)?;
    let session = sender.account.session().await;
    let z = |e| sender.zalo(e);
    match name {
        "friends.send" => {
            let msg = if f.msg.trim().is_empty() { "Xin chào, mình kết bạn nhé!" } else { f.msg.trim() };
            chat::send_friend_request(&session, &f.uid, msg).await.map_err(z)?;
        }
        "friends.accept" => {
            chat::accept_friend_request(&session, &f.uid).await.map_err(z)?;
        }
        "friends.reject" => {
            chat::reject_friend_request(&session, &f.uid).await.map_err(z)?;
        }
        "friends.undo" => {
            chat::undo_friend_request(&session, &f.uid).await.map_err(z)?;
        }
        "friends.status" => {}
        _ => return Err(bad(format!("không có lệnh {name}"))),
    }
    let st = chat::check_friendship_status(&session, &f.uid).await.unwrap_or_default();
    let status = match st {
        FriendshipStatus::Friend => "friend",
        FriendshipStatus::OutgoingPending => "sent",
        FriendshipStatus::IncomingPending => "incoming",
        FriendshipStatus::Stranger => "stranger",
        FriendshipStatus::Unknown => "unknown",
    };
    Ok(json!({ "status": status }))
}

/// `hidden.list` / `hidden.set {thread, hide}`: Zalo's hidden chats (synced with Zalo);
/// the app shows them only after its PIN.
pub async fn hidden(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    if name == "hidden.set" {
        sender.ensure_online()?;
        #[derive(Deserialize)]
        struct H {
            thread: String,
            hide: bool,
        }
        let h: H = args(a)?;
        let is_group = sender.is_group(&h.thread).await?;
        let session = sender.account.session().await;
        chat::set_hidden_conversation(&session, &h.thread, is_group, h.hide).await.map_err(|e| sender.zalo(e))?;
        let t = h.thread.clone();
        sender
            .hub
            .db
            .run(move |db| if h.hide { db.ext_put("hidden", &t, "{}", 0) } else { db.ext_delete("hidden", &t).map(|_| ()) })
            .await
            .map_err(internal)?;
        let ids = hidden_ids(sender).await?;
        push(sender, "hidden", json!({ "threads": ids })).await;
    }
    Ok(json!({ "threads": hidden_ids(sender).await? }))
}

async fn hidden_ids(sender: &Sender) -> ApiResult<Vec<String>> {
    let items = sender.hub.db.run(|db| db.ext_list("hidden")).await.map_err(internal)?;
    Ok(items.into_iter().map(|i| i.id).collect())
}

/// `link.preview {url}` → `{url, title, desc, image}` (cached a week).
pub async fn link_preview(sender: &Sender, a: &Value) -> ApiResult<Value> {
    #[derive(Deserialize)]
    struct L {
        url: String,
    }
    let l: L = args(a)?;
    let url = l.url.trim().to_string();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(bad("liên kết không hợp lệ"));
    }
    let key = url.clone();
    if let Some(j) = sender.hub.db.run(move |db| db.ext_get("link", &key)).await.map_err(internal)? {
        if let Ok(v) = serde_json::from_str::<Value>(&j) {
            if v["at"].as_i64().unwrap_or(0) > now_ms() - 7 * 86_400_000 {
                return Ok(v);
            }
        }
    }
    let meta = tokio::time::timeout(Duration::from_secs(12), chat::scrape_opengraph_metadata(&url)).await.ok().flatten();
    let v = match meta {
        Some(m) => json!({ "url": url, "title": m.title, "desc": m.desc, "image": m.thumb, "at": now_ms() }),
        None => json!({ "url": url, "title": "", "desc": "", "image": "", "at": now_ms() }),
    };
    let (key, j) = (url.clone(), v.to_string());
    sender.hub.db.run(move |db| db.ext_put("link", &key, &j, 0)).await.map_err(internal)?;
    Ok(v)
}

/// `stickers.keywords` → `{keywords: [...]}`: words Zalo suggests stickers for (cached a day).
pub async fn sticker_keywords(sender: &Sender) -> ApiResult<Value> {
    if let Some(j) = sender.hub.db.run(|db| db.ext_get("cache", "sticker_keywords")).await.map_err(internal)? {
        if let Ok(v) = serde_json::from_str::<Value>(&j) {
            if v["at"].as_i64().unwrap_or(0) > now_ms() - 86_400_000 {
                return Ok(v);
            }
        }
    }
    sender.ensure_online()?;
    let session = sender.account.session().await;
    let words = chat::fetch_sticker_suggest_keywords(&session).await.map_err(|e| sender.zalo(e))?;
    let v = json!({ "keywords": words, "at": now_ms() });
    let j = v.to_string();
    sender.hub.db.run(move |db| db.ext_put("cache", "sticker_keywords", &j, 0)).await.map_err(internal)?;
    Ok(v)
}

/// `edit.send {thread, msg_id, text}`: Zalo cannot edit, so recall and send again (own text
/// messages, within 15 minutes) → `{msg_id}`.
pub async fn edit(sender: &Sender, a: &Value) -> ApiResult<Value> {
    #[derive(Deserialize)]
    struct E {
        thread: String,
        msg_id: String,
        text: String,
    }
    let e: E = args(a)?;
    if e.text.trim().is_empty() {
        return Err(bad("tin nhắn trống"));
    }
    let original = sender.stored(&e.msg_id).await?;
    if !chat::can_edit_message(&original, now_ms()) {
        return Err(bad("Chỉ sửa được tin chữ của mình trong 15 phút"));
    }
    sender.recall(MsgRef { thread: e.thread.clone(), msg_id: e.msg_id.clone() }).await?;
    match sender.send_text(e.thread, Uuid::new_v4(), e.text, vec![], None).await? {
        RespData::Sent { msg_id, .. } => Ok(json!({ "msg_id": msg_id })),
        _ => Ok(json!({})),
    }
}
