//! Pre-login flow: server info → password login → session bootstrap.
//!
//! Notes: `re-notes/01_login.md` §5.

use anyhow::Result;
use serde_json::{json, Value};
use sha2::Digest;

use crate::param_cipher::ParamCipher;
use crate::session::{obj, urlencode, Session, ZPW_TYPE, ZPW_VER};

/// `GET {auth}/api/login/getServerInfo` — unauthenticated, gates param encryption.
///
/// [O] Bundle body:
/// ```text
/// o = { imei, type: apiType, client_version: apiVersion, computer_name,
///       sp_mtn: -1, bkt: -1 }
/// o.signkey = getSignKey("getserverinfo", o)
/// GET {auth}/api/login/getServerInfo?a=1&b=2…   // params inline, NOT params=
/// ```
pub async fn get_server_info(s: &Session) -> Result<Value> {
    let mut p = serde_json::Map::new();
    p.insert("imei".into(), json!(s.imei));
    p.insert("type".into(), json!(ZPW_TYPE));
    p.insert("client_version".into(), json!(ZPW_VER));
    p.insert("computer_name".into(), json!(s.computer_name));
    p.insert("sp_mtn".into(), json!(-1));
    p.insert("bkt".into(), json!(-1));

    let sig = crate::crypto::sign_key("getserverinfo", &p);
    let query: String = p
        .iter()
        .map(|(k, v)| {
            let val = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            format!("{}={}", k, urlencode(&val))
        })
        .collect::<Vec<_>>()
        .join("&");

    let url = format!(
        "{}/api/login/getServerInfo?{query}&signkey={sig}",
        s.domains.auth
    );
    s.get(&url).await
}

/// `_constructUrlParams(obj)` — flatten a JSON object into `k=v&k=v`.
fn flatten_query(v: &Value) -> String {
    let Some(m) = v.as_object() else {
        return String::new();
    };
    m.iter()
        .map(|(k, val)| {
            let sv = match val {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            format!("{}={}", k, urlencode(&sv))
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// `GET /api/login/getLoginInfo` — returns session keys (dkey, zpw_enk, endpoints).
pub async fn get_login_info(s: &Session) -> Result<Value> {
    let client_time = unix_now();
    let payload = obj(&[
        ("imei", json!(s.imei)),
        ("computer_name", json!(s.computer_name)),
        ("language", json!("vi")),
        ("ts", json!(client_time)),
    ]);
    let cipher = ParamCipher::new(ZPW_TYPE, &s.imei, client_time)?;
    let body = cipher.build_body(ZPW_TYPE, ZPW_VER, &payload, "getlogininfo")?;
    let query = flatten_query(&body);

    // Try both auth host (wpa.zaloapp.com, where PC session cookies live)
    // and wpa_chat (wpa.chat.zalo.me, where web session cookies live).
    let hosts = [&s.domains.auth, &s.domains.wpa_chat];
    let mut last_err = anyhow::anyhow!("get_login_info failed on all hosts");

    for host in hosts {
        let url = format!("{host}/api/login/getLoginInfo?{query}&nretry=0");
        match s.get(&url).await {
            Ok(resp) => {
                let decrypted = s.maybe_decrypt(resp, cipher.key().as_bytes()).await;
                let code = decrypted.get("error_code").and_then(|c| c.as_i64()).unwrap_or(0);
                if code == 0 {
                    return Ok(decrypted);
                }
            }
            Err(e) => {
                last_err = e;
            }
        }
    }
    Err(last_err)
}

/// Pull `dkey` / `zpw_enk` / domains out of a login response payload.
///
/// Pull `dkey` / `zpw_enk` / domains out of a login response payload.
/// Preserves already established session credentials if the new payload only contains partial fields.
pub fn apply_login_config(s: &mut Session, cfg: &Value) {
    let new_dkey = cfg
        .get("uid")
        .or_else(|| cfg.get("userId"))
        .or_else(|| cfg.get("account").and_then(|a| a.get("userId").or_else(|| a.get("uid"))))
        .or_else(|| cfg.get("dkey"))
        .and_then(as_str)
        .unwrap_or_default();

    let new_enk = cfg.get("zpw_enk").and_then(as_str).unwrap_or_default();
    let new_send2me_id = cfg.get("send2me_id").and_then(as_str).unwrap_or_default();

    let new_sek = cfg
        .get("zpw_sek")
        .or_else(|| cfg.get("account").and_then(|a| a.get("zpw_sek")))
        .and_then(as_str)
        .unwrap_or_default();

    let new_name = cfg
        .get("account")
        .and_then(|a| a.get("display_name"))
        .or_else(|| cfg.get("display_name"))
        .or_else(|| cfg.get("settings").and_then(|st| st.get("profile")).and_then(|p| p.get("name")))
        .and_then(as_str)
        .unwrap_or_default();

    if !new_enk.is_empty() {
        let raw = crate::crypto::parse_secret_key(&new_enk);
        s.secret_key = Some(raw);
    }
    if !new_sek.is_empty() {
        s.set_zpw_sek(new_sek.clone());
    }

    let mut current = s.login.take().unwrap_or_default();
    if !new_dkey.is_empty() { current.uin = new_dkey.to_string(); }
    if !new_enk.is_empty() { current.zpw_enk = new_enk.to_string(); }
    if !new_sek.is_empty() { current.zpw_sek = new_sek.to_string(); }
    else if current.zpw_sek.is_empty() {
        if let Some(ref sek) = s.zpw_sek {
            current.zpw_sek = sek.clone();
        }
    }
    if !new_name.is_empty() { current.display_name = new_name.to_string(); }
    if !new_send2me_id.is_empty() { current.send2me_id = new_send2me_id.to_string(); }

    s.login = Some(current);

    // Domain overrides: `zpw_chts_new` and `zpw_ctrs_new` are long-polling hosts,
    // while `zpw_service_map_v3` holds the REST API domains.
    s.apply_server_info(cfg);
    // A real login response means the session is fresh: drop the "refused" marker so it
    // cannot leak into the new `session.json` (#21).
    s.clear_expired();
    if let Some(v) = cfg.get("zpw_chts_new").and_then(as_str) {
        if !v.is_empty() {
            s.domains.lp_chat = normalize_host(&v);
        }
    }
    if let Some(v) = cfg.get("zpw_ctrs_new").and_then(as_str) {
        if !v.is_empty() {
            s.domains.lp_control = normalize_host(&v);
        }
    }
}

fn normalize_host(v: &str) -> String {
    if v.starts_with("http") {
        v.trim_end_matches('/').to_string()
    } else {
        format!("https://{}", v.trim_end_matches('/'))
    }
}

fn as_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
