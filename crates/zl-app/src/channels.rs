//! Channels: user-made bundles of conversations (1-1 chats and groups), like Discord servers.
//! The server only stores the list (v4), so every device shows the same channels; the "Kênh"
//! folder shows one channel at a time, and Settings → Kênh creates and edits them.

use uuid::Uuid;
use zl_client_core::zl_proto::{Channel, Command, Contact, RespData};

use slint::{ModelRc, VecModel};

use crate::{util, App, ChannelItem, ChannelPick, ContactItem, DialogAction};

/// The channels folder (shown first in the folder bar).
pub(crate) const FOLDER_CHANNELS: i32 = 5;

impl App {
    pub(crate) fn load_channels(&self) {
        self.req(Command::ListChannelsFull, |a, res| {
            if let Ok(RespData::ChannelsFull(list)) = res {
                a.set_channels(list);
            }
        });
    }

    /// A new list from the server (answer or `ChannelsChanged`).
    pub(crate) fn set_channels(&mut self, list: Vec<Channel>) {
        self.channels = list;
        let sel = self.ui.get_channel().to_string();
        if !self.channels.iter().any(|c| c.id == sel) {
            self.ui.set_channel(self.channels.first().map(|c| c.id.clone()).unwrap_or_default().into());
        }
        // The edited channel was deleted on another device.
        if self.ui.get_panel() == "channel-edit" && self.edited_channel().is_none() {
            self.channel_edit = None;
            self.ui.set_panel("channels".into());
        }
        self.rebuild_threads();
    }

    /// The channel shown in the channels folder.
    pub(crate) fn shown_channel(&self) -> Option<&Channel> {
        let sel = self.ui.get_channel();
        self.channels.iter().find(|c| c.id == sel.as_str())
    }

    fn edited_channel(&self) -> Option<&Channel> {
        let id = self.channel_edit.as_deref()?;
        self.channels.iter().find(|c| c.id == id)
    }

    /// Unread, unmuted conversations among `threads`.
    fn unread_in(&self, threads: &[String]) -> usize {
        self.threads.iter().filter(|t| t.unread > 0 && !t.muted && threads.contains(&t.id)).count()
    }

    /// Unread count of the channels folder tab: conversations in any channel.
    pub(crate) fn channels_unread(&self) -> i32 {
        let all: Vec<String> = self.channels.iter().flat_map(|c| c.threads.iter().cloned()).collect();
        self.unread_in(&all) as i32
    }

    /// Chips and the channels page.
    pub(crate) fn rebuild_channel_items(&self) {
        let items: Vec<ChannelItem> = self
            .channels
            .iter()
            .map(|c| {
                let here: Vec<_> = c.threads.iter().filter_map(|id| self.thread(id)).collect();
                let groups = here.iter().filter(|t| t.is_group).count();
                let users = here.len() - groups;
                ChannelItem {
                    id: c.id.clone().into(),
                    name: c.name.clone().into(),
                    subtitle: match (users, groups) {
                        (0, 0) => "Chưa có hội thoại".to_string(),
                        (u, 0) => format!("{u} cá nhân"),
                        (0, g) => format!("{g} nhóm"),
                        (u, g) => format!("{u} cá nhân · {g} nhóm"),
                    }
                    .into(),
                    initials: util::initials(&c.name).into(),
                    color: util::tint(&c.id),
                    unread: self.unread_in(&c.threads) as i32,
                }
            })
            .collect();
        crate::sync_model(&self.channel_model, items);
        self.ui.set_channel_name(self.shown_channel().map(|c| c.name.clone()).unwrap_or_default().into());
    }

    // -- editing ----------------------------------------------------------------------------

