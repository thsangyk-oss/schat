//! Social Feed (Nhật ký) & Social Profile module for Zalo PC / Android
//! -------------------------------------------------------------------
//! Cung cấp cấu trúc dữ liệu và các API tương tác mạng xã hội thời gian thực:
//! - Lấy hồ sơ chi tiết bạn bè & chính mình (Ảnh bìa Cover HD, Avatar, Ngày sinh, Bio, lastActionTime)
//! - Lấy kho ảnh Nhật ký cá nhân (CDN zpsocial) & hợp nhất media chia sẻ thực tế
//! - Đóng gói binary RequestPacket chuẩn bytecode Zalo (`pw0.e`: cmd=1230/subcmd=6, `mw0.c`: cmd=2030/subcmd=0, `o41.g`: cmd=1234/2045)
//! - Nạp và hợp nhất bài viết Nhật ký thực tế + trạng thái like/comment thời gian thực từ SQLite (`timeline_feed_1`, `user_feed`, `table_feed_real_time_like_comment`)

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SocialUserProfile {
    pub uid: String,
    pub username: String,
    pub display_name: String,
    pub zalo_name: String,
    pub avatar_url: String,
    pub cover_url: String,
    pub gender: i32,
    pub sdob: String,
    pub status: String,
    pub is_friend: bool,
    pub last_action_time: Option<u64>,
}

fn parse_u64_any(val: Option<&Value>) -> Option<u64> {
    let v = val?;
    v.as_u64()
        .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

pub fn normalize_social_media_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.ends_with(".jxl") && trimmed.len() > 4 {
        format!("{}.jpg", &trimmed[..trimmed.len() - 4])
    } else {
        trimmed.to_string()
    }
}

/// Normalize a Zalo UID by trimming whitespace and stripping any `_<version>` suffix.
pub(crate) fn clean_feed_uid(raw: &str) -> String {
    raw.split('_').next().unwrap_or(raw).trim().to_string()
}

/// Return `true` when `name` is empty, a raw numeric UIN placeholder, or matches `uid`.
pub(crate) fn is_placeholder_author_name(name: &str, uid: &str) -> bool {
    let t = name.trim();
    if t.is_empty() {
        return true;
    }
    let clean_uid = clean_feed_uid(uid);
    if !clean_uid.is_empty() && (t == clean_uid || clean_feed_uid(t) == clean_uid) {
        return true;
    }
    if t.len() >= 6 && t.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    crate::chat::is_placeholder_thread_name(t, &clean_uid)
}

