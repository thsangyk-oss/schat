//! Actions on behalf of clients: send text/sticker/files, react, recall, mark read, typing.
//!
//! Sends are idempotent per `client_msg_id`: a client that lost the ack and retries gets the
//! original `msg_id` back instead of a second message. Sends go out one at a time (a mutex)
//! so several devices sending at once cannot burst against Zalo's rate limits. Every Zalo error
//! with an auth code (600/-102) makes the account re-check its session.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use serde_json::Value;
use tokio::sync::Mutex;
use uuid::Uuid;
use zalo_core::chat::{self, ChatMessage, Thread};
use zalo_core::message_model::{DeliveryState, MessageKind};
use zalo_core::session::{Session, SessionError};
use zl_proto::{AccountState, ApiError, Event, MessageBody, MsgRef, RespData};

use crate::account::ZaloAccount;
use crate::ingest::{is_auth_error, Hub};
use crate::media;

/// Files uploaded by clients for `SendAttachments`, one folder per upload id.
pub const UPLOAD_DIR: &str = "uploads";
/// Zalo's own sticker type for regular stickers.
const STICKER_TYPE: u32 = 7;

pub struct Sender {
    pub(crate) hub: Arc<Hub>,
    pub(crate) account: Arc<ZaloAccount>,
    pub(crate) queue: Mutex<()>,
    /// Friends and groups, cached briefly (fetching all groups is slow).
    pub(crate) contacts: Mutex<Option<(std::time::Instant, Vec<zl_proto::Contact>, Vec<zl_proto::Contact>)>>,
}

pub(crate) type ApiResult<T> = Result<T, ApiError>;

impl Sender {
    pub fn new(hub: Arc<Hub>, account: Arc<ZaloAccount>) -> Arc<Self> {
        Arc::new(Self { hub, account, queue: Mutex::new(()), contacts: Mutex::new(None) })
    }

    // -- helpers ---------------------------------------------------------------------------

    pub(crate) fn ensure_online(&self) -> ApiResult<()> {
        if self.account.view().state != AccountState::Online {
            return Err(ApiError::NotSignedIn);
        }
        Ok(())
    }

    /// Map a Zalo failure for the client, and let the account re-check the session on auth codes.
    pub(crate) fn zalo(&self, e: anyhow::Error) -> ApiError {
        if is_auth_error(&e) {
            let account = self.account.clone();
            tokio::spawn(async move { account.on_auth_error().await });
        }
        zalo_error(e)
    }

    pub(crate) async fn is_group(&self, thread: &str) -> ApiResult<bool> {
        let t = thread.to_string();
        let known = self.hub.db.run(move |db| db.thread_is_group(&t)).await.map_err(internal)?;
        match known {
            Some(g) => Ok(g),
            // "My Cloud" (send2me) is a 1-1 thread that may have no message yet.
            None if self.account.session().await.login.is_some_and(|l| !l.send2me_id.is_empty() && l.send2me_id == thread) => {
                Ok(false)
            }
            None => Err(ApiError::NotFound),
        }
    }

    /// The upstream form of a stored message (needed to quote, react, recall).
    pub(crate) async fn stored(&self, msg_id: &str) -> ApiResult<ChatMessage> {
        let id = msg_id.to_string();
        let json = self.hub.db.run(move |db| db.chat_json(&id)).await.map_err(internal)?.ok_or(ApiError::NotFound)?;
        serde_json::from_str(&json).context("đọc tin đã lưu").map_err(internal)
    }

    pub(crate) async fn already_sent(&self, key: &str) -> ApiResult<Option<String>> {
        let k = key.to_string();
        self.hub.db.run(move |db| db.sent_msg_id(&k)).await.map_err(internal)
    }

    /// Remember the send and fold our own message in now; the WebSocket echo (same msg_id)
    /// is then a duplicate.
    pub(crate) async fn record_own(&self, key: &str, thread: &str, is_group: bool, mut m: ChatMessage) -> ApiResult<String> {
        if m.id.is_empty() {
            m.id = format!("out_{key}");
        }
        m.is_outgoing = true;
        // zalo-core labels its own sends "Tôi"; clients show the account name like Zalo does.
        if let Some(name) = self.account.view().display_name {
            m.sender = name;
        } else if m.sender.is_empty() {
            m.sender = "Tôi".into();
        }
        if m.ts == 0 {
            m.ts = crate::db::now_ms();
        }
        let (k, id) = (key.to_string(), m.id.clone());
        self.hub.db.run(move |db| db.record_sent(&k, &id)).await.map_err(internal)?;
        // Empty name keeps the stored one (see Db::record_message).
        let shell = Thread { id: thread.to_string(), is_group, ..Default::default() };
        self.hub.ingest_message(&shell, &m).await.map_err(internal)?;
        Ok(m.id)
    }

