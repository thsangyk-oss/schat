//! Windows: Schat's own notifications (notice.rs picks them in Settings → Kiểu thông báo trên
//! máy tính). Popup cards in a corner of the screen, one per chat, closing on their own unless
//! the mouse is on them or a reply is being typed; or a ticker band across the top (or
//! bottom) of the screen with the messages scrolling by. Both are frameless, always on top, have
//! no taskbar button and do not take the focus when they appear (bubbles::select_backend).

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, LogicalSize, Model, ModelRc, PhysicalPosition, VecModel};

use crate::bubbles::{monitor_at, NEXT_IS_BUBBLE};
use crate::notice::{Notice, NoticeAction};
use crate::{later, util, with_app, App, CallWindow, NoteCard, NotifyWindow, Theme, TickItem, TickerWindow};

/// Keep in step with ui/notify.slint.
const CARD_W: f32 = 360.0;
const CARD_H: f32 = 130.0;
const CARD_REPLY_H: f32 = 176.0;
const PAD: f32 = 14.0;
const GAP: f32 = 10.0;
const MAX_CARDS: usize = 4;
const TICKER_H: f32 = 38.0;
const MAX_TICKS: usize = 30;

#[derive(Default)]
pub(crate) struct PopupState {
    win: Option<NotifyWindow>,
    cards: Rc<VecModel<NoteCard>>,
    /// When each card goes away.
    until: HashMap<String, Instant>,
    shown: bool,
    timer: Option<slint::Timer>,
    ticker: Option<TickerWindow>,
    ticks: Rc<VecModel<TickItem>>,
    tick_shown: bool,
    tick_timer: Option<slint::Timer>,
    /// Left of the text, in logical px from the monitor's left edge.
    offset: f32,
    last: Option<Instant>,
    /// The monitor the band runs on: physical work area left/right, band top, scale.
    band: (i32, i32, i32, f32),
    /// Window size last set (logical), to resize only when it changes.
    win_w: f32,
    win_x: i32,
    call: Option<CallWindow>,
    call_shown: bool,
}

/// The call card (logical px, with its shadow margin; keep in step with ui/notify.slint).
const CALL_W: f32 = 440.0;
const CALL_H: f32 = 120.0;

/// Play a Windows notification sound (an alias of `HKCU\AppEvents\Schemes\Apps\.Default`).
pub(crate) fn play_sound(alias: &str) {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
    let w: Vec<u16> = alias.encode_utf16().chain(Some(0)).collect();
    // SAFETY: NUL-terminated UTF-16 alias; SND_ASYNC copies it before returning.
    unsafe {
        PlaySoundW(w.as_ptr(), std::ptr::null_mut(), SND_ALIAS | SND_ASYNC | SND_NODEFAULT);
    }
}

/// Whether the mouse pointer is over a window.
fn pointer_over(w: &slint::Window) -> bool {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: writes into our POINT.
    if unsafe { GetCursorPos(&mut p) } == 0 {
        return false;
    }
    let pos = w.position();
    let size = w.size();
    p.x >= pos.x && p.y >= pos.y && p.x < pos.x + size.width as i32 && p.y < pos.y + size.height as i32
}

/// Clicked a card: the window was activated by the click, which is fine; reply needs it.
fn focus(w: &slint::Window) {
    w.with_winit_window(|w| w.focus_window());
}

fn cut(s: &str, max: usize) -> String {
    let one_line = s.replace('\n', " ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        format!("{}…", one_line.chars().take(max).collect::<String>())
    }
}

impl App {
    fn dark(&self) -> bool {
        self.ui.global::<Theme>().get_dark()
    }

    // -- popup cards ---------------------------------------------------------------------------

    fn ensure_popup(&mut self) -> Option<NotifyWindow> {
        if let Some(w) = &self.notes.pop.win {
            return Some(w.clone_strong());
        }
        NEXT_IS_BUBBLE.with(|f| f.set(true));
        let w = NotifyWindow::new();
        NEXT_IS_BUBBLE.with(|f| f.set(false));
        let w = w.ok()?;
        w.set_cards(ModelRc::from(self.notes.pop.cards.clone()));
        let act = |f: fn(String) -> NoticeAction| {
            move |t: slint::SharedString| {
                let t = t.to_string();
                later(move |a| a.notice_action(f(t)))
            }
        };
        w.on_open(act(NoticeAction::Open));
        w.on_read(act(NoticeAction::Read));
        w.on_mute(act(NoticeAction::Mute));
        w.on_dismiss(|t| {
            let t = t.to_string();
            later(move |a| {
                a.notes.recent.remove(&t);
                a.popup_remove(&t);
            })
        });
        w.on_reply(|t| {
            let t = t.to_string();
            later(move |a| a.popup_reply(&t))
        });
        w.on_send(|t, text| {
            let (t, text) = (t.to_string(), text.to_string());
            later(move |a| a.notice_action(NoticeAction::Reply(t, text)))
        });
        self.notes.pop.win = Some(w.clone_strong());
        Some(w)
    }

