//! The Telegram folder laid out like "Kênh" (ui/spaces.slint): a rail with "Tin nhắn" (1-1
//! chats and bots) and then every Telegram group and channel; on the right, the sections of the
//! chosen one. A forum group lists its topics (each opens as its own chat, "tg:<chat>/<topic>"),
//! a plain group or channel its single chat.

use slint::{ModelRc, VecModel};
use zl_client_core::zl_proto::ThreadSummary;

use crate::tg::{Kind, PREFIX};
use crate::{util, App, ChannelItem, TgSection, ThreadItem};

/// "📌 " before the subtitle of a pinned chat.
fn with_pin(s: String, pinned: bool) -> String {
    if pinned { format!("📌 {s}") } else { s }
}

/// The rail entry of the 1-1 chats.
pub const HOME: &str = "home";

impl App {
    pub(crate) fn tg_kind(&self, id: &str) -> Kind {
        self.tg.kinds.get(id).copied().unwrap_or(if id.trim_start_matches(PREFIX).starts_with('-') { Kind::Group } else { Kind::User })
    }

    fn tg_section(&self, key: &str, title: &str, items: Vec<ThreadItem>) -> TgSection {
        TgSection {
            key: key.into(),
            title: title.into(),
            open: !self.tg.collapsed.contains(key),
            items: ModelRc::new(VecModel::from(items)),
        }
    }

