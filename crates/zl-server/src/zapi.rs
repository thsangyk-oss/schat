//! Zalo calls that zalo-core does not wrap: group administration, invite links, group details,
//! group messages with mentions. Endpoints and parameters follow the official web client (the
//! same ones the open-source `zca-js` uses). Every call is AES-param encrypted with the session
//! key, like the rest of zalo-core.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use zalo_core::chat;
use zalo_core::session::{Session, SessionError};
use zl_proto::{GroupDetail, GroupSettings, Member, MemberRole, Mention};

/// Members whose names/avatars are resolved for the group screen (big groups are capped).
const MAX_MEMBERS: usize = 400;

enum Method {
    Get,
    Post,
}

/// Call `{group service}{path}` and return the decrypted `data` node.
async fn group_call(s: &Session, method: Method, path: &str, body: Value) -> Result<Value> {
    service_call(s, &s.domains.group, method, path, body).await
}

/// Zalo's nickname service (not in zalo-core's domain list).
const ALIAS_SERVICE: &str = "https://tt-alias-wpa.chat.zalo.me";

/// Nicknames the user gave contacts (`alias/list`, paged): uid → nickname.
pub async fn alias_list(s: &Session) -> Result<std::collections::HashMap<String, String>> {
    let mut out = std::collections::HashMap::new();
    for page in 1..=20 {
        let v = service_call(s, ALIAS_SERVICE, Method::Get, "/api/alias/list", json!({ "page": page, "count": 100, "imei": s.imei })).await?;
        let items = v.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
        for it in &items {
            let uid = it.get("userId").and_then(|x| x.as_str().map(str::to_owned).or_else(|| x.as_i64().map(|n| n.to_string()))).unwrap_or_default();
            let alias = it.get("alias").and_then(Value::as_str).unwrap_or_default().trim().to_string();
            if !uid.is_empty() && !alias.is_empty() {
                out.insert(uid, alias);
            }
        }
        if items.len() < 100 {
            break;
        }
    }
    Ok(out)
}

/// The raw friend list (`social/friend/getfriends`): each entry has `userId`, `displayName`
/// (what this account sees, i.e. the nickname when one is set) and `zaloName` (their own name).
pub async fn friends_raw(s: &Session) -> Result<Vec<Value>> {
    anyhow::ensure!(s.login.is_some(), "chưa đăng nhập");
    let body = json!({ "incInvalid": 1, "page": 1, "count": 20000, "avatar_size": 160, "actiontime": 0, "imei": s.imei });
    let params = s.encoded_params(&body)?;
    // Same host failover as zalo-core's own friend list.
    let raw = s.get_endpoint("friend", &format!("/api/social/friend/getfriends?{}&params={params}", s.common_params())).await?;
    let v = unwrap_envelope(s.maybe_decrypt(raw, s.session_key_bytes()).await)?;
    Ok(match v {
        Value::Array(a) => a,
        Value::Object(ref o) if o.contains_key("friends") => o["friends"].as_array().cloned().unwrap_or_default(),
        _ => Vec::new(),
    })
}

/// Call `{base}{path}` on one of Zalo's services and return the decrypted `data` node.
async fn service_call(s: &Session, service: &str, method: Method, path: &str, body: Value) -> Result<Value> {
    anyhow::ensure!(s.login.is_some(), "chưa đăng nhập");
    let params = s.encoded_params(&body)?;
    let base = format!("{service}{path}?{}", s.common_params());
    let resp = match method {
        Method::Get => s.get(&format!("{base}&params={params}")).await?,
        Method::Post => s.post_form(&base, format!("params={params}")).await?,
    };
    let resp = s.maybe_decrypt(resp, s.session_key_bytes()).await;
    unwrap_envelope(resp)
}