    /// Add or refresh the card of a chat.
    pub(crate) fn popup_card(&mut self, n: &Notice, lines: String, count: u32, can_reply: bool) {
        let Some(w) = self.ensure_popup() else { return };
        w.global::<Theme>().set_dark(self.dark());
        let avatar = self.thread(&n.thread).and_then(|t| t.avatar_media.clone()).and_then(|u| self.img(&u, 112));
        let key = if n.thread.is_empty() { format!("#{}", n.chat) } else { n.thread.clone() };
        let card = NoteCard {
            thread: key.clone().into(),
            source: n.source.index(),
            chat: n.chat.clone().into(),
            initials: util::initials(&n.chat).into(),
            color: util::tint(&key),
            has_avatar: avatar.is_some(),
            avatar: avatar.unwrap_or_default(),
            lines: lines.into(),
            count: count as i32,
            time: util::clock(now_ms()).into(),
            replying: false,
            can_reply,
        };
        let model = self.notes.pop.cards.clone();
        let bottom = matches!(self.settings.pc.corner, 0 | 2);
        let existing = (0..model.row_count()).find(|&i| model.row_data(i).is_some_and(|c| c.thread == card.thread));
        match existing {
            // Same chat: update in place (keep a reply being typed).
            Some(i) => {
                let replying = model.row_data(i).is_some_and(|c| c.replying);
                model.set_row_data(i, NoteCard { replying, ..card });
            }
            None => {
                if bottom {
                    model.push(card);
                } else {
                    model.insert(0, card);
                }
                while model.row_count() > MAX_CARDS {
                    let oldest = if bottom { 0 } else { model.row_count() - 1 };
                    let gone = model.remove(oldest);
                    self.notes.pop.until.remove(gone.thread.as_str());
                }
            }
        }
        let secs = self.settings.pc.secs;
        let until = Instant::now() + Duration::from_secs(if secs == 0 { 365 * 86_400 } else { secs as u64 });
        self.notes.pop.until.insert(key, until);
        self.layout_popup();
        if !self.notes.pop.shown {
            self.notes.pop.shown = true;
            let _ = w.show();
            self.layout_popup();
            let t = slint::Timer::default();
            t.start(slint::TimerMode::Repeated, Duration::from_millis(400), || with_app(|a| a.popup_tick()));
            self.notes.pop.timer = Some(t);
        }
    }

    /// Size the window to its cards and keep it in the chosen corner of the main screen.
    fn layout_popup(&mut self) {
        let Some(w) = self.notes.pop.win.as_ref().map(|w| w.clone_strong()) else { return };
        let model = &self.notes.pop.cards;
        let n = model.row_count();
        if n == 0 {
            return;
        }
        let cards_h: f32 = (0..n).filter_map(|i| model.row_data(i)).map(|c| if c.replying { CARD_REPLY_H } else { CARD_H }).sum();
        let lw = CARD_W + 2.0 * PAD;
        let lh = cards_h + GAP * (n - 1) as f32 + 2.0 * PAD;
        let corner = self.settings.pc.corner;
        w.set_bottom(matches!(corner, 0 | 2));
        let ((l, t, r, b), sf) = monitor_at(0, 0, true);
        let (pw, ph) = ((lw * sf).round() as i32, (lh * sf).round() as i32);
        let x = if matches!(corner, 0 | 1) { r - pw } else { l };
        let y = if matches!(corner, 0 | 2) { b - ph } else { t };
        w.window().set_size(LogicalSize::new(lw, lh));
        w.window().set_position(PhysicalPosition::new(x, y));
    }

    /// Every 400 ms while cards are up: close those whose time is up, unless the mouse is on
    /// them or a reply is being typed.
    fn popup_tick(&mut self) {
        let Some(w) = self.notes.pop.win.as_ref().map(|w| w.clone_strong()) else { return };
        let model = self.notes.pop.cards.clone();
        let replying = (0..model.row_count()).any(|i| model.row_data(i).is_some_and(|c| c.replying));
        let now = Instant::now();
        if replying || pointer_over(w.window()) {
            // Give them a few more seconds after the mouse leaves.
            let min = now + Duration::from_secs(3);
            self.notes.pop.until.values_mut().for_each(|u| *u = (*u).max(min));
            return;
        }
        let expired: Vec<String> = self.notes.pop.until.iter().filter(|(_, u)| **u <= now).map(|(k, _)| k.clone()).collect();
        for k in expired {
            self.popup_remove(&k);
        }
    }

