//! Protocol v2 actions: conversation management, forwarding, pins, search, contacts, groups,
//! stickers. Zalo is changed first; the server's own copy and the event log follow, so every
//! device sees the change.

use std::time::{Duration, Instant};

use serde_json::Value;
use uuid::Uuid;
use zalo_core::chat::{self, ChatMessage};
use zl_proto::{
    ApiError, Channel, ChannelV4, Contact, Event, GroupSettings, Mention, Message, MsgExtra, MsgRef, Quote, RespData, Sticker, StickerPack,
    ThreadSummary,
};

use crate::send::{internal, ApiResult, Sender};
use crate::zapi;

const CONTACTS_TTL: Duration = Duration::from_secs(600);

impl Sender {
    async fn summary(&self, thread: &str) -> ApiResult<ThreadSummary> {
        let t = thread.to_string();
        self.hub.db.run(move |db| db.thread(&t)).await.map_err(internal)?.ok_or(ApiError::NotFound)
    }

    async fn publish(&self, ev: Event) -> ApiResult<()> {
        self.hub.publish(ev).await.map(|_| ()).map_err(internal)
    }

    async fn publish_thread(&self, thread: &str) -> ApiResult<ThreadSummary> {
        let t = self.summary(thread).await?;
        self.publish(Event::ThreadUpdated(t.clone())).await?;
        Ok(t)
    }

    async fn set_flag(&self, thread: &str, flag: &'static str, value: bool) -> ApiResult<bool> {
        let t = thread.to_string();
        self.hub.db.run(move |db| db.set_thread_flag(&t, flag, value)).await.map_err(internal)
    }

    // -- conversations ---------------------------------------------------------------------

    pub async fn set_pinned(&self, thread: String, pinned: bool) -> ApiResult<RespData> {
        self.ensure_online()?;
        let is_group = self.is_group(&thread).await?;
        let session = self.account.session().await;
        chat::update_pinned_conversation(&session, &thread, is_group, pinned).await.map_err(|e| self.zalo(e))?;
        self.set_flag(&thread, "pinned", pinned).await?;
        self.publish_thread(&thread).await?;
        Ok(RespData::Ok)
    }

    pub async fn set_muted(&self, thread: String, muted: bool, duration_s: u32) -> ApiResult<RespData> {
        self.ensure_online()?;
        let is_group = self.is_group(&thread).await?;
        let session = self.account.session().await;
        let duration = if duration_s == 0 { -1 } else { i64::from(duration_s) };
        chat::set_mute_conversation(&session, &thread, is_group, duration, muted).await.map_err(|e| self.zalo(e))?;
        self.set_flag(&thread, "muted", muted).await?;
        self.publish_thread(&thread).await?;
        Ok(RespData::Ok)
    }

    pub async fn set_archived(&self, thread: String, archived: bool) -> ApiResult<RespData> {
        self.summary(&thread).await?;
        if self.set_flag(&thread, "archived", archived).await? {
            self.publish(Event::ArchivedChanged { thread, archived }).await?;
        }
        Ok(RespData::Ok)
    }

    pub async fn list_archived(&self) -> ApiResult<RespData> {
        let ids = self.hub.db.run(|db| db.archived_threads()).await.map_err(internal)?;
        Ok(RespData::ThreadIds(ids))
    }

    /// v9: our own name and avatar (from the login; fetched from Zalo once if missing).
    pub async fn my_profile(&self) -> ApiResult<RespData> {
        let shared = self.account.shared_session();
        let mut s = shared.lock().await;
        if s.login.as_ref().is_some_and(|l| l.avatar.trim().is_empty()) {
            let _ = s.sync_profile_me().await;
        }
        let Some(l) = s.login.as_ref() else { return Err(ApiError::NotSignedIn) };
        let avatar = Some(l.avatar.trim().to_string()).filter(|a| a.starts_with("http"));
        Ok(RespData::Contact(Contact { id: l.uin.clone(), name: l.display_name.clone(), avatar, is_group: false, members: 0 }))
    }

    // -- polls (v8) -------------------------------------------------------------------------

