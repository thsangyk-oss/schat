//! zl-sv desktop/mobile app (Slint). Talks only to the zl-sv server, never to Zalo.
//!
//! Threads: the Slint event loop owns all UI state (in a thread-local [`App`]); a Tokio runtime
//! runs the network. Network results come back through `slint::invoke_from_event_loop`.
//!
//! Modules: `chat` (open conversation, composer, media), `panels` (contacts, groups, search,
//! stickers, settings, dialogs), `images` (avatars/stickers/thumbnails), `platform` (Android
//! JNI and desktop equivalents), `util` (formatting).

#[cfg(target_os = "android")]
mod bg;
mod call_audio;
mod calls;
mod channels;
mod chat;
mod features;
mod tg;
mod tg_spaces;
mod voice;
#[cfg(not(target_os = "android"))]
mod clip;
mod images;
#[cfg(not(target_os = "android"))]
mod keylog;
mod panels;
mod platform;
mod polls;
mod settings;
#[cfg(windows)]
mod snip;
#[cfg(windows)]
mod bubbles;
mod notice;
#[cfg(windows)]
mod popup;
#[cfg(windows)]
mod toast;
#[cfg(windows)]
mod tray;
mod update;
mod util;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};
use uuid::Uuid;
use zl_client_core::zl_proto::{
    AccountState, Channel, Command, Contact, Event, GroupDetail, Message, MessageBody, MsgExtra, RespData, Sticker, StickerPack,
    ThreadSummary,
};
use zl_client_core::{Client, ClientConfig, ClientError, ConnState, Update};

slint::include_modules!();

pub(crate) const PAGE: u16 = 50;
#[cfg(not(target_os = "android"))]
const APP_ID: &str = "dev.zlsv.ZlApp";
/// Prefilled on the setup screen. Set `ZL_DEFAULT_SERVER` at build time (the build scripts read
/// it from `local.env`) to your own server's tailnet address.
const DEFAULT_SERVER: &str = match option_env!("ZL_DEFAULT_SERVER") {
    Some(s) => s,
    None => "http://zl-server.your-tailnet.ts.net",
};
const FOLDER_ARCHIVED: i32 = 4;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Replace a model's rows; keeps the model (and the scroll position) when only rows changed.
pub(crate) fn sync_model<T: Clone + PartialEq + 'static>(model: &VecModel<T>, items: Vec<T>) {
    if model.row_count() == items.len() {
        for (i, it) in items.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&it) {
                model.set_row_data(i, it);
            }
        }
    } else {
        model.set_vec(items);
    }
}

/// Run `f` on the UI state (UI thread only).
pub(crate) fn with_app(f: impl FnOnce(&mut App)) {
    APP.with(|a| {
        if let Ok(mut guard) = a.try_borrow_mut() {
            if let Some(app) = guard.as_mut() {
                f(app)
            }
        }
    });
}

/// Run `f` on the UI thread from anywhere.
pub(crate) fn on_ui(f: impl FnOnce(&mut App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_app(f));
}

/// Same, but deferred to the next event-loop turn (safe to call from inside `with_app`).
pub(crate) fn later(f: impl FnOnce(&mut App) + 'static) {
    slint::Timer::single_shot(Duration::ZERO, move || with_app(f));
}

pub(crate) struct Pending {
    pub client_msg_id: Uuid,
    pub thread: String,
    pub text: String,
    pub failed: bool,
}

/// What the confirm/prompt dialog does when accepted.
#[derive(Clone, Debug)]
pub(crate) enum DialogAction {
    DeleteThread(String),
    LeaveGroup(String),
    DisbandGroup(String),
    RemoveMember(String, String),
    TransferOwner(String, String),
    RenameGroup(String),
    Recall(String, String),
    DeleteForMe(String, String),
    EnableLink(String),
    NewChannel,
    /// A new channel holding the conversation of the "Thêm vào kênh" sheet.
    NewChannelPick,
    RenameChannel(String),
    DeleteChannel(String),
    PollAddOption(i64),
    PollEnd(i64),
}

/// Per-device preferences (`ui.conf`, see util::load_settings).
pub(crate) struct Settings {
    pub dark: Option<bool>,
    pub notify: bool,
    /// Show the message text (off: only "Tin nhắn mới").
    pub preview: bool,
    pub sound: bool,
    /// Also notify while the zl-sv window has focus (desktop).
    pub when_focused: bool,
    /// Group messages: 0 all, 1 only when I am mentioned, 2 never.
    pub groups: u8,
    /// Notifications paused until this time (ms since epoch); 0 = not paused.
    pub snooze_until: i64,
    /// Windows chat bubbles (bubbles.rs): on/off, the chats in them, where the bubble sits.
    pub bubbles: bool,
    pub bubble_threads: Vec<String>,
    pub bubble_pos: Option<(i32, i32)>,
    /// Features that live only on this device (features.rs): app lock, emoticons, Telegram.
    pub local_features: HashMap<String, bool>,
    /// App lock: salted SHA-256 of the PIN ("" = no PIN), and minutes in the background before
    /// it locks again.
    pub lock_pin: String,
    pub lock_after_min: u32,
    /// Telegram tab notifications (tg.rs), apart from Zalo's.
    pub tg: TgNotify,
    /// How notifications look on the PC (notice.rs).
    pub pc: PcNotify,
    /// Incoming calls ring only twice, then stay on screen silently.
    pub ring_short: bool,
}

