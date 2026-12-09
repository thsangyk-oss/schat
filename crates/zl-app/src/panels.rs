//! Menus, panels and dialogs: message/thread/member menus, contacts (new chat, new group, add
//! members, forward), group info and administration, search, pinned messages, stickers,
//! gallery (Android), settings.

use std::time::Duration;

use slint::{Model, ModelRc, VecModel};
use uuid::Uuid;
use zl_client_core::zl_proto::{
    sticker_url, Command, Contact, GroupSettings, MemberRole, MessageBody, MsgRef, RespData,
};

use crate::{util, with_app, App, AppWindow, ContactItem, DialogAction, GalleryItem, PackItem, SearchItem, StickerItem};

pub fn wire(ui: &AppWindow) {
    ui.on_act(|kind, arg| with_app(|a| a.act(kind.as_str(), arg.to_string())));
    ui.on_open_panel(|p| with_app(|a| a.open_panel(p.to_string())));
    ui.on_close_panel(|| with_app(|a| a.close_panel()));
    ui.on_close_sheet(|| {
        with_app(|a| {
            a.ui.set_sheet("".into());
            a.ui.invoke_refocus();
        })
    });
    ui.on_contact_clicked(|id| with_app(|a| a.contact_clicked(id.to_string())));
    ui.on_contact_filter_changed(|_| with_app(|a| a.rebuild_contacts()));
    ui.on_confirm_contacts(|| with_app(|a| a.confirm_contacts()));
    ui.on_find_phone(|phone| with_app(|a| a.find_phone(phone.to_string())));
    ui.on_member_clicked(|id| with_app(|a| a.show_member_menu(id.to_string())));
    ui.on_group_setting(|i, v| with_app(|a| a.set_group_setting(i, v)));
    ui.on_search_changed(|q| with_app(|a| a.search(q.to_string())));
    ui.on_search_open(|id, thread| with_app(|a| a.open_search_hit(id.to_string(), thread.to_string())));
    ui.on_dialog_ok(|| with_app(|a| a.dialog_ok()));
    ui.on_dialog_cancel(|| with_app(|a| a.close_dialog()));
    ui.on_choose_pack(|id| with_app(|a| a.load_stickers(id.parse().unwrap_or(0), None)));
    ui.on_sticker_search(|q| with_app(|a| a.load_stickers(0, Some(q.to_string()))));
    ui.on_send_sticker(|id, cate| with_app(|a| a.send_sticker(id.parse().unwrap_or(0), cate.parse().unwrap_or(0))));
    ui.on_gallery_toggle(|p| with_app(|a| a.gallery_toggle(p.to_string())));
    ui.on_gallery_send(|| with_app(|a| a.gallery_send()));
    ui.on_viewer_close(|| with_app(|a| a.close_viewer()));
    ui.on_viewer_save(|| with_app(|a| a.save_viewer()));
    ui.on_dark_changed(|d| {
        with_app(|a| {
            a.settings.dark = Some(d);
            util::save_settings(&a.settings);
            a.rebuild_threads();
        })
    });
    ui.on_setting(|key, value| with_app(|a| a.on_setting(&key, &value)));
}

impl App {
    // -- generic action dispatcher (menus, buttons) ---------------------------------------