    async fn poll_now(&self, poll_id: i64) -> ApiResult<RespData> {
        let session = self.account.session().await;
        let me = session.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
        let v = zapi::poll_detail(&session, poll_id).await.map_err(|e| self.zalo(e))?;
        Ok(RespData::Poll(zapi::parse_poll(&v, &me)))
    }

    pub async fn poll_detail(&self, poll_id: i64) -> ApiResult<RespData> {
        self.ensure_online()?;
        self.poll_now(poll_id).await
    }

    pub async fn poll_vote(&self, poll_id: i64, option_ids: Vec<i64>) -> ApiResult<RespData> {
        self.ensure_online()?;
        let session = self.account.session().await;
        zapi::poll_vote(&session, poll_id, &option_ids).await.map_err(|e| self.zalo(e))?;
        self.poll_now(poll_id).await
    }

    pub async fn poll_add_options(&self, poll_id: i64, options: Vec<String>) -> ApiResult<RespData> {
        self.ensure_online()?;
        let options: Vec<String> = options.into_iter().map(|o| o.trim().to_string()).filter(|o| !o.is_empty()).collect();
        let session = self.account.session().await;
        zapi::poll_add_options(&session, poll_id, &options).await.map_err(|e| self.zalo(e))?;
        self.poll_now(poll_id).await
    }

    pub async fn poll_end(&self, poll_id: i64) -> ApiResult<RespData> {
        self.ensure_online()?;
        let session = self.account.session().await;
        zapi::poll_end(&session, poll_id).await.map_err(|e| self.zalo(e))?;
        self.poll_now(poll_id).await
    }

    pub async fn poll_create(&self, group: String, mut poll: zl_proto::NewPoll) -> ApiResult<RespData> {
        self.ensure_online()?;
        poll.question = poll.question.trim().to_string();
        poll.options = poll.options.into_iter().map(|o| o.trim().to_string()).filter(|o| !o.is_empty()).collect();
        if poll.question.is_empty() || poll.options.len() < 2 {
            return Err(ApiError::Internal("cần câu hỏi và ít nhất 2 lựa chọn".into()));
        }
        let session = self.account.session().await;
        let v = zapi::poll_create(&session, &group, &poll).await.map_err(|e| self.zalo(e))?;
        let me = session.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
        Ok(RespData::Poll(zapi::parse_poll(&v, &me)))
    }

    /// v6: the stored upstream message, converted again (a recall only blanks our `proto` copy).
    pub async fn recalled_original(&self, msg: MsgRef) -> ApiResult<RespData> {
        let stored = self.stored(&msg.msg_id).await?;
        let mut m = crate::convert::message(&msg.thread, &stored);
        m.recalled = true;
        Ok(RespData::Messages(vec![m]))
    }

    // -- channels (v4): the server only stores them, as JSON in `settings` --------------------

    async fn stored_channels(&self) -> ApiResult<Vec<Channel>> {
        let raw = self.hub.db.run(|db| db.setting(CHANNELS_KEY)).await.map_err(internal)?;
        Ok(raw.and_then(|r| serde_json::from_str::<Vec<Channel>>(&r).ok()).unwrap_or_default())
    }

    pub async fn list_channels(&self) -> ApiResult<RespData> {
        Ok(RespData::Channels(self.stored_channels().await?.iter().map(Channel::v4).collect()))
    }

    pub async fn list_channels_full(&self) -> ApiResult<RespData> {
        Ok(RespData::ChannelsFull(self.stored_channels().await?))
    }

    /// From a v4 client: keep the options of the channels it sends back.
    pub async fn save_channels(&self, list: Vec<ChannelV4>) -> ApiResult<RespData> {
        let old = self.stored_channels().await?;
        let list = list
            .into_iter()
            .map(|c| {
                let prev = old.iter().find(|o| o.id == c.id);
                Channel {
                    groups_first: prev.is_some_and(|p| p.groups_first),
                    pinned: prev.map(|p| p.pinned.clone()).unwrap_or_default(),
                    id: c.id,
                    name: c.name,
                    threads: c.threads,
                }
            })
            .collect();
        self.save_channels_full(list).await
    }

