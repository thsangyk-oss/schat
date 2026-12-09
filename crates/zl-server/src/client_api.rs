//! Client API: one WebSocket per device at `/ws`, binary frames of `zl_proto` (postcard).
//!
//! 1. The first frame must be `Hello` with a device token (created in the admin web app).
//! 2. The server answers `Welcome`, then replays every event after the client's `last_seq`
//!    (or sends a `Snapshot` when it has none or it is too old), then streams live events.
//!    The live subscription starts *before* the replay, so nothing falls in between; events
//!    already replayed are skipped by `seq`.
//! 3. Requests are answered by `Resp` with the same `req_id`; each runs in its own task so a
//!    slow send does not hold up history loads.
//!
//! `seq == 0` marks ephemeral events (account status) that clients must not use as resume point.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message as WsMsg, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, info, warn};
use zl_proto::{
    AccountInfo, ApiError, CallPhase, ClientMsg, Command, Event, RespData, Seq, ServerMsg, CALLS_VERSION, MIN_PROTO_VERSION,
    PROTO_VERSION,
};

use crate::account::ZaloAccount;
use crate::calls::{CallCmd, Calls};
use crate::ingest::Hub;
use crate::send::Sender;

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Larger gaps get a snapshot instead of a replay.
const MAX_REPLAY: usize = 5000;
const MAX_FRAME: usize = 1 << 20;

pub struct ClientApi {
    pub hub: Arc<Hub>,
    pub account: Arc<ZaloAccount>,
    pub sender: Arc<Sender>,
}

pub fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub async fn ws_handler(ws: WebSocketUpgrade, State(st): State<Arc<crate::web::AppState>>) -> Response {
    let api = st.api.clone();
    ws.max_message_size(MAX_FRAME).on_upgrade(move |socket| async move {
        if let Err(e) = serve(socket, api).await {
            debug!("kết nối client kết thúc: {e:#}");
        }
    })
}