    pub(crate) fn channel_action(&mut self, kind: &str, arg: String) {
        match kind {
            "channel-new" => {
                self.ui.set_dialog_input("".into());
                self.ui.set_dialog_placeholder("Ví dụ: Công việc, Gia đình".into());
                self.open_dialog(DialogAction::NewChannel, "prompt", "Tạo kênh mới", "", "Tạo", false);
            }
            "channel-edit" => self.open_channel_editor(arg),
            "channel-groups-first" => {
                let Some(id) = self.channel_edit.clone() else { return };
                let on = arg == "on";
                if let Some(c) = self.channels.iter_mut().find(|c| c.id == id) {
                    c.groups_first = on;
                }
                self.ui.set_channel_edit_groups_first(on);
                self.save_channels("");
                self.rebuild_threads();
            }
            "channel-pin" => {
                self.ui.set_sheet("".into());
                let Some(id) = self.shown_channel().map(|c| c.id.clone()) else { return };
                let mut pinned_now = false;
                if let Some(c) = self.channels.iter_mut().find(|c| c.id == id) {
                    if let Some(i) = c.pinned.iter().position(|t| *t == arg) {
                        c.pinned.remove(i);
                    } else {
                        c.pinned.push(arg);
                        pinned_now = true;
                    }
                }
                self.save_channels(if pinned_now { "Đã ghim trong kênh" } else { "Đã bỏ ghim trong kênh" });
                self.rebuild_threads();
            }
            // "Thêm vào kênh…": thread menu (arg = thread), contacts (arg = contact id), group member, info page.
            "channel-pick" => {
                let Some(c) = self.contact_by_id(&arg) else { return };
                self.channel_pick_open(c);
            }
            "member-channel" => {
                let name = self.member_name(&arg);
                let c = self.contact_by_id(&arg).unwrap_or(Contact { id: arg, name, avatar: None, is_group: false, members: 0 });
                self.channel_pick_open(c);
            }
            "info-channel" => {
                let Some(id) = self.current.clone() else { return };
                let Some(c) = self.contact_by_id(&id) else { return };
                self.channel_pick_open(c);
            }
            "channel-pick-toggle" => self.channel_pick_toggle(arg),
            "channel-pick-new" => {
                self.ui.set_dialog_input("".into());
                self.ui.set_dialog_placeholder("Ví dụ: Công việc, Gia đình".into());
                self.open_dialog(DialogAction::NewChannelPick, "prompt", "Tạo kênh mới", "", "Tạo", false);
            }
            "channel-rename" => {
                let Some(c) = self.edited_channel().cloned() else { return };
                self.ui.set_dialog_input(c.name.into());
                self.ui.set_dialog_placeholder("Tên kênh".into());
                self.open_dialog(DialogAction::RenameChannel(c.id), "prompt", "Đổi tên kênh", "", "Lưu", false);
            }
            "channel-delete" => {
                let Some(c) = self.edited_channel().cloned() else { return };
                self.confirm(
                    DialogAction::DeleteChannel(c.id),
                    &format!("Xóa kênh \"{}\"?", c.name),
                    "Chỉ xóa kênh; các hội thoại trong đó vẫn giữ nguyên.",
                    "Xóa",
                    true,
                );
            }
            _ => {}
        }
    }

    pub(crate) fn channel_dialog_ok(&mut self, action: DialogAction, input: String) {
        match action {
            DialogAction::NewChannel if !input.is_empty() => {
                let id = Uuid::new_v4().simple().to_string();
                self.channels.push(Channel { id: id.clone(), name: input, ..Default::default() });
                self.save_channels("");
                self.ui.set_channel(id.clone().into());
                self.rebuild_threads();
                self.open_channel_editor(id);
            }
            DialogAction::NewChannelPick if !input.is_empty() => {
                let Some(t) = self.channel_pick.clone() else { return };
                self.ensure_thread(&t);
                let id = Uuid::new_v4().simple().to_string();
                self.channels.push(Channel { id, name: input.clone(), threads: vec![t.id.clone()], ..Default::default() });
                self.save_channels("");
                self.toast(format!("Đã thêm {} vào kênh {input}", t.name));
                self.rebuild_channel_picks();
                self.rebuild_threads();
            }
            DialogAction::RenameChannel(id) if !input.is_empty() => {
                if let Some(c) = self.channels.iter_mut().find(|c| c.id == id) {
                    c.name = input.clone();
                }
                self.ui.set_channel_edit_name(input.into());
                self.save_channels("Đã đổi tên kênh");
                self.rebuild_threads();
            }
            DialogAction::DeleteChannel(id) => {
                self.channels.retain(|c| c.id != id);
                self.channel_edit = None;
                self.ui.set_panel("channels".into());
                self.save_channels("Đã xóa kênh");
                let list = std::mem::take(&mut self.channels);
                self.set_channels(list);
            }
            _ => {}
        }
    }

    // -- "Thêm vào kênh" sheet ----------------------------------------------------------------

    fn channel_pick_open(&mut self, target: Contact) {
        if crate::tg::is_tg(&target.id) {
            return;
        }
        self.ui.set_pick_name(target.name.clone().into());
        self.channel_pick = Some(target);
        self.rebuild_channel_picks();
        self.ui.set_sheet("channel-pick".into());
    }

    fn rebuild_channel_picks(&self) {
        let Some(t) = &self.channel_pick else { return };
        let items: Vec<ChannelPick> = self
            .channels
            .iter()
            .map(|c| ChannelPick {
                id: c.id.clone().into(),
                name: c.name.clone().into(),
                initials: util::initials(&c.name).into(),
                color: util::tint(&c.id),
                checked: c.threads.contains(&t.id),
            })
            .collect();
        self.ui.set_channel_picks(ModelRc::new(VecModel::from(items)));
    }

    /// A contact without a conversation yet gets one, so it shows up in the channel.
    fn ensure_thread(&self, c: &Contact) {
        if self.thread(&c.id).is_none() {
            self.fire(Command::OpenThread { id: c.id.clone(), is_group: c.is_group, name: c.name.clone() }, "");
        }
    }