    /// Rail and sections, after any change of the Telegram chats (called by rebuild_threads).
    pub(crate) fn tg_rebuild_spaces(&mut self) {
        if !self.tg_on() || self.tg.threads.is_empty() {
            self.ui.set_tg_spaces(ModelRc::default());
            return;
        }
        if self.tg.space.is_empty() {
            self.tg.space = HOME.into();
        }
        let filter = util::fold(&self.ui.get_filter());
        let matches = |t: &ThreadSummary| filter.is_empty() || util::fold(&t.name).contains(&filter);
        let unread = |t: &ThreadSummary| if t.muted { 0 } else { t.unread as i32 };
        let is_dm = |k: Kind| matches!(k, Kind::User | Kind::Bot);

        let threads = self.tg.threads.clone();
        let dms: Vec<&ThreadSummary> = threads.iter().filter(|t| is_dm(self.tg_kind(&t.id))).collect();
        let mut spaces = vec![ChannelItem {
            id: HOME.into(),
            name: "Tin nhắn".into(),
            subtitle: format!("{} chat riêng", dms.len()).into(),
            initials: "✈".into(),
            color: slint::Color::from_rgb_u8(0x2a, 0xab, 0xee),
            unread: dms.iter().map(|t| unread(t)).sum(),
        }];
        for t in threads.iter().filter(|t| !is_dm(self.tg_kind(&t.id))) {
            let topic_hit = self.tg.topics.get(&t.id).is_some_and(|l| l.iter().any(matches));
            if !matches(t) && !topic_hit && t.id != self.tg.space {
                continue;
            }
            let kind = self.tg_kind(&t.id);
            spaces.push(ChannelItem {
                id: t.id.clone().into(),
                name: t.name.clone().into(),
                subtitle: with_pin(
                    match kind {
                        Kind::Forum => match self.tg.topics.get(&t.id) {
                            Some(l) => format!("Nhóm · {} chủ đề", l.len()),
                            None => "Nhóm có chủ đề".into(),
                        },
                        Kind::Channel => "Kênh".into(),
                        _ => "Nhóm".into(),
                    },
                    t.pinned,
                )
                .into(),
                initials: util::initials(&t.name).into(),
                color: util::tint(&t.id),
                unread: unread(t),
            });
        }
        if !spaces.iter().any(|s| s.id == self.tg.space.as_str()) {
            self.tg.space = HOME.into();
        }
        self.ui.set_tg_space(self.tg.space.clone().into());

        let space = self.tg.space.clone();
        let mut sections = Vec::new();
        let (name, sub);
        if space == HOME {
            name = "Tin nhắn".to_string();
            sub = format!("{} chat riêng", dms.len());
            let shown: Vec<(&ThreadSummary, Kind)> = dms.iter().copied().filter(|t| matches(t)).map(|t| (t, self.tg_kind(&t.id))).collect();
            let pinned: Vec<ThreadItem> = shown.iter().filter(|(t, _)| t.pinned).map(|(t, _)| self.thread_item(t)).collect();
            let people: Vec<ThreadItem> = shown.iter().filter(|(t, k)| !t.pinned && *k == Kind::User).map(|(t, _)| self.thread_item(t)).collect();
            let bots: Vec<ThreadItem> = shown.iter().filter(|(t, k)| !t.pinned && *k == Kind::Bot).map(|(t, _)| self.thread_item(t)).collect();
            if !pinned.is_empty() {
                sections.push(self.tg_section("pinned", "ĐÃ GHIM", pinned));
            }
            sections.push(self.tg_section("users", "CÁ NHÂN", people));
            if !bots.is_empty() {
                sections.push(self.tg_section("bots", "BOT", bots));
            }
        } else if let Some(t) = threads.iter().find(|t| t.id == space) {
            name = t.name.clone();
            let kind = self.tg_kind(&t.id);
            match kind {
                Kind::Forum => {
                    match self.tg.topics.get(&space).cloned() {
                        Some(list) => {
                            sub = format!("{} chủ đề", list.len());
                            let shown: Vec<&ThreadSummary> = list.iter().filter(|x| matches(x)).collect();
                            let pinned: Vec<ThreadItem> = shown.iter().filter(|x| x.pinned).map(|x| self.topic_item(x)).collect();
                            let rest: Vec<ThreadItem> = shown.iter().filter(|x| !x.pinned).map(|x| self.topic_item(x)).collect();
                            if !pinned.is_empty() {
                                sections.push(self.tg_section("topics-pinned", "CHỦ ĐỀ ĐÃ GHIM", pinned));
                            }
                            sections.push(self.tg_section("topics", "CHỦ ĐỀ", rest));
                        }
                        None => {
                            sub = "Đang tải chủ đề…".into();
                            self.tg_load_topics(space.clone());
                        }
                    }
                    // Every topic at once, as Telegram's "view as messages".
                    let mut all = self.thread_item(t);
                    all.name = "Mọi tin nhắn".into();
                    sections.push(self.tg_section("whole", "CẢ NHÓM", vec![all]));
                }
                Kind::Channel => {
                    sub = "Kênh Telegram".into();
                    let item = self.thread_item(t);
                    sections.push(self.tg_section("chat", "KÊNH", vec![item]));
                }
                _ => {
                    sub = "Nhóm Telegram".into();
                    let item = self.thread_item(t);
                    sections.push(self.tg_section("chat", "NHÓM", vec![item]));
                }
            }
        } else {
            name = String::new();
            sub = String::new();
        }
        self.ui.set_tg_space_name(name.into());
        self.ui.set_tg_space_sub(sub.into());
        self.ui.set_tg_spaces(ModelRc::new(VecModel::from(spaces)));
        self.ui.set_tg_sections(ModelRc::new(VecModel::from(sections)));
    }

    /// A topic row: "#" before its name, like a Discord channel.
    fn topic_item(&mut self, t: &ThreadSummary) -> ThreadItem {
        let mut item = self.thread_item(t);
        item.name = format!("# {}", t.name).into();
        item
    }

    /// The user picked a rail entry.
    pub(crate) fn tg_pick_space(&mut self, id: String) {
        self.tg.space = id.clone();
        if id != HOME {
            match self.tg_kind(&id) {
                // Fresh topics each time a forum is opened.
                Kind::Forum => self.tg_load_topics(id.clone()),
                // A plain group or channel has a single chat: open it straight away (desktop).
                _ if !self.ui.get_narrow() => {
                    self.tg_rebuild_spaces();
                    self.open_thread(id);
                    return;
                }
                _ => {}
            }
        }
        self.tg_rebuild_spaces();
    }

    pub(crate) fn tg_toggle_section(&mut self, key: &str) {
        if !self.tg.collapsed.remove(key) {
            self.tg.collapsed.insert(key.to_string());
        }
        self.tg_rebuild_spaces();
    }
}
