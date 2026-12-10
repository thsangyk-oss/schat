//! Sound for calls: the microphone and speaker of this device while it holds a call, and the
//! ring tone. The server runs the actual call; audio travels as 20 ms µ-law frames at 16 kHz
//! (`zl_proto::audio`) over the normal connection.
//!
//! cpal streams are not `Send` on every platform, so these handles live on the UI thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use zl_client_core::zl_proto::audio::{self, FRAME_SAMPLES, SAMPLE_RATE};
use zl_client_core::Client;

/// Playback starts once this much audio is queued (absorbs network jitter).
const PREBUFFER: usize = FRAME_SAMPLES * 3;
/// More than this queued means we fell behind: drop the oldest audio.
const MAX_QUEUED: usize = FRAME_SAMPLES * 15;

/// Microphone + speaker for the call held by this device. Dropping it stops both.
pub struct CallAudio {
    client: Client,
    input: Option<cpal::Stream>,
    _output: cpal::Stream,
    muted: Arc<AtomicBool>,
}

impl CallAudio {
    /// Speaker first; the microphone may fail (no permission yet): see [`CallAudio::ensure_mic`].
    pub fn start(client: &Client) -> anyhow::Result<CallAudio> {
        let host = cpal::default_host();
        let output = host.default_output_device().ok_or_else(|| anyhow::anyhow!("không có loa"))?;

        // Speaker: frames from the server → jitter queue → device rate.
        let queue = Arc::new(Mutex::new(Jitter::default()));
        let q = queue.clone();
        client.set_call_audio_sink(Some(Arc::new(move |frame: Vec<u8>| {
            q.lock().unwrap_or_else(|e| e.into_inner()).push(&audio::decode(&frame));
        })));
        let out_cfg = output.default_output_config()?;
        let out_stream = build_output(&output, &out_cfg, move |rate| {
            let mut up = Upsampler::new(rate);
            move |buf: &mut [f32]| {
                let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                for s in buf.iter_mut() {
                    *s = up.next(&mut q);
                }
            }
        })?;
        out_stream.play()?;
        let mut me =
            CallAudio { client: client.clone(), input: None, _output: out_stream, muted: Arc::new(AtomicBool::new(false)) };
        if let Err(e) = me.ensure_mic() {
            eprintln!("zl-sv: chưa mở được micro: {e}");
        }
        Ok(me)
    }

    /// Open the microphone if it is not open yet.
    pub fn ensure_mic(&mut self) -> anyhow::Result<()> {
        if self.input.is_some() {
            return Ok(());
        }
        let host = cpal::default_host();
        let input = host.default_input_device().ok_or_else(|| anyhow::anyhow!("không có micro"))?;
        // Microphone: device rate → 16 kHz → 20 ms frames → server.
        let in_cfg = input.default_input_config()?;
        let c = self.client.clone();
        let m = self.muted.clone();
        let in_stream = build_input(&input, &in_cfg, move |rate| {
            let mut down = Downsampler::new(rate);
            let mut frame = Vec::with_capacity(FRAME_SAMPLES);
            move |mono: &[f32]| {
                for &x in mono {
                    if let Some(y) = down.push(x) {
                        frame.push(y);
                        if frame.len() == FRAME_SAMPLES {
                            if m.load(Ordering::Relaxed) {
                                frame.fill(0.0);
                            }
                            c.send_call_audio(audio::encode(&frame));
                            frame.clear();
                        }
                    }
                }
            }
        })?;
        in_stream.play()?;
        self.input = Some(in_stream);
        Ok(())
    }

    pub fn has_mic(&self) -> bool {
        self.input.is_some()
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }
}

impl Drop for CallAudio {
    fn drop(&mut self) {
        self.client.set_call_audio_sink(None);
    }
}

/// Repeating ring tone on the default output. Dropping it stops the sound.
pub struct Ringer {
    _stream: cpal::Stream,
}