    fn act(&mut self, kind: &str, arg: String) {
        let thread = self.current.clone().unwrap_or_default();
        // Telegram chats (tg.rs) only do what Telegram supports here.
        if crate::tg::is_tg(&thread)
            && matches!(kind, "reply" | "forward" | "recall" | "delete-me" | "edit" | "save-msg" | "doc-preview" | "save-media" | "voice" | "call")
        {
            self.ui.set_sheet("".into());
            self.toast("Chưa hỗ trợ với Telegram".into());
            return;
        }
        let msg = |id: &str| MsgRef { thread: thread.clone(), msg_id: id.to_string() };
        let close_sheet = |a: &mut App| a.ui.set_sheet("".into());
        match kind {
            // message menu
            "reply" => {
                close_sheet(self);
                self.start_reply(&arg);
            }
            "copy" => {
                close_sheet(self);
                if let Some(m) = self.messages.iter().find(|m| m.id == arg) {
                    let text = match &m.body {
                        MessageBody::Text { text, .. } => text.clone(),
                        MessageBody::Link { url, .. } => url.clone(),
                        _ => util::preview_plain(m),
                    };
                    self.ui.invoke_copy_text(text.into());
                    self.toast("Đã sao chép".into());
                }
            }
            "forward" => {
                close_sheet(self);
                self.forward_msg = Some(arg);
                self.open_panel("forward".into());
            }
            "pin" | "unpin" if crate::tg::is_tg(&thread) => {
                close_sheet(self);
                self.tg_pin_message(&arg, kind == "pin");
            }
            "pin" | "unpin" => {
                close_sheet(self);
                self.fire_ok(Command::PinMessage { msg: msg(&arg), pinned: kind == "pin" }, if kind == "pin" { "Đã ghim" } else { "Đã bỏ ghim" }, "Không ghim được");
            }
            "recall" => {
                close_sheet(self);
                self.confirm(DialogAction::Recall(thread.clone(), arg), "Thu hồi tin nhắn?", "Tin sẽ bị thu hồi với mọi người trong hội thoại.", "Thu hồi", true);
            }
            "delete-me" => {
                close_sheet(self);
                self.confirm(DialogAction::DeleteForMe(thread.clone(), arg), "Xóa tin nhắn phía bạn?", "Người khác vẫn thấy tin này.", "Xóa", true);
            }
            "save-media" => {
                close_sheet(self);
                self.save_media(&arg);
            }
            // extension features (features.rs)
            "edit" => {
                close_sheet(self);
                self.start_edit(&arg);
            }
            "save-msg" => {
                close_sheet(self);
                self.save_message(&arg);
            }
            "translate" => {
                close_sheet(self);
                self.translate_message(&arg);
            }
            "doc-preview" => {
                close_sheet(self);
                self.preview_document(&arg);
            }
            "tg-section" => self.tg_toggle_section(&arg),
            "tg-settings" => {
                self.ext.back.clear();
                self.ext.page = None;
                self.open_ext(crate::features::Page::Telegram);
            }
            "thread-tools" => {
                close_sheet(self);
                let t = if arg.is_empty() { thread.clone() } else { arg };
                if !t.is_empty() {
                    self.ext.back.clear();
                    self.ext.page = None;
                    self.open_ext(crate::features::Page::Tools(t));
                }
            }
            "voice" => self.voice_action(&arg),
            "sticker-suggest" => {
                self.ui.set_sticker_suggest(false);
                self.ui.set_draft("".into());
            }
            // conversation list menu / info panel
            "thread-pin" if crate::tg::is_tg(&arg) => {
                close_sheet(self);
                self.tg_pin_chat(&arg);
            }
            "thread-unread" if crate::tg::is_tg(&arg) => {
                close_sheet(self);
                self.tg_mark_chat_read(&arg);
            }
            "thread-pin" => {
                close_sheet(self);
                let pinned = self.thread(&arg).is_some_and(|t| t.pinned);
                self.fire_ok(Command::SetPinned { thread: arg, pinned: !pinned }, if pinned { "Đã bỏ ghim" } else { "Đã ghim hội thoại" }, "Không ghim được");
            }
            #[cfg(windows)]
            "thread-bubble" => {
                close_sheet(self);
                self.toggle_bubble(arg);
            }
            "thread-mute" => {
                let muted = self.thread(&arg).is_some_and(|t| t.muted);
                if muted {
                    close_sheet(self);
                    self.fire_ok(Command::SetMuted { thread: arg, muted: false, duration_s: 0 }, "Đã bật thông báo", "Không đổi được");
                } else {
                    self.menu_thread = Some(arg);
                    self.ui.set_sheet("mute".into());
                }
            }
            "mute-for" => {
                close_sheet(self);
                let target = self.menu_thread.clone().or(self.current.clone());
                if let Some(t) = target {
                    let duration_s = arg.parse().unwrap_or(0);
                    self.fire_ok(Command::SetMuted { thread: t, muted: true, duration_s }, "Đã tắt thông báo", "Không đổi được");
                }
            }
            "thread-unread" => {
                close_sheet(self);
                let unread = self.thread(&arg).map(|t| t.unread).unwrap_or(0);
                if unread > 0 {
                    if let Some(t) = self.threads.iter_mut().find(|t| t.id == arg) {
                        t.unread = 0;
                    }
                    self.rebuild_threads();
                    // Mark read up to its newest message (the server knows it).
                    self.req(Command::LoadHistory { thread: arg.clone(), before: None, limit: 1 }, move |a, res| {
                        if let Ok(RespData::History { messages, .. }) = res {
                            if let Some(m) = messages.last() {
                                a.fire(Command::MarkRead { thread: arg, up_to: m.id.clone() }, "");
                            }
                        }
                    });
                } else {
                    self.fire(Command::MarkUnread { thread: arg }, "Không đánh dấu được");
                }
            }
            "thread-archive" => {
                close_sheet(self);
                let archived = self.archived.contains(&arg);
                self.fire_ok(Command::SetArchived { thread: arg, archived: !archived }, if archived { "Đã bỏ lưu trữ" } else { "Đã lưu trữ" }, "Không lưu trữ được");
            }
            "thread-delete" => {
                close_sheet(self);
                let name = self.thread(&arg).map(|t| t.name.clone()).unwrap_or_default();
                self.confirm(
                    DialogAction::DeleteThread(arg),
                    &format!("Xóa hội thoại với {name}?"),
                    "Lịch sử bị xóa trên Zalo của bạn (server vẫn giữ bản lưu).",
                    "Xóa",
                    true,
                );
            }
            "channel-new" | "channel-edit" | "channel-rename" | "channel-delete" | "channel-groups-first" | "channel-pin" => {
                self.channel_action(kind, arg)
            }
            "poll-toggle" | "poll-submit" | "poll-add" | "poll-end" | "poll-new" | "poll-create" => self.poll_action(kind, arg),
            "update-install" => self.install_update(),
            "update-check" => self.check_update(true),
            "close-chat" => self.close_chat(),
            "call" => self.start_call(arg == "video"),
            "call-answer" | "call-hangup" | "call-mute" => self.call_action(kind, &arg),
            "scroll-bottom" => self.scroll_to_bottom(),
            "stickers" if arg == "open" => self.open_stickers(),
            "stickers" => {}
            "attach-gallery" => {
                close_sheet(self);
                self.open_gallery();
            }
            "attach-file" => self.pick_files(),
            // info panel
            "info-mute" => self.act("thread-mute", thread),
            "info-search" => {
                self.ui.set_search_in_thread(true);
                self.open_panel("search".into());
            }
            "info-pinned" => self.open_panel("pinned".into()),
            "rename-group" => {
                let name = self.group.as_ref().map(|g| g.name.clone()).unwrap_or_else(|| self.ui.get_thread_title().to_string());
                self.ui.set_dialog_input(name.into());
                self.ui.set_dialog_placeholder("Tên nhóm mới".into());
                self.open_dialog(DialogAction::RenameGroup(thread), "prompt", "Đổi tên nhóm", "", "Lưu", false);
            }
            "group-link" => {
                let link = self.ui.get_group_link().to_string();
                if link.is_empty() {
                    if self.ui.get_my_role() == "member" {
                        self.toast("Chỉ trưởng/phó nhóm bật được link".into());
                    } else {
                        self.confirm(DialogAction::EnableLink(thread), "Bật link tham gia nhóm?", "Ai có link đều xin vào được nhóm.", "Bật", false);
                    }
                } else {
                    self.ui.invoke_copy_text(link.into());
                    self.toast("Đã sao chép link nhóm".into());
                }
            }
            "leave-group" => {
                self.confirm(DialogAction::LeaveGroup(thread), "Rời nhóm?", "Bạn sẽ không nhận tin của nhóm này nữa.", "Rời nhóm", true);
            }
            "disband-group" => {
                self.confirm(DialogAction::DisbandGroup(thread), "Giải tán nhóm?", "Mọi thành viên bị xóa khỏi nhóm. Không hoàn tác được.", "Giải tán", true);
            }
            // member menu
            "member-chat" => {
                close_sheet(self);
                let name = self.member_name(&arg);
                self.open_direct(arg, false, name);
            }
            "member-admin" | "member-unadmin" => {
                close_sheet(self);
                let admin = kind == "member-admin";
                self.fire_ok(
                    Command::SetAdmins { group: thread, users: vec![arg], admin },
                    if admin { "Đã bổ nhiệm phó nhóm" } else { "Đã xóa quyền phó nhóm" },
                    "Không đổi quyền được",
                );
            }
            "member-owner" => {
                close_sheet(self);
                let name = self.member_name(&arg);
                self.confirm(
                    DialogAction::TransferOwner(thread, arg),
                    &format!("Chuyển quyền trưởng nhóm cho {name}?"),
                    "Bạn sẽ trở thành thành viên thường.",
                    "Chuyển",
                    true,
                );
            }
            "member-remove" => {
                close_sheet(self);
                let name = self.member_name(&arg);
                self.confirm(DialogAction::RemoveMember(thread, arg), &format!("Xóa {name} khỏi nhóm?"), "", "Xóa", true);
            }
            other => tracing_none(other),
        }
    }