    pub async fn save_channels_full(&self, list: Vec<Channel>) -> ApiResult<RespData> {
        let list = clean_channels(list);
        let json = serde_json::to_string(&list).map_err(|e| internal(e.into()))?;
        self.hub.db.run(move |db| db.set_setting(CHANNELS_KEY, &json)).await.map_err(internal)?;
        // Each client only gets the one its protocol knows (`Event::known_to`).
        self.publish(Event::ChannelsChanged(list.iter().map(Channel::v4).collect())).await?;
        self.publish(Event::ChannelsUpdated(list)).await?;
        Ok(RespData::Ok)
    }

    pub async fn mark_unread(&self, thread: String) -> ApiResult<RespData> {
        self.ensure_online()?;
        let is_group = self.is_group(&thread).await?;
        let session = self.account.session().await;
        chat::set_unread_mark(&session, &thread, is_group, true).await.map_err(|e| self.zalo(e))?;
        let t = thread.clone();
        self.hub.db.run(move |db| db.set_unread(&t, 1)).await.map_err(internal)?;
        self.publish_thread(&thread).await?;
        Ok(RespData::Ok)
    }

    pub async fn delete_thread(&self, thread: String) -> ApiResult<RespData> {
        self.ensure_online()?;
        let is_group = self.is_group(&thread).await?;
        // Zalo addresses "everything up to" by the newest message's client id.
        let t = thread.clone();
        let (last, _) = self.hub.db.run(move |db| db.history(&t, None, 1)).await.map_err(internal)?;
        let cli = match last.first() {
            Some(m) => self.stored(&m.id).await.ok().map(|c| client_id_of(&c)).unwrap_or_default(),
            None => String::new(),
        };
        let session = self.account.session().await;
        chat::delete_conversation(&session, &thread, is_group, &cli).await.map_err(|e| self.zalo(e))?;
        self.set_flag(&thread, "hidden", true).await?;
        self.publish(Event::ThreadRemoved { thread }).await?;
        Ok(RespData::Ok)
    }

    pub async fn open_thread(&self, id: String, is_group: bool, name: String) -> ApiResult<RespData> {
        let (i, n) = (id.clone(), name.clone());
        let avatar = self.contact_avatar(&id).await;
        self.hub.db.run(move |db| db.ensure_thread(&i, &n, is_group, avatar.as_deref())).await.map_err(internal)?;
        Ok(RespData::Thread(self.publish_thread(&id).await?))
    }

    async fn contact_avatar(&self, id: &str) -> Option<String> {
        let cache = self.contacts.lock().await;
        let (_, friends, groups) = cache.as_ref()?;
        friends.iter().chain(groups.iter()).find(|c| c.id == id).and_then(|c| c.avatar.clone())
    }

    // -- messages --------------------------------------------------------------------------

    pub async fn forward(&self, msg: MsgRef, to: Vec<String>, client_msg_id: Uuid) -> ApiResult<RespData> {
        if to.is_empty() || to.len() > 20 {
            return Err(ApiError::Internal("chọn 1–20 nơi nhận".into()));
        }
        self.ensure_online()?;
        let original = self.stored(&msg.msg_id).await?;
        let _turn = self.queue.lock().await;
        let mut last = String::new();
        for (i, target) in to.iter().enumerate() {
            let key = format!("{client_msg_id}#{i}");
            if let Some(id) = self.already_sent(&key).await? {
                last = id;
                continue;
            }
            let is_group = self.is_group(target).await?;
            let session = self.account.session().await;
            let resp = chat::forward_message(&session, target, is_group, &original).await.map_err(|e| self.zalo(e))?;
            // Without an id from Zalo the WebSocket echo brings the copy in.
            if let Some(id) = crate::send::extract_msg_id(&resp) {
                let copy = ChatMessage {
                    id,
                    client_message_id: key.clone(),
                    is_outgoing: true,
                    ts: 0,
                    reactions: vec![],
                    reaction_summaries: vec![],
                    reply_to_id: None,
                    is_pinned: false,
                    ..original.clone()
                };
                last = self.record_own(&key, target, is_group, copy).await?;
            }
        }
        Ok(RespData::Sent { client_msg_id, msg_id: last })
    }