impl Ringer {
    /// `incoming`: two-tone ring; otherwise the softer "ringback" heard while dialing.
    /// `rings`: stop after this many rings (0: ring until answered).
    pub fn start(incoming: bool, rings: u32) -> anyhow::Result<Ringer> {
        let stop_at = if rings == 0 { f32::INFINITY } else { rings as f32 * RING_CYCLE };
        let host = cpal::default_host();
        let output = host.default_output_device().ok_or_else(|| anyhow::anyhow!("không có loa"))?;
        let cfg = output.default_output_config()?;
        let pos = Arc::new(AtomicUsize::new(0));
        let stream = build_output(&output, &cfg, move |rate| {
            let rate = rate as f32;
            let p = pos.clone();
            move |buf: &mut [f32]| {
                for s in buf.iter_mut() {
                    let i = p.fetch_add(1, Ordering::Relaxed);
                    let t = i as f32 / rate;
                    *s = if t >= stop_at {
                        0.0
                    } else if incoming {
                        ring(t)
                    } else {
                        ringback(t)
                    };
                }
            }
        })?;
        stream.play()?;
        Ok(Ringer { _stream: stream })
    }
}

/// One ring of `ring` (seconds).
const RING_CYCLE: f32 = 3.0;

/// 0.4 s on, 0.2 s off, 0.4 s on, 2 s off; 440+480 Hz chord, soft attack.
fn ring(t: f32) -> f32 {
    let c = t % RING_CYCLE;
    let on = c < 0.4 || (0.6..1.0).contains(&c);
    if !on {
        return 0.0;
    }
    let local = if c < 0.4 { c } else { c - 0.6 };
    let env = (local / 0.02).min(1.0) * ((0.4 - local) / 0.02).clamp(0.0, 1.0);
    let w = std::f32::consts::TAU;
    ((w * 440.0 * t).sin() + (w * 480.0 * t).sin()) * 0.12 * env
}

/// 1 s on, 3 s off at 425 Hz, quieter.
fn ringback(t: f32) -> f32 {
    let c = t % 4.0;
    if c >= 1.0 {
        return 0.0;
    }
    let env = (c / 0.02).min(1.0) * ((1.0 - c) / 0.02).clamp(0.0, 1.0);
    (std::f32::consts::TAU * 425.0 * t).sin() * 0.08 * env
}

// -- resampling and jitter ----------------------------------------------------------------------

struct Jitter {
    q: VecDeque<f32>,
    /// Waiting to (re)fill before playing: at the start and after running dry.
    filling: bool,
}

impl Default for Jitter {
    fn default() -> Self {
        Self { q: VecDeque::new(), filling: true }
    }
}

impl Jitter {
    fn push(&mut self, pcm: &[f32]) {
        self.q.extend(pcm);
        if self.q.len() > MAX_QUEUED {
            let extra = self.q.len() - PREBUFFER;
            self.q.drain(..extra);
        }
    }

    fn pop(&mut self) -> f32 {
        if self.filling {
            if self.q.len() < PREBUFFER {
                return 0.0;
            }
            self.filling = false;
        }
        match self.q.pop_front() {
            Some(s) => s,
            None => {
                self.filling = true;
                0.0
            }
        }
    }
}

/// 16 kHz → device rate, linear interpolation.
struct Upsampler {
    step: f32,
    pos: f32,
    prev: f32,
    cur: f32,
}

impl Upsampler {
    fn new(rate: u32) -> Self {
        Self { step: SAMPLE_RATE as f32 / rate.max(8000) as f32, pos: 1.0, prev: 0.0, cur: 0.0 }
    }

    fn next(&mut self, q: &mut Jitter) -> f32 {
        while self.pos >= 1.0 {
            self.prev = self.cur;
            self.cur = q.pop();
            self.pos -= 1.0;
        }
        let y = self.prev + (self.cur - self.prev) * self.pos;
        self.pos += self.step;
        y
    }
}

/// Device rate → 16 kHz: averages the input samples that fall into each output sample.
pub(crate) struct Downsampler {
    ratio: f32,
    pos: f32,
    acc: f32,
    n: u32,
}

impl Downsampler {
    pub(crate) fn new(rate: u32) -> Self {
        Self { ratio: rate.max(8000) as f32 / SAMPLE_RATE as f32, pos: 0.0, acc: 0.0, n: 0 }
    }

    pub(crate) fn push(&mut self, x: f32) -> Option<f32> {
        self.acc += x;
        self.n += 1;
        self.pos += 1.0;
        if self.pos >= self.ratio {
            self.pos -= self.ratio;
            let y = self.acc / self.n as f32;
            self.acc = 0.0;
            self.n = 0;
            Some(y)
        } else {
            None
        }
    }
}

// -- cpal plumbing ------------------------------------------------------------------------------