    fn member_name(&self, uid: &str) -> String {
        self.group
            .as_ref()
            .and_then(|g| g.members.iter().find(|m| m.uid == uid))
            .map(|m| m.name.clone())
            .unwrap_or_default()
    }

    // -- menus ----------------------------------------------------------------------------

    pub(crate) fn show_message_menu(&mut self, id: String) {
        if id.starts_with("pending:") {
            return;
        }
        let Some(m) = self.messages.iter().find(|m| m.id == id).cloned() else { return };
        self.menu_msg = Some(id.clone());
        let pinned = self.pinned.iter().any(|p| p.id == id);
        self.ui.set_menu_msg_preview(util::preview_plain(&m).replace('\n', " ").chars().take(60).collect::<String>().into());
        self.ui.set_menu_can_recall(m.outgoing && !m.recalled);
        self.ui.set_menu_can_copy(matches!(m.body, MessageBody::Text { .. } | MessageBody::Link { .. }) && !m.recalled);
        self.ui.set_menu_pinned(pinned);
        self.ui.set_menu_has_media(matches!(m.body, MessageBody::Media { .. }) && !m.recalled);
        self.ui.set_menu_can_edit(self.can_edit(&m));
        self.ui.set_menu_can_save(self.feature_on("saved") && !m.recalled);
        self.ui.set_menu_can_translate(
            self.feature_on("translate") && !m.recalled && matches!(m.body, MessageBody::Text { .. } | MessageBody::Media { .. }),
        );
        let is_doc = matches!(&m.body, MessageBody::Media { items, .. } if items.len() == 1
            && items[0].kind == zl_client_core::zl_proto::MediaKind::File
            && items[0].file_name.as_deref().is_some_and(|n| {
                let ext = n.rsplit('.').next().unwrap_or("").to_lowercase();
                matches!(ext.as_str(), "pdf" | "doc" | "docx" | "xls" | "xlsx" | "xlsm" | "csv" | "tsv" | "ppt" | "pptx" | "odt" | "ods" | "odp" | "rtf" | "txt" | "md" | "json")
            }));
        self.ui.set_menu_has_doc(self.feature_on("docpreview") && is_doc && !m.recalled);
        let sender = if m.outgoing { "Bạn".to_string() } else { m.sender_name.clone() };
        self.ui.set_menu_msg_sender(sender.into());
        self.ui.set_menu_msg_id(id.into());
        self.ui.set_sheet("msg".into());
    }

    pub(crate) fn show_thread_menu(&mut self, id: String) {
        let Some(t) = self.thread(&id).cloned() else { return };
        // Telegram chats, groups, channels and topics: pin / mark read only.
        let tg = crate::tg::is_tg(&id);
        self.ui.set_menu_thread_tg(tg);
        if tg {
            self.menu_thread = Some(id.clone());
            self.ui.set_menu_in_channel(false);
            self.ui.set_menu_thread_id(id.clone().into());
            self.ui.set_menu_thread_name(t.name.into());
            self.ui.set_menu_thread_pinned(t.pinned);
            self.ui.set_menu_thread_unread(t.unread > 0 && crate::tg::topic_of(&id).is_none());
            self.ui.set_sheet("thread".into());
            return;
        }
        self.menu_thread = Some(id.clone());
        self.ui.set_menu_thread_id(id.clone().into());
        self.ui.set_menu_thread_name(t.name.into());
        self.ui.set_menu_thread_pinned(t.pinned);
        self.ui.set_menu_thread_muted(t.muted);
        self.ui.set_menu_thread_archived(self.archived.contains(&id));
        self.ui.set_menu_thread_unread(t.unread > 0);
        self.ui.set_menu_thread_group(t.is_group);
        self.ui.set_menu_thread_bubble(self.settings.bubble_threads.contains(&id));
        let channel = self.shown_channel().filter(|c| self.ui.get_folder() == crate::channels::FOLDER_CHANNELS && c.threads.contains(&id));
        self.ui.set_menu_in_channel(channel.is_some());
        self.ui.set_menu_channel_pinned(channel.is_some_and(|c| c.pinned.contains(&id)));
        self.ui.set_sheet("thread".into());
    }

