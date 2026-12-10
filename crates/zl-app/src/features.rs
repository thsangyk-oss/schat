//! Extension features (protocol v10, `Command::Ext`): the "Tính năng mở rộng" switches and the
//! pages of each feature. Pages are lists of rows (`ExtRow`, drawn by ui/ext.slint) built here,
//! so a feature page is a function, not a new screen.

use std::collections::HashMap;
use std::rc::Rc;

use serde_json::{json, Value};
use slint::{Image, ModelRc, SharedString, VecModel};
use zl_client_core::zl_proto::{Command, Message, RespData};

use crate::{util, with_app, App, AppWindow, ExtRow};

/// (key, section, title, description, lives on this device only).
pub const FEATURES: &[(&str, &str, &str, &str, bool)] = &[
    ("pcimport", "Zalo", "Nhập lịch sử từ Zalo PC", "Máy Windows có cài Zalo PC: đưa tin cũ trong Zalo PC lên server", false),
    ("history", "Zalo", "Tải tin cũ từ cloud Zalo", "Cuộn lên hết tin của nhóm hoặc Cloud của tôi thì tải thêm tin cũ từ Zalo", false),
    ("schedule", "Zalo", "Hẹn giờ gửi tin", "Server gửi đúng giờ kể cả khi mọi máy đều tắt", false),
    ("reminder", "Zalo", "Nhắc hẹn", "Thông báo nhắc việc trên mọi máy đúng giờ", false),
    ("voice", "Zalo", "Tin nhắn thoại", "Nút micro khi ô soạn tin trống: bấm để ghi âm, bấm lại để gửi", false),
    ("presence", "Zalo", "Trạng thái hoạt động", "\"Đang hoạt động\" / \"Truy cập … trước\" dưới tên người trong chat 1-1", false),
    ("edit", "Zalo", "Sửa tin đã gửi", "Trong 15 phút (Zalo: thu hồi rồi gửi lại tin đã sửa)", false),
    ("linkpreview", "Zalo", "Xem trước liên kết", "Thẻ tiêu đề, ảnh cho liên kết trong tin nhắn", false),
    ("friends", "Zalo", "Kết bạn", "Gửi, chấp nhận, từ chối, hủy lời mời kết bạn", false),
    ("stickersuggest", "Zalo", "Gợi ý nhãn dán", "Hiện nhãn dán hợp với chữ đang gõ", false),
    ("drafts", "Zalo", "Đồng bộ bản nháp", "Gõ dở trên máy này, mở máy khác vẫn còn", false),
    ("saved", "Zalo", "Lưu tin nhắn", "Đánh dấu tin để xem lại, kèm nhắc lại", false),
    ("groupnote", "Zalo", "Ghi chú nhóm", "Ghi chú riêng của bạn cho từng nhóm", false),
    ("advsearch", "Zalo", "Tìm kiếm nâng cao", "from:tên  after:1/12/2026  before:…  has:ảnh|tệp|link", false),
    ("groupcall", "Zalo", "Gọi nhóm", "Nút gọi thoại trong nhóm", false),
    ("docpreview", "Zalo", "Đọc trước tài liệu", "Xem nội dung PDF, Word, Excel, PowerPoint ngay trong app", false),
    ("groupstats", "Zalo", "Thống kê nhóm", "Ai nhắn nhiều, giờ nào sôi nổi", false),
    ("privacy_seen", "Riêng tư", "Không gửi \"Đã xem\"", "Người gửi không biết bạn đã đọc", false),
    ("privacy_typing", "Riêng tư", "Không gửi \"Đang soạn tin\"", "", false),
    ("hidden", "Riêng tư", "Ẩn trò chuyện", "Ẩn hội thoại khỏi danh sách (đồng bộ Zalo), mở bằng mã PIN", false),
    ("vanish", "Riêng tư", "Tin tự ẩn", "Tin của hội thoại tự ẩn phía bạn sau thời gian chọn", false),
    ("applock", "Riêng tư", "Khóa ứng dụng", "Hỏi mã PIN khi mở Schat (riêng máy này)", true),
    ("watch", "Tự động & AI", "Báo khi có từ khóa", "Thông báo khi nhóm nhắc tới từ bạn theo dõi, kể cả nhóm tắt thông báo", false),
    ("autoreply", "Tự động & AI", "Tự trả lời", "Trả lời tự động theo luật hoặc bằng AI", false),
    ("scripts", "Tự động & AI", "Script tự động", "Viết script nhỏ (rhai) chạy khi hội thoại có tin mới", false),
    ("ai", "Tự động & AI", "Trợ lý AI", "Tóm tắt hội thoại, hỏi đáp về nội dung đã nhắn", false),
    ("translate", "Tự động & AI", "Dịch tin nhắn", "Dịch qua AI riêng trên server", false),
    ("mcp", "Tự động & AI", "MCP cho AI", "Cho trợ lý AI trên máy chủ đọc/gửi tin qua giao thức MCP", false),
    ("telegram", "Telegram", "Tab Telegram", "Đăng nhập tài khoản Telegram ngay trong Schat, chat chung một chỗ (riêng máy này, nói chuyện thẳng với Telegram, không qua server)", true),
    ("emoticon", "Khác", "Đổi biểu tượng chữ thành emoji", ":) → 🙂, <3 → ❤️ khi gửi (riêng máy này)", true),
    ("pwlogin", "Khác", "Đăng nhập Zalo bằng mật khẩu", "Thêm cách đăng nhập bằng số điện thoại + mật khẩu ở trang quản trị server", false),
];

#[derive(Debug, Clone, PartialEq)]
pub enum Page {
    Features,
    Tools(String),
    Schedule(String),
    Reminders(String),
    Saved,
    Watch,
    AutoReply,
    Script(String),
    Note(String),
    AiAsk(String),
    Stats(String),
    Mcp,
    AppLock,
    Hidden,
    Telegram,
    PcImport,
    /// Settings → Kiểu thông báo trên máy tính (Windows).
    PcNotify,
    Text { title: String, text: String },
}

pub(crate) struct ExtUi {
    /// Server-side switches (`features.get`).
    pub flags: HashMap<String, bool>,
    pub ai_configured: bool,
    pub page: Option<Page>,
    pub back: Vec<Page>,
    /// Typed values of the current page's fields, by row id.
    pub form: HashMap<String, String>,
    /// Data the current page shows (last server answer).
    pub data: Value,
    pub model: Rc<VecModel<ExtRow>>,
    /// Zalo hidden chats (`hidden.list`) and whether they are shown (PIN given).
    pub hidden: Vec<String>,
    pub hidden_unlocked: bool,
    /// Sticker keywords for suggestions (folded).
    pub sticker_words: Vec<String>,
    /// Link previews by URL: (title, description, image URL); empty title = none.
    pub links: HashMap<String, (String, String, String)>,
    pub links_loading: std::collections::HashSet<String>,
    /// Presence label of the open 1-1 chat.
    pub presence: Option<(String, String)>,
    /// Message being edited (composer in edit mode).
    pub editing: Option<String>,
    /// Draft sync: the text last sent, and a timer.
    pub draft_sent: HashMap<String, String>,
    pub draft_timer: Option<slint::Timer>,
}

impl ExtUi {
    pub fn new(ui: &AppWindow) -> Self {
        let model = Rc::new(VecModel::default());
        ui.set_ext_rows(ModelRc::from(model.clone()));
        Self {
            flags: HashMap::new(),
            ai_configured: false,
            page: None,
            back: Vec::new(),
            form: HashMap::new(),
            data: Value::Null,
            model,
            hidden: Vec::new(),
            hidden_unlocked: false,
            sticker_words: Vec::new(),
            links: HashMap::new(),
            links_loading: Default::default(),
            presence: None,
            editing: None,
            draft_sent: HashMap::new(),
            draft_timer: None,
        }
    }
}

pub fn wire(ui: &AppWindow) {
    ui.on_ext_click(|id| with_app(|a| a.ext_click(id.as_str())));
    ui.on_ext_toggle(|id, v| with_app(|a| a.ext_toggle(id.as_str(), v)));
    ui.on_ext_edit(|id, t| {
        with_app(|a| {
            a.ext.form.insert(id.to_string(), t.to_string());
        })
    });
}

// -- rows -------------------------------------------------------------------------------------

fn row(id: &str, kind: &str, title: impl Into<String>, detail: impl Into<String>) -> ExtRow {
    ExtRow {
        id: id.into(),
        kind: kind.into(),
        title: SharedString::from(title.into()),
        detail: SharedString::from(detail.into()),
        value: SharedString::new(),
        checked: false,
        danger: false,
        action: SharedString::new(),
        icon: Image::default(),
        sel: -1,
    }
}
fn header(t: &str) -> ExtRow {
    row("", "header", t, "")
}
fn toggle(id: &str, t: impl Into<String>, d: impl Into<String>, on: bool) -> ExtRow {
    ExtRow { checked: on, ..row(id, "toggle", t, d) }
}
fn button(id: &str, t: impl Into<String>, d: impl Into<String>) -> ExtRow {
    ExtRow { action: "chevron".into(), ..row(id, "button", t, d) }
}
fn item(id: &str, t: impl Into<String>, d: impl Into<String>, action: &str) -> ExtRow {
    ExtRow { action: action.into(), ..row(id, "item", t, d) }
}
fn text(t: &str, v: impl Into<String>) -> ExtRow {
    ExtRow { value: SharedString::from(v.into()), ..row("", "text", t, "") }
}
fn primary(id: &str, t: &str) -> ExtRow {
    row(id, "primary", t, "")
}
fn chips(id: &str, labels: &[&str]) -> ExtRow {
    let l = |i: usize| labels.get(i).copied().unwrap_or("").to_string();
    ExtRow { action: l(2).into(), value: l(3).into(), ..row(id, "chips", l(0), l(1)) }
}
fn bar(t: &str, d: &str, pct: f32, accent: bool) -> ExtRow {
    ExtRow { value: format!("{pct:.0}").into(), checked: accent, ..row("", "bar", t, d) }
}

/// Quick times for schedules and reminders.
const WHEN_CHIPS: [&str; 4] = ["Sau 30 phút", "Sau 1 giờ", "20:00", "Sáng mai 8:00"];

