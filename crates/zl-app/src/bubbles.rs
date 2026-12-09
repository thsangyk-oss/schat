//! Windows chat bubbles: chats the user picked ("Mở bong bóng chat" in a chat's menu) float over
//! the desktop in a small round window, also while the Schat window is hidden in the tray.
//! Collapsed, one circle shows up to four of their avatars and the total unread count; with
//! more than one chat, tapping it fans them out as separate bubbles (each with its own count
//! and name), tapping one opens that chat in the Schat window. The bubble can be dragged
//! anywhere; its place and the chats are stored per device (ui.conf).

use std::cell::Cell;
use std::rc::Rc;

use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, LogicalSize, Model, ModelRc, PhysicalPosition, PhysicalSize, VecModel};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use crate::{later, sync_model, util, with_app, App, BubbleItem, BubbleWindow};

/// One bubble's square cell and the extra width for the names when fanned out (logical px;
/// keep in step with ui/bubble.slint).
const CELL: f32 = 70.0;
const NAMES_W: f32 = 200.0;
/// The mini chat window (logical px).
const MINI_W: f32 = 380.0;
const MINI_H: f32 = 600.0;

thread_local! {
    /// The next Slint window created is the bubble (see `select_backend`).
    pub(crate) static NEXT_IS_BUBBLE: Cell<bool> = const { Cell::new(false) };
}

/// Use the winit backend with a hook that makes the bubble window a non-activating window
/// without a taskbar button (winit only takes these when the window is created).
pub(crate) fn select_backend() {
    use winit::platform::windows::WindowAttributesExtWindows;
    let _ = slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(|a| {
            if NEXT_IS_BUBBLE.with(|f| f.replace(false)) {
                a.with_active(false).with_skip_taskbar(true)
            } else {
                a
            }
        })
        .select();
}

#[derive(Default)]
pub(crate) struct BubbleState {
    win: Option<BubbleWindow>,
    model: Rc<VecModel<BubbleItem>>,
    expanded: bool,
    shown: bool,
    /// Physical top-left of the round button (= the collapsed window).
    anchor: Option<(i32, i32)>,
    /// Chats laid out last time (the window size depends on it).
    laid_out: usize,
    /// The Schat window is the mini chat now; how it was before.
    mini: Option<Saved>,
}

/// The Schat window before it became the mini chat, to put it back.
struct Saved {
    visible: bool,
    minimized: bool,
    maximized: bool,
    pos: PhysicalPosition,
    size: PhysicalSize,
    thread: Option<String>,
}

/// The work area (screen minus taskbar) of the monitor nearest to a point, (left, top, right,
/// bottom), and that monitor's scale factor. The window's own scale factor is not known until
/// Windows has created it, so the layout goes by the monitor.
pub(crate) fn monitor_at(x: i32, y: i32, primary: bool) -> ((i32, i32, i32, i32), f32) {
    // SAFETY: plain monitor queries with a zeroed, correctly sized MONITORINFO.
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, if primary { MONITOR_DEFAULTTOPRIMARY } else { MONITOR_DEFAULTTONEAREST });
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let area = if GetMonitorInfoW(mon, &mut mi) == 0 {
            (0, 0, 1280, 720)
        } else {
            let r = mi.rcWork;
            (r.left, r.top, r.right, r.bottom)
        };
        let (mut dx, mut dy) = (96u32, 96u32);
        let scale = if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) == 0 { dx as f32 / 96.0 } else { 1.0 };
        (area, scale)
    }
}

