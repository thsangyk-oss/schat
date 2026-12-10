//! zalo-core models → client-facing `zl_proto` DTOs.
//!
//! Lossy by design for the client view; the full upstream `ChatMessage` JSON is kept next to it
//! in `zl.db`, so anything not modelled yet can be re-derived later without asking Zalo again.

use zalo_core::chat::{ChatMessage, Thread};
use zalo_core::message_model::MessageKind;
use zl_proto::{CallInfo, ContactCard, MediaInfo, MediaKind, MediaState, Message, MessageBody, MsgRef, ReactionCount, ThreadSummary};

pub fn message(thread_id: &str, m: &ChatMessage) -> Message {
    Message {
        id: m.id.clone(),
        thread: thread_id.to_string(),
        sender: m.sender.clone(),
        sender_name: m.sender.clone(),
        outgoing: m.is_outgoing,
        ts_ms: normalize_ts_ms(m.ts),
        body: body(m),
        reply_to: m
            .reply_to_id
            .as_ref()
            .filter(|id| !id.is_empty())
            .map(|id| MsgRef { thread: thread_id.to_string(), msg_id: id.clone() }),
        reactions: reactions(m),
        recalled: m.kind == MessageKind::Recall,
    }
}

fn body(m: &ChatMessage) -> MessageBody {
    if let Some(call) = call_info(m) {
        return call.to_body();
    }
    if let Some(poll) = poll_ref(m) {
        return poll.to_body();
    }
    if let Some(card) = contact_card(m) {
        return card.to_body();
    }
    if let Some(sticker_id) = m.sticker_id {
        return MessageBody::Sticker { sticker_id, cate_id: m.sticker_cate_id.unwrap_or(0) };
    }
    let media = |kind| MessageBody::Media {
        caption: m.text.clone(),
        items: vec![MediaInfo {
            id: m.id.clone(),
            kind,
            file_name: (kind == MediaKind::File).then(|| m.text.clone()),
            size_bytes: None,
            width: m.media_size.map(|s| s[0]),
            height: m.media_size.map(|s| s[1]),
            // The media pipeline (download, thumbnails, metered-network policy) is a later
            // milestone; until then nothing is fetched.
            thumb: MediaState::Pending,
            original: MediaState::Pending,
        }],
    };
    match m.kind {
        MessageKind::Text | MessageKind::System | MessageKind::Recall => {
            MessageBody::Text { text: m.text.clone(), mentions: vec![] }
        }
        MessageKind::Photo => media(MediaKind::Photo),
        MessageKind::Video => media(MediaKind::Video),
        MessageKind::Voice => media(MediaKind::Voice),
        MessageKind::File => media(MediaKind::File),
        MessageKind::Gif => media(MediaKind::Gif),
        MessageKind::Link if m.link_url.is_some() => MessageBody::Link {
            url: m.link_url.clone().unwrap_or_default(),
            title: m.link_title.clone().unwrap_or_default(),
            description: m.link_desc.clone().unwrap_or_default(),
            thumb_media: None,
        },
        // Unknown kinds still carry readable text in most cases; keep it as text and keep the
        // kind visible so the client can label it.
        MessageKind::Unknown if !m.text.is_empty() => MessageBody::Text { text: m.text.clone(), mentions: vec![] },
        other => MessageBody::Unsupported {
            kind: format!("{other:?}"),
            raw_json: serde_json::to_string(m).unwrap_or_default(),
        },
    }
}

/// Group poll events: `group.poll` with `content.action` (create, vote, update, end, …) and
/// `content.params` = JSON `{"pollId":…,"question":…,"dName":…}`.
pub fn poll_ref(m: &ChatMessage) -> Option<zl_proto::PollRef> {
    let ty = m
        .wire_ref
        .original_type
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .or_else(|| m.wire_ref.fields.get("msgType").and_then(serde_json::Value::as_str))?;
    if ty != "group.poll" {
        return None;
    }
    let content = m.wire_ref.fields.get("content")?;
    let content = match content {
        serde_json::Value::String(s) => serde_json::from_str(s).unwrap_or(serde_json::Value::Null),
        v => v.clone(),
    };
    let params = match content.get("params") {
        Some(serde_json::Value::String(s)) => serde_json::from_str(s).unwrap_or(serde_json::Value::Null),
        Some(v) => v.clone(),
        None => serde_json::Value::Null,
    };
    let poll_id = params.get("pollId").and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))?;
    let text = |v: Option<&serde_json::Value>| v.and_then(serde_json::Value::as_str).unwrap_or_default().trim().to_string();
    Some(zl_proto::PollRef {
        poll_id,
        question: text(params.get("question")),
        action: text(content.get("action")),
        actor: text(params.get("dName")),
        notice: m.text.clone(),
    })
}

