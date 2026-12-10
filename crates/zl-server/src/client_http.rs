//! HTTP endpoints for apps (beside the `/ws` API), authenticated with the device token in
//! `Authorization: Bearer <token>`:
//!
//! - `POST /api/upload?name=<file name>` — raw body; returns `{"upload_id": "…"}` for
//!   `Command::SendAttachments`. Uploads not sent within a day are deleted.
//! - `GET /api/media/{msg_id}/{thumb|original}` — a downloaded media file (Range supported).
//! - `GET /api/update/{android|windows}` — the newest app build (see `updates.rs`).
//! - `GET /api/img?url=<Zalo CDN URL>` — avatars, stickers, pack icons: fetched once by the
//!   server and cached under `media/img/` (apps never reach Zalo themselves). Only Zalo hosts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;
use tower::ServiceExt;
use tower_http::services::ServeFile;
use tracing::{info, warn};

use crate::client_api::hash_token;
use crate::send::{safe_file_name, UPLOAD_DIR};
use crate::web::AppState;

/// Zalo's own limit for one file is 1 GB.
const MAX_UPLOAD: usize = 1024 * 1024 * 1024;
const UPLOAD_TTL: Duration = Duration::from_secs(24 * 3600);

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/upload", post(upload).layer(DefaultBodyLimit::max(MAX_UPLOAD)))
        .route("/api/media/{msg_id}/{role}", get(media))
        .route("/api/img", get(image_proxy))
        .route("/api/update/{platform}", get(update_file))
        .route("/api/update/{platform}/patch", get(update_patch))
}

async fn update_file(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    UrlPath(platform): UrlPath<String>,
    Query(q): Query<HashMap<String, String>>,
    req: Request,
) -> Response {
    if device(&st, &headers).await.is_none() {
        return unauthorized();
    }
    let build = q.get("build").and_then(|b| b.parse().ok());
    let Some(path) = crate::updates::file(&platform, build).await else {
        return (StatusCode::NOT_FOUND, "chưa có bản cập nhật").into_response();
    };
    info!(platform, "tải bản cập nhật");
    match ServeFile::new(path).oneshot(req).await {
        Ok(r) => r.into_response(),
        Err(never) => match never {},
    }
}

/// `?from=<build>`: the patch from that build's exe to the newest one (404: none, use the
/// installer). Headers say which build it makes and that exe's SHA-256 and size.
async fn update_patch(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    UrlPath(platform): UrlPath<String>,
    Query(q): Query<HashMap<String, String>>,
    req: Request,
) -> Response {
    if device(&st, &headers).await.is_none() {
        return unauthorized();
    }
    let Some(from) = q.get("from").and_then(|b| b.parse().ok()) else {
        return (StatusCode::BAD_REQUEST, "thiếu from").into_response();
    };
    let Some(p) = crate::updates::patch(&platform, from).await else {
        return (StatusCode::NOT_FOUND, "không có bản vá").into_response();
    };
    info!(platform, from, to = p.build, "tải bản vá cập nhật");
    match ServeFile::new(&p.path).oneshot(req).await {
        Ok(r) => {
            let mut r = r.into_response();
            let h = r.headers_mut();
            for (k, v) in [("x-target-build", p.build.to_string()), ("x-target-sha256", p.exe_sha256), ("x-target-size", p.exe_size.to_string())] {
                if let Ok(v) = axum::http::HeaderValue::from_str(&v) {
                    h.insert(k, v);
                }
            }
            r
        }
        Err(never) => match never {},
    }
}

const IMG_DIR: &str = "media/img";
const MAX_IMG: usize = 8 * 1024 * 1024;

/// Hosts `/api/img` may fetch from: Zalo's CDNs only.
fn allowed_image_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("").to_ascii_lowercase();
    if host.contains(':') || host.contains('@') {
        return false;
    }
    ["zadn.vn", "zdn.vn", "zaloapp.com", "zalo.me", "zalo.vn"]
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

async fn image_proxy(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if device(&st, &headers).await.is_none() {
        return unauthorized();
    }
    let Some(url) = q.get("url").filter(|u| allowed_image_url(u)) else {
        return (StatusCode::BAD_REQUEST, "url không được phép").into_response();
    };
    use sha2::Digest;
    let key: String = sha2::Sha256::digest(url.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let path = Path::new(IMG_DIR).join(&key);
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(_) => match fetch_image(url).await {
            Ok(b) => {
                let _ = tokio::fs::create_dir_all(IMG_DIR).await;
                let tmp = path.with_extension("part");
                if tokio::fs::write(&tmp, &b).await.is_ok() {
                    let _ = tokio::fs::rename(&tmp, &path).await;
                }
                b
            }
            Err(e) => return (StatusCode::BAD_GATEWAY, format!("{e:#}")).into_response(),
        },
    };
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "private, max-age=604800"),
        ],
        bytes,
    )
        .into_response()
}

