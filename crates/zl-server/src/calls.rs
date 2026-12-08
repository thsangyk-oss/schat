//! Voice calls. The call engine (`zalo_core::call`) runs here, so only the server talks to Zalo; the device
//! that answers or dials ("owner") exchanges 20 ms µ-law frames with the engine over its own
//! WebSocket (`ClientMsg::CallAudio` / `ServerMsg::CallAudio`). Every v3 client sees the call
//! state (`ServerMsg::Call`), so all of them ring and stop ringing together.
//!
//! Incoming calls reach the engine two ways: VoIP control items
//! inside the Zalo WebSocket frames (`on_ws_payload`) and the `lp_control` long-poll run here.

use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};
use zalo_core::call::{self, CallBridge, CtrlPollState};
use zalo_core::callui::{egui, GuiEvent, GuiTx};
use zalo_core::voip_media::{self, ExternalAudio};
use zl_proto::{audio, ApiError, CallPhase, CallState, RespData, ServerMsg};

use crate::account::ZaloAccount;
use crate::ingest::Hub;

/// Microphone audio waiting for the engine is capped at this many frames (latency bound).
const MAX_MIC_FRAMES: usize = 10;
/// Speaker audio the owner did not take is dropped beyond this.
const MAX_SPEAKER_FRAMES: usize = 25;

static CALLS: OnceLock<Arc<Calls>> = OnceLock::new();

/// The current call plus which device holds its audio.
#[derive(Debug, Clone, PartialEq)]
pub struct Current {
    pub state: CallState,
    /// Device id (from the device table) of the owner.
    pub owner: Option<i64>,
}

impl Current {
    /// The state as device `device_id` should see it.
    pub fn view_for(&self, device_id: i64) -> CallState {
        let mut st = self.state.clone();
        st.here = self.owner == Some(device_id);
        st
    }
}

pub struct Calls {
    bridge: CallBridge,
    hub: Arc<Hub>,
    current: watch::Sender<Option<Current>>,
    audio: ExternalAudio,
    /// The owner's outbound channel while it is connected.
    owner_out: StdMutex<Option<(i64, mpsc::Sender<ServerMsg>)>>,
}

impl Calls {
    pub fn get() -> Option<Arc<Calls>> {
        CALLS.get().cloned()
    }

