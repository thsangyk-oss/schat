//! Small helpers: formatting, local time, notifications, opening files.

use std::path::{Path, PathBuf};

use slint::Color;
use zl_client_core::zl_proto::{MediaInfo, MediaKind, MediaState, Message, MessageBody};

// -- text ---------------------------------------------------------------------------------------

pub fn text_of(b: &MessageBody) -> String {
    match b {
        MessageBody::Text { text, .. } => text.clone(),
        _ => String::new(),
    }
}

/// Thread-list preview of a message, like the server builds it.
pub fn preview(m: &Message) -> String {
    let body = if m.recalled {
        "Tin nhắn đã được thu hồi".to_string()
    } else {
        match &m.body {
            MessageBody::Text { text, .. } => text.clone(),
            MessageBody::Sticker { .. } => "Nhãn dán".into(),
            MessageBody::Link { title, url, .. } => format!("[Liên kết] {}", if title.is_empty() { url } else { title }),
            MessageBody::Media { items, caption } => match items.first().map(|i| i.kind) {
                Some(MediaKind::Photo) => "[Hình ảnh]".into(),
                Some(MediaKind::Video) => "[Video]".into(),
                Some(MediaKind::Voice) => "[Tin nhắn thoại]".into(),
                Some(MediaKind::Gif) => "[GIF]".into(),
                _ => format!("[Tệp] {caption}"),
            },
            MessageBody::Unsupported { kind, .. } => match zl_client_core::zl_proto::CallInfo::from_body(&m.body) {
                Some(c) => c.preview(),
                None if zl_client_core::zl_proto::ContactCard::from_body(&m.body).is_some() => {
                    zl_client_core::zl_proto::ContactCard::from_body(&m.body).unwrap_or_default().preview()
                }
                None => match zl_client_core::zl_proto::PollRef::from_body(&m.body) {
                    Some(p) if !p.notice.is_empty() => p.notice,
                    Some(p) => format!("[Bình chọn] {}", p.question),
                    None => format!("[{kind}]"),
                },
            },
        }
    };
    if m.outgoing { format!("Bạn: {body}") } else { body }
}

pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().filter(|w| w.chars().next().is_some_and(char::is_alphanumeric)).collect();
    let pick = |w: &str| w.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    match words.as_slice() {
        [] => "?".into(),
        [one] => pick(one),
        [.., a, b] => format!("{}{}", pick(a), pick(b)),
    }
}

pub fn tint(id: &str) -> Color {
    const P: [(u8, u8, u8); 8] =
        [(0x1e, 0x88, 0xe5), (0x43, 0xa0, 0x47), (0xf4, 0x51, 0x1e), (0x8e, 0x24, 0xaa), (0x00, 0x89, 0x7b), (0xd8, 0x1b, 0x60), (0x5e, 0x35, 0xb1), (0x6d, 0x4c, 0x41)];
    let h = id.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    let (r, g, b) = P[(h % P.len() as u32) as usize];
    Color::from_rgb_u8(r, g, b)
}

/// Lowercase and drop Vietnamese diacritics, for searching.
pub fn fold(s: &str) -> String {
    zl_client_core::zl_proto::fold(s)
}

/// "Nguyễn Thị Lan" → "Lan" (how Vietnamese address each other).
pub fn first_name(name: &str) -> String {
    name.split_whitespace().last().unwrap_or("").to_string()
}