    // -- commands --------------------------------------------------------------------------

    pub async fn send_text(
        &self,
        thread: String,
        client_msg_id: Uuid,
        text: String,
        mentions: Vec<zl_proto::Mention>,
        reply_to: Option<MsgRef>,
    ) -> ApiResult<RespData> {
        if text.trim().is_empty() {
            return Err(ApiError::Internal("tin nhắn trống".into()));
        }
        self.ensure_online()?;
        let _turn = self.queue.lock().await;
        let key = client_msg_id.to_string();
        if let Some(msg_id) = self.already_sent(&key).await? {
            return Ok(RespData::Sent { client_msg_id, msg_id });
        }
        let is_group = self.is_group(&thread).await?;
        let quoted = match &reply_to {
            Some(r) => Some(self.stored(&r.msg_id).await?),
            None => None,
        };

        let session = self.account.session().await;
        let resp = match &quoted {
            Some(q) => chat::send_quote_message(&session, &thread, &text, q, is_group).await,
            None if is_group && !mentions.is_empty() => {
                crate::zapi::send_group_mention(&session, &thread, &text, &mentions).await
            }
            None if is_group => chat::send_group_message(&session, &thread, &text).await,
            None => chat::send_message(&session, &thread, &text).await,
        }
        .map_err(|e| self.zalo(e))?;

        let mut sent = ChatMessage {
            id: extract_msg_id(&resp).unwrap_or_default(),
            client_message_id: key.clone(),
            text,
            kind: MessageKind::Text,
            delivery: DeliveryState::ServerAccepted,
            reply_to_id: reply_to.map(|r| r.msg_id),
            reply_to_sender: quoted.as_ref().map(|q| q.sender.clone()),
            reply_to_text: quoted.as_ref().map(|q| q.text.clone()),
            ..Default::default()
        };
        // Keep the @mentions the way Zalo stores them, so every device draws them (GetExtras).
        if !mentions.is_empty() {
            let list: Vec<Value> = mentions
                .iter()
                .map(|m| serde_json::json!({ "uid": m.user, "pos": m.pos, "len": m.len, "type": if m.user == "-1" { 1 } else { 0 } }))
                .collect();
            sent.wire_ref.fields.insert("mentions".into(), Value::Array(list));
        }
        let msg_id = self.record_own(&key, &thread, is_group, sent).await?;
        Ok(RespData::Sent { client_msg_id, msg_id })
    }

    pub async fn send_sticker(&self, thread: String, client_msg_id: Uuid, sticker_id: u64, cate_id: u64) -> ApiResult<RespData> {
        self.ensure_online()?;
        let _turn = self.queue.lock().await;
        let key = client_msg_id.to_string();
        if let Some(msg_id) = self.already_sent(&key).await? {
            return Ok(RespData::Sent { client_msg_id, msg_id });
        }
        let is_group = self.is_group(&thread).await?;
        let session = self.account.session().await;
        let resp = chat::send_sticker(&session, &thread, sticker_id, cate_id, STICKER_TYPE, is_group)
            .await
            .map_err(|e| self.zalo(e))?;
        let sent = ChatMessage {
            id: extract_msg_id(&resp).unwrap_or_default(),
            client_message_id: key.clone(),
            kind: MessageKind::Sticker,
            sticker_id: Some(sticker_id),
            sticker_cate_id: Some(cate_id),
            sticker_type: Some(STICKER_TYPE),
            delivery: DeliveryState::ServerAccepted,
            ..Default::default()
        };
        let msg_id = self.record_own(&key, &thread, is_group, sent).await?;
        Ok(RespData::Sent { client_msg_id, msg_id })
    }