/// Desktop notification style (Settings → Kiểu thông báo trên máy tính).
#[derive(Clone)]
pub(crate) struct PcNotify {
    /// 0 Windows toast, 1 Schat popup, 2 ticker across the top of the screen.
    pub style: u8,
    /// Popup corner: 0 bottom right, 1 top right, 2 bottom left, 3 top left.
    pub corner: u8,
    /// Seconds a popup stays (0: until closed).
    pub secs: u32,
    /// Ticker speed: 0 slow, 1 normal, 2 fast, 3 very fast (popup::SPEEDS).
    pub speed: u8,
    /// Ticker band: false top of the screen, true bottom.
    pub ticker_bottom: bool,
    /// Several messages of one chat in one notification.
    pub group: bool,
    /// Sounds (notice::SOUNDS index) for Zalo and Telegram.
    pub sound_zalo: u8,
    pub sound_tg: u8,
}

impl Default for PcNotify {
    fn default() -> Self {
        Self { style: 0, corner: 0, secs: 8, speed: 1, ticker_bottom: false, group: true, sound_zalo: 1, sound_tg: 0 }
    }
}

/// Notifications of the Telegram tab. Telegram's own mute and the global switch, pause and
/// "when focused" still apply.
#[derive(Clone)]
pub(crate) struct TgNotify {
    pub notify: bool,
    pub preview: bool,
    pub sound: bool,
    /// Groups: 0 every message, 1 only when I am mentioned, 2 never.
    pub groups: u8,
    /// Broadcast channels.
    pub channels: bool,
}

impl Default for TgNotify {
    fn default() -> Self {
        Self { notify: true, preview: true, sound: true, groups: 1, channels: false }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dark: None,
            notify: true,
            preview: true,
            sound: true,
            when_focused: true,
            groups: 0,
            snooze_until: 0,
            bubbles: false,
            bubble_threads: Vec::new(),
            bubble_pos: None,
            local_features: HashMap::new(),
            lock_pin: String::new(),
            lock_after_min: 5,
            tg: TgNotify::default(),
            pc: PcNotify::default(),
            ring_short: false,
        }
    }
}

pub(crate) struct App {
    pub ui: AppWindow,
    pub rt: tokio::runtime::Handle,
    pub client: Option<Client>,
    pub validating: bool,
    pub account_state: Option<AccountState>,
    pub account_uin: String,
    /// Our own avatar URL (Command::MyProfile).
    pub my_avatar: Option<String>,
    pub settings: Settings,
    pub toast_gen: u64,

    // conversation list
    pub threads: Vec<ThreadSummary>,
    pub archived: HashSet<String>,
    pub typing: HashMap<String, (String, Instant)>,
    pub thread_model: Rc<VecModel<ThreadItem>>,
    pub channels: Vec<Channel>,
    pub channel_model: Rc<VecModel<ChannelItem>>,
    /// The shown channel's pinned conversations, 1-1 chats and groups (channels folder).
    pub channel_pinned: Rc<VecModel<ThreadItem>>,
    pub channel_users: Rc<VecModel<ThreadItem>>,
    pub channel_groups: Rc<VecModel<ThreadItem>>,
    /// Channel open in the editor (Settings → Kênh).
    pub channel_edit: Option<String>,
    /// Who the "Thêm vào kênh" sheet is for.
    pub channel_pick: Option<Contact>,

    // open conversation (see chat.rs)
    pub current: Option<String>,
    pub messages: Vec<Message>,
    pub extras: HashMap<String, MsgExtra>,
    pub msg_model: Rc<VecModel<MsgItem>>,
    pub pending: Vec<Pending>,
    pub reply_to: Option<Message>,
    pub mentions: Vec<(String, String)>,
    pub mention_model: Rc<VecModel<ContactItem>>,
    pub at_bottom: bool,
    pub new_below: i32,
    pub highlight: Option<String>,
    pub pinned: Vec<Message>,
    pub group: Option<GroupDetail>,
    pub last_typing: Option<Instant>,
    pub jump_target: Option<(String, u32)>,
    pub open_when_ready: HashSet<String>,
    /// Files waiting in the composer (pasted images, copied files), sent with the next message.
    pub staged: Vec<std::path::PathBuf>,
    pub staged_model: Rc<VecModel<StagedItem>>,
    /// Recalled messages whose original the user asked to see (eye button).
    pub revealed: HashMap<String, Message>,

    // images (see images.rs)
    pub thumbs: HashMap<String, (Image, u32, u32)>,
    pub thumbs_loading: HashSet<String>,
    pub images: HashMap<String, Image>,
    pub images_loading: HashSet<String>,
    pub images_failed: HashSet<String>,
    pub image_slots: Arc<tokio::sync::Semaphore>,
    pub refresh_pending: bool,

    // panels (see panels.rs)
    pub menu_msg: Option<String>,
    pub menu_thread: Option<String>,
    pub member: Option<String>,
    pub dialog_action: Option<DialogAction>,
    pub contacts: Option<(Vec<Contact>, Vec<Contact>)>,
    pub contacts_loading: bool,
    pub selected: Vec<String>,
    pub forward_msg: Option<String>,
    pub found_user: Option<Contact>,
    pub contact_model: Rc<VecModel<ContactItem>>,
    pub member_model: Rc<VecModel<ContactItem>>,
    pub search_model: Rc<VecModel<SearchItem>>,
    pub search_hits: Vec<Message>,
    pub search_gen: u64,
    pub sticker_packs: Vec<StickerPack>,
    pub stickers: Vec<Sticker>,
    pub pack_model: Rc<VecModel<PackItem>>,
    pub sticker_model: Rc<VecModel<StickerItem>>,
    pub gallery: Vec<(String, bool)>,
    pub gallery_thumbs: HashMap<String, Image>,
    pub gallery_sel: Vec<String>,
    pub gallery_model: Rc<VecModel<GalleryItem>>,
    pub viewer_msg: Option<String>,
    pub poll_timer: Option<slint::Timer>,

