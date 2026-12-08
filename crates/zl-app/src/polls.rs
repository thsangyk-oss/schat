//! Group polls: the poll page (results, voting, adding options, closing) and creating a poll.
//! Poll events arrive as messages with a `PollRef` body (chat.rs draws them as a card or a
//! notice); everything else goes through the v8 poll commands.

use std::rc::Rc;

use slint::{Model, ModelRc, SharedString, VecModel};
use zl_client_core::zl_proto::{Command, NewPoll, PollDetail, RespData};

use crate::{util, App, DialogAction, PollOptionItem};

pub(crate) struct PollUi {
    pub current: Option<PollDetail>,
    /// Ticked on screen.
    pub selected: Vec<i64>,
    pub options_model: Rc<VecModel<PollOptionItem>>,
    /// New poll page: the option texts as typed.
    pub new_options: Vec<String>,
    pub new_model: Rc<VecModel<SharedString>>,
}

impl PollUi {
    pub fn new(ui: &crate::AppWindow) -> Self {
        let options_model = Rc::new(VecModel::default());
        let new_model = Rc::new(VecModel::default());
        ui.set_poll_options(ModelRc::from(options_model.clone()));
        ui.set_poll_new_options(ModelRc::from(new_model.clone()));
        Self { current: None, selected: Vec::new(), options_model, new_options: Vec::new(), new_model }
    }
}

impl App {
    /// A poll card / notice was tapped.
    pub(crate) fn open_poll(&mut self, id: &str) {
        let Ok(poll_id) = id.parse::<i64>() else { return };
        self.ui.set_sheet("".into());
        if self.polls.current.as_ref().map(|p| p.poll_id) != Some(poll_id) {
            self.polls.current = None;
            self.polls.selected.clear();
            self.polls.options_model.set_vec(Vec::new());
            self.ui.set_poll_question("".into());
            self.ui.set_poll_meta("".into());
        }
        self.ui.set_panel("poll".into());
        self.reload_poll(poll_id);
    }

    fn reload_poll(&mut self, poll_id: i64) {
        self.ui.set_poll_busy(true);
        self.req(Command::PollDetail { poll_id }, move |a, res| {
            a.ui.set_poll_busy(false);
            match res {
                Ok(RespData::Poll(p)) => a.show_poll(p, true),
                Ok(_) => {}
                Err(e) => a.toast(format!("Không tải được bình chọn: {e}")),
            }
        });
    }

    /// `reset_choice`: take my server-side votes as the ticks (otherwise keep what is ticked).
    fn show_poll(&mut self, p: PollDetail, reset_choice: bool) {
        if reset_choice || self.polls.current.as_ref().map(|c| c.poll_id) != Some(p.poll_id) {
            self.polls.selected = p.options.iter().filter(|o| o.mine).map(|o| o.option_id).collect();
        }
        self.polls.current = Some(p);
        self.rebuild_poll();
    }

    fn rebuild_poll(&mut self) {
        let Some(p) = self.polls.current.clone() else { return };
        let total: u32 = p.options.iter().map(|o| o.votes).sum::<u32>().max(1);
        let name = |uid: &str| -> String {
            if uid == self.account_uin {
                return "Bạn".into();
            }
            self.group
                .as_ref()
                .and_then(|g| g.members.iter().find(|m| m.uid == uid))
                .map(|m| util::first_name(&m.name))
                .unwrap_or_default()
        };
        let items: Vec<PollOptionItem> = p
            .options
            .iter()
            .map(|o| {
                let voters = if p.anonymous {
                    String::new()
                } else {
                    let names: Vec<String> = o.voter_ids.iter().map(|u| name(u)).filter(|n| !n.is_empty()).collect();
                    match names.len() {
                        0 => String::new(),
                        1..=3 => names.join(", "),
                        n => format!("{} và {} người khác", names[..2].join(", "), n - 2),
                    }
                };
                PollOptionItem {
                    id: o.option_id.to_string().into(),
                    content: o.content.clone().into(),
                    votes: o.votes as i32,
                    share: o.votes as f32 / total as f32,
                    mine: o.mine,
                    selected: self.polls.selected.contains(&o.option_id),
                    voters: voters.into(),
                }
            })
            .collect();
        let same = self.polls.options_model.row_count() == items.len()
            && items.iter().enumerate().all(|(i, it)| self.polls.options_model.row_data(i).as_ref() == Some(it));
        if !same {
            self.polls.options_model.set_vec(items);
        }
        let mut meta = vec![format!("{} người đã bình chọn", p.voters)];
        if p.multi_choice {
            meta.push("chọn nhiều phương án".into());
        }
        if p.anonymous {
            meta.push("ẩn danh".into());
        }
        if p.expires_at_ms > 0 {
            meta.push(format!("hết hạn {} {}", util::short_time(p.expires_at_ms), util::clock(p.expires_at_ms)));
        }
        let mut mine: Vec<i64> = p.options.iter().filter(|o| o.mine).map(|o| o.option_id).collect();
        let mut sel = self.polls.selected.clone();
        mine.sort_unstable();
        sel.sort_unstable();
        let role = self.ui.get_my_role();
        self.ui.set_poll_question(p.question.clone().into());
        self.ui.set_poll_meta(meta.join(" · ").into());
        self.ui.set_poll_multi(p.multi_choice);
        self.ui.set_poll_closed(p.closed);
        self.ui.set_poll_can_add(p.allow_add_option && !p.closed);
        self.ui.set_poll_can_end(!p.closed && (p.creator == self.account_uin || role == "owner" || role == "admin"));
        self.ui.set_poll_changed(mine != sel);
    }

