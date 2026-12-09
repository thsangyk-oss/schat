//! zl-server — keeps the Zalo session alive, stores every message, serves the zl-sv clients and
//! the admin web app. Design: `docs/THIET_KE.md`.

mod account;
mod actions;
mod calls;
mod client_api;
mod client_http;
mod config;
mod convert;
mod updates;
mod db;
mod db_ext;
mod ext;
mod ingest;
mod media;
mod send;
mod system;
mod web;
mod zapi;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long open connections get to close after SIGTERM/Ctrl-C.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

use anyhow::{Context, Result};
use clap::Parser;
use tokio::net::TcpListener;
use tracing::{error, info};

#[derive(Parser)]
#[command(version, about = "zl-sv server")]
struct Args {
    /// Configuration file (TOML). Missing file = defaults (127.0.0.1:7788).
    #[arg(long, env = "ZL_SV_CONFIG", default_value = "zl-sv.toml")]
    config: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,zl_server=debug".into()),
        )
        .init();

    let args = Args::parse();
    let config = config::Config::load(&args.config)?;
    create_private_dir(&config.data_dir)?;
    // zalo-core stores everything relative to the working directory (it `chdir`s into its data
    // folder too), so do the same before any upstream code runs. The config is already loaded.
    std::env::set_current_dir(&config.data_dir)
        .with_context(|| format!("chuyển vào thư mục dữ liệu {}", config.data_dir.display()))?;
    info!("thư mục dữ liệu: {}", config.data_dir.display());

    let account = account::ZaloAccount::load().await?;
    let hub = ingest::Hub::new(db::Db::open(std::path::Path::new("zl.db"))?);
    tokio::spawn(ingest::run(hub.clone(), account.clone()));
    tokio::spawn(media::run(hub.clone(), account.clone()));
    tokio::spawn(client_http::sweep_uploads());
    calls::Calls::start(hub.clone(), account.clone());
    let sender = send::Sender::new(hub.clone(), account.clone());
    ext::start(sender.clone(), config.ai.clone()).await;
    let mcp_sender = sender.clone();
    let api = Arc::new(client_api::ClientApi { hub, account: account.clone(), sender });
    let state = Arc::new(web::AppState { config: config.clone(), started: Instant::now(), account, api });

    // The MCP endpoint (ext/mcp.rs) is only served on loopback addresses.
    let mut bindings = config
        .listen
        .iter()
        .map(|a| {
            let app = web::router(state.clone());
            (*a, if a.ip().is_loopback() { app.merge(ext::mcp::router(mcp_sender.clone())) } else { app })
        })
        .collect::<Vec<_>>();
    if let Some(t) = &config.tailnet {
        bindings.push((t.proxy_listen, web::tailnet_router(state.clone(), t.owner_login.clone())));
        info!("cổng tailnet {} chỉ nhận login {}", t.proxy_listen, t.owner_login);
    }

    let mut servers = tokio::task::JoinSet::new();
    for (addr, app) in bindings {
        let listener = TcpListener::bind(addr).await.with_context(|| format!("không bind được {addr}"))?;
        info!("đang lắng nghe http://{addr}/admin/");
        servers.spawn(async move { axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await });
    }
    let drain = async {
        while let Some(res) = servers.join_next().await {
            match res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => error!("server dừng do lỗi: {e:#}"),
                Err(e) => error!("tác vụ server bị huỷ: {e}"),
            }
        }
    };
    // Graceful shutdown waits for open connections, but SSE streams and client WebSockets
    // never end on their own: give them a moment, then exit anyway.
    tokio::select! {
        _ = drain => {}
        _ = async { shutdown_signal().await; tokio::time::sleep(SHUTDOWN_GRACE).await } => {
            info!("hết {}s chờ kết nối đóng; dừng", SHUTDOWN_GRACE.as_secs());
        }
    }
    info!("đã dừng");
    Ok(())
}

fn create_private_dir(dir: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("tạo thư mục dữ liệu {}", dir.display()))?;
    // An existing directory keeps its mode; tighten it, it will hold the Zalo session.
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
    tokio::select! {
        _ = ctrl_c => {}
        _ = term.recv() => {}
    }
}
