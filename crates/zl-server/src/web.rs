//! HTTP surface: health check, admin web app (static, embedded) and its JSON API.

use std::convert::Infallible;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::Stream;
use serde::Serialize;

use crate::account::{AccountError, AccountView, ZaloAccount};
use crate::client_api::{self, ClientApi};
use crate::db::Device;
use crate::media::MediaMode;
use crate::config::Config;
use crate::system::{self, SystemStatus};

pub struct AppState {
    pub config: Config,
    pub started: Instant,
    pub account: Arc<ZaloAccount>,
    pub api: Arc<ClientApi>,
}

/// Header every state-changing admin request must carry. Browsers cannot add a custom header
/// to a cross-site request without a CORS preflight, which this server never grants.
pub const ADMIN_HEADER: &str = "x-zl-admin";

pub fn router(state: Arc<AppState>) -> Router {
    let actions = Router::new()
        .route("/admin/api/zalo/qr", post(zalo_start_qr))
        .route("/admin/api/zalo/qr/cancel", post(zalo_cancel_qr))
        .route("/admin/api/zalo/logout", post(zalo_logout))
        .route("/admin/api/zalo/password", post(zalo_password))
        .route("/admin/api/devices", post(device_create))
        .route("/admin/api/devices/{id}/revoke", post(device_revoke))
        .route("/admin/api/settings", post(settings_update))
        .route_layer(middleware::from_fn(require_admin_header));
    Router::new()
        .merge(actions)
        .route("/admin/api/zalo", get(zalo_view))
        .route("/admin/api/events", get(events))
        .route("/admin/api/devices", get(device_list))
        .route("/admin/api/settings", get(settings_view))
        .route("/ws", get(client_api::ws_handler))
        .merge(crate::client_http::routes())
        .route("/healthz", get(|| async { "ok" }))
        .route("/", get(|| async { Redirect::temporary("/admin/") }))
        .route("/admin", get(|| async { Redirect::permanent("/admin/") }))
        .route("/admin/", get(admin_page))
        .route("/admin/app.js", get(admin_js))
        .route("/admin/favicon.ico", get(favicon))
        .route("/favicon.ico", get(favicon))
        .route("/admin/style.css", get(admin_css))
        .route("/admin/api/status", get(status))
        .with_state(state)
}

/// Header `tailscale serve` adds with the login name of the tailnet user behind the request.
pub const TAILSCALE_USER_LOGIN: &str = "tailscale-user-login";

/// Router for the `tailscale serve` proxy listener: only the owner gets through.
///
/// Requests without the header (e.g. from a tagged node, or a local process hitting the port
/// directly) are refused too: this listener never trusts an unauthenticated caller.
pub fn tailnet_router(state: Arc<AppState>, owner_login: String) -> Router {
    router(state).layer(middleware::from_fn_with_state(Arc::new(owner_login), require_owner))
}

async fn require_owner(State(owner): State<Arc<String>>, req: Request, next: Next) -> Response {
    let login = req.headers().get(TAILSCALE_USER_LOGIN).and_then(|v| v.to_str().ok());
    match login {
        Some(login) if login == owner.as_str() => next.run(req).await,
        other => {
            tracing::warn!(login = other.unwrap_or("<none>"), path = %req.uri().path(), "từ chối truy cập qua tailnet");
            (StatusCode::FORBIDDEN, "403 — chỉ chủ sở hữu server được truy cập").into_response()
        }
    }
}

const SECURITY_HEADERS: [(header::HeaderName, &str); 3] = [
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::X_FRAME_OPTIONS, "DENY"),
    (header::CONTENT_SECURITY_POLICY, "default-src 'self'; img-src 'self' data: https:; frame-ancestors 'none'"),
];

async fn admin_page() -> impl IntoResponse {
    (SECURITY_HEADERS, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], include_str!("../web/admin/index.html"))
}

/// The Schat icon (crates/zl-app/data/brand).
async fn favicon() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/x-icon"), (header::CACHE_CONTROL, "public, max-age=86400")],
        &include_bytes!("../../zl-app/data/brand/favicon.ico")[..],
    )
}

async fn admin_js() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("../web/admin/app.js"))
}

async fn admin_css() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], include_str!("../web/admin/style.css"))
}

#[derive(Serialize)]
pub struct Status {
    pub version: &'static str,
    pub uptime_s: u64,
    pub account: AccountView,
    pub system: SystemStatus,
    pub store: StoreStatus,
    pub settings: SettingsView,
}

#[derive(Serialize, Default)]
pub struct StoreStatus {
    pub messages: i64,
    pub threads: i64,
    pub raw_frames: i64,
    /// `(role, state, count)` of queued/downloaded media.
    pub media: Vec<(String, String, i64)>,
    pub media_bytes: u64,
}

