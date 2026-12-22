//! Speech engine control: model download, tier switching, SNR policy monitor, accurate re-check.
use crate::models::{self, Tier};
use crate::{emit_state, orb, stt, tiering, AppState};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::AppHandle;


pub(crate) type App = Option<AppHandle>;

#[derive(Default)]
pub(crate) struct Eng {
    pub(crate) current: Option<Tier>,
    /// tier the auto policy (or a pin) currently wants; None = default (tiny)
    pub(crate) desired: Option<Tier>,
    downloading: Option<Tier>,
    switching: bool,
    monitor: bool,
}

fn notify(app: &App, st: &AppState) {
    if let Some(a) = app {
        emit_state(a, st);
    }
}

pub(crate) fn audio_on(st: &AppState) -> bool {
    let f = *st.flags.lock();
    f.mic || f.sys
}

fn set_status(app: &App, st: &AppState, s: String) {
    *st.stt_status.lock() = s;
    notify(app, st);
}

pub(crate) fn current_status(st: &AppState) -> String {
    match st.slot.lock().as_ref() {
        Some(s) => format!("STT: {}", s.model_name),
        None => "STT idle (loads when audio is on)".into(),
    }
}

fn want_tier(st: &AppState) -> Tier {
    st.settings.lock().pin().or(st.eng.lock().desired).unwrap_or(Tier::Tiny)
}

/// Tell the user when audio is on but nothing can be transcribed.
fn warn(app: &App, text: String) {
    if let Some(a) = app {
        crate::panel::notice(a, text, true);
    }
}

/// Make sure a recognizer is loaded (or being downloaded) once an audio sense is on.
/// A running download never blocks loading a model that is already installed.
pub(crate) fn ensure_stt(app: &App, st: &Arc<AppState>) {
    if st.slot.lock().is_some() {
        return;
    }
    let downloading = {
        let e = st.eng.lock();
        if e.switching {
            return;
        }
        e.downloading
    };
    let Some(dir) = stt::models_dir() else {
        set_status(app, st, "STT: no models folder".into());
        return;
    };
    let want = want_tier(st);
    // the tier being downloaded may be half-extracted: leave it alone
    if downloading != Some(want) {
        if let Some(p) = models::find(&dir, want) {
            load_into_slot(app, st, p, Some(want));
            return;
        }
    }
    let pinned = st.settings.lock().pin().is_some();
    if let Some(p) = stt::find_model(&dir).filter(|p| downloading.is_none() || models::tier_of(p) != downloading) {
        // something else is installed: use it now, fetch the pinned tier in the background
        load_into_slot(app, st, p.clone(), models::tier_of(&p));
        if pinned {
            start_download(app, st, want);
        }
        return;
    }
    start_download(app, st, want);
}

/// Load a model folder and swap it into the shared slot (old recognizer is dropped after the new one is ready).
fn load_into_slot(app: &App, st: &Arc<AppState>, path: std::path::PathBuf, tier: Option<Tier>) {
    {
        let mut e = st.eng.lock();
        if e.switching {
            return;
        }
        e.switching = true;
    }
    let t = Instant::now();
    let r = stt::load_managed(&path);
    let secs = t.elapsed().as_secs_f32();
    match r {
        Ok(s) => {
            let name = s.model_name.clone();
            let old = st.slot.lock().replace(Arc::new(s));
            let had_old = old.is_some();
            drop(old);
            st.eng.lock().current = tier;
            if let Some(t) = tier {
                crate::hygiene::touch(t);
            }
            eprintln!("[stt] loaded {name} in {secs:.2}s{}", if had_old { " (replaced previous)" } else { "" });
            crate::diag::event("stt_load", serde_json::json!({"model": name, "tier": tier.map(|t| t.id()), "load_s": (secs * 100.0).round() / 100.0, "replaced": had_old, "private_mb": crate::diag::private_mb()}));
            set_status(app, st, format!("STT: {name}"));
        }
        Err(e) => {
            crate::diag::event("stt_load_failed", serde_json::json!({"path": path.file_name().map(|n| n.to_string_lossy().into_owned()), "err": e}));
            set_status(app, st, format!("STT load failed: {e}"));
            if audio_on(st) && st.slot.lock().is_none() {
                warn(app, format!("The speech model failed to load, so nothing is being transcribed: {e}"));
            }
        }
    }
    // audio went off while we were loading: don't keep a model (and its worker process) around
    if !audio_on(st) && st.slot.lock().take().is_some() {
        st.eng.lock().current = None;
        set_status(app, st, "STT idle (loads when audio is on)".into());
    }
    st.eng.lock().switching = false;
    orb::trim_memory();
}

fn switch_to(app: &App, st: &Arc<AppState>, tier: Tier) {
    if st.eng.lock().current == Some(tier) {
        return;
    }
    if let Some(p) = stt::models_dir().and_then(|d| models::find(&d, tier)) {
        load_into_slot(app, st, p, Some(tier));
    }
}

