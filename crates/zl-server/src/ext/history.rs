//! Older history from Zalo's cloud: groups and "My Cloud" keep their messages on Zalo's servers,
//! so when the app scrolls past the oldest stored message, the server fetches the page before it
//! (`/api/cm/getrecentv2`, `/api/cm/getoldv2`) and stores it. 1-1 chats are not kept by Zalo's
//! cloud (only phones have them).

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tracing::{debug, info};
use zalo_core::chat::{self, Thread};

use super::{args, bad};
use crate::send::{ApiResult, Sender};

const PAGE: u32 = 50;

/// How many older messages one cloud page added for `thread` (0: nothing more there).
pub async fn fetch_older(sender: &Sender, thread: &str) -> anyhow::Result<usize> {
    let t = thread.to_string();
    let oldest = sender.hub.db.run(move |db| db.oldest_message(&t)).await?;
    let session = sender.account.session().await;
    let is_group = sender.is_group(thread).await.unwrap_or(false);
    let is_cloud = session.login.as_ref().is_some_and(|l| l.send2me_id == thread);
    if !is_group && !is_cloud {
        return Ok(0);
    }
    let cursor = oldest.as_ref().map(|(id, _)| id.clone()).unwrap_or_else(|| "0".into());
    let mut added = 0;
    for is_old in [false, true] {
        let resp = match chat::get_cloud_messages(&session, thread, &cursor, is_old, PAGE).await {
            Ok(r) => r,
            Err(e) if chat::is_cloud_stop_retry(&e) => return Ok(0),
            Err(e) => return Err(e),
        };
        let mut shell = Thread { id: thread.to_string(), is_group, ..Default::default() };
        chat::merge_group_history(&mut shell, &resp);
        let older: Vec<_> = shell
            .messages
            .into_iter()
            .filter(|m| oldest.as_ref().is_none_or(|(id, ts)| &m.id != id && crate::convert::normalize_ts_ms(m.ts) <= *ts))
            .collect();
        for m in &older {
            if sender.hub.import_old(thread, m).await? {
                added += 1;
            }
        }
        debug!("cloud {thread} is_old={is_old}: {} tin, {added} mới", older.len());
        let (has_more, next_is_old, _) = chat::parse_cloud_page_meta(&resp);
        // Zalo moves old pages to cold storage: retry once with getoldv2.
        if added > 0 || !has_more || !next_is_old {
            break;
        }
    }
    Ok(added)
}

/// `history.cloud {thread, pages?}`: fetch up to `pages` older pages now → `{added}`.
pub async fn command(sender: &Arc<Sender>, name: &str, a: &Value) -> ApiResult<Value> {
    if name != "history.cloud" {
        return Err(bad(format!("không có lệnh {name}")));
    }
    #[derive(Deserialize)]
    struct H {
        thread: String,
        #[serde(default)]
        pages: Option<u32>,
    }
    let h: H = args(a)?;
    sender.ensure_online()?;
    let mut added = 0;
    for _ in 0..h.pages.unwrap_or(1).clamp(1, 40) {
        let n = fetch_older(sender, &h.thread).await.map_err(|e| sender.zalo(e))?;
        added += n;
        if n == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    if added > 0 {
        info!("đã tải {added} tin cũ của {} từ cloud Zalo", h.thread);
    }
    Ok(json!({ "added": added }))
}