    fn show_member_menu(&mut self, uid: String) {
        let Some(g) = self.group.clone() else { return };
        let Some(m) = g.members.iter().find(|m| m.uid == uid) else { return };
        if uid == self.account_uin {
            return;
        }
        self.member = Some(uid.clone());
        self.ui.set_member_id(uid.into());
        self.ui.set_member_name(m.name.clone().into());
        self.ui.set_member_role(role_str(m.role).into());
        self.ui.set_sheet("member".into());
    }

    // -- panels ---------------------------------------------------------------------------

    pub(crate) fn open_panel(&mut self, panel: String) {
        self.ui.set_sheet("".into());
        match panel.as_str() {
            "contacts" | "new-group" | "add-members" | "forward" => {
                if panel != "forward" {
                    self.forward_msg = None;
                }
                self.selected.clear();
                self.found_user = None;
                self.ui.set_contact_filter("".into());
                self.ui.set_group_name_input("".into());
                self.ui.set_selected_count(0);
                self.ui.set_panel(panel.clone().into());
                self.load_contacts();
                self.rebuild_contacts();
            }
            "info" => {
                if let Some(t) = self.current.clone() {
                    if self.thread(&t).is_some_and(|x| x.is_group) {
                        self.load_group(t);
                    }
                }
                self.refresh_header();
                self.ui.set_panel(panel.into());
            }
            "search" => {
                if self.current.is_none() {
                    self.ui.set_search_in_thread(false);
                }
                self.ui.set_panel(panel.into());
                let q = self.ui.get_search_query().to_string();
                self.search(q);
            }
            "pinned" => {
                self.ui.set_panel(panel.into());
                self.show_pinned_list();
                self.load_pinned();
            }
            "settings" => {
                self.check_notify_block();
                if let Some(c) = &self.client {
                    self.ui.set_setup_server(c.config().server.clone().into());
                }
                self.ui.set_panel(panel.into());
            }
            _ => self.ui.set_panel(panel.into()),
        }
    }

    pub(crate) fn close_panel(&mut self) {
        let panel = self.ui.get_panel().to_string();
        // Sub-panels of the info page go back to it.
        let back_to = match panel.as_str() {
            "add-members" | "pinned" if self.current.is_some() && self.ui.get_narrow() => "",
            "new-group" => "",
            "channel-edit" => "channels",
            _ => "",
        };
        self.ui.set_panel(back_to.into());
        if panel == "channel-edit" {
            self.channel_edit = None;
        }
        if panel == "search" {
            self.ui.set_search_in_thread(false);
        }
        self.ui.invoke_refocus();
    }

    /// Re-render panel rows whose images just arrived.
    pub(crate) fn refresh_visible_panels(&mut self) {
        match self.ui.get_panel().as_str() {
            "contacts" | "new-group" | "add-members" | "forward" | "channel-edit" => self.rebuild_contacts(),
            "info" => self.rebuild_members(),
            "search" | "pinned" => self.rebuild_search(),
            _ => {}
        }
        if self.ui.get_show_stickers() {
            self.rebuild_stickers();
        }
    }

    // -- contacts -------------------------------------------------------------------------

    pub(crate) fn load_contacts(&mut self) {
        if self.contacts.is_some() || self.contacts_loading {
            return;
        }
        self.contacts_loading = true;
        self.ui.set_contacts_loading(true);
        self.req(Command::ListContacts, |a, res| {
            a.contacts_loading = false;
            a.ui.set_contacts_loading(false);
            match res {
                Ok(RespData::Contacts { friends, groups }) => {
                    a.contacts = Some((friends, groups));
                    a.rebuild_contacts();
                }
                Ok(_) => {}
                Err(e) => a.toast(format!("Không tải được danh bạ: {e}")),
            }
        });
    }

    pub(crate) fn contact_item(&mut self, c: &Contact, selected: bool) -> ContactItem {
        let avatar = c.avatar.as_deref().and_then(|u| self.img(u, 96));
        let subtitle = if c.is_group {
            if c.members > 0 { format!("Nhóm · {} thành viên", c.members) } else { "Nhóm".into() }
        } else {
            String::new()
        };
        ContactItem {
            id: c.id.clone().into(),
            name: c.name.clone().into(),
            subtitle: subtitle.into(),
            initials: util::initials(&c.name).into(),
            color: util::tint(&c.id),
            has_avatar: avatar.is_some(),
            avatar: avatar.unwrap_or_default(),
            is_group: c.is_group,
            selected,
            ..Default::default()
        }
    }