async fn serve(socket: WebSocket, api: Arc<ClientApi>) -> anyhow::Result<()> {
    let (mut sink, mut stream) = socket.split();

    // -- handshake ---------------------------------------------------------------------------
    let hello = tokio::time::timeout(HELLO_TIMEOUT, stream.next()).await;
    let (device_token, last_seq, version) = match hello {
        Ok(Some(Ok(WsMsg::Binary(b)))) => match zl_proto::decode::<ClientMsg>(&b) {
            Ok(ClientMsg::Hello { proto_version, device_token, last_seq }) => {
                if !(MIN_PROTO_VERSION..=PROTO_VERSION).contains(&proto_version) {
                    reject(&mut sink, ApiError::BadVersion(proto_version)).await;
                    anyhow::bail!("sai phiên bản giao thức {proto_version}");
                }
                (device_token, last_seq, proto_version)
            }
            _ => anyhow::bail!("frame đầu tiên không phải Hello"),
        },
        _ => anyhow::bail!("không nhận được Hello"),
    };
    let token_hash = hash_token(&device_token);
    let device = api.hub.db.run(move |db| db.authenticate_device(&token_hash)).await?;
    let Some(device_id) = device else {
        reject(&mut sink, ApiError::Unauthorized).await;
        anyhow::bail!("device token không hợp lệ");
    };
    info!(device_id, version, "client đã kết nối");

    // -- outbound writer ---------------------------------------------------------------------
    let (out, mut out_rx) = mpsc::channel::<ServerMsg>(256);
    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let bytes = zl_proto::encode(&msg)?;
            sink.send(WsMsg::Binary(bytes.into())).await?;
        }
        anyhow::Ok(())
    });

    // Subscribe before reading the log so no event falls between replay and live.
    let mut live = api.hub.live.subscribe();
    let mut account_view = api.account.subscribe();

    let server_seq = api.hub.db.run(|db| db.last_seq()).await?;
    out.send(ServerMsg::Welcome { proto_version: version, account: account_info(&api.account), server_seq })
        .await?;
    let mut sent_seq = replay(&api, &out, last_seq, server_seq, version).await?;

    // Calls (v3): current state now, then every change. Older clients never see them.
    let calls = if version >= CALLS_VERSION { Calls::get() } else { None };
    let mut call_rx = calls.as_ref().map(|c| c.subscribe());
    if let (Some(c), Some(rx)) = (&calls, call_rx.as_mut()) {
        c.attach(device_id, &out);
        let cur = rx.borrow_and_update().clone();
        if let Some(cur) = cur.filter(|cur| cur.state.phase != CallPhase::Ended) {
            out.send(ServerMsg::Call(cur.view_for(device_id))).await?;
        }
    }

    // -- main loop ---------------------------------------------------------------------------
    let result = loop {
        tokio::select! {
            frame = stream.next() => {
                let bytes = match frame {
                    Some(Ok(WsMsg::Binary(b))) => b,
                    Some(Ok(WsMsg::Close(_))) | None => break Ok(()),
                    Some(Ok(_)) => continue, // text/ping/pong: ignored (pings are answered by axum)
                    Some(Err(e)) => break Err(e.into()),
                };
                match zl_proto::decode::<ClientMsg>(&bytes) {
                    Ok(ClientMsg::Req { req_id, cmd }) if call_cmd(&cmd).is_some() => {
                        let result = match (&calls, call_cmd(&cmd)) {
                            (Some(c), Some(cc)) => c.command(device_id, &out, cc).await,
                            _ => Err(ApiError::Internal("server chưa bật cuộc gọi".into())),
                        };
                        out.send(ServerMsg::Resp { req_id, result }).await?;
                    }
                    Ok(ClientMsg::CallAudio(bytes)) => {
                        if let Some(c) = &calls {
                            c.mic_frame(device_id, &bytes);
                        }
                    }
                    Ok(ClientMsg::Req { req_id, cmd }) => {
                        let api = api.clone();
                        let out = out.clone();
                        tokio::spawn(async move {
                            let result = handle(&api, cmd).await;
                            let _ = out.send(ServerMsg::Resp { req_id, result }).await;
                        });
                    }
                    Ok(ClientMsg::Ping) => out.send(ServerMsg::Pong).await?,
                    Ok(ClientMsg::Hello { .. }) => break Err(anyhow::anyhow!("Hello lặp lại")),
                    Err(e) => break Err(e.into()),
                }
            }
            ev = live.recv() => match ev {
                // Ephemeral (typing): not logged, never a resume point.
                Ok((0, event)) => {
                    if event.known_to(version) {
                        out.send(ServerMsg::Event { seq: 0, event }).await?;
                    }
                }
                Ok((seq, event)) if seq > sent_seq => {
                    if event.known_to(version) {
                        out.send(ServerMsg::Event { seq, event }).await?;
                    }
                    sent_seq = seq;
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    warn!(device_id, lagged = n, "client chậm; phát lại từ event log");
                    let head = api.hub.db.run(|db| db.last_seq()).await?;
                    sent_seq = replay(&api, &out, Some(sent_seq), head, version).await?;
                }
                Err(broadcast::error::RecvError::Closed) => break Ok(()),
            },
            changed = async { match call_rx.as_mut() { Some(rx) => rx.changed().await, None => std::future::pending().await } } => {
                if changed.is_err() { call_rx = None; continue; }
                let cur = call_rx.as_mut().and_then(|rx| rx.borrow_and_update().clone());
                if let Some(cur) = cur {
                    out.send(ServerMsg::Call(cur.view_for(device_id))).await?;
                }
            }
            changed = account_view.changed() => {
                if changed.is_err() { break Ok(()); }
                let state = account_view.borrow_and_update().state;
                out.send(ServerMsg::Event { seq: 0, event: Event::AccountStatus(state) }).await?;
            }
        }
    };
    drop(out);
    let _ = writer.await;
    info!(device_id, "client ngắt kết nối");
    result
}

async fn reject(sink: &mut futures_util::stream::SplitSink<WebSocket, WsMsg>, err: ApiError) {
    if let Ok(bytes) = zl_proto::encode(&ServerMsg::Resp { req_id: 0, result: Err(err) }) {
        let _ = sink.send(WsMsg::Binary(bytes.into())).await;
    }
    let _ = sink.send(WsMsg::Close(None)).await;
}

