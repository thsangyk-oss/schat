//! Importing Zalo PC's own message history (feature "pcimport"). The Windows app uploads the
//! files of Zalo PC's data folder (`ZaloData/Database/_production/<uid>/Core/{Index.db,
//! Message/*.db}` and `Partitions/zalo/Local Storage/leveldb/*`); here they are decrypted
//! (SQLCipher v4; the key is Zalo's default or recovered from Local Storage), read and stored as
//! old messages (no unread counts, no events).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::{info, warn};
use zalo_core::chat::ChatMessage;
use zalo_core::message_model::MessageKind;
use zl_proto::{Message, MessageBody};

use super::{args, bad, push};
use crate::send::{upload_path, ApiResult, Sender, UPLOAD_DIR};

const DEFAULT_KEY: &str = "de039414865b856ea650d3305b1f387f";

/// `pcimport.run {files: [{upload_id, path}]}` → `{threads, messages}` (also pushed as the
/// `pcimport.done` event; big imports take a while).
pub async fn run(sender: &Sender, a: &Value) -> ApiResult<Value> {
    #[derive(Deserialize)]
    struct F {
        upload_id: String,
        path: String,
    }
    #[derive(Deserialize)]
    struct R {
        files: Vec<F>,
    }
    let r: R = args(a)?;
    if r.files.is_empty() {
        return Err(bad("không có tệp nào"));
    }
    let root = PathBuf::from(UPLOAD_DIR).join(format!("pcimport-{}", uuid::Uuid::new_v4().simple()));
    for f in &r.files {
        let rel = safe_rel(&f.path).ok_or_else(|| bad(format!("đường dẫn không hợp lệ: {}", f.path)))?;
        let src = upload_path(Path::new(UPLOAD_DIR), &f.upload_id).ok_or(zl_proto::ApiError::NotFound)?;
        let dst = root.join(rel);
        if let Some(d) = dst.parent() {
            std::fs::create_dir_all(d).map_err(|e| bad(e.to_string()))?;
        }
        std::fs::rename(&src, &dst).map_err(|e| bad(e.to_string()))?;
        if let Some(d) = src.parent() {
            let _ = std::fs::remove_dir_all(d);
        }
    }
    let me = sender.account.view().uin.unwrap_or_default();
    let scan_root = root.clone();
    let threads = tokio::task::spawn_blocking(move || scan(&scan_root, &me)).await.map_err(|e| bad(e.to_string()))?;
    let _ = std::fs::remove_dir_all(&root);
    let threads = threads.map_err(|e| bad(format!("{e:#}")))?;
    let (mut n_threads, mut n_msgs) = (0usize, 0usize);
    for (tid, name, is_group, msgs) in threads {
        if msgs.is_empty() {
            continue;
        }
        let (t, nm) = (tid.clone(), name.clone());
        let added = sender
            .hub
            .db
            .run(move |db| {
                db.ensure_thread(&t, &nm, is_group, None)?;
                let mut added = 0;
                for (m, j) in &msgs {
                    if db.import_message(m, j)? {
                        added += 1;
                    }
                }
                Ok(added)
            })
            .await
            .map_err(crate::send::internal)?;
        if added > 0 {
            n_threads += 1;
            n_msgs += added;
        }
    }
    info!("nhập lịch sử Zalo PC: {n_msgs} tin mới trong {n_threads} hội thoại");
    let out = json!({ "threads": n_threads, "messages": n_msgs });
    push(sender, "pcimport.done", out.clone()).await;
    Ok(out)
}

