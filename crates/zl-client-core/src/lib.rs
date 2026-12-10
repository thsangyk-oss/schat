//! Client logic shared by the Linux, Windows and Android apps: no UI in here.
//!
//! - [`Client::start`] keeps one WebSocket to the server alive (reconnect with backoff), sends
//!   `Hello` with the last applied `seq` so the server replays what was missed, and reports
//!   everything through an [`Update`] callback.
//! - [`Client::request`] sends a command and waits for its answer. If the connection drops
//!   first, it waits for the next connection and sends again: safe because every send carries
//!   a `client_msg_id` the server deduplicates.
//! - [`Client::upload`] / [`Client::media`] use the HTTP side (`/api/upload`, `/api/media`);
//!   downloaded media is cached on disk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use zl_proto::{AccountInfo, ApiError, ClientMsg, Command, Event, RespData, Seq, ServerMsg, ThreadSummary, PROTO_VERSION};

pub use zl_proto;

/// How this device reaches its server (always over the tailnet or loopback).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerEndpoint {
    /// e.g. `ws://myserver:7788/ws` or `ws://127.0.0.1:7788/ws`.
    pub url: String,
    pub device_token: String,
}

/// First frame of every connection: resume from the last applied event.
pub fn hello(endpoint: &ServerEndpoint, last_seq: Option<Seq>) -> ClientMsg {
    ClientMsg::Hello { proto_version: PROTO_VERSION, device_token: endpoint.device_token.clone(), last_seq }
}

// -- configuration ------------------------------------------------------------------------------

static BASE_DIRS: std::sync::OnceLock<(PathBuf, PathBuf)> = std::sync::OnceLock::new();

/// Override where config and cache live (Android: the app's internal storage). Call once,
/// before [`ClientConfig::load`] / [`Client::start`]; otherwise the XDG/OS defaults are used.
pub fn set_base_dirs(config_dir: PathBuf, cache_dir: PathBuf) {
    let _ = BASE_DIRS.set((config_dir, cache_dir));
}

fn config_root() -> PathBuf {
    match BASE_DIRS.get() {
        Some((c, _)) => c.clone(),
        None => dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("zl-sv"),
    }
}

fn cache_root() -> PathBuf {
    match BASE_DIRS.get() {
        Some((_, c)) => c.clone(),
        None => dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("zl-sv"),
    }
}

/// Saved app settings (`~/.config/zl-sv/client.toml`, mode 0600: it holds the device token).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientConfig {
    /// Server base URL, e.g. `http://zl-server.your-tailnet.ts.net`.
    pub server: String,
    pub device_token: String,
}

impl ClientConfig {
    pub fn path() -> PathBuf {
        config_root().join("client.toml")
    }

    pub fn load() -> Option<Self> {
        let text = std::fs::read_to_string(Self::path()).ok()?;
        toml::from_str(&text).ok().filter(|c: &Self| c.is_complete())
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
            let mut f = opts.open(&tmp)?;
            std::io::Write::write_all(&mut f, toml::to_string(self)?.as_bytes())?;
        }
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn is_complete(&self) -> bool {
        !self.server.trim().is_empty() && !self.device_token.trim().is_empty()
    }

    /// `http(s)://host[:port]` without a trailing slash; a bare host gets `http://`.
    pub fn http_base(&self) -> String {
        let s = self.server.trim().trim_end_matches('/');
        let s = s.strip_suffix("/ws").unwrap_or(s);
        if s.starts_with("http://") || s.starts_with("https://") {
            s.to_string()
        } else if let Some(rest) = s.strip_prefix("ws://") {
            format!("http://{rest}")
        } else if let Some(rest) = s.strip_prefix("wss://") {
            format!("https://{rest}")
        } else {
            format!("http://{s}")
        }
    }

    pub fn ws_url(&self) -> String {
        let base = self.http_base();
        let ws = base.strip_prefix("https://").map(|r| format!("wss://{r}")).unwrap_or_else(|| base.replacen("http://", "ws://", 1));
        format!("{ws}/ws")
    }
}

// -- updates for the UI -------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum ConnState {
    Connecting,
    Online,
    /// Will retry by itself; the text says why.
    Offline(String),
    /// The server refused the device token: stop and ask the user for a new one.
    Unauthorized,
}

