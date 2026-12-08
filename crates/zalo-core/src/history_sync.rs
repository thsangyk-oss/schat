//! Paged history sync for groups, "Cloud của tôi", and mobile message sync (`Đồng bộ tin nhắn từ điện thoại`, #19, #23, #68).
//!
//! - Group & Cloud history walks `/api/cm/getoldv2` backwards 50 messages at a time from the oldest
//!   message already in `zalo_history.db`, so a second run resumes where the first stopped.
//! - Phone message sync (`sync_phone_messages`, #68) triggers Zalo's mobile pull endpoints
//!   (`/api/message/pull_mobile_msg` cmd `12000` & `/api/transfer-sync-v2/request-sync` cmd `12888`),
//!   drains `lp_chat` multi-batch queues (`getChatFromPolling`), batch-queries `/api/preloadconvers/get-last-msgs`
//!   across all 1-1 and group threads in 25-thread chunks, and syncs recent cloud/group history into `zalo_history.db`.

use anyhow::Result;

static LATEST_MOBILE_TEMP_KEY: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Return the most recent `temp_key` issued by the user's phone on login (if any).
pub fn latest_mobile_temp_key() -> String {
    LATEST_MOBILE_TEMP_KEY
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct SyncV2Keys {
    pub ik_pub: String,
    pub ik_priv: String,
    pub ek_pub: String,
    pub ek_priv: String,
}

#[derive(Debug, Clone)]
struct SyncV2KeysRaw {
    ik_pub: Vec<u8>,
    ik_priv: Vec<u8>,
    ek_pub: Vec<u8>,
    ek_priv: Vec<u8>,
}

/// Khóa Sync V2 ed25519 của phiên hiện tại (raw bytes, giữ trong bộ nhớ).
static CURRENT_V2_KEYS: std::sync::Mutex<Option<SyncV2KeysRaw>> = std::sync::Mutex::new(None);

pub fn generate_sync_v2_keys_for(uin: &str) -> Result<SyncV2Keys> {
    // wasmtime host (không cần Node.js). scripts/sync_v2_helper.js chỉ còn
    // là tài liệu tham khảo cho luồng JS gốc (deprecated path).
    // QUAN TRỌNG (đúng Zalo PC `genSyncKeyPair`): ik là IDENTITY key cố định
    // của tài khoản (lưu `accounts/<uin>/sync_identity.json`, gen 1 lần duy nhất),
    // chỉ ek là ephemeral (gen mới mỗi lần sync). Gen ik mới mỗi lần khiến điện
    // thoại thấy key lạ → văng app khi bấm vào thông báo đồng bộ.
    let host = crate::zproto_host::ZprotoHost::load()?;
    let (ik_pub, ik_priv) = load_or_create_identity_key(&host, uin)?;
    let (ek_pub, ek_priv) = host.generate_keypair()?;
    use base64::Engine;
    let keys = SyncV2Keys {
        ik_pub: base64::engine::general_purpose::STANDARD.encode(&ik_pub),
        ik_priv: hex_encode(&ik_priv),
        ek_pub: base64::engine::general_purpose::STANDARD.encode(&ek_pub),
        ek_priv: hex_encode(&ek_priv),
    };
    if let Ok(mut g) = CURRENT_V2_KEYS.lock() {
        *g = Some(SyncV2KeysRaw { ik_pub, ik_priv, ek_pub: ek_pub.clone(), ek_priv });
    }
    Ok(keys)
}

fn hex_encode(bytes: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

/// Đọc identity key từ `accounts/<uin>/sync_identity.json`, gen mới + lưu nếu chưa có.
fn load_or_create_identity_key(
    host: &crate::zproto_host::ZprotoHost,
    uin: &str,
) -> Result<(Vec<u8>, Vec<u8>)> {
    use base64::Engine;
    let path = crate::account_manager::sync_identity_path_for(uin);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            let dec = |k: &str| {
                v.get(k)
                    .and_then(|x| x.as_str())
                    .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
            };
            if let (Some(pubk), Some(privk)) = (dec("public_key"), dec("private_key")) {
                if pubk.len() == 33 && privk.len() == 32 {
                    crate::logger::log_sync("ik: dùng identity key đã lưu");
                    return Ok((pubk, privk));
                }
            }
        }
    }
    let (pubk, privk) = host.generate_keypair()?;
    let doc = serde_json::json!({
        "public_key": base64::engine::general_purpose::STANDARD.encode(&pubk),
        "private_key": base64::engine::general_purpose::STANDARD.encode(&privk),
    });
    let text = serde_json::to_string_pretty(&doc).unwrap_or_default();
    let _ = crate::data_dir::write_private_atomic(&path, text.as_bytes());
    crate::logger::log_sync("ik: đã gen identity key mới + lưu");
    Ok((pubk, privk))
}

pub fn current_v2_keys() -> Result<SyncV2Keys> {
    use base64::Engine;
    let raw = current_v2_keys_raw()?;
    Ok(SyncV2Keys {
        ik_pub: base64::engine::general_purpose::STANDARD.encode(&raw.ik_pub),
        ik_priv: hex_encode(&raw.ik_priv),
        ek_pub: base64::engine::general_purpose::STANDARD.encode(&raw.ek_pub),
        ek_priv: hex_encode(&raw.ek_priv),
    })
}