/// Preview without the "Bạn: " prefix (quotes, pinned banner, menus).
pub fn preview_plain(m: &Message) -> String {
    let p = preview(m);
    p.strip_prefix("Bạn: ").map(str::to_string).unwrap_or(p)
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn notification_body(title: &str, m: &Message) -> String {
    let body = preview(m);
    if !m.sender_name.is_empty() && m.sender_name != title { format!("{}: {body}", m.sender_name) } else { body }
}

/// File name to save a media item under.
pub fn display_name(i: &MediaInfo) -> String {
    match i.kind {
        MediaKind::File => i.file_name.clone().unwrap_or_else(|| "tep".into()),
        MediaKind::Photo => format!("zl-anh-{}.jpg", i.id),
        MediaKind::Gif => format!("zl-anh-{}.gif", i.id),
        MediaKind::Video => format!("zl-video-{}.mp4", i.id),
        MediaKind::Voice => format!("zl-thoai-{}.aac", i.id),
    }
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn mime_for_name(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "aac" | "m4a" => "audio/aac",
        "mp3" => "audio/mpeg",
        "pdf" => "application/pdf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" | "pptx" => "application/vnd.ms-powerpoint",
        "txt" => "text/plain",
        "zip" => "application/zip",
        "apk" => "application/vnd.android.package-archive",
        _ => "*/*",
    }
}

// -- settings -----------------------------------------------------------------------------------

fn settings_path() -> PathBuf {
    zl_client_core::config_dir().join("ui.conf")
}

pub fn load_settings() -> crate::Settings {
    let text = std::fs::read_to_string(settings_path()).unwrap_or_default();
    let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{k}=")).map(str::trim).map(str::to_string));
    let flag = |k: &str| get(k).is_none_or(|v| v == "1");
    crate::Settings {
        dark: get("dark").map(|v| v == "1"),
        notify: flag("notify"),
        preview: flag("preview"),
        sound: flag("sound"),
        when_focused: flag("focused"),
        groups: get("groups").and_then(|v| v.parse().ok()).filter(|g| *g <= 2).unwrap_or(0),
        snooze_until: get("snooze").and_then(|v| v.parse().ok()).unwrap_or(0),
        bubbles: get("bubbles").is_some_and(|v| v == "1"),
        bubble_threads: get("bubble_threads")
            .map(|v| v.split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_string).collect())
            .unwrap_or_default(),
        bubble_pos: get("bubble_pos").and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
        }),
        local_features: get("local_features")
            .map(|v| {
                v.split(',')
                    .filter_map(|kv| kv.split_once(':'))
                    .map(|(k, v)| (k.trim().to_string(), v.trim() == "1"))
                    .collect()
            })
            .unwrap_or_default(),
        lock_pin: get("lock_pin").unwrap_or_default(),
        lock_after_min: get("lock_after").and_then(|v| v.parse().ok()).unwrap_or(5),
        tg: {
            let d = crate::TgNotify::default();
            let b = |k: &str, def: bool| get(k).map_or(def, |v| v == "1");
            crate::TgNotify {
                notify: b("tg_notify", d.notify),
                preview: b("tg_preview", d.preview),
                sound: b("tg_sound", d.sound),
                groups: get("tg_groups").and_then(|v| v.parse().ok()).filter(|g| *g <= 2).unwrap_or(d.groups),
                channels: b("tg_channels", d.channels),
            }
        },
        ring_short: get("ring_short").is_some_and(|v| v == "1"),
        pc: {
            let d = crate::PcNotify::default();
            let n = |k: &str, def: u32, max: u32| get(k).and_then(|v| v.parse::<u32>().ok()).filter(|v| *v <= max).unwrap_or(def);
            crate::PcNotify {
                style: n("pc_style", d.style as u32, 2) as u8,
                corner: n("pc_corner", d.corner as u32, 3) as u8,
                secs: n("pc_secs", d.secs, 600),
                speed: n("pc_speed", d.speed as u32, 3) as u8,
                ticker_bottom: get("pc_ticker_bottom").is_some_and(|v| v == "1"),
                group: get("pc_group").is_none_or(|v| v == "1"),
                sound_zalo: n("pc_sound_zalo", d.sound_zalo as u32, 9) as u8,
                sound_tg: n("pc_sound_tg", d.sound_tg as u32, 9) as u8,
            }
        },
    }
}