    // call (see calls.rs)
    pub call: calls::CallUi,
    // auto-update (see update.rs)
    pub update: update::UpdateState,
    // settings page (see settings.rs)
    pub prefs: settings::SettingsUi,
    // polls (see polls.rs)
    pub polls: polls::PollUi,
    // screenshots (see snip.rs)
    #[cfg(windows)]
    pub snip: snip::SnipState,
    // chat bubbles (see bubbles.rs)
    #[cfg(windows)]
    pub bubbles: bubbles::BubbleState,
    // extension features (see features.rs) and voice recording (voice.rs)
    pub ext: features::ExtUi,
    pub voice: Option<voice::Recording>,
    // Telegram tab (see tg.rs)
    pub tg: tg::TgUi,
    /// Notification bookkeeping and the PC popup/ticker (notice.rs, popup.rs).
    pub notes: notice::NoticeState,
    /// App lock: when the window went to the background.
    pub hidden_since: Option<Instant>,
}

/// Android entry point (NativeActivity via android-activity).
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    let crash_log = app.internal_data_path().map(|dir| {
        zl_client_core::set_base_dirs(dir.join("config"), dir.join("cache"));
        dir.join("panic.log")
    });
    if let Some(path) = &crash_log {
        // Show what killed the previous run (no adb needed), then start a fresh log.
        if let Ok(text) = std::fs::read_to_string(path) {
            let _ = PREVIOUS_CRASH.set(text.lines().take(3).collect::<Vec<_>>().join("\n"));
            let _ = std::fs::rename(path, path.with_extension("prev.log"));
        }
        util::log_panics_to(path.clone());
    }
    platform::android_init(&app);
    font_setup();
    let res = slint::android::init(app).map_err(anyhow::Error::from).and_then(|_| run());
    if let Err(e) = res {
        util::android_log(&format!("zl-app dừng: {e:#}"));
        if let Some(path) = &crash_log {
            let _ = std::fs::write(path, format!("Lỗi khởi động: {e:#}"));
        }
    }
}

/// Windows: tray icon; closing the window hides it (first time with a hint where it went).
#[cfg(windows)]
fn tray_setup(ui: &AppWindow) -> Option<Rc<tray::Tray>> {
    let weak = ui.as_weak();
    let t = Rc::new(tray::Tray::install(move |ev| match ev {
        tray::TrayEvent::Show => {
            later(|a| a.mini_to_full());
            if let Some(ui) = weak.upgrade() {
                let _ = ui.show();
                tray::raise("Schat");
            }
        }
        tray::TrayEvent::Quit => {
            let _ = slint::quit_event_loop();
        }
        tray::TrayEvent::ToggleBubbles => later(|a| {
            let on = !a.settings.bubbles;
            if on && a.settings.bubble_threads.is_empty() {
                // The window may be hidden: say it where it is seen.
                platform::notify("", "Bong bóng chat", "Chưa có hội thoại nào. Mở Schat, chuột phải vào một hội thoại → Mở bong bóng chat.", true);
            }
            a.on_setting("bubbles", if on { "on" } else { "off" });
        }),
    })?);
    let told = std::cell::Cell::new(false);
    let weak_tray = Rc::downgrade(&t);
    ui.window().on_close_requested(move || {
        if !told.replace(true) {
            if let Some(t) = weak_tray.upgrade() {
                t.balloon("Schat vẫn chạy nền", "Bấm biểu tượng Schat ở khay hệ thống để mở lại. Chuột phải → Thoát để tắt hẳn.");
            }
        }
        // Alt+F4 on the mini chat: put the window back as it was (hidden).
        later(|a| a.close_mini());
        slint::CloseRequestResponse::HideWindow
    });
    Some(t)
}

#[cfg(target_os = "android")]
static PREVIOUS_CRASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Run the app until its window closes (desktop) or the activity is destroyed (Android).
/// Emoji in names and messages: Slint's font fallback (fontique, per script) finds no font for
/// emoji (script "Common") on Windows and Android, so they show as boxes. `SLINT_FONT_PATH`
/// makes the listed files the default font stack: the UI font first (all its weights), then the
/// emoji and symbol fonts. Must run before Slint lays out any text.
pub(crate) fn font_setup() {
    if std::env::var_os("SLINT_FONT_PATH").is_some() {
        return;
    }
    #[cfg(windows)]
    let (dir, files, sep) = (
        std::env::var("WINDIR").map(|w| format!("{w}\\Fonts")).unwrap_or_else(|_| "C:\\Windows\\Fonts".into()),
        &["segoeui.ttf", "segoeuil.ttf", "segoeuisl.ttf", "seguisb.ttf", "segoeuib.ttf", "seguibl.ttf", "seguiemj.ttf", "seguisym.ttf"][..],
        ";",
    );
    #[cfg(target_os = "android")]
    let (dir, files, sep) = (
        "/system/fonts".to_string(),
        &["Roboto-Regular.ttf", "NotoColorEmoji.ttf", "NotoSansSymbols-Regular-Subsetted.ttf", "NotoSansSymbols-Regular-Subsetted2.ttf"][..],
        ":",
    );
    #[cfg(not(any(windows, target_os = "android")))]
    let (dir, files, sep): (String, &[&str], &str) = (String::new(), &[], ":");
    let found: Vec<String> = files
        .iter()
        .map(|f| std::path::Path::new(&dir).join(f))
        .filter(|p| p.is_file())
        .map(|p| p.display().to_string())
        .collect();
    // Only with the UI font itself first: otherwise the default font would change.
    if found.first().is_some_and(|f| f.ends_with(files[0])) && found.len() > 1 {
        // SAFETY: called at start-up, before any other thread reads the environment.
        unsafe { std::env::set_var("SLINT_FONT_PATH", found.join(sep)) };
    }
}