    pub(crate) fn rebuild_contacts(&mut self) {
        let panel = self.ui.get_panel().to_string();
        let q = util::fold(&self.ui.get_contact_filter());
        let (friends, groups) = self.contacts.clone().unwrap_or_default();
        let matches = |c: &Contact| q.is_empty() || util::fold(&c.name).contains(&q);
        let header = |t: &str| ContactItem { header: t.into(), ..Default::default() };
        let mut items = Vec::new();
        if let Some(u) = self.found_user.clone() {
            items.push(header("Kết quả tìm số điện thoại"));
            let sel = self.selected.contains(&u.id);
            items.push(self.contact_item(&u, sel));
        }
        match panel.as_str() {
            "channel-edit" => items.extend(self.channel_edit_items(&q, &friends, &groups)),
            "forward" => {
                // Recent conversations first, then everyone.
                let recent: Vec<Contact> = self
                    .threads
                    .iter()
                    .take(30)
                    .map(|t| Contact { id: t.id.clone(), name: t.name.clone(), avatar: t.avatar_media.clone(), is_group: t.is_group, members: 0 })
                    .filter(|c| matches(c))
                    .collect();
                if !recent.is_empty() {
                    items.push(header("Gần đây"));
                }
                for c in &recent {
                    let sel = self.selected.contains(&c.id);
                    items.push(self.contact_item(c, sel));
                }
                let more: Vec<Contact> = groups
                    .iter()
                    .chain(friends.iter())
                    .filter(|c| matches(c) && !recent.iter().any(|r| r.id == c.id))
                    .cloned()
                    .collect();
                if !more.is_empty() {
                    items.push(header("Danh bạ"));
                }
                for c in &more {
                    let sel = self.selected.contains(&c.id);
                    items.push(self.contact_item(c, sel));
                }
            }
            "new-group" | "add-members" => {
                let members: Vec<String> = if panel == "add-members" {
                    self.group.as_ref().map(|g| g.members.iter().map(|m| m.uid.clone()).collect()).unwrap_or_default()
                } else {
                    vec![]
                };
                let list: Vec<Contact> = friends.iter().filter(|c| matches(c) && !members.contains(&c.id)).cloned().collect();
                items.push(header(&format!("Bạn bè ({})", list.len())));
                for c in &list {
                    let sel = self.selected.contains(&c.id);
                    items.push(self.contact_item(c, sel));
                }
            }
            _ => {
                let g: Vec<Contact> = groups.iter().filter(|c| matches(c)).cloned().collect();
                let f: Vec<Contact> = friends.iter().filter(|c| matches(c)).cloned().collect();
                if !f.is_empty() {
                    items.push(header(&format!("Bạn bè ({})", f.len())));
                }
                for c in &f {
                    items.push(self.contact_item(c, false));
                }
                if !g.is_empty() {
                    items.push(header(&format!("Nhóm ({})", g.len())));
                }
                for c in &g {
                    items.push(self.contact_item(c, false));
                }
            }
        }
        self.contact_model.set_vec(items);
        self.ui.set_selected_count(self.selected.len() as i32);
    }

    pub(crate) fn contact_by_id(&self, id: &str) -> Option<Contact> {
        if let Some(u) = self.found_user.as_ref().filter(|u| u.id == id) {
            return Some(u.clone());
        }
        let (f, g) = self.contacts.as_ref()?;
        f.iter().chain(g.iter()).find(|c| c.id == id).cloned().or_else(|| {
            self.thread(id).map(|t| Contact { id: t.id.clone(), name: t.name.clone(), avatar: t.avatar_media.clone(), is_group: t.is_group, members: 0 })
        })
    }

    fn contact_clicked(&mut self, id: String) {
        let panel = self.ui.get_panel().to_string();
        if panel == "contacts" {
            let Some(c) = self.contact_by_id(&id) else { return };
            self.ui.set_panel("".into());
            self.open_direct(c.id, c.is_group, c.name);
            return;
        }
        if let Some(i) = self.selected.iter().position(|s| *s == id) {
            self.selected.remove(i);
        } else {
            self.selected.push(id.clone());
        }
        // Update just that row.
        for i in 0..self.contact_model.row_count() {
            if let Some(mut row) = self.contact_model.row_data(i) {
                if row.id == id.as_str() && row.header.is_empty() {
                    row.selected = !row.selected;
                    self.contact_model.set_row_data(i, row);
                }
            }
        }
        self.ui.set_selected_count(self.selected.len() as i32);
    }

    /// Open (creating if needed) the conversation with a user or group.
    pub(crate) fn open_direct(&mut self, id: String, is_group: bool, name: String) {
        if self.thread(&id).is_some() {
            self.ui.set_panel("".into());
            self.open_thread(id);
            return;
        }
        self.req(Command::OpenThread { id: id.clone(), is_group, name }, move |a, res| match res {
            Ok(RespData::Thread(t)) => {
                if !a.threads.iter().any(|x| x.id == t.id) {
                    a.threads.push(t);
                }
                a.rebuild_threads();
                a.ui.set_panel("".into());
                a.open_thread(id);
            }
            Ok(_) => {}
            Err(e) => a.toast(format!("Không mở được hội thoại: {e}")),
        });
    }

    fn find_phone(&mut self, phone: String) {
        let digits: String = phone.chars().filter(|c| c.is_ascii_digit() || *c == '+').collect();
        if digits.len() < 9 {
            if !phone.trim().is_empty() {
                self.toast("Nhập số điện thoại (ít nhất 9 chữ số)".into());
            }
            return;
        }
        self.ui.set_contacts_loading(true);
        self.req(Command::FindUser { phone: digits }, |a, res| {
            a.ui.set_contacts_loading(false);
            match res {
                Ok(RespData::Contact(c)) => {
                    a.found_user = Some(c);
                    a.rebuild_contacts();
                }
                Ok(_) => {}
                Err(e) => a.toast(format!("Không tìm thấy: {e}")),
            }
        });
    }

    fn confirm_contacts(&mut self) {
        let panel = self.ui.get_panel().to_string();
        if panel == "channel-edit" {
            self.save_channel_edit();
            return;
        }
        let users = self.selected.clone();
        if users.is_empty() {
            return;
        }
        match panel.as_str() {
            "new-group" => {
                let name = self.ui.get_group_name_input().trim().to_string();
                self.ui.set_contacts_loading(true);
                self.req(Command::CreateGroup { name, members: users }, |a, res| {
                    a.ui.set_contacts_loading(false);
                    match res {
                        Ok(RespData::Thread(t)) => {
                            let id = t.id.clone();
                            if !a.threads.iter().any(|x| x.id == t.id) {
                                a.threads.push(t);
                            }
                            a.contacts = None;
                            a.rebuild_threads();
                            a.ui.set_panel("".into());
                            a.toast("Đã tạo nhóm".into());
                            a.open_thread(id);
                        }
                        Ok(_) => {}
                        Err(e) => a.toast(format!("Không tạo được nhóm: {e}")),
                    }
                });
            }
            "add-members" => {
                let Some(group) = self.current.clone() else { return };
                self.req(Command::AddMembers { group, users }, |a, res| match res {
                    Ok(_) => {
                        a.toast("Đã thêm thành viên".into());
                        a.ui.set_panel("info".into());
                    }
                    Err(e) => a.toast(format!("Không thêm được: {e}")),
                });
            }
            "forward" => {
                let Some(msg_id) = self.forward_msg.clone() else { return };
                let Some(thread) = self.messages.iter().find(|m| m.id == msg_id).map(|m| m.thread.clone()) else { return };
                let n = users.len();
                self.ui.set_panel("".into());
                self.req(Command::Forward { msg: MsgRef { thread, msg_id }, to: users, client_msg_id: Uuid::new_v4() }, move |a, res| match res {
                    Ok(_) => a.toast(format!("Đã chuyển tiếp tới {n} nơi")),
                    Err(e) => a.toast(format!("Chuyển tiếp thất bại: {e}")),
                });
            }
            _ => {}
        }
    }