/// Bring a client from `last_seq` up to `head`; returns the seq it is now at.
async fn replay(
    api: &ClientApi,
    out: &mpsc::Sender<ServerMsg>,
    last_seq: Option<Seq>,
    head: Seq,
    version: u16,
) -> anyhow::Result<Seq> {
    if let Some(from) = last_seq.filter(|s| *s <= head) {
        let events = api.hub.db.run(move |db| db.events_after(from, MAX_REPLAY + 1)).await?;
        if events.len() <= MAX_REPLAY {
            let mut at = from;
            for (seq, event) in events {
                if event.known_to(version) {
                    out.send(ServerMsg::Event { seq, event }).await?;
                }
                at = seq;
            }
            return Ok(at.max(from));
        }
    }
    // New device, a gap too large to replay, or a client from a reset server.
    let threads = api.hub.db.run(|db| db.threads(0, 500)).await?;
    out.send(ServerMsg::Snapshot { seq: head, threads }).await?;
    Ok(head)
}

fn account_info(account: &ZaloAccount) -> Option<AccountInfo> {
    let v = account.view();
    v.uin.map(|uin| AccountInfo { uin, display_name: v.display_name.unwrap_or_default(), state: v.state })
}

/// The call commands, which need the connection (device id, outbound channel).
fn call_cmd(cmd: &Command) -> Option<CallCmd> {
    Some(match cmd {
        Command::CallStart { thread, name, video, is_group } => {
            CallCmd::Start { thread: thread.clone(), name: name.clone(), video: *video, is_group: *is_group }
        }
        Command::CallAnswer { accept } => CallCmd::Answer { accept: *accept },
        Command::CallHangup => CallCmd::Hangup,
        Command::CallMute { muted } => CallCmd::Mute { muted: *muted },
        _ => return None,
    })
}