pub fn run() -> anyhow::Result<()> {
    font_setup();
    #[cfg(windows)]
    update::patch::after_update();
    #[cfg(windows)]
    if tray::signal_running_instance() {
        return Ok(());
    }
    // Android: the runtime (and the connection) live for the whole process, see bg.rs.
    #[cfg(not(target_os = "android"))]
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    #[cfg(not(target_os = "android"))]
    let rt_handle = rt.handle().clone();
    #[cfg(target_os = "android")]
    let rt_handle = bg::handle();
    #[cfg(windows)]
    bubbles::select_backend();
    let ui = AppWindow::new()?;
    // Wayland app_id: must match the .desktop file name so Phosh/GNOME show our icon.
    #[cfg(not(target_os = "android"))]
    let _ = slint::set_xdg_app_id(APP_ID);
    ui.global::<Theme>().set_mobile(cfg!(target_os = "android"));
    #[cfg(not(target_os = "android"))]
    keylog::install(&ui);
    ui.set_app_version(match update::this_build() {
        0 => env!("CARGO_PKG_VERSION").to_string(),
        b => format!("{} (build {b})", env!("CARGO_PKG_VERSION")),
    }
    .into());

    let thread_model = Rc::new(VecModel::default());
    let msg_model = Rc::new(VecModel::default());
    let mention_model = Rc::new(VecModel::default());
    let contact_model = Rc::new(VecModel::default());
    let member_model = Rc::new(VecModel::default());
    let search_model = Rc::new(VecModel::default());
    let pack_model = Rc::new(VecModel::default());
    let sticker_model = Rc::new(VecModel::default());
    let gallery_model = Rc::new(VecModel::default());
    ui.set_threads(ModelRc::from(thread_model.clone()));
    ui.set_messages(ModelRc::from(msg_model.clone()));
    ui.set_mention_items(ModelRc::from(mention_model.clone()));
    ui.set_contacts(ModelRc::from(contact_model.clone()));
    ui.set_group_members(ModelRc::from(member_model.clone()));
    ui.set_search_results(ModelRc::from(search_model.clone()));
    ui.set_sticker_packs(ModelRc::from(pack_model.clone()));
    ui.set_stickers(ModelRc::from(sticker_model.clone()));
    ui.set_gallery(ModelRc::from(gallery_model.clone()));
    let channel_model = Rc::new(VecModel::<ChannelItem>::default());
    ui.set_channels(ModelRc::from(channel_model.clone()));
    let staged_model = Rc::new(VecModel::<StagedItem>::default());
    ui.set_staged(ModelRc::from(staged_model.clone()));
    ui.set_can_snip(cfg!(windows));
    let channel_pinned = Rc::new(VecModel::<ThreadItem>::default());
    ui.set_channel_pinned(ModelRc::from(channel_pinned.clone()));
    let channel_users = Rc::new(VecModel::<ThreadItem>::default());
    let channel_groups = Rc::new(VecModel::<ThreadItem>::default());
    ui.set_channel_users(ModelRc::from(channel_users.clone()));
    ui.set_channel_groups(ModelRc::from(channel_groups.clone()));

    let settings = util::load_settings();
    match settings.dark {
        Some(d) => ui.invoke_apply_theme(true, d),
        None => ui.invoke_apply_theme(false, false),
    }
    ui.set_notify_enabled(settings.notify);

    let app = App {
        ui: ui.clone_strong(),
        rt: rt_handle,
        client: None,
        validating: false,
        account_state: None,
        account_uin: String::new(),
        my_avatar: None,
        settings,
        toast_gen: 0,
        threads: Vec::new(),
        archived: HashSet::new(),
        typing: HashMap::new(),
        thread_model,
        channels: Vec::new(),
        channel_model,
        channel_pinned,
        channel_users,
        channel_groups,
        channel_edit: None,
        channel_pick: None,
        current: None,
        messages: Vec::new(),
        extras: HashMap::new(),
        msg_model,
        pending: Vec::new(),
        reply_to: None,
        mentions: Vec::new(),
        mention_model,
        at_bottom: true,
        new_below: 0,
        highlight: None,
        pinned: Vec::new(),
        group: None,
        last_typing: None,
        jump_target: None,
        open_when_ready: HashSet::new(),
        staged: Vec::new(),
        staged_model,
        revealed: HashMap::new(),
        thumbs: HashMap::new(),
        thumbs_loading: HashSet::new(),
        images: HashMap::new(),
        images_loading: HashSet::new(),
        images_failed: HashSet::new(),
        image_slots: Arc::new(tokio::sync::Semaphore::new(6)),
        refresh_pending: false,
        menu_msg: None,
        menu_thread: None,
        member: None,
        dialog_action: None,
        contacts: None,
        contacts_loading: false,
        selected: Vec::new(),
        forward_msg: None,
        found_user: None,
        contact_model,
        member_model,
        search_model,
        search_hits: Vec::new(),
        search_gen: 0,
        sticker_packs: Vec::new(),
        stickers: Vec::new(),
        pack_model,
        sticker_model,
        gallery: Vec::new(),
        gallery_thumbs: HashMap::new(),
        gallery_sel: Vec::new(),
        gallery_model,
        viewer_msg: None,
        poll_timer: None,
        call: Default::default(),
        update: Default::default(),
        prefs: Default::default(),
        polls: polls::PollUi::new(&ui),
        #[cfg(windows)]
        snip: Default::default(),
        #[cfg(windows)]
        bubbles: Default::default(),
        ext: features::ExtUi::new(&ui),
        voice: None,
        tg: Default::default(),
        notes: Default::default(),
        hidden_since: None,
    };
    APP.with(|a| *a.borrow_mut() = Some(app));
    wire_callbacks(&ui);
    with_app(|a| {
        a.init_settings_ui();
        a.lock_now();
        a.tg_start();
    });
    // App lock: watch for the window coming back from the background.
    let lock_timer = slint::Timer::default();
    lock_timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), || with_app(|a| a.lock_tick()));
    std::mem::forget(lock_timer);

    match ClientConfig::load() {
        Some(cfg) => with_app(|a| {
            a.ui.set_setup_server(cfg.server.clone().into());
            a.ui.set_screen("main".into());
            a.connect(cfg, false);
        }),
        None => ui.set_setup_server(DEFAULT_SERVER.into()),
    }

    #[cfg(target_os = "android")]
    {
        if let Some(text) = PREVIOUS_CRASH.get() {
            let text = format!("Lần trước app bị lỗi: {text}");
            with_app(|a| a.toast(text));
        }
        platform::request_notification_permission();
    }

    // Toasts that open the chat or reply inline.
    #[cfg(windows)]
    toast::init(|action| match action {
        toast::Action::Open(thread) => on_ui(move |a| a.notice_action(notice::NoticeAction::Open(thread))),
        toast::Action::Reply { thread, text } => on_ui(move |a| a.notice_action(notice::NoticeAction::Reply(thread, text))),
        toast::Action::Read(thread) => on_ui(move |a| a.notice_action(notice::NoticeAction::Read(thread))),
        toast::Action::Mute(thread) => on_ui(move |a| a.notice_action(notice::NoticeAction::Mute(thread))),
    });

    // Expire "typing…" indicators.
    let typing_timer = slint::Timer::default();
    typing_timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), || with_app(|a| a.expire_typing()));

    #[cfg(windows)]
    {
        let tray = tray_setup(&ui);
        if tray.is_some() {
            // Closing only hides the window; the tray menu's "Thoát" ends the loop.
            // Started with Windows ("--tray"): stay in the tray until opened.
            if !std::env::args().any(|a| a == "--tray") {
                ui.show()?;
            }
            slint::run_event_loop_until_quit()?;
        } else {
            ui.run()?;
        }
        drop(tray);
    }
    #[cfg(not(windows))]
    ui.run()?;
    // Android: the screen closed, the connection stays (KeepAlive service, bg.rs).
    #[cfg(target_os = "android")]
    {
        bg::detach();
        platform::android_detach();
        APP.with(|a| *a.borrow_mut() = None);
    }
    #[cfg(not(target_os = "android"))]
    {
        with_app(|a| {
            if let Some(c) = a.client.take() {
                c.stop();
            }
        });
        rt.shutdown_timeout(Duration::from_secs(1));
    }
    Ok(())
}