    /// Start the engine, the control-event poll and the audio pump.
    pub fn start(hub: Arc<Hub>, account: Arc<ZaloAccount>) -> Arc<Calls> {
        let audio = ExternalAudio::default();
        voip_media::set_external_audio(Some(audio.clone()));
        let (ev_tx, ev_rx) = std::sync::mpsc::channel::<GuiEvent>();
        let bridge = CallBridge::spawn(account.shared_session(), GuiTx::new(ev_tx), egui::Context);
        let (current, _) = watch::channel(None);
        let calls = Arc::new(Calls { bridge, hub, current, audio, owner_out: StdMutex::new(None) });
        let _ = CALLS.set(calls.clone());

        // Engine events arrive on a std channel: hand them to the runtime from a plain thread.
        let (tx, mut rx) = mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("call-events".into())
            .spawn(move || {
                while let Ok(ev) = ev_rx.recv() {
                    if tx.send(ev).is_err() {
                        break;
                    }
                }
            })
            .expect("call-events thread");
        let c = calls.clone();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                c.on_engine_event(ev).await;
            }
        });
        tokio::spawn(poll_controls(calls.clone(), account));
        tokio::spawn(pump_speaker(calls.clone()));
        calls
    }

    pub fn subscribe(&self) -> watch::Receiver<Option<Current>> {
        self.current.subscribe()
    }

    /// VoIP control items inside a Zalo WebSocket frame.
    pub fn on_ws_payload(&self, payload: &Value) {
        let data = payload.get("data").unwrap_or(payload);
        for ev in call::extract_voip_controls(data) {
            debug!("điều khiển cuộc gọi (WS): {}", ev.get("act").and_then(serde_json::Value::as_str).unwrap_or("?"));
            self.bridge.handle_control_event(ev);
        }
    }

    fn update(&self, f: impl FnOnce(&mut Option<Current>)) {
        self.current.send_if_modified(|cur| {
            let before = cur.clone();
            f(cur);
            *cur != before
        });
    }

    async fn on_engine_event(&self, ev: GuiEvent) {
        debug!("sự kiện cuộc gọi: {ev:?}");
        match ev {
            GuiEvent::IncomingCall { call_id, caller_id, caller_name, is_video, is_group } => {
                let name = self.display_name(&caller_id, &caller_name).await;
                info!(call_id, video = is_video, group = is_group, "có cuộc gọi đến");
                self.update(|cur| {
                    // A repeated invite for the call already ringing changes nothing.
                    if let Some(c) = cur {
                        if c.state.call_id == call_id && c.state.phase != CallPhase::Ended {
                            return;
                        }
                    }
                    *cur = Some(Current {
                        state: CallState {
                            call_id,
                            thread: caller_id,
                            name,
                            video: is_video,
                            group: is_group,
                            outgoing: false,
                            phase: CallPhase::Ringing,
                            here: false,
                            muted: false,
                            connected_at_ms: 0,
                            note: String::new(),
                        },
                        owner: None,
                    });
                });
            }
            GuiEvent::CallStateChanged(s) => {
                let s = s.as_str();
                self.update(|cur| {
                    let Some(c) = cur else { return };
                    match s {
                        "connected" => {
                            c.state.phase = CallPhase::Connected;
                            if c.state.connected_at_ms == 0 {
                                c.state.connected_at_ms = now_ms();
                            }
                            c.state.note.clear();
                        }
                        "calling" if c.state.outgoing => c.state.phase = CallPhase::Dialing,
                        "ringing" if !c.state.outgoing => c.state.phase = CallPhase::Ringing,
                        "free" => {
                            if c.state.phase != CallPhase::Ended {
                                c.state.phase = CallPhase::Ended;
                                if c.state.note.is_empty() || c.state.connected_at_ms > 0 {
                                    c.state.note = "Cuộc gọi đã kết thúc".into();
                                }
                            }
                        }
                        _ => {}
                    }
                });
                if s == "free" {
                    self.release_owner();
                }
            }
            GuiEvent::CallRejected { code, reason } => {
                info!(code, "cuộc gọi bị từ chối/không thành: {reason}");
                self.update(|cur| {
                    if let Some(c) = cur {
                        c.state.phase = CallPhase::Ended;
                        c.state.note = clean_note(&reason);
                    }
                });
                self.release_owner();
            }
            GuiEvent::StatusUpdate(text) => {
                let note = clean_note(&text);
                self.update(|cur| {
                    if let Some(c) = cur {
                        // Keep the reason a call ended; the engine sends a generic line after it.
                        if c.state.phase != CallPhase::Ended && !note.is_empty() {
                            c.state.note = note;
                        }
                    }
                });
            }
            _ => {}
        }
    }

    /// Name of the caller: the engine's, else the stored thread's, else the id.
    async fn display_name(&self, thread: &str, engine_name: &str) -> String {
        let id = thread.to_string();
        let stored = self.hub.db.run(move |db| db.thread(&id)).await.ok().flatten().map(|t| t.name);
        match stored {
            Some(n) if !n.trim().is_empty() && (engine_name.trim().is_empty() || engine_name == thread) => n,
            _ if !engine_name.trim().is_empty() => engine_name.to_string(),
            Some(n) => n,
            None => thread.to_string(),
        }
    }

    fn release_owner(&self) {
        *self.owner_out.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.update(|cur| {
            if let Some(c) = cur {
                c.owner = None;
            }
        });
    }

    /// A device connected (or reconnected): if it holds the call, give its new channel the audio.
    pub fn attach(&self, device_id: i64, out: &mpsc::Sender<ServerMsg>) {
        let owns = self.current.borrow().as_ref().is_some_and(|c| c.owner == Some(device_id));
        if owns {
            *self.owner_out.lock().unwrap_or_else(|e| e.into_inner()) = Some((device_id, out.clone()));
        }
    }

    fn take_ownership(&self, device_id: i64, out: &mpsc::Sender<ServerMsg>) {
        *self.owner_out.lock().unwrap_or_else(|e| e.into_inner()) = Some((device_id, out.clone()));
        self.update(|cur| {
            if let Some(c) = cur {
                c.owner = Some(device_id);
                c.state.muted = false;
            }
        });
    }

    fn is_owner(&self, device_id: i64) -> bool {
        self.current.borrow().as_ref().is_some_and(|c| c.owner == Some(device_id))
    }

    /// One frame of the owner's microphone.
    pub fn mic_frame(&self, device_id: i64, bytes: &[u8]) {
        let muted = {
            let cur = self.current.borrow();
            match cur.as_ref() {
                Some(c) if c.owner == Some(device_id) && c.state.phase != CallPhase::Ended => c.state.muted,
                _ => return,
            }
        };
        if muted {
            return;
        }
        let pcm = audio::decode(bytes);
        let mut mic = self.audio.mic.lock().unwrap_or_else(|e| e.into_inner());
        mic.extend_from_slice(&pcm);
        let max = MAX_MIC_FRAMES * audio::FRAME_SAMPLES;
        if mic.len() > max {
            let extra = mic.len() - max;
            mic.drain(..extra);
        }
    }

    pub async fn command(&self, device_id: i64, out: &mpsc::Sender<ServerMsg>, cmd: CallCmd) -> Result<RespData, ApiError> {
        let busy = self.current.borrow().as_ref().is_some_and(|c| c.state.phase != CallPhase::Ended);
        match cmd {
            CallCmd::Start { thread, name, video, is_group } => {
                if busy {
                    return Err(ApiError::Internal("đang có một cuộc gọi khác".into()));
                }
                let name = self.display_name(&thread, &name).await;
                info!(video, group = is_group, "gọi đi");
                self.current.send_replace(Some(Current {
                    state: CallState {
                        call_id: 0,
                        thread: thread.clone(),
                        name: name.clone(),
                        video,
                        group: is_group,
                        outgoing: true,
                        phase: CallPhase::Dialing,
                        here: false,
                        muted: false,
                        connected_at_ms: 0,
                        note: "Đang gọi…".into(),
                    },
                    owner: None,
                }));
                self.take_ownership(device_id, out);
                self.bridge.make_call(&thread, &name, None, video, is_group);
            }
            CallCmd::Answer { accept } => {
                let ringing = self.current.borrow().as_ref().is_some_and(|c| c.state.phase == CallPhase::Ringing);
                if !ringing {
                    return Err(ApiError::NotFound);
                }
                if accept {
                    info!("nghe máy");
                    self.take_ownership(device_id, out);
                    self.update(|cur| {
                        if let Some(c) = cur {
                            c.state.phase = CallPhase::Connecting;
                            c.state.note = "Đang kết nối…".into();
                        }
                    });
                    // Video calls are answered with the camera off: clients only do audio.
                    self.bridge.answer_call(true, true);
                } else {
                    info!("từ chối cuộc gọi");
                    self.bridge.answer_call(false, true);
                    self.update(|cur| {
                        if let Some(c) = cur {
                            c.state.phase = CallPhase::Ended;
                            c.state.note = "Đã từ chối".into();
                        }
                    });
                }
            }
            CallCmd::Hangup => {
                if !busy {
                    return Ok(RespData::Ok);
                }
                info!("kết thúc cuộc gọi");
                self.bridge.end_call();
                self.update(|cur| {
                    if let Some(c) = cur {
                        c.state.phase = CallPhase::Ended;
                        c.state.note = "Đã kết thúc".into();
                    }
                });
                self.release_owner();
            }
            CallCmd::Mute { muted } => {
                if !self.is_owner(device_id) {
                    return Err(ApiError::NotFound);
                }
                self.update(|cur| {
                    if let Some(c) = cur {
                        c.state.muted = muted;
                    }
                });
                self.bridge.set_media_state(!muted, false);
            }
        }
        Ok(RespData::Ok)
    }
}

