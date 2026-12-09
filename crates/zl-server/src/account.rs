//! The one Zalo account this server holds: session on disk, QR sign-in, sign-out.
//!
//! The upstream `Session` is kept behind a mutex; network calls work on a clone (it is cheap:
//! `reqwest::Client` and the cookie jar are shared handles) and only short critical sections
//! mutate the real one — the same pattern as a desktop client's worker.
//!
//! Every change is published as an [`AccountView`] on a `watch` channel, which the admin web
//! app follows over Server-Sent Events. The view never contains keys or cookies.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Serialize;
use tokio::sync::{watch, Mutex};
use tokio::task::JoinHandle;
use tracing::{info, warn};
use zalo_core::session::{Session, SessionStatus};
use zalo_core::{login, qr};
use zl_proto::AccountState;

/// Relative to the data directory (the process `chdir`s there at start-up).
pub const SESSION_FILE: &str = "session.json";

/// How many fresh QR codes to request in a row while nobody scans.
const MAX_QR_TICKETS: u32 = 5;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountView {
    pub state: AccountState,
    pub uin: Option<String>,
    pub display_name: Option<String>,
    pub avatar: Option<String>,
    pub qr: QrView,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "phase")]
pub enum QrView {
    Idle,
    Requesting,
    /// `image` is a `data:` URL (SVG drawn here, or the PNG Zalo rendered).
    Waiting { image: String, expires_in_s: u64, ticket: u32 },
    Scanned { name: String, avatar: Option<String> },
    Failed { message: String, retry_after_s: Option<u64> },
}

impl AccountView {
    fn signed_out(state: AccountState) -> Self {
        Self { state, uin: None, display_name: None, avatar: None, qr: QrView::Idle }
    }
}

pub struct ZaloAccount {
    session: Arc<Mutex<Session>>,
    view: watch::Sender<AccountView>,
    qr_task: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("tài khoản đang đăng nhập; hãy đăng xuất trước khi quét QR mới")]
    AlreadySignedIn,
}

impl ZaloAccount {
    /// Fresh, signed-out account (no disk access). Used by tests and before loading.
    pub fn new_signed_out() -> Result<Arc<Self>> {
        let mut session = Session::new(false, false, false)?;
        session.computer_name = computer_name();
        let (view, _) = watch::channel(AccountView::signed_out(AccountState::SignedOut));
        Ok(Arc::new(Self { session: Arc::new(Mutex::new(session)), view, qr_task: Mutex::new(None) }))
    }

    /// Restore `session.json` if present and check it against Zalo in the background.
    pub async fn load() -> Result<Arc<Self>> {
        let account = Self::new_signed_out()?;
        if !Path::new(SESSION_FILE).exists() {
            info!("chưa có phiên Zalo; mở trang quản trị để quét QR");
            return Ok(account);
        }
        {
            let mut s = account.session.lock().await;
            s.load_from_file(SESSION_FILE).context("đọc session.json")?;
            s.computer_name = computer_name();
            let state = if s.is_expired_marked() { AccountState::SessionExpired } else { AccountState::Connecting };
            account.publish_from(&s, state);
        }
        if account.view.borrow().state == AccountState::Connecting {
            let acc = account.clone();
            tokio::spawn(async move { acc.validate_session().await });
        }
        Ok(account)
    }

    pub fn subscribe(&self) -> watch::Receiver<AccountView> {
        self.view.subscribe()
    }

    pub fn view(&self) -> AccountView {
        self.view.borrow().clone()
    }

    /// The live session itself, for the call engine (it refreshes the profile in place).
    pub fn shared_session(&self) -> Arc<Mutex<Session>> {
        self.session.clone()
    }

    /// A copy of the live session for network calls (shares the HTTP client and cookies).
    pub async fn session(&self) -> Session {
        self.session.lock().await.clone()
    }