/// `{error_code, error_message, data}` (possibly with `data` as a JSON string, possibly nested
/// once more) → `data`, or a [`SessionError`] carrying Zalo's code.
fn unwrap_envelope(mut v: Value) -> Result<Value> {
    for _ in 0..3 {
        if let Some(code) = v.get("error_code").and_then(Value::as_i64) {
            if code != 0 {
                let msg = v.get("error_message").and_then(Value::as_str).unwrap_or("lỗi Zalo").to_string();
                return Err(SessionError::new(code, msg).into());
            }
        }
        let Some(data) = v.get("data").cloned() else { return Ok(v) };
        let data = match data {
            Value::String(s) => serde_json::from_str(s.trim()).unwrap_or(Value::String(s)),
            other => other,
        };
        if data.get("error_code").is_some() {
            v = data;
            continue;
        }
        return Ok(data);
    }
    Ok(v)
}

fn clean_grid(id: &str) -> &str {
    id.trim().trim_start_matches("group_").trim_start_matches('g').trim_start_matches('G')
}

fn str_of(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_i64).unwrap_or(0) != 0
}

fn avatar_of(v: &Value) -> Option<String> {
    ["fullAvt", "avatar", "avt", "avatar_25"]
        .iter()
        .filter_map(|k| v.get(*k).and_then(Value::as_str))
        .find(|u| u.starts_with("http") && !u.ends_with("/default"))
        .map(str::to_string)
}

// -- group details ------------------------------------------------------------------------------

/// Raw `getmg-v2` info object of one group.
pub async fn group_raw(s: &Session, group: &str) -> Result<Value> {
    let id = clean_grid(group).to_string();
    let (map, _) = chat::fetch_group_profiles(s, std::slice::from_ref(&id)).await?;
    map.get(&id).cloned().context("Zalo không trả thông tin nhóm (có thể bạn không còn trong nhóm)")
}

pub async fn group_detail(s: &Session, group: &str) -> Result<GroupDetail> {
    let info = group_raw(s, group).await?;
    let me = s.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
    let creator = str_of(info.get("creatorId")).unwrap_or_default();
    let admins: Vec<String> =
        info.get("adminIds").and_then(Value::as_array).into_iter().flatten().filter_map(|a| str_of(Some(a))).collect();
    let mut uids: Vec<String> = Vec::new();
    for item in info.get("memVerList").and_then(Value::as_array).into_iter().flatten() {
        if let Some(s) = item.as_str() {
            let uid = s.split('_').next().unwrap_or("").trim().to_string();
            if !uid.is_empty() && !uids.contains(&uid) {
                uids.push(uid);
            }
        }
    }
    // Owner and admins first, then everyone else.
    let rank = |u: &str| if u == creator { 0 } else if admins.iter().any(|a| a == u) { 1 } else { 2 };
    uids.sort_by_key(|u| rank(u));
    uids.truncate(MAX_MEMBERS);

    let mut profiles = serde_json::Map::new();
    for chunk in uids.chunks(50) {
        if let Ok(p) = chat::get_mini_profiles(s, chunk).await {
            profiles.extend(p);
        }
    }
    let role_of = |u: &str| match rank(u) {
        0 => MemberRole::Owner,
        1 => MemberRole::Admin,
        _ => MemberRole::Member,
    };
    let members = uids
        .iter()
        .map(|uid| {
            let p = profiles.get(uid);
            let name = p
                .and_then(|p| ["displayName", "zaloName", "name"].iter().find_map(|k| str_of(p.get(*k))))
                .unwrap_or_else(|| if *uid == me { "Bạn".into() } else { format!("Thành viên {}", &uid[uid.len().saturating_sub(4)..]) });
            Member { uid: uid.clone(), name, avatar: p.and_then(avatar_of), role: role_of(uid) }
        })
        .collect();
    let st = info.get("setting").cloned().unwrap_or(Value::Null);
    let settings = GroupSettings {
        block_name: flag(&st, "blockName"),
        sign_admin_msg: flag(&st, "signAdminMsg"),
        set_topic_only: flag(&st, "setTopicOnly"),
        enable_msg_history: flag(&st, "enableMsgHistory"),
        join_appr: flag(&st, "joinAppr"),
        lock_create_post: flag(&st, "lockCreatePost"),
        lock_create_poll: flag(&st, "lockCreatePoll"),
        lock_send_msg: flag(&st, "lockSendMsg"),
        lock_view_member: flag(&st, "lockViewMember"),
    };
    let link = group_link(s, group).await.ok().flatten();
    Ok(GroupDetail {
        id: clean_grid(group).to_string(),
        name: str_of(info.get("name")).unwrap_or_default(),
        description: str_of(info.get("desc")).unwrap_or_default(),
        avatar: avatar_of(&info),
        total_members: info.get("totalMember").and_then(Value::as_u64).unwrap_or(uids.len() as u64) as u32,
        members,
        my_role: role_of(&me),
        settings,
        link,
    })
}