pub fn save_settings(s: &crate::Settings) {
    let mut out = String::new();
    if let Some(d) = s.dark {
        out.push_str(&format!("dark={}\n", u8::from(d)));
    }
    out.push_str(&format!("notify={}\n", u8::from(s.notify)));
    out.push_str(&format!("preview={}\n", u8::from(s.preview)));
    out.push_str(&format!("sound={}\n", u8::from(s.sound)));
    out.push_str(&format!("focused={}\n", u8::from(s.when_focused)));
    out.push_str(&format!("groups={}\n", s.groups));
    out.push_str(&format!("snooze={}\n", s.snooze_until));
    out.push_str(&format!("bubbles={}\n", u8::from(s.bubbles)));
    out.push_str(&format!("bubble_threads={}\n", s.bubble_threads.join(",")));
    if let Some((x, y)) = s.bubble_pos {
        out.push_str(&format!("bubble_pos={x},{y}\n"));
    }
    let mut local: Vec<String> = s.local_features.iter().map(|(k, v)| format!("{k}:{}", u8::from(*v))).collect();
    local.sort();
    out.push_str(&format!("local_features={}\n", local.join(",")));
    out.push_str(&format!("lock_pin={}\n", s.lock_pin));
    out.push_str(&format!("lock_after={}\n", s.lock_after_min));
    out.push_str(&format!(
        "tg_notify={}\ntg_preview={}\ntg_sound={}\ntg_groups={}\ntg_channels={}\n",
        u8::from(s.tg.notify),
        u8::from(s.tg.preview),
        u8::from(s.tg.sound),
        s.tg.groups,
        u8::from(s.tg.channels)
    ));
    out.push_str(&format!("ring_short={}\n", u8::from(s.ring_short)));
    let p = &s.pc;
    out.push_str(&format!(
        "pc_style={}\npc_corner={}\npc_secs={}\npc_speed={}\npc_ticker_bottom={}\npc_group={}\npc_sound_zalo={}\npc_sound_tg={}\n",
        p.style,
        p.corner,
        p.secs,
        p.speed,
        u8::from(p.ticker_bottom),
        u8::from(p.group),
        p.sound_zalo,
        p.sound_tg
    ));
    let path = settings_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, out);
}

pub fn reaction_emoji(code: &str) -> String {
    match code {
        "/-heart" => "❤️",
        "/-strong" => "👍",
        ":>" => "😆",
        ":o" => "😮",
        ":-((" => "😢",
        ":-h" => "😠",
        "/-weak" => "👎",
        other => other,
    }
    .to_string()
}

// -- media --------------------------------------------------------------------------------------

/// Display size for a thumbnail within `max_w` × `max_h`.
pub fn fit(w: u32, h: u32, max_w: f32, max_h: f32) -> (f32, f32) {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let s = (max_w / w).min(max_h / h).min(1.0).max(0.1);
    (w * s, h * s)
}

pub(crate) fn size_text(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n => format!("{} KB", n.div_ceil(1024)),
    }
}

pub fn media_note(i: &MediaInfo, has_image: bool) -> String {
    let size = i.size_bytes.map(|s| format!("{} · ", size_text(s))).unwrap_or_default();
    let visual = matches!(i.kind, MediaKind::Photo | MediaKind::Video | MediaKind::Gif);
    match i.original {
        MediaState::Expired => "Bản gốc đã hết hạn trên Zalo".into(),
        MediaState::Failed => "Server không tải được bản gốc".into(),
        MediaState::WaitingForWifi => "Bản gốc chờ Wi-Fi · chạm để tải ngay".into(),
        MediaState::Pending if visual && !has_image => "Đang tải…".into(),
        MediaState::Pending => "Server đang tải bản gốc…".into(),
        MediaState::Ready if visual && has_image => String::new(),
        MediaState::Ready => format!("{size}chạm để mở"),
    }
}

/// The cache stores files without extensions; give the opener a name it understands.
pub fn with_extension_for(path: &Path, info: &MediaInfo) -> PathBuf {
    let name = match info.kind {
        MediaKind::File => info.file_name.clone().unwrap_or_else(|| "tep".into()),
        MediaKind::Photo => "anh.jpg".into(),
        MediaKind::Gif => "anh.gif".into(),
        MediaKind::Video => "video.mp4".into(),
        MediaKind::Voice => "thoai.aac".into(),
    };
    let name: String = name.chars().filter(|c| !matches!(c, '/' | '\\') && !c.is_control()).collect();
    let dir = path.parent().unwrap_or(Path::new(".")).join("open").join(&info.id);
    let target = dir.join(name.trim_start_matches('.'));
    if !target.exists() {
        let _ = std::fs::create_dir_all(&dir);
        if std::fs::hard_link(path, &target).is_err() {
            let _ = std::fs::copy(path, &target);
        }
    }
    target
}

pub fn open_file(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        // `start` picks the default app for files and the browser for links; no console window.
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]).arg(path).creation_flags(0x0800_0000);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(path);
        c
    };
    #[cfg(target_os = "android")]
    {
        let _ = path;
        return Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "mở tệp trên Android sẽ có ở bản sau"));
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "android")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(path);
        c
    };
    #[cfg(not(target_os = "android"))]
    return cmd.spawn().map(|_| ());
}