fn when_from_chip(i: usize) -> i64 {
    let now = util::now_ms();
    match i {
        0 => now + 30 * 60_000,
        1 => now + 60 * 60_000,
        2 => util::next_local_time(20, 0),
        _ => util::next_local_time(8, 0),
    }
}

impl App {
    pub(crate) fn feature_on(&self, key: &str) -> bool {
        if key == "telegram_in_all" {
            return self.settings.local_features.get(key).copied().unwrap_or(false);
        }
        if let Some((_, _, _, _, true)) = FEATURES.iter().find(|f| f.0 == key) {
            return self.settings.local_features.get(key).copied().unwrap_or(false);
        }
        self.ext.flags.get(key).copied().unwrap_or(false)
    }

    /// Call an extension command; `done` gets its JSON answer.
    pub(crate) fn ext_call(&self, name: &str, args: Value, done: impl FnOnce(&mut App, Result<Value, String>) + Send + 'static) {
        let cmd = Command::Ext { name: name.to_string(), args: args.to_string() };
        self.req(cmd, move |a, res| {
            let out = match res {
                Ok(RespData::Json(j)) => Ok(serde_json::from_str(&j).unwrap_or(Value::Null)),
                Ok(_) => Ok(Value::Null),
                Err(e) => Err(e.to_string().trim_start_matches("internal error: ").to_string()),
            };
            done(a, out)
        });
    }

    /// Fire-and-forget extension command with a toast on failure (and on success, if given).
    fn ext_fire(&self, name: &str, args: Value, ok: &'static str) {
        self.ext_call(name, args, move |a, res| match res {
            Ok(_) if !ok.is_empty() => a.toast(ok.into()),
            Ok(_) => {}
            Err(e) => a.toast(e),
        });
    }

    /// After connecting: the switches and the data features need up front.
    pub(crate) fn load_features(&mut self) {
        self.ext_call("features.get", Value::Null, |a, res| {
            if let Ok(v) = res {
                a.apply_flags(&v);
                if a.feature_on("hidden") {
                    a.ext_call("hidden.list", Value::Null, |a, res| {
                        if let Ok(v) = res {
                            a.ext.hidden = strings(&v["threads"]);
                            a.rebuild_threads();
                        }
                    });
                }
                a.tg_sync_config();
                if a.feature_on("stickersuggest") && a.ext.sticker_words.is_empty() {
                    a.ext_call("stickers.keywords", Value::Null, |a, res| {
                        if let Ok(v) = res {
                            a.ext.sticker_words = strings(&v["keywords"]).iter().map(|w| util::fold(w)).collect();
                        }
                    });
                }
            }
        });
    }

    fn apply_flags(&mut self, v: &Value) {
        if let Some(m) = v["flags"].as_object() {
            self.ext.flags = m.iter().map(|(k, v)| (k.clone(), v.as_bool().unwrap_or(false))).collect();
        }
        self.ext.ai_configured = v["ai_configured"].as_bool().unwrap_or(false);
        self.ui.set_feat_voice(self.feature_on("voice"));
        self.ui.set_feat_groupcall(self.feature_on("groupcall"));
        if self.ext.page == Some(Page::Features) {
            self.render_page();
        }
        self.refresh_header();
    }

    /// `Event::Ext` from the server.
    pub(crate) fn on_ext_event(&mut self, name: &str, json: &str) {
        let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
        match name {
            "features" => self.apply_flags(&v),
            "hidden" => {
                self.ext.hidden = strings(&v["threads"]);
                self.rebuild_threads();
            }
            "draft" => self.on_remote_draft(&v),
            "watch.hit" | "reminder.due" | "saved.due" => {
                if let Some((thread, title, body)) = ext_notification(name, json) {
                    let source = if crate::tg::is_tg(&thread) { crate::notice::Source::Telegram } else { crate::notice::Source::App };
                    self.notice(crate::notice::Notice { thread, source, chat: title.clone(), sender: String::new(), text: body.clone(), silent: false });
                    if name == "reminder.due" {
                        self.toast(format!("{title}: {body}"));
                    }
                }
            }
            "schedule.failed" => self.toast(format!("Tin hẹn giờ chưa gửi được: {}", v["error"].as_str().unwrap_or(""))),
            "schedule" | "reminder" | "saved" | "vanish" | "note" => {
                let refresh = matches!(
                    (&self.ext.page, name),
                    (Some(Page::Schedule(_)), "schedule") | (Some(Page::Reminders(_)), "reminder") | (Some(Page::Saved), "saved")
                );
                if refresh {
                    self.ext.data = v;
                    self.render_page();
                }
            }
            _ => {}
        }
    }

    // -- navigation ---------------------------------------------------------------------------

    pub(crate) fn open_ext(&mut self, page: Page) {
        if let Some(cur) = self.ext.page.take() {
            if cur != page {
                self.ext.back.push(cur);
            }
        }
        self.ext.form.clear();
        self.ext.data = Value::Null;
        self.ext.page = Some(page);
        self.ui.set_sheet("".into());
        self.ui.set_panel("ext".into());
        self.render_page();
        self.load_page();
    }

    fn ext_back(&mut self) {
        match self.ext.back.pop() {
            Some(p) => {
                self.ext.page = None;
                self.ext.form.clear();
                self.ext.data = Value::Null;
                self.ext.page = Some(p);
                self.render_page();
                self.load_page();
            }
            None => {
                self.ext.page = None;
                self.ui.set_panel("".into());
                self.ui.invoke_refocus();
            }
        }
    }

    /// Fetch what the page shows.
    fn load_page(&mut self) {
        let Some(page) = self.ext.page.clone() else { return };
        let (name, args) = match &page {
            Page::Features => ("features.get", Value::Null),
            Page::Schedule(_) => ("schedule.list", Value::Null),
            Page::Reminders(_) => ("reminder.list", Value::Null),
            Page::Saved => ("saved.list", Value::Null),
            Page::Watch => ("watch.get", Value::Null),
            Page::AutoReply => ("autoreply.get", Value::Null),
            Page::Script(t) => ("scripts.get", json!({ "thread": t })),
            Page::Note(t) => ("note.get", json!({ "thread": t })),
            Page::Stats(t) => ("stats.group", json!({ "thread": t, "days": 30 })),
            Page::Mcp => ("mcp.token", Value::Null),
            Page::Tools(t) => {
                let t = t.clone();
                if self.feature_on("vanish") {
                    self.ext_call("vanish.get", json!({ "thread": t }), move |a, res| {
                        if let (Ok(v), Some(Page::Tools(_))) = (res, &a.ext.page) {
                            a.ext.data["vanish"] = v["seconds"].clone();
                            a.render_page();
                        }
                    });
                }
                let direct = self.thread(&t).is_some_and(|x| !x.is_group);
                if self.feature_on("friends") && direct {
                    self.ext_call("friends.status", json!({ "uid": t }), move |a, res| {
                        if let (Ok(v), Some(Page::Tools(_))) = (res, &a.ext.page) {
                            a.ext.data["friend"] = v["status"].clone();
                            a.render_page();
                        }
                    });
                }
                return;
            }
            _ => return,
        };
        self.ui.set_ext_busy(true);
        let want = page.clone();
        self.ext_call(name, args, move |a, res| {
            a.ui.set_ext_busy(false);
            if a.ext.page.as_ref() != Some(&want) {
                return;
            }
            match res {
                Ok(v) => {
                    if want == Page::Features {
                        a.apply_flags(&v);
                    }
                    if let Page::Note(_) = want {
                        a.ext.form.insert("note".into(), v["text"].as_str().unwrap_or("").into());
                    }
                    if let Page::Script(_) = want {
                        a.ext.form.insert("code".into(), v["script"]["code"].as_str().unwrap_or("").into());
                    }
                    if want == Page::Watch {
                        let kw = strings(&v["keywords"]).join(", ");
                        a.ext.form.insert("keywords".into(), kw);
                    }
                    a.ext.data = v;
                    a.render_page();
                }
                Err(e) => a.toast(e),
            }
        });
    }

    fn set_page(&mut self, title: &str, subtitle: &str, rows: Vec<ExtRow>) {
        self.ui.set_ext_title(title.into());
        self.ui.set_ext_subtitle(subtitle.into());
        self.ui.set_ext_has_action(false);
        self.ext.model.set_vec(rows);
    }

    fn thread_name(&self, id: &str) -> String {
        self.thread(id).map(|t| t.name.clone()).unwrap_or_else(|| id.to_string())
    }

    fn form(&self, id: &str) -> String {
        self.ext.form.get(id).cloned().unwrap_or_default()
    }

