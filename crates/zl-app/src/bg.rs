//! Android: the connection outlives the screen. The client (and its Tokio runtime) live for the
//! whole process; the UI attaches to it while an activity is open and detaches when it closes.
//! Without a UI, new messages and calls become system notifications here. The process is kept
//! alive by the `dev.zlsv.KeepAlive` foreground service, which also starts the connection on its
//! own (`nativeStart`) when Android restarts the process with no activity.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use zl_client_core::zl_proto::{AccountInfo, CallPhase, Command, Event, Message, MessageBody, PollRef, RespData, ThreadSummary};
use zl_client_core::{Client, ClientConfig, ConnState, Update};

use crate::{platform, util};

type Sink = Arc<dyn Fn(Update) + Send + Sync>;

struct Bg {
    rt: tokio::runtime::Runtime,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    client: Option<Client>,
    /// The open UI, if any.
    sink: Option<Sink>,
    /// Last connection state and account, replayed to a UI that attaches later.
    conn: Option<ConnState>,
    account: Option<Option<AccountInfo>>,
    /// Thread names / mute flags for notifications without a UI.
    threads: HashMap<String, ThreadSummary>,
}

static BG: OnceLock<Bg> = OnceLock::new();

fn bg() -> &'static Bg {
    BG.get_or_init(|| Bg {
        rt: tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio runtime"),
        state: Mutex::new(State::default()),
    })
}

pub(crate) fn handle() -> tokio::runtime::Handle {
    bg().rt.handle().clone()
}

/// The running client for `cfg`; started (or restarted for another config) when needed.
pub(crate) fn client(cfg: ClientConfig) -> Client {
    let b = bg();
    {
        let mut st = b.state.lock().unwrap();
        if let Some(c) = &st.client {
            if *c.config() == cfg {
                return c.clone();
            }
            c.stop();
        }
        st.client = None;
        st.conn = None;
        st.account = None;
    }
    let c = {
        let _rt = b.rt.enter();
        Client::start(cfg, dispatch)
    };
    b.state.lock().unwrap().client = Some(c.clone());
    c
}

/// Forget the connection (the user changes server or device code).
pub(crate) fn stop() {
    let mut st = bg().state.lock().unwrap();
    if let Some(c) = st.client.take() {
        c.stop();
    }
    st.conn = None;
    st.account = None;
}

/// Without a UI (service restarted by Android): connect with the saved configuration.
pub(crate) fn start_headless() {
    if bg().state.lock().unwrap().client.is_some() {
        return;
    }
    if let Some(cfg) = ClientConfig::load() {
        client(cfg);
    }
}

/// A UI opened: it gets every update from now on, starting with the current state.
pub(crate) fn attach(sink: Sink) {
    let (conn, account) = {
        let mut st = bg().state.lock().unwrap();
        st.sink = Some(sink.clone());
        (st.conn.clone(), st.account.clone())
    };
    if let Some(c) = conn {
        sink(Update::Connection(c));
    }
    if let Some(a) = account {
        sink(Update::Account(a));
    }
}

/// The UI closed: keep the connection, notify from here.
pub(crate) fn detach() {
    bg().state.lock().unwrap().sink = None;
}

fn dispatch(u: Update) {
    let (sink, fetch_threads) = {
        let mut st = bg().state.lock().unwrap();
        let mut fetch = false;
        match &u {
            Update::Connection(c) => st.conn = Some(c.clone()),
            Update::Account(a) => {
                st.account = Some(a.clone());
                fetch = st.sink.is_none();
            }
            Update::Snapshot(list) => st.threads = list.iter().map(|t| (t.id.clone(), t.clone())).collect(),
            Update::Event(Event::ThreadUpdated(t)) => {
                st.threads.insert(t.id.clone(), t.clone());
            }
            _ => {}
        }
        (st.sink.clone(), fetch)
    };
    if let Some(sink) = sink {
        sink(u);
        return;
    }
    if fetch_threads {
        load_threads();
    }
    match u {
        Update::Event(Event::MessageNew(m)) => notify(&m),
        // Reminders and keyword alerts from the server (features.rs).
        Update::Event(Event::Ext { name, json }) => {
            if let Some((thread, title, body)) = crate::features::ext_notification(&name, &json) {
                platform::notify(&thread, &title, &body, false);
            }
        }
        Update::Call(c) if c.phase == CallPhase::Ringing && !c.here => {
            let kind = if c.video { "video" } else { "thoại" };
            platform::notify_call(&c.name, &format!("Cuộc gọi {kind} đến"));
        }
        _ => {}
    }
}

/// Names and mute flags for notifications while no UI is open.
fn load_threads() {
    let Some(c) = bg().state.lock().unwrap().client.clone() else { return };
    bg().rt.spawn(async move {
        if let Ok(RespData::Threads { threads, .. }) = c.request(Command::ListThreads { cursor: None, limit: 500 }).await {
            bg().state.lock().unwrap().threads = threads.into_iter().map(|t| (t.id.clone(), t)).collect();
        }
    });
}

/// Same rules as the UI's `maybe_notify` (settings.rs), minus "is the chat on screen".
fn notify(m: &Message) {
    if m.outgoing {
        return;
    }
    let s = util::load_settings();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    if !s.notify || s.snooze_until > now {
        return;
    }
    if PollRef::from_body(&m.body).is_some_and(|p| p.action != "create") {
        return;
    }
    let (thread, me) = {
        let st = bg().state.lock().unwrap();
        let me = st.account.clone().flatten().map(|a| a.uin).unwrap_or_default();
        (st.threads.get(&m.thread).cloned(), me)
    };
    if thread.as_ref().is_some_and(|t| t.muted) {
        return;
    }
    let is_group = thread.as_ref().is_some_and(|t| t.is_group);
    if is_group && s.groups > 0 {
        let mentioned = matches!(&m.body, MessageBody::Text { mentions, .. }
            if mentions.iter().any(|x| x.user == me || x.user == "-1"));
        if s.groups == 2 || !mentioned {
            return;
        }
    }
    let title = thread.map(|t| t.name).filter(|n| !n.is_empty()).unwrap_or_else(|| m.sender_name.clone());
    let body = if s.preview { util::notification_body(&title, m) } else { "Tin nhắn mới".to_string() };
    platform::notify(&m.thread, &title, &body, !s.sound);
}

/// `dev.zlsv.KeepAlive.nativeStart(Context)`: the service (re)started, possibly in a fresh
/// process without any activity.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_zlsv_KeepAlive_nativeStart<'local>(
    mut env: jni::JNIEnv<'local>,
    _class: jni::objects::JClass<'local>,
    ctx: jni::objects::JObject<'local>,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Some(dir) = platform::service_init(&mut env, &ctx) {
            zl_client_core::set_base_dirs(dir.join("config"), dir.join("cache"));
        }
        start_headless();
    }));
}