    /// Sends each uploaded file as its own message. Each file is idempotent on its own
    /// (`client_msg_id#index`), so a retry after a partial failure only sends the rest.
    /// Returns the msg_id of the last file.
    pub async fn send_attachments(&self, thread: String, client_msg_id: Uuid, upload_ids: Vec<String>) -> ApiResult<RespData> {
        if upload_ids.is_empty() || upload_ids.len() > 50 {
            return Err(ApiError::Internal("cần 1–50 tệp".into()));
        }
        self.ensure_online()?;
        let _turn = self.queue.lock().await;
        let is_group = self.is_group(&thread).await?;
        let mut last = String::new();
        for (i, upload) in upload_ids.iter().enumerate() {
            let key = format!("{client_msg_id}#{i}");
            if let Some(id) = self.already_sent(&key).await? {
                last = id;
                continue;
            }
            let path = upload_path(Path::new(UPLOAD_DIR), upload).ok_or(ApiError::NotFound)?;
            let session: Session = self.account.session().await;
            let (_resp, mut m) =
                chat::send_attachment(&session, &thread, is_group, &path, "").await.map_err(|e| self.zalo(e))?;
            m.client_message_id = key.clone();
            // zalo-core's local echo of an upload has kind "unknown": a photo shows as one at once
            // (Zalo's own echo then fills in the rest, see Hub::upgrade_placeholder).
            if m.kind == zalo_core::message_model::MessageKind::Unknown && looks_like_sent_photo(&m) {
                m.kind = zalo_core::message_model::MessageKind::Photo;
            }
            last = self.record_own(&key, &thread, is_group, m).await?;
            if let Some(dir) = path.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        Ok(RespData::Sent { client_msg_id, msg_id: last })
    }

    pub async fn react(&self, target: MsgRef, reaction: String) -> ApiResult<RespData> {
        if reaction.trim().is_empty() || reaction.len() > 32 {
            return Err(ApiError::Internal("reaction không hợp lệ".into()));
        }
        self.ensure_online()?;
        let is_group = self.is_group(&target.thread).await?;
        let original = self.stored(&target.msg_id).await?;
        let session = self.account.session().await;
        chat::send_reaction(&session, &target.thread, is_group, &original, &reaction)
            .await
            .map_err(|e| self.zalo(e))?;

        let id = target.msg_id.clone();
        let me = session.login.as_ref().map(|l| l.uin.clone()).unwrap_or_else(|| "me".into());
        // Store Zalo's code ("/-heart"), the form its own reaction events carry.
        // Stored as the emoji Zalo's own reaction events carry; an empty one clears mine.
        let (_, r_type) = chat::reaction_code_and_type(&reaction);
        let r = if r_type == -1 { String::new() } else { zalo_core::reactions::emoji_for_type(r_type).to_string() };
        let reactions = self
            .hub
            .db
            .run(move |db| Ok(db.apply_reaction(&id, &me, (!r.is_empty()).then_some(r.as_str()), true)?.map(|m| m.reactions)))
            .await
            .map_err(internal)?;
        if let Some(reactions) = reactions {
            self.hub.publish(Event::ReactionsChanged { msg: target, reactions }).await.map_err(internal)?;
        }
        Ok(RespData::Ok)
    }

    pub async fn recall(&self, target: MsgRef) -> ApiResult<RespData> {
        self.ensure_online()?;
        let is_group = self.is_group(&target.thread).await?;
        let original = self.stored(&target.msg_id).await?;
        if !original.is_outgoing {
            return Err(ApiError::Internal("chỉ thu hồi được tin của mình".into()));
        }
        let session = self.account.session().await;
        chat::recall_message(&session, &target.thread, is_group, &original).await.map_err(|e| self.zalo(e))?;

        let id = target.msg_id.clone();
        self.hub
            .db
            .run(move |db| {
                if let Some(mut msg) = db.message_proto(&id)? {
                    msg.recalled = true;
                    msg.body = MessageBody::Text { text: String::new(), mentions: vec![] };
                    db.replace_proto(&msg)?;
                }
                Ok(())
            })
            .await
            .map_err(internal)?;
        self.hub.publish(Event::MessageRecalled(target)).await.map_err(internal)?;
        Ok(RespData::Ok)
    }

    pub async fn mark_read(&self, thread: String, up_to: String) -> ApiResult<RespData> {
        self.ensure_online()?;
        let is_group = self.is_group(&thread).await?;
        // Privacy option: read here, but do not tell the sender.
        if !crate::ext::on("privacy_seen") {
            let session = self.account.session().await;
            chat::send_seen_v2(&session, &thread, is_group, &up_to).await.map_err(|e| self.zalo(e))?;
        }
        let (t, m) = (thread.clone(), up_to.clone());
        let seq = self.hub.db.run(move |db| db.mark_read(&t, &m)).await.map_err(internal)?;
        let _ = self.hub.live.send((seq, Event::ReadUpTo { thread, msg: up_to }));
        Ok(RespData::Ok)
    }

    pub async fn typing(&self, thread: String) -> ApiResult<RespData> {
        if crate::ext::on("privacy_typing") {
            return Ok(RespData::Ok);
        }
        self.ensure_online()?;
        let is_group = self.is_group(&thread).await?;
        let session = self.account.session().await;
        chat::send_typing_indicator(&session, &thread, is_group).await.map_err(|e| self.zalo(e))?;
        Ok(RespData::Ok)
    }

    pub async fn fetch_media_now(&self, media_id: String) -> ApiResult<RespData> {
        let id = media_id.clone();
        let changed = self.hub.db.run(move |db| db.force_media(&id)).await.map_err(internal)?;
        if changed {
            media::publish_state(&self.hub, &media_id).await.map_err(internal)?;
            self.hub.media_wake.notify_one();
            return Ok(RespData::Ok);
        }
        // Nothing to force: either already downloaded, or unknown.
        let id = media_id.clone();
        match self.hub.db.run(move |db| db.media_file(&id, "original")).await.map_err(internal)? {
            Some(_) => Ok(RespData::Ok),
            None => Err(ApiError::NotFound),
        }
    }
}

/// Where an upload lives: `uploads/<uuid>/<file name>`. Only well-formed ids resolve, so a
/// client cannot point the server at arbitrary files.
pub fn upload_path(base: &Path, upload_id: &str) -> Option<PathBuf> {
    let id = Uuid::parse_str(upload_id).ok()?;
    let dir = base.join(id.simple().to_string());
    std::fs::read_dir(&dir).ok()?.flatten().map(|e| e.path()).find(|p| p.is_file())
}

/// Keep a client-supplied file name harmless: no directories, no control characters.
pub fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base.chars().filter(|c| !c.is_control()).collect::<String>().trim().trim_start_matches('.').to_string();
    let cleaned: String = cleaned.chars().take(120).collect();
    if cleaned.is_empty() { "tep".into() } else { cleaned }
}

