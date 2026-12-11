//! The open conversation: history, message rows, composer (reply, @mentions, stickers),
//! sending, media.

use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use uuid::Uuid;
use zl_client_core::zl_proto::{
    sticker_url, ApiError, Command, MediaInfo, MediaKind, MediaState, Mention, Message, MessageBody, MsgRef, RespData,
};
use zl_client_core::ClientError;

use crate::{later, on_ui, util, with_app, App, AppWindow, ContactItem, MsgItem, Pending, ReactionChip, StagedItem, PAGE};

/// Messages by the same sender within this gap form one visual run.
const RUN_GAP_MS: i64 = 5 * 60 * 1000;
/// How far back a jump to a quoted/searched message may page.
const JUMP_PAGES: u32 = 20;

pub fn wire(ui: &AppWindow) {
    ui.on_send(|text| with_app(|a| a.send_composer(text.to_string())));
    ui.on_paste(|| {
        let mut handled = false;
        with_app(|a| handled = a.paste());
        handled
    });
    ui.on_unstage(|i| with_app(|a| a.unstage(i as usize)));
    ui.on_snip(|mode| {
        #[cfg(windows)]
        with_app(|a| a.snip(&mode));
        #[cfg(not(windows))]
        let _ = mode;
    });
    ui.on_typing(|text| with_app(|a| a.on_draft(text.to_string())));
    ui.on_attach(|| with_app(|a| a.attach()));
    ui.on_load_older(|| with_app(|a| a.load_older()));
    ui.on_open_media(|id| with_app(|a| a.open_media(id.to_string())));
    ui.on_open_link(|url| crate::platform::open_url(&url));
    ui.on_message_menu(|id| with_app(|a| a.show_message_menu(id.to_string())));
    ui.on_react(|id, emoji| with_app(|a| a.react(id.to_string(), emoji.to_string())));
    ui.on_jump_to(|id| with_app(|a| a.jump_to_quote(id.to_string())));
    ui.on_open_sender(|id| with_app(|a| a.open_sender(&id)));
    ui.on_open_mention(|link| with_app(|a| a.open_mention(&link)));
    ui.on_reveal_recalled(|id| with_app(|a| a.reveal_recalled(id.to_string())));
    ui.on_open_poll(|id| with_app(|a| a.open_poll(&id)));
    ui.on_poll_new_option(|i, t| with_app(|a| a.poll_new_option(i.max(0) as usize, t.to_string())));
    ui.on_cancel_reply(|| with_app(|a| a.cancel_reply()));
    ui.on_pick_mention(|uid| with_app(|a| a.pick_mention(uid.to_string())));
    ui.on_scrolled_bottom(|at| {
        with_app(|a| {
            a.at_bottom = at;
            if at && a.new_below > 0 {
                a.new_below = 0;
                a.ui.set_new_below(0);
            }
        })
    });
}

impl App {
    // -- open / close ---------------------------------------------------------------------

    pub(crate) fn open_thread(&mut self, id: String) {
        let Some(t) = self.thread(&id).cloned() else { return };
        let same = self.current.as_deref() == Some(id.as_str());
        // Leaving a chat with an unsent draft change: make sure the server has it.
        if !same && self.ext.draft_timer.take().is_some() {
            if let Some(prev) = self.current.clone() {
                let text = self.ui.get_draft().to_string();
                self.push_draft_of(prev, text);
            }
        }
        self.current = Some(id.clone());
        self.notice_read(&id);
        self.ui.set_selected_thread(id.clone().into());
        self.ui.set_show_chat(true);
        self.ui.set_thread_is_group(t.is_group);
        if !same {
            self.cancel_edit();
            self.ui.set_sticker_suggest(false);
            self.ui.set_draft("".into());
            self.ui.set_thread_tg(crate::tg::is_tg(&id));
            if !crate::tg::is_tg(&id) {
                self.load_draft(&id);
                self.load_presence(&id);
            }
            self.ui.set_show_stickers(false);
            self.reply_to = None;
            self.ui.set_replying(false);
            self.mentions.clear();
            self.mention_model.set_vec(vec![]);
            self.messages.clear();
            self.extras.clear();
            self.revealed.clear();
            self.staged.clear();
            self.rebuild_staged();
            self.pinned.clear();
            self.highlight = None;
            self.new_below = 0;
            self.ui.set_new_below(0);
            self.ui.set_pinned_count(0);
            self.group = None;
            self.ui.set_can_send(true);
            self.msg_model.set_vec(Vec::new());
            self.load_history(id.clone(), None);
            if crate::tg::is_tg(&id) {
                self.tg_load_pinned();
            } else {
                self.load_pinned();
                if t.is_group {
                    self.load_group(id.clone());
                }
            }
        }
        self.refresh_header();
        self.ui.invoke_refocus();
    }

    /// A notification was clicked: show the window and that chat.
    #[cfg(not(target_os = "android"))]
    pub(crate) fn open_from_notification(&mut self, thread: &str) {
        #[cfg(windows)]
        self.mini_to_full();
        self.bring_to_front();
        if thread.is_empty() || self.thread(thread).is_none() {
            return;
        }
        self.ui.set_panel("".into());
        self.ui.set_sheet("".into());
        self.open_thread(thread.to_string());
    }

    /// Replied from a notification: send without opening the chat.
    #[cfg(windows)]
    pub(crate) fn reply_from_notification(&mut self, thread: String, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let name = self.thread(&thread).map(|t| t.name.clone()).unwrap_or_default();
        let cmd = Command::SendText { thread, client_msg_id: Uuid::new_v4(), text, mentions: vec![], reply_to: None };
        self.req(cmd, move |a, res| match res {
            Ok(_) => {}
            Err(e) => {
                a.toast(format!("Không gửi được trả lời tới {name}: {e}"));
                crate::toast::plain("Không gửi được", &format!("Trả lời tới {name}: {e}"));
            }
        });
    }

