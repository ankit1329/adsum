//! Audio capture (mic + WASAPI loopback via cpal), 16 kHz mono f32, bounded in-memory ring.
//! Nothing here ever touches disk.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SizedSample};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const SR: u32 = 16_000;
const RING_SECS: usize = 30; // also the window for the "accurate re-check on ask"

/// Messages to a channel's capture thread.
enum Ctl {
    Stop,
    /// the stream reported an error (device unplugged, invalidated...)
    Dead(String),
}

pub struct Channel {
    pub name: &'static str,
    ring: Mutex<VecDeque<f32>>,
    /// when samples last arrived (loopback sends nothing while the PC is silent)
    last: Mutex<Option<Instant>>,
    /// (sum of squares, count) since the last level read
    acc: Mutex<(f64, u64)>,
    stop: Mutex<Option<Sender<Ctl>>>,
    pub total_samples: Mutex<u64>,
}

impl Channel {
    pub fn new(name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            name,
            ring: Mutex::new(VecDeque::with_capacity(SR as usize * RING_SECS)),
            last: Mutex::new(None),
            acc: Mutex::new((0.0, 0)),
            stop: Mutex::new(None),
            total_samples: Mutex::new(0),
        })
    }
    /// Drop all buffered audio.
    fn forget(&self) {
        self.ring.lock().clear();
        *self.last.lock() = None;
        *self.acc.lock() = (0.0, 0);
    }
    fn push(&self, s: &[f32]) {
        let mut r = self.ring.lock();
        let cap = SR as usize * RING_SECS;
        // keep the ring in real time: a gap (silent loopback) becomes zeros
        let now = Instant::now();
        if let Some(t) = self.last.lock().replace(now) {
            let gap = now.saturating_duration_since(t).as_secs_f32() - s.len() as f32 / SR as f32;
            if gap > 0.5 {
                r.extend(std::iter::repeat(0.0).take(((gap * SR as f32) as usize).min(cap)));
            }
        }
        r.extend(s.iter().copied());
        while r.len() > cap {
            r.pop_front();
        }
        let mut a = self.acc.lock();
        for v in s {
            a.0 += (*v as f64) * (*v as f64);
        }
        a.1 += s.len() as u64;
        *self.total_samples.lock() += s.len() as u64;
    }
    /// RMS since last call (0..1 scale).
    pub fn take_level(&self) -> f32 {
        let mut a = self.acc.lock();
        let l = if a.1 == 0 { 0.0 } else { (a.0 / a.1 as f64).sqrt() as f32 };
        *a = (0.0, 0);
        l
    }
    pub fn snapshot(&self) -> Vec<f32> {
        self.ring.lock().iter().copied().collect()
    }
    /// What was heard in the last `n` samples' worth of time, copied (empty after a long silence).
    pub fn snapshot_tail(&self, n: usize) -> Vec<f32> {
        let r = self.ring.lock();
        let quiet = self.last.lock().map_or(0.0, |t| t.elapsed().as_secs_f32());
        let keep = if quiet > 0.5 { n.saturating_sub((quiet * SR as f32) as usize) } else { n };
        r.iter().skip(r.len().saturating_sub(keep)).copied().collect()
    }
    pub fn running(&self) -> bool {
        self.stop.lock().is_some()
    }
    pub fn stop(&self) {
        if let Some(tx) = self.stop.lock().take() {
            let _ = tx.send(Ctl::Stop);
        }
    }
}

/// Linear resampler with carried state (adequate for speech; no anti-alias filter).
struct Resampler {
    step: f64,
    pos: f64,
    last: f32,
}
impl Resampler {
    fn new(in_rate: u32) -> Self {
        Self { step: in_rate as f64 / SR as f64, pos: 0.0, last: 0.0 }
    }
    fn run(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        let l = input.len() as f64;
        // virtual stream: [last, input...]
        let get = |i: usize, last: f32| if i == 0 { last } else { input[i - 1] };
        while self.pos < l {
            let i = self.pos.floor() as usize;
            let f = (self.pos - i as f64) as f32;
            let a = get(i, self.last);
            let b = get(i + 1, self.last);
            out.push(a + (b - a) * f);
            self.pos += self.step;
        }
        self.pos -= l;
        self.last = *input.last().unwrap();
    }
}

fn build<T>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    ch: Arc<Channel>,
    seg: Option<Sender<Vec<f32>>>,
    ctl: Sender<Ctl>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let n = cfg.channels as usize;
    let ch2 = ch.clone();
    let mut rs = Resampler::new(cfg.sample_rate.0);
    let mut mono: Vec<f32> = Vec::new();
    let mut out: Vec<f32> = Vec::new();
    dev.build_input_stream(
        cfg,
        move |data: &[T], _| {
            mono.clear();
            out.clear();
            for fr in data.chunks(n) {
                let s: f32 = fr.iter().map(|v| f32::from_sample(*v)).sum::<f32>() / n as f32;
                mono.push(s);
            }
            rs.run(&mono, &mut out);
            ch.push(&out);
            if let Some(tx) = &seg {
                let _ = tx.send(out.clone());
            }
        },
        {
            let name = ch2.name;
            move |e| {
                eprintln!("audio stream error: {e}");
                crate::diag::event_throttled("audio_error", serde_json::json!({"channel": name, "err": e.to_string()}), 5000);
                let _ = ctl.send(Ctl::Dead(e.to_string()));
            }
        },
        None,
    )
    .map_err(|e| e.to_string())
}