    pub async fn delete_for_me(&self, msg: MsgRef) -> ApiResult<RespData> {
        self.ensure_online()?;
        let is_group = self.is_group(&msg.thread).await?;
        let original = self.stored(&msg.msg_id).await?;
        let session = self.account.session().await;
        chat::delete_message_for_me(&session, &msg.thread, is_group, &original).await.map_err(|e| self.zalo(e))?;
        let id = msg.msg_id.clone();
        self.hub.db.run(move |db| db.delete_for_me(&id)).await.map_err(internal)?;
        self.publish(Event::MessageDeleted(msg)).await?;
        Ok(RespData::Ok)
    }

    pub async fn pin_message(&self, msg: MsgRef, pinned: bool) -> ApiResult<RespData> {
        self.ensure_online()?;
        let is_group = self.is_group(&msg.thread).await?;
        let original = self.stored(&msg.msg_id).await?;
        let session = self.account.session().await;
        if pinned {
            chat::pin_message(&session, &msg.thread, is_group, &original).await.map_err(|e| self.zalo(e))?;
        } else {
            let topics = chat::list_board_topics(&session, &msg.thread, is_group).await.map_err(|e| self.zalo(e))?;
            let ids = message_ids(&original);
            let topic = topics
                .iter()
                .find(|t| t.msg_ids.iter().any(|m| ids.contains(m)))
                .ok_or_else(|| ApiError::Internal("không tìm thấy tin đã ghim trên Zalo".into()))?;
            chat::unpin_message(&session, &msg.thread, is_group, &topic.id).await.map_err(|e| self.zalo(e))?;
        }
        self.publish(Event::PinsChanged { thread: msg.thread }).await?;
        Ok(RespData::Ok)
    }

    pub async fn list_pinned(&self, thread: String) -> ApiResult<RespData> {
        self.ensure_online()?;
        let is_group = self.is_group(&thread).await?;
        let session = self.account.session().await;
        let topics = chat::list_board_topics(&session, &thread, is_group).await.map_err(|e| self.zalo(e))?;
        let wanted: Vec<String> = topics.into_iter().flat_map(|t| t.msg_ids).collect();
        let messages = self
            .hub
            .db
            .run(move |db| {
                let mut out: Vec<Message> = Vec::new();
                for id in &wanted {
                    if let Some(m) = db.message_proto(id)? {
                        if !out.iter().any(|x| x.id == m.id) {
                            out.push(m);
                        }
                    }
                }
                Ok(out)
            })
            .await
            .map_err(internal)?;
        Ok(RespData::Messages(messages))
    }

    pub async fn search(&self, query: String, thread: Option<String>, limit: u16) -> ApiResult<RespData> {
        let limit = usize::from(limit.clamp(1, 200));
        let found = self.hub.db.run(move |db| db.search(&query, thread.as_deref(), limit)).await.map_err(internal)?;
        Ok(RespData::Messages(found))
    }

    pub async fn extras(&self, msg_ids: Vec<String>) -> ApiResult<RespData> {
        let ids: Vec<String> = msg_ids.into_iter().take(500).collect();
        let rows = self
            .hub
            .db
            .run(move |db| {
                let mut out = Vec::new();
                for id in ids {
                    if let Some(json) = db.chat_json(&id)? {
                        out.push((id, json));
                    }
                }
                Ok(out)
            })
            .await
            .map_err(internal)?;
        let extras = rows
            .into_iter()
            .filter_map(|(id, json)| serde_json::from_str::<ChatMessage>(&json).ok().map(|m| extra_of(id, &m)))
            .collect();
        Ok(RespData::Extras(extras))
    }

    // -- contacts --------------------------------------------------------------------------