#[derive(Serialize)]
pub struct SettingsView {
    pub media_mode: MediaMode,
    /// `"yes"`, `"no"` or `"unknown"` (NetworkManager's view).
    pub metered: &'static str,
    pub thumbs_only: bool,
}

async fn settings_of(st: &AppState) -> SettingsView {
    let hub = &st.api.hub;
    SettingsView {
        media_mode: hub.media_mode().await,
        metered: match hub.metered.load(Ordering::Relaxed) {
            0 => "no",
            1 => "yes",
            _ => "unknown",
        },
        thumbs_only: hub.thumbs_only.load(Ordering::Relaxed),
    }
}

async fn settings_view(State(st): State<Arc<AppState>>) -> Json<SettingsView> {
    Json(settings_of(&st).await)
}

#[derive(serde::Deserialize)]
struct SettingsUpdate {
    media_mode: MediaMode,
}

async fn settings_update(State(st): State<Arc<AppState>>, Json(u): Json<SettingsUpdate>) -> Response {
    let mode = u.media_mode.as_str();
    if let Err(e) = st.api.hub.db.run(move |db| db.set_setting("media_mode", mode)).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response();
    }
    tracing::info!(media_mode = mode, "đã đổi cài đặt media");
    crate::media::apply_policy(&st.api.hub).await;
    Json(settings_of(&st).await).into_response()
}

async fn status(State(st): State<Arc<AppState>>) -> Json<Status> {
    let data_dir = st.config.data_dir.clone();
    let system = tokio::task::spawn_blocking(move || system::collect(&data_dir)).await.unwrap_or_default();
    let store = st
        .api
        .hub
        .db
        .run(|db| {
            let (messages, threads, raw_frames) = db.counts()?;
            Ok(StoreStatus { messages, threads, raw_frames, media: db.media_counts()?, media_bytes: 0 })
        })
        .await
        .unwrap_or_default();
    let media_bytes = tokio::task::spawn_blocking(crate::media::disk_usage).await.unwrap_or(0);
    Json(Status {
        version: env!("CARGO_PKG_VERSION"),
        uptime_s: st.started.elapsed().as_secs(),
        account: st.account.view(),
        system,
        store: StoreStatus { media_bytes, ..store },
        settings: settings_of(&st).await,
    })
}

async fn require_admin_header(req: Request, next: Next) -> Response {
    if req.headers().get(ADMIN_HEADER).is_some_and(|v| v == "1") {
        next.run(req).await
    } else {
        (StatusCode::FORBIDDEN, "thiếu header X-ZL-Admin").into_response()
    }
}

async fn zalo_view(State(st): State<Arc<AppState>>) -> Json<AccountView> {
    Json(st.account.view())
}

async fn zalo_start_qr(State(st): State<Arc<AppState>>) -> Response {
    match st.account.start_qr().await {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e @ AccountError::AlreadySignedIn) => (StatusCode::CONFLICT, e.to_string()).into_response(),
    }
}

async fn zalo_cancel_qr(State(st): State<Arc<AppState>>) -> StatusCode {
    st.account.cancel_qr().await;
    StatusCode::NO_CONTENT
}

#[derive(serde::Deserialize)]
struct PasswordLogin {
    phone: String,
    password: String,
}

/// Feature "pwlogin": phone + password instead of the QR code.
async fn zalo_password(State(st): State<Arc<AppState>>, Json(p): Json<PasswordLogin>) -> Response {
    if !crate::ext::on("pwlogin") {
        return (StatusCode::FORBIDDEN, "Đăng nhập bằng mật khẩu đang tắt (app: Cài đặt → Tính năng mở rộng)").into_response();
    }
    match st.account.password_login(&p.phone, &p.password).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, format!("{e:#}")).into_response(),
    }
}

async fn zalo_logout(State(st): State<Arc<AppState>>) -> Response {
    match st.account.sign_out().await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
    }
}

async fn device_list(State(st): State<Arc<AppState>>) -> Response {
    match st.api.hub.db.run(|db| db.devices()).await {
        Ok(list) => Json::<Vec<Device>>(list).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
    }
}

#[derive(serde::Deserialize)]
struct NewDevice {
    name: String,
}

#[derive(Serialize)]
struct CreatedDevice {
    id: i64,
    /// Shown once; only its SHA-256 is stored.
    token: String,
}

async fn device_create(State(st): State<Arc<AppState>>, Json(req): Json<NewDevice>) -> Response {
    let name = req.name.trim().chars().take(60).collect::<String>();
    if name.is_empty() {
        return (StatusCode::BAD_REQUEST, "cần đặt tên thiết bị").into_response();
    }
    let token = match random_token() {
        Ok(t) => t,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
    };
    let hash = client_api::hash_token(&token);
    match st.api.hub.db.run(move |db| db.add_device(&name, &hash)).await {
        Ok(id) => Json(CreatedDevice { id, token }).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
    }
}

