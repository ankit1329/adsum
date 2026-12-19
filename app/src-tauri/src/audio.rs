//! Audio capture (mic + WASAPI loopback via cpal), 16 kHz mono f32, bounded in-memory ring.
//! Nothing here ever touches disk.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SizedSample};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;

pub const SR: u32 = 16_000;
const RING_SECS: usize = 30; // also the window for the "accurate re-check on ask"

pub struct Channel {
    pub name: &'static str,
    ring: Mutex<VecDeque<f32>>,
    /// (sum of squares, count) since the last level read
    acc: Mutex<(f64, u64)>,
    stop: Mutex<Option<Sender<()>>>,
    pub total_samples: Mutex<u64>,
}

impl Channel {
    pub fn new(name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            name,
            ring: Mutex::new(VecDeque::with_capacity(SR as usize * RING_SECS)),
            acc: Mutex::new((0.0, 0)),
            stop: Mutex::new(None),
            total_samples: Mutex::new(0),
        })
    }
    fn push(&self, s: &[f32]) {
        let mut r = self.ring.lock();
        r.extend(s.iter().copied());
        let cap = SR as usize * RING_SECS;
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
    /// Last `n` samples (most recent audio), copied.
    pub fn snapshot_tail(&self, n: usize) -> Vec<f32> {
        let r = self.ring.lock();
        r.iter().skip(r.len().saturating_sub(n)).copied().collect()
    }
    pub fn running(&self) -> bool {
        self.stop.lock().is_some()
    }
    pub fn stop(&self) {
        if let Some(tx) = self.stop.lock().take() {
            let _ = tx.send(());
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
    let (stop_tx, stop_rx) = channel::<()>();
    let (ready_tx, ready_rx) = channel::<Result<(), String>>();
    let ch2 = ch.clone();
    std::thread::Builder::new()
        .name(format!("audio-{}", ch.name))
        .spawn(move || {
            // cpal streams are !Send: build, play and drop all on this thread.
            let host = cpal::default_host();
            let setup = (|| -> Result<cpal::Stream, String> {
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
                crate::diag::event("audio_device", serde_json::json!({"channel": ch2.name, "loopback": loopback, "device": dev.name().unwrap_or_default(), "rate": sc.sample_rate.0, "channels": sc.channels, "format": format!("{:?}", cfg.sample_format())}));
                let st = match cfg.sample_format() {
                    cpal::SampleFormat::F32 => build::<f32>(&dev, &sc, ch2.clone(), seg),
                    cpal::SampleFormat::I16 => build::<i16>(&dev, &sc, ch2.clone(), seg),
                    cpal::SampleFormat::U16 => build::<u16>(&dev, &sc, ch2.clone(), seg),
                    f => Err(format!("unsupported sample format {f:?}")),
                }?;
                st.play().map_err(|e| e.to_string())?;
                Ok(st)
            })();
            match setup {
                Ok(stream) => {
                    let _ = ready_tx.send(Ok(()));
                    let _ = stop_rx.recv(); // blocks until stop() or channel dropped
                    drop(stream);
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
    *ch.stop.lock() = Some(stop_tx);
    Ok(())
}