    async fn contacts(&self, refresh: bool) -> ApiResult<(Vec<Contact>, Vec<Contact>)> {
        let mut cache = self.contacts.lock().await;
        if let Some((at, f, g)) = cache.as_ref() {
            if !refresh && at.elapsed() < CONTACTS_TTL {
                return Ok((f.clone(), g.clone()));
            }
        }
        self.ensure_online()?;
        let session = self.account.session().await;
        let friends = chat::get_friends(&session).await.map_err(|e| self.zalo(e))?;
        let groups = chat::get_groups(&session).await.map_err(|e| self.zalo(e))?;
        let to_contact = |t: &chat::Thread| Contact {
            id: t.id.trim_start_matches('g').to_string(),
            name: t.name.clone(),
            avatar: t.avatar.clone().filter(|a| a.starts_with("http")),
            is_group: t.is_group,
            members: t
                .preview
                .split_whitespace()
                .find_map(|w| w.parse().ok())
                .filter(|_| t.is_group)
                .unwrap_or(0),
        };
        let mut f: Vec<Contact> = friends.iter().map(to_contact).collect();
        let mut g: Vec<Contact> = groups.iter().map(|t| Contact { is_group: true, ..to_contact(t) }).collect();
        f.sort_by_key(|c| zl_proto::fold(&c.name));
        g.sort_by_key(|c| zl_proto::fold(&c.name));
        // Fill in avatars the thread list does not have yet.
        let known: Vec<(String, Option<String>)> =
            f.iter().chain(g.iter()).map(|c| (c.id.clone(), c.avatar.clone())).collect();
        let _ = self
            .hub
            .db
            .run(move |db| {
                for (id, avatar) in known {
                    db.set_thread_profile(&id, None, avatar.as_deref())?;
                }
                Ok(())
            })
            .await;
        *cache = Some((Instant::now(), f.clone(), g.clone()));
        Ok((f, g))
    }

    pub async fn list_contacts(&self) -> ApiResult<RespData> {
        let (mut friends, groups) = self.contacts(false).await?;
        let aliases = self.hub.db.run(|db| db.aliases()).await.unwrap_or_default();
        for f in &mut friends {
            if let Some(a) = aliases.get(&f.id) {
                f.name = a.clone();
            }
        }
        friends.sort_by_key(|f| f.name.to_lowercase());
        Ok(RespData::Contacts { friends, groups })
    }

    pub async fn find_user(&self, phone: String) -> ApiResult<RespData> {
        self.ensure_online()?;
        let session = self.account.session().await;
        let r = chat::find_user_by_phone(&session, &phone).await.map_err(|e| self.zalo(e))?;
        if r.user_id.is_empty() {
            return Err(ApiError::NotFound);
        }
        let name = if r.display_name.is_empty() { r.zalo_name } else { r.display_name };
        Ok(RespData::Contact(Contact {
            id: r.user_id,
            name,
            avatar: Some(r.avatar).filter(|a| a.starts_with("http")),
            is_group: false,
            members: 0,
        }))
    }

    // -- groups ----------------------------------------------------------------------------

    pub async fn group_info(&self, group: String) -> ApiResult<RespData> {
        self.ensure_online()?;
        let session = self.account.session().await;
        let mut detail = zapi::group_detail(&session, &group).await.map_err(|e| self.zalo(e))?;
        // Members show by the nickname the user gave them, like in Zalo.
        let aliases = self.hub.db.run(|db| db.aliases()).await.unwrap_or_default();
        for m in &mut detail.members {
            if let Some(a) = aliases.get(&m.uid) {
                m.name = a.clone();
            }
        }
        // Keep the thread list's name and avatar in step.
        let (id, name, avatar) = (detail.id.clone(), detail.name.clone(), detail.avatar.clone());
        let changed = self
            .hub
            .db
            .run(move |db| db.set_thread_profile(&id, Some(&name), avatar.as_deref()))
            .await
            .map_err(internal)?;
        if changed {
            let _ = self.publish_thread(&detail.id).await;
        }
        Ok(RespData::Group(detail))
    }

