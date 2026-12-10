//! Client ↔ server protocol of zl-sv.
//!
//! Every WebSocket binary frame carries exactly one [`ClientMsg`] or [`ServerMsg`] encoded with
//! postcard. Clients never talk to Zalo: everything they see is a DTO defined here, decoupled
//! from the `zalo-core` models so that server-side refactors do not break clients.
//!
//! Sync model: the server stamps every state change with a per-account, strictly increasing
//! `seq`. A client remembers the last `seq` it applied and sends it in [`ClientMsg::Hello`];
//! the server replays everything after it (or sends a [`ServerMsg::Snapshot`] when the gap is
//! older than the retained event log).

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Protocol spoken by this build. Versions 2 to 5 only *append* enum variants (commands,
/// responses, events, frames), so the server still serves older clients: it never sends them a
/// variant they do not know (see [`Event::known_to`]; v3 = calls, [`ServerMsg::Call`];
/// v4 = channels; v5 = channel options and pins, [`Channel`]; v6 = recalled originals;
/// v7 = app updates; v8 = polls; v9 = own profile; v10 = extensions, [`Command::Ext`]).
pub const PROTO_VERSION: u16 = 10;
/// First protocol version with extension commands/events ([`Command::Ext`], [`Event::Ext`]).
pub const EXT_VERSION: u16 = 10;
/// First protocol version with voice calls.
pub const CALLS_VERSION: u16 = 3;
/// First protocol version with channels ([`ChannelV4`]).
pub const CHANNELS_VERSION: u16 = 4;
/// First protocol version with channel options and pins ([`Channel`]).
pub const CHANNEL_OPTS_VERSION: u16 = 5;
/// Oldest client protocol a server still accepts.
pub const MIN_PROTO_VERSION: u16 = 1;

/// Zalo user id of the signed-in account.
pub type Uin = String;
/// Zalo thread id (user id for 1-1, group id for groups).
pub type ThreadId = String;
/// Zalo global message id (`msgId`).
pub type MsgId = String;
/// Server event sequence number (per account, strictly increasing).
pub type Seq = u64;

// -- client → server ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientMsg {
    /// First frame on every connection.
    Hello { proto_version: u16, device_token: String, last_seq: Option<Seq> },
    /// A command; answered by exactly one [`ServerMsg::Resp`] with the same `req_id`.
    Req { req_id: u32, cmd: Command },
    Ping,
    /// v3: 20 ms of microphone audio ([`audio::encode`]) while this device holds the call.
    CallAudio(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    ListThreads { cursor: Option<String>, limit: u16 },
    LoadHistory { thread: ThreadId, before: Option<MsgId>, limit: u16 },
    SendText { thread: ThreadId, client_msg_id: Uuid, text: String, mentions: Vec<Mention>, reply_to: Option<MsgRef> },
    SendSticker { thread: ThreadId, client_msg_id: Uuid, sticker_id: u64, cate_id: u64 },
    /// `upload_ids` come from the HTTP upload endpoint.
    SendAttachments { thread: ThreadId, client_msg_id: Uuid, upload_ids: Vec<String> },
    React { msg: MsgRef, reaction: String },
    Recall { msg: MsgRef },
    MarkRead { thread: ThreadId, up_to: MsgId },
    Typing { thread: ThreadId },
    /// Ask the server to fetch the original of a media item now, even on a metered network.
    FetchMediaNow { media_id: String },

    // -- v2: conversations -------------------------------------------------------------------
    SetPinned { thread: ThreadId, pinned: bool },
    /// `duration_s == 0`: until turned back on.
    SetMuted { thread: ThreadId, muted: bool, duration_s: u32 },
    /// Archive is kept by the server (all devices), not by Zalo.
    SetArchived { thread: ThreadId, archived: bool },
    MarkUnread { thread: ThreadId },
    /// Delete the conversation on Zalo; the server keeps its own copy but hides the thread.
    DeleteThread { thread: ThreadId },
    /// Archived thread ids → [`RespData::ThreadIds`].
    ListArchived,
    /// Make sure a thread exists for a user/group (new chat from contacts) → [`RespData::Thread`].
    OpenThread { id: ThreadId, is_group: bool, name: String },

    // -- v2: messages ------------------------------------------------------------------------
    Forward { msg: MsgRef, to: Vec<ThreadId>, client_msg_id: Uuid },
    DeleteForMe { msg: MsgRef },
    PinMessage { msg: MsgRef, pinned: bool },
    /// Pinned messages of a thread → [`RespData::Messages`].
    ListPinned { thread: ThreadId },
    /// Full-text search (diacritics-insensitive) → [`RespData::Messages`], newest first.
    Search { query: String, thread: Option<ThreadId>, limit: u16 },
    /// Quote previews, sender ids and mentions → [`RespData::Extras`].
    GetExtras { msg_ids: Vec<MsgId> },

    // -- v2: contacts, groups, stickers ------------------------------------------------------
    /// Friends and groups → [`RespData::Contacts`].
    ListContacts,
    FindUser { phone: String },
    GroupInfo { group: ThreadId },
    CreateGroup { name: String, members: Vec<Uin> },
    AddMembers { group: ThreadId, users: Vec<Uin> },
    RemoveMembers { group: ThreadId, users: Vec<Uin> },
    SetAdmins { group: ThreadId, users: Vec<Uin>, admin: bool },
    TransferOwner { group: ThreadId, user: Uin },
    RenameGroup { group: ThreadId, name: String },
    LeaveGroup { group: ThreadId },
    DisbandGroup { group: ThreadId },
    /// Turn the invite link on/off → [`RespData::Link`].
    SetGroupLink { group: ThreadId, enabled: bool },
    UpdateGroupSettings { group: ThreadId, settings: GroupSettings },
    /// Sticker packs → [`RespData::StickerPacks`].
    StickerPacks,
    /// `cate_id` of a pack, or a keyword search when `keyword` is set → [`RespData::Stickers`].
    Stickers { cate_id: u64, keyword: Option<String> },

    // -- v3: calls (progress arrives as [`ServerMsg::Call`]) -------------------------------------
    /// Call a user (or a group); this device holds the audio.
    CallStart { thread: ThreadId, name: String, video: bool, is_group: bool },
    /// Pick up (this device takes the audio) or decline the ringing call.
    CallAnswer { accept: bool },
    /// Hang up, cancel the outgoing call, or stop ringing everywhere.
    CallHangup,
    CallMute { muted: bool },

    // -- v4: channels (kept by the server, shared by all devices) --------------------------------
    /// → [`RespData::Channels`].
    ListChannels,
    /// Replace the whole list (order kept); the server keeps v5 options of channels it knows.
    SaveChannels(Vec<ChannelV4>),

    // -- v5: channels with options ---------------------------------------------------------------
    /// → [`RespData::ChannelsFull`].
    ListChannelsFull,
    /// Replace the whole list; every device gets [`Event::ChannelsUpdated`] (v4: `ChannelsChanged`).
    SaveChannelsFull(Vec<Channel>),

    // -- v6 --------------------------------------------------------------------------------------
    /// What a recalled message said before it was taken back (the server keeps Zalo's original)
    /// → [`RespData::Messages`] with that one message, `recalled` still set.
    RecalledOriginal { msg: MsgRef },

    // -- v7 --------------------------------------------------------------------------------------
    /// The newest app build the server offers for `platform` ("android" | "windows")
    /// → [`RespData::Update`]. The file itself: `GET /api/update/{platform}`.
    CheckUpdate { platform: String },

    // -- v8: group polls (the poll messages themselves are [`PollRef`] bodies) -------------------
    /// Options, counts, my votes → [`RespData::Poll`].
    PollDetail { poll_id: i64 },
    /// Set my choice(s); an empty list takes my vote back → [`RespData::Poll`].
    PollVote { poll_id: i64, option_ids: Vec<i64> },
    /// → [`RespData::Poll`].
    PollAddOptions { poll_id: i64, options: Vec<String> },
    /// Close voting (creator / group admins) → [`RespData::Poll`].
    PollEnd { poll_id: i64 },
    PollCreate { group: ThreadId, poll: NewPoll },

    // -- v9 --------------------------------------------------------------------------------------
    /// This account's own id, name and avatar → [`RespData::Contact`].
    MyProfile,

    // -- v10 -------------------------------------------------------------------------------------
    /// An extension feature, by name ("<feature>.<action>") with JSON arguments → [`RespData::Json`].
    /// New features go here so the enum does not grow for every one of them.
    Ext { name: String, args: String },
}

// -- server → client ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ServerMsg {
    Welcome { proto_version: u16, account: Option<AccountInfo>, server_seq: Seq },
    Resp { req_id: u32, result: Result<RespData, ApiError> },
    Event { seq: Seq, event: Event },
    /// Sent instead of a replay when the client's `last_seq` is older than the retained log.
    Snapshot { seq: Seq, threads: Vec<ThreadSummary> },
    Pong,
    /// v3: the current call changed. Live only (never logged or replayed); sent again on connect
    /// while a call is going on.
    Call(CallState),
    /// v3: 20 ms of the other side's audio ([`audio::encode`]), only to the device holding the call.
    CallAudio(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RespData {
    Ok,
    Threads { threads: Vec<ThreadSummary>, next_cursor: Option<String> },
    History { messages: Vec<Message>, has_more: bool },
    /// Acknowledges a send: maps the client id to the id Zalo assigned.
    Sent { client_msg_id: Uuid, msg_id: MsgId },
    // -- v2 --
    Messages(Vec<Message>),
    Extras(Vec<MsgExtra>),
    ThreadIds(Vec<ThreadId>),
    Thread(ThreadSummary),
    Contacts { friends: Vec<Contact>, groups: Vec<Contact> },
    Contact(Contact),
    Group(GroupDetail),
    Link(Option<String>),
    StickerPacks(Vec<StickerPack>),
    Stickers(Vec<Sticker>),
    // -- v4 --
    Channels(Vec<ChannelV4>),
    // -- v5 --
    ChannelsFull(Vec<Channel>),
    // -- v7 --
    Update(Option<UpdateInfo>),
    // -- v8 --
    Poll(PollDetail),
    // -- v10 --
    /// Result of [`Command::Ext`].
    Json(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum ApiError {
    #[error("unauthorized")]
    Unauthorized,
    #[error("unsupported protocol version {0}")]
    BadVersion(u16),
    #[error("Zalo account is not signed in")]
    NotSignedIn,
    #[error("not found")]
    NotFound,
    #[error("Zalo error {code}: {message}")]
    Zalo { code: i64, message: String },
    #[error("internal error: {0}")]
    Internal(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    MessageNew(Message),
    MessageUpdated(Message),
    MessageRecalled(MsgRef),
    ReactionsChanged { msg: MsgRef, reactions: Vec<ReactionCount> },
    ThreadUpdated(ThreadSummary),
    ReadUpTo { thread: ThreadId, msg: MsgId },
    Typing { thread: ThreadId, user: String },
    /// A media item changed state (thumbnail ready, original deferred/downloaded/expired, …).
    MediaUpdated(MediaInfo),
    AccountStatus(AccountState),
    // -- v2 --
    /// Left/deleted/disbanded: drop it from the list.
    ThreadRemoved { thread: ThreadId },
    ArchivedChanged { thread: ThreadId, archived: bool },
    /// Deleted for this account (all its devices).
    MessageDeleted(MsgRef),
    /// The pinned messages of a thread changed; reload with `ListPinned`.
    PinsChanged { thread: ThreadId },
    /// Members, roles, name or settings of a group changed; reload with `GroupInfo`.
    GroupChanged { group: ThreadId },
    // -- v4 --
    /// The channel list changed (the full new list). Sent to v4 clients only.
    ChannelsChanged(Vec<ChannelV4>),
    // -- v5 --
    /// The channel list changed (the full new list, with options).
    ChannelsUpdated(Vec<Channel>),
    // -- v10 --
    /// An extension feature's event ("features", "draft", "watch.hit", …) with a JSON payload.
    Ext { name: String, json: String },
}

impl Event {
    /// Whether a client speaking `version` can decode this event.
    pub fn known_to(&self, version: u16) -> bool {
        match self {
            Event::MessageNew(_)
            | Event::MessageUpdated(_)
            | Event::MessageRecalled(_)
            | Event::ReactionsChanged { .. }
            | Event::ThreadUpdated(_)
            | Event::ReadUpTo { .. }
            | Event::Typing { .. }
            | Event::MediaUpdated(_)
            | Event::AccountStatus(_) => true,
            Event::ThreadRemoved { .. }
            | Event::ArchivedChanged { .. }
            | Event::MessageDeleted(_)
            | Event::PinsChanged { .. }
            | Event::GroupChanged { .. } => version >= 2,
            // v5 clients get the same change as `ChannelsUpdated`.
            Event::ChannelsChanged(_) => version == CHANNELS_VERSION,
            Event::ChannelsUpdated(_) => version >= CHANNEL_OPTS_VERSION,
            Event::Ext { .. } => version >= EXT_VERSION,
        }
    }
}

// -- shared models -----------------------------------------------------------------------------

/// A user-made bundle of conversations (1-1 chats and groups), like a Discord server (v5).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Channel {
    /// Random, made by the client that created it.
    pub id: String,
    pub name: String,
    /// In the order the user added them.
    pub threads: Vec<ThreadId>,
    /// Show the groups section above the 1-1 chats.
    #[serde(default)]
    pub groups_first: bool,
    /// Conversations pinned at the top of this channel (a subset of `threads`).
    #[serde(default)]
    pub pinned: Vec<ThreadId>,
}

/// `MessageBody::Unsupported { kind: POLL_KIND, raw_json }` marks a group poll event (created,
/// voted, changed, closed); older clients show it as an unsupported message.
pub const POLL_KIND: &str = "Poll";

/// A poll event posted into a group conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollRef {
    pub poll_id: i64,
    pub question: String,
    /// Zalo's action: "create", "vote", "update", "end", "add_option", …
    pub action: String,
    /// Who did it (display name).
    pub actor: String,
    /// The line Zalo shows, e.g. "Lan tham gia cuộc bình chọn: …".
    pub notice: String,
}

impl PollRef {
    pub fn to_body(&self) -> MessageBody {
        MessageBody::Unsupported { kind: POLL_KIND.into(), raw_json: serde_json::to_string(self).unwrap_or_default() }
    }

    pub fn from_body(body: &MessageBody) -> Option<Self> {
        match body {
            MessageBody::Unsupported { kind, raw_json } if kind == POLL_KIND => serde_json::from_str(raw_json).ok(),
            _ => None,
        }
    }
}

/// A poll with its current results (v8).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollDetail {
    pub poll_id: i64,
    pub group: ThreadId,
    pub question: String,
    /// Creator's user id.
    pub creator: Uin,
    pub options: Vec<PollOption>,
    pub multi_choice: bool,
    pub allow_add_option: bool,
    pub anonymous: bool,
    /// Votes are hidden until you vote.
    pub hide_preview: bool,
    pub closed: bool,
    /// 0: no deadline.
    pub expires_at_ms: i64,
    pub created_at_ms: i64,
    /// People who voted.
    pub voters: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollOption {
    pub option_id: i64,
    pub content: String,
    pub votes: u32,
    /// This account chose it.
    pub mine: bool,
    /// User ids (empty for anonymous polls).
    pub voter_ids: Vec<Uin>,
}

/// A poll to create (v8).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewPoll {
    pub question: String,
    pub options: Vec<String>,
    pub multi_choice: bool,
    pub allow_add_option: bool,
    pub anonymous: bool,
    pub hide_preview: bool,
    /// 0: no deadline.
    pub expires_at_ms: i64,
    pub pin: bool,
}

/// An app build offered for download (v7).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateInfo {
    /// Minutes since 2026-01-01 UTC at build time: newer builds have larger numbers.
    pub build: u64,
    /// Shown to the user, e.g. "0.7.26432".
    pub version: String,
    pub size: u64,
    /// Hex SHA-256 of the file.
    pub sha256: String,
    pub notes: String,
}

/// A channel as v4 clients see it (no options).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChannelV4 {
    pub id: String,
    pub name: String,
    pub threads: Vec<ThreadId>,
}

