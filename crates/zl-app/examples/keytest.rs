//! Windows keyboard diagnostic: a window with one TextInput that logs every winit keyboard/IME
//! event, then types into itself (only while it is the foreground window) to see what reaches
//! Slint: raw Unicode packets, and plain keys that a Vietnamese input method (UniKey) rewrites.
//!   keytest.exe [log-file]          the user types; every event goes to the log (default)
//!   keytest.exe <log-file> --auto   types into itself, only while its window is in front

#[cfg(not(windows))]
fn main() {
    eprintln!("keytest chỉ chạy trên Windows");
}

#[cfg(windows)]
fn main() {
    win::main()
}

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::io::Write;
    use std::rc::Rc;
    use std::time::Duration;

    use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
    use slint::ComponentHandle;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY,
        VK_BACK, VK_SPACE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, FindWindowExW, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
    };
    use windows_sys::Win32::System::Threading::AttachThreadInput;

    slint::slint! {
        export component KeyTest inherits Window {
            title: "zl-sv keytest";
            width: 420px;
            height: 160px;
            in-out property <string> text;
            callback edited(string);
            public function focus-input() { input.focus(); }
            VerticalLayout {
                padding: 12px;
                Text { text: "Gõ thử bằng UniKey: \"as vieetj \" rồi đóng cửa sổ"; }
                Rectangle {
                    border-width: 1px; border-color: #888;
                    input := TextInput {
                        text <=> root.text;
                        font-size: 18px;
                        edited => { root.edited(self.text); }
                    }
                }
            }
        }
    }

    type Log = Rc<RefCell<Box<dyn Write>>>;

    /// Raw Win32 messages of this thread (before winit sees them), to the same log file.
    static RAW: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

    unsafe extern "system" fn msg_hook(code: i32, wp: usize, lp: isize) -> isize {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CallNextHookEx, GetMessageExtraInfo, MSG};
        if code >= 0 {
            let m = unsafe { &*(lp as *const MSG) };
            let name = match m.message {
                0x0100 => Some("WM_KEYDOWN"),
                0x0101 => Some("WM_KEYUP"),
                0x0102 => Some("WM_CHAR"),
                0x0104 => Some("WM_SYSKEYDOWN"),
                0x0105 => Some("WM_SYSKEYUP"),
                0x0106 => Some("WM_SYSCHAR"),
                0x0109 => Some("WM_UNICHAR"),
                0x010D => Some("WM_IME_STARTCOMPOSITION"),
                0x010E => Some("WM_IME_ENDCOMPOSITION"),
                0x010F => Some("WM_IME_COMPOSITION"),
                0x0281..=0x0291 => Some("WM_IME_*"),
                0x0051 => Some("WM_INPUTLANGCHANGE"),
                0x0007 => Some("WM_SETFOCUS"),
                0x0008 => Some("WM_KILLFOCUS"),
                _ => None,
            };
            if let Some(name) = name {
                let extra = unsafe { GetMessageExtraInfo() };
                let ch = char::from_u32(m.wParam as u32).filter(|_| matches!(m.message, 0x0102 | 0x0106 | 0x0109));
                let line = format!(
                    "  raw {name}(0x{:04X}) wp=0x{:X}{} lp=0x{:08X} remove={wp} extra=0x{:X}\n",
                    m.message,
                    m.wParam,
                    ch.map(|c| format!(" {c:?}")).unwrap_or_default(),
                    m.lParam as u32,
                    extra
                );
                if let Some(f) = RAW.lock().unwrap().as_mut() {
                    let _ = f.write_all(line.as_bytes());
                }
            }
        }
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, wp, lp) }
    }

    fn log(l: &Log, s: &str) {
        let mut w = l.borrow_mut();
        let _ = writeln!(w, "{s}");
        let _ = w.flush();
        println!("{s}");
    }

    fn cps(s: &str) -> String {
        s.chars().map(|c| format!("U+{:04X}", c as u32)).collect::<Vec<_>>().join(" ")
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn my_window() -> HWND {
        let cls = wide("Window Class");
        let t = wide("zl-sv keytest");
        let me = unsafe { GetCurrentProcessId() };
        let mut h: HWND = std::ptr::null_mut();
        loop {
            h = unsafe { FindWindowExW(std::ptr::null_mut(), h, cls.as_ptr(), t.as_ptr()) };
            if h.is_null() {
                return h;
            }
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, &mut pid) };
            if pid == me {
                return h;
            }
        }
    }

    fn key(vk: VIRTUAL_KEY, scan: u16, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        }
    }

    /// Send one key press+release, only if our window is in front.
    fn press(l: &Log, hwnd: HWND, down: INPUT, up: INPUT) -> bool {
        if unsafe { GetForegroundWindow() } != hwnd {
            log(l, "!! cửa sổ keytest không còn ở trên cùng, dừng gửi phím");
            return false;
        }
        let ins = [down, up];
        unsafe { SendInput(2, ins.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        true
    }

    fn vk_tap(l: &Log, hwnd: HWND, vk: VIRTUAL_KEY) -> bool {
        press(l, hwnd, key(vk, 0, 0), key(vk, 0, KEYEVENTF_KEYUP))
    }

    fn uni_tap(l: &Log, hwnd: HWND, c: u16) -> bool {
        press(l, hwnd, key(0, c, KEYEVENTF_UNICODE), key(0, c, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP))
    }

    pub fn main() {
        let auto = std::env::args().any(|a| a == "--auto");
        let path = std::env::args().nth(1).filter(|a| a != "--auto").unwrap_or_else(|| {
            let d = std::env::temp_dir().join("zl-sv-test");
            let _ = std::fs::create_dir_all(&d);
            d.join("keytest.log").to_string_lossy().into_owned()
        });
        let file: Box<dyn Write> = Box::new(std::fs::File::create(&path).expect("log file"));
        let l: Log = Rc::new(RefCell::new(file));
        log(&l, &format!("keytest log -> {path}"));

        *RAW.lock().unwrap() = std::fs::OpenOptions::new().append(true).open(&path).ok();
        unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowsHookExW, WH_GETMESSAGE};
            SetWindowsHookExW(WH_GETMESSAGE, Some(msg_hook), std::ptr::null_mut(), GetCurrentThreadId());
        }
        let ui = KeyTest::new().unwrap();
        {
            let l = l.clone();
            ui.on_edited(move |t| log(&l, &format!("   edited: {:?} [{}]", t.as_str(), cps(&t))));
        }
        {
            let l = l.clone();
            ui.window().on_winit_window_event(move |_, ev| {
                match ev {
                    winit::event::WindowEvent::KeyboardInput { event, is_synthetic, .. } => log(
                        &l,
                        &format!(
                            "key {:?} logical={:?} text={:?} phys={:?} synthetic={is_synthetic}",
                            event.state, event.logical_key, event.text, event.physical_key
                        ),
                    ),
                    winit::event::WindowEvent::Ime(i) => log(&l, &format!("ime {i:?}")),
                    winit::event::WindowEvent::Focused(f) => log(&l, &format!("focused {f}")),
                    winit::event::WindowEvent::ModifiersChanged(m) => log(&l, &format!("mods {:?}", m.state())),
                    winit::event::WindowEvent::MouseInput { state, button, .. } => log(&l, &format!("mouse {state:?} {button:?}")),
                    _ => {}
                }
                EventResult::Propagate
            });
        }
        ui.show().unwrap();
        ui.invoke_focus_input();

        // Steps run one after another, 600 ms apart, so each burst is processed before the next.
        let weak = ui.as_weak();
        let l2 = l.clone();
        let step = Rc::new(std::cell::Cell::new(0u32));
        let timer = slint::Timer::default();
        if !auto {
            slint::run_event_loop().ok();
            let t = ui.get_text();
            log(&l, &format!("== cuối: {:?} [{}]", t.as_str(), cps(&t)));
            return;
        }
        let hwnd_cell: Rc<std::cell::Cell<HWND>> = Rc::new(std::cell::Cell::new(std::ptr::null_mut()));
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(600), move || {
            let Some(ui) = weak.upgrade() else { return };
            let l = &l2;
            let n = step.get();
            step.set(n + 1);
            let hwnd = hwnd_cell.get();
            let report = |name: &str| {
                let t = ui.get_text();
                log(l, &format!("== {name}: {:?} [{}]", t.as_str(), cps(&t)));
            };
            match n {
                0 => {
                    let h = my_window();
                    hwnd_cell.set(h);
                    unsafe {
                        let mut li = LASTINPUTINFO { cbSize: 8, dwTime: 0 };
                        GetLastInputInfo(&mut li);
                        log(l, &format!("idle {} s", GetTickCount().wrapping_sub(li.dwTime) / 1000));
                        // Windows only lets the foreground thread hand over the foreground.
                        let fg = GetForegroundWindow();
                        let fg_thread = GetWindowThreadProcessId(fg, std::ptr::null_mut());
                        let me = GetCurrentThreadId();
                        AttachThreadInput(me, fg_thread, 1);
                        BringWindowToTop(h);
                        SetForegroundWindow(h);
                        AttachThreadInput(me, fg_thread, 0);
                    }
                    log(l, &format!("hwnd found={} foreground={}", !h.is_null(), unsafe { GetForegroundWindow() } == h));
                }
                1 => {
                    log(l, "-- A: gói Unicode trực tiếp: 'a', 'á', Backspace, 'ệ'");
                    let _ = uni_tap(l, hwnd, 'a' as u16)
                        && uni_tap(l, hwnd, 'á' as u16)
                        && vk_tap(l, hwnd, VK_BACK)
                        && uni_tap(l, hwnd, 'ệ' as u16);
                }
                2 => {
                    report("A");
                    ui.set_text("".into());
                    log(l, "-- B: phím thường v i e e t j <space> (UniKey Telex sẽ đổi thành 'việt ')");
                    for vk in [b'V', b'I', b'E', b'E', b'T', b'J'] {
                        if !vk_tap(l, hwnd, vk as VIRTUAL_KEY) {
                            break;
                        }
                    }
                    let _ = vk_tap(l, hwnd, VK_SPACE);
                }
                3 => {}
                4 => {
                    report("B");
                    ui.set_text("".into());
                    log(l, "-- C: gõ chậm a s <space> (UniKey: 'á ')");
                    let _ = vk_tap(l, hwnd, b'A' as VIRTUAL_KEY);
                }
                5 => {
                    let _ = vk_tap(l, hwnd, b'S' as VIRTUAL_KEY);
                }
                6 => {
                    let _ = vk_tap(l, hwnd, VK_SPACE);
                }
                7 => {}
                8 => {
                    report("C");
                    log(l, "xong");
                    let _ = slint::quit_event_loop();
                }
                _ => {}
            }
        });
        slint::run_event_loop().unwrap();
        drop(timer);
    }
}