    pub async fn create_group(&self, name: String, members: Vec<String>) -> ApiResult<RespData> {
        self.ensure_online()?;
        let session = self.account.session().await;
        let id = zapi::create_group(&session, name.trim(), &members).await.map_err(|e| self.zalo(e))?;
        let (i, n) = (id.clone(), if name.trim().is_empty() { "Nhóm mới".to_string() } else { name.trim().to_string() });
        self.hub.db.run(move |db| db.ensure_thread(&i, &n, true, None)).await.map_err(internal)?;
        *self.contacts.lock().await = None;
        Ok(RespData::Thread(self.publish_thread(&id).await?))
    }

    /// Run a group change, then tell every device to reload the group.
    async fn group_change<F, Fut>(&self, group: &str, f: F) -> ApiResult<RespData>
    where
        F: FnOnce(zalo_core::session::Session) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<Value>>,
    {
        self.ensure_online()?;
        let session = self.account.session().await;
        f(session).await.map_err(|e| self.zalo(e))?;
        self.publish(Event::GroupChanged { group: group.to_string() }).await?;
        Ok(RespData::Ok)
    }

    pub async fn add_members(&self, group: String, users: Vec<String>) -> ApiResult<RespData> {
        let g = group.clone();
        self.group_change(&group, |s| async move { zapi::add_members(&s, &g, &users).await }).await
    }

    pub async fn remove_members(&self, group: String, users: Vec<String>) -> ApiResult<RespData> {
        let g = group.clone();
        self.group_change(&group, |s| async move { zapi::remove_members(&s, &g, &users).await }).await
    }

    pub async fn set_admins(&self, group: String, users: Vec<String>, admin: bool) -> ApiResult<RespData> {
        let g = group.clone();
        self.group_change(&group, |s| async move { zapi::set_admins(&s, &g, &users, admin).await }).await
    }

    pub async fn transfer_owner(&self, group: String, user: String) -> ApiResult<RespData> {
        let g = group.clone();
        self.group_change(&group, |s| async move { zapi::transfer_owner(&s, &g, &user).await }).await
    }

    pub async fn update_group_settings(&self, group: String, settings: GroupSettings) -> ApiResult<RespData> {
        let g = group.clone();
        self.group_change(&group, |s| async move { zapi::update_settings(&s, &g, &settings).await }).await
    }

    pub async fn rename_group(&self, group: String, name: String) -> ApiResult<RespData> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(ApiError::Internal("tên nhóm trống".into()));
        }
        let (g, n) = (group.clone(), name.clone());
        let resp = self.group_change(&group, |s| async move { zapi::rename_group(&s, &g, &n).await }).await?;
        let g = group.clone();
        self.hub.db.run(move |db| db.set_thread_profile(&g, Some(&name), None)).await.map_err(internal)?;
        let _ = self.publish_thread(&group).await;
        Ok(resp)
    }

    pub async fn set_group_link(&self, group: String, enabled: bool) -> ApiResult<RespData> {
        self.ensure_online()?;
        let session = self.account.session().await;
        let link = zapi::set_group_link(&session, &group, enabled).await.map_err(|e| self.zalo(e))?;
        self.publish(Event::GroupChanged { group }).await?;
        Ok(RespData::Link(link))
    }

    pub async fn leave_group(&self, group: String, disband: bool) -> ApiResult<RespData> {
        self.ensure_online()?;
        let session = self.account.session().await;
        let res = if disband {
            zapi::disband_group(&session, &group).await
        } else {
            chat::leave_group(&session, &group, false).await
        };
        res.map_err(|e| self.zalo(e))?;
        let _ = self.set_flag(&group, "hidden", true).await;
        *self.contacts.lock().await = None;
        self.publish(Event::ThreadRemoved { thread: group }).await?;
        Ok(RespData::Ok)
    }

    // -- stickers --------------------------------------------------------------------------

    pub async fn sticker_packs(&self) -> ApiResult<RespData> {
        self.ensure_online()?;
        let session = self.account.session().await;
        let packs = chat::fetch_sticker_store_packs(&session).await.map_err(|e| self.zalo(e))?;
        let mut out = vec![StickerPack { cate_id: 0, name: "Cơ bản".into(), icon: Some(zl_proto::sticker_url(1, 0)) }];
        out.extend(packs.into_iter().take(60).map(|p| StickerPack {
            cate_id: p.id,
            name: p.name,
            icon: Some(p.icon_url).filter(|u| u.starts_with("http")),
        }));
        Ok(RespData::StickerPacks(out))
    }

    pub async fn stickers(&self, cate_id: u64, keyword: Option<String>) -> ApiResult<RespData> {
        self.ensure_online()?;
        let session = self.account.session().await;
        let items = match keyword.filter(|k| !k.trim().is_empty()) {
            Some(k) => chat::search_stickers_by_keyword(&session, k.trim()).await,
            None => chat::fetch_sticker_pack_items(&session, cate_id, "").await,
        }
        .map_err(|e| self.zalo(e))?;
        Ok(RespData::Stickers(
            items.into_iter().map(|i| Sticker { sticker_id: i.sticker_id, cate_id: i.cate_id }).collect(),
        ))
    }
}