/// Switch now if installed, else download first (the current model keeps transcribing meanwhile).
fn change_tier(app: &App, st: &Arc<AppState>, tier: Tier) {
    if stt::models_dir().and_then(|d| models::find(&d, tier)).is_some() {
        switch_to(app, st, tier);
    } else {
        start_download(app, st, tier);
    }
}

fn start_download(app: &App, st: &Arc<AppState>, tier: Tier) {
    {
        let mut e = st.eng.lock();
        if e.downloading.is_some() {
            return;
        }
        e.downloading = Some(tier);
    }
    let Some(dir) = stt::models_dir() else {
        st.eng.lock().downloading = None;
        return;
    };
    let (app, st) = (app.clone(), st.clone());
    let _ = std::thread::Builder::new().name("model-dl".into()).spawn(move || {
        let t0 = Instant::now();
        set_status(&app, &st, format!("Downloading {} model...", tier.id()));
        let r = models::download(tier, &dir, &|stage, done, total| {
            let pct = (done * 100 / total.max(1)).min(100);
            if pct % 10 == 0 {
                crate::diag::event_throttled(&format!("model_dl_{}", tier.id()), serde_json::json!({"tier": tier.id(), "stage": stage, "pct": pct, "done_mb": done / 1_000_000, "total_mb": total / 1_000_000}), 1500);
            }
            let msg = if stage == "download" {
                format!("Downloading {} model {pct}% ({}/{} MB)", tier.id(), done / 1_000_000, total / 1_000_000)
            } else {
                format!("Unpacking {} model {pct}%", tier.id())
            };
            set_status(&app, &st, msg);
        });
        st.eng.lock().downloading = None;
        match r {
            Ok(_) => {
                eprintln!("[models] {} downloaded+extracted in {:.1}s", tier.id(), t0.elapsed().as_secs_f32());
                crate::diag::event("model_downloaded", serde_json::json!({"tier": tier.id(), "secs": t0.elapsed().as_secs_f32()}));
                if audio_on(&st) && want_tier(&st) == tier {
                    switch_to(&app, &st, tier);
                } else {
                    set_status(&app, &st, current_status(&st));
                }
                // e.g. the re-check model finished while the slot was empty
                if audio_on(&st) {
                    ensure_stt(&app, &st);
                }
            }
            Err(e) => {
                eprintln!("[models] {} download failed: {e}", tier.id());
                crate::diag::event("model_download_failed", serde_json::json!({"tier": tier.id(), "err": e.to_string(), "secs": t0.elapsed().as_secs_f32()}));
                let cur = current_status(&st);
                let msg = if st.slot.lock().is_some() { format!("{cur} ({} download failed: {e})", tier.id()) } else { format!("Model download failed: {e}") };
                set_status(&app, &st, msg);
                if audio_on(&st) && st.slot.lock().is_none() {
                    if let Some(p) = stt::models_dir().and_then(|d| stt::find_model(&d)) {
                        // another installed model will do (loaded directly: no immediate re-download)
                        let t = models::tier_of(&p);
                        load_into_slot(&app, &st, p, t);
                    } else {
                        warn(&app, format!("The speech model download failed, so nothing is being transcribed. Turn audio off and on to retry. ({e})"));
                    }
                }
            }
        }
    });
}

/// Background watcher while audio is on: applies the SNR policy (auto mode only).
pub(crate) fn ensure_monitor(app: &App, st: &Arc<AppState>) {
    {
        let mut e = st.eng.lock();
        if e.monitor {
            return;
        }
        e.monitor = true;
    }
    let (app, st) = (app.clone(), st.clone());
    let _ = std::thread::Builder::new().name("tier-monitor".into()).spawn(move || {
        let mut pol = tiering::Policy::from_env();
        loop {
            std::thread::sleep(Duration::from_millis(500));
            if !audio_on(&st) {
                st.eng.lock().monitor = false;
                break;
            }
            if st.settings.lock().pin().is_some() {
                pol.reset();
                continue;
            }
            let (cur, busy) = {
                let e = st.eng.lock();
                (e.current, e.switching)
            };
            let Some(cur) = cur else { continue };
            if busy {
                continue;
            }
            let snr = worst_snr(&st);
            // noise went away while base was still downloading: no point loading it afterwards
            if cur == Tier::Tiny && snr.map_or(false, |v| v > tiering::HIGH_DB) {
                st.eng.lock().desired = Some(Tier::Tiny);
            }
            if let Some(t) = pol.step(Instant::now(), cur, snr) {
                eprintln!("[tier] policy -> {} (worst SNR {:.1} dB)", t.id(), snr.unwrap_or(0.0));
                crate::diag::event("tier_switch", serde_json::json!({"from": cur.id(), "to": t.id(), "snr_db": snr, "reason": "auto policy"}));
                st.eng.lock().desired = Some(t);
                change_tier(&app, &st, t);
            }
        }
    });
}