impl App {
    /// The chats with a bubble changed, or their unread counts / names / avatars did.
    pub(crate) fn refresh_bubbles(&mut self) {
        crate::tray::set_bubbles_on(self.settings.bubbles);
        let mut chats: Vec<_> = if self.settings.bubbles && self.ui.get_screen() == "main" {
            self.settings.bubble_threads.iter().filter_map(|id| self.thread(id).cloned()).collect()
        } else {
            Vec::new()
        };
        if chats.is_empty() {
            self.hide_bubbles();
            return;
        }
        // Most recent first: those are the four in the collapsed circle.
        chats.sort_by(|a, b| b.last_msg_ts_ms.cmp(&a.last_msg_ts_ms));
        let items: Vec<BubbleItem> = chats
            .iter()
            .map(|t| {
                let avatar = t.avatar_media.as_deref().and_then(|u| self.img(u, 112));
                BubbleItem {
                    id: t.id.clone().into(),
                    name: t.name.clone().into(),
                    initials: util::initials(&t.name).into(),
                    color: util::tint(&t.id),
                    has_avatar: avatar.is_some(),
                    avatar: avatar.unwrap_or_default(),
                    unread: t.unread as i32,
                }
            })
            .collect();
        let total: i32 = items.iter().map(|i| i.unread).sum();
        let n = items.len();
        sync_model(&self.bubbles.model, items);
        if !self.ensure_bubble_window() {
            return;
        }
        if n < 2 {
            self.bubbles.expanded = false;
        }
        let Some(w) = self.bubbles.win.as_ref().map(|w| w.clone_strong()) else { return };
        w.set_total(total);
        if !self.bubbles.shown || n != self.bubbles.laid_out {
            self.layout_bubbles();
        }
        if !self.bubbles.shown {
            self.bubbles.shown = true;
            let _ = w.show();
        }
    }

    fn hide_bubbles(&mut self) {
        self.bubbles.expanded = false;
        if std::mem::take(&mut self.bubbles.shown) {
            if let Some(w) = &self.bubbles.win {
                let _ = w.hide();
            }
        }
    }

    fn ensure_bubble_window(&mut self) -> bool {
        if self.bubbles.win.is_some() {
            return true;
        }
        NEXT_IS_BUBBLE.with(|f| f.set(true));
        let w = BubbleWindow::new();
        NEXT_IS_BUBBLE.with(|f| f.set(false));
        let Ok(w) = w else { return false };
        w.set_items(ModelRc::from(self.bubbles.model.clone()));
        w.on_tap(|| later(|a| a.bubble_tap()));
        w.on_drag(|dx, dy| with_app(|a| a.bubble_drag(dx, dy)));
        w.on_drag_end(|| later(|a| a.bubble_drag_end()));
        w.on_open(|id| {
            let id = id.to_string();
            later(move |a| a.bubble_open(&id))
        });
        w.on_remove(|id| {
            let id = id.to_string();
            later(move |a| a.bubble_remove(&id))
        });
        // Clicking anywhere else folds the bubbles back.
        w.window().on_winit_window_event(|_, ev| {
            if matches!(ev, winit::event::WindowEvent::Focused(false)) {
                later(|a| a.bubble_collapse());
            }
            EventResult::Propagate
        });
        self.bubbles.anchor = self.settings.bubble_pos;
        self.bubbles.win = Some(w);
        true
    }

    /// Size and place the window: the round button stays where the user put it; fanned out,
    /// the other bubbles go towards the middle of the screen.
    fn layout_bubbles(&mut self) {
        let Some(w) = self.bubbles.win.as_ref().map(|w| w.clone_strong()) else { return };
        let (ax, ay) = self.bubbles.anchor.unwrap_or_else(|| {
            // First time: right edge of the main screen, a bit below the middle.
            let ((_, t, r, b), sf) = monitor_at(0, 0, true);
            (r - ((CELL + 12.0) * sf).round() as i32, t + (b - t) * 55 / 100)
        });
        let ((l, t, r, b), sf) = monitor_at(ax, ay, false);
        let cell = (CELL * sf).round() as i32;
        let ax = ax.clamp(l, (r - cell).max(l));
        let ay = ay.clamp(t, (b - cell).max(t));
        self.bubbles.anchor = Some((ax, ay));
        let n = self.bubbles.model.row_count();
        self.bubbles.laid_out = n;
        let up = ay + cell / 2 > (t + b) / 2;
        let names_left = ax + cell / 2 > (l + r) / 2;
        let expanded = self.bubbles.expanded;
        w.set_up(up);
        w.set_pills_left(names_left);
        w.set_expanded(expanded);
        let (lw, lh) = if expanded { (CELL + NAMES_W, CELL * (n + 1) as f32) } else { (CELL, CELL) };
        let x = if expanded && names_left { ax - (NAMES_W * sf).round() as i32 } else { ax };
        let y = if expanded && up { ay - cell * n as i32 } else { ay };
        w.window().set_size(LogicalSize::new(lw, lh));
        w.window().set_position(PhysicalPosition::new(x, y));
    }