pub(crate) fn extract_msg_id(resp: &Value) -> Option<String> {
    match resp.get("data")?.get("msgId")? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn zalo_error(e: anyhow::Error) -> ApiError {
    match e.downcast_ref::<SessionError>() {
        Some(se) => ApiError::Zalo { code: se.code, message: se.message.clone() },
        None => ApiError::Internal(zalo_core::session::redact_secret(&format!("{e:#}"))),
    }
}

pub(crate) fn internal(e: anyhow::Error) -> ApiError {
    ApiError::Internal(format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn msg_id_from_string_or_number() {
        assert_eq!(extract_msg_id(&json!({"data": {"msgId": "123"}})).as_deref(), Some("123"));
        assert_eq!(extract_msg_id(&json!({"data": {"msgId": 456}})).as_deref(), Some("456"));
        assert_eq!(extract_msg_id(&json!({"data": {}})), None);
        assert_eq!(extract_msg_id(&json!({"data": {"msgId": ""}})), None);
    }

    #[test]
    fn zalo_errors_keep_their_code() {
        let e: anyhow::Error = SessionError::new(-1001, "x").into();
        assert_eq!(zalo_error(e), ApiError::Zalo { code: -1001, message: "x".into() });
    }

    #[test]
    fn file_names_and_upload_ids_are_contained() {
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("C:\\x\\Báo cáo.xlsx"), "Báo cáo.xlsx");
        assert_eq!(safe_file_name(".bashrc"), "bashrc");
        assert_eq!(safe_file_name(""), "tep");
        let base = std::env::temp_dir().join(format!("zl-upload-test-{}", std::process::id()));
        let id = Uuid::new_v4();
        std::fs::create_dir_all(base.join(id.simple().to_string())).unwrap();
        std::fs::write(base.join(id.simple().to_string()).join("a.txt"), b"x").unwrap();
        assert!(upload_path(&base, &id.to_string()).unwrap().ends_with("a.txt"));
        assert_eq!(upload_path(&base, "../etc"), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn refuses_when_signed_out() {
        let hub = Hub::new(crate::db::Db::open_in_memory().unwrap());
        let sender = Sender::new(hub, ZaloAccount::new_signed_out().unwrap());
        let r = sender.send_text("t".into(), Uuid::nil(), "hi".into(), vec![], None).await;
        assert_eq!(r, Err(ApiError::NotSignedIn));
        let r = sender.typing("t".into()).await;
        assert_eq!(r, Err(ApiError::NotSignedIn));
    }
}

/// zalo-core's local echo of an uploaded image: kind "unknown", the CDN URL in `link_url` and
/// "Hình ảnh Zalo" as `link_src`.
pub(crate) fn looks_like_sent_photo(m: &ChatMessage) -> bool {
    let url = m.link_url.as_deref().unwrap_or_default();
    m.kind == zalo_core::message_model::MessageKind::Unknown
        && url.starts_with("http")
        && (m.link_src.as_deref().is_some_and(|s| s.contains("Hình ảnh"))
            || [".jpg", ".jpeg", ".png", ".webp", ".gif"].iter().any(|e| url.to_ascii_lowercase().ends_with(e)))
}