/// A relative path from the app: plain components only.
fn safe_rel(p: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.split(['/', '\\']) {
        if c.is_empty() || c == "." || c == ".." || c.contains(':') || c.starts_with('~') {
            if c.is_empty() {
                continue;
            }
            return None;
        }
        out.push(c);
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

type Imported = Vec<(String, String, bool, Vec<(Message, String)>)>;

/// Decrypt and read everything under `root`.
fn scan(root: &Path, me: &str) -> Result<Imported> {
    let mut key = recover_zalo_localstorage_key(root);
    if key.is_empty() {
        key = DEFAULT_KEY.to_string();
    }
    let mut message_dirs = Vec::new();
    let mut index_files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root.join("Database").join("_production")) {
        for e in entries.flatten() {
            let p = e.path();
            if p.join("Core").join("Message").is_dir() {
                message_dirs.push(p.join("Core").join("Message"));
            }
            if p.join("Core").join("Index.db").is_file() {
                index_files.push(p.join("Core").join("Index.db"));
            }
        }
    }
    if message_dirs.is_empty() {
        anyhow::bail!("Không thấy thư mục Database/_production/*/Core/Message trong dữ liệu Zalo PC");
    }
    let tmp = root.join("_dec");
    std::fs::create_dir_all(&tmp)?;
    let mut names: HashMap<String, (String, bool)> = HashMap::new();
    for idx in index_files {
        if let Some(conn) = open_decrypted(&idx, &key, &tmp.join("index.db")) {
            let _ = query_names_from_index_db(&conn, &mut names);
        }
    }
    let mut out = Vec::new();
    for dir in message_dirs {
        for e in std::fs::read_dir(dir)?.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("db") {
                continue;
            }
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
            let Some(conn) = open_decrypted(&p, &key, &tmp.join(format!("m_{stem}.db"))) else {
                warn!("không giải mã được {stem}.db");
                continue;
            };
            let is_group = stem.starts_with('g') || names.get(&stem).is_some_and(|n| n.1);
            let thread = stem.trim_start_matches('g').to_string();
            let name = names.get(&stem).or_else(|| names.get(&thread)).map(|n| n.0.clone()).unwrap_or_default();
            match read_messages(&conn, &thread, &name, &key, me) {
                Ok(msgs) => out.push((thread, name, is_group, msgs)),
                Err(e) => warn!("đọc {stem}.db lỗi: {e:#}"),
            }
        }
    }
    Ok(out)
}

fn open_decrypted(src: &Path, key: &str, dst: &Path) -> Option<Connection> {
    let bytes = std::fs::read(src).ok()?;
    let plain = decrypt_sqlcipher_bytes(&bytes, key.as_bytes()).or_else(|| decrypt_sqlcipher_bytes(&bytes, DEFAULT_KEY.as_bytes()))?;
    std::fs::write(dst, plain).ok()?;
    Connection::open(dst).ok()
}

fn read_messages(conn: &Connection, thread: &str, thread_name: &str, key: &str, me: &str) -> Result<Vec<(Message, String)>> {
    let mut stmt = conn.prepare(
        "SELECT msgId, cliMsgId, fromUid, dName, msgType, sendDttm, message FROM message ORDER BY CAST(sendDttm AS INTEGER) ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0).unwrap_or_default(),
            r.get::<_, String>(1).unwrap_or_default(),
            r.get::<_, String>(2).unwrap_or_default(),
            r.get::<_, String>(3).unwrap_or_default(),
            r.get::<_, i64>(4).unwrap_or(1),
            r.get::<_, String>(5).unwrap_or_default(),
            r.get::<_, String>(6).unwrap_or_default(),
        ))
    })?;
    let mut out = Vec::new();
    for (msg_id, cli_id, from, dname, mtype, dttm, raw) in rows.flatten() {
        let id = if msg_id.is_empty() { cli_id } else { msg_id };
        if id.is_empty() {
            continue;
        }
        let outgoing = from == "0" || from.is_empty() || from == me;
        let ts_ms = crate::convert::normalize_ts_ms(dttm.parse().unwrap_or(0));
        let (text, meta) = decode_zalo_cipher_payload_with_meta(&raw, key, mtype);
        let label = match mtype {
            2 => "[Hình ảnh] ",
            4 => "[Nhãn dán] ",
            18 => "[Video] ",
            19 => "[Tệp] ",
            _ => "",
        };
        let body = match meta.get("link_url").and_then(Value::as_str) {
            Some(url) if mtype == 6 => MessageBody::Link {
                url: url.to_string(),
                title: meta.get("link_title").and_then(Value::as_str).unwrap_or("").to_string(),
                description: meta.get("link_desc").and_then(Value::as_str).unwrap_or("").to_string(),
                thumb_media: None,
            },
            _ => MessageBody::Text { text: format!("{label}{text}").trim().to_string(), mentions: vec![] },
        };
        let sender_name = if !dname.is_empty() {
            dname
        } else if outgoing {
            "Tôi".to_string()
        } else {
            thread_name.to_string()
        };
        let msg = Message {
            id: id.clone(),
            thread: thread.to_string(),
            sender: from.clone(),
            sender_name: sender_name.clone(),
            outgoing,
            ts_ms,
            body,
            reply_to: None,
            reactions: vec![],
            recalled: false,
        };
        let chat = ChatMessage {
            id,
            text,
            ts: ts_ms,
            sender: sender_name,
            is_outgoing: outgoing,
            kind: MessageKind::Text,
            ..Default::default()
        };
        out.push((msg, serde_json::to_string(&chat)?));
    }
    Ok(out)
}