#[derive(Debug, Clone)]
pub enum Update {
    Connection(ConnState),
    Account(Option<AccountInfo>),
    /// Full thread list (after a fresh connect or a gap too large to replay).
    Snapshot(Vec<ThreadSummary>),
    Event(Event),
    /// The account's call changed (protocol v3). Audio goes to [`Client::set_call_audio_sink`].
    Call(zl_proto::CallState),
}

/// Receives the other side's call audio (µ-law frames), off the UI thread.
pub type AudioSink = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ClientError {
    #[error("{0}")]
    Api(ApiError),
    #[error("mất kết nối tới server")]
    Offline,
    #[error("{0}")]
    Other(String),
}

impl From<ApiError> for ClientError {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}

// -- client -------------------------------------------------------------------------------------

type Pending = oneshot::Sender<Result<RespData, ApiError>>;

struct Shared {
    config: ClientConfig,
    http: reqwest::Client,
    cache_dir: PathBuf,
    requests: mpsc::UnboundedSender<(Command, Pending)>,
    state: watch::Sender<ConnState>,
    stop: watch::Sender<bool>,
    last_seq: AtomicU64,
    /// Microphone frames to send while a call is held here.
    audio_out: mpsc::Sender<Vec<u8>>,
    audio_sink: Mutex<Option<AudioSink>>,
    /// Media downloads in flight, so two views asking for one file fetch it once.
    inflight: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

#[derive(Clone)]
pub struct Client(Arc<Shared>);

/// Give up a request after this long without a connection that answers it.
const REQUEST_DEADLINE: Duration = Duration::from_secs(90);

impl Client {
    /// Start the connection task on the current Tokio runtime.
    pub fn start(config: ClientConfig, on_update: impl Fn(Update) + Send + Sync + 'static) -> Self {
        let (requests, rx) = mpsc::unbounded_channel();
        // 10 frames = 200 ms; older microphone audio is not worth sending.
        let (audio_out, audio_rx) = mpsc::channel(10);
        let (state, _) = watch::channel(ConnState::Connecting);
        let (stop, _) = watch::channel(false);
        let cache_dir = cache_root().join("media");
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .expect("HTTP client");
        let shared = Arc::new(Shared {
            config,
            http,
            cache_dir,
            requests,
            state,
            stop,
            last_seq: AtomicU64::new(0),
            audio_out,
            audio_sink: Mutex::new(None),
            inflight: Mutex::new(HashMap::new()),
        });
        tokio::spawn(run(shared.clone(), rx, audio_rx, Arc::new(on_update)));
        Self(shared)
    }

    /// One 20 ms microphone frame for the call held by this device. Dropped when offline or
    /// when the link is behind.
    pub fn send_call_audio(&self, frame: Vec<u8>) {
        if *self.0.state.borrow() == ConnState::Online {
            let _ = self.0.audio_out.try_send(frame);
        }
    }

    /// Where the other side's call audio goes (None: dropped).
    pub fn set_call_audio_sink(&self, sink: Option<AudioSink>) {
        *self.0.audio_sink.lock().unwrap_or_else(|e| e.into_inner()) = sink;
    }

    /// Close the connection for good (e.g. the user changes server or token).
    pub fn stop(&self) {
        self.0.stop.send_replace(true);
    }

    pub fn config(&self) -> &ClientConfig {
        &self.0.config
    }

    pub fn state(&self) -> ConnState {
        self.0.state.borrow().clone()
    }

    /// Send a command and wait for its answer, riding out reconnects (see module docs).
    pub async fn request(&self, cmd: Command) -> Result<RespData, ClientError> {
        let deadline = tokio::time::Instant::now() + REQUEST_DEADLINE;
        let mut state = self.0.state.subscribe();
        loop {
            // Wait for a live connection.
            loop {
                match &*state.borrow_and_update() {
                    ConnState::Online => break,
                    ConnState::Unauthorized => return Err(ClientError::Api(ApiError::Unauthorized)),
                    _ => {}
                }
                if tokio::time::timeout_at(deadline, state.changed()).await.is_err() {
                    return Err(ClientError::Offline);
                }
            }
            let (tx, rx) = oneshot::channel();
            if self.0.requests.send((cmd.clone(), tx)).is_err() {
                return Err(ClientError::Other("client đã dừng".into()));
            }
            match tokio::time::timeout_at(deadline, rx).await {
                Ok(Ok(result)) => return result.map_err(ClientError::Api),
                // Connection dropped before the answer: go around and send again.
                Ok(Err(_)) => continue,
                Err(_) => return Err(ClientError::Offline),
            }
        }
    }

