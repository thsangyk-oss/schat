//! Windows toast notifications that lead back into the app: clicking one opens its chat, and
//! the reply box under a message sends without opening anything.
//!
//! Toasts are shown under our own AppUserModelID, registered per user in
//! `HKCU\Software\Classes\AppUserModelId` (name + icon; no shortcut or COM server needed). The
//! `Activated` event arrives in this process while it runs, which it always does (tray).

use std::collections::VecDeque;
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};

use windows::core::{Interface, HSTRING};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::{IPropertyValue, TypedEventHandler};
use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager};

const AUMID: &str = "dev.zlsv.ZlApp";
/// Toasts kept alive so their `Activated` handlers stay registered (Action Center).
const KEEP: usize = 30;

/// What the user did with a toast.
pub enum Action {
    /// Clicked: open this thread (empty: just show the window).
    Open(String),
    /// Typed into the reply box and pressed Gửi.
    Reply { thread: String, text: String },
    /// "Đã đọc".
    Read(String),
    /// "Tắt 1 giờ".
    Mute(String),
}

/// A message toast (notice.rs builds it).
#[derive(Default)]
pub struct Toast {
    /// The thread ("" for a toast that only brings the window up).
    pub tag: String,
    pub title: String,
    /// The latest messages, one per line.
    pub lines: Vec<String>,
    /// Small grey line at the bottom ("Zalo · 3 tin mới").
    pub attribution: String,
    /// Action Center header grouping the toasts: (id, title), e.g. ("zalo", "Zalo").
    pub header: Option<(String, String)>,
    /// Round picture on the left (a PNG file).
    pub avatar: Option<std::path::PathBuf>,
    pub reply: bool,
    /// "Đã đọc" and "Tắt 1 giờ".
    pub buttons: bool,
    pub silent: bool,
    /// `ms-winsoundevent:` name ("" = the default sound).
    pub sound: String,
}

enum Job {
    Show(Toast),
    Remove(String),
}

static QUEUE: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();

/// Register the app id and start the toast thread; `on_action` runs on that thread's callbacks.
pub fn init(on_action: impl Fn(Action) + Send + Sync + 'static) {
    register_aumid();
    let (tx, rx) = mpsc::channel::<Job>();
    if QUEUE.set(Mutex::new(tx)).is_err() {
        return;
    }
    let on_action = std::sync::Arc::new(on_action);
    std::thread::spawn(move || {
        let mut kept: VecDeque<ToastNotification> = VecDeque::new();
        let notifier = match ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID)) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("zl-sv: không tạo được toast: {e}");
                return;
            }
        };
        for job in rx {
            let t = match job {
                Job::Show(t) => t,
                Job::Remove(tag) => {
                    // The chat was read: its toast leaves the Action Center.
                    if let Ok(h) = ToastNotificationManager::History() {
                        let _ = h.RemoveGroupedTagWithId(&HSTRING::from(tag_of(&tag)), &HSTRING::from("msg"), &HSTRING::from(AUMID));
                    }
                    continue;
                }
            };
            let f = on_action.clone();
            match build(&t, move |a| f(a)) {
                Ok(toast) => {
                    if notifier.Show(&toast).is_ok() {
                        kept.push_back(toast);
                        while kept.len() > KEEP {
                            kept.pop_front();
                        }
                    }
                }
                Err(e) => eprintln!("zl-sv: toast lỗi: {e}"),
            }
        }
    });
}

/// Show a toast; a newer one of the same thread replaces it.
pub fn show(t: Toast) {
    send(Job::Show(t));
}

/// Take the toast of a thread away (it was read).
pub fn remove(thread: &str) {
    if !thread.is_empty() {
        send(Job::Remove(thread.to_string()));
    }
}

/// Anything else (calls): clicking only brings the window up.
pub fn plain(title: &str, body: &str) {
    send(Job::Show(Toast { title: title.into(), lines: vec![body.into()], ..Default::default() }));
}