/// `cliMsgId` of a stored message (Zalo addresses some actions by it).
fn client_id_of(m: &ChatMessage) -> String {
    m.wire_ref
        .client_id
        .as_ref()
        .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))
        .unwrap_or_else(|| m.client_message_id.clone())
}

fn message_ids(m: &ChatMessage) -> Vec<String> {
    let mut ids = vec![m.id.clone(), client_id_of(m)];
    if let Some(v) = m.wire_ref.server_id.as_ref() {
        ids.extend(v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string())));
    }
    ids.retain(|i| !i.is_empty());
    ids
}

fn value_str(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn extra_of(id: String, m: &ChatMessage) -> MsgExtra {
    let fields = &m.wire_ref.fields;
    let sender_uid = value_str(m.wire_ref.sender.as_ref())
        .or_else(|| value_str(fields.get("uidFrom")))
        .unwrap_or_default();
    let quote = m.reply_to_id.as_ref().filter(|q| !q.is_empty()).map(|q| Quote {
        msg_id: q.clone(),
        sender_name: m.reply_to_sender.clone().unwrap_or_default(),
        text: m.reply_to_text.clone().unwrap_or_default(),
    });
    let mentions = fields
        .get("mentions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|x| {
                    Some(Mention {
                        user: value_str(x.get("uid"))?,
                        pos: x.get("pos")?.as_u64()? as u32,
                        len: x.get("len")?.as_u64()? as u32,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    MsgExtra { id, sender_uid, quote, mentions, pinned: m.is_pinned }
}

const CHANNELS_KEY: &str = "channels";

/// Drop nameless/duplicate channels and repeated threads; cap the sizes.
fn clean_channels(list: Vec<Channel>) -> Vec<Channel> {
    let mut seen = std::collections::HashSet::new();
    list.into_iter()
        .filter_map(|mut c| {
            c.id = c.id.trim().chars().take(64).collect();
            c.name = c.name.trim().chars().take(64).collect();
            if c.id.is_empty() || c.name.is_empty() || !seen.insert(c.id.clone()) {
                return None;
            }
            let mut t = std::collections::HashSet::new();
            c.threads.retain(|x| !x.is_empty() && t.insert(x.clone()));
            c.threads.truncate(500);
            let threads = c.threads.clone();
            let mut p = std::collections::HashSet::new();
            c.pinned.retain(|x| threads.contains(x) && p.insert(x.clone()));
            Some(c)
        })
        .take(100)
        .collect()
}

#[cfg(test)]
mod channel_tests {
    use super::*;

    #[test]
    fn cleans_channels() {
        let ch = |id: &str, name: &str, t: &[&str]| Channel { id: id.into(), name: name.into(), threads: t.iter().map(|x| x.to_string()).collect(), ..Default::default() };
        let mut a = ch("a", " Việc ", &["1", "2", "1", ""]);
        a.pinned = vec!["2".into(), "9".into(), "2".into()];
        let out = clean_channels(vec![a, ch("a", "Trùng", &[]), ch("b", "  ", &[]), ch("c", "Nhà", &[])]);
        let mut want = ch("a", "Việc", &["1", "2"]);
        want.pinned = vec!["2".into()];
        assert_eq!(out, vec![want, ch("c", "Nhà", &[])]);
    }
}
