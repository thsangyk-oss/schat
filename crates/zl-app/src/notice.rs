//! Every message notification goes through `App::notice`: it keeps the latest lines of each
//! chat (so one notification shows several messages of a chat), honours "Tắt 1 giờ", and shows
//! it the way chosen in Settings → Kiểu thông báo trên máy tính (Windows): the Windows toast
//! (avatar, grouped under a Zalo/Telegram header, Trả lời / Đã đọc / Tắt 1 giờ), Schat's own
//! popup cards in a corner (popup.rs), or a ticker scrolling across the screen. Linux and
//! Android keep their system notification.

use std::collections::HashMap;

use zl_client_core::zl_proto::{Command, RespData};

#[cfg(not(windows))]
use crate::platform;
use crate::App;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Source {
    Zalo,
    Telegram,
    /// Schat itself: reminders, keyword alerts, the test notification.
    App,
}

impl Source {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Source::Zalo => "Zalo",
            Source::Telegram => "Telegram",
            Source::App => "Schat",
        }
    }
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn index(self) -> i32 {
        match self {
            Source::Zalo => 0,
            Source::Telegram => 1,
            Source::App => 2,
        }
    }
}

/// One message to tell the user about.
pub(crate) struct Notice {
    /// Its chat ("" for one that only brings Schat up).
    pub thread: String,
    pub source: Source,
    /// Chat name (with the topic for Telegram forums).
    pub chat: String,
    /// Who wrote it, in groups ("" in 1-1 chats).
    pub sender: String,
    pub text: String,
    pub silent: bool,
}

/// Windows notification sounds (`ms-winsoundevent:` / `PlaySound` aliases).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SOUNDS: &[(&str, &str)] = &[
    ("Mặc định", "Notification.Default"),
    ("Tin nhắn", "Notification.IM"),
    ("Thư", "Notification.Mail"),
    ("Nhắc việc", "Notification.Reminder"),
    ("SMS", "Notification.SMS"),
];

/// Lines of a chat kept for its notification.
const KEEP_LINES: usize = 3;
/// "Tắt 1 giờ".
#[cfg_attr(not(windows), allow(dead_code))]
const QUIET_MS: i64 = 3_600_000;

#[derive(Default)]
pub(crate) struct NoticeState {
    /// Latest lines and how many messages, by chat, until it is read.
    pub recent: HashMap<String, (Vec<String>, u32)>,
    /// Chats silenced from a notification, until (ms).
    pub quiet: HashMap<String, i64>,
    #[cfg(windows)]
    pub pop: crate::popup::PopupState,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// What a notification does with the user's answer.
#[cfg(windows)]
pub(crate) enum NoticeAction {
    Open(String),
    Reply(String, String),
    Read(String),
    Mute(String),
}

impl App {
    /// Tell the user about a message (the callers decided it is worth it).
    pub(crate) fn notice(&mut self, n: Notice) {
        let now = now_ms();
        self.notes.quiet.retain(|_, until| *until > now);
        if self.notes.quiet.contains_key(&n.thread) {
            return;
        }
        let line = if n.sender.is_empty() { n.text.clone() } else { format!("{}: {}", n.sender, n.text) };
        let (lines, count) = if n.thread.is_empty() {
            (vec![line], 1)
        } else {
            let group = self.settings.pc.group;
            let e = self.notes.recent.entry(n.thread.clone()).or_default();
            if !group {
                *e = Default::default();
            }
            e.0.push(line);
            if e.0.len() > KEEP_LINES {
                e.0.remove(0);
            }
            e.1 += 1;
            (e.0.clone(), e.1)
        };
        #[cfg(not(windows))]
        {
            let _ = count;
            let title = if n.source == Source::Telegram { format!("✈ {}", n.chat) } else { n.chat.clone() };
            platform::notify(&n.thread, &title, lines.last().map(String::as_str).unwrap_or(""), n.silent);
        }
        #[cfg(windows)]
        {
            let pc = self.settings.pc.clone();
            let sound_idx = if n.source == Source::Telegram { pc.sound_tg } else { pc.sound_zalo };
            let sound = SOUNDS.get(sound_idx as usize).map(|s| s.1).unwrap_or("Notification.Default");
            let can_reply = !n.thread.is_empty() && self.thread(&n.thread).is_some();
            match pc.style {
                0 => {
                    let label = n.source.label();
                    let attribution = if count > 1 { format!("{label} · {count} tin mới") } else { label.to_string() };
                    let avatar = self.notice_avatar_file(&n.thread);
                    crate::toast::show(crate::toast::Toast {
                        tag: n.thread.clone(),
                        title: n.chat.clone(),
                        lines,
                        attribution,
                        header: Some((label.to_lowercase(), label.to_string())),
                        avatar,
                        reply: can_reply,
                        buttons: can_reply,
                        silent: n.silent,
                        sound: sound.to_string(),
                    });
                }
                1 => {
                    self.popup_card(&n, lines.join("\n"), count, can_reply);
                    if !n.silent {
                        crate::popup::play_sound(sound);
                    }
                }
                _ => {
                    self.ticker_push(&n, lines.last().cloned().unwrap_or_default());
                    if !n.silent {
                        crate::popup::play_sound(sound);
                    }
                }
            }
        }
    }