    // -- groups ---------------------------------------------------------------------------

    pub(crate) fn load_group(&mut self, group: String) {
        self.ui.set_group_loading(true);
        self.req(Command::GroupInfo { group: group.clone() }, move |a, res| {
            if a.current.as_deref() != Some(group.as_str()) {
                return;
            }
            a.ui.set_group_loading(false);
            match res {
                Ok(RespData::Group(g)) => {
                    a.ui.set_group_name(g.name.clone().into());
                    a.ui.set_group_desc(g.description.clone().into());
                    a.ui.set_group_initials(util::initials(&g.name).into());
                    a.ui.set_group_color(util::tint(&g.id));
                    a.ui.set_group_count(g.total_members as i32);
                    a.ui.set_my_role(match g.my_role {
                        MemberRole::Owner => "owner",
                        MemberRole::Admin => "admin",
                        MemberRole::Member => "member",
                    }
                    .into());
                    a.ui.set_group_link(g.link.clone().unwrap_or_default().into());
                    let s = &g.settings;
                    let flags = vec![
                        s.block_name,
                        s.sign_admin_msg,
                        s.set_topic_only,
                        s.enable_msg_history,
                        s.join_appr,
                        s.lock_create_post,
                        s.lock_create_poll,
                        s.lock_send_msg,
                        s.lock_view_member,
                    ];
                    a.ui.set_group_settings(ModelRc::new(VecModel::from(flags)));
                    a.ui.set_can_send(!s.lock_send_msg || g.my_role != MemberRole::Member);
                    a.group = Some(g);
                    a.rebuild_members();
                    a.refresh_header();
                    a.rebuild_messages();
                }
                Ok(_) => {}
                Err(e) => {
                    if a.ui.get_panel() == "info" {
                        a.toast(format!("Không tải được thông tin nhóm: {e}"));
                    }
                }
            }
        });
    }

    fn rebuild_members(&mut self) {
        let Some(g) = self.group.clone() else {
            self.member_model.set_vec(vec![]);
            return;
        };
        let items: Vec<ContactItem> = g
            .members
            .iter()
            .map(|m| {
                let avatar = m.avatar.as_deref().and_then(|u| self.img(u, 96));
                let me = m.uid == self.account_uin;
                ContactItem {
                    id: m.uid.clone().into(),
                    name: if me { format!("{} (bạn)", m.name) } else { m.name.clone() }.into(),
                    initials: util::initials(&m.name).into(),
                    color: util::tint(&m.uid),
                    has_avatar: avatar.is_some(),
                    avatar: avatar.unwrap_or_default(),
                    role: role_str(m.role).into(),
                    ..Default::default()
                }
            })
            .collect();
        self.member_model.set_vec(items);
    }

    fn set_group_setting(&mut self, index: i32, value: bool) {
        let (Some(group), Some(g)) = (self.current.clone(), self.group.as_mut()) else { return };
        let mut s: GroupSettings = g.settings.clone();
        let field = match index {
            0 => &mut s.block_name,
            1 => &mut s.sign_admin_msg,
            2 => &mut s.set_topic_only,
            3 => &mut s.enable_msg_history,
            4 => &mut s.join_appr,
            5 => &mut s.lock_create_post,
            6 => &mut s.lock_create_poll,
            7 => &mut s.lock_send_msg,
            8 => &mut s.lock_view_member,
            _ => return,
        };
        *field = value;
        g.settings = s.clone();
        let model = self.ui.get_group_settings();
        model.set_row_data(index as usize, value);
        self.fire_ok(Command::UpdateGroupSettings { group, settings: s }, "Đã lưu cài đặt nhóm", "Không lưu được");
    }

    // -- search / pinned ------------------------------------------------------------------

    fn search(&mut self, query: String) {
        self.search_gen += 1;
        let gen = self.search_gen;
        if query.trim().chars().count() < 2 {
            self.search_hits.clear();
            self.rebuild_search();
            return;
        }
        let thread = if self.ui.get_search_in_thread() { self.current.clone() } else { None };
        // Debounce typing.
        slint::Timer::single_shot(Duration::from_millis(250), move || {
            with_app(|a| {
                if a.search_gen != gen {
                    return;
                }
                a.ui.set_search_loading(true);
                // Feature "advsearch": from:, after:, before:, has:, in: filters.
                let advanced = query.split_whitespace().any(|w| {
                    w.split_once(':').is_some_and(|(k, _)| matches!(util::fold(k).as_str(), "from" | "tu" | "in" | "after" | "sau" | "before" | "truoc" | "has" | "co"))
                });
                if advanced && a.feature_on("advsearch") {
                    let args = serde_json::json!({ "query": query, "thread": thread, "limit": 100 });
                    a.ext_call("search.adv", args, move |a, res| {
                        if a.search_gen != gen {
                            return;
                        }
                        a.ui.set_search_loading(false);
                        match res {
                            Ok(v) => {
                                a.search_hits = serde_json::from_value(v["messages"].clone()).unwrap_or_default();
                                a.rebuild_search();
                            }
                            Err(e) => a.toast(format!("Tìm kiếm lỗi: {e}")),
                        }
                    });
                    return;
                }
                a.req(Command::Search { query, thread, limit: 100 }, move |a, res| {
                    if a.search_gen != gen {
                        return;
                    }
                    a.ui.set_search_loading(false);
                    match res {
                        Ok(RespData::Messages(list)) => {
                            a.search_hits = list;
                            a.rebuild_search();
                        }
                        Ok(_) => {}
                        Err(e) => a.toast(format!("Tìm kiếm lỗi: {e}")),
                    }
                });
            })
        });
    }