    /// Rebuild the rows of the current page.
    pub(crate) fn render_page(&mut self) {
        let Some(page) = self.ext.page.clone() else { return };
        let d = self.ext.data.clone();
        match page {
            Page::Features => {
                let mut rows = Vec::new();
                let mut section = "";
                for (key, sec, title, detail, _) in FEATURES {
                    if *sec != section {
                        section = sec;
                        rows.push(header(sec));
                    }
                    let on = self.feature_on(key);
                    let mut detail = detail.to_string();
                    if matches!(*key, "ai" | "translate" | "autoreply") && !self.ext.ai_configured {
                        detail.push_str(" · cần cấu hình [ai] trên server");
                    }
                    rows.push(toggle(&format!("f:{key}"), *title, detail, on));
                    if on {
                        match *key {
                            "reminder" => rows.push(button("p:reminders", "    Danh sách nhắc hẹn", "")),
                            "saved" => rows.push(button("p:saved", "    Tin đã lưu", "")),
                            "watch" => rows.push(button("p:watch", "    Từ khóa theo dõi", "")),
                            "autoreply" => rows.push(button("p:autoreply", "    Luật tự trả lời", "")),
                            "mcp" => rows.push(button("p:mcp", "    Địa chỉ và mã truy cập MCP", "")),
                            "applock" => rows.push(button("p:applock", "    Mã PIN", if self.settings.lock_pin.is_empty() { "Chưa đặt" } else { "Đã đặt" })),
                            "hidden" => rows.push(button("p:hidden", "    Trò chuyện đã ẩn", format!("{}", self.ext.hidden.len()))),
                            "telegram" => rows.push(button("p:telegram", "    Tài khoản Telegram", self.tg_status_text())),
                            "pcimport" if cfg!(windows) => rows.push(button("p:pcimport", "    Nhập ngay từ máy này", "")),
                            _ => {}
                        }
                    }
                }
                self.set_page("Tính năng mở rộng", "Bật/tắt từng tính năng; đồng bộ mọi máy trừ mục ghi \"riêng máy này\"", rows);
            }
            Page::Tools(t) => {
                let th = self.thread(&t).cloned();
                let is_group = th.as_ref().is_some_and(|x| x.is_group);
                let mut rows = vec![header("Tin nhắn")];
                if self.feature_on("schedule") {
                    rows.push(button("p:schedule", "Hẹn giờ gửi tin", ""));
                }
                if self.feature_on("reminder") {
                    rows.push(button("p:reminders", "Nhắc hẹn", ""));
                }
                if self.feature_on("history") && is_group {
                    rows.push(button("history", "Tải thêm tin cũ từ cloud Zalo", "Tối đa 500 tin mỗi lần"));
                }
                if self.feature_on("ai") {
                    rows.push(header("AI"));
                    rows.push(button("ai-summary", "Tóm tắt hội thoại", "200 tin gần nhất"));
                    rows.push(button("p:ai-ask", "Hỏi AI về hội thoại", ""));
                }
                if is_group && (self.feature_on("groupnote") || self.feature_on("groupstats")) {
                    rows.push(header("Nhóm"));
                    if self.feature_on("groupnote") {
                        rows.push(button("p:note", "Ghi chú nhóm", "Chỉ mình bạn thấy"));
                    }
                    if self.feature_on("groupstats") {
                        rows.push(button("p:stats", "Thống kê nhóm", "30 ngày qua"));
                    }
                }
                if !is_group && self.feature_on("friends") {
                    let st = d["friend"].as_str().unwrap_or("");
                    let (label, id) = match st {
                        "friend" => ("Đã là bạn bè", ""),
                        "sent" => ("Đã gửi lời mời · bấm để hủy", "friend-undo"),
                        "incoming" => ("Người này mời kết bạn · bấm để chấp nhận", "friend-accept"),
                        "stranger" => ("Kết bạn", "friend-send"),
                        _ => ("Đang kiểm tra kết bạn…", ""),
                    };
                    rows.push(header("Bạn bè"));
                    rows.push(button(if id.is_empty() { "" } else { id }, label, ""));
                    if st == "incoming" {
                        rows.push(button("friend-reject", "Từ chối lời mời", ""));
                    }
                }
                if self.feature_on("vanish") || self.feature_on("hidden") {
                    rows.push(header("Riêng tư"));
                }
                if self.feature_on("vanish") {
                    let secs = d["vanish"].as_i64().unwrap_or(0);
                    let cur = match secs {
                        0 => "Tắt".to_string(),
                        3600 => "1 giờ".into(),
                        86_400 => "1 ngày".into(),
                        604_800 => "7 ngày".into(),
                        s => format!("{} phút", s / 60),
                    };
                    rows.push(row("", "text", "Tin tự ẩn (phía bạn)", ""));
                    if let Some(r) = rows.last_mut() {
                        r.value = format!("Hiện tại: {cur}").into();
                    }
                    rows.push(chips("vanish", &["Tắt", "1 giờ", "1 ngày", "7 ngày"]));
                }
                if self.feature_on("hidden") {
                    let hidden = self.ext.hidden.contains(&t);
                    rows.push(button("hide", if hidden { "Bỏ ẩn trò chuyện" } else { "Ẩn trò chuyện" }, ""));
                }
                if self.feature_on("scripts") || self.feature_on("autoreply") {
                    rows.push(header("Tự động"));
                    if self.feature_on("autoreply") {
                        rows.push(button("autoreply-here", "Tự trả lời hội thoại này", ""));
                    }
                    if self.feature_on("scripts") {
                        rows.push(button("p:script", "Script tự động", ""));
                    }
                }
                if rows.len() == 1 {
                    rows.push(text("", "Chưa bật tính năng nào cho hội thoại. Cài đặt → Tính năng mở rộng."));
                }
                self.set_page("Công cụ", &th.map(|x| x.name).unwrap_or_default(), rows);
            }
            Page::Schedule(t) => {
                let mut rows = vec![
                    ExtRow { value: self.form("text").into(), ..row("text", "area", "Nội dung", "Tin nhắn sẽ gửi") },
                    ExtRow { value: self.form("when").into(), ..row("when", "input", "Thời điểm", "VD: 20:30 hoặc 08:00 25/12") },
                    chips("when-chip", &WHEN_CHIPS),
                    primary("schedule-add", "Hẹn giờ gửi"),
                    header("Đã hẹn"),
                ];
                let mut any = false;
                for it in d["items"].as_array().cloned().unwrap_or_default() {
                    if it["thread"].as_str() != Some(t.as_str()) {
                        continue;
                    }
                    any = true;
                    let id = format!("schedule-cancel:{}", it["id"].as_str().unwrap_or(""));
                    rows.push(item(&id, it["text"].as_str().unwrap_or(""), util::when_label(it["due_ms"].as_i64().unwrap_or(0)), "Hủy"));
                }
                if !any {
                    rows.push(text("", "Chưa hẹn tin nào trong hội thoại này"));
                }
                self.set_page("Hẹn giờ gửi tin", &self.thread_name(&t), rows);
            }
            Page::Reminders(t) => {
                let mut rows = vec![
                    ExtRow { value: self.form("text").into(), ..row("text", "input", "Nhắc việc gì", "VD: Gọi lại cho Lan") },
                    ExtRow { value: self.form("when").into(), ..row("when", "input", "Lúc nào", "VD: 20:30 hoặc 08:00 25/12") },
                    chips("when-chip", &WHEN_CHIPS),
                    primary("reminder-add", "Thêm nhắc hẹn"),
                    header("Sắp tới"),
                ];
                let items = d["items"].as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    rows.push(text("", "Chưa có nhắc hẹn"));
                }
                for it in items {
                    let id = format!("reminder-cancel:{}", it["id"].as_str().unwrap_or(""));
                    let mut detail = util::when_label(it["due_ms"].as_i64().unwrap_or(0));
                    if let Some(th) = it["thread"].as_str().filter(|s| !s.is_empty()) {
                        detail = format!("{detail} · {}", self.thread_name(th));
                    }
                    rows.push(item(&id, it["text"].as_str().unwrap_or(""), detail, "Xóa"));
                }
                let sub = if t.is_empty() { String::new() } else { self.thread_name(&t) };
                self.set_page("Nhắc hẹn", &sub, rows);
            }
            Page::Saved => {
                let mut rows = Vec::new();
                let items = d["items"].as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    rows.push(text("", "Chưa lưu tin nào. Chuột phải (hoặc nhấn giữ) một tin → Lưu tin."));
                }
                for it in items {
                    let msg: Option<Message> = serde_json::from_value(it["message"].clone()).ok();
                    let mid = it["msg_id"].as_str().unwrap_or("");
                    let thread = it["thread"].as_str().unwrap_or("");
                    let title = msg.as_ref().map(util::preview_plain).unwrap_or_default();
                    let mut detail = format!("{} · {}", self.thread_name(thread), msg.as_ref().map(|m| m.sender_name.clone()).unwrap_or_default());
                    if let Some(n) = it["note"].as_str().filter(|s| !s.is_empty()) {
                        detail = format!("{n} · {detail}");
                    }
                    let due = it["due_ms"].as_i64().unwrap_or(0);
                    if due > 0 {
                        detail = format!("{detail} · nhắc {}", util::when_label(due));
                    }
                    rows.push(item(&format!("saved-open:{thread}:{mid}"), title, detail, "Bỏ lưu"));
                }
                self.set_page("Tin đã lưu", "", rows);
            }
            Page::Watch => {
                let rows = vec![
                    text("", "Server báo cho mọi máy khi một nhóm nhắc tới các từ dưới đây, kể cả nhóm đang tắt thông báo. Không phân biệt dấu, hoa thường."),
                    ExtRow { value: self.form("keywords").into(), ..row("keywords", "area", "Từ khóa (cách nhau bằng dấu phẩy)", "VD: họp, deadline, Sang") },
                    toggle("include-direct", "Theo dõi cả chat 1-1", "", d["include_direct"].as_bool().unwrap_or(false)),
                    primary("watch-save", "Lưu"),
                ];
                self.set_page("Báo khi có từ khóa", "", rows);
            }
            Page::AutoReply => {
                let mut rows = vec![text(
                    "",
                    "Mỗi hội thoại chỉ được tự trả lời một lần trong 30 phút. Luật \"mọi chat 1-1\" không áp cho nhóm; muốn tự trả lời trong nhóm thì tạo luật từ Công cụ của nhóm đó.",
                )];
                let rules = d["rules"].as_array().cloned().unwrap_or_default();
                rows.push(header("Luật"));
                if rules.is_empty() {
                    rows.push(text("", "Chưa có luật nào"));
                }
                for (i, r) in rules.iter().enumerate() {
                    let th = r["thread"].as_str().unwrap_or("");
                    let who = if th.is_empty() { "Mọi chat 1-1".to_string() } else { self.thread_name(th) };
                    let kw = r["keyword"].as_str().unwrap_or("");
                    let what = if r["ai"].as_bool().unwrap_or(false) { "AI trả lời" } else { "Trả lời" };
                    let title = format!("{who}{}", if kw.is_empty() { String::new() } else { format!(" · khi có \"{kw}\"") });
                    rows.push(item(&format!("rule-del:{i}"), title, format!("{what}: {}", r["reply"].as_str().unwrap_or("")), "Xóa"));
                }
                let target = self.form("rule-thread");
                rows.push(header("Thêm luật"));
                rows.push(text("Áp cho", if target.is_empty() { "Mọi chat 1-1".to_string() } else { self.thread_name(&target) }));
                rows.push(ExtRow { value: self.form("rule-keyword").into(), ..row("rule-keyword", "input", "Chỉ khi tin có chữ (để trống = mọi tin)", "") });
                rows.push(ExtRow {
                    value: self.form("rule-reply").into(),
                    ..row("rule-reply", "area", "Nội dung trả lời (hoặc hướng dẫn cho AI)", "VD: Mình đang bận, sẽ gọi lại sau nhé!")
                });
                rows.push(toggle("rule-ai", "Để AI soạn câu trả lời", "Dựa trên 30 tin gần nhất và hướng dẫn ở trên", self.form("rule-ai") == "1"));
                rows.push(primary("rule-add", "Thêm luật"));
                self.set_page("Tự trả lời", "", rows);
            }
            Page::Script(t) => {
                let s = &d["script"];
                let mut rows = vec![
                    text(
                        "",
                        "Script chạy trên server mỗi khi hội thoại có tin mới. Biến: text, sender, thread, is_group. Hàm: reply(\"…\") (tối đa 3 lần).\nVí dụ:  if text.contains(\"giá\") { reply(\"Bảng giá: …\"); }",
                    ),
                    ExtRow { value: self.form("code").into(), ..row("code", "area", "Script (rhai)", "if text.contains(\"...\") { reply(\"...\"); }") },
                    toggle("script-enabled", "Bật script", "", self.ext.form.get("enabled").map(|v| v == "1").unwrap_or(s["enabled"].as_bool().unwrap_or(false))),
                    primary("script-save", "Lưu"),
                    ExtRow { value: self.form("test").into(), ..row("test", "input", "Thử với tin nhắn", "VD: cho hỏi giá") },
                    button("script-test", "Chạy thử (không gửi)", ""),
                ];
                if let Some(e) = s["last_error"].as_str().filter(|e| !e.is_empty()) {
                    rows.push(ExtRow { danger: true, ..text("Lỗi lần chạy trước", e) });
                }
                if let Some(r) = d["test_result"].as_str() {
                    rows.push(text("Kết quả chạy thử", r));
                }
                self.set_page("Script tự động", &self.thread_name(&t), rows);
            }
            Page::Note(t) => {
                let rows = vec![
                    ExtRow { value: self.form("note").into(), ..row("note", "area", "", "Ghi chú riêng của bạn cho nhóm này") },
                    primary("note-save", "Lưu"),
                ];
                self.set_page("Ghi chú nhóm", &self.thread_name(&t), rows);
            }
            Page::AiAsk(t) => {
                let mut rows = vec![
                    ExtRow { value: self.form("q").into(), ..row("q", "input", "Câu hỏi", "VD: Hẹn gặp lúc mấy giờ?") },
                    primary("ai-ask", "Hỏi"),
                ];
                if let Some(a) = d["text"].as_str() {
                    rows.push(text("Trả lời", a));
                }
                self.set_page("Hỏi AI", &self.thread_name(&t), rows);
            }
            Page::Stats(t) => {
                let mut rows = Vec::new();
                if d.is_null() {
                    rows.push(text("", "Đang tính…"));
                } else {
                    let total = d["total"].as_u64().unwrap_or(0);
                    rows.push(text(
                        "",
                        format!(
                            "{} tin trong {} ngày · {} người nhắn · bạn gửi {}",
                            total,
                            d["days"].as_u64().unwrap_or(30),
                            d["people"].as_u64().unwrap_or(0),
                            d["mine"].as_u64().unwrap_or(0)
                        ),
                    ));
                    rows.push(header("Nhắn nhiều nhất"));
                    let top = d["top"].as_array().cloned().unwrap_or_default();
                    let max = top.first().and_then(|x| x["count"].as_u64()).unwrap_or(1).max(1) as f32;
                    for p in top {
                        let c = p["count"].as_u64().unwrap_or(0);
                        rows.push(bar(p["name"].as_str().unwrap_or(""), &c.to_string(), c as f32 * 100.0 / max, true));
                    }
                    rows.push(header("Theo giờ trong ngày"));
                    let hours: Vec<u64> = d["hours"].as_array().map(|a| a.iter().map(|x| x.as_u64().unwrap_or(0)).collect()).unwrap_or_default();
                    let hmax = hours.iter().copied().max().unwrap_or(1).max(1) as f32;
                    for (h, c) in hours.iter().enumerate() {
                        rows.push(bar(&format!("{h:02}:00"), &c.to_string(), *c as f32 * 100.0 / hmax, false));
                    }
                    rows.push(header("Theo thứ"));
                    let wd: Vec<u64> = d["weekdays"].as_array().map(|a| a.iter().map(|x| x.as_u64().unwrap_or(0)).collect()).unwrap_or_default();
                    let wmax = wd.iter().copied().max().unwrap_or(1).max(1) as f32;
                    for (i, name) in ["Chủ nhật", "Thứ hai", "Thứ ba", "Thứ tư", "Thứ năm", "Thứ sáu", "Thứ bảy"].iter().enumerate() {
                        let c = wd.get(i).copied().unwrap_or(0);
                        rows.push(bar(name, &c.to_string(), c as f32 * 100.0 / wmax, false));
                    }
                }
                self.set_page("Thống kê nhóm", &self.thread_name(&t), rows);
            }
            Page::Mcp => {
                let mut rows = vec![text(
                    "",
                    "Chỉ trợ lý AI chạy trên chính máy chủ (127.0.0.1) dùng được, và phải có mã truy cập. Công cụ: list_threads, read_messages, search_messages, send_message.",
                )];
                if let Some(tok) = d["token"].as_str() {
                    let url = d["url"].as_str().unwrap_or("");
                    rows.push(text("Địa chỉ", url));
                    rows.push(text("Mã truy cập (header Authorization: Bearer …)", tok));
                    rows.push(text(
                        "Thêm vào Claude Code trên máy chủ",
                        format!("claude mcp add --transport http schat {url} --header \"Authorization: Bearer {tok}\""),
                    ));
                    rows.push(button("mcp-copy", "Sao chép lệnh", ""));
                }
                self.set_page("MCP cho AI", "", rows);
            }
            Page::AppLock => {
                let has = !self.settings.lock_pin.is_empty();
                let rows = vec![
                    text("", "Mã PIN lưu riêng trên máy này (dạng băm). Quên mã thì cài lại app."),
                    ExtRow { value: self.form("pin").into(), ..row("pin", "input", if has { "Mã PIN mới" } else { "Mã PIN (4–8 số)" }, "") },
                    primary("pin-save", if has { "Đổi mã PIN" } else { "Đặt mã PIN" }),
                    header("Tự khóa khi chạy nền quá"),
                    text("", format!("Hiện tại: {} phút", self.settings.lock_after_min)),
                    chips("lock-after", &["Ngay", "1 phút", "5 phút", "30 phút"]),
                ];
                self.set_page("Khóa ứng dụng", "", rows);
            }
            Page::Hidden => {
                let mut rows = Vec::new();
                if !self.ext.hidden_unlocked {
                    rows.push(text("", "Nhập mã PIN khóa ứng dụng để xem trò chuyện đã ẩn."));
                    rows.push(ExtRow { value: self.form("pin").into(), ..row("pin", "input", "Mã PIN", "") });
                    rows.push(primary("hidden-unlock", "Mở"));
                } else {
                    if self.ext.hidden.is_empty() {
                        rows.push(text("", "Không có trò chuyện nào bị ẩn. Ẩn một hội thoại ở Công cụ của hội thoại đó."));
                    }
                    for id in self.ext.hidden.clone() {
                        rows.push(item(&format!("hidden-open:{id}"), self.thread_name(&id), "", "Bỏ ẩn"));
                    }
                }
                self.set_page("Trò chuyện đã ẩn", "", rows);
            }
            Page::Telegram => {
                use crate::tg::Step;
                let mut rows = vec![text("Trạng thái", self.tg_status_text())];
                match self.tg.step.clone() {
                    Step::Off | Step::Config | Step::Error(_) => {
                        rows.push(text(
                            "",
                            "Telegram cần API ID và API hash của riêng bạn: mở https://my.telegram.org → đăng nhập bằng số Telegram → \"API development tools\" → tạo ứng dụng (tên tùy ý) → chép App api_id và App api_hash vào đây. Chỉ cần nhập một lần: server giữ lại, các máy khác tự lấy và chỉ phải đăng nhập tài khoản.",
                        ));
                        rows.push(ExtRow { value: self.form("api_id").into(), ..row("api_id", "input", "API ID", "VD: 1234567") });
                        rows.push(ExtRow { value: self.form("api_hash").into(), ..row("api_hash", "input", "API hash", "32 ký tự") });
                        rows.push(primary("tg-config", "Lưu và kết nối"));
                    }
                    Step::Connecting => rows.push(text("", "Đang kết nối tới Telegram…")),
                    Step::Phone => {
                        // On a computer the QR code is the easy way (scan it with the phone); on a
                        // phone it needs another device, so the phone number comes first there.
                        if !cfg!(target_os = "android") {
                            rows.push(primary("tg-qr", "Đăng nhập bằng mã QR"));
                            rows.push(header("Hoặc dùng số điện thoại"));
                        }
                        rows.push(ExtRow { value: self.form("phone").into(), ..row("phone", "input", "Số điện thoại Telegram", "+84912345678") });
                        rows.push(primary("tg-phone", "Gửi mã xác nhận"));
                        if cfg!(target_os = "android") {
                            rows.push(button("tg-qr", "Đăng nhập bằng mã QR", "Quét bằng Telegram trên máy khác"));
                        }
                        rows.push(button("tg-reset", "Đổi API ID / hash", ""));
                    }
                    Step::Qr => {
                        rows.push(text(
                            "",
                            "Trên điện thoại đã đăng nhập Telegram: Cài đặt → Thiết bị → Liên kết thiết bị máy tính (Link Desktop Device), rồi quét mã này. Mã tự đổi mỗi 30 giây.",
                        ));
                        match self.tg.qr.clone() {
                            Some(img) => rows.push(ExtRow { icon: img, ..row("tg-qr-img", "image", "", "") }),
                            None => rows.push(text("", "Đang tạo mã…")),
                        }
                        rows.push(button("tg-qr-cancel", "Dùng số điện thoại", ""));
                    }
                    Step::Code => {
                        rows.push(text("", "Telegram đã gửi mã vào ứng dụng Telegram trên máy khác của bạn (hoặc SMS)."));
                        rows.push(ExtRow { value: self.form("code").into(), ..row("code", "input", "Mã xác nhận", "12345") });
                        rows.push(primary("tg-code", "Đăng nhập"));
                    }
                    Step::Password(hint) => {
                        rows.push(ExtRow {
                            value: self.form("password").into(),
                            ..row("password", "input", if hint.is_empty() { "Mật khẩu 2 lớp".to_string() } else { format!("Mật khẩu 2 lớp (gợi ý: {hint})") }, "")
                        });
                        rows.push(primary("tg-password", "Xác nhận"));
                    }
                    Step::Ready => {
                        rows.push(toggle("f:telegram_in_all", "Hiện chat Telegram trong \"Tất cả\"", "Tắt: chỉ ở thư mục Telegram", self.feature_on("telegram_in_all")));
                        rows.push(button("tg-reload", "Tải lại danh sách chat", format!("{} chat", self.tg.threads.len())));
                        // Telegram's own notifications (apart from Zalo's).
                        let n = self.settings.tg.clone();
                        rows.push(header("Thông báo Telegram"));
                        rows.push(toggle("tgn:notify", "Báo tin nhắn Telegram", "Riêng máy này, tách khỏi thông báo Zalo", n.notify));
                        if n.notify {
                            rows.push(toggle("tgn:preview", "Hiện nội dung tin", "Tắt: chỉ báo \"Tin nhắn mới\"", n.preview));
                            rows.push(toggle("tgn:sound", "Âm thanh", "", n.sound));
                            rows.push(text("Tin trong nhóm", ["Mọi tin nhắn", "Chỉ khi nhắc tên / trả lời tôi", "Không báo"][n.groups.min(2) as usize]));
                            rows.push(ExtRow { action: "Không báo".into(), ..row("tgn-groups", "chips", "Mọi tin", "Khi nhắc tên tôi") });
                            rows.push(toggle("tgn:channels", "Báo bài mới của kênh", "Kênh Telegram (broadcast) bạn theo dõi", n.channels));
                            rows.push(text("", "Chat, nhóm hoặc chủ đề đã tắt tiếng trong Telegram không báo. \"Tạm tắt thông báo\" và \"Thông báo\" chung trong Cài đặt cũng áp dụng cho Telegram."));
                        }
                        rows.push(ExtRow { danger: true, ..button("tg-logout", "Đăng xuất Telegram khỏi máy này", "") });
                    }
                }
                self.set_page("Telegram", "Riêng máy này · không qua server", rows);
            }
            Page::PcNotify => {
                let p = self.settings.pc.clone();
                let sel = |r: ExtRow, i: u8| ExtRow { sel: i as i32, ..r };
                let mut rows = vec![
                    header("Kiểu hiển thị"),
                    sel(chips("pcn-style", &["Toast Windows", "Popup Schat", "Chữ chạy"]), p.style),
                    text(
                        "",
                        match p.style {
                            0 => "Thông báo của Windows: có avatar, gộp theo Zalo / Telegram trong trung tâm thông báo, trả lời ngay, nút Đã đọc và Tắt 1 giờ. Theo chế độ Không làm phiền của Windows.",
                            1 => "Thẻ của Schat ở góc màn hình, mỗi hội thoại một thẻ (tin mới cùng hội thoại gộp vào thẻ), trả lời ngay trong thẻ. Tự ẩn sau vài giây; để chuột lên thẻ thì giữ lại. Không phụ thuộc cài đặt thông báo của Windows.",
                            _ => "Dải chữ chạy ngang qua màn hình như trên các app xem phim; bấm vào tin để mở chat, để chuột lên dải chữ thì dừng lại.",
                        },
                    ),
                ];
                match p.style {
                    1 => {
                        rows.push(header("Popup"));
                        rows.push(text("Vị trí", ""));
                        rows.push(sel(chips("pcn-corner", &["Dưới phải", "Trên phải", "Dưới trái", "Trên trái"]), p.corner));
                        rows.push(text("Thời gian hiển thị", ""));
                        let secs_i = match p.secs {
                            0 => 3,
                            s if s <= 5 => 0,
                            s if s <= 8 => 1,
                            _ => 2,
                        };
                        rows.push(sel(chips("pcn-secs", &["5 giây", "8 giây", "15 giây", "Đến khi đóng"]), secs_i));
                    }
                    2 => {
                        rows.push(header("Chữ chạy"));
                        rows.push(text("Tốc độ", ""));
                        rows.push(sel(chips("pcn-speed", &["Chậm", "Vừa", "Nhanh", "Rất nhanh"]), p.speed));
                        rows.push(toggle("pcn:ticker_bottom", "Chạy ở cạnh dưới màn hình", "Tắt: chạy ở cạnh trên", p.ticker_bottom));
                    }
                    _ => {}
                }
                rows.push(header("Nội dung"));
                rows.push(toggle("pcn:group", "Gộp tin cùng hội thoại", "Một thông báo cho mỗi hội thoại: 3 tin mới nhất và số tin chưa xem", p.group));
                rows.push(text("", "Zalo màu xanh dương, Telegram màu xanh trời, nhắc việc của Schat màu tím; mỗi thông báo có nhãn nguồn."));
                rows.push(header("Âm thanh"));
                let names: Vec<&str> = crate::notice::SOUNDS.iter().take(4).map(|s| s.0).collect();
                rows.push(text("Tin Zalo", ""));
                rows.push(sel(chips("pcn-sound-zalo", &names), p.sound_zalo));
                rows.push(text("Tin Telegram", ""));
                rows.push(sel(chips("pcn-sound-tg", &names), p.sound_tg));
                rows.push(text("", "Bật/tắt âm thanh chung ở Cài đặt → Âm thanh (Telegram: trang Telegram)."));
                rows.push(button("pcn-test", "Gửi thông báo thử", ""));
                self.set_page("Thông báo trên máy tính", "Riêng máy này", rows);
            }
            Page::PcImport => {
                let mut rows = vec![text(
                    "",
                    "Đọc dữ liệu Zalo PC trên máy này (thư mục ZaloData), tải lên server và gộp vào lịch sử. Nên thoát Zalo PC trước. Tin đã có trên server được giữ nguyên, không trùng.",
                )];
                match zalo_pc_files() {
                    Some((root, files)) => {
                        let size: u64 = files.iter().filter_map(|(p, _)| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
                        rows.push(text("Tìm thấy", format!("{} · {} tệp · {:.1} MB", root.display(), files.len(), size as f64 / 1e6)));
                        rows.push(primary("pc-run", "Nhập lịch sử"));
                    }
                    None => rows.push(text("", "Không tìm thấy dữ liệu Zalo PC (ZaloData/Database/_production) trên máy này.")),
                }
                if let Some(r) = d["result"].as_str() {
                    rows.push(text("Kết quả", r));
                }
                self.set_page("Nhập lịch sử từ Zalo PC", "", rows);
            }
            Page::Text { title, text: body } => {
                let rows = vec![text("", body.clone()), button("text-copy", "Sao chép", "")];
                self.set_page(&title, "", rows);
            }
        }
    }

    // -- actions ------------------------------------------------------------------------------

    fn ext_toggle(&mut self, id: &str, v: bool) {
        if let Some(key) = id.strip_prefix("pcn:") {
            match key {
                "group" => self.settings.pc.group = v,
                "ticker_bottom" => self.settings.pc.ticker_bottom = v,
                _ => return,
            }
            util::save_settings(&self.settings);
            self.render_page();
            return;
        }
        if let Some(key) = id.strip_prefix("tgn:") {
            let n = &mut self.settings.tg;
            match key {
                "notify" => n.notify = v,
                "preview" => n.preview = v,
                "sound" => n.sound = v,
                "channels" => n.channels = v,
                _ => return,
            }
            util::save_settings(&self.settings);
            self.render_page();
            return;
        }
        if let Some(key) = id.strip_prefix("f:") {
            let local = FEATURES.iter().any(|f| f.0 == key && f.4) || key == "telegram_in_all";
            if local {
                if key == "applock" && v && self.settings.lock_pin.is_empty() {
                    self.toast("Đặt mã PIN trước".into());
                    self.open_ext(Page::AppLock);
                    return;
                }
                self.settings.local_features.insert(key.to_string(), v);
                util::save_settings(&self.settings);
                if key == "telegram" {
                    if v {
                        self.tg_start();
                        self.open_ext(Page::Telegram);
                        return;
                    }
                    self.ui.set_tg_tab(false);
                    if self.ui.get_folder() == 6 {
                        self.ui.set_folder(0);
                    }
                }
                self.rebuild_threads();
                self.render_page();
                return;
            }
            self.ext.flags.insert(key.to_string(), v);
            self.render_page();
            self.ext_call("features.set", json!({ "key": key, "on": v }), |a, res| match res {
                Ok(v) => a.apply_flags(&v),
                Err(e) => {
                    a.toast(e);
                    a.load_page();
                }
            });
            return;
        }
        self.ext.form.insert(id.to_string(), if v { "1" } else { "0" }.into());
        if id == "script-enabled" {
            self.ext.form.insert("enabled".into(), if v { "1" } else { "0" }.into());
        }
        if id == "include-direct" {
            self.ext.data["include_direct"] = json!(v);
        }
        self.render_page();
    }

    fn ext_click(&mut self, id: &str) {
        let page = self.ext.page.clone();
        let cur_thread = match &page {
            Some(Page::Tools(t) | Page::Schedule(t) | Page::Script(t) | Page::Note(t) | Page::AiAsk(t) | Page::Stats(t)) => t.clone(),
            Some(Page::Reminders(t)) => t.clone(),
            _ => self.current.clone().unwrap_or_default(),
        };
        let (id, sub) = id.split_once('#').map(|(a, b)| (a, Some(b))).unwrap_or((id, None));
        match (id, sub) {
            ("", Some("close")) => self.ext_back(),
            ("", Some("pcnotify")) => {
                self.ext.back.clear();
                self.ext.page = None;
                self.open_ext(Page::PcNotify);
            }
            ("pcn-style" | "pcn-corner" | "pcn-secs" | "pcn-speed" | "pcn-sound-zalo" | "pcn-sound-tg", Some(i)) => {
                let i: u8 = i.parse().unwrap_or(0);
                let p = &mut self.settings.pc;
                match id {
                    "pcn-style" => p.style = i.min(2),
                    "pcn-corner" => p.corner = i.min(3),
                    "pcn-secs" => p.secs = [5, 8, 15, 0][i.min(3) as usize],
                    "pcn-speed" => p.speed = i.min(3),
                    "pcn-sound-zalo" => p.sound_zalo = i.min(3),
                    _ => p.sound_tg = i.min(3),
                }
                util::save_settings(&self.settings);
                #[cfg(windows)]
                {
                    if id.starts_with("pcn-sound") {
                        crate::popup::play_sound(crate::notice::SOUNDS[i.min(3) as usize].1);
                    } else {
                        self.notice_style_changed();
                    }
                }
                self.show_settings();
                self.render_page();
            }
            ("pcn-test", _) => self.notice_test(),
            ("", Some("features")) => {
                self.ext.back.clear();
                self.ext.page = None;
                self.open_ext(Page::Features);
            }
            ("p:reminders", _) => self.open_ext(Page::Reminders(if matches!(page, Some(Page::Tools(_))) { cur_thread } else { String::new() })),
            ("p:saved", _) => self.open_ext(Page::Saved),
            ("p:watch", _) => self.open_ext(Page::Watch),
            ("p:autoreply", _) => self.open_ext(Page::AutoReply),
            ("p:mcp", _) => self.open_ext(Page::Mcp),
            ("p:applock", _) => self.open_ext(Page::AppLock),
            ("p:hidden", _) => self.open_ext(Page::Hidden),
            ("p:telegram", _) => self.open_ext(Page::Telegram),
            ("p:pcimport", _) => self.open_ext(Page::PcImport),
            ("pc-run", _) => self.pc_import(),
            ("tgn-groups", Some(i)) => {
                self.settings.tg.groups = i.parse().unwrap_or(1).min(2);
                util::save_settings(&self.settings);
                self.render_page();
            }
            ("tg-reset", _) => {
                self.tg.step = crate::tg::Step::Config;
                self.render_page();
            }
            (x, _) if x.starts_with("tg-") => {
                let form = self.ext.form.clone();
                self.tg_action(x, &form);
            }
            ("phone" | "code" | "password" | "api_hash", _) if self.ext.page == Some(Page::Telegram) => {
                let id = match self.tg.step {
                    crate::tg::Step::Phone => "tg-phone",
                    crate::tg::Step::Code => "tg-code",
                    crate::tg::Step::Password(_) => "tg-password",
                    _ => "tg-config",
                };
                let form = self.ext.form.clone();
                self.tg_action(id, &form);
            }
            ("p:schedule", _) => self.open_ext(Page::Schedule(cur_thread)),
            ("p:script", _) => self.open_ext(Page::Script(cur_thread)),
            ("p:note", _) => self.open_ext(Page::Note(cur_thread)),
            ("p:stats", _) => self.open_ext(Page::Stats(cur_thread)),
            ("p:ai-ask", _) => self.open_ext(Page::AiAsk(cur_thread)),
            ("when-chip", Some(i)) => {
                let at = when_from_chip(i.parse().unwrap_or(0));
                self.ext.form.insert("when".into(), util::when_label(at));
                self.render_page();
            }
            ("schedule-add" | "reminder-add", _) => {
                let text = self.form("text").trim().to_string();
                let Some(due) = util::parse_when(&self.form("when")) else {
                    self.toast("Chưa hiểu thời điểm. Ví dụ: 20:30 hoặc 08:00 25/12".into());
                    return;
                };
                if text.is_empty() {
                    self.toast("Nhập nội dung trước".into());
                    return;
                }
                let (name, args) = if id == "schedule-add" {
                    ("schedule.add", json!({ "thread": cur_thread, "text": text, "due_ms": due }))
                } else {
                    ("reminder.add", json!({ "thread": cur_thread, "text": text, "due_ms": due }))
                };
                let label = util::when_label(due);
                self.ext_call(name, args, move |a, res| match res {
                    Ok(v) => {
                        a.ext.form.clear();
                        a.ext.data = v;
                        a.render_page();
                        a.toast(format!("Đã hẹn lúc {label}"));
                    }
                    Err(e) => a.toast(e),
                });
            }
            (x, _) if x.starts_with("schedule-cancel:") || x.starts_with("reminder-cancel:") => {
                let (kind, rid) = x.split_once(':').unwrap_or_default();
                let name = if kind == "schedule-cancel" { "schedule.cancel" } else { "reminder.cancel" };
                self.ext_call(name, json!({ "id": rid }), |a, res| match res {
                    Ok(v) => {
                        a.ext.data = v;
                        a.render_page();
                    }
                    Err(e) => a.toast(e),
                });
            }
            (x, sub) if x.starts_with("saved-open:") => {
                let rest = &x["saved-open:".len()..];
                let (thread, mid) = rest.split_once(':').unwrap_or_default();
                if sub == Some("action") {
                    self.ext_call("saved.remove", json!({ "msg_id": mid }), |a, res| match res {
                        Ok(v) => {
                            a.ext.data = v;
                            a.render_page();
                        }
                        Err(e) => a.toast(e),
                    });
                } else if self.thread(thread).is_some() {
                    let (thread, mid) = (thread.to_string(), mid.to_string());
                    self.ext.page = None;
                    self.ext.back.clear();
                    self.ui.set_panel("".into());
                    self.open_search_hit(mid, thread);
                }
            }
            ("history", _) => {
                self.toast("Đang tải tin cũ từ cloud Zalo…".into());
                self.ext_call("history.cloud", json!({ "thread": cur_thread, "pages": 10 }), move |a, res| match res {
                    Ok(v) => {
                        let n = v["added"].as_u64().unwrap_or(0);
                        a.toast(if n == 0 { "Không còn tin cũ hơn trên cloud".into() } else { format!("Đã tải {n} tin cũ") });
                        if n > 0 && a.current.as_deref() == Some(cur_thread.as_str()) {
                            a.reload_history();
                        }
                    }
                    Err(e) => a.toast(e),
                });
            }
            ("ai-summary", _) => {
                self.ui.set_ext_busy(true);
                self.toast("AI đang đọc hội thoại…".into());
                let name = self.thread_name(&cur_thread);
                self.ext_call("ai.summary", json!({ "thread": cur_thread }), move |a, res| {
                    a.ui.set_ext_busy(false);
                    match res {
                        Ok(v) => a.open_ext(Page::Text { title: format!("Tóm tắt · {name}"), text: v["text"].as_str().unwrap_or("").into() }),
                        Err(e) => a.toast(e),
                    }
                });
            }
            ("ai-ask", _) => {
                let q = self.form("q");
                if q.trim().is_empty() {
                    return;
                }
                self.ui.set_ext_busy(true);
                self.ext_call("ai.ask", json!({ "thread": cur_thread, "question": q }), |a, res| {
                    a.ui.set_ext_busy(false);
                    match res {
                        Ok(v) => {
                            a.ext.data["text"] = v["text"].clone();
                            a.render_page();
                        }
                        Err(e) => a.toast(e),
                    }
                });
            }
            ("q", _) => self.ext_click("ai-ask"),
            ("friend-send" | "friend-accept" | "friend-reject" | "friend-undo", _) => {
                let name = format!("friends.{}", &id["friend-".len()..]);
                self.ext_call(&name, json!({ "uid": cur_thread }), |a, res| match res {
                    Ok(v) => {
                        a.ext.data["friend"] = v["status"].clone();
                        a.render_page();
                        a.toast("Đã cập nhật".into());
                    }
                    Err(e) => a.toast(e),
                });
            }
            ("vanish", Some(i)) => {
                let secs = [0, 3600, 86_400, 604_800][i.parse::<usize>().unwrap_or(0).min(3)];
                self.ext_call("vanish.set", json!({ "thread": cur_thread, "seconds": secs }), |a, res| match res {
                    Ok(v) => {
                        a.ext.data["vanish"] = v["seconds"].clone();
                        a.render_page();
                    }
                    Err(e) => a.toast(e),
                });
            }
            ("hide", _) => {
                let hide = !self.ext.hidden.contains(&cur_thread);
                if hide && self.settings.lock_pin.is_empty() {
                    self.toast("Đặt mã PIN khóa ứng dụng trước để mở lại được trò chuyện ẩn".into());
                    self.open_ext(Page::AppLock);
                    return;
                }
                self.ext_call("hidden.set", json!({ "thread": cur_thread, "hide": hide }), move |a, res| match res {
                    Ok(v) => {
                        a.ext.hidden = strings(&v["threads"]);
                        a.rebuild_threads();
                        a.render_page();
                        a.toast(if hide { "Đã ẩn trò chuyện".into() } else { "Đã bỏ ẩn".into() });
                    }
                    Err(e) => a.toast(e),
                });
            }
            ("hidden-unlock", _) | ("pin", _) if matches!(page, Some(Page::Hidden)) => {
                if self.check_pin(&self.form("pin")) {
                    self.ext.hidden_unlocked = true;
                    self.ext.form.remove("pin");
                    self.rebuild_threads();
                    self.render_page();
                } else {
                    self.toast("Sai mã PIN".into());
                }
            }
            (x, sub) if x.starts_with("hidden-open:") => {
                let t = x["hidden-open:".len()..].to_string();
                if sub == Some("action") {
                    self.ext_fire("hidden.set", json!({ "thread": t, "hide": false }), "Đã bỏ ẩn");
                } else {
                    self.ext.page = None;
                    self.ext.back.clear();
                    self.ui.set_panel("".into());
                    self.open_thread(t);
                }
            }
            ("autoreply-here", _) => {
                self.open_ext(Page::AutoReply);
                self.ext.form.insert("rule-thread".into(), cur_thread);
                self.render_page();
            }
            ("rule-add", _) => {
                let reply = self.form("rule-reply");
                let ai = self.form("rule-ai") == "1";
                if reply.trim().is_empty() && !ai {
                    self.toast("Nhập nội dung trả lời".into());
                    return;
                }
                let mut rules = self.ext.data["rules"].as_array().cloned().unwrap_or_default();
                rules.push(json!({ "thread": self.form("rule-thread"), "keyword": self.form("rule-keyword"), "reply": reply, "ai": ai }));
                self.save_rules(rules);
            }
            (x, Some("action")) if x.starts_with("rule-del:") => {
                let i: usize = x["rule-del:".len()..].parse().unwrap_or(usize::MAX);
                let mut rules = self.ext.data["rules"].as_array().cloned().unwrap_or_default();
                if i < rules.len() {
                    rules.remove(i);
                }
                self.save_rules(rules);
            }
            ("watch-save", _) => {
                let kw: Vec<String> = self.form("keywords").split([',', '\n']).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                let inc = self.ext.data["include_direct"].as_bool().unwrap_or(false);
                self.ext_fire("watch.set", json!({ "keywords": kw, "include_direct": inc }), "Đã lưu từ khóa");
            }
            ("script-save", _) => {
                let enabled = self.ext.form.get("enabled").map(|v| v == "1").unwrap_or(self.ext.data["script"]["enabled"].as_bool().unwrap_or(false));
                self.ext_fire("scripts.set", json!({ "thread": cur_thread, "code": self.form("code"), "enabled": enabled }), "Đã lưu script");
            }
            ("script-test" | "test", _) => {
                self.ext_call("scripts.test", json!({ "code": self.form("code"), "text": self.form("test") }), |a, res| match res {
                    Ok(v) => {
                        let r = match v["error"].as_str() {
                            Some(e) => format!("Lỗi: {e}"),
                            None => {
                                let replies = strings(&v["replies"]);
                                if replies.is_empty() { "(không trả lời)".to_string() } else { replies.join("\n") }
                            }
                        };
                        a.ext.data["test_result"] = json!(r);
                        a.render_page();
                    }
                    Err(e) => a.toast(e),
                });
            }
            ("note-save", _) => self.ext_fire("note.set", json!({ "thread": cur_thread, "text": self.form("note") }), "Đã lưu ghi chú"),
            ("mcp-copy", _) => {
                let tok = self.ext.data["token"].as_str().unwrap_or("").to_string();
                let url = self.ext.data["url"].as_str().unwrap_or("").to_string();
                self.ui.invoke_copy_text(format!("claude mcp add --transport http schat {url} --header \"Authorization: Bearer {tok}\"").into());
                self.toast("Đã sao chép".into());
            }
            ("text-copy", _) => {
                if let Some(Page::Text { text, .. }) = &self.ext.page {
                    self.ui.invoke_copy_text(text.clone().into());
                    self.toast("Đã sao chép".into());
                }
            }
            ("pin-save", _) | ("pin", _) => {
                let pin = self.form("pin");
                if pin.len() < 4 || pin.len() > 8 || !pin.chars().all(|c| c.is_ascii_digit()) {
                    self.toast("Mã PIN gồm 4–8 chữ số".into());
                    return;
                }
                self.settings.lock_pin = hash_pin(&pin);
                self.settings.local_features.insert("applock".into(), true);
                util::save_settings(&self.settings);
                self.ext.form.remove("pin");
                self.toast("Đã đặt mã PIN".into());
                self.ext_back();
            }
            ("lock-after", Some(i)) => {
                self.settings.lock_after_min = [0, 1, 5, 30][i.parse::<usize>().unwrap_or(2).min(3)];
                util::save_settings(&self.settings);
                self.render_page();
            }
            (x, _) if x.starts_with("p:") => {}
            _ => {}
        }
    }

    fn save_rules(&mut self, rules: Vec<Value>) {
        self.ext_call("autoreply.set", json!({ "rules": rules }), |a, res| match res {
            Ok(v) => {
                a.ext.form.retain(|k, _| k == "rule-thread");
                a.ext.data = v;
                a.render_page();
            }
            Err(e) => a.toast(e),
        });
    }

    /// App lock: lock at start-up, and when the window comes back after being in the
    /// background longer than the chosen time. Runs every 2 s.
    pub(crate) fn lock_tick(&mut self) {
        if !self.feature_on("applock") || self.settings.lock_pin.is_empty() || self.ui.get_locked() {
            self.hidden_since = None;
            return;
        }
        if self.window_focused() {
            if let Some(t) = self.hidden_since.take() {
                if t.elapsed().as_secs() >= u64::from(self.settings.lock_after_min) * 60 {
                    self.lock_now();
                }
            }
        } else if self.hidden_since.is_none() {
            self.hidden_since = Some(std::time::Instant::now());
        }
    }

    pub(crate) fn lock_now(&mut self) {
        if self.feature_on("applock") && !self.settings.lock_pin.is_empty() {
            self.ext.hidden_unlocked = false;
            self.ui.set_locked(true);
            self.rebuild_threads();
        }
    }

    pub(crate) fn check_pin(&self, pin: &str) -> bool {
        !self.settings.lock_pin.is_empty() && hash_pin(pin) == self.settings.lock_pin
    }

    /// Hidden chats are left out of the lists until the PIN is given.
    pub(crate) fn thread_hidden(&self, id: &str) -> bool {
        self.feature_on("hidden") && !self.ext.hidden_unlocked && self.ext.hidden.iter().any(|h| h == id)
    }

    // -- chat integrations --------------------------------------------------------------------

    /// Message menu → "Lưu tin".
    pub(crate) fn save_message(&mut self, msg_id: &str) {
        let Some(thread) = self.current.clone() else { return };
        self.ext_fire("saved.add", json!({ "thread": thread, "msg_id": msg_id }), "Đã lưu tin (Cài đặt → Tính năng mở rộng → Tin đã lưu)");
    }

    /// Message menu → "Dịch".
    pub(crate) fn translate_message(&mut self, msg_id: &str) {
        let Some(m) = self.messages.iter().find(|m| m.id == msg_id) else { return };
        let text = util::preview_plain(m);
        self.toast("Đang dịch…".into());
        self.ext_call("translate", json!({ "text": text }), |a, res| match res {
            Ok(v) => a.open_ext(Page::Text { title: "Bản dịch".into(), text: v["text"].as_str().unwrap_or("").into() }),
            Err(e) => a.toast(e),
        });
    }

    /// Message menu → "Xem nội dung" (document attachments).
    pub(crate) fn preview_document(&mut self, msg_id: &str) {
        let Some(m) = self.messages.iter().find(|m| m.id == msg_id) else { return };
        let name = match &m.body {
            zl_client_core::zl_proto::MessageBody::Media { items, .. } => items.first().and_then(|i| i.file_name.clone()).unwrap_or_default(),
            _ => String::new(),
        };
        self.toast("Đang đọc tài liệu…".into());
        let title = name.clone();
        self.ext_call("doc.preview", json!({ "msg_id": msg_id, "file_name": name }), move |a, res| match res {
            Ok(v) => {
                let mut text = v["text"].as_str().unwrap_or("").to_string();
                if text.trim().is_empty() {
                    text = "(Tài liệu không có chữ đọc được)".into();
                }
                if v["truncated"].as_bool().unwrap_or(false) {
                    text.push_str("\n\n… (còn nữa, tải tệp về để xem hết)");
                }
                a.open_ext(Page::Text { title, text });
            }
            Err(e) => a.toast(e),
        });
    }

    /// Message menu → "Sửa": put the text in the composer in edit mode.
    pub(crate) fn start_edit(&mut self, msg_id: &str) {
        let Some(m) = self.messages.iter().find(|m| m.id == msg_id).cloned() else { return };
        let zl_client_core::zl_proto::MessageBody::Text { text, .. } = &m.body else { return };
        self.ext.editing = Some(m.id.clone());
        self.ui.set_reply_name("Sửa tin nhắn".into());
        self.ui.set_reply_text(text.replace('\n', " ").into());
        self.ui.set_replying(true);
        self.ui.set_editing(true);
        self.ui.set_draft(text.clone().into());
        self.ui.invoke_refocus();
    }

    pub(crate) fn cancel_edit(&mut self) {
        if self.ext.editing.take().is_some() {
            self.ui.set_editing(false);
            self.ui.set_draft("".into());
        }
    }

    /// Send pressed while editing → true when handled.
    pub(crate) fn send_edit(&mut self, text: &str) -> bool {
        let Some(id) = self.ext.editing.take() else { return false };
        let Some(thread) = self.current.clone() else { return true };
        self.ui.set_editing(false);
        self.ui.set_replying(false);
        self.ui.set_draft("".into());
        self.ext_fire("edit.send", json!({ "thread": thread, "msg_id": id, "text": text }), "Đã sửa tin");
        true
    }

    /// Whether a message can be edited now (own text, within 15 minutes).
    pub(crate) fn can_edit(&self, m: &Message) -> bool {
        self.feature_on("edit")
            && m.outgoing
            && !m.recalled
            && m.reply_to.is_none()
            && matches!(m.body, zl_client_core::zl_proto::MessageBody::Text { .. })
            && util::now_ms() - m.ts_ms < 15 * 60_000
    }

    /// Presence of the open 1-1 chat (shown under its name).
    pub(crate) fn load_presence(&mut self, thread: &str) {
        self.ext.presence = None;
        if !self.feature_on("presence") || self.thread(thread).is_none_or(|t| t.is_group) {
            return;
        }
        let t = thread.to_string();
        self.ext_call("presence.get", json!({ "uid": t }), move |a, res| {
            if let Ok(v) = res {
                let label = v["label"].as_str().unwrap_or("").to_string();
                if !label.is_empty() {
                    a.ext.presence = Some((t, label));
                    a.refresh_header();
                }
            }
        });
    }

    pub(crate) fn presence_label(&self, thread: &str) -> Option<String> {
        self.ext.presence.as_ref().filter(|(t, _)| t == thread).map(|(_, l)| l.clone())
    }

    /// Sticker suggestions for what is being typed (exact keyword match of the whole draft).
    pub(crate) fn suggest_stickers(&mut self, draft: &str) {
        if !self.feature_on("stickersuggest") || self.ext.sticker_words.is_empty() {
            return;
        }
        let w = util::fold(draft.trim());
        if w.chars().count() < 2 || w.chars().count() > 20 || !self.ext.sticker_words.iter().any(|k| *k == w) {
            self.ui.set_sticker_suggest(false);
            return;
        }
        self.ui.set_sticker_suggest(true);
        self.load_stickers(0, Some(draft.trim().to_string()));
    }

    // -- drafts -------------------------------------------------------------------------------

    /// The composer changed: send the draft to the server after a pause.
    pub(crate) fn draft_changed(&mut self) {
        if !self.feature_on("drafts") || self.ext.editing.is_some() {
            return;
        }
        let t = slint::Timer::default();
        t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(1500), || {
            with_app(|a| a.push_draft());
        });
        self.ext.draft_timer = Some(t);
    }

    pub(crate) fn push_draft(&mut self) {
        self.ext.draft_timer = None;
        let Some(thread) = self.current.clone() else { return };
        let text = self.ui.get_draft().to_string();
        self.push_draft_of(thread, text);
    }

    pub(crate) fn push_draft_of(&mut self, thread: String, text: String) {
        if self.ext.draft_sent.get(&thread) == Some(&text) {
            return;
        }
        self.ext.draft_sent.insert(thread.clone(), text.clone());
        self.ext_fire("drafts.set", json!({ "thread": thread, "text": text, "device": device_tag() }), "");
    }

    /// A chat was opened: take the draft from the server when the composer is empty.
    pub(crate) fn load_draft(&mut self, thread: &str) {
        if !self.feature_on("drafts") {
            return;
        }
        let t = thread.to_string();
        self.ext_call("drafts.get", json!({ "thread": t }), move |a, res| {
            if let Ok(v) = res {
                let text = v["text"].as_str().unwrap_or("").to_string();
                if a.current.as_deref() == Some(t.as_str()) && a.ui.get_draft().is_empty() && !text.is_empty() {
                    a.ext.draft_sent.insert(t, text.clone());
                    a.ui.set_draft(text.into());
                }
            }
        });
    }

    fn on_remote_draft(&mut self, v: &Value) {
        if v["device"].as_str() == Some(device_tag().as_str()) {
            return;
        }
        let thread = v["thread"].as_str().unwrap_or("").to_string();
        let text = v["text"].as_str().unwrap_or("").to_string();
        self.ext.draft_sent.insert(thread.clone(), text.clone());
        if self.current.as_deref() == Some(thread.as_str()) && self.ui.get_draft().is_empty() {
            self.ui.set_draft(text.into());
        }
    }

    // -- link previews ------------------------------------------------------------------------

    /// The preview of the first link in a text message (fetched once per URL).
    pub(crate) fn link_preview_for(&mut self, text: &str) -> Option<(String, String, String, String)> {
        if !self.feature_on("linkpreview") {
            return None;
        }
        let url = first_url(text)?;
        if let Some((t, d, i)) = self.ext.links.get(&url) {
            return (!t.is_empty()).then(|| (url.clone(), t.clone(), d.clone(), i.clone()));
        }
        if self.ext.links_loading.insert(url.clone()) {
            let u = url.clone();
            self.ext_call("link.preview", json!({ "url": u }), move |a, res| {
                let v = res.unwrap_or(Value::Null);
                let e = (
                    v["title"].as_str().unwrap_or("").to_string(),
                    v["desc"].as_str().unwrap_or("").to_string(),
                    v["image"].as_str().unwrap_or("").to_string(),
                );
                let has = !e.0.is_empty();
                a.ext.links.insert(u, e);
                if has {
                    a.rebuild_messages();
                }
            });
        }
        None
    }
}

