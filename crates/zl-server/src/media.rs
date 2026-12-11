//! Media pipeline: every photo/video/voice/file seen is queued in `zl.db` and downloaded to
//! `media/` on this server, because Zalo's CDN URLs expire.
//!
//! Policy: thumbnails (and voice notes, which are tiny) always download. Originals download
//! only when the network is not metered — unless the setting says otherwise, or a client asked
//! for one item (`FetchMediaNow`). Network state comes from NetworkManager's global `Metered`
//! property, which marks phone hotspots as metered.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::io::AsyncWriteExt;
use tracing::{debug, info, warn};
use zalo_core::chat::ChatMessage;
use zalo_core::message_model::MessageKind;
use zl_proto::{Event, MediaInfo, MediaState, Message, MessageBody};

use crate::account::ZaloAccount;
use crate::db::MediaJob;
use crate::ingest::Hub;

pub const MEDIA_DIR: &str = "media";
const NETWORK_POLL: Duration = Duration::from_secs(30);
const MAX_ATTEMPTS: i64 = 8;
/// Zalo's CDN can answer 404 for a few seconds after a (forwarded) photo arrives, so "gone"
/// answers are retried this many times (2, 4, 8 min apart) before the item is marked Expired.
pub(crate) const GONE_ATTEMPTS: i64 = 4;
/// On start, items that expired within this window get another chance.
const RETRY_EXPIRED_WITHIN_MS: i64 = 2 * 24 * 3600 * 1000;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// What the `media_mode` setting allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaMode {
    /// Originals on Wi-Fi only (default).
    Auto,
    /// Always download originals, even on 4G.
    All,
    /// Never download originals automatically.
    Thumbs,
}

impl MediaMode {
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_value(serde_json::Value::String(s.into())).ok()
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::All => "all",
            Self::Thumbs => "thumbs",
        }
    }
}

/// One download to queue for a message: `(role, url, always)`.
pub struct Wanted {
    pub role: &'static str,
    pub url: String,
    /// Downloads even when originals are deferred (voice notes are small).
    pub always: bool,
}

fn http_url(u: &Option<String>) -> Option<String> {
    u.as_deref().map(str::trim).filter(|u| u.starts_with("https://") || u.starts_with("http://")).map(str::to_string)
}

/// The downloads a message needs, by kind.
pub fn wanted(m: &ChatMessage) -> Vec<Wanted> {
    let thumb = http_url(&m.link_thumb);
    let original = http_url(&m.photo_original_url).or_else(|| http_url(&m.link_url));
    let mut out = Vec::new();
    match m.kind {
        MessageKind::Photo | MessageKind::Video => {
            if let Some(t) = thumb.clone().or_else(|| (m.kind == MessageKind::Photo).then(|| original.clone()).flatten()) {
                out.push(Wanted { role: "thumb", url: t, always: true });
            }
            if let Some(o) = original {
                out.push(Wanted { role: "original", url: o, always: false });
            }
        }
        MessageKind::Voice => {
            if let Some(o) = original {
                out.push(Wanted { role: "original", url: o, always: true });
            }
        }
        MessageKind::File => {
            if let Some(o) = original {
                out.push(Wanted { role: "original", url: o, always: false });
            }
        }
        _ => {}
    }
    out
}

/// Initial client-visible states for a message about to be stored.
pub fn initial_states(msg: &mut Message, wants: &[Wanted], thumbs_only: bool) {
    let MessageBody::Media { items, .. } = &mut msg.body else { return };
    let Some(item) = items.first_mut() else { return };
    let state_for = |role: &str| match wants.iter().find(|w| w.role == role) {
        None => MediaState::Failed,
        Some(w) if role == "original" && thumbs_only && !w.always => MediaState::WaitingForWifi,
        Some(_) => MediaState::Pending,
    };
    item.thumb = state_for("thumb");
    item.original = state_for("original");
    if item.thumb == MediaState::Failed && wants.iter().any(|w| w.role == "original") {
        // No separate thumbnail (voice, file): the original doubles as one when it arrives.
        item.thumb = item.original;
    }
}