    fn bubble_tap(&mut self) {
        let n = self.bubbles.model.row_count();
        if n == 1 {
            if let Some(it) = self.bubbles.model.row_data(0) {
                self.bubble_open(&it.id);
            }
            return;
        }
        self.bubbles.expanded = !self.bubbles.expanded;
        self.layout_bubbles();
        if self.bubbles.expanded {
            if let Some(w) = &self.bubbles.win {
                w.window().with_winit_window(|w| w.focus_window());
            }
        }
    }

    fn bubble_collapse(&mut self) {
        if self.bubbles.expanded {
            self.bubbles.expanded = false;
            self.layout_bubbles();
        }
    }

    /// The button was dragged by (dx, dy) logical px since the press (the window follows, so
    /// each step is relative to where it is now).
    fn bubble_drag(&mut self, dx: f32, dy: f32) {
        let (Some(w), Some((ax, ay))) = (self.bubbles.win.as_ref().map(|w| w.clone_strong()), self.bubbles.anchor) else { return };
        if self.bubbles.expanded {
            return;
        }
        let sf = w.window().scale_factor();
        let p = (ax + (dx * sf).round() as i32, ay + (dy * sf).round() as i32);
        self.bubbles.anchor = Some(p);
        w.window().set_position(PhysicalPosition::new(p.0, p.1));
    }

    fn bubble_drag_end(&mut self) {
        self.layout_bubbles(); // keeps it on screen
        self.settings.bubble_pos = self.bubbles.anchor;
        util::save_settings(&self.settings);
    }

    /// A bubble was tapped: its chat in the mini window (tapped again: close it).
    fn bubble_open(&mut self, id: &str) {
        self.bubble_collapse();
        if self.thread(id).is_none() {
            return;
        }
        if self.bubbles.mini.is_some() && self.current.as_deref() == Some(id) {
            self.close_mini();
            return;
        }
        if self.bubbles.mini.is_none() {
            let win = self.ui.window();
            let (visible, minimized, maximized) = win
                .with_winit_window(|w| (w.is_visible().unwrap_or(false), w.is_minimized().unwrap_or(false), w.is_maximized()))
                .unwrap_or((false, false, false));
            self.bubbles.mini =
                Some(Saved { visible, minimized, maximized, pos: win.position(), size: win.size(), thread: self.current.clone() });
            win.with_winit_window(|w| {
                w.set_minimized(false);
                w.set_maximized(false);
            });
            self.ui.set_mini(true);
        }
        self.ui.set_panel("".into());
        self.ui.set_sheet("".into());
        self.place_mini();
        self.bring_to_front();
        self.open_thread(id.to_string());
        // Dropping the frame resizes the window a moment later: place it again.
        slint::Timer::single_shot(std::time::Duration::from_millis(80), || with_app(|a| a.place_mini()));
    }