/// A server event that should become a system notification: (thread, title, body).
pub fn ext_notification(name: &str, json: &str) -> Option<(String, String, String)> {
    let v: Value = serde_json::from_str(json).ok()?;
    let thread = v["thread"].as_str().unwrap_or("").to_string();
    match name {
        "watch.hit" => Some((
            thread,
            format!("\"{}\" trong {}", v["keyword"].as_str().unwrap_or(""), v["thread_name"].as_str().unwrap_or("")),
            format!("{}: {}", v["sender"].as_str().unwrap_or(""), v["text"].as_str().unwrap_or("")),
        )),
        "reminder.due" => Some((thread, "⏰ Nhắc hẹn".into(), v["text"].as_str().unwrap_or("").into())),
        "saved.due" => {
            let note = v["note"].as_str().unwrap_or("");
            let msg: Option<Message> = serde_json::from_value(v["message"].clone()).ok();
            let body = msg.as_ref().map(util::preview_plain).unwrap_or_default();
            let title = if note.is_empty() { "⏰ Xem lại tin đã lưu".to_string() } else { format!("⏰ {note}") };
            Some((thread, title, body))
        }
        _ => None,
    }
}

/// Zalo PC's data folder on this machine and the files the import needs: (path, path relative
/// to the folder, with "/").
pub fn zalo_pc_files() -> Option<(std::path::PathBuf, Vec<(std::path::PathBuf, String)>)> {
    let mut roots = Vec::new();
    for var in ["APPDATA", "LOCALAPPDATA", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(var) {
            let b = std::path::PathBuf::from(v);
            roots.push(b.join("ZaloData"));
            roots.push(b.join("Zalo").join("ZaloData"));
        }
    }
    for root in roots {
        let prod = root.join("Database").join("_production");
        let Ok(accounts) = std::fs::read_dir(&prod) else { continue };
        let mut files = Vec::new();
        for acc in accounts.flatten() {
            let core = acc.path().join("Core");
            if core.join("Index.db").is_file() {
                files.push(core.join("Index.db"));
            }
            if let Ok(msgs) = std::fs::read_dir(core.join("Message")) {
                files.extend(msgs.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "db")));
            }
        }
        if files.is_empty() {
            continue;
        }
        if let Ok(ldb) = std::fs::read_dir(root.join("Partitions").join("zalo").join("Local Storage").join("leveldb")) {
            files.extend(ldb.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "ldb" || x == "log")));
        }
        let rel = files
            .into_iter()
            .filter_map(|p| {
                let r = p.strip_prefix(&root).ok()?.to_string_lossy().replace('\\', "/");
                Some((p, r))
            })
            .collect();
        return Some((root, rel));
    }
    None
}

