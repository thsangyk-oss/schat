//! Zalo protocol core used by `zl-server`: login (QR), session, the WebSocket, messages,
//! reactions, and the call engine. Server-specific pieces (durable ingest, persisted queue
//! cursors, media queue) live in `zl-server`.
//!
//! The library keeps per-process global state (`socket`, `history_sync`, `account_manager`),
//! which is fine because zl-sv serves exactly one Zalo account.

mod account_manager;
pub mod call;
pub mod callui;
pub mod chat;
mod clock;
mod crypto;
mod data_dir;
mod endpoints;
mod feed;
mod history_sync;
mod logger;
pub mod login;
pub mod media;
pub mod message_model;
mod message_navigation;
mod param_cipher;
mod poll;
pub mod qr;
pub mod reactions;
pub mod session;
pub mod socket;
mod storage_manager;
mod store;
mod ui;
pub mod unread;
mod voip_log;
mod zproto_host;

pub use media as voip_media;

#[cfg(test)]
mod tests {
    #[test]
    fn imei_has_official_pc_shape() {
        // uuid v4 (36) + '-' + md5 hex (32) = 69 chars, as the official PC client sends.
        let imei = super::session::official_imei();
        assert_eq!(imei.len(), 69, "{imei}");
        assert_eq!(imei.as_bytes()[14], b'4');
    }

    #[test]
    fn ws_frame_roundtrip() {
        use super::socket::{decode_frame, encode_frame, CMD_PING, SUB_KEEP_CONNECTION};
        let body = serde_json::json!({ "eventId": 1 });
        let frame = encode_frame(CMD_PING, SUB_KEEP_CONNECTION, 1, Some(&body));
        assert_eq!(
            decode_frame(&frame),
            Some((1, CMD_PING, SUB_KEEP_CONNECTION, body))
        );
    }
}
