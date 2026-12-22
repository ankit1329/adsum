//! STT model catalogue + in-app download (sherpa-onnx release archives, .tar.bz2).
//! Everything is cleaned up automatically: stray `.part` files and half-extracted folders are removed at startup.
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tier {
    Tiny,
    Base,
    Parakeet,
}

impl Tier {
    pub const ALL: [Tier; 3] = [Tier::Tiny, Tier::Base, Tier::Parakeet];
    pub fn id(self) -> &'static str {
        match self {
            Tier::Tiny => "tiny",
            Tier::Base => "base",
            Tier::Parakeet => "parakeet",
        }
    }
    pub fn parse(s: &str) -> Option<Tier> {
        Tier::ALL.into_iter().find(|t| t.id() == s)
    }
    /// Release archive / folder name.
    pub fn name(self) -> &'static str {
        match self {
            Tier::Tiny => "sherpa-onnx-moonshine-tiny-en-int8",
            Tier::Base => "sherpa-onnx-moonshine-base-en-int8",
            Tier::Parakeet => "sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8",
        }
    }
    /// Substring that identifies an installed folder of this tier.
    pub fn key(self) -> &'static str {
        match self {
            Tier::Tiny => "moonshine-tiny",
            Tier::Base => "moonshine-base",
            Tier::Parakeet => "parakeet",
        }
    }
    pub fn approx_mb(self) -> u64 {
        match self {
            Tier::Tiny => 108,
            Tier::Base => 280,
            Tier::Parakeet => 482,
        }
    }
    fn url(self) -> String {
        let base = std::env::var("ADSUM_MODEL_BASE_URL").unwrap_or_else(|_| "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models".into());
        format!("{}/{}.tar.bz2", base.trim_end_matches('/'), self.name())
    }
}

/// Installed folder (has tokens.txt) for a tier.
pub fn find(models_dir: &Path, t: Tier) -> Option<PathBuf> {
    std::fs::read_dir(models_dir).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.is_dir()
            && p.join("tokens.txt").exists()
            && p.file_name().map(|n| n.to_string_lossy().to_lowercase().contains(t.key())).unwrap_or(false)
    })
}

/// Which tier a model folder belongs to.
pub fn tier_of(dir: &Path) -> Option<Tier> {
    let n = dir.file_name()?.to_string_lossy().to_lowercase();
    Tier::ALL.into_iter().find(|t| n.contains(t.key()))
}

/// Delete stray `*.part` downloads and half-extracted `sherpa-onnx-*` folders (no tokens.txt).
pub fn cleanup(models_dir: &Path) {
    let Ok(rd) = std::fs::read_dir(models_dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if p.is_file() && name.ends_with(".part") {
            let _ = std::fs::remove_file(&p);
        } else if p.is_dir() && name.starts_with("sherpa-onnx-") && !p.join("tokens.txt").exists() {
            let _ = std::fs::remove_dir_all(&p);
        }
    }
}

struct Counter<R> {
    inner: R,
    done: std::sync::Arc<std::sync::atomic::AtomicU64>,
}
impl<R: Read> Read for Counter<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.done.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(n)
    }
}

/// Download + extract a tier into `models_dir`. `progress(stage, done_bytes, total_bytes)`; stage is "download" or "extract".
/// On any failure the partial files are removed.
pub fn download(t: Tier, models_dir: &Path, progress: &dyn Fn(&str, u64, u64)) -> Result<PathBuf, String> {
    std::fs::create_dir_all(models_dir).map_err(|e| format!("cannot create models folder: {e}"))?;
    let part = models_dir.join(format!("{}.tar.bz2.part", t.name()));
    let target = models_dir.join(t.name());
    let r = (|| -> Result<PathBuf, String> {
        let target = target.clone();
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(20))
            // blocking client: applies to the headers and to each read, not to the whole download, so a stalled
            // connection fails (and can be retried) instead of hanging forever
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| e.to_string())?;
        let mut resp = client.get(t.url()).send().map_err(|e| format!("download failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("download failed: HTTP {}", resp.status()));
        }
        let total = resp.content_length().unwrap_or(t.approx_mb() * 1_000_000);
        {
            let mut f = std::fs::File::create(&part).map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 64 * 1024];
            let (mut done, mut last) = (0u64, std::time::Instant::now());
            loop {
                let n = resp.read(&mut buf).map_err(|e| format!("download interrupted: {e}"))?;
                if n == 0 {
                    break;
                }
                f.write_all(&buf[..n]).map_err(|e| format!("disk write failed: {e}"))?;
                done += n as u64;
                if last.elapsed().as_millis() > 250 {
                    progress("download", done, total);
                    last = std::time::Instant::now();
                }
            }
            f.flush().map_err(|e| e.to_string())?;
            if done < total && resp.content_length().is_some() {
                return Err("download incomplete".into());
            }
            progress("download", done, done);
        }
        // extract (pure-Rust bzip2 backend)
        let size = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(1);
        let file = std::fs::File::open(&part).map_err(|e| e.to_string())?;
        let read_done = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counter = Counter { inner: file, done: read_done.clone() };
        let mut ar = tar::Archive::new(bzip2::read::BzDecoder::new(counter));
        progress("extract", 0, size);
        let mut last = std::time::Instant::now();
        for entry in ar.entries().map_err(|e| format!("bad archive: {e}"))? {
            let mut entry = entry.map_err(|e| format!("bad archive: {e}"))?;
            entry.unpack_in(models_dir).map_err(|e| format!("extract failed: {e}"))?;
            if last.elapsed().as_millis() > 250 {
                let done = read_done.load(std::sync::atomic::Ordering::Relaxed);
                progress("extract", done.min(size), size);
                last = std::time::Instant::now();
            }
        }
        let _ = std::fs::remove_file(&part);
        if !target.join("tokens.txt").exists() {
            return Err("archive extracted but tokens.txt is missing".into());
        }
        Ok(target)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_dir_all(&target);
    }
    r
}