// -- administration -----------------------------------------------------------------------------

/// Returns the new group's id.
pub async fn create_group(s: &Session, name: &str, members: &[String]) -> Result<String> {
    anyhow::ensure!(!members.is_empty(), "cần chọn ít nhất một thành viên");
    let body = json!({
        "clientId": zl_now_ms(),
        "gname": name,
        "gdesc": "",
        "members": members,
        "membersTypes": members.iter().map(|_| -1).collect::<Vec<_>>(),
        "nameChanged": if name.trim().is_empty() { 0 } else { 1 },
        "createLink": 1,
        "clientLang": "vi",
        "imei": s.imei,
        "zsource": 601,
    });
    let data = group_call(s, Method::Get, "/api/group/create/v2", body).await?;
    str_of(data.get("groupId")).context("Zalo không trả mã nhóm mới")
}

pub async fn add_members(s: &Session, group: &str, users: &[String]) -> Result<Value> {
    let body = json!({
        "grid": clean_grid(group),
        "members": users,
        "memberTypes": users.iter().map(|_| -1).collect::<Vec<_>>(),
        "imei": s.imei,
        "clientLang": "vi",
    });
    group_call(s, Method::Get, "/api/group/invite/v2", body).await
}

pub async fn remove_members(s: &Session, group: &str, users: &[String]) -> Result<Value> {
    let body = json!({ "grid": clean_grid(group), "members": users, "imei": s.imei });
    group_call(s, Method::Get, "/api/group/kickout", body).await
}

pub async fn set_admins(s: &Session, group: &str, users: &[String], admin: bool) -> Result<Value> {
    let body = json!({ "grid": clean_grid(group), "members": users, "imei": s.imei });
    let path = if admin { "/api/group/admins/add" } else { "/api/group/admins/remove" };
    group_call(s, Method::Get, path, body).await
}

pub async fn transfer_owner(s: &Session, group: &str, user: &str) -> Result<Value> {
    let body = json!({ "grid": clean_grid(group), "newAdminId": user, "imei": s.imei, "language": "vi" });
    group_call(s, Method::Get, "/api/group/change-owner", body).await
}

pub async fn rename_group(s: &Session, group: &str, name: &str) -> Result<Value> {
    let body = json!({ "grid": clean_grid(group), "gname": name, "imei": s.imei });
    group_call(s, Method::Post, "/api/group/updateinfo", body).await
}

pub async fn disband_group(s: &Session, group: &str) -> Result<Value> {
    let body = json!({ "grid": clean_grid(group), "imei": s.imei });
    group_call(s, Method::Post, "/api/group/disperse", body).await
}

pub async fn update_settings(s: &Session, group: &str, st: &zl_proto::GroupSettings) -> Result<Value> {
    let b = |v: bool| i32::from(v);
    let body = json!({
        "blockName": b(st.block_name),
        "signAdminMsg": b(st.sign_admin_msg),
        "setTopicOnly": b(st.set_topic_only),
        "enableMsgHistory": b(st.enable_msg_history),
        "joinAppr": b(st.join_appr),
        "lockCreatePost": b(st.lock_create_post),
        "lockCreatePoll": b(st.lock_create_poll),
        "lockSendMsg": b(st.lock_send_msg),
        "lockViewMember": b(st.lock_view_member),
        "bannFeature": 0,
        "dirtyMedia": 0,
        "banDuration": 0,
        "blocked_members": [],
        "grid": clean_grid(group),
        "imei": s.imei,
    });
    group_call(s, Method::Get, "/api/group/setting/update", body).await
}