/// Why Windows will not show our toasts right now, if it will not: notifications off for
/// zl-sv or for everything, a policy, or Do not disturb.
pub fn blocked() -> Option<String> {
    use windows::UI::Notifications::{NotificationSetting, ToastNotificationMode};
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID)).ok()?;
    let why = match notifier.Setting().ok()? {
        NotificationSetting::Enabled => None,
        NotificationSetting::DisabledForApplication => Some("Windows đang tắt thông báo của Schat"),
        NotificationSetting::DisabledForUser => Some("Thông báo của Windows đang tắt cho mọi ứng dụng"),
        NotificationSetting::DisabledByGroupPolicy => Some("Thông báo bị chặn bởi chính sách của máy (Group Policy)"),
        _ => Some("Windows không cho Schat gửi thông báo"),
    };
    if let Some(w) = why {
        return Some(w.into());
    }
    let mode = ToastNotificationManager::GetDefault().and_then(|m| m.NotificationMode()).ok()?;
    if mode == ToastNotificationMode::PriorityOnly {
        Some("Windows đang bật Không làm phiền (chỉ ứng dụng ưu tiên): thông báo chỉ vào trung tâm thông báo, không hiện lên".into())
    } else if mode == ToastNotificationMode::AlarmsOnly {
        Some("Windows đang bật Không làm phiền: thông báo không hiện lên".into())
    } else {
        None
    }
}

fn send(j: Job) {
    if let Some(q) = QUEUE.get() {
        if let Ok(q) = q.lock() {
            let _ = q.send(j);
        }
    }
}

/// Tags are limited to 64 characters; thread ids are far shorter.
fn tag_of(thread: &str) -> String {
    thread.chars().take(64).collect()
}

