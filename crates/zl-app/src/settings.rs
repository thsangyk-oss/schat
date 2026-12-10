//! The Settings page: notification preferences (per device), pausing notifications, a test
//! notification, noticing when Windows/Android blocks our notifications (and helping to turn
//! them back on), and Windows autostart.

use std::time::Duration;

#[cfg(not(target_os = "android"))]
use slint::ComponentHandle;
use zl_client_core::zl_proto::{Message, MessageBody};

use crate::notice::{Notice, Source};
use crate::{platform, util, with_app, App};

/// How often to look whether the system blocks our notifications.
const BLOCK_CHECK_EVERY: Duration = Duration::from_secs(60);

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[derive(Default)]
pub(crate) struct SettingsUi {
    /// Android: the permission was already asked once (next "Bật" opens system settings).
    pub asked_permission: bool,
    pub timer: Option<slint::Timer>,
}

impl App {
    /// Push the stored preferences into the UI, and start watching for blocked notifications.
    pub(crate) fn init_settings_ui(&mut self) {
        self.show_settings();
        self.ui.set_autostart_available(cfg!(windows));
        #[cfg(windows)]
        self.ui.set_autostart(platform::autostart());
        self.check_notify_block();
        let t = slint::Timer::default();
        t.start(slint::TimerMode::Repeated, BLOCK_CHECK_EVERY, || {
            with_app(|a| {
                a.check_notify_block();
                a.show_settings(); // a pause may have run out
            })
        });
        self.prefs.timer = Some(t);
    }

    pub(crate) fn show_settings(&self) {
        let s = &self.settings;
        self.ui.set_notify_enabled(s.notify);
        self.ui.set_notify_preview(s.preview);
        self.ui.set_notify_sound(s.sound);
        self.ui.set_notify_focused(s.when_focused);
        self.ui.set_ring_short(s.ring_short);
        self.ui.set_notify_groups(s.groups as i32);
        let paused = if s.snooze_until > now_ms() { format!("Đang tạm tắt đến {}", util::clock(s.snooze_until)) } else { String::new() };
        self.ui.set_notify_paused(paused.into());
        self.ui.set_bubbles_available(cfg!(windows));
        self.ui.set_pc_notify_style(["Toast Windows", "Popup Schat", "Chữ chạy"][s.pc.style.min(2) as usize].into());
        self.ui.set_bubbles_on(s.bubbles);
        let n = s.bubble_threads.len();
        self.ui.set_bubbles_detail(
            if n == 0 { "Chuột phải vào hội thoại → Mở bong bóng chat".to_string() } else { format!("{n} hội thoại · nổi trên màn hình, kể cả khi Schat ẩn") }.into(),
        );
    }

    /// Whether the system shows our notifications; a reason when it does not.
    pub(crate) fn check_notify_block(&mut self) {
        let reason = if self.settings.notify { platform::notification_block() } else { None };
        self.ui.set_notify_block(reason.unwrap_or_default().into());
        self.ui.set_battery_ok(platform::battery_unrestricted());
    }

