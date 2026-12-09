//! Storage for the extension features (`ext/`): one generic table of small JSON items by kind
//! (drafts, saved messages, group notes, scheduled sends, reminders, vanish settings, …), plus
//! the queries behind advanced search, group statistics and importing old history.

use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use zl_proto::Message;

use crate::db::{now_ms, search_text, Db};

/// One stored item of a feature.
#[derive(Debug, Clone)]
pub struct ExtItem {
    pub kind: String,
    pub id: String,
    pub json: String,
    /// When it is due (Unix ms; 0 = never).
    pub due_ms: i64,
}

/// Filters of an advanced search (`from:`, `in:`, `after:`, `before:`, `has:`).
#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    pub words: Vec<String>,
    pub thread: Option<String>,
    /// Folded part of the sender's display name.
    pub sender: Option<String>,
    pub after_ms: Option<i64>,
    pub before_ms: Option<i64>,
    /// "photo", "file", "link", "voice", "video".
    pub has: Option<String>,
    pub limit: usize,
}

impl Db {
    pub(crate) fn init_ext(&self) -> Result<()> {
        self.with(|c| {
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS ext_items (
                     kind TEXT NOT NULL,
                     id TEXT NOT NULL,
                     json TEXT NOT NULL,
                     due_ms INTEGER NOT NULL DEFAULT 0,
                     updated_ms INTEGER NOT NULL,
                     PRIMARY KEY (kind, id)
                 );
                 CREATE INDEX IF NOT EXISTS idx_ext_due ON ext_items(due_ms) WHERE due_ms > 0;",
            )?;
            Ok(())
        })
    }

    pub fn ext_put(&self, kind: &str, id: &str, json: &str, due_ms: i64) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO ext_items (kind, id, json, due_ms, updated_ms) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(kind, id) DO UPDATE SET json = excluded.json, due_ms = excluded.due_ms,
                     updated_ms = excluded.updated_ms",
                params![kind, id, json, due_ms, now_ms()],
            )?;
            Ok(())
        })
    }

    pub fn ext_get(&self, kind: &str, id: &str) -> Result<Option<String>> {
        self.with(|c| {
            Ok(c.query_row("SELECT json FROM ext_items WHERE kind = ?1 AND id = ?2", params![kind, id], |r| r.get(0))
                .optional()?)
        })
    }

    pub fn ext_delete(&self, kind: &str, id: &str) -> Result<bool> {
        self.with(|c| Ok(c.execute("DELETE FROM ext_items WHERE kind = ?1 AND id = ?2", params![kind, id])? > 0))
    }

    /// All items of a kind, newest change first.
    pub fn ext_list(&self, kind: &str) -> Result<Vec<ExtItem>> {
        self.with(|c| {
            let mut stmt =
                c.prepare("SELECT kind, id, json, due_ms FROM ext_items WHERE kind = ?1 ORDER BY updated_ms DESC")?;
            let rows = stmt.query_map([kind], |r| {
                Ok(ExtItem { kind: r.get(0)?, id: r.get(1)?, json: r.get(2)?, due_ms: r.get(3)? })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Items whose time has come (any kind).
    pub fn ext_due(&self, now: i64) -> Result<Vec<ExtItem>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT kind, id, json, due_ms FROM ext_items WHERE due_ms > 0 AND due_ms <= ?1 ORDER BY due_ms",
            )?;
            let rows = stmt.query_map([now], |r| {
                Ok(ExtItem { kind: r.get(0)?, id: r.get(1)?, json: r.get(2)?, due_ms: r.get(3)? })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Advanced search: every word, plus the optional filters; newest first.
    pub fn search_filtered(&self, f: &SearchFilter) -> Result<Vec<Message>> {
        self.with(|c| {
            let mut sql = String::from("SELECT proto FROM messages WHERE deleted = 0");
            let mut args: Vec<rusqlite::types::Value> = Vec::new();
            let like = |w: &str| format!("%{}%", w.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
            for w in &f.words {
                args.push(like(w).into());
                sql.push_str(&format!(" AND search_text LIKE ?{} ESCAPE '\\'", args.len()));
            }
            if let Some(t) = &f.thread {
                args.push(t.clone().into());
                sql.push_str(&format!(" AND thread_id = ?{}", args.len()));
            }
            if let Some(a) = f.after_ms {
                args.push(a.into());
                sql.push_str(&format!(" AND ts_ms >= ?{}", args.len()));
            }
            if let Some(b) = f.before_ms {
                args.push(b.into());
                sql.push_str(&format!(" AND ts_ms < ?{}", args.len()));
            }
            // Sender and attachment kind are checked on the decoded message (cheap enough for
            // the few thousand rows the other filters leave).
            sql.push_str(" ORDER BY ts_ms DESC LIMIT 5000");
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| r.get::<_, Vec<u8>>(0))?;
            let mut out = Vec::new();
            for blob in rows {
                let m: Message = zl_proto::decode(&blob?)?;
                if let Some(s) = &f.sender {
                    if !zl_proto::fold(&m.sender_name).contains(s.as_str()) {
                        continue;
                    }
                }
                if let Some(h) = &f.has {
                    if !has_kind(&m, h) {
                        continue;
                    }
                }
                out.push(m);
                if out.len() >= f.limit.clamp(1, 500) {
                    break;
                }
            }
            Ok(out)
        })
    }

    /// Messages of a thread since `since_ms`: (sender name, outgoing, ts_ms, text length).
    pub fn thread_activity(&self, thread: &str, since_ms: i64) -> Result<Vec<(String, bool, i64, usize)>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT proto FROM messages WHERE thread_id = ?1 AND ts_ms >= ?2 AND deleted = 0 ORDER BY ts_ms",
            )?;
            let rows = stmt.query_map(params![thread, since_ms], |r| r.get::<_, Vec<u8>>(0))?;
            let mut out = Vec::new();
            for blob in rows {
                let m: Message = zl_proto::decode(&blob?)?;
                out.push((m.sender_name.clone(), m.outgoing, m.ts_ms, search_text(&m).chars().count()));
            }
            Ok(out)
        })
    }

    /// The latest messages of a thread, oldest first (for AI summaries and replies).
    pub fn recent_messages(&self, thread: &str, limit: usize) -> Result<Vec<Message>> {
        let (mut msgs, _) = self.history(thread, None, limit)?;
        msgs.sort_by_key(|m| m.ts_ms);
        Ok(msgs)
    }

    /// Store an old message (history import) without touching unread counts or the event log;
    /// clients see it when they load history. Returns whether it was new.
    pub fn import_message(&self, msg: &Message, chat_json: &str) -> Result<bool> {
        let proto = zl_proto::encode(msg)?;
        self.with(|c| {
            Ok(c.execute(
                "INSERT OR IGNORE INTO messages (msg_id, thread_id, ts_ms, outgoing, chat_json, proto, search_text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![msg.id, msg.thread, msg.ts_ms, msg.outgoing, chat_json, proto, search_text(msg)],
            )? == 1)
        })
    }

    /// Ids of the oldest stored message of a thread.
    pub fn oldest_message(&self, thread: &str) -> Result<Option<(String, i64)>> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT msg_id, ts_ms FROM messages WHERE thread_id = ?1 ORDER BY ts_ms ASC LIMIT 1",
                [thread],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })
    }

    /// Messages of a thread sent in `[since_ms, before_ms)` that are still shown (vanish).
    pub fn visible_between(&self, thread: &str, since_ms: i64, before_ms: i64) -> Result<Vec<String>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT msg_id FROM messages WHERE thread_id = ?1 AND ts_ms >= ?2 AND ts_ms < ?3 AND deleted = 0",
            )?;
            let rows = stmt.query_map(params![thread, since_ms, before_ms], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
}

fn has_kind(m: &Message, has: &str) -> bool {
    use zl_proto::{MediaKind, MessageBody};
    match (&m.body, has) {
        (MessageBody::Link { .. }, "link") => true,
        (MessageBody::Text { text, .. }, "link") => text.contains("http://") || text.contains("https://"),
        (MessageBody::Media { items, .. }, h) => items.iter().any(|i| {
            matches!(
                (i.kind, h),
                (MediaKind::Photo | MediaKind::Gif, "photo")
                    | (MediaKind::File, "file")
                    | (MediaKind::Voice, "voice")
                    | (MediaKind::Video, "video")
            )
        }),
        _ => false,
    }
}