/// Android has no stderr to look at: keep the last panic in a file inside the app's storage.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn log_panics_to(path: PathBuf) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let _ = std::fs::write(&path, format!("{info}\n{bt}"));
        android_log(&format!("panic: {info}"));
        prev(info);
    }));
}

// -- notifications ------------------------------------------------------------------------------

#[cfg_attr(target_os = "android", allow(dead_code))]
/// Linux: a new-message notification; clicking it opens the chat.
#[cfg(all(unix, not(target_os = "android")))]
pub fn notify(thread: &str, summary: String, body: String) {
    let thread = thread.to_string();
    std::thread::spawn(move || {
        let shown = notify_rust::Notification::new()
            .appname("Schat")
            .summary(&summary)
            .body(&body)
            .icon("mail-unread")
            .action("default", "Mở")
            .show();
        if let Ok(h) = shown {
            h.wait_for_action(|action| {
                if action == "default" {
                    let thread = thread.clone();
                    crate::on_ui(move |a| a.open_from_notification(&thread));
                }
            });
        }
    });
}

/// A plain desktop notification (Linux).
#[cfg(all(unix, not(target_os = "android")))]
pub fn notify_text(title: &str, body: &str) {
    let (summary, body) = (title.to_string(), body.to_string());
    std::thread::spawn(move || {
        let _ = notify_rust::Notification::new().appname("Schat").summary(&summary).body(&body).icon("call-start").show();
    });
}

// -- local time ---------------------------------------------------------------------------------

/// The next `hour:minute` local time after now, in ms since the epoch.
pub fn next_local_time(hour: i64, minute: i64) -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let offset = utc_offset(now);
    let local_now = now + offset;
    let mut at = local_now.div_euclid(86_400) * 86_400 + hour * 3600 + minute * 60;
    if at <= local_now {
        at += 86_400;
    }
    (at - offset) * 1000
}

/// `(year, month, day, hour, minute, days since epoch in local time)`.
fn local(ts_ms: i64) -> (i32, u32, u32, u32, u32, i64) {
    let secs = ts_ms.div_euclid(1000);
    let offset = utc_offset(secs);
    let t = secs + offset;
    let days = t.div_euclid(86_400);
    let rem = t.rem_euclid(86_400);
    let (y, mo, d) = civil(days);
    (y, mo, d, (rem / 3600) as u32, ((rem % 3600) / 60) as u32, days)
}

#[cfg(unix)]
#[allow(deprecated)] // libc::time_t: musl width change; we only pass it straight back
fn utc_offset(secs: i64) -> i64 {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: localtime_r writes into our zeroed struct and reads only `t`.
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return 7 * 3600;
    }
    tm.tm_gmtoff
}

/// Windows: the zone's current bias (DST as of now, which is what Vietnam never has anyway).
#[cfg(windows)]
fn utc_offset(_secs: i64) -> i64 {
    #[repr(C)]
    struct SystemTime([u16; 8]);
    #[repr(C)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTime,
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformation(tz: *mut TimeZoneInformation) -> u32;
    }
    let mut tz: TimeZoneInformation = unsafe { std::mem::zeroed() };
    // SAFETY: the struct matches TIME_ZONE_INFORMATION and is only written by the call.
    let r = unsafe { GetTimeZoneInformation(&mut tz) };
    let extra = match r {
        1 => tz.standard_bias,
        2 => tz.daylight_bias,
        0 => 0,
        _ => return 7 * 3600,
    };
    -i64::from(tz.bias + extra) * 60
}