    /// Upload a file for `Command::SendAttachments`; returns its upload id.
    pub async fn upload(&self, path: &Path) -> Result<String, ClientError> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "tep".into());
        let file = tokio::fs::File::open(path).await.map_err(|e| ClientError::Other(format!("mở tệp: {e}")))?;
        let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
        let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(file));
        let url = format!("{}/api/upload", self.0.config.http_base());
        let resp = self
            .0
            .http
            .post(url)
            .query(&[("name", name.as_str())])
            .bearer_auth(&self.0.config.device_token)
            .header(reqwest::header::CONTENT_LENGTH, len)
            .body(body)
            .send()
            .await
            .map_err(|e| ClientError::Other(format!("tải lên: {}", e.without_url())))?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(ClientError::Api(ApiError::Unauthorized));
        }
        if !resp.status().is_success() {
            return Err(ClientError::Other(resp.text().await.unwrap_or_default()));
        }
        #[derive(Deserialize)]
        struct Uploaded {
            upload_id: String,
        }
        let u: Uploaded = resp.json().await.map_err(|e| ClientError::Other(e.without_url().to_string()))?;
        Ok(u.upload_id)
    }

    /// Path of a cached media file, downloading it first if needed. `role` is `thumb` or
    /// `original`. Errors with `ApiError::NotFound` while the server does not have it yet.
    pub async fn media(&self, msg_id: &str, role: &str) -> Result<PathBuf, ClientError> {
        let safe: String = msg_id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
        let path = self.0.cache_dir.join(format!("{safe}.{role}"));
        if path.exists() {
            return Ok(path);
        }
        let lock = {
            let mut map = self.0.inflight.lock().unwrap();
            map.entry(path.to_string_lossy().into_owned()).or_default().clone()
        };
        let _guard = lock.lock().await;
        if path.exists() {
            return Ok(path);
        }
        let url = format!("{}/api/media/{}/{}", self.0.config.http_base(), safe, role);
        let resp = self
            .0
            .http
            .get(url)
            .bearer_auth(&self.0.config.device_token)
            .send()
            .await
            .map_err(|e| ClientError::Other(e.without_url().to_string()))?;
        match resp.status().as_u16() {
            200 => {}
            401 => return Err(ClientError::Api(ApiError::Unauthorized)),
            404 | 409 => return Err(ClientError::Api(ApiError::NotFound)),
            s => return Err(ClientError::Other(format!("HTTP {s}"))),
        }
        let bytes = resp.bytes().await.map_err(|e| ClientError::Other(e.without_url().to_string()))?;
        tokio::fs::create_dir_all(&self.0.cache_dir).await.map_err(|e| ClientError::Other(e.to_string()))?;
        let tmp = path.with_extension(format!("{role}.part"));
        tokio::fs::write(&tmp, &bytes).await.map_err(|e| ClientError::Other(e.to_string()))?;
        tokio::fs::rename(&tmp, &path).await.map_err(|e| ClientError::Other(e.to_string()))?;
        Ok(path)
    }
}