    /// Ask Zalo whether the restored session still works. Only an explicit rejection marks it
    /// expired; network trouble is retried with backoff instead.
    async fn validate_session(self: Arc<Self>) {
        let mut wait = Duration::from_secs(15);
        loop {
            let snapshot = self.session.lock().await.clone();
            match snapshot.session_status().await {
                SessionStatus::Valid => {
                    let mut s = self.session.lock().await;
                    let _ = s.sync_profile_me().await;
                    if let Err(e) = s.save_to_file(SESSION_FILE) {
                        warn!("không lưu được session.json: {e:#}");
                    }
                    info!("phiên Zalo hợp lệ");
                    self.publish_from(&s, AccountState::Online);
                    return;
                }
                SessionStatus::Expired => {
                    self.expire().await;
                    return;
                }
                SessionStatus::Unreachable => {
                    warn!("chưa kiểm tra được phiên Zalo (mạng?); thử lại sau {}s", wait.as_secs());
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(Duration::from_secs(300));
                    if self.view().state != AccountState::Connecting {
                        return; // signed out or re-logged in meanwhile
                    }
                }
            }
        }
    }

    /// A live call failed with an auth error (600/-102). Confirm with Zalo before believing it
    /// (one bad endpoint must not sign us out), then mark the session expired.
    pub async fn on_auth_error(&self) {
        if self.view().state != AccountState::Online {
            return;
        }
        let snapshot = self.session.lock().await.clone();
        match snapshot.session_status().await {
            SessionStatus::Expired => self.expire().await,
            other => warn!("Zalo báo lỗi xác thực nhưng phiên vẫn {other:?}; bỏ qua"),
        }
    }

    async fn expire(&self) {
        let mut s = self.session.lock().await;
        s.mark_expired();
        let _ = s.save_to_file(SESSION_FILE);
        warn!("Zalo từ chối phiên; cần quét QR lại");
        self.publish_from(&s, AccountState::SessionExpired);
    }

    pub async fn start_qr(self: &Arc<Self>) -> Result<(), AccountError> {
        if self.view.borrow().state == AccountState::Online {
            return Err(AccountError::AlreadySignedIn);
        }
        let mut task = self.qr_task.lock().await;
        if let Some(old) = task.take() {
            old.abort();
        }
        let acc = self.clone();
        *task = Some(tokio::spawn(async move { acc.run_qr_flow().await }));
        Ok(())
    }

    pub async fn cancel_qr(&self) {
        if let Some(t) = self.qr_task.lock().await.take() {
            t.abort();
        }
        self.view.send_modify(|v| v.qr = QrView::Idle);
    }