/// SNR that may trigger Base: the MIC channel only (benchmark: Base is worse than Tiny on call/system audio;
/// it only wins on a noisy mic). The system-audio SNR is measured and shown but never switches tiers.
pub(crate) fn worst_snr(st: &AppState) -> Option<f32> {
    if st.flags.lock().mic { st.mic_meter.get() } else { None }
}

pub(crate) fn apply_tier_setting(app: &App, st: &Arc<AppState>) {
    if !audio_on(st) {
        return;
    }
    let cur = st.eng.lock().current;
    let pin = st.settings.lock().pin();
    match pin {
        Some(t) if cur != Some(t) => {
            crate::diag::event("tier_switch", serde_json::json!({"from": cur.map(|c| c.id()), "to": t.id(), "reason": "pinned in settings"}));
            change_tier(app, st, t)
        }
        None if cur == Some(Tier::Parakeet) => {
            st.eng.lock().desired = Some(Tier::Tiny);
            change_tier(app, st, Tier::Tiny);
        }
        _ => {}
    }
}

fn rms(s: &[f32]) -> f32 {
    if s.is_empty() { 0.0 } else { (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt() }
}

/// Run the parakeet model in `parakeet_dir` over each (who, audio) window. Returns texts and (load s, decode s). The model is dropped on return.
pub(crate) fn recheck_core(parakeet_dir: &std::path::Path, windows: &[(&'static str, Vec<f32>)]) -> Result<(Vec<(&'static str, String)>, f32, f32), String> {
    let t0 = Instant::now();
    let m = stt::load_managed(parakeet_dir)?;
    let load = t0.elapsed().as_secs_f32();
    let t1 = Instant::now();
    let out = windows.iter().map(|(w, a)| (*w, m.transcribe(a))).filter(|(_, t)| !t.is_empty()).collect();
    let dec = t1.elapsed().as_secs_f32();
    drop(m);
    Ok((out, load, dec))
}

/// Is the loaded model (named after its folder) the one in `dir`?
fn same_model(live: Option<&str>, dir: &std::path::Path) -> bool {
    live.is_some() && live == dir.file_name().and_then(|n| n.to_str())
}

/// Accurate re-check of the last 30 s per active channel (setting, default off). Returns replacement texts and a note.
pub(crate) fn recheck(app: &App, st: &Arc<AppState>) -> (Vec<(&'static str, String)>, Option<String>) {
    let f = *st.flags.lock();
    if !st.settings.lock().recheck || !(f.mic || f.sys) {
        return (vec![], None);
    }
    let Some(p) = stt::models_dir().and_then(|d| models::find(&d, Tier::Parakeet)) else {
        start_download(app, st, Tier::Parakeet);
        return (vec![], Some("re-check skipped: accurate model is downloading".into()));
    };
    // the lines already came from this model: a second copy costs ~1.2 GB and makes the question wait
    if same_model(st.slot.lock().as_ref().map(|s| s.model_name.as_str()), &p) {
        return (vec![], None);
    }
    crate::hygiene::touch(Tier::Parakeet);
    let t = Instant::now();
    let mut wins: Vec<(&'static str, Vec<f32>)> = vec![];
    for (who, ch, on) in [("Me", &st.mic, f.mic), ("Them", &st.sys, f.sys)] {
        if on {
            let a = ch.snapshot_tail(30 * 16_000);
            if a.len() > 8_000 && rms(&a) > 0.001 {
                wins.push((who, a));
            }
        }
    }
    if wins.is_empty() {
        return (vec![], None);
    }
    match recheck_core(&p, &wins) {
        Ok((out, load, dec)) => {
            orb::trim_memory();
            let total = t.elapsed().as_secs_f32();
            eprintln!("[recheck] +{total:.2}s (load {load:.2}s, decode {dec:.2}s, {} ch)", wins.len());
            crate::diag::event("recheck", serde_json::json!({"total_s": total, "load_s": load, "decode_s": dec, "channels": wins.len(), "private_mb": crate::diag::private_mb()}));
            (out, Some(format!("re-check +{total:.1}s (load {load:.1}s, decode {dec:.1}s)")))
        }
        Err(e) => {
            crate::diag::event("recheck_failed", serde_json::json!({"err": e}));
            (vec![], Some(format!("re-check failed: {e}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::same_model;
    use std::path::Path;

    #[test]
    fn recheck_is_skipped_only_when_the_accurate_model_is_live() {
        let p = Path::new("models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8");
        assert!(same_model(Some("sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8"), p));
        assert!(!same_model(Some("sherpa-onnx-moonshine-tiny-en-int8"), p));
        assert!(!same_model(None, p));
    }
}