impl Client {
    /// Download the app build `info` for `platform` (`GET /api/update/{platform}`) into the
    /// cache and check its SHA-256. `progress(done, total)` runs as bytes arrive.
    pub async fn download_update(
        &self,
        platform: &str,
        info: &zl_proto::UpdateInfo,
        ext: &str,
        progress: impl Fn(u64, u64),
    ) -> Result<PathBuf, ClientError> {
        use futures_util::StreamExt;
        use sha2::Digest;
        use tokio::io::AsyncWriteExt;
        let err = |e: &dyn std::fmt::Display| ClientError::Other(e.to_string());
        let dir = self.0.cache_dir.join("update");
        tokio::fs::create_dir_all(&dir).await.map_err(|e| err(&e))?;
        let path = dir.join(format!("zl-sv-{}.{ext}", info.build));
        let hex = |d: &[u8]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        // Already downloaded earlier?
        if let Ok(bytes) = tokio::fs::read(&path).await {
            if hex(&sha2::Sha256::digest(&bytes)).eq_ignore_ascii_case(&info.sha256) {
                return Ok(path);
            }
        }
        let url = format!("{}/api/update/{platform}?build={}", self.0.config.http_base(), info.build);
        let resp = self
            .0
            .http
            .get(url)
            .bearer_auth(&self.0.config.device_token)
            .timeout(std::time::Duration::from_secs(1800))
            .send()
            .await
            .map_err(|e| ClientError::Other(e.without_url().to_string()))?;
        match resp.status().as_u16() {
            200 => {}
            401 => return Err(ClientError::Api(ApiError::Unauthorized)),
            404 => return Err(ClientError::Api(ApiError::NotFound)),
            s => return Err(ClientError::Other(format!("HTTP {s}"))),
        }
        let total = resp.content_length().unwrap_or(info.size);
        let tmp = path.with_extension(format!("{ext}.part"));
        let mut file = tokio::fs::File::create(&tmp).await.map_err(|e| err(&e))?;
        let mut hasher = sha2::Sha256::new();
        let mut done = 0u64;
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| ClientError::Other(e.without_url().to_string()))?;
            hasher.update(&chunk);
            file.write_all(&chunk).await.map_err(|e| err(&e))?;
            done += chunk.len() as u64;
            progress(done, total);
        }
        file.flush().await.map_err(|e| err(&e))?;
        drop(file);
        if !hex(&hasher.finalize()).eq_ignore_ascii_case(&info.sha256) {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(ClientError::Other("tệp tải về bị hỏng (sai SHA-256)".into()));
        }
        tokio::fs::rename(&tmp, &path).await.map_err(|e| err(&e))?;
        Ok(path)
    }

    /// Windows: the patch from build `from` to the newest exe
    /// (`GET /api/update/{platform}/patch?from=`). `None`: the server has none (use the
    /// installer). Returns the patch and the build, SHA-256 and size of the exe it makes.
    pub async fn download_patch(&self, platform: &str, from: u64) -> Result<Option<(Vec<u8>, u64, String, u64)>, ClientError> {
        let url = format!("{}/api/update/{platform}/patch?from={from}", self.0.config.http_base());
        let resp = self
            .0
            .http
            .get(url)
            .bearer_auth(&self.0.config.device_token)
            .timeout(std::time::Duration::from_secs(900))
            .send()
            .await
            .map_err(|e| ClientError::Other(e.without_url().to_string()))?;
        match resp.status().as_u16() {
            200 => {}
            404 => return Ok(None),
            401 => return Err(ClientError::Api(ApiError::Unauthorized)),
            s => return Err(ClientError::Other(format!("HTTP {s}"))),
        }
        let header = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let build: u64 = header("x-target-build").parse().unwrap_or(0);
        let sha = header("x-target-sha256");
        let size: u64 = header("x-target-size").parse().unwrap_or(0);
        if build == 0 || sha.len() != 64 {
            return Ok(None);
        }
        let bytes = resp.bytes().await.map_err(|e| ClientError::Other(e.without_url().to_string()))?;
        Ok(Some((bytes.to_vec(), build, sha, size)))
    }

    /// An image on Zalo's CDN (avatar, sticker, pack icon) through the server's `/api/img`,
    /// cached on disk by URL.
    pub async fn image(&self, url: &str) -> Result<PathBuf, ClientError> {
        let dir = self.0.cache_dir.with_file_name("img");
        let path = dir.join(format!("{:016x}", fnv1a(url.as_bytes())));
        if path.exists() {
            return Ok(path);
        }
        let lock = {
            let mut map = self.0.inflight.lock().unwrap();
            map.entry(path.to_string_lossy().into_owned()).or_default().clone()
        };
        let _guard = lock.lock().await;
        if path.exists() {
            return Ok(path);
        }
        let resp = self
            .0
            .http
            .get(format!("{}/api/img", self.0.config.http_base()))
            .query(&[("url", url)])
            .bearer_auth(&self.0.config.device_token)
            .send()
            .await
            .map_err(|e| ClientError::Other(e.without_url().to_string()))?;
        match resp.status().as_u16() {
            200 => {}
            401 => return Err(ClientError::Api(ApiError::Unauthorized)),
            s => return Err(ClientError::Other(format!("HTTP {s}"))),
        }
        let bytes = resp.bytes().await.map_err(|e| ClientError::Other(e.without_url().to_string()))?;
        tokio::fs::create_dir_all(&dir).await.map_err(|e| ClientError::Other(e.to_string()))?;
        let tmp = path.with_extension("part");
        tokio::fs::write(&tmp, &bytes).await.map_err(|e| ClientError::Other(e.to_string()))?;
        tokio::fs::rename(&tmp, &path).await.map_err(|e| ClientError::Other(e.to_string()))?;
        Ok(path)
    }
}