    /// Next to the bubble, towards the middle of the screen, bottoms aligned when the bubble
    /// is in the lower half.
    fn place_mini(&mut self) {
        if self.bubbles.mini.is_none() {
            return;
        }
        let Some((ax, ay)) = self.bubbles.anchor else { return };
        let ((l, t, r, b), sf) = monitor_at(ax, ay, false);
        let cell = (CELL * sf).round() as i32;
        let gap = (6.0 * sf).round() as i32;
        let w = (MINI_W * sf).round() as i32;
        let h = ((MINI_H * sf).round() as i32).min(b - t - 2 * gap);
        let x = if ax + cell / 2 > (l + r) / 2 { ax - w - gap } else { ax + cell + gap };
        let y = if ay + cell / 2 > (t + b) / 2 { ay + cell - h } else { ay };
        let x = x.clamp(l, (r - w).max(l));
        let y = y.clamp(t, (b - h).max(t));
        let win = self.ui.window();
        win.set_size(PhysicalSize::new(w as u32, h as u32));
        win.set_position(PhysicalPosition::new(x, y));
    }

    /// Leave the chat (a chat open in a hidden window would count as read).
    fn leave_chat(&mut self) {
        self.current = None;
        self.ui.set_selected_thread("".into());
        self.ui.set_show_chat(false);
        self.messages.clear();
        self.msg_model.set_vec(Vec::new());
        self.refresh_header();
    }

    /// The mini chat's ✕ (or its bubble tapped again): the Schat window goes back to how it was.
    pub(crate) fn close_mini(&mut self) {
        let Some(s) = self.bubbles.mini.take() else { return };
        self.ui.set_mini(false);
        self.ui.set_panel("".into());
        self.ui.set_sheet("".into());
        if s.visible {
            match s.thread.clone() {
                Some(t) if self.thread(&t).is_some() => self.open_thread(t),
                _ => self.leave_chat(),
            }
        } else {
            self.leave_chat();
            let _ = self.ui.hide();
        }
        restore(self, &s);
        slint::Timer::single_shot(std::time::Duration::from_millis(80), move || with_app(|a| restore(a, &s)));
    }

    /// The mini chat's "expand" (or the tray / a notification while it is open): the normal
    /// Schat window with this chat.
    pub(crate) fn mini_to_full(&mut self) {
        let Some(mut s) = self.bubbles.mini.take() else { return };
        self.ui.set_mini(false);
        s.minimized = false;
        restore(self, &s);
        self.bring_to_front();
        slint::Timer::single_shot(std::time::Duration::from_millis(80), move || with_app(|a| restore(a, &s)));
    }

    pub(crate) fn mini_drag(&self) {
        self.ui.window().with_winit_window(|w| {
            let _ = w.drag_window();
        });
    }

    fn bubble_remove(&mut self, id: &str) {
        self.settings.bubble_threads.retain(|t| t != id);
        util::save_settings(&self.settings);
        self.refresh_bubbles();
        self.show_settings();
    }

    /// "Mở/Tắt bong bóng chat" in a chat's menu.
    pub(crate) fn toggle_bubble(&mut self, id: String) {
        if let Some(i) = self.settings.bubble_threads.iter().position(|t| *t == id) {
            self.settings.bubble_threads.remove(i);
            self.toast("Đã tắt bong bóng chat của hội thoại này".into());
        } else {
            self.settings.bubble_threads.push(id);
            if !self.settings.bubbles {
                self.settings.bubbles = true;
                self.toast("Đã mở bong bóng chat (bật trong Cài đặt)".into());
            } else {
                self.toast("Đã mở bong bóng chat".into());
            }
        }
        util::save_settings(&self.settings);
        self.refresh_bubbles();
        self.show_settings();
    }
}

/// Put the Schat window's size and place back.
fn restore(a: &mut App, s: &Saved) {
    let win = a.ui.window();
    if s.maximized {
        win.with_winit_window(|w| w.set_maximized(true));
    } else {
        win.set_size(s.size);
        win.set_position(s.pos);
    }
    if s.minimized && s.visible {
        win.with_winit_window(|w| w.set_minimized(true));
    }
}