#[cfg(not(any(unix, windows)))]
fn utc_offset(_secs: i64) -> i64 {
    7 * 3600
}

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's algorithm.
fn civil(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as i32;
    (y, m, d)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// "20:30 05/12/2026".
pub fn when_label(ts_ms: i64) -> String {
    let (y, mo, d, h, mi, _) = local(ts_ms);
    format!("{h:02}:{mi:02} {d:02}/{mo:02}/{y}")
}

/// Days since 1970-01-01 of a civil date (inverse of `civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// A local time typed by the user: "20:30", "20:30 5/12", "20:30 05/12/2026", "5/12 20:30"
/// (a bare time already past means tomorrow) → ms since the epoch.
pub fn parse_when(s: &str) -> Option<i64> {
    let mut time: Option<(i64, i64)> = None;
    let mut date: Option<(i64, i64, Option<i64>)> = None;
    for tok in s.split_whitespace() {
        if let Some((h, m)) = tok.split_once([':', 'h', 'g']) {
            let h: i64 = h.parse().ok()?;
            let m: i64 = if m.is_empty() { 0 } else { m.parse().ok()? };
            if !(0..24).contains(&h) || !(0..60).contains(&m) {
                return None;
            }
            time = Some((h, m));
        } else if tok.contains('/') || tok.contains('-') {
            let p: Vec<i64> = tok.split(['/', '-']).filter_map(|x| x.parse().ok()).collect();
            date = match p.as_slice() {
                [d, m] => Some((*d, *m, None)),
                [d, m, y] if *y < 100 => Some((*d, *m, Some(2000 + y))),
                [d, m, y] => Some((*d, *m, Some(*y))),
                _ => return None,
            };
        } else {
            return None;
        }
    }
    let (h, mi) = time?;
    let now = now_ms();
    let Some((d, m, y)) = date else { return Some(next_local_time(h, mi)) };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (cy, ..) = local(now);
    let mut year = y.unwrap_or(i64::from(cy));
    let at = |year: i64| {
        let local_s = days_from_civil(year, m, d) * 86_400 + h * 3600 + mi * 60;
        (local_s - utc_offset(local_s)) * 1000
    };
    if y.is_none() && at(year) < now {
        year += 1;
    }
    Some(at(year))
}

pub fn clock(ts_ms: i64) -> String {
    let (_, _, _, h, mi, _) = local(ts_ms);
    format!("{h:02}:{mi:02}")
}

pub fn same_day(a: i64, b: i64) -> bool {
    local(a).5 == local(b).5
}

pub fn day_label(ts_ms: i64) -> String {
    let (y, mo, d, _, _, day) = local(ts_ms);
    let today = local(now_ms()).5;
    match today - day {
        0 => "Hôm nay".into(),
        1 => "Hôm qua".into(),
        _ => format!("{d:02}/{mo:02}/{y}"),
    }
}

/// Thread-list time: clock for today, weekday-ish date otherwise.
pub fn short_time(ts_ms: i64) -> String {
    if ts_ms <= 0 {
        return String::new();
    }
    let (y, mo, d, _, _, day) = local(ts_ms);
    let (ty, ..) = local(now_ms());
    let today = local(now_ms()).5;
    match today - day {
        0 => clock(ts_ms),
        1 => "Hôm qua".into(),
        _ if y == ty => format!("{d:02}/{mo:02}"),
        _ => format!("{d:02}/{mo:02}/{}", y % 100),
    }
}

// -- @mentions ----------------------------------------------------------------------------------

/// Link target of a mention in a message's styled text (chat.rs opens the 1-1 chat).
pub const MENTION_LINK: &str = "zl-user:";

/// Markdown for a text with @mentions (UTF-16 positions, as Zalo sends them): each mention
/// becomes its name in bold, linked to `zl-user:<uid>` (drawn in the accent colour), without the
/// "@"; everything else is escaped so it shows as typed. None when there is nothing to style.
pub fn mention_markdown(text: &str, mentions: &[zl_client_core::zl_proto::Mention]) -> Option<String> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut spans: Vec<(usize, usize, &str)> = mentions
        .iter()
        .map(|m| (m.pos as usize, (m.pos + m.len) as usize, m.user.as_str()))
        .filter(|(a, b, _)| a < b && *b <= units.len())
        .collect();
    spans.sort_by_key(|s| s.0);
    spans.dedup_by(|b, a| b.0 < a.1); // drop overlaps
    if spans.is_empty() {
        return None;
    }
    let plain = |u: &[u16]| String::from_utf16_lossy(u);
    let mut out = String::new();
    let mut at = 0;
    for (a, b, user) in spans {
        out.push_str(&md_escape(&plain(&units[at..a])));
        let name = plain(&units[a..b]);
        let name = name.strip_prefix('@').unwrap_or(&name).trim();
        let target = if user == "-1" { "all" } else { user };
        out.push_str(&format!("[**{}**]({MENTION_LINK}{})", md_escape(name), target.replace([' ', '(', ')', '<', '>'], "")));
        at = b;
    }
    out.push_str(&md_escape(&plain(&units[at..])));
    Some(out)
}