async fn device_revoke(State(st): State<Arc<AppState>>, axum::extract::Path(id): axum::extract::Path<i64>) -> StatusCode {
    match st.api.hub.db.run(move |db| db.revoke_device(id)).await {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// 256-bit device token, hex.
fn random_token() -> anyhow::Result<String> {
    use std::io::Read;
    let mut buf = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Server-Sent Events: the current [`AccountView`] now and after every change.
async fn events(State(st): State<Arc<AppState>>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut rx = st.account.subscribe();
    rx.mark_changed();
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.changed().await.ok()?;
        let view = rx.borrow_and_update().clone();
        let event = Event::default().event("account").json_data(&view).unwrap_or_default();
        Some((Ok(event), rx))
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn state() -> Arc<AppState> {
        let account = ZaloAccount::new_signed_out().unwrap();
        let hub = crate::ingest::Hub::new(crate::db::Db::open_in_memory().unwrap());
        let sender = crate::send::Sender::new(hub.clone(), account.clone());
        let api = Arc::new(ClientApi { hub, account: account.clone(), sender });
        Arc::new(AppState { config: Config::default(), started: Instant::now(), account, api })
    }

    fn app() -> Router {
        router(state())
    }

    async fn tailnet_get(login: Option<&str>) -> StatusCode {
        let mut req = HttpRequest::get("/admin/api/status");
        if let Some(l) = login {
            req = req.header(TAILSCALE_USER_LOGIN, l);
        }
        let app = tailnet_router(state(), "owner@example.com".into());
        app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap().status()
    }

    #[tokio::test]
    async fn tailnet_listener_admits_only_owner() {
        assert_eq!(tailnet_get(Some("owner@example.com")).await, StatusCode::OK);
        assert_eq!(tailnet_get(Some("other@example.com")).await, StatusCode::FORBIDDEN);
        assert_eq!(tailnet_get(Some("OWNER@example.com.evil")).await, StatusCode::FORBIDDEN);
        assert_eq!(tailnet_get(None).await, StatusCode::FORBIDDEN);
    }

    async fn get(path: &str) -> (StatusCode, String) {
        let resp = app().oneshot(HttpRequest::get(path).body(Body::empty()).unwrap()).await.unwrap();
        let status = resp.status();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn health_and_admin_page() {
        assert_eq!(get("/healthz").await, (StatusCode::OK, "ok".into()));
        let (code, html) = get("/admin/").await;
        assert_eq!(code, StatusCode::OK);
        assert!(html.contains("zl-sv"));
    }

    #[tokio::test]
    async fn status_reports_signed_out() {
        let (code, body) = get("/admin/api/status").await;
        assert_eq!(code, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["account"]["state"], "SignedOut");
        assert_eq!(v["account"]["qr"]["phase"], "Idle");
        assert!(v["system"]["mem_total_mb"].as_u64().is_some());
    }

    async fn post(path: &str, admin_header: bool) -> StatusCode {
        let mut req = HttpRequest::post(path);
        if admin_header {
            req = req.header(ADMIN_HEADER, "1");
        }
        app().oneshot(req.body(Body::empty()).unwrap()).await.unwrap().status()
    }

    #[tokio::test]
    async fn actions_require_admin_header() {
        assert_eq!(post("/admin/api/zalo/qr/cancel", false).await, StatusCode::FORBIDDEN);
        assert_eq!(post("/admin/api/zalo/logout", false).await, StatusCode::FORBIDDEN);
        assert_eq!(post("/admin/api/zalo/qr/cancel", true).await, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn events_stream_starts_with_current_view() {
        let resp = app().oneshot(HttpRequest::get("/admin/api/events").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "text/event-stream");
        let mut body = resp.into_body();
        let frame = body.frame().await.unwrap().unwrap().into_data().unwrap();
        let text = String::from_utf8_lossy(&frame);
        assert!(text.starts_with("event: account"), "{text}");
        assert!(text.contains(r#""state":"SignedOut""#), "{text}");
    }

    #[tokio::test]
    async fn device_tokens_are_created_listed_and_revoked() {
        let st = state();
        let req = HttpRequest::post("/admin/api/devices")
            .header(ADMIN_HEADER, "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"PC Windows"}"#))
            .unwrap();
        let resp = router(st.clone()).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let created: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let token = created["token"].as_str().unwrap().to_string();
        assert_eq!(token.len(), 64);
        let hash = client_api::hash_token(&token);
        assert!(st.api.hub.db.authenticate_device(&hash).unwrap().is_some());

        let id = created["id"].as_i64().unwrap();
        let revoke = HttpRequest::post(format!("/admin/api/devices/{id}/revoke"))
            .header(ADMIN_HEADER, "1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(router(st.clone()).oneshot(revoke).await.unwrap().status(), StatusCode::NO_CONTENT);
        assert!(st.api.hub.db.authenticate_device(&hash).unwrap().is_none());
    }
}