    /// Forget the session locally. Zalo keeps listing the device until it is removed from the
    /// phone (Settings → Account & security → Login history).
    pub async fn sign_out(&self) -> Result<()> {
        self.cancel_qr().await;
        let mut s = self.session.lock().await;
        s.logout();
        s.clear_expired();
        match std::fs::remove_file(SESSION_FILE) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("xoá session.json"),
        }
        info!("đã đăng xuất Zalo");
        self.view.send_replace(AccountView::signed_out(AccountState::SignedOut));
        Ok(())
    }

    /// Sign in with phone number and password (feature "pwlogin"; Zalo may ask for a captcha,
    /// which this cannot answer — then use the QR code).
    pub async fn password_login(&self, phone: &str, password: &str) -> Result<()> {
        if self.view.borrow().state == AccountState::Online {
            anyhow::bail!("Đang đăng nhập rồi; đăng xuất trước");
        }
        self.cancel_qr().await;
        let mut s = self.session.lock().await;
        s.logout();
        s.clear_expired();
        login::login_by_password(&mut s, phone.trim(), password, "VN").await.map_err(|e| anyhow::anyhow!(user_message(&format!("{e:#}"))))?;
        match login::get_login_info(&s).await {
            Ok(info) => {
                if let Some(cfg) = info.get("data") {
                    login::apply_login_config(&mut s, cfg);
                    s.apply_server_info(cfg);
                }
            }
            Err(e) => warn!("getLoginInfo sau đăng nhập mật khẩu lỗi: {e:#}"),
        }
        let _ = s.sync_profile_me().await;
        if let SessionStatus::Expired = s.session_status().await {
            anyhow::bail!("Zalo không chấp nhận phiên vừa tạo; hãy đăng nhập bằng mã QR");
        }
        s.save_to_file(SESSION_FILE).context("lưu session.json")?;
        info!("đăng nhập Zalo bằng mật khẩu thành công");
        self.publish_from(&s, AccountState::Online);
        Ok(())
    }

    async fn run_qr_flow(self: Arc<Self>) {
        if let Err(e) = self.qr_flow().await {
            let msg = format!("{e:#}");
            warn!("đăng nhập QR thất bại: {msg}");
            let retry_after_s = qr::parse_rate_limit_wait_secs(&msg);
            self.view.send_modify(|v| v.qr = QrView::Failed { message: user_message(&msg), retry_after_s });
        }
    }

    async fn qr_flow(&self) -> Result<()> {
        // Start from a clean slate but keep the device identity (imei) stable across logins.
        let snapshot = {
            let mut s = self.session.lock().await;
            s.logout();
            s.clear_expired();
            s.clone()
        };

        let mut ticket = 0;
        let (q, scanned) = loop {
            ticket += 1;
            self.view.send_modify(|v| v.qr = QrView::Requesting);
            let q = qr::request_qr(&snapshot, "vi").await?;
            let image = qr_image(&q)?;
            info!(ticket, timeout_s = q.qr_timeout, "đã có mã QR, chờ quét");
            self.view.send_modify(|v| {
                v.qr = QrView::Waiting { image: image.clone(), expires_in_s: q.qr_timeout, ticket }
            });
            match qr::wait_for_scan(&snapshot, &q).await {
                Ok(scanned) => break (q, scanned),
                Err(e) if ticket < MAX_QR_TICKETS && e.to_string().contains("hết thời gian") => continue,
                Err(e) => return Err(e),
            }
        };

        let name = str_field(&scanned, &["display_name", "displayName"]).unwrap_or_else(|| "Zalo".into());
        let avatar = str_field(&scanned, &["avatar"]);
        info!(%name, "đã quét QR, chờ xác nhận trên điện thoại");
        self.view.send_modify(|v| v.qr = QrView::Scanned { name: name.clone(), avatar: avatar.clone() });

        let resp = qr::confirm(&snapshot, &q).await?;

        // The usual QR login sequence of the desktop client.
        // Unlike `qr::login_via_qr`, the cookie is taken from the confirm response only:
        // `extract_zpw_sek` on the getLoginInfo reply also matches `zpw_kt`/`token`/…, and
        // overwriting the cookie with one of those makes every later call fail with 600.
        let mut s = self.session.lock().await;
        if let Some(sek) = qr::extract_zpw_sek(&resp) {
            s.set_zpw_sek(sek);
        }
        if let Some(data) = resp.get("data") {
            login::apply_login_config(&mut s, data);
        }
        match login::get_login_info(&s).await {
            Ok(info) => {
                if let Some(cfg) = info.get("data") {
                    login::apply_login_config(&mut s, cfg);
                    s.apply_server_info(cfg);
                }
            }
            Err(e) => warn!("getLoginInfo thất bại, dùng cấu hình từ bước xác nhận: {e:#}"),
        }
        let _ = s.sync_profile_me().await;

        // Do not report success on Zalo's say-so of the QR alone: prove the session works.
        match s.session_status().await {
            SessionStatus::Valid => {}
            SessionStatus::Expired => {
                anyhow::bail!("Zalo không chấp nhận phiên vừa tạo (zpw_sek). Hãy thử quét lại.")
            }
            SessionStatus::Unreachable => warn!("chưa kiểm tra được phiên vừa tạo (mạng?)"),
        }
        if let Some(li) = s.login.as_mut() {
            if li.display_name.trim().is_empty() {
                li.display_name = name;
            }
            if li.avatar.trim().is_empty() {
                li.avatar = avatar.unwrap_or_default();
            }
        }
        s.save_to_file(SESSION_FILE).context("lưu session.json")?;
        info!(uin = s.login.as_ref().map(|l| l.uin.as_str()).unwrap_or(""), "đăng nhập Zalo thành công");
        self.publish_from(&s, AccountState::Online);
        Ok(())
    }

    fn publish_from(&self, s: &Session, state: AccountState) {
        let li = s.login.as_ref();
        let non_empty = |v: Option<&String>| v.filter(|x| !x.trim().is_empty()).cloned();
        self.view.send_replace(AccountView {
            state,
            uin: non_empty(li.map(|l| &l.uin)),
            display_name: non_empty(li.map(|l| &l.display_name)),
            avatar: non_empty(li.map(|l| &l.avatar)),
            qr: QrView::Idle,
        });
    }
}