    /// Take a chat's card away (closed, read or timed out).
    pub(crate) fn popup_remove(&mut self, thread: &str) {
        self.notes.pop.until.remove(thread);
        let model = self.notes.pop.cards.clone();
        if let Some(i) = (0..model.row_count()).find(|&i| model.row_data(i).is_some_and(|c| c.thread == thread)) {
            model.remove(i);
        }
        if model.row_count() == 0 {
            self.popup_hide();
        } else {
            self.layout_popup();
        }
    }

    fn popup_hide(&mut self) {
        self.notes.pop.timer = None;
        self.notes.pop.until.clear();
        if std::mem::take(&mut self.notes.pop.shown) {
            if let Some(w) = &self.notes.pop.win {
                let _ = w.hide();
            }
        }
    }

    /// "Trả lời" on a card (thread "" = Esc: stop replying).
    fn popup_reply(&mut self, thread: &str) {
        let model = self.notes.pop.cards.clone();
        for i in 0..model.row_count() {
            let Some(c) = model.row_data(i) else { continue };
            let on = !thread.is_empty() && c.thread == thread;
            if c.replying != on {
                model.set_row_data(i, NoteCard { replying: on, ..c });
            }
        }
        self.layout_popup();
        if let Some(w) = &self.notes.pop.win {
            focus(w.window());
        }
    }

    // -- ticker --------------------------------------------------------------------------------

    fn ensure_ticker(&mut self) -> Option<TickerWindow> {
        if let Some(w) = &self.notes.pop.ticker {
            return Some(w.clone_strong());
        }
        NEXT_IS_BUBBLE.with(|f| f.set(true));
        let w = TickerWindow::new();
        NEXT_IS_BUBBLE.with(|f| f.set(false));
        let w = w.ok()?;
        w.set_items(ModelRc::from(self.notes.pop.ticks.clone()));
        w.on_open(|t| {
            let t = t.to_string();
            later(move |a| {
                a.ticker_hide();
                a.notice_action(NoticeAction::Open(t));
            })
        });
        w.on_dismiss(|| later(|a| a.ticker_hide()));
        self.notes.pop.ticker = Some(w.clone_strong());
        Some(w)
    }

    /// A message for the ticker: it joins the band (which starts if it is not running).
    pub(crate) fn ticker_push(&mut self, n: &Notice, line: String) {
        let Some(w) = self.ensure_ticker() else { return };
        w.global::<Theme>().set_dark(self.dark());
        let model = self.notes.pop.ticks.clone();
        model.push(TickItem { thread: n.thread.clone().into(), source: n.source.index(), chat: cut(&n.chat, 40).into(), text: cut(&line, 160).into() });
        while model.row_count() > MAX_TICKS {
            model.remove(0);
        }
        if self.notes.pop.tick_shown {
            return;
        }
        // The work area of the main screen, its top (or bottom) edge.
        let ((l, t, r, b), sf) = monitor_at(0, 0, true);
        let ph = (TICKER_H * sf).round() as i32;
        let y = if self.settings.pc.ticker_bottom { b - ph - (8.0 * sf) as i32 } else { t + (8.0 * sf) as i32 };
        self.notes.pop.band = (l, r, y, sf);
        self.notes.pop.tick_shown = true;
        self.notes.pop.offset = (r - l) as f32 / sf;
        self.notes.pop.last = Some(Instant::now());
        self.notes.pop.win_w = 0.0;
        self.notes.pop.win_x = i32::MIN;
        // Start as a sliver at the right edge; ticker_step widens it as the text comes in.
        w.set_offset(0.0);
        w.window().set_size(LogicalSize::new(1.0, TICKER_H));
        w.window().set_position(PhysicalPosition::new(r - 1, y));
        let _ = w.show();
        let t = slint::Timer::default();
        t.start(slint::TimerMode::Repeated, Duration::from_millis(16), || with_app(|a| a.ticker_step()));
        self.notes.pop.tick_timer = Some(t);
    }