    /// The chat was opened or read: forget its lines and take its notification away.
    pub(crate) fn notice_read(&mut self, thread: &str) {
        if self.notes.recent.remove(thread).is_none() {
            return;
        }
        #[cfg(windows)]
        {
            crate::toast::remove(thread);
            self.popup_remove(thread);
        }
    }

    /// Buttons of a notification (toast or popup).
    #[cfg(windows)]
    pub(crate) fn notice_action(&mut self, a: NoticeAction) {
        match a {
            NoticeAction::Open(thread) => {
                self.notice_read(&thread);
                self.open_from_notification(&thread);
            }
            NoticeAction::Reply(thread, text) => {
                let text = text.trim().to_string();
                if text.is_empty() {
                    self.open_from_notification(&thread);
                    return;
                }
                self.notice_read(&thread);
                if crate::tg::is_tg(&thread) {
                    self.tg_send_to(thread, text, false);
                } else {
                    self.reply_from_notification(thread, text);
                }
            }
            NoticeAction::Read(thread) => {
                self.notice_read(&thread);
                self.mark_thread_read(&thread);
            }
            NoticeAction::Mute(thread) => {
                self.notice_read(&thread);
                self.notes.quiet.insert(thread.clone(), now_ms() + QUIET_MS);
                let name = self.thread(&thread).map(|t| t.name.clone()).unwrap_or_default();
                self.toast(format!("Tắt thông báo {name} trong 1 giờ"));
            }
        }
    }

    /// Mark a whole chat read (Zalo or Telegram) without opening it.
    pub(crate) fn mark_thread_read(&mut self, thread: &str) {
        if crate::tg::is_tg(thread) {
            self.tg_mark_chat_read(crate::tg::base_of(thread));
            return;
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread) {
            t.unread = 0;
        }
        self.rebuild_threads();
        // Up to its newest message (the server knows it).
        let thread = thread.to_string();
        self.req(Command::LoadHistory { thread: thread.clone(), before: None, limit: 1 }, move |a, res| {
            if let Ok(RespData::History { messages, .. }) = res {
                if let Some(m) = messages.last() {
                    a.fire(Command::MarkRead { thread, up_to: m.id.clone() }, "");
                }
            }
        });
    }

    /// The chat's avatar as a PNG file for the Windows toast (written once per picture).
    #[cfg(windows)]
    fn notice_avatar_file(&mut self, thread: &str) -> Option<std::path::PathBuf> {
        let url = self.thread(thread)?.avatar_media.clone()?;
        let dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("zl-sv").join("avatars");
        let path = dir.join(format!("{:016x}.png", fnv(&url)));
        if path.exists() {
            return Some(path);
        }
        let img = self.img(&url, 128)?;
        let buf = img.to_rgba8()?;
        let rgba = image::RgbaImage::from_raw(buf.width(), buf.height(), buf.as_bytes().to_vec())?;
        std::fs::create_dir_all(&dir).ok()?;
        rgba.save_with_format(&path, image::ImageFormat::Png).ok()?;
        Some(path)
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}
