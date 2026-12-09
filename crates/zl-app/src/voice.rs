//! Voice messages (feature "voice"): record from the microphone at 16 kHz mono, save a WAV,
//! upload it; the server converts it to AAC and sends it to Zalo (`voice.send`).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use serde_json::json;

use crate::call_audio::{build_input, Downsampler};
use crate::{on_ui, platform, with_app, App};

/// Longest recording (Zalo's own limit is a few minutes).
const MAX_SECONDS: u64 = 300;

pub(crate) struct Recording {
    thread: String,
    _stream: cpal::Stream,
    samples: Arc<Mutex<Vec<i16>>>,
    started: Instant,
    _timer: slint::Timer,
}

impl App {
    pub(crate) fn voice_action(&mut self, what: &str) {
        match what {
            "start" => self.start_recording(),
            "stop" => self.finish_recording(true),
            _ => self.finish_recording(false),
        }
    }

    fn start_recording(&mut self) {
        let Some(thread) = self.current.clone() else { return };
        if !platform::can_record_audio() {
            platform::request_mic_permission();
            self.toast("Cho phép Schat dùng micro rồi bấm lại".into());
            return;
        }
        match open_mic() {
            Ok((stream, samples)) => {
                let timer = slint::Timer::default();
                timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), || {
                    with_app(|a| {
                        let Some(r) = &a.voice else { return };
                        let s = r.started.elapsed().as_secs();
                        a.ui.set_record_time(format!("{}:{:02}", s / 60, s % 60).into());
                        if s >= MAX_SECONDS {
                            a.finish_recording(true);
                        }
                    })
                });
                self.voice = Some(Recording { thread, _stream: stream, samples, started: Instant::now(), _timer: timer });
                self.ui.set_record_time("0:00".into());
                self.ui.set_recording(true);
            }
            Err(e) => self.toast(format!("Không mở được micro: {e}")),
        }
    }

    fn finish_recording(&mut self, send: bool) {
        let Some(rec) = self.voice.take() else { return };
        self.ui.set_recording(false);
        let secs = rec.started.elapsed().as_secs();
        let samples = std::mem::take(&mut *rec.samples.lock().unwrap());
        drop(rec._stream);
        if !send {
            return;
        }
        if samples.len() < 16_000 / 2 {
            self.toast("Ghi âm quá ngắn".into());
            return;
        }
        let Some(c) = self.client.clone() else { return };
        let thread = rec.thread;
        let path = zl_client_core::cache_dir().join("voice").join(format!("voice-{}.wav", uuid::Uuid::new_v4().simple()));
        if let Err(e) = write_wav(&path, &samples) {
            self.toast(format!("Không lưu được ghi âm: {e}"));
            return;
        }
        self.toast("Đang gửi tin nhắn thoại…".into());
        self.rt.spawn(async move {
            let up = c.upload(&path).await;
            let _ = std::fs::remove_file(&path);
            match up {
                Ok(upload_id) => on_ui(move |a| {
                    let args = json!({ "thread": thread, "upload_id": upload_id, "duration_s": secs.max(1), "client_msg_id": uuid::Uuid::new_v4() });
                    a.ext_call("voice.send", args, |a, res| match res {
                        Ok(_) => a.toast("Đã gửi tin nhắn thoại".into()),
                        Err(e) => a.toast(format!("Không gửi được tin thoại: {e}")),
                    });
                }),
                Err(e) => on_ui(move |a| a.toast(format!("Không tải lên được ghi âm: {e}"))),
            }
        });
    }
}

fn open_mic() -> anyhow::Result<(cpal::Stream, Arc<Mutex<Vec<i16>>>)> {
    let host = cpal::default_host();
    let input = host.default_input_device().ok_or_else(|| anyhow::anyhow!("không có micro"))?;
    let cfg = input.default_input_config()?;
    let samples: Arc<Mutex<Vec<i16>>> = Arc::default();
    let sink = samples.clone();
    let stream = build_input(&input, &cfg, move |rate| {
        let mut down = Downsampler::new(rate);
        move |mono: &[f32]| {
            let mut g = sink.lock().unwrap();
            for &x in mono {
                if let Some(y) = down.push(x) {
                    if g.len() < (MAX_SECONDS as usize + 2) * 16_000 {
                        g.push((y.clamp(-1.0, 1.0) * 32_767.0) as i16);
                    }
                }
            }
        }
    })?;
    stream.play()?;
    Ok((stream, samples))
}

/// 16 kHz mono 16-bit PCM WAV.
fn write_wav(path: &std::path::Path, samples: &[i16]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&16_000u32.to_le_bytes());
    b.extend_from_slice(&32_000u32.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, b)
}