impl App {
    fn pc_import(&mut self) {
        let (Some((_, files)), Some(c)) = (zalo_pc_files(), self.client.clone()) else { return };
        self.ui.set_ext_busy(true);
        self.rt.spawn(async move {
            let total = files.len();
            let mut list = Vec::new();
            for (i, (path, rel)) in files.into_iter().enumerate() {
                if i % 10 == 0 {
                    crate::on_ui(move |a| a.toast(format!("Đang tải lên dữ liệu Zalo PC {}/{}…", i + 1, total)));
                }
                // Copy first: Zalo PC may hold the file open.
                let tmp = zl_client_core::cache_dir().join("pcimport").join(rel.replace('/', "_"));
                let _ = std::fs::create_dir_all(tmp.parent().unwrap_or(std::path::Path::new(".")));
                let src = if std::fs::copy(&path, &tmp).is_ok() { tmp.clone() } else { path.clone() };
                match c.upload(&src).await {
                    Ok(id) => list.push(json!({ "upload_id": id, "path": rel })),
                    Err(e) => {
                        let name = rel.clone();
                        crate::on_ui(move |a| a.toast(format!("Bỏ qua {name}: {e}")));
                    }
                }
                let _ = std::fs::remove_file(&tmp);
            }
            crate::on_ui(move |a| {
                a.toast("Server đang giải mã và nhập…".into());
                a.ext_call("pcimport.run", json!({ "files": list }), |a, res| {
                    a.ui.set_ext_busy(false);
                    let msg = match res {
                        Ok(v) => format!("Đã nhập {} tin trong {} hội thoại", v["messages"].as_u64().unwrap_or(0), v["threads"].as_u64().unwrap_or(0)),
                        Err(e) => format!("Lỗi: {e}"),
                    };
                    a.toast(msg.clone());
                    if a.ext.page == Some(Page::PcImport) {
                        a.ext.data["result"] = json!(msg);
                        a.render_page();
                    }
                    a.refresh_threads();
                });
            });
        });
    }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn hash_pin(pin: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"schat-applock:");
    h.update(pin.trim().as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Identifies this device in draft events (so it ignores its own).
fn device_tag() -> String {
    static TAG: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TAG.get_or_init(|| uuid::Uuid::new_v4().simple().to_string()).clone()
}

pub fn first_url(text: &str) -> Option<String> {
    let start = text.find("https://").or_else(|| text.find("http://"))?;
    let url: String = text[start..].chars().take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '<' | '>' | ')' | ']')).collect();
    let url = url.trim_end_matches(['.', ',', '!', '?', ';', ':']).to_string();
    (url.len() > 10).then_some(url)
}