/// Start capturing. `loopback=true` captures what the default output device plays (system audio).
/// `seg` receives 16 kHz mono chunks for the speech segmenter.
pub fn start(ch: Arc<Channel>, loopback: bool, seg: Option<Sender<Vec<f32>>>) -> Result<(), String> {
    if ch.running() {
        return Ok(());
    }
    ch.forget(); // nothing from before the last pause
    let (stop_tx, stop_rx) = channel::<Ctl>();
    let (ready_tx, ready_rx) = channel::<Result<(), String>>();
    let ch2 = ch.clone();
    let ctl = stop_tx.clone();
    std::thread::Builder::new()
        .name(format!("audio-{}", ch.name))
        .spawn(move || {
            // cpal streams are !Send: build, play and drop all on this thread.
            match open(&ch2, loopback, seg.clone(), ctl.clone()) {
                Ok((stream, device)) => {
                    let _ = ready_tx.send(Ok(()));
                    supervise(&ch2, loopback, seg, ctl, &stop_rx, stream, device);
                    crate::diag::event("audio_stopped", serde_json::json!({"channel": ch2.name}));
                }
                Err(e) => {
                    crate::diag::event("audio_start_failed", serde_json::json!({"channel": ch2.name, "err": e}));
                    let _ = ready_tx.send(Err(e));
                }
            }
        })
        .map_err(|e| e.to_string())?;
    ready_rx.recv().map_err(|e| e.to_string())??;
    // on, off, on while a slow device was still opening: the earlier stream must not live on unseen
    if let Some(old) = ch.stop.lock().replace(stop_tx) {
        let _ = old.send(Ctl::Stop);
    }
    Ok(())
}

fn default_device(loopback: bool) -> Option<String> {
    let host = cpal::default_host();
    let d = if loopback { host.default_output_device() } else { host.default_input_device() };
    d.and_then(|d| d.name().ok())
}

/// Open and play a stream on the current default device; also returns that device's name.
fn open(ch: &Arc<Channel>, loopback: bool, seg: Option<Sender<Vec<f32>>>, ctl: Sender<Ctl>) -> Result<(cpal::Stream, String), String> {
    let host = cpal::default_host();
    let (dev, cfg) = if loopback {
        let d = host.default_output_device().ok_or("no output device")?;
        let c = d.default_output_config().map_err(|e| e.to_string())?;
        (d, c)
    } else {
        let d = host.default_input_device().ok_or("no microphone")?;
        let c = d.default_input_config().map_err(|e| e.to_string())?;
        (d, c)
    };
    let sc: cpal::StreamConfig = cfg.clone().into();
    let name = dev.name().unwrap_or_default();
    crate::diag::event("audio_device", serde_json::json!({"channel": ch.name, "loopback": loopback, "device": name, "rate": sc.sample_rate.0, "channels": sc.channels, "format": format!("{:?}", cfg.sample_format())}));
    let st = match cfg.sample_format() {
        cpal::SampleFormat::F32 => build::<f32>(&dev, &sc, ch.clone(), seg, ctl),
        cpal::SampleFormat::I16 => build::<i16>(&dev, &sc, ch.clone(), seg, ctl),
        cpal::SampleFormat::U16 => build::<u16>(&dev, &sc, ch.clone(), seg, ctl),
        f => Err(format!("unsupported sample format {f:?}")),
    }?;
    st.play().map_err(|e| e.to_string())?;
    Ok((st, name))
}

/// Hold the stream until stop(). If it dies, or the default device changes, move to the current default device;
/// when that is impossible, say so (`crate::sense_failed`) instead of staying "on" and deaf.
fn supervise(ch: &Arc<Channel>, loopback: bool, seg: Option<Sender<Vec<f32>>>, ctl: Sender<Ctl>, rx: &Receiver<Ctl>, stream: cpal::Stream, mut device: String) {
    let mut stream = Some(stream);
    let mut restarted: Option<Instant> = None;
    let mut deaths = 0u32;
    loop {
        let dead = match rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ctl::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(Ctl::Dead(e)) => Some(e),
            Err(RecvTimeoutError::Timeout) => match default_device(loopback) {
                Some(now) if now != device => None,
                _ => continue,
            },
        };
        drop(stream.take());
        if let Some(e) = &dead {
            deaths = if restarted.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) { deaths + 1 } else { 1 };
            if deaths > 5 {
                return fail(ch, rx, e);
            }
        }
        // a device that just went away takes a moment to be replaced
        let mut last = dead.unwrap_or_default();
        for _ in 0..6 {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Ctl::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                _ => {} // further errors from the old stream
            }
            match open(ch, loopback, seg.clone(), ctl.clone()) {
                Ok((s, name)) => {
                    stream = Some(s);
                    device = name;
                    break;
                }
                Err(e) => last = e,
            }
        }
        if stream.is_none() {
            return fail(ch, rx, &last);
        }
        restarted = Some(Instant::now());
    }
}

fn fail(ch: &Arc<Channel>, rx: &Receiver<Ctl>, reason: &str) {
    crate::diag::event("audio_failed", serde_json::json!({"channel": ch.name, "err": reason}));
    // stopped by the user while we were retrying: nothing to report
    if rx.try_iter().any(|c| matches!(c, Ctl::Stop)) {
        return;
    }
    ch.stop.lock().take();
    let sense = match ch.name {
        "mic" => "mic",
        "system" => "sys",
        _ => return, // push-to-talk and tests report their own errors
    };
    if let Some(app) = crate::orb::app() {
        crate::sense_failed(app, sense, reason);
    }
}
