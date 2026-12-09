//! Voice messages: the app records and uploads audio (any format ffmpeg reads, usually WAV), the
//! server converts it to AAC (ADTS, what Zalo's own clients send) and posts it as a voice message.

use std::path::Path;

use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;
use zalo_core::chat;

use super::{args, bad};
use crate::send::{upload_path, ApiResult, Sender, UPLOAD_DIR};

/// `voice.send {thread, upload_id, duration_s, client_msg_id?}` → `{msg_id}`.
pub async fn send(sender: &Sender, a: &Value) -> ApiResult<Value> {
    #[derive(Deserialize)]
    struct V {
        thread: String,
        upload_id: String,
        duration_s: u64,
        #[serde(default)]
        client_msg_id: Option<Uuid>,
    }
    let v: V = args(a)?;
    sender.ensure_online()?;
    let key = v.client_msg_id.unwrap_or_else(Uuid::new_v4).to_string();
    if let Some(id) = sender.already_sent(&key).await? {
        return Ok(json!({ "msg_id": id }));
    }
    let src = upload_path(Path::new(UPLOAD_DIR), &v.upload_id).ok_or(zl_proto::ApiError::NotFound)?;
    let dir = src.parent().map(Path::to_path_buf).unwrap_or_default();
    let out = dir.join(format!("voice_{}.aac", Uuid::new_v4().simple()));
    let status = tokio::process::Command::new(std::env::var("ZL_FFMPEG").unwrap_or_else(|_| "ffmpeg".into()))
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(&src)
        .args(["-ac", "1", "-ar", "16000", "-c:a", "aac", "-b:a", "64k", "-f", "adts"])
        .arg(&out)
        .status()
        .await
        .map_err(|e| bad(format!("không chạy được ffmpeg: {e}")))?;
    if !status.success() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(bad("không chuyển được âm thanh sang AAC"));
    }
    let is_group = sender.is_group(&v.thread).await?;
    let session = sender.account.session().await;
    let res = chat::send_voice_message(&session, &v.thread, is_group, &out, "audio/aac", v.duration_s.max(1)).await;
    let _ = std::fs::remove_dir_all(&dir);
    let (_resp, mut m) = res.map_err(|e| sender.zalo(e))?;
    m.client_message_id = key.clone();
    let id = sender.record_own(&key, &v.thread, is_group, m).await?;
    Ok(json!({ "msg_id": id }))
}
