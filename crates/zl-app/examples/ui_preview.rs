//! Render the app's screens with made-up data to PNG files, headless (Slint software renderer).
//! Used to check layouts without a display or a server:
//!   cargo run -p zl-app --example ui_preview -- <out-dir>

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{Color, ComponentHandle, Image, Model, ModelRc, PhysicalSize, SharedString, VecModel};
use zl_app::{AppWindow, ChannelPick, ExtRow, TgSection, ChannelItem, StagedItem, PollOptionItem, ContactItem, MsgItem, ReactionChip, SearchItem, Theme, ThreadItem};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn c(hex: u32) -> Color {
    Color::from_rgb_u8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn s(t: &str) -> SharedString {
    t.into()
}

fn thread(id: &str, name: &str, preview: &str, time: &str, unread: i32, group: bool, pinned: bool, muted: bool, color: u32) -> ThreadItem {
    ThreadItem {
        id: s(id),
        name: s(name),
        preview: s(preview),
        prefix: s(if preview.starts_with("ok") { "Bạn: " } else { "" }),
        time: s(time),
        unread,
        is_group: group,
        initials: s(&name.split_whitespace().rev().take(2).map(|w| w.chars().next().unwrap().to_uppercase().to_string()).collect::<Vec<_>>().into_iter().rev().collect::<String>()),
        color: c(color),
        avatar: Image::default(),
        has_avatar: false,
        pinned,
        muted,
        archived: false,
        typing: s(if id == "3" { "Lan đang soạn tin…" } else { "" }),
    }
}

fn msg(id: &str, out: bool, sender: &str, text: &str, time: &str, first: bool, last: bool) -> MsgItem {
    MsgItem {
        id: s(id),
        outgoing: out,
        sender: s(sender),
        sender_color: c(0x8e24aa),
        show_sender: !out && first,
        show_avatar: !out && last,
        initials: s(&sender.chars().next().map(|c| c.to_string()).unwrap_or_default()),
        kind: s("text"),
        text: s(text),
        time: s(time),
        first_in_run: first,
        last_in_run: last,
        reactions: ModelRc::default(),
        ..Default::default()
    }
}

fn render(window: &MinimalSoftwareWindow, w: u32, h: u32, path: &str) {
    window.set_size(PhysicalSize::new(w, h));
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    // A few passes so ListViews instantiate their rows and timers settle.
    for _ in 0..4 {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
    }
    let mut img = image::RgbaImage::new(w, h);
    for (i, p) in buf.iter().enumerate() {
        img.put_pixel(i as u32 % w, i as u32 / w, image::Rgba([p.red, p.green, p.blue, 255]));
    }
    img.save(path).expect("save png");
    println!("{path}");
}

fn main() -> anyhow::Result<()> {
    let out = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let ui = AppWindow::new()?;
    ui.show()?;

    let threads = vec![
        thread("1", "Gia đình 🏠", "Mẹ: Tối nay về ăn cơm nhé", "20:41", 3, true, true, false, 0x43a047),
        thread("2", "Nguyễn Minh Anh", "ok anh, mai gặp", "19:02", 0, false, true, false, 0x1e88e5),
        thread("3", "Lớp K62 CNTT", "Hùng: Ai có slide buổi 5 không?", "18:30", 27, true, false, true, 0xf4511e),
        thread("4", "Trần Thu Hà", "[Hình ảnh]", "Hôm qua", 0, false, false, false, 0xd81b60),
        thread("5", "Dự án zl-sv", "Bạn đã ghim một tin nhắn", "Hôm qua", 1, true, false, false, 0x5e35b1),
        thread("6", "Lê Văn Rôt", "Cảm ơn bạn nhiều nha 🙏", "02/12", 0, false, false, false, 0x00897b),
        thread("7", "Phòng Kế toán", "Chị Mai: Nhớ nộp báo cáo trước thứ 6", "01/12", 0, true, false, true, 0x6d4c41),
    ];
    ui.set_threads(ModelRc::new(VecModel::from(threads)));
    ui.set_folder_counts(ModelRc::new(VecModel::from(vec![3, 3, 0, 2, 0, 4])));
    ui.set_screen(s("main"));
    ui.set_conn_ok(true);
    ui.set_account_name(s("Bảo Phạm"));
    ui.set_account_initials(s("BP"));

    let mut m1 = msg("a", false, "Hùng", "@Lan @Minh Anh mai lớp mình học phòng nào vậy?", "08:01", true, false);
    m1.has_styled = true;
    m1.styled = slint::StyledText::from_markdown("[**Lan**](zl-user:1) [**Minh Anh**](zl-user:2) mai lớp mình học phòng nào vậy?").unwrap();
    m1.reactions = ModelRc::new(VecModel::from(vec![ReactionChip { emoji: s("👍"), count: 3, mine: true }, ReactionChip { emoji: s("😆"), count: 1, mine: false }]));
    let mut m4 = msg("d", true, "", "Mình gửi slide buổi 5 nhé, ai cần thì tải về", "08:05", true, true);
    m4.has_reply = true;
    m4.reply_sender = s("Hùng");
    m4.reply_text = s("Ai có slide buổi 5 không?");
    m4.pinned = true;
    let mut m5 = msg("e", false, "Lan", "", "08:07", true, true);
    m5.kind = s("media");
    m5.media_kind = s("File");
    m5.file_name = s("Bai-giang-tuan-5.pdf");
    m5.media_note = s("2.4 MB · chạm để mở");
    m5.sender_color = c(0x00897b);
    let mut m6 = msg("f", true, "", "", "08:09", true, true);
    m6.kind = s("link");
    m6.link_title = s("Slint — Declarative GUI for Rust");
    m6.link_url = s("https://slint.dev");
    let mut m7 = msg("g", false, "Hùng", "", "08:10", true, true);
    m7.kind = s("recalled");
    m7.text = s("Tin nhắn đã được thu hồi");
    let mut mr = msg("r", false, "Hùng", "Hãy mua thêm 2 chai nước nhé", "08:10", true, true);
    mr.recalled_shown = true;
    let mut mp = msg("p", false, "Hùng", "", "08:10", true, true);
    mp.kind = s("poll");
    mp.file_name = s("Lịch trực trưởng tua tuần sau?");
    mp.media_note = s("Hùng đã tạo bình chọn");
    mp.poll_id = s("1");
    let mut mpv = msg("pv", false, "Lan", "Lan tham gia cuộc bình chọn: Lịch trực trưởng tua tuần sau?", "08:10", true, true);
    mpv.kind = s("system");
    mpv.poll_id = s("1");
    let mut mc = msg("k", false, "Hùng", "", "08:11", true, true);
    mc.kind = s("call");
    mc.file_name = s("Cuộc gọi thoại nhỡ");
    mc.media_note = s("Bạn đã bỏ lỡ");
    mc.media_kind = s("voice");
    mc.call_missed = true;
    let mut mv = msg("l", true, "", "", "08:12", true, true);
    mv.kind = s("call");
    mv.file_name = s("Cuộc gọi video đi");
    mv.media_note = s("1 phút 8 giây");
    mv.media_kind = s("video");
    let mut mk = msg("ct", false, "Hùng", "", "08:12", true, true);
    mk.kind = s("contact");
    mk.file_name = s("Nguyễn Thị Lan");
    mk.media_note = s("+84 900 000 000");
    mk.link_title = s("NL");
    let mut m0 = msg("0", false, "Hùng", "Chào cả lớp 👋", "07:59", true, true);
    m0.day = s("Hôm nay");
    let messages = vec![
        m0,
        m1,
        msg("b", false, "Hùng", "Hay vẫn phòng cũ?", "08:01", false, true),
        msg("c", true, "", "Phòng 301 nhà C1 nha", "08:03", true, false),
        m4,
        m5,
        m6,
        m7,
        mr,
        mp,
        mpv,
        mc,
        mv,
        mk,
        msg("h", true, "", "Ok mọi người, hẹn mai gặp lại! Nhớ mang laptop để làm bài tập nhóm nhé.", "08:12", true, true),
    ];
    ui.set_messages(ModelRc::new(VecModel::from(messages)));
    ui.set_selected_thread(s("3"));
    ui.set_thread_title(s("Lớp K62 CNTT"));
    ui.set_thread_subtitle(s("Lan đang soạn tin…"));
    ui.set_thread_typing(true);
    ui.set_thread_initials(s("CT"));
    ui.set_thread_color(c(0xf4511e));
    ui.set_thread_is_group(true);
    ui.set_pinned_count(2);
    ui.set_pinned_text(s("Mình gửi slide buổi 5 nhé, ai cần thì tải về"));

    // -- desktop, light
    render(&window, 1200, 780, &format!("{out}/desktop-light.png"));
    render(&window, 900, 1450, &format!("{out}/desktop-tall.png"));

    // -- phone list + chat
    ui.global::<Theme>().set_mobile(true);
    ui.set_show_chat(false);
    render(&window, 400, 820, &format!("{out}/phone-list.png"));
    ui.set_show_chat(true);
    ui.set_replying(true);
    ui.set_reply_name(s("Hùng"));
    ui.set_reply_text(s("Hay vẫn phòng cũ?"));
    ui.set_draft(s("Phòng 301 @"));
    ui.set_mention_items(ModelRc::new(VecModel::from(vec![
        ContactItem { id: s("1"), name: s("Nguyễn Thị Lan"), initials: s("NL"), color: c(0x00897b), ..Default::default() },
        ContactItem { id: s("2"), name: s("Lê Hùng"), initials: s("LH"), color: c(0x8e24aa), ..Default::default() },
    ])));
    render(&window, 400, 820, &format!("{out}/phone-chat.png"));
    ui.set_replying(false);
    ui.set_mention_items(ModelRc::default());
    ui.set_draft(s(""));
    ui.set_mini(true);
    render(&window, 380, 600, &format!("{out}/mini-chat.png"));
    ui.set_mini(false);
    ui.set_draft(s(""));
    ui.set_mention_items(ModelRc::default());

    // -- message menu
    ui.set_menu_msg_preview(s("Mình gửi slide buổi 5 nhé"));
    ui.set_menu_can_recall(true);
    ui.set_menu_can_copy(true);
    ui.set_sheet(s("msg"));
    render(&window, 400, 820, &format!("{out}/phone-msg-menu.png"));
    ui.set_sheet(s(""));

    // -- add to channel
    let pick = |id: &str, name: &str, col: u32, checked: bool| ChannelPick { id: s(id), name: s(name), initials: s(&name[..1]), color: c(col), checked };
    ui.set_pick_name(s("Lớp K62 CNTT"));
    ui.set_channel_picks(ModelRc::new(VecModel::from(vec![
        pick("w", "Công việc", 0x3949ab, true),
        pick("f", "Gia đình", 0xe53935, false),
        pick("s", "Trường học", 0x00897b, true),
    ])));
    ui.set_sheet(s("channel-pick"));
    render(&window, 1200, 780, &format!("{out}/desktop-channel-pick.png"));
    render(&window, 400, 820, &format!("{out}/phone-channel-pick.png"));
    ui.set_sheet(s(""));

    // -- group info (dark)
    ui.invoke_apply_theme(true, true);
    ui.set_group_name(s("Lớp K62 CNTT"));
    ui.set_group_initials(s("CT"));
    ui.set_group_count(48);
    ui.set_my_role(s("owner"));
    ui.set_group_link(s("https://zalo.me/g/abcdef"));
    ui.set_group_settings(ModelRc::new(VecModel::from(vec![true, false, true, false, false, false, false, false, false])));
    ui.set_group_members(ModelRc::new(VecModel::from(vec![
        ContactItem { id: s("1"), name: s("Bảo Phạm (bạn)"), initials: s("BP"), color: c(0x1e88e5), role: s("owner"), ..Default::default() },
        ContactItem { id: s("2"), name: s("Lê Hùng"), initials: s("LH"), color: c(0x8e24aa), role: s("admin"), ..Default::default() },
        ContactItem { id: s("3"), name: s("Nguyễn Thị Lan"), initials: s("NL"), color: c(0x00897b), ..Default::default() },
    ])));
    ui.set_panel(s("info"));
    render(&window, 400, 820, &format!("{out}/phone-group-dark.png"));
    ui.set_panel(s(""));
    render(&window, 400, 820, &format!("{out}/phone-chat-dark.png"));

    // -- search on desktop (dark)
    ui.global::<Theme>().set_mobile(false);
    ui.set_search_query(s("slide"));
    ui.set_search_results(ModelRc::new(VecModel::from(vec![SearchItem {
        id: s("d"),
        thread: s("3"),
        title: s("Bạn · Lớp K62 CNTT"),
        text: s("Mình gửi slide buổi 5 nhé, ai cần thì tải về"),
        time: s("08:05"),
        initials: s("CT"),
        color: c(0xf4511e),
        ..Default::default()
    }])));
    ui.set_panel(s("search"));
    render(&window, 1200, 780, &format!("{out}/desktop-search-dark.png"));

    // -- call screens
    ui.invoke_apply_theme(false, false);
    ui.set_panel(s(""));
    ui.global::<Theme>().set_mobile(true);
    ui.set_call_name(s("Trần Thu Hà"));
    ui.set_call_initials(s("TH"));
    ui.set_call_color(c(0xd81b60));
    ui.set_call_phase(s("ringing"));
    ui.set_call_status(s("Cuộc gọi thoại đến…"));
    render(&window, 400, 820, &format!("{out}/phone-call-ringing.png"));
    ui.set_call_phase(s("connected"));
    ui.set_call_here(true);
    ui.set_call_muted(true);
    ui.set_call_status(s("01:05"));
    ui.global::<Theme>().set_mobile(false);
    render(&window, 1200, 780, &format!("{out}/desktop-call.png"));
    ui.set_call_minimized(true);
    render(&window, 1200, 780, &format!("{out}/desktop-call-min.png"));
    ui.set_call_phase(s(""));
    ui.set_call_minimized(false);

    // -- channels
    ui.set_call_phase(s(""));
    ui.global::<Theme>().set_mobile(false);
    let chan = |id: &str, name: &str, sub: &str, unread: i32, col: u32| ChannelItem {
        id: s(id),
        name: s(name),
        subtitle: s(sub),
        initials: s(&name.chars().take(1).collect::<String>()),
        color: c(col),
        unread,
    };
    ui.set_channels(ModelRc::new(VecModel::from(vec![
        chan("c1", "Công việc", "3 hội thoại", 2, 0x1e88e5),
        chan("c2", "Gia đình", "2 hội thoại", 1, 0x43a047),
        chan("c3", "Lớp học", "Chưa có hội thoại", 0, 0xf4511e),
    ])));
    ui.set_channel(s("c1"));
    ui.set_channel_name(s("Công việc"));
    let all: Vec<ThreadItem> = (0..ui.get_threads().row_count()).filter_map(|i| ui.get_threads().row_data(i)).collect();
    let (pin, all): (Vec<ThreadItem>, Vec<ThreadItem>) = all.into_iter().partition(|t| t.id == "5");
    ui.set_channel_pinned(ModelRc::new(VecModel::from(pin)));
    ui.set_channel_groups_first(true);
    let (g, u): (Vec<ThreadItem>, Vec<ThreadItem>) = all.into_iter().partition(|t| t.is_group);
    ui.set_channel_users(ModelRc::new(VecModel::from(u)));
    ui.set_channel_groups(ModelRc::new(VecModel::from(g)));
    ui.set_folder(5);
    render(&window, 1200, 780, &format!("{out}/desktop-channels.png"));
    ui.global::<Theme>().set_mobile(true);
    ui.set_show_chat(false);
    ui.invoke_apply_theme(true, false);
    ui.set_channel_open(false);
    render(&window, 400, 820, &format!("{out}/phone-channel-list.png"));
    ui.set_channel_open(true);
    ui.set_channel_groups_first(false);
    render(&window, 400, 820, &format!("{out}/phone-channels-light.png"));
    ui.invoke_apply_theme(true, true);
    ui.global::<Theme>().set_mobile(false);
    ui.set_show_chat(true);
    ui.set_panel(s("channels"));
    render(&window, 1200, 780, &format!("{out}/desktop-channels-panel.png"));
    ui.set_channel_edit_name(s("Công việc"));
    ui.set_selected_count(2);
    ui.set_panel(s("channel-edit"));
    let mut rows = vec![ContactItem { header: s("Trong kênh (2)"), ..Default::default() }];
    for (id, name, sel) in [("5", "Dự án zl-sv", true), ("7", "Phòng Kế toán", true)] {
        rows.push(ContactItem { id: s(id), name: s(name), subtitle: s("Nhóm"), initials: s("D"), color: c(0x5e35b1), selected: sel, is_group: true, ..Default::default() });
    }
    rows.push(ContactItem { header: s("Hội thoại"), ..Default::default() });
    rows.push(ContactItem { id: s("2"), name: s("Nguyễn Minh Anh"), subtitle: s("Cá nhân"), initials: s("MA"), color: c(0x1e88e5), ..Default::default() });
    ui.set_contacts(ModelRc::new(VecModel::from(rows)));
    ui.global::<Theme>().set_mobile(true);
    render(&window, 400, 820, &format!("{out}/phone-channel-edit.png"));
    ui.set_panel(s(""));
    ui.set_show_chat(false);
    ui.set_channels(ModelRc::new(VecModel::from(Vec::<ChannelItem>::new())));
    ui.set_threads(ModelRc::new(VecModel::from(Vec::<ThreadItem>::new())));
    render(&window, 400, 820, &format!("{out}/phone-channels-empty.png"));

    // -- Telegram folder (spaces.slint): rail + forum topics
    ui.global::<Theme>().set_mobile(false);
    ui.set_show_chat(true);
    ui.set_tg_tab(true);
    ui.set_tg_spaces(ModelRc::new(VecModel::from(vec![
        ChannelItem { id: s("home"), name: s("Tin nhắn"), subtitle: s("12 chat riêng"), initials: s("✈"), color: c(0x2aabee), unread: 3 },
        chan("tg:-1001", "Rust Việt Nam", "Nhóm · 6 chủ đề", 5, 0xe65100),
        chan("tg:-1002", "Tin công nghệ", "Kênh", 0, 0x6d4c41),
        chan("tg:-1003", "Gia đình", "Nhóm", 1, 0x43a047),
    ])));
    ui.set_tg_space(s("tg:-1001"));
    ui.set_tg_space_name(s("Rust Việt Nam"));
    ui.set_tg_space_sub(s("6 chủ đề"));
    let topic = |id: &str, name: &str, prev: &str, unread: i32| ThreadItem { name: s(name), ..thread(id, name, prev, "09:12", unread, true, false, false, 0xe65100) };
    ui.set_tg_sections(ModelRc::new(VecModel::from(vec![
        TgSection { key: s("topics-pinned"), title: s("CHỦ ĐỀ ĐÃ GHIM"), open: true, items: ModelRc::new(VecModel::from(vec![topic("tg:-1001/1", "# General", "Chào mừng bạn mới", 0)])) },
        TgSection {
            key: s("topics"),
            title: s("CHỦ ĐỀ"),
            open: true,
            items: ModelRc::new(VecModel::from(vec![
                topic("tg:-1001/12", "# Hỏi đáp", "Lifetime này sao lỗi vậy?", 4),
                topic("tg:-1001/40", "# Việc làm", "Tuyển Rust dev HN", 1),
                topic("tg:-1001/77", "# Embedded", "ESP32 + embassy", 0),
                topic("tg:-1001/90", "# Off-topic 🔒", "", 0),
            ])),
        },
        TgSection { key: s("whole"), title: s("CẢ NHÓM"), open: false, items: ModelRc::new(VecModel::from(vec![topic("tg:-1001", "Mọi tin nhắn", "", 5)])) },
    ])));
    ui.set_selected_thread(s("tg:-1001/12"));
    ui.set_folder(6);
    render(&window, 1200, 780, &format!("{out}/desktop-telegram.png"));
    ui.global::<Theme>().set_mobile(true);
    ui.set_show_chat(false);
    ui.set_tg_space_open(false);
    render(&window, 400, 820, &format!("{out}/phone-telegram-list.png"));
    ui.set_tg_space_open(true);
    render(&window, 400, 820, &format!("{out}/phone-telegram.png"));
    // QR login page
    let erq = |id: &str, kind: &str, title: &str, detail: &str, _c: bool| ExtRow { id: s(id), kind: s(kind), title: s(title), detail: s(detail), ..Default::default() };
    let code = qrcode::QrCode::new(b"tg://login?token=AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA").unwrap();
    let w = code.width();
    let colors = code.to_colors();
    let size = (w + 8) as u32;
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(size, size);
    for (i, p) in buf.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i % size as usize, i / size as usize);
        let dark = x >= 4 && y >= 4 && x < w + 4 && y < w + 4 && colors[(y - 4) * w + (x - 4)] == qrcode::Color::Dark;
        let v = if dark { 0 } else { 255 };
        *p = slint::Rgba8Pixel { r: v, g: v, b: v, a: 255 };
    }
    ui.set_ext_title(s("Telegram"));
    ui.set_ext_subtitle(s("Riêng máy này · không qua server"));
    ui.set_ext_rows(ModelRc::new(VecModel::from(vec![
        ExtRow { value: s("Chờ quét mã QR"), ..erq("", "text", "Trạng thái", "", false) },
        ExtRow { value: s("Trên điện thoại đã đăng nhập Telegram: Cài đặt → Thiết bị → Liên kết thiết bị máy tính, rồi quét mã này."), ..erq("", "text", "", "", false) },
        ExtRow { icon: Image::from_rgba8(buf), ..erq("qr", "image", "", "", false) },
        erq("tg-qr-cancel", "button", "Dùng số điện thoại", "", false),
    ])));
    ui.global::<Theme>().set_mobile(false);
    ui.set_show_chat(true);
    ui.set_panel(s("ext"));
    render(&window, 1200, 780, &format!("{out}/desktop-tg-qr.png"));
    ui.set_panel(s(""));
    ui.set_tg_tab(false);
    ui.set_folder(0);

    // -- poll page
    ui.set_poll_question(s("Lịch trực trưởng tua tuần sau?"));
    ui.set_poll_meta(s("6 người đã bình chọn · chọn nhiều phương án"));
    ui.set_poll_multi(true);
    ui.set_poll_can_end(true);
    ui.set_poll_can_add(true);
    ui.set_poll_changed(true);
    let opt = |id: &str, c: &str, v: i32, share: f32, mine: bool, sel: bool, who: &str| PollOptionItem {
        id: s(id), content: s(c), votes: v, share, mine, selected: sel, voters: s(who),
    };
    ui.set_poll_options(ModelRc::new(VecModel::from(vec![
        opt("1", "Thứ 2 – BS Hùng", 3, 0.5, true, true, "Bạn, Lan và 1 người khác"),
        opt("2", "Thứ 3 – BS Lan", 2, 0.33, false, true, "Hùng, Minh"),
        opt("3", "Thứ 4 – BS Minh", 1, 0.17, false, false, "Hà"),
    ])));
    // -- extension feature page (features.rs builds these rows)
    let er = |id: &str, kind: &str, title: &str, detail: &str, checked: bool| ExtRow {
        id: s(id), kind: s(kind), title: s(title), detail: s(detail), checked, ..Default::default()
    };
    ui.set_ext_title(s("Tính năng mở rộng"));
    ui.set_ext_subtitle(s("Bật/tắt từng tính năng; đồng bộ mọi máy"));
    ui.set_ext_rows(ModelRc::new(VecModel::from(vec![
        er("", "header", "Zalo", "", false),
        er("f:history", "toggle", "Tải tin cũ từ cloud Zalo", "Cuộn lên hết tin của nhóm thì tải thêm", true),
        er("f:schedule", "toggle", "Hẹn giờ gửi tin", "Server gửi đúng giờ kể cả khi mọi máy đều tắt", true),
        er("f:reminder", "toggle", "Nhắc hẹn", "", true),
        ExtRow { action: s("chevron"), ..er("p:reminders", "button", "    Danh sách nhắc hẹn", "", false) },
        er("", "header", "Riêng tư", "", false),
        er("f:privacy_seen", "toggle", "Không gửi \"Đã xem\"", "Người gửi không biết bạn đã đọc", false),
        ExtRow { action: s("Hủy"), ..er("x", "item", "Chúc mừng sinh nhật!", "08:00 25/12/2026", false) },
        ExtRow { value: s("20:30"), ..er("when", "input", "Thời điểm", "VD: 20:30", false) },
        ExtRow { action: s("20:00"), value: s("Sáng mai 8:00"), ..er("when-chip", "chips", "Sau 30 phút", "Sau 1 giờ", false) },
        er("add", "primary", "Hẹn giờ gửi", "", false),
        ExtRow { value: s("60"), ..er("", "bar", "Lan", "120", true) },
        ExtRow { value: s("Tóm tắt: nhóm hẹn họp lúc 9h sáng thứ Hai."), ..er("", "text", "Trả lời", "", false) },
    ])));
    ui.set_panel(s("ext"));
    render(&window, 1200, 780, &format!("{out}/desktop-ext.png"));
    ui.global::<Theme>().set_mobile(true);
    render(&window, 400, 820, &format!("{out}/phone-ext.png"));
    ui.global::<Theme>().set_mobile(false);
    ui.set_locked(true);
    render(&window, 400, 820, &format!("{out}/phone-locked.png"));
    ui.set_locked(false);
    ui.set_panel(s("poll"));
    render(&window, 1200, 780, &format!("{out}/desktop-poll.png"));
    ui.global::<Theme>().set_mobile(true);
    render(&window, 400, 820, &format!("{out}/phone-poll.png"));
    ui.global::<Theme>().set_mobile(false);
    ui.set_panel(s(""));
    // message context menu at the pointer (desktop)
    ui.set_menu_msg_id(s("d"));
    ui.set_menu_msg_preview(s("Mình gửi slide buổi 5 nhé, ai cần thì tải về"));
    ui.set_menu_msg_sender(s("Bạn"));
    ui.set_menu_can_copy(true);
    ui.set_menu_can_recall(true);
    ui.set_menu_x(760.0);
    ui.set_menu_y(330.0);
    ui.set_sheet(s("msg"));
    render(&window, 1200, 780, &format!("{out}/desktop-msg-menu.png"));
    ui.global::<Theme>().set_mobile(true);
    render(&window, 400, 820, &format!("{out}/phone-msg-menu2.png"));
    ui.global::<Theme>().set_mobile(false);
    ui.set_sheet(s(""));

    // -- composer with a pasted image and a copied file
    ui.set_panel(s(""));
    let pic = Image::load_from_path(std::path::Path::new("crates/zl-app/data/brand/schat-128.png")).unwrap_or_default();
    ui.set_staged(ModelRc::new(VecModel::from(vec![
        StagedItem { name: s("anh-dan.png"), is_image: true, image: pic },
        StagedItem { name: s("Bao-cao-thang-12.xlsx"), is_image: false, image: Image::default() },
    ])));
    ui.set_can_snip(true);
    ui.global::<Theme>().set_mobile(false);
    render(&window, 1200, 780, &format!("{out}/desktop-staged.png"));
    ui.set_sheet(s("snip"));
    render(&window, 1200, 780, &format!("{out}/desktop-snip-menu.png"));
    ui.set_sheet(s(""));
    ui.set_staged(ModelRc::new(VecModel::from(Vec::<StagedItem>::new())));

    // -- settings (notifications blocked by Windows)
    ui.invoke_apply_theme(true, false);
    ui.global::<Theme>().set_mobile(false);
    ui.set_notify_block(s("Windows đang bật Không làm phiền: thông báo không hiện lên"));
    ui.set_autostart_available(true);
    ui.set_notify_groups(1);
    ui.set_panel(s("settings"));
    render(&window, 1200, 900, &format!("{out}/desktop-settings.png"));
    ui.set_panel(s(""));
    render(&window, 1200, 780, &format!("{out}/desktop-blocked.png"));
    ui.set_notify_block(s(""));

    // -- setup
    ui.invoke_apply_theme(true, false);
    ui.set_panel(s(""));
    ui.set_screen(s("setup"));
    ui.global::<Theme>().set_mobile(true);
    render(&window, 400, 820, &format!("{out}/phone-setup.png"));
    Ok(())
}