    /// A Settings row changed (`setting(key, value)` from the UI).
    pub(crate) fn on_setting(&mut self, key: &str, value: &str) {
        let on = value == "on";
        match key {
            "notify" => {
                self.settings.notify = on;
                #[cfg(target_os = "android")]
                if on {
                    platform::request_notification_permission();
                }
            }
            "preview" => self.settings.preview = on,
            "sound" => self.settings.sound = on,
            "focused" => self.settings.when_focused = on,
            "ring-short" => self.settings.ring_short = on,
            "groups" => {
                self.settings.groups = value.parse().unwrap_or(0).min(2);
                self.ui.set_sheet("".into());
            }
            "snooze" => {
                self.ui.set_sheet("".into());
                let mins: i64 = value.parse().unwrap_or(0);
                self.settings.snooze_until = match mins {
                    0 => 0,
                    // "until tomorrow morning": next 07:00 local time
                    -1 => util::next_local_time(7, 0),
                    m => now_ms() + m * 60_000,
                };
                if self.settings.snooze_until > 0 {
                    self.toast(format!("Tạm tắt thông báo đến {}", util::clock(self.settings.snooze_until)));
                } else {
                    self.toast("Đã bật lại thông báo".into());
                }
            }
            "test" => {
                self.check_notify_block();
                let block = self.ui.get_notify_block();
                self.notice_test();
                if !block.is_empty() {
                    self.toast(format!("Có thể bạn sẽ không thấy: {block}"));
                }
                return;
            }
            "fix" => {
                // Ask for the permission once; otherwise open the system's notification settings.
                if platform::can_request_notification_permission() && !self.prefs.asked_permission {
                    self.prefs.asked_permission = true;
                    platform::request_notification_permission();
                } else {
                    platform::open_notification_settings();
                }
                // Look again when the user comes back.
                slint::Timer::single_shot(Duration::from_secs(4), || with_app(|a| a.check_notify_block()));
                return;
            }
            "battery" => {
                platform::request_unrestricted_battery();
                slint::Timer::single_shot(Duration::from_secs(4), || with_app(|a| a.check_notify_block()));
                return;
            }
            "hide-block" => {
                self.ui.set_notify_block_hidden(true);
                return;
            }
            #[cfg(windows)]
            "bubbles" => {
                self.settings.bubbles = on;
                if on && self.settings.bubble_threads.is_empty() {
                    self.toast("Chuột phải vào một hội thoại (người hay nhóm) → Mở bong bóng chat".into());
                }
                util::save_settings(&self.settings);
                self.show_settings();
                self.refresh_bubbles();
                return;
            }
            #[cfg(windows)]
            "autostart" => {
                match platform::set_autostart(on) {
                    Ok(()) => self.ui.set_autostart(on),
                    Err(e) => self.toast(format!("Không đổi được: {e}")),
                }
                return;
            }
            _ => return,
        }
        util::save_settings(&self.settings);
        self.show_settings();
        self.check_notify_block();
    }

    /// A new message arrived (`visible`: its chat is on screen): tell the user if they want.
    pub(crate) fn maybe_notify(&mut self, m: &Message, visible: bool) {
        let s = &self.settings;
        if m.outgoing || visible || !s.notify || s.snooze_until > now_ms() {
            return;
        }
        let Some(t) = self.thread(&m.thread) else { return };
        if t.muted {
            return;
        }
        // Votes and changes in a poll are not worth a notification (Zalo does not either).
        if zl_client_core::zl_proto::PollRef::from_body(&m.body).is_some_and(|p| p.action != "create") {
            return;
        }
        if t.is_group && s.groups > 0 {
            let me = &self.account_uin;
            let mentioned = matches!(&m.body, MessageBody::Text { mentions, .. }
                if mentions.iter().any(|x| x.user == *me || x.user == "-1"));
            if s.groups == 2 || !mentioned {
                return;
            }
        }
        if !s.when_focused && self.window_focused() {
            return;
        }
        let chat = if t.name.is_empty() { m.sender_name.clone() } else { t.name.clone() };
        let (sender, text) = if !s.preview {
            (String::new(), "Tin nhắn mới".to_string())
        } else if t.is_group && !m.sender_name.is_empty() && m.sender_name != chat {
            (m.sender_name.clone(), util::preview_plain(m))
        } else {
            (String::new(), util::preview_plain(m))
        };
        let silent = !s.sound;
        self.notice(Notice { thread: m.thread.clone(), source: Source::Zalo, chat, sender, text, silent });
    }

    /// "Gửi thông báo thử": one Zalo-looking and (with Telegram on) one Telegram-looking
    /// notification, in the chosen style.
    pub(crate) fn notice_test(&mut self) {
        let silent = !self.settings.sound;
        let text = "Đây là thông báo thử. Nếu bạn thấy nó, thông báo đang hoạt động.".to_string();
        self.notice(Notice { thread: String::new(), source: Source::Zalo, chat: "Schat · Zalo".into(), sender: String::new(), text, silent });
        if self.feature_on("telegram") {
            let text = "Thông báo Telegram có màu và nhãn riêng.".to_string();
            self.notice(Notice { thread: String::new(), source: Source::Telegram, chat: "Schat · Telegram".into(), sender: "Bot".into(), text, silent: true });
        }
    }

    pub(crate) fn window_focused(&self) -> bool {
        #[cfg(not(target_os = "android"))]
        {
            use slint::winit_030::WinitWindowAccessor;
            self.ui.window().with_winit_window(|w| w.has_focus()).unwrap_or(false)
        }
        #[cfg(target_os = "android")]
        false
    }
}