// -- from ctdozlite's store.rs (Zalo PC database format) ----------------------------------------

/// Decrypt SQLCipher v4 database pages with 80-byte reserve, 4096 page size, SHA-512 256k iterations.
pub fn decrypt_sqlcipher_bytes(bytes: &[u8], passphrase: &[u8]) -> Option<Vec<u8>> {
    use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, KeyIvInit};

    type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;

    if bytes.len() < 4096 {
        return None;
    }
    if bytes.starts_with(b"SQLite format 3\x00") {
        return Some(bytes.to_vec());
    }

    let salt = &bytes[0..16];
    // PBKDF2-HMAC-SHA512 256000 iterations -> 32-byte key
    let mut derived_key = [0u8; 32];
    pbkdf2_hmac_sha512(passphrase, salt, 256000, &mut derived_key);

    let page_size = 4096;
    let reserve = 80;
    let num_pages = bytes.len() / page_size;
    if num_pages == 0 {
        return None;
    }

    let mut out = Vec::with_capacity(bytes.len());
    for p in 0..num_pages {
        let page = &bytes[p * page_size..(p + 1) * page_size];
        let iv = &page[page_size - reserve..page_size - reserve + 16];
        let mut dec_buf;
        if p == 0 {
            dec_buf = page[16..page_size - reserve].to_vec();
            let decryptor = Aes256CbcDec::new((&derived_key).into(), iv.into());
            if decryptor
                .decrypt_padded_mut::<NoPadding>(&mut dec_buf)
                .is_err()
            {
                return None;
            }
            // Check SQLite magic page size (offset 0..2 in decrypted buffer)
            if dec_buf.len() < 16 || dec_buf[0] != 0x10 || dec_buf[1] != 0x00 {
                return None;
            }
            out.extend_from_slice(b"SQLite format 3\x00");
            out.extend_from_slice(&dec_buf);
            out.extend(std::iter::repeat(0u8).take(reserve));
        } else {
            dec_buf = page[0..page_size - reserve].to_vec();
            let decryptor = Aes256CbcDec::new((&derived_key).into(), iv.into());
            if decryptor
                .decrypt_padded_mut::<NoPadding>(&mut dec_buf)
                .is_err()
            {
                return None;
            }
            out.extend_from_slice(&dec_buf);
            out.extend(std::iter::repeat(0u8).take(reserve));
        }
    }
    Some(out)
}

