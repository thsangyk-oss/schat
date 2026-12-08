//! Render the chat bubble window (collapsed with 1–5 chats, fanned out) to PNGs over a gray
//! checker, headless:  cargo run -p zl-app --example bubble_preview -- <out-dir>

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{Color, ComponentHandle, Image, ModelRc, PhysicalSize, VecModel};
use zl_app::{BubbleItem, BubbleWindow};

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

fn main() -> anyhow::Result<()> {
    let out = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let ui = BubbleWindow::new()?;
    ui.show()?;
    let logo = Image::load_from_path(std::path::Path::new("data/brand/schat-128.png")).unwrap_or_default();
    let item = |id: &str, name: &str, ini: &str, rgb: u32, pic: bool, unread: i32| BubbleItem {
        id: id.into(),
        name: name.into(),
        initials: ini.into(),
        color: Color::from_rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8),
        avatar: if pic { logo.clone() } else { Image::default() },
        has_avatar: pic,
        unread,
    };
    let all = vec![
        item("1", "Vợ yêu ❤️", "VY", 0xd81b60, false, 2),
        item("2", "Gia đình 🏠", "GĐ", 0x43a047, true, 5),
        item("3", "Dự án zl-sv rất là dài tên nhóm luôn", "DA", 0x5e35b1, false, 0),
        item("4", "Nguyễn Minh Anh", "MA", 0x1e88e5, false, 1),
        item("5", "Lớp K62", "LK", 0xf4511e, false, 120),
    ];
    for n in 1..=5 {
        let v: Vec<BubbleItem> = all[..n].to_vec();
        let total = v.iter().map(|i| i.unread).sum();
        ui.set_items(ModelRc::new(VecModel::from(v)));
        ui.set_total(total);
        ui.set_expanded(false);
        render(&window, 70, 70, &format!("{out}/bubble-{n}.png"));
    }
    ui.set_items(ModelRc::new(VecModel::from(all[..4].to_vec())));
    ui.set_expanded(true);
    ui.set_up(true);
    ui.set_pills_left(true);
    render(&window, 270, 350, &format!("{out}/bubble-open-up-left.png"));
    ui.set_up(false);
    ui.set_pills_left(false);
    render(&window, 270, 350, &format!("{out}/bubble-open-down-right.png"));
    Ok(())
}
