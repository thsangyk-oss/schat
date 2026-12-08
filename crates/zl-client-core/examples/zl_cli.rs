//! Minimal command-line client to exercise the zl-server API end to end.
//!
//! ```sh
//! export ZL_TOKEN=<device token from the admin web app>
//! zl_cli watch [last_seq]          # print events as they arrive
//! zl_cli threads                   # list conversations
//! zl_cli history <thread_id> [n]   # last n messages of a conversation
//! zl_cli send <thread_id> <text…>  # send a text message
//! zl_cli attach <thread_id> <upload_id…>      # send files uploaded via POST /api/upload
//! zl_cli react <thread_id> <msg_id> <emoji>   # react to a message
//! zl_cli recall <thread_id> <msg_id>          # recall one of your messages
//! zl_cli read <thread_id> <msg_id>            # mark read up to a message
//! zl_cli typing <thread_id>
//! zl_cli fetch <msg_id>                       # download the original now, even on 4G
//! ```
//! `ZL_URL` overrides the server (default `ws://127.0.0.1:7788/ws`).

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use zl_client_core::{hello, ServerEndpoint};
use zl_proto::{ClientMsg, Command, Event, MessageBody, MsgRef, RespData, ServerMsg};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let endpoint = ServerEndpoint {
        url: std::env::var("ZL_URL").unwrap_or_else(|_| "ws://127.0.0.1:7788/ws".into()),
        device_token: std::env::var("ZL_TOKEN").map_err(|_| anyhow::anyhow!("cần đặt ZL_TOKEN"))?,
    };
    let (mode, rest) = args.split_first().map(|(m, r)| (m.as_str(), r)).unwrap_or(("watch", &[]));
    let last_seq = match mode {
        "watch" => rest.first().and_then(|s| s.parse().ok()),
        _ => None,
    };

    let (mut ws, _) = tokio_tungstenite::connect_async(endpoint.url.as_str()).await?;
    ws.send(WsMsg::Binary(zl_proto::encode(&hello(&endpoint, last_seq))?.into())).await?;

    let cmd = match mode {
        "watch" => None,
        "threads" => Some(Command::ListThreads { cursor: None, limit: 50 }),
        "history" => Some(Command::LoadHistory {
            thread: rest.first().cloned().ok_or_else(|| anyhow::anyhow!("thiếu thread_id"))?,
            before: None,
            limit: rest.get(1).and_then(|n| n.parse().ok()).unwrap_or(20),
        }),
        "send" => Some(Command::SendText {
            thread: rest.first().cloned().ok_or_else(|| anyhow::anyhow!("thiếu thread_id"))?,
            client_msg_id: uuid::Uuid::new_v4(),
            text: rest[1..].join(" "),
            mentions: vec![],
            reply_to: None,
        }),
        "attach" => Some(Command::SendAttachments {
            thread: arg(rest, 0)?,
            client_msg_id: uuid::Uuid::new_v4(),
            upload_ids: rest[1..].to_vec(),
        }),
        "react" => Some(Command::React {
            msg: MsgRef { thread: arg(rest, 0)?, msg_id: arg(rest, 1)? },
            reaction: arg(rest, 2)?,
        }),
        "recall" => Some(Command::Recall { msg: MsgRef { thread: arg(rest, 0)?, msg_id: arg(rest, 1)? } }),
        "read" => Some(Command::MarkRead { thread: arg(rest, 0)?, up_to: arg(rest, 1)? }),
        "typing" => Some(Command::Typing { thread: arg(rest, 0)? }),
        "fetch" => Some(Command::FetchMediaNow { media_id: arg(rest, 0)? }),
        other => anyhow::bail!("lệnh không rõ: {other}"),
    };
    if let Some(cmd) = cmd {
        ws.send(WsMsg::Binary(zl_proto::encode(&ClientMsg::Req { req_id: 1, cmd })?.into())).await?;
    }

    while let Some(frame) = tokio::time::timeout(Duration::from_secs(if mode == "watch" { 3600 } else { 30 }), ws.next())
        .await?
    {
        let WsMsg::Binary(bytes) = frame? else { continue };
        match zl_proto::decode::<ServerMsg>(&bytes)? {
            ServerMsg::Welcome { account, server_seq, .. } => {
                let who = account.map(|a| format!("{} ({:?})", a.display_name, a.state)).unwrap_or("chưa đăng nhập".into());
                eprintln!("✓ đã kết nối · {who} · server_seq={server_seq}");
            }
            ServerMsg::Snapshot { seq, threads } if mode == "watch" => {
                eprintln!("snapshot @{seq}: {} hội thoại", threads.len());
            }
            ServerMsg::Snapshot { .. } => {}
            ServerMsg::Event { seq, event } if mode == "watch" => print_event(seq, &event),
            ServerMsg::Event { .. } => {}
            ServerMsg::Call(st) if mode == "watch" => eprintln!("cuộc gọi: {st:?}"),
            ServerMsg::Call(_) | ServerMsg::CallAudio(_) => {}
            ServerMsg::Resp { req_id: 0, result: Err(e) } => anyhow::bail!("server từ chối: {e}"),
            ServerMsg::Resp { result, .. } => {
                match result {
                    Ok(RespData::Threads { threads, .. }) => {
                        for t in threads {
                            let kind = if t.is_group { "nhóm" } else { "1-1 " };
                            println!("{kind} {:>20}  {:<28} {}", t.id, t.name, t.last_msg_preview);
                        }
                    }
                    Ok(RespData::History { messages, has_more }) => {
                        for m in &messages {
                            println!("{}  {}  {:<16} {}", m.ts_ms, m.id, m.sender_name, body_text(&m.body));
                        }
                        if has_more {
                            println!("… còn tin cũ hơn");
                        }
                    }
                    Ok(RespData::Sent { msg_id, .. }) => println!("✓ đã gửi, msg_id={msg_id}"),
                    Ok(RespData::Ok) => println!("✓"),
                    Ok(other) => println!("{other:#?}"),
                    Err(e) => anyhow::bail!("{e}"),
                }
                break;
            }
            ServerMsg::Pong => {}
        }
    }
    Ok(())
}

fn arg(rest: &[String], i: usize) -> anyhow::Result<String> {
    rest.get(i).cloned().ok_or_else(|| anyhow::anyhow!("thiếu tham số thứ {}", i + 1))
}

fn print_event(seq: u64, ev: &Event) {
    match ev {
        Event::MessageNew(m) => {
            let dir = if m.outgoing { "→" } else { "←" };
            println!("#{seq} {dir} [{}] {}: {}", m.thread, m.sender_name, body_text(&m.body));
        }
        other => println!("#{seq} {other:?}"),
    }
}

fn body_text(b: &MessageBody) -> String {
    match b {
        MessageBody::Text { text, .. } => text.clone(),
        MessageBody::Sticker { sticker_id, .. } => format!("[sticker {sticker_id}]"),
        MessageBody::Media { caption, items } => match items.first() {
            Some(i) => format!("[{:?} thumb={:?} gốc={:?}] {caption}", i.kind, i.thumb, i.original),
            None => format!("[media] {caption}"),
        },
        MessageBody::Link { url, title, .. } => format!("[link] {title} {url}"),
        MessageBody::Unsupported { kind, .. } => format!("[{kind}]"),
    }
}