    fn channel_pick_toggle(&mut self, channel: String) {
        let Some(t) = self.channel_pick.clone() else { return };
        let Some(c) = self.channels.iter_mut().find(|c| c.id == channel) else { return };
        let added = if let Some(i) = c.threads.iter().position(|x| *x == t.id) {
            c.threads.remove(i);
            c.pinned.retain(|p| *p != t.id);
            false
        } else {
            c.threads.push(t.id.clone());
            true
        };
        let name = c.name.clone();
        if added {
            self.ensure_thread(&t);
        }
        self.save_channels("");
        self.toast(if added { format!("Đã thêm {} vào kênh {name}", t.name) } else { format!("Đã bỏ {} khỏi kênh {name}", t.name) });
        self.rebuild_channel_picks();
        self.rebuild_threads();
    }

    fn open_channel_editor(&mut self, id: String) {
        let Some(c) = self.channels.iter().find(|c| c.id == id).cloned() else { return };
        self.channel_edit = Some(id);
        self.selected = c.threads.clone();
        self.found_user = None;
        self.ui.set_channel_edit_name(c.name.into());
        self.ui.set_channel_edit_groups_first(c.groups_first);
        self.ui.set_contact_filter("".into());
        self.ui.set_selected_count(self.selected.len() as i32);
        self.ui.set_sheet("".into());
        self.ui.set_panel("channel-edit".into());
        self.load_contacts();
        self.rebuild_contacts();
    }

    /// Editor rows: what is in the channel, the other conversations, then contacts without one.
    pub(crate) fn channel_edit_items(&mut self, q: &str, friends: &[Contact], groups: &[Contact]) -> Vec<ContactItem> {
        let matches = |c: &Contact| q.is_empty() || util::fold(&c.name).contains(q);
        let header = |t: &str| ContactItem { header: t.into(), ..Default::default() };
        let in_channel = self.edited_channel().map(|c| c.threads.clone()).unwrap_or_default();
        let known = |id: &str| -> Option<Contact> {
            self.thread(id)
                .map(|t| Contact { id: t.id.clone(), name: t.name.clone(), avatar: t.avatar_media.clone(), is_group: t.is_group, members: 0 })
                .or_else(|| friends.iter().chain(groups.iter()).find(|c| c.id == id).cloned())
        };
        let mut sections: Vec<(String, Vec<Contact>)> = Vec::new();
        let mine: Vec<Contact> = in_channel.iter().filter_map(|id| known(id)).filter(|c| matches(c)).collect();
        sections.push((format!("Trong kênh ({})", mine.len()), mine));
        let others: Vec<Contact> = self
            .threads
            .iter()
            .filter(|t| !in_channel.contains(&t.id))
            .map(|t| Contact { id: t.id.clone(), name: t.name.clone(), avatar: t.avatar_media.clone(), is_group: t.is_group, members: 0 })
            .filter(|c| matches(c))
            .collect();
        sections.push(("Hội thoại".into(), others));
        let rest: Vec<Contact> = groups
            .iter()
            .chain(friends.iter())
            .filter(|c| matches(c) && !in_channel.contains(&c.id) && self.thread(&c.id).is_none())
            .cloned()
            .collect();
        sections.push(("Danh bạ".into(), rest));
        let mut items = Vec::new();
        for (title, list) in sections {
            if list.is_empty() {
                continue;
            }
            items.push(header(&title));
            for c in &list {
                let sel = self.selected.contains(&c.id);
                let mut it = self.contact_item(c, sel);
                if it.subtitle.is_empty() {
                    it.subtitle = if c.is_group { "Nhóm" } else { "Cá nhân" }.into();
                }
                items.push(it);
            }
        }
        items
    }

    /// "Lưu kênh": the selection becomes the channel's conversations.
    pub(crate) fn save_channel_edit(&mut self) {
        let Some(id) = self.channel_edit.clone() else { return };
        let chosen = self.selected.clone();
        // Contacts without a conversation yet get one, so they show up in the channel.
        for uid in chosen.iter().filter(|u| self.thread(u).is_none()) {
            if let Some(c) = self.contact_by_id(uid) {
                self.fire(Command::OpenThread { id: c.id, is_group: c.is_group, name: c.name }, "");
            }
        }
        if let Some(c) = self.channels.iter_mut().find(|c| c.id == id) {
            // Keep the old order, append new picks.
            c.threads.retain(|t| chosen.contains(t));
            let kept = c.threads.clone();
            c.pinned.retain(|t| kept.contains(t));
            for t in &chosen {
                if !c.threads.contains(t) {
                    c.threads.push(t.clone());
                }
            }
        }
        self.save_channels("Đã lưu kênh");
        self.channel_edit = None;
        self.ui.set_channel(id.into());
        self.ui.set_channel_open(true);
        self.ui.set_folder(FOLDER_CHANNELS);
        self.ui.set_panel("".into());
        self.rebuild_threads();
        self.ui.invoke_refocus();
    }

    /// Send the whole list; the server answers every device with `ChannelsChanged`.
    fn save_channels(&self, ok: &'static str) {
        self.req(Command::SaveChannelsFull(self.channels.clone()), move |a, res| match res {
            Ok(_) if !ok.is_empty() => a.toast(ok.into()),
            Ok(_) => {}
            Err(e) => {
                a.toast(format!("Không lưu được kênh: {e}"));
                a.load_channels();
            }
        });
    }
}