    /// Eye button on a recalled message: fetch what it said (the server keeps Zalo's original),
    /// or hide it again.
    fn reveal_recalled(&mut self, id: String) {
        if self.revealed.remove(&id).is_some() {
            self.update_message(&id, |_| {});
            return;
        }
        let Some(m) = self.messages.iter().find(|m| m.id == id) else { return };
        let msg = MsgRef { thread: m.thread.clone(), msg_id: id.clone() };
        self.req(Command::RecalledOriginal { msg }, move |a, res| match res {
            Ok(RespData::Messages(list)) => match list.into_iter().next() {
                Some(orig) if !is_blank(&orig.body) => {
                    a.revealed.insert(id.clone(), orig);
                    a.update_message(&id, |_| {});
                }
                _ => a.toast("Server không còn nội dung gốc của tin này".into()),
            },
            Ok(_) => {}
            Err(ClientError::Api(ApiError::NotFound)) => a.toast("Server không còn nội dung gốc của tin này".into()),
            Err(e) => a.toast(format!("Không xem được tin đã thu hồi: {e}")),
        });
    }

    /// Group message: tapping the sender's avatar or name opens a 1-1 chat with them.
    /// An @mention was tapped: open the 1-1 chat with that member.
    fn open_mention(&mut self, link: &str) {
        let Some(rest) = link.strip_prefix(util::MENTION_LINK) else { return };
        // Contact cards add "#<name>".
        let (uid, card_name) = rest.split_once('#').unwrap_or((rest, ""));
        if uid.is_empty() || uid == "-1" || uid == self.account_uin {
            return;
        }
        let name = self
            .group
            .as_ref()
            .and_then(|g| g.members.iter().find(|mm| mm.uid == uid))
            .map(|mm| mm.name.clone())
            .unwrap_or_else(|| card_name.to_string());
        self.open_direct(uid.to_string(), false, name);
    }