/// Name shown on the phone in Zalo's login history.
fn computer_name() -> String {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let host = host.trim();
    if host.is_empty() { "zl-sv".into() } else { format!("zl-sv ({host})") }
}

fn str_field(v: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Keep upstream error text (already Vietnamese) but drop URLs, which can carry tokens.
fn user_message(raw: &str) -> String {
    raw.split_whitespace()
        .map(|w| if w.contains("://") { "<url>" } else { w })
        .collect::<Vec<_>>()
        .join(" ")
}

/// QR image as a `data:` URL: an SVG drawn from the payload, else Zalo's own PNG.
fn qr_image(q: &qr::QrLogin) -> Result<String> {
    if let Some(payload) = q.payload() {
        return Ok(format!("data:image/svg+xml;base64,{}", base64_std(qr_svg(payload)?.as_bytes())));
    }
    let png = q.base64_png.as_deref().context("Zalo không trả về mã QR")?;
    Ok(format!("data:image/png;base64,{}", png.trim()))
}

fn qr_svg(payload: &str) -> Result<String> {
    use qrcode::{Color, QrCode};
    let code = QrCode::new(payload.as_bytes()).context("tạo mã QR")?;
    let width = code.width();
    let quiet = 4;
    let size = width + 2 * quiet;
    let mut path = String::new();
    for (i, color) in code.to_colors().iter().enumerate() {
        if *color == Color::Dark {
            let (x, y) = (i % width + quiet, i / width + quiet);
            path.push_str(&format!("M{x} {y}h1v1h-1z"));
        }
    }
    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" shape-rendering="crispEdges"><rect width="{size}" height="{size}" fill="#fff"/><path d="{path}" fill="#000"/></svg>"##
    ))
}

fn base64_std(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = match chunk.len() {
            3 => (chunk[0] as u32) << 16 | (chunk[1] as u32) << 8 | chunk[2] as u32,
            2 => (chunk[0] as u32) << 16 | (chunk[1] as u32) << 8,
            _ => (chunk[0] as u32) << 16,
        };
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_reference() {
        assert_eq!(base64_std(b""), "");
        assert_eq!(base64_std(b"f"), "Zg==");
        assert_eq!(base64_std(b"fo"), "Zm8=");
        assert_eq!(base64_std(b"foo"), "Zm9v");
        assert_eq!(base64_std(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn qr_svg_is_square_and_has_modules() {
        let svg = qr_svg("http://zaloapp.com/qr/l?tk=zaloqr:v2_TEST").unwrap();
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains("M4 4h1v1h-1z"), "finder pattern starts at the quiet-zone corner");
    }

    #[test]
    fn urls_are_stripped_from_errors() {
        assert_eq!(
            user_message("pc-status: HTTP 500: https://qr-id.zaloapp.com/x?code=SECRET lỗi"),
            "pc-status: HTTP 500: <url> lỗi"
        );
    }

    #[tokio::test]
    async fn signed_out_account_refuses_nothing_and_cancels_cleanly() {
        let acc = ZaloAccount::new_signed_out().unwrap();
        assert_eq!(acc.view().state, AccountState::SignedOut);
        acc.cancel_qr().await;
        assert_eq!(acc.view().qr, QrView::Idle);
    }
}