/// Output stream in the device's own format; `make(rate)` returns the mono sample writer.
fn build_output<F, W>(dev: &cpal::Device, cfg: &cpal::SupportedStreamConfig, make: F) -> anyhow::Result<cpal::Stream>
where
    F: FnOnce(u32) -> W,
    W: FnMut(&mut [f32]) + Send + 'static,
{
    let rate = cfg.sample_rate().0;
    let channels = cfg.channels() as usize;
    let writer = make(rate);
    let config: cpal::StreamConfig = cfg.clone().into();
    Ok(match cfg.sample_format() {
        cpal::SampleFormat::F32 => out_stream::<f32, W>(dev, &config, channels, writer)?,
        cpal::SampleFormat::I16 => out_stream::<i16, W>(dev, &config, channels, writer)?,
        cpal::SampleFormat::U16 => out_stream::<u16, W>(dev, &config, channels, writer)?,
        cpal::SampleFormat::I32 => out_stream::<i32, W>(dev, &config, channels, writer)?,
        f => anyhow::bail!("định dạng âm thanh chưa hỗ trợ: {f}"),
    })
}

fn out_stream<T, W>(dev: &cpal::Device, config: &cpal::StreamConfig, channels: usize, mut writer: W) -> anyhow::Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
    W: FnMut(&mut [f32]) + Send + 'static,
{
    let mut mono: Vec<f32> = Vec::new();
    Ok(dev.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let frames = data.len() / channels.max(1);
            mono.resize(frames, 0.0);
            writer(&mut mono);
            for (i, frame) in data.chunks_mut(channels.max(1)).enumerate() {
                let v = T::from_sample(mono.get(i).copied().unwrap_or(0.0));
                frame.fill(v);
            }
        },
        |e| eprintln!("zl-sv: lỗi loa: {e}"),
        None,
    )?)
}

/// Input stream in the device's own format; `make(rate)` returns the mono sample reader.
pub(crate) fn build_input<F, R>(dev: &cpal::Device, cfg: &cpal::SupportedStreamConfig, make: F) -> anyhow::Result<cpal::Stream>
where
    F: FnOnce(u32) -> R,
    R: FnMut(&[f32]) + Send + 'static,
{
    let rate = cfg.sample_rate().0;
    let channels = cfg.channels() as usize;
    let reader = make(rate);
    let config: cpal::StreamConfig = cfg.clone().into();
    Ok(match cfg.sample_format() {
        cpal::SampleFormat::F32 => in_stream::<f32, R>(dev, &config, channels, reader)?,
        cpal::SampleFormat::I16 => in_stream::<i16, R>(dev, &config, channels, reader)?,
        cpal::SampleFormat::U16 => in_stream::<u16, R>(dev, &config, channels, reader)?,
        cpal::SampleFormat::I32 => in_stream::<i32, R>(dev, &config, channels, reader)?,
        f => anyhow::bail!("định dạng âm thanh chưa hỗ trợ: {f}"),
    })
}

fn in_stream<T, R>(dev: &cpal::Device, config: &cpal::StreamConfig, channels: usize, mut reader: R) -> anyhow::Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
    R: FnMut(&[f32]) + Send + 'static,
{
    let mut mono: Vec<f32> = Vec::new();
    let ch = channels.max(1);
    Ok(dev.build_input_stream(
        config,
        move |data: &[T], _| {
            mono.clear();
            for frame in data.chunks(ch) {
                let sum: f32 = frame.iter().map(|s| s.to_sample::<f32>()).sum();
                mono.push(sum / ch as f32);
            }
            reader(&mono);
        },
        |e| eprintln!("zl-sv: lỗi micro: {e}"),
        None,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsampling_48k_gives_one_in_three() {
        let mut d = Downsampler::new(48_000);
        let n = (0..4800).filter_map(|i| d.push((i % 3) as f32)).count();
        assert_eq!(n, 1600);
    }

    #[test]
    fn upsampling_waits_for_prebuffer_then_plays() {
        let mut q = Jitter::default();
        let mut up = Upsampler::new(48_000);
        q.push(&[0.5; FRAME_SAMPLES]);
        assert_eq!(up.next(&mut q), 0.0);
        q.push(&[0.5; FRAME_SAMPLES * 3]);
        let played: Vec<f32> = (0..300).map(|_| up.next(&mut q)).collect();
        assert!(played.iter().any(|s| (*s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn jitter_drops_old_audio_when_behind() {
        let mut q = Jitter::default();
        q.push(&vec![0.1; MAX_QUEUED + 10]);
        assert_eq!(q.q.len(), PREBUFFER);
    }
}