fn extract_json_id(val: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        let Some(v) = val.get(*k) else {
            continue;
        };
        let candidate = match v {
            Value::String(s) => s.trim().to_string(),
            Value::Number(n) => {
                if let Some(u) = n.as_u64() {
                    u.to_string()
                } else if let Some(i) = n.as_i64() {
                    i.to_string()
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        };
        if !candidate.is_empty() && candidate != "0" && candidate != "-1" {
            return Some(candidate);
        }
    }
    None
}

fn extract_json_text(val: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = val.get(*k).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn pick_best_display_name(val: &Value, keys: &[&str], uid: &str) -> String {
    let mut first_non_empty: Option<String> = None;
    for k in keys {
        let Some(s) = val.get(*k).and_then(Value::as_str) else {
            continue;
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            continue;
        }
        if first_non_empty.is_none() {
            first_non_empty = Some(trimmed.to_string());
        }
        if !is_placeholder_author_name(trimmed, uid) {
            return trimmed.to_string();
        }
    }
    first_non_empty.unwrap_or_else(|| uid.to_string())
}

fn unwrap_data_value<'a>(dec: &'a Value, scratch: &'a mut Option<Value>) -> &'a Value {
    match dec.get("data") {
        Some(Value::String(s)) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(s.trim()) {
                *scratch = Some(parsed);
                scratch.as_ref().unwrap_or(dec)
            } else {
                dec
            }
        }
        Some(v) => v,
        None => dec,
    }
}

fn merge_profile_into(dst: &mut SocialUserProfile, src: SocialUserProfile) {
    if is_placeholder_author_name(&dst.display_name, &dst.uid)
        && !is_placeholder_author_name(&src.display_name, &src.uid)
    {
        dst.display_name = src.display_name;
    }
    if is_placeholder_author_name(&dst.zalo_name, &dst.uid)
        && !is_placeholder_author_name(&src.zalo_name, &src.uid)
    {
        dst.zalo_name = src.zalo_name;
    }
    if dst.username.is_empty() && !src.username.is_empty() {
        dst.username = src.username;
    }
    if (dst.avatar_url.trim().is_empty() || dst.avatar_url.ends_with("/default"))
        && !src.avatar_url.trim().is_empty()
        && !src.avatar_url.ends_with("/default")
    {
        dst.avatar_url = src.avatar_url;
    }
    if (dst.cover_url.trim().is_empty() || dst.cover_url.ends_with("/default"))
        && !src.cover_url.trim().is_empty()
        && !src.cover_url.ends_with("/default")
    {
        dst.cover_url = src.cover_url;
    }
    if dst.sdob.is_empty() && !src.sdob.is_empty() {
        dst.sdob = src.sdob;
    }
    if dst.status.is_empty() && !src.status.is_empty() {
        dst.status = src.status;
    }
    if dst.last_action_time.is_none() {
        dst.last_action_time = src.last_action_time;
    }
}

impl SocialUserProfile {
    pub fn from_json(uid: &str, val: &Value) -> Option<Self> {
        let obj = val.as_object()?;
        let fallback_uid = clean_feed_uid(uid);
        let resolved_uid = extract_json_id(
            val,
            &["userId", "uid", "id", "ownerId", "owner_id", "creatorId"],
        )
        .map(|s| clean_feed_uid(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_uid);
        let display_name = pick_best_display_name(
            val,
            &[
                "displayName",
                "dpn",
                "zaloName",
                "display_name",
                "name",
                "alias",
                "username",
            ],
            &resolved_uid,
        );
        let zalo_name = pick_best_display_name(
            val,
            &["zaloName", "displayName", "dpn", "name", "username"],
            &resolved_uid,
        );
        let zalo_name = if is_placeholder_author_name(&zalo_name, &resolved_uid)
            && !is_placeholder_author_name(&display_name, &resolved_uid)
        {
            display_name.clone()
        } else {
            zalo_name
        };
        let username = extract_json_text(val, &["username"]).unwrap_or_default();
        let avatar_url = extract_json_text(
            val,
            &["avatar", "avt", "avatarUrl", "fullAvt", "profile_avatar"],
        )
        .map(|u| normalize_social_media_url(&u))
        .unwrap_or_default();
        let cover_url = obj
            .get("cover")
            .or_else(|| obj.get("bgavatar"))
            .or_else(|| obj.get("coverUrl"))
            .and_then(Value::as_str)
            .or_else(|| {
                obj.get("cover")
                    .and_then(|c| c.get("coverUrl").or_else(|| c.get("url")))
                    .and_then(Value::as_str)
            })
            .map(normalize_social_media_url)
            .unwrap_or_default();
        let gender = obj.get("gender").and_then(Value::as_i64).unwrap_or(0) as i32;
        let sdob = obj
            .get("sdob")
            .or_else(|| obj.get("dob"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let status = obj
            .get("status")
            .or_else(|| obj.get("statusMsg"))
            .or_else(|| obj.get("bio"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let is_friend = obj
            .get("isFr")
            .and_then(Value::as_i64)
            .map(|v| v == 1)
            .unwrap_or(true);
        let last_action_time = parse_u64_any(obj.get("lastActionTime"))
            .or_else(|| parse_u64_any(obj.get("lastUpdateTime")))
            .or_else(|| parse_u64_any(obj.get("lastUpdate")));

        Some(Self {
            uid: resolved_uid,
            username,
            display_name,
            zalo_name,
            avatar_url,
            cover_url,
            gender,
            sdob,
            status,
            is_friend,
            last_action_time,
        })
    }
}

/// Parse `/api/social/friend/getprofiles` JSON payloads across `data.<uid>`, `changed_profiles`, and flat maps.
pub(crate) fn parse_friend_social_profile_response(
    target_uid: &str,
    dec: &Value,
) -> Option<SocialUserProfile> {
    let mut scratch = None;
    let data = unwrap_data_value(dec, &mut scratch);
    let clean = clean_feed_uid(target_uid);
    let versioned = format!("{clean}_0");
    let prof_obj = data
        .get(target_uid)
        .or_else(|| data.get(&clean))
        .or_else(|| data.get(&versioned))
        .or_else(|| {
            data.get("changed_profiles").and_then(|m| {
                m.get(target_uid)
                    .or_else(|| m.get(&clean))
                    .or_else(|| m.get(&versioned))
            })
        })
        .or_else(|| {
            data.get("unchanged_profiles").and_then(|m| {
                m.get(target_uid)
                    .or_else(|| m.get(&clean))
                    .or_else(|| m.get(&versioned))
            })
        })
        .or_else(|| {
            data.get("profiles").and_then(|m| {
                m.get(target_uid)
                    .or_else(|| m.get(&clean))
                    .or_else(|| m.get(&versioned))
            })
        })
        .unwrap_or(data);
    SocialUserProfile::from_json(&clean, prof_obj)
}

/// Parse `/api/social/friend/getprofiles/v2` across `changed_profiles`, `unchanged_profiles`, and `profiles`.
pub(crate) fn parse_social_profiles_batch_response(dec: &Value) -> Vec<SocialUserProfile> {
    let mut scratch = None;
    let data = unwrap_data_value(dec, &mut scratch);
    let root = data.get("data").filter(|v| v.is_object()).unwrap_or(data);

    let mut maps: Vec<&serde_json::Map<String, Value>> = Vec::new();
    for key in ["changed_profiles", "unchanged_profiles", "profiles"] {
        if let Some(m) = root.get(key).and_then(Value::as_object) {
            maps.push(m);
        }
    }
    if maps.is_empty() {
        if let Some(m) = root.as_object() {
            maps.push(m);
        }
    }

    let mut all_profiles: Vec<SocialUserProfile> = Vec::new();
    let mut idx_by_uid: HashMap<String, usize> = HashMap::new();
    for map in maps {
        for (raw_uid, pval) in map {
            let clean_uid = clean_feed_uid(raw_uid);
            if clean_uid.is_empty() || clean_uid == "0" {
                continue;
            }
            if let Some(p) = SocialUserProfile::from_json(&clean_uid, pval) {
                if p.uid.is_empty() || p.uid == "0" {
                    continue;
                }
                if let Some(&existing_idx) = idx_by_uid.get(&p.uid) {
                    merge_profile_into(&mut all_profiles[existing_idx], p);
                } else {
                    idx_by_uid.insert(p.uid.clone(), all_profiles.len());
                    all_profiles.push(p);
                }
            }
        }
    }
    all_profiles
}

/// Đóng gói binary `RequestPacket` chuẩn giao thức Zalo Social Feed (reverse từ `pw0.e`, `mw0.c`, `o41.g`, `nu0.v`)
pub mod packet {

}

/// Mở rộng các phương thức mạng xã hội cho Session
impl crate::session::Session {

    /// Lấy hồ sơ chi tiết bạn bè (Ảnh bìa Cover HD, Avatar, Ngày sinh, Giới tính, Bio)
    pub async fn get_friend_social_profile(&self, target_uid: &str) -> Result<SocialUserProfile> {
        let clean_target = clean_feed_uid(target_uid);
        let body = json!({
            "avatar_size": 240,
            "friend_ids": [&clean_target],
            "imei": self.imei,
        });

        let enc = self.encoded_params(&body)?;
        let url = format!(
            "{}/api/social/friend/getprofiles?{}&params={enc}&os=8",
            self.domains.profile,
            self.common_params()
        );

        let resp = self.get(&url).await?;
        let dec = self.maybe_decrypt(resp, self.session_key_bytes()).await;

        if dec.get("error_code").and_then(Value::as_i64) == Some(0) {
            if let Some(p) = parse_friend_social_profile_response(&clean_target, &dec) {
                return Ok(p);
            }
        }

        // Fallback sang batch v2 cho 1 UID nếu endpoint v1 trả lỗi
        if let Ok(mut list) = self
            .get_friend_social_profiles_batch(&[clean_target.clone()])
            .await
        {
            if let Some(p) = list.pop() {
                return Ok(p);
            }
        }

        Err(anyhow!(
            "Server returned error or missing data for uid {target_uid}: {dec}"
        ))
    }

    /// Lấy hàng loạt hồ sơ mạng xã hội của nhiều bạn bè (`POST /api/social/friend/getprofiles/v2`)
    pub async fn get_friend_social_profiles_batch(
        &self,
        target_uids: &[String],
    ) -> Result<Vec<SocialUserProfile>> {
        if target_uids.is_empty() {
            return Ok(Vec::new());
        }
        let mut all_profiles: Vec<SocialUserProfile> = Vec::new();
        let mut idx_by_uid: HashMap<String, usize> = HashMap::new();

        for chunk in target_uids.chunks(40) {
            let pversion_map: Vec<String> = chunk
                .iter()
                .map(|u| clean_feed_uid(u))
                .filter(|u| !u.is_empty() && u != "0")
                .map(|u| format!("{u}_0"))
                .collect();
            if pversion_map.is_empty() {
                continue;
            }
            let body = json!({
                "phonebook_version": 0,
                "friend_pversion_map": pversion_map,
                "avatar_size": 240,
                "language": "vi",
                "show_online_status": 1,
                "imei": self.imei,
            });
            let enc = self.encoded_params(&body)?;
            let url = format!(
                "{}/api/social/friend/getprofiles/v2?{}",
                self.domains.profile,
                self.common_params()
            );
            let form = format!("params={enc}");
            let resp = self.post_form(&url, form).await?;
            let dec = self.maybe_decrypt(resp, self.session_key_bytes()).await;

            for p in parse_social_profiles_batch_response(&dec) {
                if let Some(&existing_idx) = idx_by_uid.get(&p.uid) {
                    merge_profile_into(&mut all_profiles[existing_idx], p);
                } else {
                    idx_by_uid.insert(p.uid.clone(), all_profiles.len());
                    all_profiles.push(p);
                }
            }
        }

        Ok(all_profiles)
    }

}