fn pbkdf2_hmac_sha512(password: &[u8], salt: &[u8], iterations: u32, output: &mut [u8]) {
    use sha2::{Digest, Sha512};
    let mut k = [0u8; 128];
    if password.len() > 128 {
        let h = Sha512::digest(password);
        k[..64].copy_from_slice(&h);
    } else {
        k[..password.len()].copy_from_slice(password);
    }
    let mut i_pad = [0x36u8; 128];
    let mut o_pad = [0x5cu8; 128];
    for i in 0..128 {
        i_pad[i] ^= k[i];
        o_pad[i] ^= k[i];
    }
    let mut base_inner = Sha512::new();
    base_inner.update(&i_pad);
    let mut base_outer = Sha512::new();
    base_outer.update(&o_pad);

    let hmac = |data: &[u8]| -> [u8; 64] {
        let mut inner = base_inner.clone();
        inner.update(data);
        let inner_hash = inner.finalize();

        let mut outer = base_outer.clone();
        outer.update(&inner_hash);
        let mut res = [0u8; 64];
        res.copy_from_slice(&outer.finalize());
        res
    };

    let mut salt_and_i = Vec::with_capacity(salt.len() + 4);
    salt_and_i.extend_from_slice(salt);
    salt_and_i.extend_from_slice(&1u32.to_be_bytes());

    let mut u = hmac(&salt_and_i);
    let mut t = u;

    for _ in 1..iterations {
        u = hmac(&u);
        for j in 0..64 {
            t[j] ^= u[j];
        }
    }
    let len = output.len().min(64);
    output[..len].copy_from_slice(&t[..len]);
}