    pub(crate) fn show_pinned_list(&mut self) {
        self.search_hits = self.pinned.clone();
        self.rebuild_search();
    }

    fn rebuild_search(&mut self) {
        let hits = self.search_hits.clone();
        let items: Vec<SearchItem> = hits
            .iter()
            .map(|m| {
                let t = self.thread(&m.thread).cloned();
                let title = match &t {
                    Some(t) if t.is_group => format!("{} · {}", m.sender_name, t.name),
                    Some(t) => t.name.clone(),
                    None => m.sender_name.clone(),
                };
                let avatar = t.as_ref().and_then(|t| t.avatar_media.clone()).and_then(|u| self.img(&u, 96));
                let name = t.as_ref().map(|t| t.name.clone()).unwrap_or_else(|| m.sender_name.clone());
                SearchItem {
                    id: m.id.clone().into(),
                    thread: m.thread.clone().into(),
                    title: title.into(),
                    text: util::preview(m).replace('\n', " ").into(),
                    time: util::short_time(m.ts_ms).into(),
                    initials: util::initials(&name).into(),
                    color: util::tint(&m.thread),
                    has_avatar: avatar.is_some(),
                    avatar: avatar.unwrap_or_default(),
                }
            })
            .collect();
        self.search_model.set_vec(items);
    }

    pub(crate) fn open_search_hit(&mut self, id: String, thread: String) {
        self.ui.set_panel("".into());
        if self.current.as_deref() != Some(thread.as_str()) {
            self.open_thread(thread);
        }
        self.ui.set_show_chat(true);
        // History loads asynchronously: jump once it is there.
        if self.messages.is_empty() {
            self.jump_target = Some((id, 0));
        } else {
            self.jump_to(id);
        }
    }

    // -- stickers -------------------------------------------------------------------------

    fn open_stickers(&mut self) {
        if self.sticker_packs.is_empty() {
            self.req(Command::StickerPacks, |a, res| match res {
                Ok(RespData::StickerPacks(packs)) => {
                    a.sticker_packs = packs;
                    a.rebuild_stickers();
                    if a.stickers.is_empty() {
                        a.ui.set_sticker_pack("0".into());
                        a.load_stickers(0, None);
                    }
                }
                Ok(_) => {}
                Err(e) => a.toast(format!("Không tải được nhãn dán: {e}")),
            });
        } else if self.stickers.is_empty() {
            self.load_stickers(0, None);
        }
        self.rebuild_stickers();
    }

    pub(crate) fn load_stickers(&mut self, cate: u64, keyword: Option<String>) {
        if keyword.as_deref().is_some_and(|k| k.trim().is_empty()) {
            return;
        }
        self.ui.set_stickers_loading(true);
        self.req(Command::Stickers { cate_id: cate, keyword }, |a, res| {
            a.ui.set_stickers_loading(false);
            match res {
                Ok(RespData::Stickers(list)) => {
                    a.stickers = list;
                    a.rebuild_stickers();
                }
                Ok(_) => {}
                Err(e) => a.toast(format!("Không tải được nhãn dán: {e}")),
            }
        });
    }

    fn rebuild_stickers(&mut self) {
        let packs = self.sticker_packs.clone();
        let pack_items: Vec<PackItem> = packs
            .iter()
            .map(|p| {
                let icon = p.icon.as_deref().and_then(|u| self.img(u, 64));
                PackItem { id: p.cate_id.to_string().into(), name: p.name.clone().into(), has_icon: icon.is_some(), icon: icon.unwrap_or_default() }
            })
            .collect();
        self.pack_model.set_vec(pack_items);
        let stickers = self.stickers.clone();
        let items: Vec<StickerItem> = stickers
            .iter()
            .take(120)
            .map(|s| {
                let img = self.img(&sticker_url(s.sticker_id, s.cate_id), 160);
                StickerItem { id: s.sticker_id.to_string().into(), cate: s.cate_id.to_string().into(), loaded: img.is_some(), image: img.unwrap_or_default() }
            })
            .collect();
        self.sticker_model.set_vec(items);
    }

    // -- gallery (Android picker) ---------------------------------------------------------