pub enum CallCmd {
    Start { thread: String, name: String, video: bool, is_group: bool },
    Answer { accept: bool },
    Hangup,
    Mute { muted: bool },
}

/// Status lines from the engine start with an emoji; clients show plain text.
fn clean_note(s: &str) -> String {
    s.trim_start_matches(|c: char| !c.is_alphanumeric()).trim().to_string()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// `lp_control` long-poll: VoIP invites/answers also come this way (sometimes only this way).
async fn poll_controls(calls: Arc<Calls>, account: Arc<ZaloAccount>) {
    let mut state = CtrlPollState::default();
    let mut uin = String::new();
    let mut fails = 0u32;
    loop {
        let s = account.session().await;
        let Some(login) = s.login.as_ref() else {
            tokio::time::sleep(Duration::from_secs(10)).await;
            continue;
        };
        if login.uin != uin {
            uin = login.uin.clone();
            state = CtrlPollState::default();
        }
        match call::poll_control_events(&s, &mut state).await {
            Ok((events, ..)) => {
                fails = 0;
                for ev in events {
                    debug!("điều khiển cuộc gọi (lp): {}", ev.get("act").and_then(serde_json::Value::as_str).unwrap_or("?"));
                    calls.bridge.handle_control_event(ev);
                }
            }
            // A long-poll that times out just had nothing to say.
            Err(e) if format!("{e:#}").contains("timed out") => {}
            Err(e) => {
                fails += 1;
                if fails == 1 || fails % 20 == 0 {
                    warn!("lp_control lỗi ({fails} lần): {e:#}");
                }
                tokio::time::sleep(Duration::from_secs(fails.min(30) as u64)).await;
            }
        }
    }
}

/// Every 20 ms: hand the engine's decoded audio to the owner.
async fn pump_speaker(calls: Arc<Calls>) {
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let frames: Vec<Vec<f32>> = {
            let mut sp = calls.audio.speaker.lock().unwrap_or_else(|e| e.into_inner());
            let max = MAX_SPEAKER_FRAMES * audio::FRAME_SAMPLES;
            if sp.len() > max {
                let extra = sp.len() - max;
                sp.drain(..extra);
            }
            let n = sp.len() / audio::FRAME_SAMPLES;
            (0..n).map(|_| sp.drain(..audio::FRAME_SAMPLES).collect()).collect()
        };
        if frames.is_empty() {
            continue;
        }
        let out = calls.owner_out.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(_, o)| o.clone());
        if let Some(out) = out {
            for f in frames {
                // A slow link loses audio rather than delaying everything else.
                let _ = out.try_send(ServerMsg::CallAudio(audio::encode(&f)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn notes_lose_their_emoji() {
        assert_eq!(super::clean_note("🟢 Đang trong cuộc gọi với A"), "Đang trong cuộc gọi với A");
        assert_eq!(super::clean_note("⚠️ Máy bận"), "Máy bận");
    }
}
