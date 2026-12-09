//! Server configuration (`zl-sv.toml`).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Addresses to listen on. Only loopback and the machine's tailnet IP are ever acceptable.
    #[serde(default = "default_listen")]
    pub listen: Vec<SocketAddr>,
    /// Session, databases and media. Created with mode 0700.
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    /// Access from other tailnet devices through `tailscale serve`.
    #[serde(default)]
    pub tailnet: Option<TailnetConfig>,
    /// AI features (summaries, translation, auto-reply): an OpenAI-compatible endpoint.
    #[serde(default)]
    pub ai: Option<AiConfig>,
}

/// An OpenAI-compatible chat endpoint (`<url>/chat/completions`), e.g. a local gateway.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiConfig {
    /// Base URL ending in `/v1`, e.g. `http://127.0.0.1:8000/v1`.
    pub url: String,
    #[serde(default)]
    pub api_key: String,
    /// Model name the endpoint understands.
    pub model: String,
}

/// `tailscale serve` terminates tailnet connections and proxies them to `proxy_listen`, adding
/// `Tailscale-User-Login`. That listener only answers requests whose login is `owner_login`,
/// so other users sharing the tailnet are refused.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TailnetConfig {
    /// Loopback address `tailscale serve` proxies to, e.g. `127.0.0.1:7789`.
    pub proxy_listen: SocketAddr,
    /// Tailscale login name of the owner (`tailscale whois`), e.g. `name@example.com`.
    pub owner_login: String,
}

fn default_listen() -> Vec<SocketAddr> {
    vec![SocketAddr::from(([127, 0, 0, 1], 7788))]
}

fn default_data_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".local/share/zl-sv"))
        .unwrap_or_else(|| PathBuf::from("/var/lib/zl-sv"))
}

impl Default for Config {
    fn default() -> Self {
        Self { listen: default_listen(), data_dir: default_data_dir(), tailnet: None, ai: None }
    }
}

impl Config {
    /// Load `path`, or the defaults when it does not exist.
    pub fn load(path: &Path) -> Result<Self> {
        let cfg = match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("đọc cấu hình {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e).with_context(|| format!("mở cấu hình {}", path.display())),
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.listen.is_empty() {
            bail!("`listen` không được để trống");
        }
        for addr in &self.listen {
            if addr.ip().is_unspecified() {
                bail!("không được lắng nghe trên {addr}: chỉ dùng 127.0.0.1 hoặc IP tailnet");
            }
            // Until Tailscale whois + admin password are enforced, nothing but loopback is safe.
            if !addr.ip().is_loopback() {
                bail!(
                    "chưa bật được {addr}: lắng nghe trên tailnet cần xác thực (Tailscale whois + mật khẩu quản trị), \
                     phần này chưa được cài đặt; hãy dùng [tailnet] + `tailscale serve`"
                );
            }
        }
        if let Some(t) = &self.tailnet {
            if !t.proxy_listen.ip().is_loopback() {
                bail!("[tailnet] proxy_listen phải là địa chỉ loopback, `tailscale serve` sẽ proxy tới đó");
            }
            if self.listen.contains(&t.proxy_listen) {
                bail!("[tailnet] proxy_listen ({}) không được trùng với `listen`", t.proxy_listen);
            }
            let login = t.owner_login.trim();
            if login.is_empty() || login != t.owner_login || !login.contains('@') {
                bail!("[tailnet] owner_login phải là login Tailscale dạng ten@mien");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config> {
        let cfg: Config = toml::from_str(text)?;
        cfg.validate()?;
        Ok(cfg)
    }

    #[test]
    fn defaults_are_loopback_only() {
        let cfg = parse("").unwrap();
        assert!(cfg.listen.iter().all(|a| a.ip().is_loopback()));
    }

    #[test]
    fn wildcard_listen_is_rejected() {
        assert!(parse(r#"listen = ["0.0.0.0:7788"]"#).is_err());
        assert!(parse(r#"listen = ["[::]:7788"]"#).is_err());
    }

    #[test]
    fn tailnet_listen_needs_auth_first() {
        assert!(parse(r#"listen = ["100.64.0.1:7788"]"#).is_err());
    }

    #[test]
    fn tailnet_proxy_must_be_loopback_and_distinct() {
        let ok = "[tailnet]\nproxy_listen = \"127.0.0.1:7789\"\nowner_login = \"me@example.com\"";
        assert!(parse(ok).is_ok());
        assert!(parse(&ok.replace("127.0.0.1:7789", "100.64.0.1:7789")).is_err());
        assert!(parse(&ok.replace("7789", "7788")).is_err(), "same port as default listen");
        assert!(parse(&ok.replace("me@example.com", "")).is_err());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(parse("lisen = []").is_err());
    }
}
