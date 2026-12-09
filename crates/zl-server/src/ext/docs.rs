//! `doc.preview {msg_id}`: the text of a document attachment the server has downloaded.

use serde::Deserialize;
use serde_json::{json, Value};

use super::{args, bad, doc_extract};
use crate::send::{internal, ApiResult, Sender};

/// Bigger files are not opened (a preview, not a converter).
const MAX_BYTES: u64 = 30 << 20;
const MAX_CHARS: usize = 200_000;

pub async fn preview(sender: &Sender, a: &Value) -> ApiResult<Value> {
    #[derive(Deserialize)]
    struct D {
        msg_id: String,
        #[serde(default)]
        file_name: String,
    }
    let d: D = args(a)?;
    let id = d.msg_id.clone();
    let file = sender.hub.db.run(move |db| db.media_file(&id, "original")).await.map_err(internal)?;
    let Some((state, Some(path), _mime)) = file else { return Err(bad("Server chưa tải tệp này")) };
    if state != "Ready" {
        return Err(bad("Server chưa tải xong tệp này"));
    }
    let name = if d.file_name.is_empty() { path.clone() } else { d.file_name.clone() };
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    let text = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
        if meta.len() > MAX_BYTES {
            return Err("Tệp quá lớn để xem trước".into());
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        doc_extract::extract_text(&bytes, &ext)
    })
    .await
    .map_err(|e| bad(e.to_string()))?
    .map_err(bad)?;
    let truncated = text.chars().count() > MAX_CHARS;
    let text: String = text.chars().take(MAX_CHARS).collect();
    Ok(json!({ "text": text, "truncated": truncated }))
}