pub fn parse_state(s: &str) -> MediaState {
    match s {
        "Ready" => MediaState::Ready,
        "WaitingForWifi" => MediaState::WaitingForWifi,
        "Failed" => MediaState::Failed,
        "Expired" => MediaState::Expired,
        _ => MediaState::Pending,
    }
}

/// Re-read a message's media rows, store the updated client view and announce it.
pub async fn publish_state(hub: &Hub, msg_id: &str) -> Result<()> {
    let id = msg_id.to_string();
    let updated = hub
        .db
        .run(move |db| {
            let Some(mut msg) = db.message_proto(&id)? else { return Ok(None) };
            let rows = db.media_states(&id)?;
            let MessageBody::Media { items, .. } = &mut msg.body else { return Ok(None) };
            let Some(item) = items.first_mut() else { return Ok(None) };
            for (role, state, size) in &rows {
                let st = parse_state(state);
                match role.as_str() {
                    "thumb" => item.thumb = st,
                    _ => {
                        item.original = st;
                        if let Some(sz) = size {
                            item.size_bytes = Some(*sz as u64);
                        }
                    }
                }
            }
            if !rows.iter().any(|(r, ..)| r == "thumb") {
                item.thumb = item.original;
            }
            let info: MediaInfo = item.clone();
            db.replace_proto(&msg)?;
            let seq = db.record_event(&Event::MediaUpdated(info.clone()))?;
            Ok(Some((seq, info)))
        })
        .await?;
    if let Some((seq, info)) = updated {
        let _ = hub.live.send((seq, Event::MediaUpdated(info)));
    }
    Ok(())
}

/// Queue media of messages stored before the pipeline existed.
async fn backfill(hub: &Hub) -> Result<()> {
    let rows = hub.db.run(|db| db.messages_missing_media()).await?;
    if rows.is_empty() {
        return Ok(());
    }
    let thumbs_only = hub.thumbs_only.load(Ordering::Relaxed);
    let mut queued = 0;
    for (msg_id, thread_id, json) in rows {
        let Ok(m) = serde_json::from_str::<ChatMessage>(&json) else { continue };
        let wants = wanted(&m);
        let kind = format!("{:?}", m.kind);
        let id = msg_id.clone();
        hub.db
            .run(move |db| {
                for w in &wants {
                    let state = if w.role == "original" && thumbs_only && !w.always { "WaitingForWifi" } else { "Pending" };
                    db.enqueue_media(&id, w.role, &thread_id, &kind, &w.url, w.always, state)?;
                }
                Ok(())
            })
            .await?;
        publish_state(hub, &msg_id).await?;
        queued += 1;
    }
    info!(queued, "đã đưa media của tin cũ vào hàng đợi tải");
    hub.media_wake.notify_one();
    Ok(())
}

