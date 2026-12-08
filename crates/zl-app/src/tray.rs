//! Windows notification-area ("tray") icon: closing the window only hides it, so the connection
//! and message notifications keep running; the tray icon brings it back or quits. A second launch
//! (desktop shortcut) shows the running instance instead of starting another one.
//!
//! Plain Win32: a hidden window owns the icon and receives its clicks. winit's message loop on
//! the UI thread dispatches to it; the actions are deferred to Slint's event loop.

use std::cell::RefCell;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_USER, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIN_BALLOONUSERCLICK, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, FindWindowExW,
    FindWindowW, GetCursorPos, GetSystemMetrics, GetWindowThreadProcessId, IsIconic, LoadImageW, PostMessageW,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, ShowWindow, TrackPopupMenu, IMAGE_ICON,
    LR_DEFAULTCOLOR, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SM_CXSMICON, SM_CYSMICON, SW_RESTORE, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WM_APP, WM_ENDSESSION, WM_QUERYENDSESSION, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};

const CLASS: &str = "zl-sv-tray";
/// Clicks on the icon.
const WM_TRAY: u32 = WM_APP + 1;
/// "Show your window" from a second instance.
const WM_SHOW: u32 = WM_APP + 2;
const ID_OPEN: usize = 1;
const ID_QUIT: usize = 2;
const ID_BUBBLES: usize = 3;

#[derive(Clone, Copy, Debug)]
pub enum TrayEvent {
    Show,
    Quit,
    /// The "Hiện bong bóng chat" item: turn the chat bubbles on/off.
    ToggleBubbles,
}

thread_local! {
    static HANDLER: RefCell<Option<Box<dyn Fn(TrayEvent)>>> = const { RefCell::new(None) };
    static TASKBAR_CREATED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static ICON: RefCell<Option<NOTIFYICONDATAW>> = const { RefCell::new(None) };
    /// Whether the chat bubbles are on (the menu's check mark).
    static BUBBLES_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Keep the menu's "Hiện bong bóng chat" check mark in step with the setting.
pub fn set_bubbles_on(on: bool) {
    BUBBLES_ON.with(|b| b.set(on));
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn copy_into(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

/// When zl-sv already runs, ask it to show its window and return true (this launch should exit).
pub fn signal_running_instance() -> bool {
    let cls = wide(CLASS);
    let h = unsafe { FindWindowW(cls.as_ptr(), std::ptr::null()) };
    if h.is_null() {
        return false;
    }
    unsafe { PostMessageW(h, WM_SHOW, 0, 0) };
    true
}

pub struct Tray {
    hwnd: HWND,
}

impl Tray {
    /// Add the icon; `on_event` runs later on Slint's event loop. None if Windows refuses.
    pub fn install(on_event: impl Fn(TrayEvent) + 'static) -> Option<Tray> {
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let cls = wide(CLASS);
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(wndproc);
            wc.hInstance = hinst;
            wc.lpszClassName = cls.as_ptr();
            RegisterClassW(&wc);
            let title = wide("zl-sv tray");
            let hwnd = CreateWindowExW(
                0,
                cls.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return None;
            }
            TASKBAR_CREATED.with(|c| c.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr())));
            HANDLER.with(|h| *h.borrow_mut() = Some(Box::new(on_event)));

            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY;
            // Resource 1 = the app icon build.rs embeds.
            nid.hIcon = LoadImageW(
                hinst,
                1usize as *const u16,
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_DEFAULTCOLOR,
            );
            copy_into(&mut nid.szTip, "Schat");
            if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
                DestroyWindow(hwnd);
                return None;
            }
            ICON.with(|i| *i.borrow_mut() = Some(nid));
            Some(Tray { hwnd })
        }
    }

    /// One balloon/toast from the tray icon.
    pub fn balloon(&self, title: &str, text: &str) {
        ICON.with(|i| {
            if let Some(nid) = i.borrow().as_ref() {
                let mut n = *nid;
                n.uFlags = NIF_INFO;
                copy_into(&mut n.szInfoTitle, title);
                copy_into(&mut n.szInfo, text);
                n.dwInfoFlags = NIIF_USER;
                unsafe { Shell_NotifyIconW(NIM_MODIFY, &n) };
            }
        });
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        ICON.with(|i| {
            if let Some(nid) = i.borrow_mut().take() {
                unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
            }
        });
        unsafe { DestroyWindow(self.hwnd) };
    }
}

fn fire(ev: TrayEvent) {
    // Not from inside winit's message dispatch: run it as a normal event-loop task.
    slint::Timer::single_shot(Duration::ZERO, move || {
        HANDLER.with(|h| {
            if let Some(f) = h.borrow().as_ref() {
                f(ev)
            }
        })
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_TRAY {
            match lp as u32 {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_BALLOONUSERCLICK => fire(TrayEvent::Show),
                WM_RBUTTONUP => menu(hwnd),
                _ => {}
            }
            return 0;
        }
        if msg == WM_SHOW {
            // A second launch: it has no foreground rights, but we got a message from it.
            fire(TrayEvent::Show);
            return 0;
        }
        // Sign-out, shutdown, or an installer (Restart Manager) closing us for an update:
        // closing the window only hides it to the tray, so quit for real here.
        if msg == WM_QUERYENDSESSION {
            return 1;
        }
        if msg == WM_ENDSESSION {
            if wp != 0 {
                fire(TrayEvent::Quit);
            }
            return 0;
        }
        if msg != 0 && msg == TASKBAR_CREATED.with(|c| c.get()) {
            // Explorer restarted: the icon is gone, add it again.
            ICON.with(|i| {
                if let Some(nid) = i.borrow().as_ref() {
                    Shell_NotifyIconW(NIM_ADD, nid);
                }
            });
            return 0;
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

unsafe fn menu(hwnd: HWND) {
    unsafe {
        let m = CreatePopupMenu();
        AppendMenuW(m, MF_STRING, ID_OPEN, wide("Mở Schat").as_ptr());
        let check = if BUBBLES_ON.with(|b| b.get()) { MF_CHECKED } else { MF_UNCHECKED };
        AppendMenuW(m, MF_STRING | check, ID_BUBBLES, wide("Hiện bong bóng chat").as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(m, MF_STRING, ID_QUIT, wide("Thoát").as_ptr());
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        // Required so the menu closes when the user clicks elsewhere.
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(m, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, 0, hwnd, std::ptr::null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(m);
        match cmd as usize {
            ID_OPEN => fire(TrayEvent::Show),
            ID_QUIT => fire(TrayEvent::Quit),
            ID_BUBBLES => fire(TrayEvent::ToggleBubbles),
            _ => {}
        }
    }
}

/// Restore and raise this process's main window (titled `title`) once Slint has shown it.
pub fn raise(title: &str) {
    let cls = wide("Window Class");
    let t = wide(title);
    let me = unsafe { GetCurrentProcessId() };
    let mut h: HWND = std::ptr::null_mut();
    loop {
        h = unsafe { FindWindowExW(std::ptr::null_mut(), h, cls.as_ptr(), t.as_ptr()) };
        if h.is_null() {
            return;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, &mut pid) };
        if pid == me {
            unsafe {
                if IsIconic(h) != 0 {
                    ShowWindow(h, SW_RESTORE);
                }
                SetForegroundWindow(h);
            }
            return;
        }
    }
}