    fn open_sender(&mut self, msg_id: &str) {
        let Some(m) = self.messages.iter().find(|m| m.id == msg_id).cloned() else { return };
        let uid = self.extras.get(&m.id).map(|x| x.sender_uid.clone()).filter(|u| !u.is_empty()).unwrap_or_else(|| m.sender.clone());
        if m.outgoing || uid.is_empty() || uid == self.account_uin || uid == m.thread {
            return;
        }
        let name = self
            .group
            .as_ref()
            .and_then(|g| g.members.iter().find(|mm| mm.uid == uid))
            .map(|mm| mm.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or(m.sender_name);
        self.open_direct(uid, false, name);
    }

    pub(crate) fn close_chat(&mut self) {
        // Keep `current` on wide windows (the pane stays); phones go back to the list.
        if self.ui.get_narrow() {
            self.current = None;
            self.ui.set_selected_thread("".into());
            self.messages.clear();
            self.msg_model.set_vec(Vec::new());
        }
        self.ui.set_show_stickers(false);
        self.ui.invoke_refocus();
    }

    pub(crate) fn refresh_header(&mut self) {
        let Some(id) = self.current.clone() else { return };
        let Some(t) = self.thread(&id).cloned() else { return };
        let avatar = t.avatar_media.as_deref().and_then(|u| self.img(u, 112));
        self.ui.set_thread_title(t.name.clone().into());
        self.ui.set_thread_initials(util::initials(&t.name).into());
        self.ui.set_thread_color(util::tint(&t.id));
        self.ui.set_thread_has_avatar(avatar.is_some());
        self.ui.set_thread_avatar(avatar.unwrap_or_default());
        self.ui.set_thread_muted(t.muted);
        self.ui.set_menu_thread_pinned(t.pinned);
        self.ui.set_menu_thread_archived(self.archived.contains(&t.id));
        let typing = self.typing_text(&id);
        self.ui.set_thread_typing(typing.is_some());
        let subtitle = match (typing, &self.group) {
            (Some(t), _) => t,
            (None, Some(g)) if t.is_group => format!("{} thành viên", g.total_members),
            (None, _) if t.is_group => "Nhóm".into(),
            (None, _) => self.presence_label(&id).unwrap_or_else(|| "Trò chuyện cá nhân".into()),
        };
        self.ui.set_thread_subtitle(subtitle.into());
    }

    pub(crate) fn load_history(&mut self, thread: String, before: Option<String>) {
        if crate::tg::is_tg(&thread) {
            return self.tg_load_history(thread, before);
        }
        self.ui.set_loading(true);
        let older = before.is_some();
        self.req(Command::LoadHistory { thread: thread.clone(), before, limit: PAGE }, move |a, res| {
            if a.current.as_deref() != Some(thread.as_str()) {
                return;
            }
            a.ui.set_loading(false);
            match res {
                Ok(RespData::History { messages, has_more }) => {
                    a.ui.set_has_more(has_more);
                    let added = messages.len();
                    let ids: Vec<String> = messages.iter().map(|m| m.id.clone()).collect();
                    if older {
                        let mut merged = messages;
                        merged.retain(|m| !a.messages.iter().any(|x| x.id == m.id));
                        merged.append(&mut a.messages);
                        a.messages = merged;
                    } else {
                        a.messages = messages;
                    }
                    a.rebuild_messages();
                    for m in a.messages.clone() {
                        a.request_thumb(&m);
                    }
                    a.load_extras(ids);
                    if let Some((target, pages)) = a.jump_target.clone() {
                        a.continue_jump(target, pages, has_more);
                    } else if older {
                        // Keep the previously first message near the top.
                        let total = a.messages.len().max(1);
                        a.ui.set_jump_center(false);
                        a.ui.set_jump_fraction(added as f32 / total as f32);
                        a.ui.set_jump_tick(a.ui.get_jump_tick().wrapping_add(1));
                    } else {
                        a.scroll_to_bottom();
                        a.mark_read();
                    }
                }
                Ok(_) => {}
                Err(e) => a.toast(format!("Không tải được tin nhắn: {e}")),
            }
        });
    }

    pub(crate) fn load_older(&mut self) {
        if self.ui.get_loading() {
            return;
        }
        if let (Some(thread), Some(first)) = (self.current.clone(), self.messages.first().map(|m| m.id.clone())) {
            self.load_history(thread, Some(first));
        }
    }

    fn load_extras(&self, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let thread = self.current.clone();
        self.req(Command::GetExtras { msg_ids: ids }, move |a, res| {
            if a.current != thread {
                return;
            }
            if let Ok(RespData::Extras(list)) = res {
                for x in list {
                    a.extras.insert(x.id.clone(), x);
                }
                a.rebuild_messages();
            }
        });
    }

    pub(crate) fn load_pinned(&self) {
        let Some(thread) = self.current.clone() else { return };
        if crate::tg::is_tg(&thread) {
            return self.tg_load_pinned();
        }
        self.req(Command::ListPinned { thread: thread.clone() }, move |a, res| {
            if a.current.as_deref() != Some(thread.as_str()) {
                return;
            }
            if let Ok(RespData::Messages(list)) = res {
                a.ui.set_pinned_count(list.len() as i32);
                a.ui.set_pinned_text(list.first().map(util::preview_plain).unwrap_or_default().into());
                a.pinned = list;
                a.rebuild_messages();
                if a.ui.get_panel() == "pinned" {
                    a.show_pinned_list();
                }
            }
        });
    }

    pub(crate) fn mark_read(&mut self) {
        let Some(thread) = self.current.clone() else { return };
        if crate::tg::is_tg(&thread) {
            return self.tg_mark_read();
        }
        let unread = self.thread(&thread).map(|t| t.unread).unwrap_or(0);
        let Some(last) = self.messages.iter().rev().find(|m| !m.outgoing).map(|m| m.id.clone()) else { return };
        if unread == 0 {
            return;
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread) {
            t.unread = 0;
        }
        self.rebuild_threads();
        self.fire(Command::MarkRead { thread, up_to: last }, "");
    }

    pub(crate) fn scroll_to_bottom(&mut self) {
        self.new_below = 0;
        self.ui.set_new_below(0);
        let ui = self.ui.as_weak();
        // After layout has picked up the new rows (twice: images may grow rows).
        for ms in [60, 250] {
            let ui = ui.clone();
            slint::Timer::single_shot(Duration::from_millis(ms), move || {
                if let Some(ui) = ui.upgrade() {
                    ui.set_scroll_tick(ui.get_scroll_tick().wrapping_add(1));
                }
            });
        }
    }

    // -- incoming -------------------------------------------------------------------------

    pub(crate) fn chat_visible(&self, thread: &str) -> bool {
        self.current.as_deref() == Some(thread)
            && self.ui.get_screen() == "main"
            && (!self.ui.get_narrow() || self.ui.get_show_chat())
    }

    pub(crate) fn on_new_message(&mut self, m: Message) {
        let open = self.current.as_deref() == Some(m.thread.as_str());
        let visible = self.chat_visible(&m.thread);
        self.typing.remove(&m.thread);
        match self.threads.iter_mut().find(|t| t.id == m.thread) {
            Some(t) => {
                t.last_msg_preview = util::preview(&m);
                t.last_msg_ts_ms = m.ts_ms;
                if !m.outgoing && !visible {
                    t.unread += 1;
                }
            }
            None => self.refresh_threads(),
        }
        self.rebuild_threads();

        if let Some(p) = zl_client_core::zl_proto::PollRef::from_body(&m.body) {
            self.poll_event(p.poll_id);
        }
        self.maybe_notify(&m, visible);
        if open {
            if m.outgoing {
                // Our own echo replaces its "sending…" placeholder.
                if let Some(i) = self.pending.iter().position(|p| p.thread == m.thread && util::text_of(&m.body) == p.text) {
                    self.pending.remove(i);
                }
            }
            if !self.messages.iter().any(|x| x.id == m.id) {
                self.messages.push(m.clone());
                self.messages.sort_by_key(|x| x.ts_ms);
            }
            self.rebuild_messages();
            self.request_thumb(&m);
            self.load_extras(vec![m.id.clone()]);
            if m.outgoing || self.at_bottom {
                self.scroll_to_bottom();
            } else {
                self.new_below += 1;
                self.ui.set_new_below(self.new_below);
            }
            if visible && !m.outgoing {
                self.mark_read();
            }
            self.refresh_header();
        }
    }

    pub(crate) fn replace_message(&mut self, m: Message) {
        let id = m.id.clone();
        self.update_message(&id, move |x| *x = m);
    }

    pub(crate) fn update_message(&mut self, id: &str, f: impl FnOnce(&mut Message)) {
        if let Some(i) = self.messages.iter().position(|m| m.id == id) {
            f(&mut self.messages[i]);
            let item = self.item_for(i);
            if i < self.msg_model.row_count() {
                self.msg_model.set_row_data(i, item);
            }
        }
    }

    pub(crate) fn on_media_updated(&mut self, info: MediaInfo) {
        let id = info.id.clone();
        let mut changed = None;
        if let Some(m) = self.messages.iter_mut().find(|m| m.id == id) {
            if let MessageBody::Media { items, .. } = &mut m.body {
                if let Some(it) = items.first_mut() {
                    *it = info.clone();
                    changed = Some(m.clone());
                }
            }
        }
        if let Some(m) = changed {
            self.update_message(&id, |_| {});
            self.request_thumb(&m);
        }
        if info.original == MediaState::Ready && self.open_when_ready.remove(&id) {
            self.open_media(id);
        }
    }

    // -- rows -----------------------------------------------------------------------------

    pub(crate) fn rebuild_messages(&mut self) {
        let mut items: Vec<MsgItem> = (0..self.messages.len()).map(|i| self.item_for(i)).collect();
        let current = self.current.clone();
        for p in self.pending.iter().filter(|p| Some(&p.thread) == current.as_ref()) {
            items.push(MsgItem {
                id: format!("pending:{}", p.client_msg_id).into(),
                outgoing: true,
                kind: "text".into(),
                text: p.text.clone().into(),
                pending: !p.failed,
                failed: p.failed,
                first_in_run: true,
                last_in_run: true,
                reactions: ModelRc::default(),
                ..Default::default()
            });
        }
        // Touch only rows that changed (and append new ones): rebuilding every row would reset
        // their state, e.g. a text selection the user is dragging on desktop. This runs often
        // (each avatar/thumbnail that arrives).
        let old = self.msg_model.row_count();
        let same_prefix = items.len() >= old
            && (0..old).all(|i| self.msg_model.row_data(i).is_some_and(|r| r.id == items[i].id));
        if !same_prefix {
            self.msg_model.set_vec(items);
            return;
        }
        for (i, it) in items.into_iter().enumerate() {
            if i >= old {
                self.msg_model.push(it);
            } else if self.msg_model.row_data(i).is_none_or(|r| !same_item(&r, &it)) {
                self.msg_model.set_row_data(i, it);
            }
        }
    }

    fn same_run(&self, a: &Message, b: &Message) -> bool {
        let who = |m: &Message| self.extras.get(&m.id).map(|x| x.sender_uid.clone()).filter(|u| !u.is_empty()).unwrap_or_else(|| m.sender.clone());
        a.outgoing == b.outgoing
            && who(a) == who(b)
            && (b.ts_ms - a.ts_ms).abs() < RUN_GAP_MS
            && util::same_day(a.ts_ms, b.ts_ms)
            && !a.recalled
            && !b.recalled
    }

    pub(crate) fn item_for(&mut self, i: usize) -> MsgItem {
        let mut m = self.messages[i].clone();
        // A recalled message the user chose to see: draw the original, marked as recalled.
        let recalled_shown = m.recalled && self.revealed.contains_key(&m.id);
        if let Some(orig) = self.revealed.get(&m.id).filter(|_| m.recalled) {
            m.body = orig.body.clone();
            m.reply_to = orig.reply_to.clone();
            m.recalled = false;
        }
        let prev = i.checked_sub(1).map(|j| self.messages[j].clone());
        let next = self.messages.get(i + 1).cloned();
        let group = self.ui.get_thread_is_group();
        let day = match &prev {
            Some(p) if util::same_day(p.ts_ms, m.ts_ms) => String::new(),
            _ => util::day_label(m.ts_ms),
        };
        let first_in_run = !day.is_empty() || prev.as_ref().is_none_or(|p| !self.same_run(p, &m));
        let last_in_run = next.as_ref().is_none_or(|n| !self.same_run(&m, n) || !util::same_day(m.ts_ms, n.ts_ms));
        let extra = self.extras.get(&m.id).cloned();
        let sender_uid = extra.as_ref().map(|x| x.sender_uid.clone()).unwrap_or_default();
        let member = self.group.as_ref().and_then(|g| g.members.iter().find(|mm| mm.uid == sender_uid)).cloned();
        let sender_name = member.as_ref().map(|mm| mm.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| m.sender_name.clone());
        let avatar = if group && !m.outgoing && last_in_run {
            member.as_ref().and_then(|mm| mm.avatar.clone()).and_then(|u| self.img(&u, 64))
        } else {
            None
        };
        let color_key = if sender_uid.is_empty() { m.sender.clone() } else { sender_uid.clone() };
        let pinned = self.pinned.iter().any(|p| p.id == m.id) || extra.as_ref().is_some_and(|x| x.pinned);
        let mentions_me = extra.as_ref().is_some_and(|x| x.mentions.iter().any(|mm| mm.user == self.account_uin));
        let reactions: Vec<ReactionChip> = m
            .reactions
            .iter()
            .map(|r| ReactionChip { emoji: util::reaction_emoji(&r.reaction).into(), count: r.count as i32, mine: r.mine })
            .collect();
        let mut item = MsgItem {
            id: m.id.clone().into(),
            outgoing: m.outgoing,
            sender: sender_name.clone().into(),
            sender_color: util::tint(&color_key),
            show_sender: group && !m.outgoing && first_in_run,
            show_avatar: group && !m.outgoing && last_in_run,
            has_avatar: avatar.is_some(),
            avatar: avatar.unwrap_or_default(),
            initials: util::initials(&sender_name).into(),
            time: util::clock(m.ts_ms).into(),
            day: day.into(),
            reactions: ModelRc::new(VecModel::from(reactions)),
            first_in_run,
            last_in_run,
            pinned,
            mentions_me,
            highlight: self.highlight.as_deref() == Some(m.id.as_str()),
            recalled_shown,
            ..Default::default()
        };
        if let Some(q) = extra.as_ref().and_then(|x| x.quote.clone()) {
            item.has_reply = true;
            let local = self.messages.iter().find(|x| x.id == q.msg_id);
            item.reply_sender = if q.sender_name.is_empty() { local.map(|x| x.sender_name.clone()).unwrap_or_default() } else { q.sender_name }.into();
            let text = if q.text.trim().is_empty() { local.map(util::preview_plain).unwrap_or_else(|| "Tin nhắn".into()) } else { q.text };
            item.reply_text = text.replace('\n', " ").into();
        } else if let Some(r) = &m.reply_to {
            if let Some(local) = self.messages.iter().find(|x| x.id == r.msg_id) {
                item.has_reply = true;
                item.reply_sender = local.sender_name.clone().into();
                item.reply_text = util::preview_plain(local).replace('\n', " ").into();
            }
        }
        if m.recalled {
            item.kind = "recalled".into();
            item.text = "Tin nhắn đã được thu hồi".into();
            item.has_reply = false;
            return item;
        }
        match &m.body {
            MessageBody::Text { text, mentions } => {
                item.kind = "text".into();
                item.text = text.clone().into();
                // @mentions: the server's extras know them for received messages too.
                let mut mentions = extra.as_ref().map(|x| &x.mentions).filter(|l| !l.is_empty()).unwrap_or(mentions).clone();
                // Our own messages sent from Schat before the server kept their mentions: find
                // "@<member name>" in the text.
                if mentions.is_empty() && m.outgoing && text.contains('@') {
                    if let Some(g) = &self.group {
                        mentions = util::guess_mentions(text, g.members.iter().map(|mm| (mm.uid.as_str(), mm.name.as_str())));
                    }
                }
                if let Some(md) = util::mention_markdown(text, &mentions) {
                    if let Ok(styled) = slint::StyledText::from_markdown(&md) {
                        item.has_styled = true;
                        item.styled = styled;
                    }
                }
                // Feature "linkpreview": a card under a text with a link.
                if let Some((url, title, desc, _image)) = self.link_preview_for(text) {
                    item.kind = "link".into();
                    item.link_url = url.into();
                    let d: String = desc.chars().take(140).collect();
                    item.link_title = if d.is_empty() { title } else { format!("{title}\n{d}") }.into();
                }
            }
            MessageBody::Sticker { sticker_id, cate_id } => {
                item.kind = "sticker".into();
                if let Some(img) = self.img(&sticker_url(*sticker_id, *cate_id), 260) {
                    item.has_image = true;
                    item.image = img;
                    let side = if self.ui.get_narrow() { 128.0 } else { 140.0 };
                    item.image_w = side;
                    item.image_h = side;
                }
            }
            MessageBody::Link { url, title, description, .. } => {
                item.kind = "link".into();
                item.link_url = url.clone().into();
                item.link_title = title.clone().into();
                // The text Zalo shows with a link is usually the URL itself.
                if !description.is_empty() && description != url {
                    item.text = description.clone().into();
                }
            }
            MessageBody::Unsupported { .. } if zl_client_core::zl_proto::CallInfo::from_body(&m.body).is_some() => {
                let c = zl_client_core::zl_proto::CallInfo::from_body(&m.body).unwrap_or_default();
                item.kind = "call".into();
                item.file_name = c.title().into();
                item.media_note = c.detail().into();
                item.media_kind = if c.video { "video" } else { "voice" }.into();
                item.call_missed = c.missed;
            }
            MessageBody::Unsupported { .. } if zl_client_core::zl_proto::ContactCard::from_body(&m.body).is_some() => {
                // Contact card: avatar, name, phone; "Nhắn tin" opens a chat with them.
                let c = zl_client_core::zl_proto::ContactCard::from_body(&m.body).unwrap_or_default();
                item.kind = "contact".into();
                item.file_name = if c.name.is_empty() { "Danh thiếp".to_string() } else { c.name.clone() }.into();
                item.media_note = c.phone.clone().into();
                item.link_title = util::initials(&c.name).into();
                item.link_url = format!("{}{}#{}", util::MENTION_LINK, c.uid, c.name).into();
                if let Some(img) = self.img(&c.avatar, 112) {
                    item.has_image = true;
                    item.image = img;
                }
            }
            MessageBody::Unsupported { .. } if zl_client_core::zl_proto::PollRef::from_body(&m.body).is_some() => {
                let p = zl_client_core::zl_proto::PollRef::from_body(&m.body).unwrap_or_default();
                item.poll_id = p.poll_id.to_string().into();
                if p.action == "create" {
                    item.kind = "poll".into();
                    item.file_name = p.question.clone().into();
                    if !p.actor.is_empty() {
                        item.media_note = format!("{} đã tạo bình chọn", p.actor).into();
                    }
                } else {
                    item.kind = "system".into();
                    item.text = if p.notice.is_empty() { format!("Bình chọn: {}", p.question) } else { p.notice.clone() }.into();
                }
            }
            MessageBody::Unsupported { kind, .. } => {
                item.kind = "unsupported".into();
                item.text = format!("[{kind}] — app chưa hiển thị được loại tin này").into();
            }
            MessageBody::Media { caption, items } => {
                item.kind = "media".into();
                let info = items.first();
                let kind = info.map(|i| i.kind).unwrap_or(MediaKind::File);
                item.media_kind = format!("{kind:?}").into();
                let is_visual = matches!(kind, MediaKind::Photo | MediaKind::Video | MediaKind::Gif);
                if !is_visual || !caption.starts_with('[') {
                    // Zalo files carry their name as caption; Telegram ones may have a real caption.
                    let tg_caption = crate::tg::is_tg(&m.id) && !caption.starts_with('[');
                    item.text = if matches!(kind, MediaKind::File) && !tg_caption { SharedString::new() } else { caption.clone().into() };
                }
                item.file_name = match kind {
                    MediaKind::File => info.and_then(|i| i.file_name.clone()).unwrap_or_else(|| caption.clone()),
                    MediaKind::Voice => "Tin nhắn thoại".into(),
                    MediaKind::Video => "Video".into(),
                    _ => "Hình ảnh".into(),
                }
                .into();
                if let Some((img, w, h)) = self.thumbs.get(&m.id) {
                    let max_w = if self.ui.get_narrow() { 250.0 } else { 300.0 };
                    let (dw, dh) = util::fit(*w, *h, max_w, 340.0);
                    item.has_image = true;
                    item.image = img.clone();
                    item.image_w = dw.max(120.0);
                    item.image_h = dh;
                }
                item.media_note = info.map(|i| util::media_note(i, item.has_image)).unwrap_or_default().into();
            }
        }
        item
    }

    // -- composer -------------------------------------------------------------------------

    fn on_draft(&mut self, text: String) {
        #[cfg(not(target_os = "android"))]
        crate::keylog::text("draft", &text);
        self.draft_changed();
        self.suggest_stickers(&text);
        // Typing indicator, at most every 5 s.
        let due = self.last_typing.is_none_or(|t| t.elapsed() > Duration::from_secs(5))
            && !self.current.as_deref().is_some_and(crate::tg::is_tg);
        if let (true, Some(thread), false) = (due, self.current.clone(), text.is_empty()) {
            self.last_typing = Some(Instant::now());
            self.fire(Command::Typing { thread }, "");
        }
        // @mention suggestions in groups.
        let query = mention_query(&text);
        let items: Vec<ContactItem> = match (query, &self.group) {
            (Some(q), Some(g)) => {
                let q = util::fold(&q);
                let members: Vec<_> = g
                    .members
                    .iter()
                    .filter(|m| m.uid != self.account_uin && (q.is_empty() || util::fold(&m.name).contains(&q)))
                    .take(8)
                    .cloned()
                    .collect();
                members
                    .into_iter()
                    .map(|m| {
                        let avatar = m.avatar.as_deref().and_then(|u| self.img(u, 64));
                        ContactItem {
                            id: m.uid.clone().into(),
                            name: m.name.clone().into(),
                            initials: util::initials(&m.name).into(),
                            color: util::tint(&m.uid),
                            has_avatar: avatar.is_some(),
                            avatar: avatar.unwrap_or_default(),
                            ..Default::default()
                        }
                    })
                    .collect()
            }
            _ => vec![],
        };
        self.mention_model.set_vec(items);
        // Forget mentions whose "@Name" was edited away.
        self.mentions.retain(|(_, name)| text.contains(&format!("@{name}")));
    }

    fn pick_mention(&mut self, uid: String) {
        let Some(name) = self.group.as_ref().and_then(|g| g.members.iter().find(|m| m.uid == uid)).map(|m| m.name.clone()) else {
            return;
        };
        let draft = self.ui.get_draft().to_string();
        if let Some(at) = draft.rfind('@') {
            let new = format!("{}@{} ", &draft[..at], name);
            self.ui.set_draft(new.into());
            self.mentions.push((uid, name));
        }
        self.mention_model.set_vec(vec![]);
    }

    /// Load the open chat's history again (older messages were added on the server).
    pub(crate) fn reload_history(&mut self) {
        let Some(t) = self.current.clone() else { return };
        self.messages.clear();
        self.msg_model.set_vec(Vec::new());
        self.load_history(t, None);
    }

    pub(crate) fn start_reply(&mut self, msg_id: &str) {
        let Some(m) = self.messages.iter().find(|m| m.id == msg_id).cloned() else { return };
        let name = if m.outgoing { "chính bạn".to_string() } else { m.sender_name.clone() };
        self.ui.set_reply_name(name.into());
        self.ui.set_reply_text(util::preview_plain(&m).replace('\n', " ").into());
        self.ui.set_replying(true);
        self.reply_to = Some(m);
    }

    pub(crate) fn cancel_reply(&mut self) {
        self.reply_to = None;
        self.ui.set_replying(false);
        self.cancel_edit();
    }

    pub(crate) fn send_text(&mut self, text: String) {
        let text = text.trim().to_string();
        if self.current.as_deref().is_some_and(crate::tg::is_tg) {
            if !text.is_empty() {
                self.tg_send(text);
            }
            return;
        }
        let (Some(thread), Some(c)) = (self.current.clone(), self.client.clone()) else { return };
        if text.is_empty() {
            return;
        }
        let mentions: Vec<Mention> = self
            .mentions
            .iter()
            .filter_map(|(uid, name)| {
                let needle = format!("@{name}");
                let at = text.find(&needle)?;
                Some(Mention {
                    user: uid.clone(),
                    pos: text[..at].encode_utf16().count() as u32,
                    len: needle.encode_utf16().count() as u32,
                })
            })
            .collect();
        let reply_to = self.reply_to.take().map(|m| MsgRef { thread: m.thread, msg_id: m.id });
        self.ui.set_replying(false);
        self.mentions.clear();
        self.mention_model.set_vec(vec![]);
        let client_msg_id = Uuid::new_v4();
        self.pending.push(Pending { client_msg_id, thread: thread.clone(), text: text.clone(), failed: false });
        self.ui.set_draft("".into());
        self.rebuild_messages();
        self.scroll_to_bottom();
        self.rt.spawn(async move {
            let cmd = Command::SendText { thread, client_msg_id, text: text.clone(), mentions, reply_to };
            let res = c.request(cmd).await;
            on_ui(move |a| {
                match res {
                    Ok(_) => a.pending.retain(|p| p.client_msg_id != client_msg_id),
                    Err(e) => {
                        // Give the text back so nothing typed is lost.
                        a.pending.retain(|p| p.client_msg_id != client_msg_id);
                        if a.ui.get_draft().is_empty() {
                            a.ui.set_draft(text.into());
                        }
                        a.toast(format!("Chưa gửi được: {e}"));
                    }
                }
                a.rebuild_messages();
            });
        });
    }

    pub(crate) fn send_sticker(&mut self, id: u64, cate: u64) {
        let Some(thread) = self.current.clone() else { return };
        self.ui.set_show_stickers(false);
        self.fire(Command::SendSticker { thread, client_msg_id: Uuid::new_v4(), sticker_id: id, cate_id: cate }, "Không gửi được nhãn dán");
    }

    fn react(&mut self, id: String, emoji: String) {
        self.ui.set_sheet("".into());
        let Some(thread) = self.current.clone() else { return };
        if id.starts_with("pending:") {
            return;
        }
        // Tapping my own reaction again clears it.
        let mine = self
            .messages
            .iter()
            .find(|m| m.id == id)
            .is_some_and(|m| m.reactions.iter().any(|r| r.mine && util::reaction_emoji(&r.reaction) == emoji));
        let reaction = if mine { "/-remove".to_string() } else { emoji };
        self.fire(Command::React { msg: MsgRef { thread, msg_id: id }, reaction }, "Không gửi được cảm xúc");
    }

    // -- jumping --------------------------------------------------------------------------

    /// Tap on a quote: scroll to the quoted message (paging back if needed).
    fn jump_to_quote(&mut self, msg_id: String) {
        let target = self
            .extras
            .get(&msg_id)
            .and_then(|x| x.quote.as_ref().map(|q| q.msg_id.clone()))
            .or_else(|| self.messages.iter().find(|m| m.id == msg_id).and_then(|m| m.reply_to.as_ref().map(|r| r.msg_id.clone())));
        if let Some(t) = target {
            self.jump_to(t);
        }
    }

    pub(crate) fn jump_to(&mut self, target: String) {
        if let Some(i) = self.messages.iter().position(|m| m.id == target) {
            self.jump_target = None;
            self.highlight = Some(target.clone());
            self.rebuild_messages();
            let total = self.messages.len().max(1);
            self.ui.set_jump_center(true);
            self.ui.set_jump_fraction(i as f32 / total as f32);
            self.ui.set_jump_tick(self.ui.get_jump_tick().wrapping_add(1));
            slint::Timer::single_shot(Duration::from_millis(1800), move || {
                with_app(|a| {
                    if a.highlight.as_deref() == Some(target.as_str()) {
                        a.highlight = None;
                        a.rebuild_messages();
                    }
                })
            });
        } else if self.ui.get_has_more() {
            self.jump_target = Some((target, 0));
            self.load_older();
        } else {
            self.toast("Tin gốc không còn trong lịch sử".into());
        }
    }

    fn continue_jump(&mut self, target: String, pages: u32, has_more: bool) {
        if self.messages.iter().any(|m| m.id == target) {
            self.jump_target = None;
            let t = target.clone();
            later(move |a| a.jump_to(t));
        } else if has_more && pages < JUMP_PAGES {
            self.jump_target = Some((target, pages + 1));
            let thread = self.current.clone();
            let first = self.messages.first().map(|m| m.id.clone());
            if let (Some(thread), Some(first)) = (thread, first) {
                later(move |a| a.load_history(thread, Some(first)));
            }
        } else {
            self.jump_target = None;
            self.toast("Không tìm thấy tin gốc".into());
        }
    }

    // -- media ----------------------------------------------------------------------------

    pub(crate) fn open_media(&mut self, id: String) {
        let Some(m) = self.messages.iter().find(|m| m.id == id).cloned() else { return };
        let MessageBody::Media { items, .. } = &m.body else { return };
        let Some(info) = items.first().cloned() else { return };
        match info.original {
            MediaState::Expired if self.thumbs.contains_key(&id) && info.kind == MediaKind::Photo => {
                // The thumbnail is all there is: show it.
                self.open_viewer(&m, None);
                return;
            }
            MediaState::Expired => return self.toast("Tệp gốc đã hết hạn trên Zalo, không tải được nữa.".into()),
            MediaState::Failed => return self.toast("Server tải tệp này thất bại.".into()),
            MediaState::Ready => {}
            _ => {
                self.open_when_ready.insert(id.clone());
                self.toast("Đang tải bản gốc về server…".into());
                self.fire(Command::FetchMediaNow { media_id: id }, "Không yêu cầu tải được");
                return;
            }
        }
        if matches!(info.kind, MediaKind::Photo | MediaKind::Gif) {
            self.open_viewer(&m, Some(info));
            return;
        }
        self.save_or_open(id, info, true);
    }

    /// Download the original; open it with the system (desktop) or save it to Downloads.
    pub(crate) fn save_or_open(&mut self, id: String, info: MediaInfo, open: bool) {
        if crate::tg::is_tg(&id) {
            return self.tg_open_file(id, info, open);
        }
        let Some(c) = self.client.clone() else { return };
        self.toast(if open { "Đang mở…" } else { "Đang lưu…" }.into());
        self.rt.spawn(async move {
            match c.media(&id, "original").await {
                Ok(path) => {
                    let res = if open && !cfg!(target_os = "android") {
                        util::open_file(&util::with_extension_for(&path, &info)).map(|_| None)
                    } else {
                        crate::platform::save_to_downloads(&path, &util::display_name(&info), open).map(Some)
                    };
                    on_ui(move |a| match res {
                        Ok(Some(saved)) => a.toast(format!("Đã lưu: {saved}")),
                        Ok(None) => {}
                        Err(e) => a.toast(format!("Không mở được: {e}")),
                    });
                }
                Err(ClientError::Api(ApiError::NotFound)) => on_ui(move |a| {
                    a.open_when_ready.insert(id.clone());
                    a.fire(Command::FetchMediaNow { media_id: id }, "Không yêu cầu tải được");
                }),
                Err(e) => on_ui(move |a| a.toast(format!("Không tải được: {e}"))),
            }
        });
    }

    // -- attachments ----------------------------------------------------------------------

    fn attach(&mut self) {
        if self.current.is_none() {
            return;
        }
        if cfg!(target_os = "android") {
            self.open_gallery();
        } else {
            self.ui.set_sheet("attach".into());
        }
    }

    /// Upload local files and send them to the open conversation.
    /// Send button / Enter: files waiting in the composer first, then the text.
    fn send_composer(&mut self, text: String) {
        if !text.trim().is_empty() && self.send_edit(text.trim()) {
            return;
        }
        let text = if self.feature_on("emoticon") { crate::features::emoticons_to_emoji(&text) } else { text };
        self.ui.set_sticker_suggest(false);
        if let Some(t) = self.current.clone() {
            if self.feature_on("drafts") && self.ext.draft_sent.get(&t).is_some_and(|d| !d.is_empty()) {
                self.ext.draft_sent.insert(t.clone(), String::new());
                self.ext_call("drafts.set", serde_json::json!({ "thread": t, "text": "" }), |_, _| {});
            }
        }
        if !self.staged.is_empty() {
            let files = std::mem::take(&mut self.staged);
            self.rebuild_staged();
            if self.current.as_deref().is_some_and(crate::tg::is_tg) {
                self.tg_send_files(files);
            } else {
                self.send_files(files);
            }
        }
        if !text.trim().is_empty() {
            self.send_text(text);
        }
    }

    /// Ctrl+V: images and files from the clipboard wait above the composer. False: plain text,
    /// let the text box paste it.
    fn paste(&mut self) -> bool {
        #[cfg(not(target_os = "android"))]
        {
            if self.current.is_none() {
                return false;
            }
            let dir = zl_client_core::cache_dir().join("paste");
            match crate::clip::read(&dir) {
                crate::clip::Pasted::Files(files) => {
                    self.staged.extend(files);
                }
                crate::clip::Pasted::Image(path) => self.staged.push(path),
                crate::clip::Pasted::Text => return false,
            }
            self.rebuild_staged();
            true
        }
        #[cfg(target_os = "android")]
        false
    }

    fn unstage(&mut self, i: usize) {
        if i < self.staged.len() {
            self.staged.remove(i);
            self.rebuild_staged();
        }
    }

    fn rebuild_staged(&mut self) {
        let items: Vec<StagedItem> = self
            .staged
            .iter()
            .map(|p| {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let is_image = util::mime_for_name(&name).starts_with("image/");
                let image = if is_image { slint::Image::load_from_path(p).ok() } else { None };
                StagedItem { name: name.into(), is_image: image.is_some(), image: image.unwrap_or_default() }
            })
            .collect();
        self.staged_model.set_vec(items);
    }

    pub(crate) fn send_files(&mut self, paths: Vec<std::path::PathBuf>) {
        // Telegram files go straight to Telegram (file picker, gallery, Ctrl+V, drop).
        if self.current.as_deref().is_some_and(crate::tg::is_tg) {
            return self.tg_send_files(paths);
        }
        let (Some(thread), Some(c)) = (self.current.clone(), self.client.clone()) else { return };
        if paths.is_empty() {
            return;
        }
        self.rt.spawn(async move {
            let total = paths.len();
            let mut ids = Vec::new();
            for (i, p) in paths.iter().enumerate() {
                on_ui(move |a| a.toast(format!("Đang tải lên {}/{}…", i + 1, total)));
                match c.upload(p).await {
                    Ok(id) => ids.push(id),
                    Err(e) => {
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        on_ui(move |a| a.toast(format!("Không tải lên được {name}: {e}")));
                        return;
                    }
                }
            }
            on_ui(move |a| a.toast(format!("Đang gửi {total} tệp…")));
            let res = c.request(Command::SendAttachments { thread, client_msg_id: Uuid::new_v4(), upload_ids: ids }).await;
            on_ui(move |a| match res {
                Ok(_) => a.toast(format!("Đã gửi {total} tệp")),
                Err(e) => a.toast(format!("Gửi tệp thất bại: {e}")),
            });
        });
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn pick_files(&mut self) {
        self.ui.set_sheet("".into());
        let rt = self.rt.clone();
        rt.spawn(async move {
            let Some(files) = rfd::AsyncFileDialog::new().set_title("Chọn ảnh hoặc tệp để gửi").pick_files().await else { return };
            let paths: Vec<std::path::PathBuf> = files.iter().map(|f| f.path().to_path_buf()).collect();
            on_ui(move |a| a.send_files(paths));
        });
    }

    #[cfg(target_os = "android")]
    pub(crate) fn pick_files(&mut self) {
        self.ui.set_sheet("".into());
        self.open_gallery();
    }
}

/// The `@query` being typed at the end of the draft, if any.
fn mention_query(text: &str) -> Option<String> {
    let at = text.rfind('@')?;
    let before_ok = at == 0 || text[..at].ends_with(char::is_whitespace);
    let q = &text[at + 1..];
    (before_ok && q.chars().count() <= 24 && !q.contains('\n') && !q.ends_with(' ')).then(|| q.to_string())
}

#[cfg(test)]
mod tests {
    use super::mention_query;

    #[test]
    fn mention_queries() {
        assert_eq!(mention_query("chào @la").as_deref(), Some("la"));
        assert_eq!(mention_query("@").as_deref(), Some(""));
        assert_eq!(mention_query("mail a@b"), None);
        assert_eq!(mention_query("@Lan "), None);
        assert_eq!(mention_query("không có"), None);
    }
}

/// Nothing to show (a recall stored without its content).
fn is_blank(b: &MessageBody) -> bool {
    match b {
        MessageBody::Text { text, .. } => text.trim().is_empty(),
        MessageBody::Media { caption, items } => caption.is_empty() && items.is_empty(),
        _ => false,
    }
}

/// Same row content (reaction lists are fresh models each time: compare what is in them).
fn same_item(a: &MsgItem, b: &MsgItem) -> bool {
    let chips = |m: &MsgItem| m.reactions.iter().collect::<Vec<ReactionChip>>();
    let strip = |m: &MsgItem| MsgItem { reactions: ModelRc::default(), ..m.clone() };
    strip(a) == strip(b) && chips(a) == chips(b)
}