async fn handle(api: &ClientApi, cmd: Command) -> Result<RespData, ApiError> {
    let db = &api.hub.db;
    let internal = |e: anyhow::Error| ApiError::Internal(format!("{e:#}"));
    match cmd {
        Command::ListThreads { cursor, limit } => {
            let offset: usize = cursor.as_deref().and_then(|c| c.parse().ok()).unwrap_or(0);
            let limit = usize::from(limit.clamp(1, 500));
            let threads = db.run(move |db| db.threads(offset, limit)).await.map_err(internal)?;
            let next_cursor = (threads.len() == limit).then(|| (offset + limit).to_string());
            Ok(RespData::Threads { threads, next_cursor })
        }
        Command::LoadHistory { thread, before, limit } => {
            let limit = usize::from(limit.clamp(1, 500));
            let (t, b) = (thread.clone(), before.clone());
            let (mut messages, mut has_more) =
                db.run(move |db| db.history(&t, b.as_deref(), limit)).await.map_err(internal)?;
            // Scrolled past the oldest stored message: older ones may still be on Zalo's cloud.
            if !has_more && messages.len() < limit && crate::ext::on("history") && api.sender.ensure_online().is_ok() {
                if let Ok(n) = crate::ext::history::fetch_older(&api.sender, &thread).await {
                    if n > 0 {
                        (messages, _) =
                            db.run(move |db| db.history(&thread, before.as_deref(), limit)).await.map_err(internal)?;
                        // The cloud may hold even older pages.
                        has_more = true;
                    }
                }
            }
            Ok(RespData::History { messages, has_more })
        }
        Command::Ext { name, args } => crate::ext::handle(&api.sender, &name, &args).await,
        Command::SendText { thread, client_msg_id, text, mentions, reply_to } => {
            api.sender.send_text(thread, client_msg_id, text, mentions, reply_to).await
        }
        Command::SendSticker { thread, client_msg_id, sticker_id, cate_id } => {
            api.sender.send_sticker(thread, client_msg_id, sticker_id, cate_id).await
        }
        Command::SendAttachments { thread, client_msg_id, upload_ids } => {
            api.sender.send_attachments(thread, client_msg_id, upload_ids).await
        }
        Command::React { msg, reaction } => api.sender.react(msg, reaction).await,
        Command::Recall { msg } => api.sender.recall(msg).await,
        Command::MarkRead { thread, up_to } => api.sender.mark_read(thread, up_to).await,
        Command::Typing { thread } => api.sender.typing(thread).await,
        Command::FetchMediaNow { media_id } => api.sender.fetch_media_now(media_id).await,
        // -- v2 --
        Command::SetPinned { thread, pinned } => api.sender.set_pinned(thread, pinned).await,
        Command::SetMuted { thread, muted, duration_s } => api.sender.set_muted(thread, muted, duration_s).await,
        Command::SetArchived { thread, archived } => api.sender.set_archived(thread, archived).await,
        Command::MarkUnread { thread } => api.sender.mark_unread(thread).await,
        Command::DeleteThread { thread } => api.sender.delete_thread(thread).await,
        Command::ListArchived => api.sender.list_archived().await,
        Command::ListChannels => api.sender.list_channels().await,
        Command::SaveChannels(list) => api.sender.save_channels(list).await,
        Command::ListChannelsFull => api.sender.list_channels_full().await,
        Command::SaveChannelsFull(list) => api.sender.save_channels_full(list).await,
        Command::RecalledOriginal { msg } => api.sender.recalled_original(msg).await,
        Command::CheckUpdate { platform } => crate::updates::check(&platform).await,
        Command::PollDetail { poll_id } => api.sender.poll_detail(poll_id).await,
        Command::PollVote { poll_id, option_ids } => api.sender.poll_vote(poll_id, option_ids).await,
        Command::PollAddOptions { poll_id, options } => api.sender.poll_add_options(poll_id, options).await,
        Command::PollEnd { poll_id } => api.sender.poll_end(poll_id).await,
        Command::PollCreate { group, poll } => api.sender.poll_create(group, poll).await,
        Command::MyProfile => api.sender.my_profile().await,
        Command::OpenThread { id, is_group, name } => api.sender.open_thread(id, is_group, name).await,
        Command::Forward { msg, to, client_msg_id } => api.sender.forward(msg, to, client_msg_id).await,
        Command::DeleteForMe { msg } => api.sender.delete_for_me(msg).await,
        Command::PinMessage { msg, pinned } => api.sender.pin_message(msg, pinned).await,
        Command::ListPinned { thread } => api.sender.list_pinned(thread).await,
        Command::Search { query, thread, limit } => api.sender.search(query, thread, limit).await,
        Command::GetExtras { msg_ids } => api.sender.extras(msg_ids).await,
        Command::ListContacts => api.sender.list_contacts().await,
        Command::FindUser { phone } => api.sender.find_user(phone).await,
        Command::GroupInfo { group } => api.sender.group_info(group).await,
        Command::CreateGroup { name, members } => api.sender.create_group(name, members).await,
        Command::AddMembers { group, users } => api.sender.add_members(group, users).await,
        Command::RemoveMembers { group, users } => api.sender.remove_members(group, users).await,
        Command::SetAdmins { group, users, admin } => api.sender.set_admins(group, users, admin).await,
        Command::TransferOwner { group, user } => api.sender.transfer_owner(group, user).await,
        Command::RenameGroup { group, name } => api.sender.rename_group(group, name).await,
        Command::LeaveGroup { group } => api.sender.leave_group(group, false).await,
        Command::DisbandGroup { group } => api.sender.leave_group(group, true).await,
        Command::SetGroupLink { group, enabled } => api.sender.set_group_link(group, enabled).await,
        Command::UpdateGroupSettings { group, settings } => api.sender.update_group_settings(group, settings).await,
        Command::StickerPacks => api.sender.sticker_packs().await,
        Command::Stickers { cate_id, keyword } => api.sender.stickers(cate_id, keyword).await,
        Command::CallStart { .. } | Command::CallAnswer { .. } | Command::CallHangup | Command::CallMute { .. } => {
            Err(ApiError::Internal("lệnh cuộc gọi đi theo kết nối".into()))
        }
    }
}