/// Background worker: watches the network and drains the download queue.
pub async fn run(hub: Arc<Hub>, account: Arc<ZaloAccount>) {
    if let Err(e) = std::fs::create_dir_all(MEDIA_DIR) {
        warn!("không tạo được thư mục media: {e}");
    }
    match hub.db.run(|db| db.retry_recent_expired(RETRY_EXPIRED_WITHIN_MS)).await {
        Ok(ids) if !ids.is_empty() => {
            info!(count = ids.len(), "thử tải lại media vừa bị bỏ");
            for id in ids {
                let _ = publish_state(&hub, &id).await;
            }
        }
        Ok(_) => {}
        Err(e) => warn!("không đưa lại được media hết hạn: {e:#}"),
    }
    apply_policy(&hub).await;
    if let Err(e) = backfill(&hub).await {
        warn!("không bổ sung được hàng đợi media: {e:#}");
    }
    tokio::spawn(watch_network(hub.clone()));
    loop {
        let thumbs_only = hub.thumbs_only.load(Ordering::Relaxed);
        let job = hub.db.run(move |db| db.next_media_job(thumbs_only)).await;
        match job {
            Ok(Some(job)) => {
                let session = account.session().await;
                download(&hub, &session.http, job, Path::new(MEDIA_DIR)).await;
            }
            Ok(None) => {
                // Sleep until woken (new media, policy change, forced item) or retries come due.
                let _ = tokio::time::timeout(Duration::from_secs(60), hub.media_wake.notified()).await;
            }
            Err(e) => {
                warn!("hàng đợi media lỗi: {e:#}");
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }
    }
}

async fn download<C: HttpGet>(hub: &Hub, http: &C, job: MediaJob, base: &Path) {
    let thread = hub
        .db
        .run({
            let id = job.msg_id.clone();
            move |db| db.media_thread(&id)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "unknown".into());
    let res = tokio::time::timeout(DOWNLOAD_TIMEOUT, fetch_to_file(http, &job, &thread, base)).await;
    let (msg_id, role) = (job.msg_id.clone(), job.role.clone());
    let outcome = match res {
        Ok(Ok((path, mime, size))) => {
            debug!(msg = %msg_id, %role, size, "đã tải media");
            hub.db.run(move |db| db.finish_media(&msg_id, &role, &path, &mime, size)).await
        }
        Ok(Err(e)) => {
            let text = format!("{e:#}");
            let gone = text.contains("HTTP 403") || text.contains("HTTP 404") || text.contains("HTTP 410");
            let attempts = job.attempts + 1;
            let final_state = if gone && attempts >= GONE_ATTEMPTS {
                Some("Expired")
            } else if attempts >= MAX_ATTEMPTS {
                Some("Failed")
            } else {
                None
            };
            let retry_ms = (60_000i64 << attempts.min(8)).min(6 * 3600 * 1000);
            if final_state.is_some() {
                warn!(msg = %msg_id, %role, "bỏ tải media: {text}");
            } else {
                debug!(msg = %msg_id, %role, attempts, "tải media lỗi, sẽ thử lại: {text}");
            }
            hub.db.run(move |db| db.fail_media(&msg_id, &role, &text, final_state, retry_ms)).await
        }
        Err(_) => {
            let (m, r) = (msg_id.clone(), role.clone());
            hub.db.run(move |db| db.fail_media(&m, &r, "quá thời gian tải", None, 600_000)).await
        }
    };
    if let Err(e) = outcome {
        warn!("không cập nhật được trạng thái media: {e:#}");
        tokio::time::sleep(Duration::from_secs(5)).await;
        return;
    }
    if let Err(e) = publish_state(hub, &job.msg_id).await {
        warn!("không báo được trạng thái media: {e:#}");
    }
}

/// Minimal HTTP surface used for downloads (so tests need no network).
pub trait HttpGet: Sync {
    fn get_stream(
        &self,
        url: &str,
    ) -> impl std::future::Future<Output = Result<(Option<String>, Box<dyn ChunkSource + Send>)>> + Send;
}

pub trait ChunkSource {
    fn next_chunk(&mut self) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<Vec<u8>>>> + Send + '_>>;
}

struct ReqwestBody(reqwest::Response);

impl ChunkSource for ReqwestBody {
    fn next_chunk(&mut self) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<Vec<u8>>>> + Send + '_>> {
        Box::pin(async move { Ok(self.0.chunk().await.map_err(|e| e.without_url())?.map(|b| b.to_vec())) })
    }
}

impl HttpGet for reqwest::Client {
    async fn get_stream(&self, url: &str) -> Result<(Option<String>, Box<dyn ChunkSource + Send>)> {
        let resp = self.get(url).send().await.map_err(|e| e.without_url()).context("kết nối CDN")?;
        let status = resp.status();
        if !status.is_success() {
            anyhow::bail!("HTTP {}", status.as_u16());
        }
        let mime = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(';').next().unwrap_or(v).trim().to_string());
        Ok((mime, Box::new(ReqwestBody(resp))))
    }
}

/// Keep ids safe as path components.
pub fn sanitize(s: &str) -> String {
    let out: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if out.is_empty() { "_".into() } else { out }
}

fn extension(url: &str, mime: Option<&str>, kind: &str) -> String {
    let from_url = url
        .split(['?', '#'])
        .next()
        .and_then(|p| p.rsplit('/').next())
        .and_then(|name| name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()))
        .filter(|e| (1..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()));
    if let Some(e) = from_url {
        return e;
    }
    match mime.unwrap_or("") {
        "image/jpeg" => "jpg".into(),
        "image/png" => "png".into(),
        "image/webp" => "webp".into(),
        "image/gif" => "gif".into(),
        "video/mp4" => "mp4".into(),
        "audio/aac" | "audio/x-aac" => "aac".into(),
        "audio/mp4" | "audio/m4a" => "m4a".into(),
        _ => match kind {
            "Photo" => "jpg".into(),
            "Video" => "mp4".into(),
            _ => "bin".into(),
        },
    }
}

