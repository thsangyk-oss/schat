//! Server database `zl.db`: the source of truth for clients.
//!
//! - `raw_frames`: every decrypted Zalo WebSocket frame, verbatim, written *before* parsing so a
//!   parser bug never loses data (frames can be re-ingested later).
//! - `messages` / `threads`: lossless copies (full zalo-core `ChatMessage` JSON + the
//!   client-facing `zl_proto::Message`).
//! - `event_log`: per-account ordered events (`seq`) that clients replay from their last seq.
//! - `devices`: paired client devices (only token hashes are stored).
//! - `sent`: `client_msg_id` → Zalo `msg_id`, so a retried send is never delivered twice.
//!
//! One connection behind a std mutex; callers run queries on the blocking pool.

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use zl_proto::{Event, Message, Seq, ThreadSummary};

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

#[derive(Debug, Clone, PartialEq)]
pub struct MediaJob {
    pub msg_id: String,
    pub role: String,
    pub kind: String,
    pub url: String,
    pub attempts: i64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Device {
    pub id: i64,
    pub name: String,
    pub created_ms: i64,
    pub last_seen_ms: Option<i64>,
}

/// The name is the nickname the user gave the contact in Zalo (`aliases`), if any, for 1-1 chats.
const THREAD_COLS: &str = "thread_id, \
    CASE WHEN is_group = 0 THEN COALESCE(NULLIF((SELECT alias FROM aliases WHERE aliases.uid = threads.thread_id), ''), name) ELSE name END, \
    is_group, last_ts_ms, last_preview, unread, pinned, muted, avatar_url";

fn thread_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ThreadSummary> {
    Ok(ThreadSummary {
        id: r.get(0)?,
        name: r.get(1)?,
        is_group: r.get(2)?,
        avatar_media: r.get(8)?,
        last_msg_preview: r.get(4)?,
        last_msg_ts_ms: r.get(3)?,
        unread: r.get(5)?,
        pinned: r.get(6)?,
        muted: r.get(7)?,
    })
}

/// What search matches a message by: folded text, caption, file name, link title, sender.
pub fn search_text(m: &Message) -> String {
    use zl_proto::MessageBody;
    let body = match &m.body {
        MessageBody::Text { text, .. } => text.clone(),
        MessageBody::Media { caption, items } => {
            let names: Vec<String> = items.iter().filter_map(|i| i.file_name.clone()).collect();
            format!("{caption} {}", names.join(" "))
        }
        MessageBody::Link { url, title, description, .. } => format!("{title} {description} {url}"),
        MessageBody::Sticker { .. } | MessageBody::Unsupported { .. } => String::new(),
    };
    if m.recalled {
        return String::new();
    }
    zl_proto::fold(&body)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("mở {}", path.display()))?;
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS raw_frames (
                 id INTEGER PRIMARY KEY,
                 received_ms INTEGER NOT NULL,
                 cmd INTEGER NOT NULL,
                 sub_cmd INTEGER NOT NULL,
                 payload TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS messages (
                 msg_id TEXT PRIMARY KEY,
                 thread_id TEXT NOT NULL,
                 ts_ms INTEGER NOT NULL,
                 outgoing INTEGER NOT NULL,
                 chat_json TEXT NOT NULL,
                 proto BLOB NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_messages_thread_ts ON messages(thread_id, ts_ms);
             CREATE TABLE IF NOT EXISTS threads (
                 thread_id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 is_group INTEGER NOT NULL,
                 last_ts_ms INTEGER NOT NULL DEFAULT 0,
                 last_preview TEXT NOT NULL DEFAULT '',
                 unread INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS event_log (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 dedup_key TEXT UNIQUE,
                 ts_ms INTEGER NOT NULL,
                 payload BLOB NOT NULL
             );
             CREATE TABLE IF NOT EXISTS devices (
                 id INTEGER PRIMARY KEY,
                 name TEXT NOT NULL,
                 token_hash TEXT NOT NULL UNIQUE,
                 created_ms INTEGER NOT NULL,
                 last_seen_ms INTEGER,
                 revoked INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS sent (
                 client_msg_id TEXT PRIMARY KEY,
                 msg_id TEXT NOT NULL,
                 created_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS queue_cursors (
                 cmd INTEGER NOT NULL,
                 sub_cmd INTEGER NOT NULL,
                 cursor TEXT NOT NULL,
                 updated_ms INTEGER NOT NULL,
                 PRIMARY KEY (cmd, sub_cmd)
             );
             CREATE TABLE IF NOT EXISTS media (
                 msg_id TEXT NOT NULL,
                 role TEXT NOT NULL CHECK (role IN ('thumb', 'original')),
                 thread_id TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 url TEXT NOT NULL,
                 state TEXT NOT NULL DEFAULT 'Pending',
                 path TEXT,
                 mime TEXT,
                 size_bytes INTEGER,
                 attempts INTEGER NOT NULL DEFAULT 0,
                 next_try_ms INTEGER NOT NULL DEFAULT 0,
                 forced INTEGER NOT NULL DEFAULT 0,
                 last_error TEXT,
                 created_ms INTEGER NOT NULL,
                 updated_ms INTEGER NOT NULL,
                 PRIMARY KEY (msg_id, role)
             );
             CREATE INDEX IF NOT EXISTS idx_media_queue ON media(state, next_try_ms);
             CREATE TABLE IF NOT EXISTS settings (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS aliases (
                 uid TEXT PRIMARY KEY,
                 alias TEXT NOT NULL
             );",
        )?;
        // v2: frames not yet folded into `messages` (crash between storing and parsing).
        // Rows that predate the column count as parsed.
        let has_parsed: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('raw_frames') WHERE name = 'parsed'")?
            .exists([])?;
        if !has_parsed {
            conn.execute_batch(
                "ALTER TABLE raw_frames ADD COLUMN parsed INTEGER NOT NULL DEFAULT 1;
                 CREATE INDEX IF NOT EXISTS idx_raw_unparsed ON raw_frames(parsed) WHERE parsed = 0;",
            )?;
        }
        // v3 (proto v2): thread flags, avatars, search text, deleted-for-me, reaction ledger.
        let has_col = |table: &str, col: &str| -> rusqlite::Result<bool> {
            conn.prepare(&format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1"))?.exists([col])
        };
        if !has_col("threads", "archived")? {
            conn.execute_batch(
                "ALTER TABLE threads ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN muted INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN avatar_url TEXT;",
            )?;
        }
        if !has_col("messages", "search_text")? {
            conn.execute_batch(
                "ALTER TABLE messages ADD COLUMN search_text TEXT NOT NULL DEFAULT '';
                 ALTER TABLE messages ADD COLUMN deleted INTEGER NOT NULL DEFAULT 0;",
            )?;
            // Backfill from the stored client view.
            let rows: Vec<(String, Vec<u8>)> = {
                let mut stmt = conn.prepare("SELECT msg_id, proto FROM messages")?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let tx = conn.unchecked_transaction()?;
            for (id, blob) in rows {
                if let Ok(m) = zl_proto::decode::<Message>(&blob) {
                    tx.execute("UPDATE messages SET search_text = ?2 WHERE msg_id = ?1", params![id, search_text(&m)])?;
                }
            }
            tx.commit()?;
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS reactors (
                 msg_id TEXT NOT NULL,
                 uid TEXT NOT NULL,
                 reaction TEXT NOT NULL,
                 PRIMARY KEY (msg_id, uid)
             );
             CREATE TABLE IF NOT EXISTS reaction_events (
                 event_id TEXT PRIMARY KEY,
                 ts_ms INTEGER NOT NULL
             );",
        )?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    pub(crate) fn with<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut guard = self.0.lock().map_err(|_| anyhow::anyhow!("zl.db mutex poisoned"))?;
        f(&mut guard)
    }

    /// Run `f` on the blocking pool (SQLite calls block).
    pub async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || f(&db)).await.context("tác vụ DB bị huỷ")?
    }

    // -- ingest ------------------------------------------------------------------------------

    /// Store a raw frame and, in the same transaction, the queue cursor it advances.
    /// Returns the frame id; call [`Db::mark_parsed`] once its messages are stored.
    pub fn insert_raw_frame(&self, cmd: u16, sub_cmd: u8, payload: &str, cursor: Option<&serde_json::Value>) -> Result<i64> {
        self.with(|c| {
            let tx = c.transaction()?;
            let now = now_ms();
            tx.execute(
                "INSERT INTO raw_frames (received_ms, cmd, sub_cmd, payload, parsed) VALUES (?1, ?2, ?3, ?4, 0)",
                params![now, cmd, sub_cmd, payload],
            )?;
            let id = tx.last_insert_rowid();
            if let Some(cur) = cursor {
                tx.execute(
                    "INSERT INTO queue_cursors (cmd, sub_cmd, cursor, updated_ms) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(cmd, sub_cmd) DO UPDATE SET cursor = excluded.cursor, updated_ms = excluded.updated_ms",
                    params![cmd, sub_cmd, cur.to_string(), now],
                )?;
            }
            tx.commit()?;
            Ok(id)
        })
    }

    pub fn mark_parsed(&self, frame_id: i64) -> Result<()> {
        self.with(|c| {
            c.execute("UPDATE raw_frames SET parsed = 1 WHERE id = ?1", [frame_id])?;
            Ok(())
        })
    }

    /// Frames stored but never parsed, oldest first: `(id, cmd, sub_cmd, payload)`.
    pub fn unparsed_frames(&self) -> Result<Vec<(i64, u16, u8, String)>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT id, cmd, sub_cmd, payload FROM raw_frames WHERE parsed = 0 ORDER BY id")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Store a message and its thread; returns the new event `seq` when the message was not
    /// known before (the caller broadcasts it), `None` for a duplicate.
    /// Contact nicknames set in Zalo (uid → nickname).
    pub fn aliases(&self) -> Result<std::collections::HashMap<String, String>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT uid, alias FROM aliases")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Replace the nickname list; returns the uids whose nickname changed (added, edited, removed).
    pub fn set_aliases(&self, list: &std::collections::HashMap<String, String>) -> Result<Vec<String>> {
        let old = self.aliases()?;
        let mut changed: Vec<String> = list.iter().filter(|(k, v)| old.get(*k) != Some(*v)).map(|(k, _)| k.clone()).collect();
        changed.extend(old.keys().filter(|k| !list.contains_key(*k)).cloned());
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM aliases", [])?;
            for (uid, alias) in list {
                tx.execute("INSERT INTO aliases (uid, alias) VALUES (?1, ?2)", params![uid, alias])?;
            }
            tx.commit()?;
            Ok(())
        })?;
        Ok(changed)
    }

    /// Overwrite a stored message (a fuller copy arrived for a placeholder we stored first).
    pub fn replace_message(&self, msg: &Message, chat_json: &str) -> Result<()> {
        let proto = zl_proto::encode(msg)?;
        self.with(|c| {
            c.execute(
                "UPDATE messages SET chat_json = ?2, proto = ?3, search_text = ?4 WHERE msg_id = ?1",
                params![msg.id, chat_json, proto, search_text(msg)],
            )?;
            Ok(())
        })
    }

    /// `(thread_id, chat_json)` of our own sends stored as placeholders (kind "unknown").
    pub fn unknown_own_messages(&self) -> Result<Vec<(String, String)>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT thread_id, chat_json FROM messages WHERE outgoing = 1 AND json_extract(chat_json, '$.kind') = 'unknown'",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })
    }

    pub fn record_message(&self, thread: &ThreadSummary, msg: &Message, chat_json: &str) -> Result<Option<Seq>> {
        let proto = zl_proto::encode(msg)?;
        let event = zl_proto::encode(&Event::MessageNew(msg.clone()))?;
        self.with(|c| {
            let tx = c.transaction()?;
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO messages (msg_id, thread_id, ts_ms, outgoing, chat_json, proto, search_text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![msg.id, msg.thread, msg.ts_ms, msg.outgoing, chat_json, proto, search_text(msg)],
            )? == 1;
            tx.execute(
                "INSERT INTO threads (thread_id, name, is_group, last_ts_ms, last_preview, unread)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(thread_id) DO UPDATE SET
                     name = CASE WHEN excluded.name <> '' THEN excluded.name ELSE threads.name END,
                     is_group = excluded.is_group,
                     last_preview = CASE WHEN excluded.last_ts_ms >= threads.last_ts_ms
                                         THEN excluded.last_preview ELSE threads.last_preview END,
                     last_ts_ms = MAX(threads.last_ts_ms, excluded.last_ts_ms),
                     unread = threads.unread + excluded.unread,
                     hidden = CASE WHEN excluded.unread > 0 OR excluded.last_ts_ms > threads.last_ts_ms
                                   THEN 0 ELSE threads.hidden END",
                params![
                    thread.id,
                    thread.name,
                    thread.is_group,
                    msg.ts_ms,
                    thread.last_msg_preview,
                    u32::from(inserted && !msg.outgoing),
                ],
            )?;
            let seq = if inserted {
                tx.execute(
                    "INSERT OR IGNORE INTO event_log (dedup_key, ts_ms, payload) VALUES (?1, ?2, ?3)",
                    params![format!("msg:{}", msg.id), now_ms(), event],
                )?;
                Some(tx.last_insert_rowid() as Seq)
            } else {
                None
            };
            tx.commit()?;
            Ok(seq)
        })
    }

    /// Append a non-message event (media state, read point, …) and return its seq.
    pub fn record_event(&self, event: &Event) -> Result<Seq> {
        let payload = zl_proto::encode(event)?;
        self.with(|c| {
            c.execute("INSERT INTO event_log (dedup_key, ts_ms, payload) VALUES (NULL, ?1, ?2)", params![now_ms(), payload])?;
            Ok(c.last_insert_rowid() as Seq)
        })
    }

    pub fn load_cursors(&self) -> Result<zalo_core::socket::QueueCursors> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT cmd, sub_cmd, cursor FROM queue_cursors")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, u16>(0)?, r.get::<_, u8>(1)?, r.get::<_, String>(2)?)))?;
            let mut out = zalo_core::socket::QueueCursors::new();
            for row in rows {
                let (cmd, sub, text) = row?;
                if let Ok(v) = serde_json::from_str(&text) {
                    out.insert((cmd, sub), v);
                }
            }
            Ok(out)
        })
    }

    /// Payloads of stored raw frames with one of `cmds`, received after `since_ms`, oldest first.
    pub fn frames_with(&self, cmds: &[i64], since_ms: i64) -> Result<Vec<String>> {
        self.with(|c| {
            let list = cmds.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",");
            let mut stmt = c.prepare(&format!(
                "SELECT payload FROM raw_frames WHERE cmd IN ({list}) AND received_ms > ?1 ORDER BY id"
            ))?;
            let rows = stmt.query_map([since_ms], |r| r.get::<_, String>(0))?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })
    }

    /// Mark a thread read locally and log the event; returns its seq.
    pub fn mark_read(&self, thread_id: &str, msg_id: &str) -> Result<Seq> {
        self.with(|c| {
            c.execute("UPDATE threads SET unread = 0 WHERE thread_id = ?1", [thread_id])?;
            Ok(())
        })?;
        self.record_event(&Event::ReadUpTo { thread: thread_id.into(), msg: msg_id.into() })
    }



    // -- settings ----------------------------------------------------------------------------

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        self.with(|c| Ok(c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?))
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
    }

    // -- media queue -------------------------------------------------------------------------

    /// Register a media item to download; existing rows are left untouched.
    /// `forced` marks items that download regardless of the metered policy (voice notes).
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_media(
        &self,
        msg_id: &str,
        role: &str,
        thread_id: &str,
        kind: &str,
        url: &str,
        forced: bool,
        state: &str,
    ) -> Result<bool> {
        self.with(|c| {
            let now = now_ms();
            Ok(c.execute(
                "INSERT OR IGNORE INTO media (msg_id, role, thread_id, kind, url, forced, state, created_ms, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                params![msg_id, role, thread_id, kind, url, forced, state, now],
            )? == 1)
        })
    }

    /// Media-bearing messages with no `media` rows yet (stored before the pipeline existed):
    /// `(msg_id, thread_id, chat_json)`.
    pub fn messages_missing_media(&self) -> Result<Vec<(String, String, String)>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT m.msg_id, m.thread_id, m.chat_json FROM messages m
                 WHERE json_extract(m.chat_json, '$.kind') IN ('photo', 'video', 'voice', 'file')
                   AND NOT EXISTS (SELECT 1 FROM media x WHERE x.msg_id = m.msg_id)",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn media_thread(&self, msg_id: &str) -> Result<Option<String>> {
        self.with(|c| {
            Ok(c.query_row("SELECT thread_id FROM media WHERE msg_id = ?1 LIMIT 1", [msg_id], |r| r.get(0)).optional()?)
        })
    }

    /// Store a new client view of a message without logging an event (the caller logs one).
    pub fn replace_proto(&self, msg: &Message) -> Result<()> {
        let proto = zl_proto::encode(msg)?;
        self.with(|c| {
            c.execute(
                "UPDATE messages SET proto = ?2, search_text = ?3 WHERE msg_id = ?1",
                params![msg.id, proto, search_text(msg)],
            )?;
            Ok(())
        })
    }

    /// Next download to run: forced first, then thumbnails, then (unless `thumbs_only`) originals,
    /// oldest first so URLs closest to expiry go first.
    pub fn next_media_job(&self, thumbs_only: bool) -> Result<Option<MediaJob>> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT msg_id, role, kind, url, attempts FROM media
                 WHERE state IN ('Pending', 'WaitingForWifi') AND next_try_ms <= ?1
                   AND (forced = 1 OR role = 'thumb' OR ?2 = 0)
                 ORDER BY forced DESC, role = 'original', created_ms
                 LIMIT 1",
                params![now_ms(), thumbs_only],
                |r| {
                    Ok(MediaJob {
                        msg_id: r.get(0)?,
                        role: r.get(1)?,
                        kind: r.get(2)?,
                        url: r.get(3)?,
                        attempts: r.get(4)?,
                    })
                },
            )
            .optional()?)
        })
    }

    pub fn finish_media(&self, msg_id: &str, role: &str, path: &str, mime: &str, size: u64) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE media SET state = 'Ready', path = ?3, mime = ?4, size_bytes = ?5, forced = 0,
                     last_error = NULL, updated_ms = ?6 WHERE msg_id = ?1 AND role = ?2",
                params![msg_id, role, path, mime, size as i64, now_ms()],
            )?;
            Ok(())
        })
    }

    /// Give media that expired recently (before it had all its "gone" retries) another chance;
    /// returns the msg_ids put back in the queue.
    pub fn retry_recent_expired(&self, within_ms: i64) -> Result<Vec<String>> {
        let max_attempts = crate::media::GONE_ATTEMPTS;
        self.with(|c| {
            let tx = c.transaction()?;
            let cond = "state = 'Expired' AND attempts < ?1 AND updated_ms >= ?2";
            let since = now_ms() - within_ms;
            let ids: Vec<String> = {
                let mut stmt = tx.prepare(&format!("SELECT DISTINCT msg_id FROM media WHERE {cond}"))?;
                let rows = stmt.query_map(params![max_attempts, since], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            tx.execute(&format!("UPDATE media SET state = 'Pending', next_try_ms = 0 WHERE {cond}"), params![max_attempts, since])?;
            tx.commit()?;
            Ok(ids)
        })
    }

    /// Record a failed attempt. `final_state` ends retries (`Expired`/`Failed`); otherwise the
    /// job is retried after `retry_in_ms`.
    pub fn fail_media(&self, msg_id: &str, role: &str, error: &str, final_state: Option<&str>, retry_in_ms: i64) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE media SET attempts = attempts + 1, last_error = ?3,
                     state = COALESCE(?4, state), next_try_ms = ?5, forced = CASE WHEN ?4 IS NULL THEN forced ELSE 0 END,
                     updated_ms = ?6
                 WHERE msg_id = ?1 AND role = ?2",
                params![msg_id, role, error, final_state, now_ms() + retry_in_ms, now_ms()],
            )?;
            Ok(())
        })
    }

    /// Flip originals between `Pending` and `WaitingForWifi` when the network policy changes;
    /// returns the msg_ids whose state changed.
    pub fn set_originals_waiting(&self, waiting: bool) -> Result<Vec<String>> {
        let (from, to) = if waiting { ("Pending", "WaitingForWifi") } else { ("WaitingForWifi", "Pending") };
        self.with(|c| {
            let tx = c.transaction()?;
            let ids: Vec<String> = {
                let mut stmt = tx.prepare("SELECT msg_id FROM media WHERE role = 'original' AND state = ?1 AND forced = 0")?;
                let rows = stmt.query_map([from], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            tx.execute(
                "UPDATE media SET state = ?2, updated_ms = ?3 WHERE role = 'original' AND state = ?1 AND forced = 0",
                params![from, to, now_ms()],
            )?;
            tx.commit()?;
            Ok(ids)
        })
    }

    pub fn force_media(&self, msg_id: &str) -> Result<bool> {
        self.with(|c| {
            Ok(c.execute(
                "UPDATE media SET forced = 1, next_try_ms = 0, state = CASE WHEN state IN ('Failed', 'WaitingForWifi') THEN 'Pending' ELSE state END,
                     updated_ms = ?2
                 WHERE msg_id = ?1 AND state <> 'Ready'",
                params![msg_id, now_ms()],
            )? > 0)
        })
    }

    /// `(state, path, mime)` of one media file.
    pub fn media_file(&self, msg_id: &str, role: &str) -> Result<Option<(String, Option<String>, Option<String>)>> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT state, path, mime FROM media WHERE msg_id = ?1 AND role = ?2",
                params![msg_id, role],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
        })
    }

    /// Client view of a message's media: `(kind, thumb_state, original_state, size)`.
    pub fn media_states(&self, msg_id: &str) -> Result<Vec<(String, String, Option<i64>)>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT role, state, size_bytes FROM media WHERE msg_id = ?1")?;
            let rows = stmt.query_map([msg_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Counts per `(role, state)` for the admin status page.
    pub fn media_counts(&self) -> Result<Vec<(String, String, i64)>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT role, state, COUNT(*) FROM media GROUP BY role, state")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn message_proto(&self, msg_id: &str) -> Result<Option<Message>> {
        self.with(|c| {
            let blob: Option<Vec<u8>> =
                c.query_row("SELECT proto FROM messages WHERE msg_id = ?1", [msg_id], |r| r.get(0)).optional()?;
            Ok(match blob {
                Some(b) => Some(zl_proto::decode(&b)?),
                None => None,
            })
        })
    }

    pub fn counts(&self) -> Result<(i64, i64, i64)> {
        self.with(|c| {
            let q = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
            Ok((q("SELECT COUNT(*) FROM messages")?, q("SELECT COUNT(*) FROM threads")?, q("SELECT COUNT(*) FROM raw_frames")?))
        })
    }

    // -- queries for clients -----------------------------------------------------------------

    pub fn last_seq(&self) -> Result<Seq> {
        self.with(|c| Ok(c.query_row("SELECT COALESCE(MAX(seq), 0) FROM event_log", [], |r| r.get::<_, i64>(0))? as Seq))
    }

    /// Events after `after`, oldest first, at most `limit`.
    pub fn events_after(&self, after: Seq, limit: usize) -> Result<Vec<(Seq, Event)>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT seq, payload FROM event_log WHERE seq > ?1 ORDER BY seq LIMIT ?2")?;
            let rows = stmt.query_map(params![after as i64, limit as i64], |r| {
                Ok((r.get::<_, i64>(0)? as Seq, r.get::<_, Vec<u8>>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (seq, blob) = row?;
                out.push((seq, zl_proto::decode(&blob)?));
            }
            Ok(out)
        })
    }

    pub fn threads(&self, offset: usize, limit: usize) -> Result<Vec<ThreadSummary>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                &format!("SELECT {THREAD_COLS} FROM threads WHERE hidden = 0 ORDER BY last_ts_ms DESC LIMIT ?1 OFFSET ?2"),
            )?;
            let rows = stmt.query_map(params![limit as i64, offset as i64], thread_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn thread_is_group(&self, thread_id: &str) -> Result<Option<bool>> {
        self.with(|c| {
            Ok(c.query_row("SELECT is_group FROM threads WHERE thread_id = ?1", [thread_id], |r| r.get(0))
                .optional()?)
        })
    }

    /// Newest `limit` messages strictly older than `before` (or the newest overall), returned
    /// oldest first, plus whether older ones exist.
    pub fn history(&self, thread_id: &str, before: Option<&str>, limit: usize) -> Result<(Vec<Message>, bool)> {
        self.with(|c| {
            let before_ts: i64 = match before {
                Some(id) => c
                    .query_row("SELECT ts_ms FROM messages WHERE msg_id = ?1", [id], |r| r.get(0))
                    .optional()?
                    .unwrap_or(i64::MAX),
                None => i64::MAX,
            };
            let mut stmt = c.prepare(
                "SELECT proto FROM messages WHERE thread_id = ?1 AND ts_ms < ?2 AND deleted = 0
                 ORDER BY ts_ms DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![thread_id, before_ts, limit as i64 + 1], |r| r.get::<_, Vec<u8>>(0))?;
            let mut out = Vec::new();
            for blob in rows {
                out.push(zl_proto::decode::<Message>(&blob?)?);
            }
            let has_more = out.len() > limit;
            out.truncate(limit);
            out.reverse();
            Ok((out, has_more))
        })
    }

    /// Full upstream message (for quoting it in a reply).
    pub fn chat_json(&self, msg_id: &str) -> Result<Option<String>> {
        self.with(|c| {
            Ok(c.query_row("SELECT chat_json FROM messages WHERE msg_id = ?1", [msg_id], |r| r.get(0))
                .optional()?)
        })
    }

    // -- sends -------------------------------------------------------------------------------

    pub fn sent_msg_id(&self, client_msg_id: &str) -> Result<Option<String>> {
        self.with(|c| {
            Ok(c.query_row("SELECT msg_id FROM sent WHERE client_msg_id = ?1", [client_msg_id], |r| r.get(0))
                .optional()?)
        })
    }

    pub fn record_sent(&self, client_msg_id: &str, msg_id: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT OR IGNORE INTO sent (client_msg_id, msg_id, created_ms) VALUES (?1, ?2, ?3)",
                params![client_msg_id, msg_id, now_ms()],
            )?;
            Ok(())
        })
    }

    // -- v2: threads -------------------------------------------------------------------------

    pub fn thread(&self, thread_id: &str) -> Result<Option<ThreadSummary>> {
        self.with(|c| {
            Ok(c.query_row(&format!("SELECT {THREAD_COLS} FROM threads WHERE thread_id = ?1"), [thread_id], thread_row)
                .optional()?)
        })
    }

    /// Set `pinned`, `muted`, `archived` or `hidden`; returns whether the value changed.
    pub fn set_thread_flag(&self, thread_id: &str, flag: &str, value: bool) -> Result<bool> {
        anyhow::ensure!(matches!(flag, "pinned" | "muted" | "archived" | "hidden"), "cờ không hợp lệ: {flag}");
        self.with(|c| {
            Ok(c.execute(
                &format!("UPDATE threads SET {flag} = ?2 WHERE thread_id = ?1 AND {flag} <> ?2"),
                params![thread_id, value],
            )? > 0)
        })
    }

    pub fn set_unread(&self, thread_id: &str, unread: u32) -> Result<()> {
        self.with(|c| {
            c.execute("UPDATE threads SET unread = ?2 WHERE thread_id = ?1", params![thread_id, unread])?;
            Ok(())
        })
    }

    pub fn archived_threads(&self) -> Result<Vec<String>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT thread_id FROM threads WHERE archived = 1 AND hidden = 0")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// `(id, is_group, pinned, muted, avatar_url)` of every thread, for syncing with Zalo.
    pub fn thread_flags(&self) -> Result<Vec<(String, bool, bool, bool, Option<String>)>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT thread_id, is_group, pinned, muted, avatar_url FROM threads")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Create a thread with no messages yet (new chat from contacts); keeps an existing one.
    pub fn ensure_thread(&self, thread_id: &str, name: &str, is_group: bool, avatar: Option<&str>) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO threads (thread_id, name, is_group, last_ts_ms, avatar_url) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(thread_id) DO UPDATE SET hidden = 0,
                     name = CASE WHEN threads.name = '' THEN excluded.name ELSE threads.name END,
                     avatar_url = COALESCE(threads.avatar_url, excluded.avatar_url),
                     last_ts_ms = MAX(threads.last_ts_ms, excluded.last_ts_ms)",
                params![thread_id, name, is_group, now_ms(), avatar],
            )?;
            Ok(())
        })
    }

    pub fn set_thread_profile(&self, thread_id: &str, name: Option<&str>, avatar: Option<&str>) -> Result<bool> {
        self.with(|c| {
            Ok(c.execute(
                "UPDATE threads SET name = COALESCE(?2, name), avatar_url = COALESCE(?3, avatar_url)
                 WHERE thread_id = ?1 AND (name IS NOT COALESCE(?2, name) OR avatar_url IS NOT COALESCE(?3, avatar_url))",
                params![thread_id, name.filter(|n| !n.is_empty()), avatar.filter(|a| !a.is_empty())],
            )? > 0)
        })
    }

    // -- v2: messages ------------------------------------------------------------------------

    /// `(msg_id, thread_id, chat_json)` of visible messages that are really recalls.
    pub fn undo_messages(&self) -> Result<Vec<(String, String, String)>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT msg_id, thread_id, chat_json FROM messages
                 WHERE deleted = 0 AND chat_json LIKE '%\"msgType\":\"chat.undo\"%'",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Stored call log entries (`recommened.calltime` / `misscall`): msg id, its client view, and
    /// the upstream JSON, to re-derive bodies stored before calls were modelled.
    /// `(proto, chat_json)` of stored group poll events.
    pub fn poll_messages(&self) -> Result<Vec<(Message, String)>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT proto, chat_json FROM messages WHERE chat_json LIKE '%group.poll%'")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                let (blob, json) = row?;
                if let Ok(m) = zl_proto::decode::<Message>(&blob) {
                    out.push((m, json));
                }
            }
            Ok(out)
        })
    }

    pub fn call_log_messages(&self) -> Result<Vec<(Message, String)>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT proto, chat_json FROM messages WHERE chat_json LIKE '%recommened.%'
                   AND (chat_json LIKE '%recommened.calltime%' OR chat_json LIKE '%recommened.misscall%'
                        OR chat_json LIKE '%recommened.calling%' OR chat_json LIKE '%recommened.receivecall%')",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                let (blob, json) = row?;
                if let Ok(m) = zl_proto::decode::<Message>(&blob) {
                    out.push((m, json));
                }
            }
            Ok(out)
        })
    }

    /// Stored contact cards (to convert the ones saved as links).
    pub fn contact_card_messages(&self) -> Result<Vec<(Message, String)>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT proto, chat_json FROM messages WHERE chat_json LIKE '%recommened.user%'")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                let (blob, json) = row?;
                if let Ok(m) = zl_proto::decode::<Message>(&blob) {
                    out.push((m, json));
                }
            }
            Ok(out)
        })
    }

    pub fn delete_for_me(&self, msg_id: &str) -> Result<bool> {
        self.with(|c| Ok(c.execute("UPDATE messages SET deleted = 1 WHERE msg_id = ?1 AND deleted = 0", [msg_id])? > 0))
    }

    /// Messages whose folded text contains every word of `query`, newest first.
    pub fn search(&self, query: &str, thread: Option<&str>, limit: usize) -> Result<Vec<Message>> {
        let words: Vec<String> = zl_proto::fold(query).split_whitespace().map(str::to_string).collect();
        if words.is_empty() {
            return Ok(vec![]);
        }
        self.with(|c| {
            let mut sql = String::from("SELECT proto FROM messages WHERE deleted = 0");
            let mut args: Vec<String> = Vec::new();
            for w in &words {
                args.push(format!("%{}%", w.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
                sql.push_str(&format!(" AND search_text LIKE ?{} ESCAPE '\\'", args.len()));
            }
            if let Some(t) = thread {
                args.push(t.to_string());
                sql.push_str(&format!(" AND thread_id = ?{}", args.len()));
            }
            sql.push_str(&format!(" ORDER BY ts_ms DESC LIMIT {}", limit.min(500)));
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| r.get::<_, Vec<u8>>(0))?;
            let mut out = Vec::new();
            for blob in rows {
                out.push(zl_proto::decode::<Message>(&blob?)?);
            }
            Ok(out)
        })
    }

    /// Record a reaction event once (Zalo replays its queues); false when already applied.
    pub fn reaction_event_new(&self, event_id: &str) -> Result<bool> {
        if event_id.is_empty() {
            return Ok(true);
        }
        self.with(|c| {
            Ok(c.execute("INSERT OR IGNORE INTO reaction_events (event_id, ts_ms) VALUES (?1, ?2)", params![event_id, now_ms()])?
                == 1)
        })
    }

    /// Apply one person's reaction (`None` clears it) to a stored message; returns the updated
    /// message when it is known.
    pub fn apply_reaction(&self, msg_id: &str, uid: &str, reaction: Option<&str>, mine: bool) -> Result<Option<Message>> {
        self.with(|c| {
            let tx = c.transaction()?;
            let blob: Option<Vec<u8>> =
                tx.query_row("SELECT proto FROM messages WHERE msg_id = ?1", [msg_id], |r| r.get(0)).optional()?;
            let Some(blob) = blob else { return Ok(None) };
            let mut msg: Message = zl_proto::decode(&blob)?;
            let prev: Option<String> = tx
                .query_row("SELECT reaction FROM reactors WHERE msg_id = ?1 AND uid = ?2", params![msg_id, uid], |r| r.get(0))
                .optional()?;
            if prev.as_deref() == reaction {
                return Ok(None);
            }
            if let Some(p) = &prev {
                if let Some(rc) = msg.reactions.iter_mut().find(|rc| &rc.reaction == p) {
                    rc.count = rc.count.saturating_sub(1);
                    if mine {
                        rc.mine = false;
                    }
                }
                msg.reactions.retain(|rc| rc.count > 0);
            }
            match reaction {
                Some(r) => {
                    match msg.reactions.iter_mut().find(|rc| rc.reaction == r) {
                        Some(rc) => {
                            rc.count += 1;
                            rc.mine |= mine;
                        }
                        None => msg.reactions.push(zl_proto::ReactionCount { reaction: r.to_string(), count: 1, mine }),
                    }
                    tx.execute(
                        "INSERT INTO reactors (msg_id, uid, reaction) VALUES (?1, ?2, ?3)
                         ON CONFLICT(msg_id, uid) DO UPDATE SET reaction = excluded.reaction",
                        params![msg_id, uid, r],
                    )?;
                }
                None => {
                    tx.execute("DELETE FROM reactors WHERE msg_id = ?1 AND uid = ?2", params![msg_id, uid])?;
                }
            }
            tx.execute("UPDATE messages SET proto = ?2 WHERE msg_id = ?1", params![msg_id, zl_proto::encode(&msg)?])?;
            tx.commit()?;
            Ok(Some(msg))
        })
    }

    // -- devices -----------------------------------------------------------------------------

    pub fn add_device(&self, name: &str, token_hash: &str) -> Result<i64> {
        self.with(|c| {
            c.execute(
                "INSERT INTO devices (name, token_hash, created_ms) VALUES (?1, ?2, ?3)",
                params![name, token_hash, now_ms()],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    pub fn devices(&self) -> Result<Vec<Device>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT id, name, created_ms, last_seen_ms FROM devices WHERE revoked = 0 ORDER BY id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(Device { id: r.get(0)?, name: r.get(1)?, created_ms: r.get(2)?, last_seen_ms: r.get(3)? })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn revoke_device(&self, id: i64) -> Result<bool> {
        self.with(|c| Ok(c.execute("UPDATE devices SET revoked = 1 WHERE id = ?1 AND revoked = 0", [id])? == 1))
    }

    /// Device id for a live token hash, touching `last_seen_ms`.
    pub fn authenticate_device(&self, token_hash: &str) -> Result<Option<i64>> {
        self.with(|c| {
            let id: Option<i64> = c
                .query_row(
                    "SELECT id FROM devices WHERE token_hash = ?1 AND revoked = 0",
                    [token_hash],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = id {
                c.execute("UPDATE devices SET last_seen_ms = ?1 WHERE id = ?2", params![now_ms(), id])?;
            }
            Ok(id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zl_proto::MessageBody;

    fn msg(id: &str, ts: i64) -> Message {
        Message {
            id: id.into(),
            thread: "t1".into(),
            sender: "u2".into(),
            sender_name: "An".into(),
            outgoing: false,
            ts_ms: ts,
            body: MessageBody::Text { text: format!("tin {id}"), mentions: vec![] },
            reply_to: None,
            reactions: vec![],
            recalled: false,
        }
    }

    fn thread() -> ThreadSummary {
        ThreadSummary {
            id: "t1".into(),
            name: "An".into(),
            is_group: false,
            avatar_media: None,
            last_msg_preview: "tin".into(),
            last_msg_ts_ms: 0,
            unread: 0,
            pinned: false,
            muted: false,
        }
    }

    #[test]
    fn duplicate_messages_get_one_event() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.record_message(&thread(), &msg("m1", 10), "{}").unwrap(), Some(1));
        assert_eq!(db.record_message(&thread(), &msg("m1", 10), "{}").unwrap(), None);
        assert_eq!(db.record_message(&thread(), &msg("m2", 20), "{}").unwrap(), Some(2));
        assert_eq!(db.last_seq().unwrap(), 2);
        let evs = db.events_after(1, 10).unwrap();
        assert_eq!(evs.len(), 1);
        assert!(matches!(&evs[0].1, Event::MessageNew(m) if m.id == "m2"));
        let t = &db.threads(0, 10).unwrap()[0];
        assert_eq!((t.unread, t.last_msg_ts_ms), (2, 20));
    }

    #[test]
    fn history_pages_backwards() {
        let db = Db::open_in_memory().unwrap();
        for i in 1..=5 {
            db.record_message(&thread(), &msg(&format!("m{i}"), i * 10), "{}").unwrap();
        }
        let (page, more) = db.history("t1", None, 2).unwrap();
        assert_eq!(page.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["m4", "m5"]);
        assert!(more);
        let (page, more) = db.history("t1", Some("m4"), 10).unwrap();
        assert_eq!(page.len(), 3);
        assert!(!more);
    }

    #[test]
    fn devices_authenticate_until_revoked() {
        let db = Db::open_in_memory().unwrap();
        let id = db.add_device("PC", "h1").unwrap();
        assert_eq!(db.authenticate_device("h1").unwrap(), Some(id));
        assert_eq!(db.authenticate_device("nope").unwrap(), None);
        assert!(db.revoke_device(id).unwrap());
        assert_eq!(db.authenticate_device("h1").unwrap(), None);
    }

    #[test]
    fn sent_dedup() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.sent_msg_id("c1").unwrap(), None);
        db.record_sent("c1", "m9").unwrap();
        assert_eq!(db.sent_msg_id("c1").unwrap().as_deref(), Some("m9"));
    }

    #[test]
    fn cursors_roundtrip() {
        let db = Db::open_in_memory().unwrap();
        db.insert_raw_frame(510, 1, "{}", Some(&serde_json::json!("123"))).unwrap();
        db.insert_raw_frame(510, 1, "{}", Some(&serde_json::json!("456"))).unwrap();
        db.insert_raw_frame(511, 1, "{}", Some(&serde_json::json!(789))).unwrap();
        let id = db.insert_raw_frame(501, 0, "{}", None).unwrap();
        assert_eq!(db.unparsed_frames().unwrap().len(), 4);
        db.mark_parsed(id).unwrap();
        assert_eq!(db.unparsed_frames().unwrap().len(), 3);
        let c = db.load_cursors().unwrap();
        assert_eq!(c[&(510, 1)], serde_json::json!("456"));
        assert_eq!(c[&(511, 1)], serde_json::json!(789));
    }

    #[test]
    fn media_queue_respects_metered_policy() {
        let db = Db::open_in_memory().unwrap();
        db.enqueue_media("m1", "original", "t", "Photo", "https://x/1", false, "Pending").unwrap();
        db.enqueue_media("m1", "thumb", "t", "Photo", "https://x/1t", false, "Pending").unwrap();
        assert!(!db.enqueue_media("m1", "thumb", "t", "Photo", "https://x/other", false, "Pending").unwrap(), "no duplicates");
        // Thumbnails go first; on a metered network only they are eligible.
        assert_eq!(db.next_media_job(true).unwrap().unwrap().role, "thumb");
        db.finish_media("m1", "thumb", "a/b.jpg", "image/jpeg", 10).unwrap();
        assert_eq!(db.next_media_job(true).unwrap(), None);
        assert_eq!(db.set_originals_waiting(true).unwrap(), vec!["m1".to_string()]);
        // Forcing one item (the user opened it) bypasses the policy.
        assert!(db.force_media("m1").unwrap());
        assert_eq!(db.next_media_job(true).unwrap().unwrap().role, "original");
        db.fail_media("m1", "original", "HTTP 404", Some("Expired"), 0).unwrap();
        assert_eq!(db.media_file("m1", "original").unwrap().unwrap().0, "Expired");
        assert_eq!(db.next_media_job(false).unwrap(), None);
    }

    #[test]
    fn mark_read_resets_unread_and_logs() {
        let db = Db::open_in_memory().unwrap();
        db.record_message(&thread(), &msg("m1", 10), "{}").unwrap();
        let seq = db.mark_read("t1", "m1").unwrap();
        assert_eq!(seq, 2);
        assert_eq!(db.threads(0, 1).unwrap()[0].unread, 0);
    }
}