/// `:)` → 🙂 and friends, for the "emoticon" feature (whole tokens only).
pub fn emoticons_to_emoji(text: &str) -> String {
    const MAP: &[(&str, &str)] = &[
        (":)", "🙂"),
        (":-)", "🙂"),
        (":D", "😄"),
        (":-D", "😄"),
        (":(", "🙁"),
        (":-(", "🙁"),
        (";)", "😉"),
        (";-)", "😉"),
        (":P", "😛"),
        (":p", "😛"),
        (":O", "😮"),
        (":o", "😮"),
        (":'(", "😢"),
        ("<3", "❤️"),
        ("</3", "💔"),
        (":*", "😘"),
        ("XD", "😆"),
        ("xD", "😆"),
        (":v", "😆"),
        ("^^", "😊"),
        ("^_^", "😊"),
        ("-_-", "😑"),
        (":|", "😐"),
        ("B)", "😎"),
        ("o.O", "😳"),
        (":3", "😺"),
        ("(y)", "👍"),
    ];
    text.split(' ')
        .map(|tok| MAP.iter().find(|(k, _)| *k == tok).map(|(_, e)| *e).unwrap_or(tok))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn emoticons() {
        assert_eq!(super::emoticons_to_emoji("chào :) <3 a:)"), "chào 🙂 ❤️ a:)");
    }

    #[test]
    fn urls() {
        assert_eq!(super::first_url("xem https://example.com/a?b=1, nhé").as_deref(), Some("https://example.com/a?b=1"));
        assert_eq!(super::first_url("không có"), None);
    }
}
