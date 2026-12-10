//! Calls in the UI: the ringing/in-call screen, ring tones, and this device's microphone and
//! speaker while it holds the call. The server runs the call; we follow its `CallState`.

use std::time::Duration;

#[cfg(not(target_os = "android"))]
use slint::ComponentHandle;
use zl_client_core::zl_proto::{CallPhase, CallState, Command};

use crate::call_audio::{CallAudio, Ringer};
use crate::{platform, util, with_app, App};

/// The ended screen stays this long.
const ENDED_LINGER: Duration = Duration::from_millis(2500);

#[derive(Default)]
pub(crate) struct CallUi {
    pub state: Option<CallState>,
    pub audio: Option<CallAudio>,
    pub ringer: Option<(Ringer, bool)>,
    pub timer: Option<slint::Timer>,
    pub mic_warned: bool,
    /// Reconnected: the server re-sends a live call right after; one it does not was lost.
    pub stale: bool,
}

fn phase_name(p: CallPhase) -> &'static str {
    match p {
        CallPhase::Ringing => "ringing",
        CallPhase::Dialing => "dialing",
        CallPhase::Connecting => "connecting",
        CallPhase::Connected => "connected",
        CallPhase::Ended => "ended",
    }
}

fn clock(ms: i64) -> String {
    let s = (ms.max(0) / 1000) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// The line under the name.
fn status_line(st: &CallState) -> String {
    let kind = if st.video { "video" } else { "thoại" };
    match st.phase {
        CallPhase::Ringing => format!("Cuộc gọi {kind} đến…"),
        CallPhase::Dialing => {
            if st.note.is_empty() {
                "Đang gọi…".into()
            } else {
                st.note.clone()
            }
        }
        CallPhase::Connecting => "Đang kết nối…".into(),
        CallPhase::Connected => {
            let t = if st.connected_at_ms > 0 { clock(now_ms() - st.connected_at_ms) } else { String::new() };
            if st.here {
                t
            } else {
                format!("Đang nghe trên thiết bị khác · {t}")
            }
        }
        CallPhase::Ended => {
            if st.note.is_empty() {
                "Cuộc gọi đã kết thúc".into()
            } else {
                st.note.clone()
            }
        }
    }
}

impl App {
    pub(crate) fn on_call(&mut self, st: CallState) {
        self.call.stale = false;
        let prev = self.call.state.as_ref().map(|c| (c.call_id, c.phase));
        let new_ring = st.phase == CallPhase::Ringing && prev != Some((st.call_id, CallPhase::Ringing));

        // Microphone/speaker while this device holds a live call.
        let wants_audio = st.here && matches!(st.phase, CallPhase::Dialing | CallPhase::Connecting | CallPhase::Connected);
        if wants_audio && self.call.audio.is_none() {
            if let Some(c) = &self.client {
                match CallAudio::start(c) {
                    Ok(a) => self.call.audio = Some(a),
                    Err(e) => self.toast(format!("Không mở được loa: {e}")),
                }
            }
        }
        if !wants_audio {
            self.call.audio = None;
        }
        if let Some(a) = &self.call.audio {
            a.set_muted(st.muted);
        }

        // Ring here while it rings everywhere; ringback while we dial.
        let ring = match st.phase {
            CallPhase::Ringing if !st.here => Some(true),
            CallPhase::Dialing if st.here => Some(false),
            _ => None,
        };
        match ring {
            Some(incoming) if self.call.ringer.as_ref().map(|r| r.1) != Some(incoming) => {
                // Settings → "Chỉ reo 2 hồi chuông đầu" (the call stays on screen, silently).
                let rings = if incoming && self.settings.ring_short { 2 } else { 0 };
                self.call.ringer = Ringer::start(incoming, rings).ok().map(|r| (r, incoming));
            }
            Some(_) => {}
            None => self.call.ringer = None,
        }

        // Windows: always a small call card in the corner of the screen, never the whole window;
        // Schat itself keeps only the small call pill (the card's "Mở" opens the full screen).
        #[cfg(windows)]
        let card = new_ring;
        #[cfg(not(windows))]
        let card = false;
        if new_ring {
            self.ui.set_call_minimized(card);
            if !card {
                let kind = if st.video { "video" } else { "thoại" };
                platform::notify_call(&st.name, &format!("Cuộc gọi {kind} đến"));
                self.bring_to_front();
            }
        }
        if st.phase == CallPhase::Ended {
            self.ui.set_call_minimized(false);
            let id = st.call_id;
            slint::Timer::single_shot(ENDED_LINGER, move || {
                with_app(|a| {
                    if a.call.state.as_ref().is_some_and(|c| c.call_id == id && c.phase == CallPhase::Ended) {
                        a.call.state = None;
                        a.call.timer = None;
                        a.ui.set_call_phase("".into());
                        #[cfg(windows)]
                        a.call_card_hide();
                    }
                })
            });
        }

        // Screen.
        let thread = self.threads.iter().find(|t| t.id == st.thread).cloned();
        let avatar = thread.as_ref().and_then(|t| t.avatar_media.clone()).and_then(|u| self.img(&u, 224));
        self.ui.set_call_name(st.name.clone().into());
        self.ui.set_call_initials(util::initials(&st.name).into());
        self.ui.set_call_color(util::tint(&st.thread));
        self.ui.set_call_has_avatar(avatar.is_some());
        self.ui.set_call_avatar(avatar.unwrap_or_default());
        self.ui.set_call_video(st.video);
        self.ui.set_call_here(st.here);
        self.ui.set_call_muted(st.muted);
        self.ui.set_call_phase(phase_name(st.phase).into());
        self.ui.set_call_status(status_line(&st).into());
        let status = status_line(&st);
        let phase = phase_name(st.phase);
        // The card follows the call while this device has it; answered elsewhere, it goes.
        let card_phase = match st.phase {
            CallPhase::Ringing => Some(phase),
            CallPhase::Connecting | CallPhase::Connected | CallPhase::Dialing if st.here => Some(phase),
            CallPhase::Ended => Some(phase),
            _ => None,
        };
        self.call.state = Some(st);
        #[cfg(windows)]
        {
            if card || (self.call_card_visible() && card_phase.is_some()) {
                if !self.call_card_show(card_phase.unwrap_or("ringing"), &status) && card {
                    // No card: the old way.
                    self.ui.set_call_minimized(false);
                    if let Some(st) = &self.call.state {
                        platform::notify_call(&st.name, "Cuộc gọi đến");
                    }
                    self.bring_to_front();
                }
            } else {
                self.call_card_hide();
            }
        }
        #[cfg(not(windows))]
        let _ = (card, card_phase, status);

        // Tick once a second: duration, and the microphone once permission arrives.
        if self.call.timer.is_none() {
            let t = slint::Timer::default();
            t.start(slint::TimerMode::Repeated, Duration::from_secs(1), || with_app(|a| a.call_tick()));
            self.call.timer = Some(t);
        }
    }

    /// After a reconnect, drop a call the server no longer reports.
    pub(crate) fn call_reconnected(&mut self) {
        if self.call.state.as_ref().is_none_or(|c| c.phase == CallPhase::Ended) {
            return;
        }
        self.call.stale = true;
        slint::Timer::single_shot(Duration::from_secs(5), || {
            with_app(|a| {
                if a.call.stale {
                    if let Some(mut st) = a.call.state.clone() {
                        st.phase = CallPhase::Ended;
                        st.note = "Cuộc gọi đã kết thúc".into();
                        a.on_call(st);
                    }
                }
            })
        });
    }

    fn call_tick(&mut self) {
        let Some(st) = self.call.state.clone() else {
            self.call.timer = None;
            return;
        };
        self.ui.set_call_status(status_line(&st).into());
        #[cfg(windows)]
        self.call_card_status(&status_line(&st));
        if let Some(a) = self.call.audio.as_mut() {
            if !a.has_mic() && platform::can_record_audio() {
                match a.ensure_mic() {
                    Ok(()) => a.set_muted(st.muted),
                    Err(e) if !self.call.mic_warned => {
                        self.call.mic_warned = true;
                        self.toast(format!("Không mở được micro: {e}"));
                    }
                    Err(_) => {}
                }
            }
        }
    }

    /// Header button / call bubble: call the open conversation.
    pub(crate) fn start_call(&mut self, video: bool) {
        let Some(thread) = self.current.clone() else { return };
        if self.call.state.as_ref().is_some_and(|c| c.phase != CallPhase::Ended) {
            self.ui.set_call_minimized(false);
            return;
        }
        let Some(t) = self.threads.iter().find(|t| t.id == thread).cloned() else { return };
        platform::request_mic_permission();
        self.call.mic_warned = false;
        self.req(Command::CallStart { thread, name: t.name, video, is_group: t.is_group }, |a, res| {
            if let Err(e) = res {
                a.toast(format!("Không gọi được: {e}"));
            }
        });
    }

    pub(crate) fn call_action(&mut self, kind: &str, arg: &str) {
        match kind {
            "call-answer" => {
                let accept = arg == "yes";
                if accept {
                    platform::request_mic_permission();
                    self.call.mic_warned = false;
                }
                // Stop ringing right away; the server confirms with the next state.
                self.call.ringer = None;
                self.req(Command::CallAnswer { accept }, |a, res| {
                    if let Err(e) = res {
                        a.toast(format!("Cuộc gọi: {e}"));
                    }
                });
            }
            "call-hangup" => {
                self.call.ringer = None;
                self.call.audio = None;
                self.fire(Command::CallHangup, "Không kết thúc được cuộc gọi");
            }
            "call-mute" => {
                let muted = arg == "on";
                if let Some(a) = &self.call.audio {
                    a.set_muted(muted);
                }
                self.ui.set_call_muted(muted);
                #[cfg(windows)]
                self.call_card_muted(muted);
                self.fire(Command::CallMute { muted }, "Không đổi được micro");
            }
            _ => {}
        }
    }

    /// Show the window (it may be hidden in the tray) for an incoming call.
    pub(crate) fn bring_to_front(&self) {
        #[cfg(not(target_os = "android"))]
        {
            let _ = self.ui.show();
            #[cfg(windows)]
            crate::later(|_| crate::tray::raise("Schat"));
        }
        #[cfg(target_os = "android")]
        let _ = self;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(phase: CallPhase) -> CallState {
        CallState {
            call_id: 1,
            thread: "1".into(),
            name: "A".into(),
            video: false,
            group: false,
            outgoing: false,
            phase,
            here: true,
            muted: false,
            connected_at_ms: 0,
            note: String::new(),
        }
    }

    #[test]
    fn status_lines() {
        assert_eq!(status_line(&st(CallPhase::Ringing)), "Cuộc gọi thoại đến…");
        assert_eq!(status_line(&st(CallPhase::Ended)), "Cuộc gọi đã kết thúc");
        let mut c = st(CallPhase::Connected);
        c.connected_at_ms = now_ms() - 65_000;
        assert_eq!(status_line(&c), "01:05");
        c.here = false;
        assert!(status_line(&c).starts_with("Đang nghe trên thiết bị khác"));
        assert_eq!(clock(3_725_000), "1:02:05");
    }
}