fn esc(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn xml(t: &Toast) -> String {
    let tag = esc(&t.tag);
    let mut actions = String::new();
    if !t.tag.is_empty() {
        if t.reply {
            actions.push_str(&format!(
                r#"<input id="reply" type="text" placeHolderContent="Trả lời…"/><action content="Gửi" arguments="reply:{tag}" hint-inputId="reply" activationType="foreground"/>"#
            ));
        }
        if t.buttons {
            actions.push_str(&format!(
                r#"<action content="Đã đọc" arguments="read:{tag}" activationType="foreground"/><action content="Tắt 1 giờ" arguments="mute:{tag}" activationType="foreground"/>"#
            ));
        }
    }
    let actions = if actions.is_empty() { String::new() } else { format!("<actions>{actions}</actions>") };
    let audio = if t.silent {
        r#"<audio silent="true"/>"#.to_string()
    } else if !t.sound.is_empty() {
        format!(r#"<audio src="ms-winsoundevent:{}"/>"#, esc(&t.sound))
    } else {
        String::new()
    };
    let avatar = t
        .avatar
        .as_ref()
        .map(|p| format!(r#"<image placement="appLogoOverride" hint-crop="circle" src="{}"/>"#, esc(&p.display().to_string())))
        .unwrap_or_default();
    let attribution = if t.attribution.is_empty() { String::new() } else { format!(r#"<text placement="attribution">{}</text>"#, esc(&t.attribution)) };
    let header = t
        .header
        .as_ref()
        .map(|(id, title)| format!(r#"<header id="{}" title="{}" arguments="open:"/>"#, esc(id), esc(title)))
        .unwrap_or_default();
    format!(
        r#"<toast launch="open:{tag}">{header}<visual><binding template="ToastGeneric"><text hint-maxLines="1">{}</text><text>{}</text>{avatar}{attribution}</binding></visual>{actions}{audio}</toast>"#,
        esc(&t.title),
        esc(&t.lines.join("\n")),
    )
}

fn build(t: &Toast, on_action: impl Fn(Action) + Send + 'static) -> windows::core::Result<ToastNotification> {
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml(t)))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    if !t.tag.is_empty() {
        toast.SetTag(&HSTRING::from(tag_of(&t.tag)))?;
        toast.SetGroup(&HSTRING::from("msg"))?;
    }
    toast.Activated(&TypedEventHandler::new(move |_, args: windows::core::Ref<'_, windows::core::IInspectable>| {
        let Some(args) = args.ok().ok().and_then(|a| a.cast::<ToastActivatedEventArgs>().ok()) else { return Ok(()) };
        let arg = args.Arguments().map(|h| h.to_string()).unwrap_or_default();
        if let Some(thread) = arg.strip_prefix("reply:") {
            let text = args
                .UserInput()
                .and_then(|v| v.Lookup(&HSTRING::from("reply")))
                .and_then(|v| v.cast::<IPropertyValue>())
                .and_then(|p| p.GetString())
                .map(|h| h.to_string())
                .unwrap_or_default();
            if text.trim().is_empty() {
                on_action(Action::Open(thread.to_string()));
            } else {
                on_action(Action::Reply { thread: thread.to_string(), text });
            }
        } else if let Some(thread) = arg.strip_prefix("read:") {
            on_action(Action::Read(thread.to_string()));
        } else if let Some(thread) = arg.strip_prefix("mute:") {
            on_action(Action::Mute(thread.to_string()));
        } else {
            on_action(Action::Open(arg.strip_prefix("open:").unwrap_or_default().to_string()));
        }
        Ok(())
    }))?;
    Ok(toast)
}

/// `HKCU\Software\Classes\AppUserModelId\dev.zlsv.ZlApp`: the name and icon Windows shows on
/// our toasts. The icon is written next to the app's data.
fn register_aumid() {
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_SZ};
    let icon = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("zl-sv").join("icon.png"));
    if let Some(p) = &icon {
        let png: &[u8] = include_bytes!("../data/brand/schat-256.png");
        if std::fs::read(p).ok().as_deref() != Some(png) {
            let _ = std::fs::create_dir_all(p.parent().unwrap());
            let _ = std::fs::write(p, png);
        }
    }
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let path = wide(&format!("Software\\Classes\\AppUserModelId\\{AUMID}"));
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: plain Win32 registry calls with NUL-terminated UTF-16 strings we own.
    unsafe {
        if RegCreateKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, std::ptr::null(), 0, KEY_WRITE, std::ptr::null(), &mut key, std::ptr::null_mut()) != 0 {
            return;
        }
        let set = |name: &str, value: &str| {
            let n = wide(name);
            let v = wide(value);
            RegSetValueExW(key, n.as_ptr(), 0, REG_SZ, v.as_ptr() as *const u8, (v.len() * 2) as u32);
        };
        set("DisplayName", "Schat");
        if let Some(p) = &icon {
            set("IconUri", &p.display().to_string());
        }
        RegCloseKey(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_xml_escapes_and_offers_reply() {
        let t = Toast { tag: "123".into(), title: "A & B".into(), lines: vec!["<hi> \"x\"".into(), "2".into()], reply: true, buttons: true, ..Default::default() };
        let x = xml(&t);
        assert!(x.contains("A &amp; B") && x.contains("&lt;hi&gt; &quot;x&quot;\n2"));
        assert!(x.contains(r#"arguments="reply:123""#) && x.contains(r#"launch="open:123""#));
        assert!(x.contains(r#"arguments="read:123""#) && x.contains(r#"arguments="mute:123""#));
        let p = Toast { title: "Gọi".into(), lines: vec!["đến".into()], silent: true, ..Default::default() };
        assert!(!xml(&p).contains("<actions>") && xml(&p).contains("silent"));
        let h = Toast { tag: "1".into(), header: Some(("zalo".into(), "Zalo".into())), sound: "Notification.IM".into(), ..Default::default() };
        assert!(xml(&h).contains(r#"<header id="zalo" title="Zalo""#) && xml(&h).contains("ms-winsoundevent:Notification.IM"));
    }
}
