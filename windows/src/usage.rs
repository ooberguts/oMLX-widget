//! The Usage card: what /api/status says the host has done. The host counts
//! since its server started, for every computer that uses it.

use serde_json::Value;

/// A counter past this is nonsense rather than a lot of work.
const MOST: u64 = 1_000_000_000_000_000;
const FASTEST: f64 = 1e6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub requests: u64,
    /// Includes `cached`.
    pub prompt: u64,
    pub cached: u64,
    pub completion: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    pub totals: Totals,
    /// Seconds since the server started.
    pub uptime: Option<f64>,
    pub active: u64,
    pub waiting: u64,
    /// Average speeds in tokens per second.
    pub reading: Option<f64>,
    pub writing: Option<f64>,
}

/// The fields of a status reply, or None if it does not report its totals.
pub fn read(reply: &Value) -> Option<Stats> {
    let count = |name: &str| reply[name].as_u64().filter(|n| *n <= MOST);
    Some(Stats {
        totals: Totals {
            requests: count("total_requests")?,
            prompt: count("total_prompt_tokens")?,
            cached: count("total_cached_tokens")?,
            completion: count("total_completion_tokens")?,
        },
        uptime: reply["uptime_seconds"]
            .as_f64()
            .filter(|s| *s >= 0.0 && *s <= MOST as f64),
        active: count("active_requests").unwrap_or(0),
        waiting: count("waiting_requests").unwrap_or(0),
        reading: tps(&reply["avg_prefill_tps"]),
        writing: tps(&reply["avg_generation_tps"]),
    })
}

/// A believable speed.
pub fn tps(value: &Value) -> Option<f64> {
    value.as_f64().filter(|v| *v > 0.0 && *v <= FASTEST)
}

/// What one host has reported while the app has been open.
#[derive(Clone, Debug, Default)]
pub struct Usage {
    /// The latest reply, None if it could not be had.
    pub now: Option<Stats>,
    /// The increases seen since the first reply.
    pub opened: Totals,
    last: Option<Stats>,
}

impl Usage {
    pub fn update(&mut self, reply: Option<Stats>) {
        self.now = reply;
        let Some(now) = reply else {
            return;
        };
        if let Some(last) = self.last.replace(now) {
            let (new, old) = (now.totals, last.totals);
            // counters only go down when the server restarted: then all of them are new
            let restarted = now.uptime.zip(last.uptime).is_some_and(|(n, l)| n < l)
                || new.requests < old.requests
                || new.prompt < old.prompt
                || new.cached < old.cached
                || new.completion < old.completion;
            let from = if restarted { Totals::default() } else { old };
            let add = |sum: &mut u64, new: u64, from: u64| *sum = sum.saturating_add(new - from);
            add(&mut self.opened.requests, new.requests, from.requests);
            add(&mut self.opened.prompt, new.prompt, from.prompt);
            add(&mut self.opened.cached, new.cached, from.cached);
            add(&mut self.opened.completion, new.completion, from.completion);
        }
    }
}

/// 950, 12.3K, 48.4M, 1.2B
pub fn compact(n: u64) -> String {
    if n < 1000 {
        return n.to_string();
    }
    let units = ["K", "M", "B", "T"];
    let mut value = n as f64 / 1000.0;
    let mut unit = 0;
    // 999.95 would print as 1000.0 of the smaller unit
    while unit < units.len() - 1 && value >= 999.95 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1}{}", units[unit])
}

pub fn speed(tps: Option<f64>) -> String {
    match tps {
        Some(v) if v < 1000.0 => format!("{v:.1} tok/s"),
        Some(v) => format!("{v:.0} tok/s"),
        None => "—".into(),
    }
}

pub fn ago(seconds: f64) -> String {
    let s = seconds as u64;
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..172_800 => format!("{} h ago", s / 3600),
        _ => format!("{} d ago", s / 86400),
    }
}

/// What the host is doing now, None when it is idle.
pub fn busy(active: u64, waiting: u64) -> Option<String> {
    let mut parts = Vec::new();
    if active > 0 {
        let s = if active == 1 { "" } else { "s" };
        parts.push(format!("Working on {active} request{s}"));
    }
    if waiting > 0 {
        parts.push(format!("{waiting} waiting"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}
