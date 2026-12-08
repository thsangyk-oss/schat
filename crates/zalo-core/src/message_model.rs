//! Lossless wire metadata and conservative message semantics.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Text,
    Photo,
    Video,
    Voice,
    Sticker,
    File,
    Link,
    Location,
    Contact,
    Gif,
    Recall,
    System,
    Action,
    WebContent,
    Delete,
    #[default]
    Unknown,
}
impl MessageKind {

    /// Numeric archive types require their own verified adapter, not wire guesses.
    pub fn from_wire_name(name: &str) -> Self {
        match name {
            "chat.text" | "webchat" | "text" => Self::Text,
            "chat.photo" | "photo" => Self::Photo,
            "chat.video" | "chat.video.msg" | "chat.video.live.msg" | "video" => Self::Video,
            "chat.voice" | "voice" => Self::Voice,
            "chat.sticker" | "sticker" => Self::Sticker,
            "chat.file" | "share.file" | "file" => Self::File,
            "chat.recommended" | "link" => Self::Link,
            "chat.location" | "chat.location.new" | "location" => Self::Location,
            "chat.contact" | "contact" => Self::Contact,
            "chat.gif" | "gif" => Self::Gif,
            "chat.undo" | "undo" => Self::Recall,
            "chat.system" | "system" => Self::System,
            "chat.list.action" => Self::Action,
            "chat.webcontent" | "chat.webcontent.v2" => Self::WebContent,
            "chat.delete" => Self::Delete,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireMessageRef {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    pub server_id: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    pub client_id: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    pub sender: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    pub destination: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    pub original_type: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    pub cmd: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    pub st: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    pub at: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    pub ts: Option<Value>,
    /// Original keys and values, including attachments, without synthesized defaults.
    pub fields: BTreeMap<String, Value>,
}
impl WireMessageRef {
    pub fn from_raw(raw: &Value) -> Self {
        let pick = |keys: &[&str]| keys.iter().find_map(|k| raw.get(*k).cloned());
        Self {
            server_id: pick(&["msgId", "globalMsgId", "lastMsgId", "id"]),
            client_id: pick(&["cliMsgId", "clientId", "client_message_id"]),
            sender: pick(&["uidFrom", "fromUid", "fromId", "senderId", "sender"]),
            destination: pick(&["idTo", "toId", "toUid", "grid", "groupId"]),
            original_type: pick(&["msgType", "messageType", "type"]),
            cmd: pick(&["cmd"]),
            st: pick(&["st"]),
            at: pick(&["at"]),
            ts: pick(&["ts"]),
            fields: raw
                .as_object()
                .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnreadPolicy {
    pub params_ext_present: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    pub count_unread: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_value"
    )]
    pub params_ext: Option<Value>,
}
impl UnreadPolicy {
    pub fn from_raw(raw: &Value) -> Self {
        Self {
            params_ext_present: raw.get("paramsExt").is_some(),
            count_unread: raw
                .get("paramsExt")
                .and_then(|p| p.get("countUnread"))
                .cloned(),
            params_ext: raw.get("paramsExt").cloned(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    #[default]
    Unknown,
    Pending,
    ServerAccepted,
    Delivered,
    Read,
    Failed,
    DeliveryUnknown,
}
impl DeliveryState {
    /// Acknowledged progress never regresses; uncertainty and errors do not imply delivery.
    pub fn merge(self, incoming: Self) -> Self {
        use DeliveryState::*;
        let rank = |s| match s {
            Unknown => 0,
            Pending => 1,
            DeliveryUnknown => 2,
            Failed => 3,
            ServerAccepted => 4,
            Delivered => 5,
            Read => 6,
        };
        if rank(incoming) > rank(self) {
            incoming
        } else {
            self
        }
    }
}

fn deserialize_present_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}