/// Current invite link, `None` when it is turned off.
// -- polls -------------------------------------------------------------------------------------

/// `poll/detail` → our model. Zalo: `{poll_id, creator, question, options: [{option_id,
/// content, votes, voted, voters}], closed, allow_multi_choices, allow_add_new_option,
/// is_anonymous, is_hide_vote_preview, expired_time, created_time, num_vote, group_id?}`.
pub fn parse_poll(v: &Value, me: &str) -> zl_proto::PollDetail {
    let num = |v: Option<&Value>| v.and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok())).unwrap_or(0);
    let text = |v: Option<&Value>| {
        v.and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_i64().map(|n| n.to_string()))).unwrap_or_default()
    };
    let flag = |k: &str| v.get(k).is_some_and(|x| x.as_bool().unwrap_or_else(|| x.as_i64().unwrap_or(0) != 0));
    let options: Vec<zl_proto::PollOption> = v
        .get("options")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|o| {
                    let voters: Vec<String> = o
                        .get("voters")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().map(|x| text(Some(x))).filter(|x| !x.is_empty()).collect())
                        .unwrap_or_default();
                    let voted = o.get("voted").is_some_and(|x| x.as_bool().unwrap_or_else(|| x.as_i64().unwrap_or(0) != 0));
                    zl_proto::PollOption {
                        option_id: num(o.get("option_id")),
                        content: text(o.get("content")),
                        votes: num(o.get("votes")).max(voters.len() as i64).clamp(0, u32::MAX as i64) as u32,
                        mine: voted || (!me.is_empty() && voters.iter().any(|x| x == me)),
                        voter_ids: voters,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    zl_proto::PollDetail {
        poll_id: num(v.get("poll_id")),
        group: text(v.get("group_id")),
        question: text(v.get("question")),
        creator: text(v.get("creator")),
        options,
        multi_choice: flag("allow_multi_choices"),
        allow_add_option: flag("allow_add_new_option"),
        anonymous: flag("is_anonymous"),
        hide_preview: flag("is_hide_vote_preview"),
        closed: flag("closed"),
        expires_at_ms: num(v.get("expired_time")),
        created_at_ms: num(v.get("created_time")),
        voters: num(v.get("num_vote")).clamp(0, u32::MAX as i64) as u32,
    }
}

pub async fn poll_detail(s: &Session, poll_id: i64) -> Result<Value> {
    group_call(s, Method::Post, "/api/poll/detail", json!({ "poll_id": poll_id, "imei": s.imei })).await
}

pub async fn poll_vote(s: &Session, poll_id: i64, option_ids: &[i64]) -> Result<Value> {
    group_call(s, Method::Post, "/api/poll/vote", json!({ "poll_id": poll_id, "option_ids": option_ids, "imei": s.imei })).await
}

pub async fn poll_add_options(s: &Session, poll_id: i64, options: &[String]) -> Result<Value> {
    let new: Vec<Value> = options.iter().map(|o| json!({ "voted": false, "content": o })).collect();
    group_call(
        s,
        Method::Post,
        "/api/poll/option/add",
        json!({ "poll_id": poll_id, "new_options": new, "voted_option_ids": [], "imei": s.imei }),
    )
    .await
}

pub async fn poll_end(s: &Session, poll_id: i64) -> Result<Value> {
    group_call(s, Method::Post, "/api/poll/end", json!({ "poll_id": poll_id, "imei": s.imei })).await
}