fn wire_callbacks(ui: &AppWindow) {
    ui.on_save_setup(|server, token| {
        with_app(|a| {
            let cfg = ClientConfig { server: server.trim().to_string(), device_token: token.trim().to_string() };
            a.ui.set_setup_error("".into());
            a.ui.set_setup_busy(true);
            a.connect(cfg, true);
        })
    });
    ui.on_reset_setup(|| {
        with_app(|a| {
            if let Some(c) = a.client.take() {
                c.stop();
            }
            #[cfg(target_os = "android")]
            bg::stop();
            a.ui.set_panel("".into());
            a.ui.set_setup_token("".into());
            a.ui.set_setup_busy(false);
            a.ui.set_screen("setup".into());
        })
    });
    ui.on_select_thread(|id| with_app(|a| a.open_thread(id.to_string())));
    #[cfg(windows)]
    {
        ui.on_mini_close(|| later(|a| a.close_mini()));
        ui.on_mini_expand(|| later(|a| a.mini_to_full()));
        ui.on_mini_drag(|| with_app(|a| a.mini_drag()));
    }
    ui.on_thread_menu(|id| with_app(|a| a.show_thread_menu(id.to_string())));
    ui.on_set_folder(|_| with_app(|a| a.rebuild_threads()));
    ui.on_set_channel(|_| with_app(|a| a.rebuild_threads()));
    ui.on_set_tg_space(|id| with_app(|a| a.tg_pick_space(id.to_string())));
    ui.on_filter_changed(|_| with_app(|a| a.rebuild_threads()));
    ui.on_back(|| {
        let mut handled = false;
        with_app(|a| handled = a.back());
        // Android: Back on the first screen keeps the app (and its connection) alive in the
        // background like other messengers, instead of closing the activity.
        #[cfg(target_os = "android")]
        if !handled {
            handled = platform::move_task_to_back();
        }
        handled
    });
    chat::wire(ui);
    panels::wire(ui);
    features::wire(ui);
    ui.on_unlock(|pin| {
        with_app(|a| {
            if a.check_pin(&pin) {
                a.ui.set_locked(false);
            } else {
                a.toast("Sai mã PIN".into());
            }
        })
    });
}

