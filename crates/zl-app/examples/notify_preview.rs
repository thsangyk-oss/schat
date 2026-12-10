//! Render the PC notification popup and ticker (ui/notify.slint) to PNGs, headless:
//!   cargo run -p zl-app --example notify_preview -- <out-dir>

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{Color, ComponentHandle, ModelRc, PhysicalSize, VecModel};
use zl_app::{CallWindow, NoteCard, NotifyWindow, Theme, TickItem, TickerWindow};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn render(window: &MinimalSoftwareWindow, w: u32, h: u32, path: &str) {
    window.set_size(PhysicalSize::new(w, h));
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
    }
    let mut img = image::RgbaImage::new(w, h);
    for (i, p) in buf.iter().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let bg = if (x / 8 + y / 8) % 2 == 0 { 170u32 } else { 200 };
        let a = p.alpha as u32;
        let mix = |c: u8| (c as u32 + bg * (255 - a) / 255).min(255) as u8;
        img.put_pixel(x, y, image::Rgba([mix(p.red), mix(p.green), mix(p.blue), 255]));
    }
    img.save(path).expect("save png");
    println!("{path}");
}

fn card(thread: &str, source: i32, chat: &str, lines: &str, count: i32, replying: bool, rgb: (u8, u8, u8)) -> NoteCard {
    NoteCard {
        thread: thread.into(),
        source,
        chat: chat.into(),
        initials: chat.split_whitespace().filter_map(|w| w.chars().next()).take(2).collect::<String>().into(),
        color: Color::from_rgb_u8(rgb.0, rgb.1, rgb.2),
        lines: lines.into(),
        count,
        time: "14:32".into(),
        replying,
        can_reply: source != 2,
        ..Default::default()
    }
}

fn main() -> anyhow::Result<()> {
    let out = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let cards = vec![
        card("1", 0, "Nhóm gia đình", "Mẹ: Chiều nay ai về ăn cơm không?\nBa: Ba về trễ nha\nLan: Con về lúc 6h", 3, false, (230, 120, 60)),
        card("tg:2", 1, "Rust Việt Nam › Hỏi đáp", "Minh: Có ai dùng Slint 1.19 chưa, StyledText chạy ổn không?", 1, false, (60, 150, 220)),
        card("3", 0, "Lan Nguyễn", "Tối nay đi xem phim không?", 1, true, (160, 90, 200)),
    ];
    for dark in [false, true] {
        let ui = NotifyWindow::new()?;
        ui.global::<Theme>().set_dark(dark);
        ui.set_cards(ModelRc::new(VecModel::from(cards.clone())));
        ui.show()?;
        let h = 14 * 2 + 130 * 2 + 176 + 10 * 2;
        render(&window, 388, h, &format!("{out}/notify-popup-{}.png", if dark { "dark" } else { "light" }));
        ui.hide()?;
    }
    let t = TickerWindow::new()?;
    t.set_items(ModelRc::new(VecModel::from(vec![
        TickItem { thread: "1".into(), source: 0, chat: "Nhóm gia đình".into(), text: "Mẹ: Chiều nay ai về ăn cơm không?".into() },
        TickItem { thread: "tg:2".into(), source: 1, chat: "Rust Việt Nam".into(), text: "Minh: Có ai dùng Slint 1.19 chưa?".into() },
        TickItem { thread: "".into(), source: 2, chat: "Nhắc việc".into(), text: "Gọi điện cho khách lúc 15h".into() },
    ])));
    t.set_offset(10.0);
    t.show()?;
    render(&window, 1200, 38, &format!("{out}/notify-ticker.png"));
    t.hide()?;
    for (phase, status, dark) in [("ringing", "Cuộc gọi thoại đến…", false), ("connected", "01:23", false), ("ringing", "Cuộc gọi video đến…", true)] {
        let c = CallWindow::new()?;
        c.global::<Theme>().set_dark(dark);
        c.set_name("Lan Nguyễn".into());
        c.set_initials("LN".into());
        c.set_tint(Color::from_rgb_u8(160, 90, 200));
        c.set_phase(phase.into());
        c.set_status(status.into());
        c.set_video(status.contains("video"));
        c.show()?;
        render(&window, 440, 120, &format!("{out}/call-{phase}{}.png", if dark { "-dark" } else { "" }));
        c.hide()?;
    }
    Ok(())
}