    /// A poll event arrived: refresh the open poll page if it is that poll.
    pub(crate) fn poll_event(&mut self, poll_id: i64) {
        if self.ui.get_panel() == "poll" && self.polls.current.as_ref().is_some_and(|p| p.poll_id == poll_id) && !self.ui.get_poll_busy() {
            let id = poll_id;
            self.req(Command::PollDetail { poll_id: id }, |a, res| {
                if let Ok(RespData::Poll(p)) = res {
                    a.show_poll(p, false);
                }
            });
        }
    }

    pub(crate) fn poll_action(&mut self, kind: &str, arg: String) {
        match kind {
            "poll-toggle" => {
                let Ok(id) = arg.parse::<i64>() else { return };
                let multi = self.polls.current.as_ref().is_some_and(|p| p.multi_choice);
                if multi {
                    if let Some(i) = self.polls.selected.iter().position(|x| *x == id) {
                        self.polls.selected.remove(i);
                    } else {
                        self.polls.selected.push(id);
                    }
                } else {
                    self.polls.selected = vec![id];
                }
                self.rebuild_poll();
            }
            "poll-submit" => {
                let Some(p) = &self.polls.current else { return };
                let (poll_id, option_ids) = (p.poll_id, self.polls.selected.clone());
                self.ui.set_poll_busy(true);
                self.req(Command::PollVote { poll_id, option_ids }, |a, res| {
                    a.ui.set_poll_busy(false);
                    match res {
                        Ok(RespData::Poll(p)) => {
                            a.show_poll(p, true);
                            a.toast("Đã bình chọn".into());
                        }
                        Ok(_) => {}
                        Err(e) => a.toast(format!("Không bình chọn được: {e}")),
                    }
                });
            }
            "poll-add" => {
                let Some(p) = &self.polls.current else { return };
                let id = p.poll_id;
                self.ui.set_dialog_input("".into());
                self.ui.set_dialog_placeholder("Phương án mới".into());
                self.open_dialog(DialogAction::PollAddOption(id), "prompt", "Thêm lựa chọn", "", "Thêm", false);
            }
            "poll-end" => {
                let Some(p) = &self.polls.current else { return };
                let id = p.poll_id;
                self.confirm(DialogAction::PollEnd(id), "Khóa bình chọn?", "Mọi người sẽ không bình chọn thêm được nữa.", "Khóa", true);
            }
            "poll-new" => {
                self.ui.set_sheet("".into());
                self.polls.new_options = vec![String::new(), String::new()];
                self.polls.new_model.set_vec(vec![SharedString::new(), SharedString::new()]);
                self.ui.set_poll_new_question("".into());
                self.ui.set_poll_new_multi(true);
                self.ui.set_poll_new_add(true);
                self.ui.set_poll_new_anon(false);
                self.ui.set_poll_new_pin(false);
                self.ui.set_panel("poll-new".into());
            }
            "poll-create" => self.create_poll(),
            _ => {}
        }
    }

    /// The create page: option `i` was typed (i == count: add an empty one).
    pub(crate) fn poll_new_option(&mut self, i: usize, text: String) {
        if i >= self.polls.new_options.len() {
            if self.polls.new_options.len() < 30 {
                self.polls.new_options.push(String::new());
                self.polls.new_model.push(SharedString::new());
            }
            return;
        }
        // Only remember it: rewriting the model row would reset the field being typed in.
        self.polls.new_options[i] = text;
    }

    fn create_poll(&mut self) {
        let Some(group) = self.current.clone() else { return };
        let question = self.ui.get_poll_new_question().trim().to_string();
        let options: Vec<String> = self.polls.new_options.iter().map(|o| o.trim().to_string()).filter(|o| !o.is_empty()).collect();
        if question.is_empty() {
            self.toast("Nhập câu hỏi bình chọn".into());
            return;
        }
        if options.len() < 2 {
            self.toast("Cần ít nhất 2 lựa chọn".into());
            return;
        }
        let poll = NewPoll {
            question,
            options,
            multi_choice: self.ui.get_poll_new_multi(),
            allow_add_option: self.ui.get_poll_new_add(),
            anonymous: self.ui.get_poll_new_anon(),
            hide_preview: false,
            expires_at_ms: 0,
            pin: self.ui.get_poll_new_pin(),
        };
        self.ui.set_poll_busy(true);
        self.req(Command::PollCreate { group, poll }, |a, res| {
            a.ui.set_poll_busy(false);
            match res {
                Ok(_) => {
                    a.ui.set_panel("".into());
                    a.toast("Đã tạo bình chọn".into());
                }
                Err(e) => a.toast(format!("Không tạo được bình chọn: {e}")),
            }
        });
    }

    pub(crate) fn poll_dialog_ok(&mut self, action: DialogAction, input: String) {
        match action {
            DialogAction::PollAddOption(poll_id) if !input.is_empty() => {
                self.ui.set_poll_busy(true);
                self.req(Command::PollAddOptions { poll_id, options: vec![input] }, |a, res| {
                    a.ui.set_poll_busy(false);
                    match res {
                        Ok(RespData::Poll(p)) => a.show_poll(p, false),
                        Ok(_) => {}
                        Err(e) => a.toast(format!("Không thêm được lựa chọn: {e}")),
                    }
                });
            }
            DialogAction::PollEnd(poll_id) => {
                self.ui.set_poll_busy(true);
                self.req(Command::PollEnd { poll_id }, |a, res| {
                    a.ui.set_poll_busy(false);
                    match res {
                        Ok(RespData::Poll(p)) => {
                            a.show_poll(p, true);
                            a.toast("Đã khóa bình chọn".into());
                        }
                        Ok(_) => {}
                        Err(e) => a.toast(format!("Không khóa được: {e}")),
                    }
                });
            }
            _ => {}
        }
    }
}