pub fn mime_for(path: &str) -> &'static str {
    match Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("") {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "mp4" => "video/mp4",
        "aac" => "audio/aac",
        "m4a" => "audio/mp4",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

async fn fetch_to_file<C: HttpGet>(http: &C, job: &MediaJob, thread: &str, base: &Path) -> Result<(String, String, u64)> {
    let (mime, mut body) = http.get_stream(&job.url).await?;
    let ext = extension(&job.url, mime.as_deref(), &job.kind);
    let dir = base.join(sanitize(thread));
    tokio::fs::create_dir_all(&dir).await?;
    let final_path = dir.join(format!("{}.{}.{}", sanitize(&job.msg_id), job.role, ext));
    let part = final_path.with_extension(format!("{ext}.part"));
    let mut file = tokio::fs::File::create(&part).await?;
    let mut size = 0u64;
    while let Some(chunk) = body.next_chunk().await? {
        size += chunk.len() as u64;
        file.write_all(&chunk).await?;
    }
    file.sync_all().await?;
    drop(file);
    if size == 0 {
        let _ = tokio::fs::remove_file(&part).await;
        anyhow::bail!("tệp rỗng");
    }
    tokio::fs::rename(&part, &final_path).await?;
    let path = final_path.to_string_lossy().into_owned();
    let mime = mime.map(|m| if m == "image/jpg" { "image/jpeg".to_string() } else { m }).filter(|m| !m.is_empty() && m != "application/octet-stream").unwrap_or_else(|| mime_for(&path).into());
    Ok((path, mime, size))
}

// -- network policy -------------------------------------------------------------------------

/// NetworkManager's global `Metered` (1 = yes, 3 = guess-yes). `None` when it cannot be read.
pub async fn read_metered() -> Option<bool> {
    let out = tokio::process::Command::new("busctl")
        .args([
            "get-property",
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
            "Metered",
        ])
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        // No NetworkManager at all (e.g. a wired desktop/server): there is no mobile data to
        // protect. Any other failure stays "unknown" and is treated as metered.
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("was not provided by any .service files") || err.contains("ServiceUnknown") {
            return Some(false);
        }
        return None;
    }
    let v: u32 = text.trim().strip_prefix("u ")?.trim().parse().ok()?;
    Some(matches!(v, 1 | 3))
}

/// Recompute `thumbs_only` from the network and the setting; flip deferred originals.
pub async fn apply_policy(hub: &Hub) {
    let metered = read_metered().await;
    hub.metered.store(metered.map_or(2, u8::from), Ordering::Relaxed);
    let mode = hub.media_mode().await;
    // Unknown network: be careful with mobile data.
    let thumbs_only = match mode {
        MediaMode::All => false,
        MediaMode::Thumbs => true,
        MediaMode::Auto => metered.unwrap_or(true),
    };
    let before = hub.thumbs_only.swap(thumbs_only, Ordering::Relaxed);
    let changed = hub.db.run(move |db| db.set_originals_waiting(thumbs_only)).await;
    match changed {
        Ok(ids) => {
            if before != thumbs_only || !ids.is_empty() {
                info!(
                    metered = ?metered,
                    mode = mode.as_str(),
                    "chính sách media: {}",
                    if thumbs_only { "chỉ thumbnail" } else { "tải cả bản gốc" }
                );
            }
            for id in ids {
                let _ = publish_state(hub, &id).await;
            }
            hub.media_wake.notify_one();
        }
        Err(e) => warn!("không đổi được chính sách media: {e:#}"),
    }
}

async fn watch_network(hub: Arc<Hub>) {
    loop {
        tokio::time::sleep(NETWORK_POLL).await;
        apply_policy(&hub).await;
    }
}

