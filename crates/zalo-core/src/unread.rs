//! Unread state follows server read cursors, never the size of a history batch.
use crate::chat::Thread;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadState {
    /// None means that no authoritative read point has been received.
    pub last_seen_id: Option<String>,
    #[serde(default)]
    pub unread_ids: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub mention_ids: BTreeSet<String>,
    #[serde(default)]
    pub muted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted_until: Option<i64>,
    #[serde(default)]
    pub marked_unread: bool,
    /// Network metadata copies may update state; ordinary history copies may not.
    #[serde(skip)]
    pub fresh: bool,
    #[serde(skip)]
    pub settings_fresh: bool,
}

fn numeric_id(id: &str) -> Option<&str> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let id = id.trim_start_matches('0');
    Some(if id.is_empty() { "0" } else { id })
}

pub fn compare_ids(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let (a, b) = (numeric_id(a)?, numeric_id(b)?);
    Some(a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
}

impl UnreadState {
    pub fn count(&self) -> usize {
        self.unread_ids.len()
    }

    /// Returns whether this thread is muted at `now_unix` seconds.
    pub fn is_muted_at(&self, now_unix: i64) -> bool {
        self.muted && self.muted_until.is_none_or(|until| until > now_unix)
    }
    pub fn merge_metadata(&mut self, incoming: &Self) -> bool {
        let before = self.clone();
        if incoming.fresh {
            if let Some(point) = &incoming.last_seen_id {
                self.advance_seen(point);
            }
            if let Some(point) = self.last_seen_id.as_deref() {
                for id in &incoming.unread_ids {
                    if compare_ids(id, point).is_some_and(|order| order.is_gt()) {
                        self.unread_ids.insert(id.clone());
                    }
                }
            }
            if incoming.settings_fresh {
                self.muted = incoming.muted;
                self.muted_until = incoming.muted_until;
                self.marked_unread = incoming.marked_unread;
            }
            self.fresh = true;
        } else if self.last_seen_id.is_none() && incoming.last_seen_id.is_some() {
            *self = incoming.clone();
        }
        if let Some(point) = self.last_seen_id.as_deref() {
            for id in &incoming.mention_ids {
                if self.unread_ids.contains(id)
                    && compare_ids(id, point).is_some_and(|order| order.is_gt())
                {
                    self.mention_ids.insert(id.clone());
                }
            }
        }
        *self != before
    }
    pub fn advance_seen(&mut self, point: &str) {
        if numeric_id(point).is_none() {
            return;
        }
        if self
            .last_seen_id
            .as_ref()
            .is_none_or(|old| compare_ids(point, old).is_some_and(|v| !v.is_lt()))
        {
            self.last_seen_id = Some(point.into());
            self.unread_ids
                .retain(|id| compare_ids(id, point).is_some_and(|v| v.is_gt()));
            self.mention_ids
                .retain(|id| compare_ids(id, point).is_some_and(|order| order.is_gt()));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MuteKeyKind {
    Group,
    User,
    Bare,
}

fn classify_mute_key(raw: &str) -> (MuteKeyKind, &str) {
    let s = raw.trim();
    if let Some(rest) = s
        .strip_prefix("group_")
        .or_else(|| s.strip_prefix("group/"))
    {
        let rest = rest.trim();
        let trimmed = rest.trim_start_matches(['g', 'G']);
        if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return (MuteKeyKind::Group, trimmed);
        }
        return (MuteKeyKind::Group, rest);
    }
    if s.starts_with(['g', 'G']) {
        let rest = s.trim_start_matches(['g', 'G']);
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return (MuteKeyKind::Group, rest);
        }
    }
    if s.starts_with(['u', 'U']) {
        let rest = s.trim_start_matches(['u', 'U']);
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return (MuteKeyKind::User, rest);
        }
    }
    (MuteKeyKind::Bare, s)
}

fn payload_error_code(value: &Value) -> Option<i64> {
    value
        .get("error_code")
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()))
        .filter(|c| *c != 0)
}

fn unwrap_mute_payload<'a>(data: &'a Value, decoded: &'a mut Option<Value>) -> Option<&'a Value> {
    if payload_error_code(data).is_some() {
        return None;
    }
    let raw = data.get("data").unwrap_or(data);
    if let Some(text) = raw.as_str() {
        let Ok(parsed) = serde_json::from_str::<Value>(text) else {
            return None;
        };
        if payload_error_code(&parsed).is_some() {
            return None;
        }
        *decoded = Some(parsed);
        if let Some(ref d) = *decoded {
            let inner = if d.get("chatEntries").is_none() && d.get("groupChatEntries").is_none() {
                d.get("data").unwrap_or(d)
            } else {
                d
            };
            if payload_error_code(inner).is_some() {
                return None;
            }
            return Some(inner);
        }
    }
    if payload_error_code(raw).is_some() {
        return None;
    }
    let inner = if raw.get("chatEntries").is_none() && raw.get("groupChatEntries").is_none() {
        raw.get("data").unwrap_or(raw)
    } else {
        raw
    };
    if payload_error_code(inner).is_some() {
        return None;
    }
    Some(inner)
}