impl App {
    // -- connection -----------------------------------------------------------------------

    fn connect(&mut self, cfg: ClientConfig, validating: bool) {
        self.validating = validating;
        // Android: reuse the process-wide connection (it may be running already, e.g. started
        // by the KeepAlive service) and replay its state to this screen.
        #[cfg(target_os = "android")]
        {
            self.client = Some(bg::client(cfg));
            bg::attach(std::sync::Arc::new(|u| on_ui(move |a| a.on_update(u))));
        }
        #[cfg(not(target_os = "android"))]
        {
            if let Some(c) = self.client.take() {
                c.stop();
            }
            let _guard = self.rt.enter();
            self.client = Some(Client::start(cfg, |u| on_ui(move |a| a.on_update(u))));
        }
    }

    fn on_update(&mut self, u: Update) {
        match u {
            Update::Connection(state) => self.on_connection(state),
            Update::Account(info) => {
                if let Some(info) = info {
                    self.ui.set_account_initials(util::initials(&info.display_name).into());
                    self.ui.set_account_name(info.display_name.into());
                    self.account_uin = info.uin;
                    self.account_state = Some(info.state);
                }
                self.refresh_status();
                self.refresh_threads();
                self.load_archived();
                self.load_channels();
                self.load_my_profile();
            }
            Update::Snapshot(threads) => {
                self.threads = threads;
                self.rebuild_threads();
                // A snapshot means a gap: reload the open conversation (and channels).
                self.load_channels();
                if let Some(id) = self.current.clone() {
                    self.load_history(id, None);
                }
            }
            Update::Event(ev) => self.on_event(ev),
            Update::Call(st) => self.on_call(st),
        }
    }

    fn on_connection(&mut self, state: ConnState) {
        if state == ConnState::Online {
            self.call_reconnected();
            self.update_online();
        }
        match &state {
            ConnState::Online if self.validating => {
                self.validating = false;
                if let Some(c) = &self.client {
                    if let Err(e) = c.config().save() {
                        self.toast(format!("Không lưu được cấu hình: {e}"));
                    }
                }
                self.ui.set_setup_busy(false);
                self.ui.set_setup_token("".into());
                self.ui.set_screen("main".into());
            }
            ConnState::Unauthorized => {
                if let Some(c) = self.client.take() {
                    c.stop();
                }
                #[cfg(target_os = "android")]
                bg::stop();
                self.validating = false;
                self.ui.set_setup_busy(false);
                self.ui.set_setup_error(
                    "Server từ chối mã thiết bị (sai hoặc đã bị thu hồi). Tạo mã mới ở trang quản trị.".into(),
                );
                self.ui.set_screen("setup".into());
            }
            ConnState::Offline(why) if self.validating => {
                self.ui.set_setup_error(
                    format!("Chưa kết nối được: {why}. Máy này đã vào tailnet chưa? Đang thử lại…").into(),
                );
            }
            _ => {}
        }
        self.refresh_status();
    }

    fn refresh_status(&self) {
        let conn = self.client.as_ref().map(|c| c.state());
        let (text, ok) = match (conn, self.account_state) {
            (Some(ConnState::Online), Some(AccountState::Online)) => ("Đang hoạt động".to_string(), true),
            (Some(ConnState::Online), Some(AccountState::SessionExpired)) => ("Phiên Zalo hết hạn, cần quét QR".into(), false),
            (Some(ConnState::Online), Some(AccountState::SignedOut)) => ("Server chưa đăng nhập Zalo".into(), false),
            (Some(ConnState::Online), _) => ("Server đang kết nối Zalo…".into(), false),
            (Some(ConnState::Offline(why)), _) => (format!("Mất kết nối ({why})"), false),
            (Some(ConnState::Unauthorized), _) => ("Mã thiết bị bị từ chối".into(), false),
            _ => ("Đang kết nối…".into(), false),
        };
        self.ui.set_conn_text(text.into());
        self.ui.set_conn_ok(ok);
    }

    /// Send a command; `done` runs on the UI thread with the answer.
    pub(crate) fn req(&self, cmd: Command, done: impl FnOnce(&mut App, Result<RespData, ClientError>) + Send + 'static) {
        let Some(c) = self.client.clone() else { return };
        self.rt.spawn(async move {
            let res = c.request(cmd).await;
            on_ui(move |a| done(a, res));
        });
    }

    /// Fire-and-forget command; shows `err` as a toast if it fails (empty: silent).
    pub(crate) fn fire(&self, cmd: Command, err: &'static str) {
        self.req(cmd, move |a, res| {
            if let (Err(e), false) = (res, err.is_empty()) {
                a.toast(format!("{err}: {e}"));
            }
        });
    }

    /// Like `fire`, with a success toast.
    pub(crate) fn fire_ok(&self, cmd: Command, ok: &'static str, err: &'static str) {
        self.req(cmd, move |a, res| match res {
            Ok(_) if !ok.is_empty() => a.toast(ok.into()),
            Ok(_) => {}
            Err(e) => a.toast(format!("{err}: {e}")),
        });
    }

