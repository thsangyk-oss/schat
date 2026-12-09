//! MCP server (Model Context Protocol, JSON-RPC 2.0 over HTTP POST `/mcp`) so an AI assistant on
//! this machine can read and send Zalo messages. Only on the loopback listener, only while the
//! "mcp" feature is on, and only with the bearer token in `<data>/mcp_token` (created on first
//! use, mode 0600; the app shows it under Settings → Tính năng mở rộng).

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use uuid::Uuid;
use zl_proto::{MessageBody, RespData};

use super::on;
use crate::send::Sender;

const TOKEN_FILE: &str = "mcp_token";

/// The access token (created when missing).
pub fn token() -> std::io::Result<String> {
    if let Ok(t) = std::fs::read_to_string(TOKEN_FILE) {
        if t.trim().len() >= 32 {
            return Ok(t.trim().to_string());
        }
    }
    let t = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    use std::os::unix::fs::OpenOptionsExt;
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(TOKEN_FILE)?;
    f.write_all(t.as_bytes())?;
    Ok(t)
}

pub fn router(sender: Arc<Sender>) -> Router {
    Router::new().route("/mcp", post(handle)).with_state(sender)
}

async fn handle(State(sender): State<Arc<Sender>>, headers: HeaderMap, Json(req): Json<Value>) -> Response {
    if !on("mcp") {
        return (StatusCode::NOT_FOUND, "MCP đang tắt").into_response();
    }
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
    let ok = token().is_ok_and(|t| auth.strip_prefix("Bearer ").is_some_and(|a| a.trim() == t));
    if !ok {
        return (StatusCode::UNAUTHORIZED, "cần mã truy cập MCP").into_response();
    }
    let id = req.get("id").cloned();
    let method = req["method"].as_str().unwrap_or("");
    // Notifications get no answer.
    if id.is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": req["params"]["protocolVersion"].as_str().unwrap_or("2025-03-26"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "schat-zalo", "version": env!("CARGO_PKG_VERSION") },
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => call(&sender, &req["params"]).await,
        _ => Err((-32601, format!("không có phương thức {method}"))),
    };
    let body = match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    };
    Json(body).into_response()
}

fn tools() -> Value {
    json!([
        {
            "name": "list_threads",
            "description": "Các hội thoại Zalo gần nhất (id, tên, nhóm hay không, tin cuối, số chưa đọc).",
            "inputSchema": { "type": "object", "properties": { "limit": { "type": "integer", "default": 30 } } }
        },
        {
            "name": "read_messages",
            "description": "Tin nhắn mới nhất của một hội thoại (cũ trước, mới sau).",
            "inputSchema": { "type": "object", "required": ["thread"], "properties": {
                "thread": { "type": "string", "description": "id hội thoại từ list_threads" },
                "limit": { "type": "integer", "default": 50 } } }
        },
        {
            "name": "search_messages",
            "description": "Tìm tin nhắn (không dấu). Hỗ trợ from:tên, after:YYYY-MM-DD, before:YYYY-MM-DD, has:photo|file|link.",
            "inputSchema": { "type": "object", "required": ["query"], "properties": {
                "query": { "type": "string" }, "thread": { "type": "string" } } }
        },
        {
            "name": "send_message",
            "description": "Gửi một tin nhắn chữ vào hội thoại Zalo (thay mặt chủ tài khoản).",
            "inputSchema": { "type": "object", "required": ["thread", "text"], "properties": {
                "thread": { "type": "string" }, "text": { "type": "string" } } }
        }
    ])
}

fn text_result(v: impl ToString) -> Value {
    json!({ "content": [{ "type": "text", "text": v.to_string() }] })
}

fn msg_line(m: &zl_proto::Message) -> Value {
    let text = match &m.body {
        MessageBody::Text { text, .. } => text.clone(),
        MessageBody::Media { caption, items } => format!("[{} tệp/ảnh] {caption}", items.len()),
        MessageBody::Link { url, title, .. } => format!("[liên kết] {title} {url}"),
        MessageBody::Sticker { .. } => "[nhãn dán]".into(),
        MessageBody::Unsupported { kind, .. } => format!("[{kind}]"),
    };
    json!({ "id": m.id, "from": if m.outgoing { "Tôi".to_string() } else { m.sender_name.clone() }, "ts_ms": m.ts_ms,
            "text": if m.recalled { "[đã thu hồi]".to_string() } else { text } })
}

async fn call(sender: &Arc<Sender>, p: &Value) -> Result<Value, (i64, String)> {
    let args = &p["arguments"];
    let db = &sender.hub.db;
    let err = |e: anyhow::Error| (-32000, format!("{e:#}"));
    match p["name"].as_str().unwrap_or("") {
        "list_threads" => {
            let limit = args["limit"].as_u64().unwrap_or(30).clamp(1, 200) as usize;
            let threads = db.run(move |db| db.threads(0, limit)).await.map_err(err)?;
            let list: Vec<Value> = threads
                .iter()
                .map(|t| json!({ "id": t.id, "name": t.name, "is_group": t.is_group, "last": t.last_msg_preview,
                                  "last_ts_ms": t.last_msg_ts_ms, "unread": t.unread }))
                .collect();
            Ok(text_result(Value::Array(list)))
        }
        "read_messages" => {
            let thread = args["thread"].as_str().unwrap_or_default().to_string();
            let limit = args["limit"].as_u64().unwrap_or(50).clamp(1, 500) as usize;
            let msgs = db.run(move |db| db.recent_messages(&thread, limit)).await.map_err(err)?;
            Ok(text_result(Value::Array(msgs.iter().map(msg_line).collect())))
        }
        "search_messages" => {
            let mut f = super::search::parse(args["query"].as_str().unwrap_or_default());
            if let Some(t) = args["thread"].as_str().filter(|t| !t.is_empty()) {
                f.thread = Some(t.to_string());
            }
            f.limit = 50;
            let msgs = db.run(move |db| db.search_filtered(&f)).await.map_err(err)?;
            let list: Vec<Value> = msgs
                .iter()
                .map(|m| {
                    let mut v = msg_line(m);
                    v["thread"] = json!(m.thread);
                    v
                })
                .collect();
            Ok(text_result(Value::Array(list)))
        }
        "send_message" => {
            let thread = args["thread"].as_str().unwrap_or_default().to_string();
            let text = args["text"].as_str().unwrap_or_default().to_string();
            match sender.send_text(thread, Uuid::new_v4(), text, vec![], None).await {
                Ok(RespData::Sent { msg_id, .. }) => Ok(text_result(format!("Đã gửi (msg_id {msg_id})"))),
                Ok(_) => Ok(text_result("Đã gửi")),
                Err(e) => Err((-32000, e.to_string())),
            }
        }
        other => Err((-32602, format!("không có công cụ {other}"))),
    }
}
