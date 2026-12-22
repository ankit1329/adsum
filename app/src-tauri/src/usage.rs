//! Per-day token/dollar totals in usage.json (next to settings.json). Pruned after 62 days.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Default monthly spend limit; the user can change it in Settings.
pub const DEFAULT_BUDGET_USD: f64 = 100.0;

#[derive(Default, Clone, Serialize, Deserialize)]
struct Day {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    usd: f64,
}

/// Sonnet 5.5: $2/MTok in, $10/MTok out, cache read $0.10, cache write 1.25x input.
pub fn cost(input: u64, output: u64, cache_read: u64, cache_write: u64) -> f64 {
    cost_model("claude-sonnet-5-5", input, output, cache_read, cache_write)
}

/// Per-model USD prices per MTok. Cache write = 1.25x input (5-minute TTL).
/// Haiku 5.5: $0.10 in, $0.50 out. The other rows cover the models a server-side fallback can answer with.
/// Unknown models are billed at Sonnet 5.5 rates.
pub fn prices(model: &str) -> (f64, f64, f64) {
    // (input, output, cache read) per MTok
    if model.contains("haiku") {
        (0.10, 0.50, 0.01)
    } else if model.starts_with("claude-opus-5-5") || model.starts_with("claude-opus-5-6") {
        (4.0, 20.0, 0.20)
    } else if model.starts_with("claude-opus") {
        (5.0, 25.0, 0.50)
    } else if model == "claude-sonnet-5" {
        (2.0, 10.0, 0.20)
    } else if model.starts_with("claude-sonnet-4") {
        (3.0, 15.0, 0.30)
    } else {
        (2.0, 10.0, 0.10)
    }
}

pub fn cost_model(model: &str, input: u64, output: u64, cache_read: u64, cache_write: u64) -> f64 {
    let (pi, po, pr) = prices(model);
    (input as f64 * pi + output as f64 * po + cache_read as f64 * pr + cache_write as f64 * pi * 1.25) / 1e6
}

/// Civil date (UTC) from unix days.
fn ymd(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}
fn key(days: i64) -> String {
    let (y, m, d) = ymd(days);
    format!("{y:04}-{m:02}-{d:02}")
}
fn today_days() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64 / 86400).unwrap_or(0)
}
fn path() -> Option<std::path::PathBuf> {
    crate::tiering::Settings::path().map(|p| p.with_file_name("usage.json"))
}
fn load() -> BTreeMap<String, Day> {
    path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn add(m: &mut BTreeMap<String, Day>, today: i64, model: &str, i: u64, o: u64, cr: u64, cw: u64) {
    let d = m.entry(key(today)).or_default();
    d.input += i;
    d.output += o;
    d.cache_read += cr;
    d.cache_write += cw;
    d.usd += cost_model(model, i, o, cr, cw);
    let cutoff = key(today - 62);
    m.retain(|k, _| *k >= cutoff);
}

/// Ask, condense, memory and autopilot threads all record: one read-modify-write at a time.
static WRITE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Record one API call of any model with that model's prices.
pub fn record_model(model: &str, input: u64, output: u64, cache_read: u64, cache_write: u64) {
    let Some(p) = path() else { return };
    let _one = WRITE.lock();
    let mut m = load();
    add(&mut m, today_days(), model, input, output, cache_read, cache_write);
    let _ = crate::tiering::write_atomic(&p, &serde_json::to_string(&m).unwrap_or_default());
}

fn sums(m: &BTreeMap<String, Day>, today: i64) -> (f64, f64) {
    let t = key(today);
    let month = &t[..7];
    (m.get(&t).map(|d| d.usd).unwrap_or(0.0), m.iter().filter(|(k, _)| k.starts_with(month)).map(|(_, d)| d.usd).sum())
}

/// This calendar month's spend (UTC) in USD.
pub fn month_spend() -> f64 {
    sums(&load(), today_days()).1
}

pub fn summary(budget: f64) -> Value {
    let (today, month) = sums(&load(), today_days());
    let pct = if budget > 0.0 { month / budget * 100.0 } else { 100.0 };
    json!({"today": today, "month": month, "budget": budget, "pct": pct, "exhausted": month >= budget})
}

/// Err with a user-facing message once this month's spend has reached the budget.
pub fn check_budget(budget: f64) -> Result<(), String> {
    let m = month_spend();
    if m >= budget {
        crate::diag::event("budget", serde_json::json!({"pct": if budget > 0.0 { m / budget * 100.0 } else { 100.0 }, "exhausted": true, "refused": true}));
        return Err(format!("Monthly budget reached: ${m:.2} spent of ${budget:.0}. Raise the budget in Settings to keep asking."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates_and_prune() {
        assert_eq!(key(0), "1970-01-01");
        assert_eq!(key(20441), "2025-12-19");
        let mut m = BTreeMap::new();
        add(&mut m, 20000, "claude-sonnet-5-5", 1, 1, 0, 0);
        add(&mut m, 20100, "claude-sonnet-5-5", 1_000_000, 0, 0, 0);
        assert_eq!(m.len(), 1);
        let c = cost(1_000_000, 1_000_000, 1_000_000, 1_000_000);
        assert!((c - 14.6).abs() < 1e-9);
    }
    #[test]
    fn per_model_pricing() {
        let h = cost_model("claude-haiku-5-5", 1_000_000, 1_000_000, 1_000_000, 1_000_000);
        assert!((h - (0.10 + 0.50 + 0.01 + 0.125)).abs() < 1e-9);
        // Sonnet cache read is a flat $0.10/MTok (0.05x input)
        assert!((cost_model("claude-sonnet-5-5", 0, 0, 1_000_000, 0) - 0.10).abs() < 1e-9);
        // fallback models are priced at their own rates
        assert_eq!(prices("claude-opus-4-8"), (5.0, 25.0, 0.50));
        assert_eq!(prices("claude-sonnet-5"), (2.0, 10.0, 0.20));
        assert!((cost_model("claude-sonnet-5-5", 0, 0, 0, 1_000_000) - 2.5).abs() < 1e-9);
        let mut m = BTreeMap::new();
        add(&mut m, 20000, "claude-haiku-5-5", 1_000_000, 0, 0, 0);
        assert!((m.values().next().unwrap().usd - 0.10).abs() < 1e-9);
    }
}