/// Stable 64-bit FNV-1a (cache file names; not security relevant).
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Directory for app settings next to `client.toml`.
pub fn config_dir() -> PathBuf {
    config_root()
}

/// Where the app may keep its own temporary files (pasted images, …).
pub fn cache_dir() -> PathBuf {
    cache_root()
}

// -- connection task ----------------------------------------------------------------------------

async fn run(
    shared: Arc<Shared>,
    mut requests: mpsc::UnboundedReceiver<(Command, Pending)>,
    mut audio: mpsc::Receiver<Vec<u8>>,
    on_update: Arc<dyn Fn(Update) + Send + Sync>,
) {
    let mut backoff = Duration::from_secs(1);
    let mut stop = shared.stop.subscribe();
    loop {
        if *stop.borrow() {
            return;
        }
        shared.state.send_replace(ConnState::Connecting);
        on_update(Update::Connection(ConnState::Connecting));
        let outcome = tokio::select! {
            o = connect_once(&shared, &mut requests, &mut audio, &*on_update) => o,
            _ = stop.wait_for(|s| *s) => return,
        };
        let state = match outcome {
            Ok(()) => ConnState::Offline("server đóng kết nối".into()),
            Err(ConnEnd::Unauthorized) => ConnState::Unauthorized,
            Err(ConnEnd::Failed(why, was_online)) => {
                if was_online {
                    backoff = Duration::from_secs(1);
                }
                ConnState::Offline(why)
            }
        };
        shared.state.send_replace(state.clone());
        on_update(Update::Connection(state.clone()));
        if state == ConnState::Unauthorized {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

enum ConnEnd {
    Unauthorized,
    /// Reason, and whether the connection got as far as `Welcome`.
    Failed(String, bool),
}

async fn connect_once(
    shared: &Shared,
    requests: &mut mpsc::UnboundedReceiver<(Command, Pending)>,
    audio: &mut mpsc::Receiver<Vec<u8>>,
    on_update: &(dyn Fn(Update) + Send + Sync),
) -> Result<(), ConnEnd> {
    // Microphone audio queued while offline is stale.
    while audio.try_recv().is_ok() {}
    let url = shared.config.ws_url();
    let endpoint = ServerEndpoint { url: url.clone(), device_token: shared.config.device_token.clone() };
    let fail = |e: &dyn std::fmt::Display, online: bool| ConnEnd::Failed(e.to_string(), online);

    let (ws, _) = tokio::time::timeout(Duration::from_secs(20), tokio_tungstenite::connect_async(url.as_str()))
        .await
        .map_err(|_| fail(&"hết thời gian kết nối", false))?
        .map_err(|e| fail(&describe_ws_error(&e), false))?;
    let (mut sink, mut stream) = ws.split();
    let last = shared.last_seq.load(Ordering::Relaxed);
    let hello = hello(&endpoint, (last > 0).then_some(last));
    sink.send(WsMsg::Binary(encode(&hello).into())).await.map_err(|e| fail(&e, false))?;

    let mut pending: HashMap<u32, Pending> = HashMap::new();
    let mut next_id: u32 = 1;
    let mut online = false;
    let mut ping = tokio::time::interval(Duration::from_secs(25));
    ping.tick().await;
    let mut last_rx = tokio::time::Instant::now();

    loop {
        tokio::select! {
            frame = stream.next() => {
                let bytes = match frame {
                    Some(Ok(WsMsg::Binary(b))) => b,
                    Some(Ok(WsMsg::Close(_))) | None => return Err(fail(&"server đóng kết nối", online)),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(fail(&e, online)),
                };
                last_rx = tokio::time::Instant::now();
                let msg: ServerMsg = match zl_proto::decode(&bytes) {
                    Ok(m) => m,
                    Err(e) => return Err(fail(&format!("khung không đọc được: {e}"), online)),
                };
                match msg {
                    ServerMsg::Welcome { account, .. } => {
                        online = true;
                        shared.state.send_replace(ConnState::Online);
                        on_update(Update::Connection(ConnState::Online));
                        on_update(Update::Account(account));
                    }
                    ServerMsg::Resp { req_id: 0, result: Err(ApiError::Unauthorized) } => return Err(ConnEnd::Unauthorized),
                    ServerMsg::Resp { req_id: 0, result: Err(e) } => return Err(fail(&e, online)),
                    ServerMsg::Resp { req_id, result } => {
                        if let Some(tx) = pending.remove(&req_id) {
                            let _ = tx.send(result);
                        }
                    }
                    ServerMsg::Snapshot { seq, threads } => {
                        shared.last_seq.store(seq, Ordering::Relaxed);
                        on_update(Update::Snapshot(threads));
                    }
                    ServerMsg::Event { seq, event } => {
                        if seq > 0 {
                            shared.last_seq.fetch_max(seq, Ordering::Relaxed);
                        }
                        on_update(Update::Event(event));
                    }
                    ServerMsg::Pong => {}
                    ServerMsg::Call(st) => on_update(Update::Call(st)),
                    ServerMsg::CallAudio(frame) => {
                        let sink = shared.audio_sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if let Some(sink) = sink {
                            sink(frame);
                        }
                    }
                }
            }
            frame = audio.recv(), if online => {
                let Some(frame) = frame else { continue };
                sink.send(WsMsg::Binary(encode(&ClientMsg::CallAudio(frame)).into())).await.map_err(|e| fail(&e, online))?;
            }
            req = requests.recv(), if online => {
                let Some((cmd, tx)) = req else { return Ok(()) };
                let req_id = next_id;
                next_id = next_id.wrapping_add(1).max(1);
                pending.insert(req_id, tx);
                sink.send(WsMsg::Binary(encode(&ClientMsg::Req { req_id, cmd }).into())).await.map_err(|e| fail(&e, online))?;
            }
            _ = ping.tick() => {
                if last_rx.elapsed() > Duration::from_secs(75) {
                    return Err(fail(&"server không phản hồi", online));
                }
                sink.send(WsMsg::Binary(encode(&ClientMsg::Ping).into())).await.map_err(|e| fail(&e, online))?;
            }
        }
    }
}

/// Human-readable reason for a failed WebSocket handshake.
fn describe_ws_error(e: &tokio_tungstenite::tungstenite::Error) -> String {
    use tokio_tungstenite::tungstenite::Error;
    match e {
        Error::Http(resp) if resp.status().as_u16() == 403 => {
            "server chỉ nhận thiết bị đăng nhập Tailscale bằng tài khoản của chủ server (403)".into()
        }
        Error::Http(resp) => format!("server trả HTTP {}", resp.status()),
        other => other.to_string(),
    }
}

fn encode(msg: &ClientMsg) -> Vec<u8> {
    zl_proto::encode(msg).expect("client messages always encode")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_carries_resume_point() {
        let ep = ServerEndpoint { url: "ws://127.0.0.1:7788/ws".into(), device_token: "t".into() };
        match hello(&ep, Some(41)) {
            ClientMsg::Hello { proto_version, last_seq, .. } => {
                assert_eq!(proto_version, PROTO_VERSION);
                assert_eq!(last_seq, Some(41));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn server_urls_are_normalized() {
        let c = |s: &str| ClientConfig { server: s.into(), device_token: "t".into() };
        assert_eq!(c("myserver").ws_url(), "ws://myserver/ws");
        assert_eq!(c("http://myserver.x.ts.net/").http_base(), "http://myserver.x.ts.net");
        assert_eq!(c("https://h:8443").ws_url(), "wss://h:8443/ws");
        assert_eq!(c("ws://127.0.0.1:7788/ws").http_base(), "http://127.0.0.1:7788");
        assert!(!ClientConfig::default().is_complete());
    }
}