/// A shared contact: `chat.recommended` with `content.action` `recommened.user`, `title` = name,
/// `thumb` = avatar, `params` = their user id, `description` = JSON `{"phone":…,"qrCodeUrl":…}`.
pub fn contact_card(m: &ChatMessage) -> Option<ContactCard> {
    let content = m.wire_ref.fields.get("content")?;
    let content = match content {
        serde_json::Value::String(s) => serde_json::from_str(s).ok()?,
        v => v.clone(),
    };
    if !content.get("action")?.as_str()?.eq_ignore_ascii_case("recommened.user") {
        return None;
    }
    let s = |v: Option<&serde_json::Value>| match v {
        Some(serde_json::Value::String(s)) => s.trim().to_string(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let uid = s(content.get("params"));
    if uid.is_empty() || !uid.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let desc: serde_json::Value = content.get("description").and_then(|d| d.as_str()).and_then(|d| serde_json::from_str(d).ok()).unwrap_or_default();
    Some(ContactCard {
        uid,
        name: s(content.get("title")),
        avatar: s(content.get("thumb")),
        phone: s(desc.get("phone")),
        qr: s(desc.get("qrCodeUrl")),
    })
}

/// Zalo's call log entries: `chat.recommended` with `content.action` `recommened.calltime`
/// (answered) or `recommened.misscall`, and `content.params` = JSON
/// `{"duration":51,"isCaller":0,"calltype":1,"reason":2,…}` (`calltype` 1 = video).
pub fn call_info(m: &ChatMessage) -> Option<CallInfo> {
    let content = m.wire_ref.fields.get("content")?;
    let action = content.get("action")?.as_str()?.to_ascii_lowercase();
    let missed = action.starts_with("recommened.misscall");
    if !missed
        && !["recommened.calltime", "recommened.calling", "recommened.receivecall"].iter().any(|a| action.starts_with(a))
    {
        return None;
    }
    let params = match content.get("params") {
        Some(serde_json::Value::String(s)) => serde_json::from_str(s).unwrap_or(serde_json::Value::Null),
        Some(v) => v.clone(),
        None => serde_json::Value::Null,
    };
    let num = |k: &str| {
        params.get(k).and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
    };
    Some(CallInfo {
        missed,
        outgoing: num("isCaller").map(|v| v == 1).unwrap_or(m.is_outgoing),
        video: num("calltype").is_some_and(|v| v == 1 || v == 3),
        duration_s: num("duration").unwrap_or(0).clamp(0, u32::MAX as i64) as u32,
        reason: num("reason").unwrap_or(0) as i32,
    })
}

fn reactions(m: &ChatMessage) -> Vec<ReactionCount> {
    if !m.reaction_summaries.is_empty() {
        return m
            .reaction_summaries
            .iter()
            .map(|r| ReactionCount { reaction: r.emoji.clone(), count: r.count as u32, mine: false })
            .collect();
    }
    let mut out: Vec<ReactionCount> = Vec::new();
    for r in &m.reactions {
        match out.iter_mut().find(|c| &c.reaction == r) {
            Some(c) => c.count += 1,
            None => out.push(ReactionCount { reaction: r.clone(), count: 1, mine: false }),
        }
    }
    out
}

/// Thread summary for the newest message just ingested.
pub fn thread_summary(t: &Thread, last: &Message) -> ThreadSummary {
    ThreadSummary {
        id: t.id.clone(),
        name: t.name.clone(),
        is_group: t.is_group,
        avatar_media: None,
        last_msg_preview: preview(last),
        last_msg_ts_ms: last.ts_ms,
        unread: 0,
        pinned: false,
        muted: false,
    }
}

pub fn preview(m: &Message) -> String {
    let text = match &m.body {
        MessageBody::Text { text, .. } => text.clone(),
        MessageBody::Sticker { .. } => "[Sticker]".into(),
        MessageBody::Media { caption, items } => match items.first().map(|i| i.kind) {
            Some(MediaKind::Photo) => "[Hình ảnh]".into(),
            Some(MediaKind::Video) => "[Video]".into(),
            Some(MediaKind::Voice) => "[Tin nhắn thoại]".into(),
            Some(MediaKind::Gif) => "[GIF]".into(),
            Some(MediaKind::File) => format!("[Tệp] {caption}"),
            None => caption.clone(),
        },
        MessageBody::Link { title, url, .. } => if title.is_empty() { url.clone() } else { title.clone() },
        MessageBody::Unsupported { kind, .. } => match (CallInfo::from_body(&m.body), ContactCard::from_body(&m.body)) {
            (Some(c), _) => c.preview(),
            (_, Some(c)) => c.preview(),
            _ => format!("[{kind}]"),
        },
    };
    let text: String = text.chars().take(120).collect();
    if m.outgoing { format!("Bạn: {text}") } else { text }
}

/// Zalo timestamps arrive in seconds or milliseconds depending on the endpoint.
pub fn normalize_ts_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 100_000_000_000 { ts * 1000 } else { ts }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(kind: MessageKind, text: &str) -> ChatMessage {
        ChatMessage { id: "m1".into(), sender: "An".into(), text: text.into(), kind, ts: 1_700_000_000, ..Default::default() }
    }

    #[test]
    fn text_and_timestamps() {
        let m = message("t1", &chat(MessageKind::Text, "chào"));
        assert_eq!(m.ts_ms, 1_700_000_000_000);
        assert_eq!(m.body, MessageBody::Text { text: "chào".into(), mentions: vec![] });
        assert_eq!(preview(&m), "chào");
    }

    #[test]
    fn stickers_and_photos() {
        let mut c = chat(MessageKind::Sticker, "");
        c.sticker_id = Some(5);
        assert!(matches!(message("t", &c).body, MessageBody::Sticker { sticker_id: 5, .. }));
        let p = message("t", &chat(MessageKind::Photo, ""));
        assert_eq!(preview(&p), "[Hình ảnh]");
    }

    #[test]
    fn unknown_without_text_keeps_raw() {
        let m = message("t", &chat(MessageKind::Location, ""));
        assert!(matches!(m.body, MessageBody::Unsupported { ref kind, .. } if kind == "Location"));
    }

    #[test]
    fn call_log_entries_become_calls() {
        let mut c = chat(MessageKind::Link, "Cuộc gọi");
        c.wire_ref.fields.insert(
            "content".into(),
            serde_json::json!({"action": "recommened.misscall", "description": "Cuộc gọi",
                "params": "{\"callId\":1,\"duration\":0,\"reason\":2,\"isCaller\":0,\"calltype\":1}"}),
        );
        let m = message("t", &c);
        let info = CallInfo::from_body(&m.body).expect("call");
        assert!(info.missed && info.video && !info.outgoing);
        assert_eq!(preview(&m), "[Cuộc gọi video nhỡ]");
        c.wire_ref.fields.insert(
            "content".into(),
            serde_json::json!({"action": "recommened.calltime", "params": "{\"duration\":51,\"isCaller\":1,\"calltype\":0}"}),
        );
        let info = CallInfo::from_body(&message("t", &c).body).expect("call");
        assert_eq!((info.missed, info.outgoing, info.video, info.duration_s), (false, true, false, 51));
    }

    #[test]
    fn contact_cards_are_cards() {
        let mut c = chat(MessageKind::Link, "Danh thiếp");
        c.wire_ref.fields.insert(
            "content".into(),
            serde_json::json!({"action": "recommened.user", "title": "Lan", "params": "1234567890",
                "thumb": "https://s120-ava-talk.zadn.vn/a.jpg",
                "description": "{\"phone\":\"+84900000000\",\"qrCodeUrl\":\"https://qr-talk.zdn.vn/q.jpg\"}"}),
        );
        let m = message("t", &c);
        let card = ContactCard::from_body(&m.body).expect("card");
        assert_eq!((card.uid.as_str(), card.name.as_str(), card.phone.as_str()), ("1234567890", "Lan", "+84900000000"));
        assert_eq!(preview(&m), "[Danh thiếp] Lan");
    }

    #[test]
    fn reactions_are_counted() {
        let mut c = chat(MessageKind::Text, "x");
        c.reactions = vec!["❤️".into(), "😆".into(), "❤️".into()];
        let r = message("t", &c).reactions;
        assert_eq!(r[0], ReactionCount { reaction: "❤️".into(), count: 2, mine: false });
    }
}