/// "@Name" of known members in `text` (longest names first, no overlaps), with UTF-16 offsets.
pub fn guess_mentions<'a>(text: &str, members: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<zl_client_core::zl_proto::Mention> {
    let mut names: Vec<(&str, &str)> = members.filter(|(_, n)| !n.trim().is_empty()).collect();
    names.sort_by_key(|(_, n)| std::cmp::Reverse(n.chars().count()));
    let mut taken: Vec<(usize, usize)> = Vec::new();
    let mut out = Vec::new();
    for (uid, name) in names {
        let needle = format!("@{name}");
        let mut from = 0;
        while let Some(i) = text[from..].find(&needle) {
            let (a, b) = (from + i, from + i + needle.len());
            from = b;
            // The name must end there (not "@An" inside "@Anh").
            if text[b..].chars().next().is_some_and(|c| c.is_alphanumeric()) {
                continue;
            }
            if taken.iter().any(|&(x, y)| a < y && x < b) {
                continue;
            }
            taken.push((a, b));
            let pos = text[..a].encode_utf16().count() as u32;
            let len = needle.encode_utf16().count() as u32;
            out.push(zl_client_core::zl_proto::Mention { user: uid.to_string(), pos, len });
        }
    }
    out.sort_by_key(|m| m.pos);
    out
}

/// Escape text for Slint's markdown so it is shown literally; line breaks stay line breaks.
fn md_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\\n"),
            '\r' => {}
            c if c.is_ascii_punctuation() => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn guesses_own_mentions() {
        let text = "Chào @Anh Tú và @An, nhờ @Anh xem";
        let ms = super::guess_mentions(text, [("1", "Anh"), ("2", "Anh Tú"), ("3", "An")].into_iter());
        let got: Vec<(&str, u32, u32)> = ms.iter().map(|m| (m.user.as_str(), m.pos, m.len)).collect();
        assert_eq!(got, vec![("2", 5, 7), ("3", 16, 3), ("1", 25, 4)]);
    }

    #[test]
    fn mentions_become_bold_links_without_at() {
        use zl_client_core::zl_proto::Mention;
        let text = "Chào @Lan và @Bảo Phạm (1*2)";
        let m = |pos: usize, len: usize, user: &str| Mention { user: user.into(), pos: pos as u32, len: len as u32 };
        let md = super::mention_markdown(text, &[m(5, 4, "111"), m(13, 9, "222")]).unwrap();
        assert_eq!(md, "Chào [**Lan**](zl-user:111) và [**Bảo Phạm**](zl-user:222) \\(1\\*2\\)");
        assert!(super::mention_markdown("không ai", &[]).is_none());
        // out of range / overlapping spans are ignored
        assert!(super::mention_markdown("@A", &[m(0, 9, "1")]).is_none());
        let styled = slint::StyledText::from_markdown(&md);
        assert!(styled.is_ok());
    }

    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_454), (2026, 1, 1));
        assert_eq!(civil(-1), (1969, 12, 31));
    }

    #[test]
    fn folding_and_initials() {
        assert_eq!(fold("Huỳnh Văn Rôt"), "huynh van rot");
        assert_eq!(fold("ĐẶNG"), "dang");
        assert_eq!(first_name("Nguyễn Thị Lan"), "Lan");
        assert_eq!(initials("Huynh Văn Rôt"), "VR");
        assert_eq!(initials("Misa"), "M");
        assert_eq!(initials("❤NGTQ Xuyên Á"), "XÁ");
        assert_eq!(initials(""), "?");
    }
}

/// Write one line to logcat (`adb logcat -s zl-sv`); no-op off Android.
pub fn android_log(text: &str) {
    #[cfg(target_os = "android")]
    {
        unsafe extern "C" {
            fn __android_log_write(prio: i32, tag: *const std::ffi::c_char, text: *const std::ffi::c_char) -> i32;
        }
        let text = std::ffi::CString::new(text.replace('\0', " ")).unwrap_or_default();
        // SAFETY: both pointers are valid NUL-terminated strings for the duration of the call.
        unsafe { __android_log_write(6 /* ERROR */, c"zl-sv".as_ptr(), text.as_ptr()) };
    }
    #[cfg(not(target_os = "android"))]
    let _ = text;
}