/// Recover the 32-character XOR key from LevelDB in `Partitions/zalo/Local Storage/leveldb`.
pub fn recover_zalo_localstorage_key(base_dir: &std::path::Path) -> String {
    let cand_dirs = vec![base_dir
        .join("Partitions")
        .join("zalo")
        .join("Local Storage")
        .join("leveldb")];

    let mut key = vec![None; 32];
    let u_pat = "z_ecrp_"
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect::<Vec<u8>>();

    for ldb_dir in cand_dirs {
        let Ok(entries) = std::fs::read_dir(ldb_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or_default();
            if ext != "ldb" && ext != "log" {
                continue;
            }
            let Ok(b) = std::fs::read(&p) else {
                continue;
            };
            let mut pos = 0;
            while let Some(rel) = b[pos..]
                .windows(u_pat.len())
                .position(|w| w == u_pat.as_slice())
            {
                let idx = pos + rel + u_pat.len();
                pos = idx;
                let mut chars = Vec::new();
                for i in (0..64).step_by(2) {
                    if idx + i + 1 < b.len() {
                        chars.push((b[idx + i] as u16 | ((b[idx + i + 1] as u16) << 8)) as u32);
                    }
                }
                if chars.len() >= 32 {
                    let prefix = b"{\"version\":";
                    let cand: Vec<u32> = chars
                        .iter()
                        .take(prefix.len())
                        .zip(prefix.iter())
                        .map(|(c, p)| c ^ (*p as u32))
                        .collect();
                    if cand.iter().all(|x| (*x as u8 as char).is_ascii_hexdigit()) {
                        for (i, v) in cand.iter().enumerate() {
                            key[i] = Some(*v as u8 as char);
                        }
                        let suffix = b",\"list_recent\":[{\"";
                        if chars.len() >= 14 + suffix.len() {
                            let cand2: Vec<u32> = chars[14..14 + suffix.len()]
                                .iter()
                                .zip(suffix.iter())
                                .map(|(c, p)| c ^ (*p as u32))
                                .collect();
                            if cand2.iter().all(|x| (*x as u8 as char).is_ascii_hexdigit()) {
                                for (i, v) in cand2.iter().enumerate() {
                                    key[14 + i] = Some(*v as u8 as char);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut full_key = String::new();
    for k in key {
        match k {
            Some(c) => full_key.push(c),
            None => return "de039414865b856ea650d3305b1f387f".to_string(),
        }
    }
    full_key
}

/// Attempt to query contact & group display names from a decrypted `Index.db`.
fn query_names_from_index_db(
    conn: &Connection,
    out: &mut std::collections::HashMap<String, (String, bool)>,
) -> Result<()> {
    if let Ok(mut stmt) = conn.prepare("SELECT userId, displayName, zaloName FROM friends_info") {
        let rows = stmt.query_map([], |r| {
            let uid: String = r.get(0)?;
            let dname: String = r.get(1).unwrap_or_default();
            let zname: String = r.get(2).unwrap_or_default();
            let name = if !dname.trim().is_empty() {
                dname
            } else {
                zname
            };
            Ok((uid, name))
        })?;
        for r in rows.flatten() {
            if !r.0.is_empty() && !r.1.is_empty() {
                out.insert(r.0, (r.1, false));
            }
        }
    }
    if let Ok(mut stmt) = conn.prepare("SELECT userId, displayName, zaloName FROM friend") {
        let rows = stmt.query_map([], |r| {
            let uid: String = r.get(0)?;
            let dname: String = r.get(1).unwrap_or_default();
            let zname: String = r.get(2).unwrap_or_default();
            let name = if !dname.trim().is_empty() {
                dname
            } else {
                zname
            };
            Ok((uid, name))
        })?;
        for r in rows.flatten() {
            if !r.0.is_empty() && !r.1.is_empty() {
                out.insert(r.0, (r.1, false));
            }
        }
    }
    if let Ok(mut stmt) = conn.prepare("SELECT userId, displayName FROM [group]") {
        let rows = stmt.query_map([], |r| {
            let uid: String = r.get(0)?;
            let dname: String = r.get(1).unwrap_or_default();
            Ok((uid, dname))
        })?;
        for r in rows.flatten() {
            if !r.0.is_empty() && !r.1.is_empty() {
                let mut gid = r.0.clone();
                out.insert(gid.clone(), (r.1.clone(), true));
                if !gid.starts_with('g') {
                    gid.insert(0, 'g');
                    out.insert(gid, (r.1, true));
                }
            }
        }
    }
    Ok(())
}

fn decode_zalo_cipher_payload_with_meta(
    raw: &str,
    key: &str,
    mtype: i64,
) -> (String, serde_json::Map<String, serde_json::Value>) {
    if raw.is_empty() || key.is_empty() {
        return (raw.to_string(), serde_json::Map::new());
    }
    let s = if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) {
        if let Some(st) = val.as_str() {
            st.to_string()
        } else {
            raw.to_string()
        }
    } else {
        raw.to_string()
    };
    let key_chars: Vec<char> = key.chars().collect();
    let k_len = key_chars.len();
    let xored: String = s
        .chars()
        .enumerate()
        .map(|(i, c)| {
            let k = key_chars[i % k_len] as u32;
            let code = c as u32 ^ k;
            char::from_u32(code).unwrap_or(c)
        })
        .collect();
    extract_zalo_message_text_and_meta(&xored, mtype)
}

fn extract_zalo_message_text_and_meta(
    xored: &str,
    mtype: i64,
) -> (String, serde_json::Map<String, serde_json::Value>) {
    let mut meta = serde_json::Map::new();
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(xored) {
        if let Some(inner) = val.as_str() {
            return (inner.to_string(), meta);
        }
        if let Some(arr) = val.as_array() {
            for item in arr {
                let title = item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_default();
                let desc = item
                    .get("description")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_default();
                let href = item
                    .get("href")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_default();
                let thumb = item
                    .get("thumb")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_default();
                if !title.is_empty() || !desc.is_empty() {
                    if !href.is_empty() {
                        meta.insert("link_url".into(), serde_json::json!(href));
                    }
                    if !title.is_empty() {
                        meta.insert("link_title".into(), serde_json::json!(title));
                    }
                    if !desc.is_empty() {
                        meta.insert("link_desc".into(), serde_json::json!(desc));
                    }
                    if !thumb.is_empty() {
                        meta.insert("link_thumb".into(), serde_json::json!(thumb));
                    }
                    let txt = if !title.is_empty() { title } else { desc };
                    return (txt.to_string(), meta);
                }
            }
        }
        if mtype == 4 || val.get("catId").is_some() {
            if let Some(sid) = val
                .get("id")
                .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
            {
                let cid = val
                    .get("catId")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                    .unwrap_or(0);
                let st = val
                    .get("type")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                    .unwrap_or(7);
                meta.insert("stickerId".into(), serde_json::json!(sid));
                meta.insert("cateId".into(), serde_json::json!(cid));
                meta.insert("type".into(), serde_json::json!(st));
                return ("[Nhãn dán]".to_string(), meta);
            }
        }
        // Photo (msgType == 2)
        if mtype == 2 || val.get("oriUrl").is_some() || val.get("thumbUrl").is_some() {
            let ori = jxl_to_jpg_url(
                val.get("oriUrl")
                    .or_else(|| val.get("normalUrl"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default(),
            );
            let thumb = jxl_to_jpg_url(
                val.get("thumbUrl")
                    .or_else(|| val.get("oriUrl"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default(),
            );
            let title = val
                .get("title")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("[Hình ảnh]");
            if !ori.is_empty() {
                meta.insert("link_url".into(), serde_json::json!(ori));
            }
            if !thumb.is_empty() {
                meta.insert("link_thumb".into(), serde_json::json!(thumb));
            }
            meta.insert("link_title".into(), serde_json::json!(title));
            meta.insert("link_src".into(), serde_json::json!("Hình ảnh Zalo"));
            return (title.to_string(), meta);
        }
        // Call bubble or link/file (msgType == 6, 18, 19)
        if let Some(action) = val.get("action").and_then(|v| v.as_str()) {
            if action == "recommened.calltime" {
                return ("📞 Cuộc gọi thoại/video".to_string(), meta);
            } else if action == "recommened.misscall" {
                return ("📞 Cuộc gọi nhỡ".to_string(), meta);
            }
        }
        let href = val.get("href").and_then(|v| v.as_str()).unwrap_or_default();
        let title = val
            .get("title")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty() && *s != "sendBubbleMessage")
            .unwrap_or_default();
        let desc = val
            .get("description")
            .or_else(|| val.get("desc"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty() && *s != "Cuộc gọi")
            .unwrap_or_default();
        let thumb = val
            .get("thumb")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if !href.is_empty() {
            meta.insert("link_url".into(), serde_json::json!(href));
        }
        if !title.is_empty() {
            meta.insert("link_title".into(), serde_json::json!(title));
        }
        if !desc.is_empty() {
            meta.insert("link_desc".into(), serde_json::json!(desc));
        }
        if !thumb.is_empty() {
            meta.insert("link_thumb".into(), serde_json::json!(thumb));
        }
        if !title.is_empty() {
            return (title.to_string(), meta);
        }
        if !desc.is_empty() {
            return (desc.to_string(), meta);
        }
        if !href.is_empty() {
            return (href.to_string(), meta);
        }
        if val.get("params").is_some() && val.get("childnumber").is_some() {
            return ("📢 Thông báo hệ thống Zalo".to_string(), meta);
        }
    }
    (xored.to_string(), meta)
}

/// Convert Zalo `.jxl` URLs (`/jxl/` ... `.jxl?jxlstatus=1`) to standard JPEG URLs (`/jpg/` ... `.jpg`)
/// matching `QWlH.toJPGUrl` in `compact-app-pc.js:8396800`.
pub fn jxl_to_jpg_url(url: &str) -> String {
    if !url.contains("/jxl/") || !url.contains(".jxl") {
        return url.to_string();
    }
    let without_flag = url
        .replace("?jxlstatus=1&", "?")
        .replace("&jxlstatus=1", "")
        .replace("?jxlstatus=1", "");
    if without_flag.contains("e2esession=") {
        return without_flag;
    }
    without_flag
        .replace("/jxl/", "/jpg/")
        .replace(".jxl", ".jpg")
}