impl Channel {
    pub fn v4(&self) -> ChannelV4 {
        ChannelV4 { id: self.id.clone(), name: self.name.clone(), threads: self.threads.clone() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub uin: Uin,
    pub display_name: String,
    pub state: AccountState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccountState {
    SignedOut,
    Connecting,
    Online,
    /// Zalo rejected the session; the owner must scan a QR again in the admin web app.
    SessionExpired,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MsgRef {
    pub thread: ThreadId,
    pub msg_id: MsgId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mention {
    pub user: String,
    /// UTF-16 offset/length, as Zalo encodes them.
    pub pos: u32,
    pub len: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub id: ThreadId,
    pub name: String,
    pub is_group: bool,
    pub avatar_media: Option<String>,
    pub last_msg_preview: String,
    pub last_msg_ts_ms: i64,
    pub unread: u32,
    pub pinned: bool,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: MsgId,
    pub thread: ThreadId,
    pub sender: String,
    pub sender_name: String,
    pub outgoing: bool,
    pub ts_ms: i64,
    pub body: MessageBody,
    pub reply_to: Option<MsgRef>,
    pub reactions: Vec<ReactionCount>,
    pub recalled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MessageBody {
    Text { text: String, mentions: Vec<Mention> },
    Sticker { sticker_id: u64, cate_id: u64 },
    Media { caption: String, items: Vec<MediaInfo> },
    Link { url: String, title: String, description: String, thumb_media: Option<String> },
    /// Kept verbatim so nothing is lost even when the server cannot model it yet.
    Unsupported { kind: String, raw_json: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub id: String,
    pub kind: MediaKind,
    pub file_name: Option<String>,
    pub size_bytes: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub thumb: MediaState,
    pub original: MediaState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    Photo,
    Video,
    Voice,
    File,
    Gif,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaState {
    Pending,
    /// Postponed because the server is on a metered network.
    WaitingForWifi,
    Ready,
    Failed,
    /// Zalo's CDN no longer serves it (`404`); recoverable only from the phone.
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionCount {
    pub reaction: String,
    pub count: u32,
    pub mine: bool,
}

// -- v2 models ---------------------------------------------------------------------------------

/// What the plain [`Message`] does not carry (kept apart so stored v1 messages stay readable).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MsgExtra {
    pub id: MsgId,
    pub sender_uid: Uin,
    pub quote: Option<Quote>,
    pub mentions: Vec<Mention>,
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Quote {
    pub msg_id: MsgId,
    pub sender_name: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Contact {
    pub id: String,
    pub name: String,
    /// Image URL on Zalo's CDN; fetch it through the server's `/api/img`.
    pub avatar: Option<String>,
    pub is_group: bool,
    /// Groups: member count; users: 0.
    pub members: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemberRole {
    Owner,
    Admin,
    Member,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub uid: Uin,
    pub name: String,
    pub avatar: Option<String>,
    pub role: MemberRole,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupSettings {
    /// Only owner/admins may change the name and avatar.
    pub block_name: bool,
    /// Highlight messages from owner/admins.
    pub sign_admin_msg: bool,
    /// Only owner/admins may pin messages, notes and polls.
    pub set_topic_only: bool,
    /// New members can read recent history.
    pub enable_msg_history: bool,
    /// New members need approval.
    pub join_appr: bool,
    pub lock_create_post: bool,
    pub lock_create_poll: bool,
    /// Only owner/admins may send messages (announcement channel).
    pub lock_send_msg: bool,
    /// Members cannot see the member list.
    pub lock_view_member: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupDetail {
    pub id: ThreadId,
    pub name: String,
    pub description: String,
    pub avatar: Option<String>,
    pub total_members: u32,
    /// May be fewer than `total_members` for very large groups.
    pub members: Vec<Member>,
    pub my_role: MemberRole,
    pub settings: GroupSettings,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StickerPack {
    pub cate_id: u64,
    pub name: String,
    pub icon: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sticker {
    pub sticker_id: u64,
    pub cate_id: u64,
}

/// `MessageBody::Unsupported::kind` of a call log entry. Calls travel as `Unsupported` (with a
/// [`CallInfo`] as `raw_json`) so stored blobs and v1 clients keep decoding `MessageBody`.
pub const CALL_KIND: &str = "Call";

/// `MessageBody::Unsupported { kind: CONTACT_KIND, raw_json }` is a contact card (Zalo
/// `chat.recommended` / `recommened.user`): someone shared a person's profile. Older clients
/// show it as an unsupported message; the blob format of stored messages does not change.
pub const CONTACT_KIND: &str = "Contact";

/// A shared contact (danh thiếp).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactCard {
    /// The person's Zalo user id (open a chat with them).
    pub uid: String,
    pub name: String,
    /// Avatar URL on Zalo's CDN (through `/api/img`).
    pub avatar: String,
    #[serde(default)]
    pub phone: String,
    /// Their Zalo QR code image URL.
    #[serde(default)]
    pub qr: String,
}

impl ContactCard {
    pub fn to_body(&self) -> MessageBody {
        MessageBody::Unsupported { kind: CONTACT_KIND.into(), raw_json: serde_json::to_string(self).unwrap_or_default() }
    }

    pub fn from_body(body: &MessageBody) -> Option<Self> {
        match body {
            MessageBody::Unsupported { kind, raw_json } if kind == CONTACT_KIND => serde_json::from_str(raw_json).ok(),
            _ => None,
        }
    }

    /// Thread-list / notification text.
    pub fn preview(&self) -> String {
        format!("[Danh thiếp] {}", self.name)
    }
}

/// One entry of the call log Zalo posts into a conversation after a call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallInfo {
    /// Not answered (incoming: a missed call; outgoing: nobody picked up / cancelled).
    pub missed: bool,
    /// This account placed the call.
    pub outgoing: bool,
    pub video: bool,
    pub duration_s: u32,
    /// Zalo's end reason for missed calls (0 when unknown).
    pub reason: i32,
}

impl CallInfo {
    pub fn to_body(&self) -> MessageBody {
        MessageBody::Unsupported { kind: CALL_KIND.into(), raw_json: serde_json::to_string(self).unwrap_or_default() }
    }

    pub fn from_body(body: &MessageBody) -> Option<Self> {
        match body {
            MessageBody::Unsupported { kind, raw_json } if kind == CALL_KIND => serde_json::from_str(raw_json).ok(),
            _ => None,
        }
    }

    /// "Cuộc gọi nhỡ", "Cuộc gọi video đi"…
    pub fn title(&self) -> String {
        let what = if self.video { "Cuộc gọi video" } else { "Cuộc gọi thoại" };
        match (self.missed, self.outgoing) {
            (true, false) => format!("{what} nhỡ"),
            (true, true) => format!("{what} đi"),
            (false, true) => format!("{what} đi"),
            (false, false) => format!("{what} đến"),
        }
    }

    /// Second line: the duration, or why it did not connect.
    pub fn detail(&self) -> String {
        if self.missed {
            return if self.outgoing { "Không liên lạc được".into() } else { "Bạn đã bỏ lỡ".into() };
        }
        format_duration(self.duration_s)
    }

    /// Thread-list / notification text.
    pub fn preview(&self) -> String {
        match (self.missed, self.outgoing, self.video) {
            (true, false, false) => "[Cuộc gọi nhỡ]".into(),
            (true, false, true) => "[Cuộc gọi video nhỡ]".into(),
            (_, _, true) => "[Cuộc gọi video]".into(),
            _ => "[Cuộc gọi thoại]".into(),
        }
    }
}

/// 75 → "1 phút 15 giây", 3700 → "1 giờ 1 phút".
pub fn format_duration(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    match (h, m) {
        (0, 0) => format!("{s} giây"),
        (0, _) if s == 0 => format!("{m} phút"),
        (0, _) => format!("{m} phút {s} giây"),
        _ if m == 0 => format!("{h} giờ"),
        _ => format!("{h} giờ {m} phút"),
    }
}

/// Image URL of a sticker on Zalo's CDN (fetch it through the server's `/api/img`).
pub fn sticker_url(sticker_id: u64, cate_id: u64) -> String {
    if cate_id == 0 && (1..=30).contains(&sticker_id) {
        format!("https://stc-chat.zdn.vn/images/stickers/default/thumb/{sticker_id}.png")
    } else {
        format!("https://api.zaloapp.com/api/emoticon/sticker/webpc?eid={sticker_id}&size=130")
    }
}

/// Lowercase and drop Vietnamese diacritics, for searching ("Đặng" → "dang").
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'á' | 'ạ' | 'ả' | 'ã' | 'â' | 'ầ' | 'ấ' | 'ậ' | 'ẩ' | 'ẫ' | 'ă' | 'ằ' | 'ắ' | 'ặ' | 'ẳ' | 'ẵ' => 'a',
            'è' | 'é' | 'ẹ' | 'ẻ' | 'ẽ' | 'ê' | 'ề' | 'ế' | 'ệ' | 'ể' | 'ễ' => 'e',
            'ì' | 'í' | 'ị' | 'ỉ' | 'ĩ' => 'i',
            'ò' | 'ó' | 'ọ' | 'ỏ' | 'õ' | 'ô' | 'ồ' | 'ố' | 'ộ' | 'ổ' | 'ỗ' | 'ơ' | 'ờ' | 'ớ' | 'ợ' | 'ở' | 'ỡ' => 'o',
            'ù' | 'ú' | 'ụ' | 'ủ' | 'ũ' | 'ư' | 'ừ' | 'ứ' | 'ự' | 'ử' | 'ữ' => 'u',
            'ỳ' | 'ý' | 'ỵ' | 'ỷ' | 'ỹ' => 'y',
            'đ' => 'd',
            c => c,
        })
        .collect()
}

// -- calls (v3) --------------------------------------------------------------------------------

/// Where a call stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallPhase {
    /// Incoming, not answered yet.
    Ringing,
    /// Outgoing, waiting for the other side.
    Dialing,
    /// Answered, media starting.
    Connecting,
    Connected,
    /// Over; `note` says why. The next state starts a new call.
    Ended,
}

/// The account's current call, as one device sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallState {
    pub call_id: i64,
    /// The other user (1-1) or the group.
    pub thread: ThreadId,
    pub name: String,
    pub video: bool,
    pub group: bool,
    pub outgoing: bool,
    pub phase: CallPhase,
    /// This device holds the call's audio (it answered or dialed).
    pub here: bool,
    pub muted: bool,
    /// Unix ms when it connected (0 before).
    pub connected_at_ms: i64,
    /// Short status line ("Máy bận", "Đã nghe trên thiết bị khác", …).
    pub note: String,
}

/// Call audio on the wire: 16 kHz mono, 20 ms (320 samples) per frame, one G.711 µ-law byte
/// per sample (320 bytes/frame, 128 kbit/s). Simple enough for every client, no codec library.
pub mod audio {
    pub const SAMPLE_RATE: u32 = 16_000;
    pub const FRAME_SAMPLES: usize = 320;

    const BIAS: i32 = 0x84;
    const CLIP: i32 = 32_635;

    fn ulaw_from_i16(sample: i16) -> u8 {
        let mut s = sample as i32;
        let sign = if s < 0 {
            s = -s;
            0x80
        } else {
            0
        };
        let s = s.min(CLIP) + BIAS;
        let exponent = (31 - (s as u32).leading_zeros() as i32 - 7).clamp(0, 7);
        let mantissa = (s >> (exponent + 3)) & 0x0f;
        !(sign | (exponent << 4) as u8 as i32 | mantissa) as u8
    }

    fn ulaw_to_i16(byte: u8) -> i16 {
        let b = !byte;
        let sign = b & 0x80;
        let exponent = ((b >> 4) & 0x07) as i32;
        let mantissa = (b & 0x0f) as i32;
        let magnitude = (((mantissa << 3) + BIAS) << exponent) - BIAS;
        (if sign != 0 { -magnitude } else { magnitude }) as i16
    }

    /// f32 samples in -1.0..=1.0 → µ-law bytes.
    pub fn encode(samples: &[f32]) -> Vec<u8> {
        samples.iter().map(|s| ulaw_from_i16((s.clamp(-1.0, 1.0) * 32_767.0) as i16)).collect()
    }

    /// µ-law bytes → f32 samples.
    pub fn decode(bytes: &[u8]) -> Vec<f32> {
        bytes.iter().map(|b| ulaw_to_i16(*b) as f32 / 32_768.0).collect()
    }
}

// -- framing -----------------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("invalid frame: {0}")]
pub struct FrameError(#[from] postcard::Error);

pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, FrameError> {
    Ok(postcard::to_stdvec(msg)?)
}

pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, FrameError> {
    Ok(postcard::from_bytes(bytes)?)
}

#[cfg(test)]
mod tests {
    #[test]
    fn ulaw_round_trip_is_close() {
        let samples: Vec<f32> = (0..320).map(|i| ((i as f32) * 0.07).sin() * 0.8).collect();
        let back = super::audio::decode(&super::audio::encode(&samples));
        for (a, b) in samples.iter().zip(&back) {
            assert!((a - b).abs() < 0.02, "{a} vs {b}");
        }
        assert_eq!(super::audio::decode(&super::audio::encode(&[0.0]))[0].abs() < 0.001, true);
    }

    #[test]
    fn call_frames_round_trip() {
        let st = super::CallState {
            call_id: 7,
            thread: "1".into(),
            name: "A".into(),
            video: false,
            group: false,
            outgoing: false,
            phase: super::CallPhase::Ringing,
            here: false,
            muted: false,
            connected_at_ms: 0,
            note: String::new(),
        };
        let m = super::ServerMsg::Call(st);
        let b = super::encode(&m).unwrap();
        assert_eq!(super::decode::<super::ServerMsg>(&b).unwrap(), m);
    }

    #[test]
    fn channels_by_version() {
        let ch = super::Channel { id: "c1".into(), name: "Việc".into(), threads: vec!["1".into(), "g2".into()], groups_first: true, pinned: vec!["g2".into()] };
        let old = super::Event::ChannelsChanged(vec![ch.v4()]);
        let new = super::Event::ChannelsUpdated(vec![ch.clone()]);
        assert!(!old.known_to(3) && old.known_to(4) && !old.known_to(5));
        assert!(!new.known_to(4) && new.known_to(5));
        let m = super::ClientMsg::Req { req_id: 1, cmd: super::Command::SaveChannelsFull(vec![ch]) };
        let b = super::encode(&m).unwrap();
        assert_eq!(super::decode::<super::ClientMsg>(&b).unwrap(), m);
        // JSON written by the v4 server still loads.
        let j: Vec<super::Channel> = serde_json::from_str(r#"[{"id":"a","name":"N","threads":["1"]}]"#).unwrap();
        assert!(!j[0].groups_first && j[0].pinned.is_empty());
    }

    #[test]
    fn call_info_round_trips_through_unsupported() {
        let c = CallInfo { missed: true, outgoing: false, video: true, duration_s: 0, reason: 2 };
        let b = c.to_body();
        assert!(matches!(&b, MessageBody::Unsupported { kind, .. } if kind == CALL_KIND));
        assert_eq!(CallInfo::from_body(&b), Some(c.clone()));
        assert_eq!(c.preview(), "[Cuộc gọi video nhỡ]");
        assert_eq!(c.title(), "Cuộc gọi video nhỡ");
        assert_eq!(format_duration(75), "1 phút 15 giây");
        assert_eq!(format_duration(3700), "1 giờ 1 phút");
        assert_eq!(CallInfo::from_body(&MessageBody::Unsupported { kind: "Link".into(), raw_json: "{}".into() }), None);
    }

    use super::*;

    #[test]
    fn client_frames_roundtrip() {
        let msg = ClientMsg::Req {
            req_id: 7,
            cmd: Command::SendText {
                thread: "123".into(),
                client_msg_id: Uuid::from_u128(42),
                text: "Xin chào 👋".into(),
                mentions: vec![Mention { user: "9".into(), pos: 0, len: 3 }],
                reply_to: Some(MsgRef { thread: "123".into(), msg_id: "555".into() }),
            },
        };
        let bytes = encode(&msg).unwrap();
        assert_eq!(decode::<ClientMsg>(&bytes).unwrap(), msg);
    }

    #[test]
    fn server_error_roundtrip() {
        let msg = ServerMsg::Resp {
            req_id: 1,
            result: Err(ApiError::Zalo { code: -1001, message: "x".into() }),
        };
        assert_eq!(decode::<ServerMsg>(&encode(&msg).unwrap()).unwrap(), msg);
    }

    /// A v1 client must still decode everything a v2 server sends it.
    #[test]
    fn v1_variants_keep_their_wire_index() {
        let ev = ServerMsg::Event { seq: 3, event: Event::AccountStatus(AccountState::Online) };
        // v1 encoding: ServerMsg::Event = 2, seq = 3, Event::AccountStatus = 8, Online = 2.
        assert_eq!(encode(&ev).unwrap(), vec![2, 3, 8, 2]);
        assert!(!Event::GroupChanged { group: "1".into() }.known_to(1));
        assert!(Event::Typing { thread: "1".into(), user: "2".into() }.known_to(1));
    }

    #[test]
    fn folding() {
        assert_eq!(fold("Huỳnh Văn Rôt"), "huynh van rot");
        assert_eq!(fold("ĐẶNG Ý"), "dang y");
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(decode::<ClientMsg>(&[0xff, 0xff, 0xff]).is_err());
    }
}