    /// One frame: move the band left; stop when everything went by. The mouse on it pauses.
    fn ticker_step(&mut self) {
        let Some(w) = self.notes.pop.ticker.as_ref().map(|w| w.clone_strong()) else { return };
        let now = Instant::now();
        let dt = self.notes.pop.last.replace(now).map(|l| now.duration_since(l).as_secs_f32()).unwrap_or(0.0).min(0.1);
        if pointer_over(w.window()) {
            return;
        }
        let speed = [70.0, 120.0, 190.0][self.settings.pc.speed.min(2) as usize];
        self.notes.pop.offset -= speed * dt;
        let (l, r, y, sf) = self.notes.pop.band;
        let screen_w = (r - l) as f32 / sf;
        let off = self.notes.pop.offset;
        let cw = w.get_content_w();
        if off + cw <= 0.0 {
            self.ticker_hide();
            return;
        }
        // The window covers only the part of the text that is on screen, in steps of STEP px
        // so it is moved/resized a few times a second rather than every frame.
        const STEP: f32 = 96.0;
        let left = ((off / STEP).floor() * STEP).max(0.0);
        let right = (((off + cw) / STEP).ceil() * STEP).min(screen_w);
        let width = (right - left).max(1.0);
        w.set_offset(off - left);
        let x = l + (left * sf).round() as i32;
        if (width - self.notes.pop.win_w).abs() >= 0.5 || x != self.notes.pop.win_x {
            self.notes.pop.win_w = width;
            self.notes.pop.win_x = x;
            w.window().set_size(LogicalSize::new(width, TICKER_H));
            w.window().set_position(PhysicalPosition::new(x, y));
        }
    }

    fn ticker_hide(&mut self) {
        self.notes.pop.tick_timer = None;
        self.notes.pop.ticks.set_vec(Vec::new());
        if std::mem::take(&mut self.notes.pop.tick_shown) {
            if let Some(w) = &self.notes.pop.ticker {
                let _ = w.hide();
            }
        }
    }

    /// The style was changed: put away what the old style left on screen.
    pub(crate) fn notice_style_changed(&mut self) {
        self.popup_hide();
        self.notes.pop.cards.set_vec(Vec::new());
        self.ticker_hide();
    }
}

impl App {
    // -- call card -----------------------------------------------------------------------------

    fn ensure_call_card(&mut self) -> Option<CallWindow> {
        if let Some(w) = &self.notes.pop.call {
            return Some(w.clone_strong());
        }
        NEXT_IS_BUBBLE.with(|f| f.set(true));
        let w = CallWindow::new();
        NEXT_IS_BUBBLE.with(|f| f.set(false));
        let w = w.ok()?;
        w.on_answer(|| later(|a| a.call_action("call-answer", "yes")));
        w.on_decline(|| later(|a| a.call_action("call-answer", "no")));
        w.on_hangup(|| later(|a| a.call_action("call-hangup", "")));
        w.on_mute(|m| later(move |a| a.call_action("call-mute", if m { "on" } else { "off" })));
        w.on_open(|| {
            later(|a| {
                a.call_card_hide();
                a.ui.set_call_minimized(false);
                a.bring_to_front();
            })
        });
        self.notes.pop.call = Some(w.clone_strong());
        Some(w)
    }

    /// Show or refresh the call card. False if it cannot be shown (use the toast instead).
    pub(crate) fn call_card_show(&mut self, phase: &str, status: &str) -> bool {
        let Some(st) = self.call.state.clone() else { return false };
        let Some(w) = self.ensure_call_card() else { return false };
        w.global::<Theme>().set_dark(self.dark());
        let avatar = self.thread(&st.thread).and_then(|t| t.avatar_media.clone()).and_then(|u| self.img(&u, 112));
        w.set_name(st.name.clone().into());
        w.set_initials(util::initials(&st.name).into());
        w.set_tint(util::tint(&st.thread));
        w.set_has_avatar(avatar.is_some());
        w.set_avatar(avatar.unwrap_or_default());
        w.set_video(st.video);
        w.set_muted(st.muted);
        w.set_phase(phase.into());
        w.set_status(status.into());
        if !self.notes.pop.call_shown {
            self.notes.pop.call_shown = true;
            let ((l, t, r, b), sf) = monitor_at(0, 0, true);
            let (pw, ph) = ((CALL_W * sf).round() as i32, (CALL_H * sf).round() as i32);
            let corner = self.settings.pc.corner;
            let x = if matches!(corner, 0 | 1) { r - pw } else { l };
            let y = if matches!(corner, 0 | 2) { b - ph } else { t };
            w.window().set_size(LogicalSize::new(CALL_W, CALL_H));
            w.window().set_position(PhysicalPosition::new(x, y));
            let _ = w.show();
        }
        true
    }

    /// The status line changed (duration).
    pub(crate) fn call_card_status(&self, status: &str) {
        if self.notes.pop.call_shown {
            if let Some(w) = &self.notes.pop.call {
                w.set_status(status.into());
            }
        }
    }

    pub(crate) fn call_card_muted(&self, muted: bool) {
        if let Some(w) = &self.notes.pop.call {
            w.set_muted(muted);
        }
    }

    pub(crate) fn call_card_visible(&self) -> bool {
        self.notes.pop.call_shown
    }

    pub(crate) fn call_card_hide(&mut self) {
        if std::mem::take(&mut self.notes.pop.call_shown) {
            if let Some(w) = &self.notes.pop.call {
                let _ = w.hide();
            }
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}
