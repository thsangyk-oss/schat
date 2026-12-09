//! AI through an OpenAI-compatible endpoint (`[ai]` in zl-sv.toml, e.g. the local gateway):
//! conversation summaries, translation and AI auto-replies. Message text only leaves the
//! server for that endpoint, and only for features the user switched on.

use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use zl_proto::{Message, MessageBody};

use super::{ai_config, args, bad};
use crate::send::{internal, ApiResult, Sender};

const TIMEOUT: Duration = Duration::from_secs(120);

/// One chat completion.
pub async fn complete(system: &str, user: &str, max_tokens: u32) -> Result<String> {
    let cfg = ai_config().ok_or_else(|| anyhow!("Chưa cấu hình AI trên server ([ai] trong zl-sv.toml)"))?;
    let client = reqwest::Client::builder().timeout(TIMEOUT).build()?;
    let url = format!("{}/chat/completions", cfg.url.trim_end_matches('/'));
    let mut req = client.post(&url).json(&json!({
        "model": cfg.model,
        "messages": [{ "role": "system", "content": system }, { "role": "user", "content": user }],
        "max_tokens": max_tokens,
        "temperature": 0.3,
    }));
    if !cfg.api_key.is_empty() {
        req = req.bearer_auth(&cfg.api_key);
    }
    let resp = req.send().await.context("gọi AI")?;
    let status = resp.status();
    let v: Value = resp.json().await.context("đọc phản hồi AI")?;
    if !status.is_success() {
        return Err(anyhow!("AI trả lỗi {status}: {}", v["error"]["message"].as_str().unwrap_or("")));
    }
    let text = v["choices"][0]["message"]["content"].as_str().unwrap_or_default().trim().to_string();
    if text.is_empty() {
        return Err(anyhow!("AI không trả lời"));
    }
    Ok(text)
}

fn line(m: &Message) -> Option<String> {
    let text = match &m.body {
        MessageBody::Text { text, .. } => text.clone(),
        MessageBody::Media { caption, items } => {
            let what = if items.len() > 1 { format!("[{} tệp/ảnh]", items.len()) } else { "[ảnh/tệp]".into() };
            format!("{what} {caption}")
        }
        MessageBody::Link { url, title, .. } => format!("[liên kết] {title} {url}"),
        MessageBody::Sticker { .. } => "[nhãn dán]".into(),
        MessageBody::Unsupported { .. } => return None,
    };
    if m.recalled || text.trim().is_empty() {
        return None;
    }
    let who = if m.outgoing { "Tôi".to_string() } else { m.sender_name.clone() };
    Some(format!("{who}: {}", text.trim()))
}

async fn transcript(sender: &Sender, thread: &str, count: usize) -> ApiResult<String> {
    let t = thread.to_string();
    let msgs = sender.hub.db.run(move |db| db.recent_messages(&t, count)).await.map_err(internal)?;
    let lines: Vec<String> = msgs.iter().filter_map(line).collect();
    if lines.is_empty() {
        return Err(bad("Hội thoại chưa có tin chữ nào"));
    }
    Ok(lines.join("\n"))
}

/// `ai.summary {thread, count?}` → `{text}`; `ai.ask {thread, question, count?}` → `{text}`.
pub async fn command(sender: &Sender, name: &str, a: &Value) -> ApiResult<Value> {
    #[derive(Deserialize)]
    struct A {
        thread: String,
        #[serde(default)]
        count: Option<usize>,
        #[serde(default)]
        question: String,
    }
    let q: A = args(a)?;
    let count = q.count.unwrap_or(200).clamp(10, 1000);
    let chat = transcript(sender, &q.thread, count).await?;
    let text = match name {
        "ai.summary" => complete(
            "Bạn tóm tắt hội thoại nhắn tin cho người dùng. Trả lời bằng tiếng Việt, ngắn gọn: các ý chính dạng gạch đầu dòng, \
             việc cần làm hoặc câu hỏi đang chờ người dùng trả lời (nếu có). Không bịa thêm.",
            &chat,
            800,
        )
        .await,
        "ai.ask" => complete(
            "Bạn trả lời câu hỏi của người dùng dựa trên đoạn hội thoại nhắn tin dưới đây. Trả lời bằng tiếng Việt, ngắn gọn. \
             Nếu hội thoại không có thông tin thì nói rõ là không có.",
            &format!("Hội thoại:\n{chat}\n\nCâu hỏi: {}", q.question),
            800,
        )
        .await,
        _ => return Err(bad(format!("không có lệnh {name}"))),
    }
    .map_err(|e| bad(format!("{e:#}")))?;
    Ok(json!({ "text": text }))
}

/// `translate {text, to?}` → `{text}` (default target: Vietnamese).
pub async fn translate(a: &Value) -> ApiResult<Value> {
    #[derive(Deserialize)]
    struct T {
        text: String,
        #[serde(default)]
        to: String,
    }
    let t: T = args(a)?;
    let to = if t.to.trim().is_empty() { "tiếng Việt".to_string() } else { t.to };
    let out = complete(
        &format!("Dịch đoạn tin nhắn người dùng gửi sang {to}. Chỉ trả về bản dịch, giữ nguyên emoji và định dạng. Nếu đã là {to} thì dịch sang tiếng Anh."),
        &t.text,
        1000,
    )
    .await
    .map_err(|e| bad(format!("{e:#}")))?;
    Ok(json!({ "text": out }))
}

/// A reply in the user's name for an auto-reply rule with `ai`.
pub async fn auto_reply(sender: &Sender, thread: &str, instruction: &str) -> Result<String> {
    let chat = transcript(sender, thread, 30).await.map_err(|e| anyhow!("{e}"))?;
    let rule = if instruction.trim().is_empty() {
        "Người dùng đang bận. Trả lời lịch sự, ngắn, báo sẽ phản hồi sau."
    } else {
        instruction
    };
    complete(
        &format!(
            "Bạn soạn MỘT tin nhắn trả lời thay cho người dùng (\"Tôi\" trong hội thoại). Hướng dẫn của người dùng: {rule}\n\
             Viết tự nhiên, ngắn gọn, cùng ngôn ngữ với người kia. Chỉ trả về nội dung tin nhắn."
        ),
        &chat,
        300,
    )
    .await
}