    pub(crate) fn toast(&mut self, text: String) {
        self.toast_gen += 1;
        let gen = self.toast_gen;
        self.ui.set_toast(text.into());
        slint::Timer::single_shot(Duration::from_millis(3500), move || {
            with_app(|a| {
                if a.toast_gen == gen {
                    a.ui.set_toast("".into());
                }
            })
        });
    }

    /// Android Back / Escape: close the topmost layer. False when there is nothing to close.
    fn back(&mut self) -> bool {
        let ui = &self.ui;
        if ui.get_viewer_open() {
            self.close_viewer();
        } else if !ui.get_dialog().is_empty() {
            self.close_dialog();
        } else if !ui.get_sheet().is_empty() {
            ui.set_sheet("".into());
        } else if !ui.get_panel().is_empty() {
            self.close_panel();
        } else if ui.get_show_stickers() {
            ui.set_show_stickers(false);
        } else if self.reply_to.is_some() {
            self.cancel_reply();
        } else if ui.get_narrow() && ui.get_show_chat() {
            ui.set_show_chat(false);
            self.close_chat();
        } else if ui.get_narrow() && ui.get_folder() == channels::FOLDER_CHANNELS && ui.get_channel_open() {
            // phones: back from a channel to the channel list
            ui.set_channel_open(false);
        } else if ui.get_folder() != 0 {
            ui.set_folder(0);
            self.rebuild_threads();
        } else {
            return false;
        }
        true
    }

    // -- events ---------------------------------------------------------------------------