    pub(crate) fn open_gallery(&mut self) {
        self.gallery_sel.clear();
        self.ui.set_gallery_selected(0);
        self.ui.set_panel("gallery".into());
        if !crate::platform::can_read_media() {
            crate::platform::request_media_permission();
            self.ui.set_gallery_loading(true);
            // Poll until the user answers the permission prompt (at most ~40 s).
            let timer = slint::Timer::default();
            let mut tries = 0;
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(700), move || {
                tries += 1;
                let granted = crate::platform::can_read_media();
                if granted || tries > 60 {
                    with_app(|a| {
                        if granted && a.ui.get_panel() == "gallery" {
                            a.scan_gallery();
                        } else {
                            a.ui.set_gallery_loading(false);
                        }
                    });
                    crate::later(|a| a.poll_timer = None);
                }
            });
            self.poll_timer = Some(timer);
            return;
        }
        self.scan_gallery();
    }

    fn scan_gallery(&mut self) {
        if !self.gallery.is_empty() && self.ui.get_gallery_loading() {
            return;
        }
        self.ui.set_gallery_loading(true);
        self.rt.spawn(async move {
            let files = tokio::task::spawn_blocking(crate::platform::recent_media).await.unwrap_or_default();
            crate::on_ui(move |a| {
                a.ui.set_gallery_loading(false);
                a.gallery = files;
                a.rebuild_gallery();
                a.load_gallery_thumbs();
            });
        });
    }

    fn load_gallery_thumbs(&mut self) {
        let todo: Vec<String> = self
            .gallery
            .iter()
            .filter(|(p, video)| !video && !self.gallery_thumbs.contains_key(p))
            .map(|(p, _)| p.clone())
            .collect();
        self.rt.spawn(async move {
            for chunk in todo.chunks(6) {
                let mut done = Vec::new();
                for p in chunk {
                    let path = p.clone();
                    if let Ok(Some(d)) = tokio::task::spawn_blocking(move || crate::images::decode_preview(path.into())).await {
                        done.push((p.clone(), d.0));
                    }
                }
                crate::on_ui(move |a| {
                    for (p, buf) in done {
                        a.gallery_thumbs.insert(p, slint::Image::from_rgba8(buf));
                    }
                    if a.ui.get_panel() == "gallery" {
                        a.rebuild_gallery();
                    }
                });
            }
        });
    }

    fn rebuild_gallery(&mut self) {
        let items: Vec<GalleryItem> = self
            .gallery
            .iter()
            .map(|(p, video)| {
                let img = self.gallery_thumbs.get(p).cloned();
                GalleryItem {
                    path: p.clone().into(),
                    loaded: img.is_some(),
                    image: img.unwrap_or_default(),
                    selected: self.gallery_sel.contains(p),
                    is_video: *video,
                }
            })
            .collect();
        self.gallery_model.set_vec(items);
        self.ui.set_gallery_selected(self.gallery_sel.len() as i32);
    }

    fn gallery_toggle(&mut self, path: String) {
        if let Some(i) = self.gallery_sel.iter().position(|p| *p == path) {
            self.gallery_sel.remove(i);
        } else if self.gallery_sel.len() < 30 {
            self.gallery_sel.push(path);
        }
        self.rebuild_gallery();
    }

    fn gallery_send(&mut self) {
        let paths: Vec<std::path::PathBuf> = self.gallery_sel.drain(..).map(Into::into).collect();
        self.ui.set_panel("".into());
        self.send_files(paths);
    }

    // -- dialogs --------------------------------------------------------------------------

    pub(crate) fn confirm(&mut self, action: DialogAction, title: &str, text: &str, ok: &str, danger: bool) {
        self.open_dialog(action, "confirm", title, text, ok, danger);
    }

    pub(crate) fn open_dialog(&mut self, action: DialogAction, kind: &str, title: &str, text: &str, ok: &str, danger: bool) {
        self.dialog_action = Some(action);
        self.ui.set_dialog_title(title.into());
        self.ui.set_dialog_text(text.into());
        self.ui.set_dialog_ok_label(ok.into());
        self.ui.set_dialog_danger(danger);
        self.ui.set_dialog(kind.into());
    }

    pub(crate) fn close_dialog(&mut self) {
        self.dialog_action = None;
        self.ui.set_dialog("".into());
        self.ui.invoke_refocus();
    }

    fn dialog_ok(&mut self) {
        let Some(action) = self.dialog_action.take() else { return };
        let input = self.ui.get_dialog_input().trim().to_string();
        self.ui.set_dialog("".into());
        let r = |t: &str, m: &str| MsgRef { thread: t.to_string(), msg_id: m.to_string() };
        match action {
            DialogAction::Recall(t, m) => self.fire(Command::Recall { msg: r(&t, &m) }, "Không thu hồi được"),
            DialogAction::DeleteForMe(t, m) => self.fire(Command::DeleteForMe { msg: r(&t, &m) }, "Không xóa được"),
            DialogAction::DeleteThread(t) => self.fire_ok(Command::DeleteThread { thread: t }, "Đã xóa hội thoại", "Không xóa được"),
            DialogAction::LeaveGroup(g) => self.fire_ok(Command::LeaveGroup { group: g }, "Đã rời nhóm", "Không rời được nhóm"),
            DialogAction::DisbandGroup(g) => self.fire_ok(Command::DisbandGroup { group: g }, "Đã giải tán nhóm", "Không giải tán được"),
            DialogAction::RemoveMember(g, u) => self.fire_ok(Command::RemoveMembers { group: g, users: vec![u] }, "Đã xóa khỏi nhóm", "Không xóa được"),
            DialogAction::TransferOwner(g, u) => self.fire_ok(Command::TransferOwner { group: g, user: u }, "Đã chuyển quyền trưởng nhóm", "Không chuyển được"),
            DialogAction::RenameGroup(g) if !input.is_empty() => self.fire_ok(Command::RenameGroup { group: g, name: input }, "Đã đổi tên nhóm", "Không đổi tên được"),
            DialogAction::RenameGroup(_) => {}
            a @ (DialogAction::NewChannel | DialogAction::RenameChannel(_) | DialogAction::DeleteChannel(_)) => {
                self.channel_dialog_ok(a, input)
            }
            a @ (DialogAction::PollAddOption(_) | DialogAction::PollEnd(_)) => self.poll_dialog_ok(a, input),
            DialogAction::EnableLink(g) => self.req(Command::SetGroupLink { group: g, enabled: true }, |a, res| match res {
                Ok(RespData::Link(Some(link))) => {
                    a.ui.set_group_link(link.clone().into());
                    a.ui.invoke_copy_text(link.into());
                    a.toast("Đã bật và sao chép link nhóm".into());
                }
                Ok(_) => a.toast("Đã bật link nhóm".into()),
                Err(e) => a.toast(format!("Không bật được link: {e}")),
            }),
        }
        self.ui.invoke_refocus();
    }
}

fn role_str(r: MemberRole) -> &'static str {
    match r {
        MemberRole::Owner => "owner",
        MemberRole::Admin => "admin",
        MemberRole::Member => "",
    }
}

fn tracing_none(kind: &str) {
    crate::util::android_log(&format!("hành động chưa hỗ trợ: {kind}"));
}