fn extract_mute_entry_arrays(payload: &Value) -> Option<(&[Value], &[Value])> {
    let peers_val = payload.get("chatEntries");
    let groups_val = payload.get("groupChatEntries");
    let peers = peers_val.and_then(Value::as_array);
    let groups = groups_val.and_then(Value::as_array);
    let both_explicit_null =
        peers_val.is_some_and(Value::is_null) && groups_val.is_some_and(Value::is_null);
    if peers.is_none() && groups.is_none() && !both_explicit_null {
        return None;
    }
    Some((
        peers.map(Vec::as_slice).unwrap_or(&[]),
        groups.map(Vec::as_slice).unwrap_or(&[]),
    ))
}

fn json_i64(value: &Value, key: &str) -> Option<i64> {
    value
        .get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()))
}

fn entry_thread_id(entry: &Value) -> Option<String> {
    for key in ["id", "toId", "toid", "grid", "groupId"] {
        if let Some(v) = entry.get(key) {
            let s = v
                .as_str()
                .map(str::to_owned)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
                .or_else(|| v.as_i64().filter(|&n| n > 0).map(|n| n.to_string()));
            if let Some(val) = s {
                let (_, clean) = classify_mute_key(&val);
                if !clean.is_empty() && clean != "0" {
                    return Some(clean.to_string());
                }
            }
        }
    }
    None
}

fn normalize_unix_sec(ts: i64) -> i64 {
    if ts > 100_000_000_000 {
        ts / 1000
    } else {
        ts
    }
}

struct ParsedMuteEntry {
    clean_id: String,
    muted: bool,
    until: Option<i64>,
}

fn parse_mute_entry(entry: &Value, now_unix: i64) -> Option<ParsedMuteEntry> {
    let clean_id = entry_thread_id(entry)?;
    let mode = json_i64(entry, "muteMode");
    if mode.is_some_and(|m| m != 0 && m != 1) {
        return None;
    }
    let duration = json_i64(entry, "duration");
    let start = json_i64(entry, "startTime")
        .or_else(|| json_i64(entry, "systemTime"))
        .map(normalize_unix_sec);
    let is_muted_mode = match mode {
        Some(m) => m == 1 && duration != Some(0),
        None => duration.unwrap_or(-1) != 0,
    };
    let until = if is_muted_mode {
        let dur = duration.unwrap_or(-1);
        if dur >= 0 {
            Some(start.unwrap_or(now_unix).saturating_add(dur))
        } else {
            None
        }
    } else {
        None
    };
    Some(ParsedMuteEntry {
        clean_id,
        muted: is_muted_mode,
        until,
    })
}

/// Complete read-only mute snapshots use mode 1 and duration -1 for indefinite mute.
pub fn merge_mute_metadata(threads: &mut [Thread], data: &Value) {
    merge_mute_metadata_at(threads, data, crate::login::unix_now() as i64);
}

/// Deterministic `merge_mute_metadata` at an explicit `now_unix` timestamp.
pub fn merge_mute_metadata_at(threads: &mut [Thread], data: &Value, now_unix: i64) {
    let mut decoded = None;
    let Some(payload) = unwrap_mute_payload(data, &mut decoded) else {
        return;
    };
    let Some((peers, groups)) = extract_mute_entry_arrays(payload) else {
        return;
    };
    for thread in threads {
        let entries = if thread.is_group { groups } else { peers };
        let (_, clean_tid) = classify_mute_key(&thread.id);
        let parsed = entries
            .iter()
            .filter_map(|e| parse_mute_entry(e, now_unix))
            .find(|p| p.clean_id == clean_tid);
        if let Some(p) = parsed {
            thread.unread.muted = p.muted;
            thread.unread.muted_until = p.until;
        } else {
            let has_unknown_mode_match = entries.iter().any(|e| {
                entry_thread_id(e).is_some_and(|cid| cid == clean_tid)
                    && json_i64(e, "muteMode").is_some_and(|m| m != 0 && m != 1)
            });
            if has_unknown_mode_match {
                continue;
            }
            thread.unread.muted = false;
            thread.unread.muted_until = None;
        }
        thread.unread.settings_fresh = true;
        thread.unread.fresh = true;
        thread.presentation.muted = thread.unread.is_muted_at(now_unix);
    }
}

/// Complete read-only manual-mark snapshot. No conversations are created by this adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualUnreadMark {
    pub thread_id: String,
    pub client_message_id: String,
    pub from_uid: String,
}

/// Unknown is distinct from a verified empty/nonmatching raw mentions array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionDetection {
    Mention,
    NoMention,
    Unknown,
}

/// Verified original desktop MENTION_ALL_ID, not a display-name/text heuristic.
pub const MENTION_ALL_ID: &str = "-1";