    fn on_event(&mut self, ev: Event) {
        match ev {
            Event::MessageNew(m) => self.on_new_message(m),
            Event::MessageUpdated(m) => self.replace_message(m),
            Event::MessageRecalled(r) => self.update_message(&r.msg_id, |m| {
                m.recalled = true;
                m.body = MessageBody::Text { text: String::new(), mentions: vec![] };
            }),
            Event::ReactionsChanged { msg, reactions } => self.update_message(&msg.msg_id, |m| m.reactions = reactions),
            Event::ThreadUpdated(t) => {
                match self.threads.iter_mut().find(|x| x.id == t.id) {
                    Some(x) => *x = t,
                    None => self.threads.push(t),
                }
                self.rebuild_threads();
                self.refresh_header();
            }
            Event::ReadUpTo { thread, .. } => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread) {
                    t.unread = 0;
                }
                self.rebuild_threads();
            }
            Event::Typing { thread, user } => self.on_typing(thread, user),
            Event::MediaUpdated(info) => self.on_media_updated(info),
            Event::AccountStatus(state) => {
                self.account_state = Some(state);
                self.refresh_status();
            }
            Event::ThreadRemoved { thread } => {
                self.threads.retain(|t| t.id != thread);
                if self.current.as_deref() == Some(thread.as_str()) {
                    self.ui.set_panel("".into());
                    self.ui.set_show_chat(false);
                    self.close_chat();
                }
                self.rebuild_threads();
            }
            Event::ArchivedChanged { thread, archived } => {
                if archived {
                    self.archived.insert(thread);
                } else {
                    self.archived.remove(&thread);
                }
                self.rebuild_threads();
            }
            Event::MessageDeleted(r) => {
                if let Some(i) = self.messages.iter().position(|m| m.id == r.msg_id) {
                    self.messages.remove(i);
                    self.rebuild_messages();
                }
            }
            Event::PinsChanged { thread } => {
                if self.current.as_deref() == Some(thread.as_str()) {
                    self.load_pinned();
                }
            }
            Event::ChannelsUpdated(list) => self.set_channels(list),
            // v4 form of the same change; this build gets `ChannelsUpdated`.
            Event::ChannelsChanged(_) => {}
            Event::GroupChanged { group } => {
                if self.current.as_deref() == Some(group.as_str()) {
                    self.load_group(group);
                }
            }
            Event::Ext { name, json } => self.on_ext_event(&name, &json),
        }
    }

    fn on_typing(&mut self, thread: String, user: String) {
        let name = self
            .group
            .as_ref()
            .filter(|g| g.id == thread)
            .and_then(|g| g.members.iter().find(|m| m.uid == user))
            .map(|m| util::first_name(&m.name))
            .unwrap_or_default();
        self.typing.insert(thread.clone(), (name, Instant::now()));
        self.rebuild_threads();
        if self.current.as_deref() == Some(thread.as_str()) {
            self.refresh_header();
        }
    }

    fn expire_typing(&mut self) {
        let before = self.typing.len();
        self.typing.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(6));
        if self.typing.len() != before {
            self.rebuild_threads();
            self.refresh_header();
        }
    }

    pub(crate) fn typing_text(&self, thread: &str) -> Option<String> {
        self.typing.get(thread).map(|(name, _)| {
            if name.is_empty() { "đang soạn tin…".to_string() } else { format!("{name} đang soạn tin…") }
        })
    }

    // -- thread list ----------------------------------------------------------------------

    fn in_folder(&self, t: &ThreadSummary, folder: i32) -> bool {
        if self.thread_hidden(&t.id) {
            return false;
        }
        // Telegram chats: their own folder, plus "Tất cả"/"Chưa đọc" when the user wants them there.
        if tg::is_tg(&t.id) {
            return match folder {
                6 => true,
                0 => self.feature_on("telegram_in_all"),
                1 => self.feature_on("telegram_in_all") && t.unread > 0,
                _ => false,
            };
        }
        if folder == 6 {
            return false;
        }
        if folder == channels::FOLDER_CHANNELS {
            // Channels hold exactly what the user put in them, archived or not.
            return self.shown_channel().is_some_and(|c| c.threads.contains(&t.id));
        }
        let archived = self.archived.contains(&t.id);
        match folder {
            FOLDER_ARCHIVED => archived,
            _ if archived => false,
            1 => t.unread > 0,
            2 => !t.is_group,
            3 => t.is_group,
            _ => true,
        }
    }

    pub(crate) fn rebuild_threads(&mut self) {
        self.threads.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.last_msg_ts_ms.cmp(&a.last_msg_ts_ms)));
        let filter = util::fold(&self.ui.get_filter());
        let folder = self.ui.get_folder();
        let all: Vec<ThreadSummary> = if self.tg_on() {
            let mut v = self.threads.clone();
            v.extend(self.tg.threads.iter().cloned());
            v.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.last_msg_ts_ms.cmp(&a.last_msg_ts_ms)));
            v
        } else {
            self.threads.clone()
        };
        let mut counts: Vec<i32> = (0..5)
            .map(|f| all.iter().filter(|t| t.unread > 0 && !t.muted && self.in_folder(t, f)).count() as i32)
            .collect();
        counts.push(self.channels_unread());
        counts.push(self.tg.threads.iter().filter(|t| t.unread > 0 && !t.muted).count() as i32);
        self.rebuild_channel_items();
        self.ui.set_folder_counts(ModelRc::new(VecModel::from(counts)));
        let visible: Vec<ThreadSummary> = all
            .iter()
            .filter(|t| self.in_folder(t, folder))
            .filter(|t| filter.is_empty() || util::fold(&t.name).contains(&filter))
            .cloned()
            .collect();
        let items: Vec<ThreadItem> = visible.iter().map(|t| self.thread_item(t)).collect();
        if folder == 6 {
            self.tg_rebuild_spaces();
        }
        if folder == channels::FOLDER_CHANNELS {
            let pins = self.shown_channel().map(|c| c.pinned.clone()).unwrap_or_default();
            let (pinned, rest): (Vec<ThreadItem>, Vec<ThreadItem>) = items.iter().cloned().partition(|t| pins.iter().any(|p| p == t.id.as_str()));
            let (groups, users): (Vec<ThreadItem>, Vec<ThreadItem>) = rest.into_iter().partition(|t| t.is_group);
            self.ui.set_channel_groups_first(self.shown_channel().is_some_and(|c| c.groups_first));
            sync_model(&self.channel_pinned, pinned);
            sync_model(&self.channel_users, users);
            sync_model(&self.channel_groups, groups);
        }
        sync_model(&self.thread_model, items);
        #[cfg(windows)]
        self.refresh_bubbles();
    }

    /// One row of a conversation list.
    pub(crate) fn thread_item(&mut self, t: &ThreadSummary) -> ThreadItem {
        let avatar = t.avatar_media.as_deref().and_then(|u| self.img(u, 112));
        let (prefix, preview) = match t.last_msg_preview.strip_prefix("Bạn: ") {
            Some(rest) => ("Bạn: ".to_string(), rest.to_string()),
            None => (String::new(), t.last_msg_preview.clone()),
        };
        ThreadItem {
            id: t.id.clone().into(),
            name: t.name.clone().into(),
            preview: preview.replace('\n', " ").into(),
            prefix: prefix.into(),
            time: util::short_time(t.last_msg_ts_ms).into(),
            unread: t.unread as i32,
            is_group: t.is_group,
            initials: util::initials(&t.name).into(),
            color: util::tint(&t.id),
            has_avatar: avatar.is_some(),
            avatar: avatar.unwrap_or_default(),
            pinned: t.pinned,
            muted: t.muted,
            archived: self.archived.contains(&t.id),
            typing: self.typing_text(&t.id).unwrap_or_default().into(),
        }
    }

    pub(crate) fn refresh_threads(&self) {
        self.req(Command::ListThreads { cursor: None, limit: 500 }, |a, res| {
            if let Ok(RespData::Threads { threads, .. }) = res {
                a.threads = threads;
                a.rebuild_threads();
                a.refresh_header();
            }
        });
    }

    fn load_my_profile(&mut self) {
        self.load_features();
        self.req(Command::MyProfile, |a, res| {
            if let Ok(RespData::Contact(me)) = res {
                a.my_avatar = me.avatar;
                a.refresh_my_avatar();
            }
        });
    }

    /// The account avatar (top left, Settings) once its image is cached.
    pub(crate) fn refresh_my_avatar(&mut self) {
        let Some(url) = self.my_avatar.clone() else { return };
        if let Some(img) = self.img(&url, 112) {
            self.ui.set_account_avatar(img);
            self.ui.set_account_has_avatar(true);
        }
    }

    fn load_archived(&self) {
        self.req(Command::ListArchived, |a, res| {
            if let Ok(RespData::ThreadIds(ids)) = res {
                a.archived = ids.into_iter().collect();
                a.rebuild_threads();
            }
        });
    }

    pub(crate) fn thread(&self, id: &str) -> Option<&ThreadSummary> {
        if tg::is_tg(id) {
            if tg::topic_of(id).is_some() {
                return self.tg.topics.get(tg::base_of(id))?.iter().find(|t| t.id == id);
            }
            return self.tg.threads.iter().find(|t| t.id == id);
        }
        self.threads.iter().find(|t| t.id == id)
    }
}