pub async fn poll_create(s: &Session, group: &str, p: &zl_proto::NewPoll) -> Result<Value> {
    let body = json!({
        "group_id": clean_grid(group),
        "question": p.question,
        "options": p.options,
        "expired_time": p.expires_at_ms,
        "pinAct": p.pin,
        "allow_multi_choices": p.multi_choice,
        "allow_add_new_option": p.allow_add_option,
        "is_hide_vote_preview": p.hide_preview,
        "is_anonymous": p.anonymous,
        "poll_type": 0,
        "src": 1,
        "imei": s.imei,
    });
    group_call(s, Method::Post, "/api/poll/create", body).await
}

pub async fn group_link(s: &Session, group: &str) -> Result<Option<String>> {
    let body = json!({ "grid": clean_grid(group), "imei": s.imei });
    let data = group_call(s, Method::Get, "/api/group/link/detail", body).await?;
    let enabled = data.get("enabled").and_then(Value::as_i64).unwrap_or(1) != 0;
    Ok(str_of(data.get("link")).filter(|_| enabled))
}

pub async fn set_group_link(s: &Session, group: &str, enabled: bool) -> Result<Option<String>> {
    let body = json!({ "grid": clean_grid(group), "imei": s.imei });
    if enabled {
        let data = group_call(s, Method::Get, "/api/group/link/new", body).await?;
        Ok(str_of(data.get("link")))
    } else {
        group_call(s, Method::Get, "/api/group/link/disable", body).await?;
        Ok(None)
    }
}

// -- messages -----------------------------------------------------------------------------------

/// Group text with @mentions (`/api/group/mention`). Mentions use UTF-16 offsets.
pub async fn send_group_mention(s: &Session, group: &str, text: &str, mentions: &[Mention]) -> Result<Value> {
    let info: Vec<Value> =
        mentions.iter().map(|m| json!({ "pos": m.pos, "uid": m.user, "len": m.len, "type": 0 })).collect();
    let body = json!({
        "message": text,
        "clientId": zl_now_ms(),
        "mentionInfo": serde_json::to_string(&info)?,
        "imei": s.imei,
        "ttl": 0,
        "visibility": 0,
        "grid": clean_grid(group),
    });
    let data = group_call(s, Method::Post, "/api/group/mention", body).await?;
    Ok(json!({ "data": data }))
}

fn zl_now_ms() -> i64 {
    crate::db::now_ms()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_poll_detail() {
        let v: Value = serde_json::from_str(r#"{"poll_id":1197197380,"creator":"11","question":"Lịch trực?","group_id":"3415",
            "options":[{"option_id":1,"content":"Thứ 2","votes":2,"voted":false,"voters":["11","22"]},
                       {"option_id":2,"content":"Thứ 3","votes":1,"voted":true,"voters":["99"]}],
            "closed":false,"allow_multi_choices":true,"allow_add_new_option":false,"is_anonymous":false,"num_vote":3,"expired_time":0}"#).unwrap();
        let p = parse_poll(&v, "22");
        assert_eq!(p.poll_id, 1197197380);
        assert_eq!(p.options.len(), 2);
        assert!(p.options[0].mine && p.options[1].mine);
        assert!(p.multi_choice && !p.closed);
        assert_eq!(p.voters, 3);
    }

    #[test]
    fn envelopes_unwrap_and_keep_codes() {
        let ok = json!({"error_code": 0, "data": "{\"error_code\":0,\"data\":{\"groupId\":\"42\"}}"});
        assert_eq!(unwrap_envelope(ok).unwrap(), json!({"groupId": "42"}));
        let err = json!({"error_code": 0, "data": {"error_code": 166, "error_message": "no"}});
        let e = unwrap_envelope(err).unwrap_err();
        assert_eq!(e.downcast_ref::<SessionError>().map(|s| s.code), Some(166));
    }

    #[test]
    fn group_ids_lose_prefixes() {
        assert_eq!(clean_grid("g123"), "123");
        assert_eq!(clean_grid("group_123"), "123");
        assert_eq!(clean_grid("123"), "123");
    }
}