fn current_v2_keys_raw() -> Result<SyncV2KeysRaw> {
    CURRENT_V2_KEYS
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .ok_or_else(|| anyhow::anyhow!("chưa có khóa Sync V2 — gọi generate_sync_v2_keys trước"))
}

static ACTIVE_V2_SYNC_ID: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_active_v2_sync_id(sync_id: Option<String>) {
    if let Ok(mut guard) = ACTIVE_V2_SYNC_ID.lock() {
        *guard = sync_id;
    }
}

/// Parse bare Sync V2 call duration strings like `"0:18"`, `"0:2"`, `"1:14"`, or `"1:02:03"`.
pub(crate) fn parse_colon_duration_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() || !s.contains(':') {
        return None;
    }
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    if !parts
        .iter()
        .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    if parts.len() == 2 {
        let mins: u64 = parts[0].parse().ok()?;
        let secs: u64 = parts[1].parse().ok()?;
        if secs >= 60 {
            return None;
        }
        Some(mins * 60 + secs)
    } else {
        let hrs: u64 = parts[0].parse().ok()?;
        let mins: u64 = parts[1].parse().ok()?;
        let secs: u64 = parts[2].parse().ok()?;
        if mins >= 60 || secs >= 60 {
            return None;
        }
        Some(hrs * 3600 + mins * 60 + secs)
    }
}

pub(crate) fn is_raw_call_duration_text(raw: &str) -> bool {
    parse_colon_duration_secs(raw).is_some()
}

fn parse_json_obj(raw: Option<&str>) -> Option<serde_json::Map<String, serde_json::Value>> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    match serde_json::from_str::<serde_json::Value>(s).ok()? {
        serde_json::Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Format canonical call bubble text (`📞 Cuộc gọi thoại ...` / `📹 Cuộc gọi video ...`)
/// from Sync V2 `Attach` metadata (`action`, `params`, `description`, and `m.content` like `"0:18"` or `""`).
pub(crate) fn format_sync_v2_call_text(
    content: &str,
    action: Option<&str>,
    params_raw: Option<&str>,
    description: Option<&str>,
    is_outgoing: bool,
) -> (String, bool, Option<u64>) {
    let params = parse_json_obj(params_raw);
    let param_u64 = |keys: &[&str]| -> Option<u64> {
        let p = params.as_ref()?;
        for k in keys {
            if let Some(v) = p.get(*k) {
                if let Some(n) = v.as_u64() {
                    return Some(n);
                }
                if let Some(i) = v.as_i64() {
                    if i >= 0 {
                        return Some(i as u64);
                    }
                }
                if let Some(s) = v.as_str().and_then(|s| s.trim().parse::<u64>().ok()) {
                    return Some(s);
                }
            }
        }
        None
    };

    let is_video = param_u64(&["calltype", "callType"]) == Some(1)
        || description.is_some_and(|d| d.to_lowercase().contains("video"))
        || content.to_lowercase().contains("video");

    let is_caller = params
        .as_ref()
        .and_then(|p| p.get("isCaller"))
        .and_then(|v| match v {
            serde_json::Value::Bool(b) => Some(*b),
            serde_json::Value::Number(n) => n.as_i64().map(|i| i != 0),
            serde_json::Value::String(s) => match s.trim() {
                "1" | "true" => Some(true),
                "0" | "false" => Some(false),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_else(|| match action {
            Some("recommened.calling") | Some("recommended.calling") => true,
            Some("recommened.receivecall") | Some("recommended.receivecall") => false,
            _ => is_outgoing,
        });

    let colon_secs = parse_colon_duration_secs(content);
    let dur_secs = param_u64(&["duration", "dur"]).or(colon_secs);
    let action_missed = action.is_some_and(|a| a.contains("misscall"));
    let reason_code = param_u64(&["reason"]);

    let is_missed = action_missed
        || matches!(dur_secs, Some(0))
        || (dur_secs.is_none() && content.trim().is_empty());

    let icon = if is_video { "📹" } else { "📞" };
    let kind_lbl = if is_video {
        "Cuộc gọi video"
    } else {
        "Cuộc gọi thoại"
    };
    let dir_lbl = if is_caller { "đi" } else { "đến" };

    let text = if is_missed {
        let reason_str = match reason_code {
            Some(1) => "Người nhận đang bận",
            Some(2) => {
                if is_caller {
                    "Người nhận không nghe máy"
                } else {
                    "Bạn bị nhỡ"
                }
            }
            Some(3) => {
                if is_caller {
                    "Người nhận từ chối"
                } else {
                    "Bạn đã từ chối"
                }
            }
            Some(4 | 5) => {
                if is_caller {
                    "Bạn đã hủy"
                } else {
                    "Bạn bị nhỡ"
                }
            }
            _ => {
                if is_caller {
                    "Bạn đã hủy"
                } else {
                    "Bạn bị nhỡ"
                }
            }
        };
        format!("{icon} {kind_lbl} {dir_lbl} (0s) — {reason_str}")
    } else if let Some(secs) = dur_secs {
        format!("{icon} {kind_lbl} {dir_lbl} ({secs}s)")
    } else {
        format!("{icon} {kind_lbl} {dir_lbl}")
    };

    (text, is_video, dur_secs)
}