async fn fetch_image(url: &str) -> anyhow::Result<Vec<u8>> {
    static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let http = HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::custom(|a| {
                if a.previous().len() < 5 && allowed_image_url(a.url().as_str()) { a.follow() } else { a.stop() }
            }))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36")
            .build()
            .expect("HTTP client")
    });
    let resp = http.get(url).send().await?.error_for_status()?;
    if resp.content_length().is_some_and(|n| n as usize > MAX_IMG) {
        anyhow::bail!("ảnh quá lớn");
    }
    let bytes = resp.bytes().await?;
    anyhow::ensure!(bytes.len() <= MAX_IMG && !bytes.is_empty(), "ảnh rỗng hoặc quá lớn");
    Ok(bytes.to_vec())
}

/// The device behind a request, if its bearer token is valid and not revoked.
async fn device(st: &AppState, headers: &HeaderMap) -> Option<i64> {
    let token = headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")?.trim().to_string();
    if token.is_empty() {
        return None;
    }
    let hash = hash_token(&token);
    st.api.hub.db.run(move |db| db.authenticate_device(&hash)).await.ok().flatten()
}

fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, "device token không hợp lệ").into_response()
}

async fn upload(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Body,
) -> Response {
    let Some(device_id) = device(&st, &headers).await else { return unauthorized() };
    let name = safe_file_name(q.get("name").map(String::as_str).unwrap_or(""));
    let id = uuid::Uuid::new_v4();
    let dir = PathBuf::from(UPLOAD_DIR).join(id.simple().to_string());
    match save_body(&dir, &name, body).await {
        Ok(size) => {
            info!(device_id, size, "đã nhận tệp tải lên");
            Json(serde_json::json!({ "upload_id": id.to_string(), "size": size })).into_response()
        }
        Err(e) => {
            let _ = tokio::fs::remove_dir_all(&dir).await;
            warn!(device_id, "tải lên thất bại: {e:#}");
            (StatusCode::BAD_REQUEST, format!("tải lên thất bại: {e}")).into_response()
        }
    }
}

async fn save_body(dir: &Path, name: &str, body: Body) -> anyhow::Result<u64> {
    tokio::fs::create_dir_all(dir).await?;
    let mut file = tokio::fs::File::create(dir.join(name)).await?;
    let mut stream = body.into_data_stream();
    let mut size = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        size += chunk.len() as u64;
        file.write_all(&chunk).await?;
    }
    file.sync_all().await?;
    anyhow::ensure!(size > 0, "tệp rỗng");
    Ok(size)
}

async fn media(
    State(st): State<Arc<AppState>>,
    UrlPath((msg_id, role)): UrlPath<(String, String)>,
    headers: HeaderMap,
    req: Request,
) -> Response {
    if device(&st, &headers).await.is_none() {
        return unauthorized();
    }
    if role != "thumb" && role != "original" {
        return StatusCode::NOT_FOUND.into_response();
    }
    let row = st.api.hub.db.run(move |db| db.media_file(&msg_id, &role)).await;
    let (path, mime) = match row {
        Ok(Some((state, Some(path), mime))) if state == "Ready" => (path, mime),
        Ok(Some((state, ..))) => return (StatusCode::CONFLICT, state).into_response(),
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
    };
    // Paths come from our own downloader; still refuse anything outside media/.
    if !Path::new(&path).starts_with(crate::media::MEDIA_DIR) || path.contains("..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mime = mime.unwrap_or_else(|| crate::media::mime_for(&path).to_string());
    match ServeFile::new(&path).oneshot(req).await {
        Ok(resp) => {
            let mut resp = resp.into_response();
            if resp.status().is_success() {
                let h = resp.headers_mut();
                if let Ok(v) = header::HeaderValue::from_str(&mime) {
                    h.insert(header::CONTENT_TYPE, v);
                }
                h.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("private, max-age=31536000, immutable"));
                h.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
            }
            resp
        }
        Err(never) => match never {},
    }
}

#[cfg(test)]
mod img_tests {
    use super::allowed_image_url;

    #[test]
    fn only_zalo_hosts() {
        assert!(allowed_image_url("https://s120-ava-talk.zadn.vn/a/b.jpg"));
        assert!(allowed_image_url("https://api.zaloapp.com/api/emoticon/sticker/webpc?eid=1&size=130"));
        assert!(!allowed_image_url("https://evil.com/zadn.vn"));
        assert!(!allowed_image_url("https://zadn.vn.evil.com/x"));
        assert!(!allowed_image_url("http://127.0.0.1:7788/admin"));
        assert!(!allowed_image_url("https://x.zadn.vn@evil.com/"));
        assert!(!allowed_image_url("file:///etc/passwd"));
    }
}

/// Delete uploads older than a day (sent ones are removed right away).
pub async fn sweep_uploads() {
    loop {
        if let Ok(mut rd) = tokio::fs::read_dir(UPLOAD_DIR).await {
            while let Ok(Some(e)) = rd.next_entry().await {
                let old = e
                    .metadata()
                    .await
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > UPLOAD_TTL);
                if old {
                    let _ = tokio::fs::remove_dir_all(e.path()).await;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}