/// Bytes stored under `media/`, for the status page.
pub fn disk_usage() -> u64 {
    fn walk(p: &Path) -> u64 {
        let Ok(rd) = std::fs::read_dir(p) else { return 0 };
        rd.flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path()),
                Ok(_) => e.metadata().map(|m| m.len()).unwrap_or(0),
                Err(_) => 0,
            })
            .sum()
    }
    walk(Path::new(MEDIA_DIR))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wanted_by_kind() {
        let photo = ChatMessage {
            kind: MessageKind::Photo,
            link_url: Some("https://p/x.jpg".into()),
            link_thumb: Some("https://p/t.jpg".into()),
            ..Default::default()
        };
        let w = wanted(&photo);
        assert_eq!(w.iter().map(|w| (w.role, w.always)).collect::<Vec<_>>(), vec![("thumb", true), ("original", false)]);
        let voice = ChatMessage { kind: MessageKind::Voice, link_url: Some("https://v/a.aac".into()), ..Default::default() };
        assert_eq!(wanted(&voice).iter().map(|w| (w.role, w.always)).collect::<Vec<_>>(), vec![("original", true)]);
        let text = ChatMessage { kind: MessageKind::Text, link_url: Some("https://x".into()), ..Default::default() };
        assert!(wanted(&text).is_empty());
        let bad = ChatMessage { kind: MessageKind::File, link_url: Some("javascript:x".into()), ..Default::default() };
        assert!(wanted(&bad).is_empty());
    }

    #[test]
    fn extension_and_sanitize() {
        assert_eq!(extension("https://a/b/c.JPG?x=1", None, "Photo"), "jpg");
        assert_eq!(extension("https://a/b/c", Some("video/mp4"), "Video"), "mp4");
        assert_eq!(extension("https://a/b/c.toolongext", None, "File"), "bin");
        assert_eq!(sanitize("../etc/passwd"), "___etc_passwd");
        assert_eq!(MediaMode::parse("thumbs"), Some(MediaMode::Thumbs));
        assert_eq!(MediaMode::parse("x"), None);
    }

    struct Fake(Vec<u8>, u16);
    struct FakeBody(Option<Vec<u8>>);
    impl ChunkSource for FakeBody {
        fn next_chunk(&mut self) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<Vec<u8>>>> + Send + '_>> {
            let c = self.0.take();
            Box::pin(async move { Ok(c) })
        }
    }
    impl HttpGet for Fake {
        async fn get_stream(&self, _url: &str) -> Result<(Option<String>, Box<dyn ChunkSource + Send>)> {
            if self.1 != 200 {
                anyhow::bail!("HTTP {}", self.1);
            }
            Ok((Some("image/jpeg".into()), Box::new(FakeBody(Some(self.0.clone())))))
        }
    }

    #[tokio::test]
    async fn download_success_and_expiry() {
        let dir = std::env::temp_dir().join(format!("zl-media-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = Hub::new(crate::db::Db::open_in_memory().unwrap());
        hub.db.enqueue_media("m1", "thumb", "t1", "Photo", "https://x/a", false, "Pending").unwrap();
        hub.db.enqueue_media("m2", "thumb", "t1", "Photo", "https://x/b", false, "Pending").unwrap();
        let job = hub.db.next_media_job(true).unwrap().unwrap();
        let (path, mime, size) = fetch_to_file(&Fake(b"jpegdata".to_vec(), 200), &job, "t1", &dir).await.unwrap();
        assert_eq!((mime.as_str(), size), ("image/jpeg", 8));
        assert_eq!(std::fs::read(&path).unwrap(), b"jpegdata");
        let job2 = MediaJob { msg_id: "m2".into(), role: "thumb".into(), kind: "Photo".into(), url: "u".into(), attempts: 0 };
        download(&hub, &Fake(vec![], 404), job2.clone(), &dir).await;
        assert_eq!(hub.db.media_file("m2", "thumb").unwrap().unwrap().0, "Pending");
        download(&hub, &Fake(vec![], 404), MediaJob { attempts: GONE_ATTEMPTS - 1, ..job2 }, &dir).await;
        assert_eq!(hub.db.media_file("m2", "thumb").unwrap().unwrap().0, "Expired");
        assert_eq!(hub.db.retry_recent_expired(60_000).unwrap(), vec!["m2".to_string()]);
        assert_eq!(hub.db.media_file("m2", "thumb").unwrap().unwrap().0, "Pending");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
