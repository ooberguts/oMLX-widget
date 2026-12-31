//! The speedometer: what the host's `/live` says, and what to show for it.
//! Sources/live.swift has the same rules, except that the Mac's scale ends at the
//! fastest steady speed rather than the best average.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use hmac::digest::{KeyInit, Mac};
use hmac::Hmac;
use serde_json::Value;
use sha2::Sha256;

/// Nothing real is faster than this, in tokens per second.
pub const FASTEST: f64 = 10_000.0;
/// How many readings, one a second, the maximum is an average of.
const RUN: usize = 5;
/// How long the maximum has to hold before it is written.
const SETTLE: Duration = Duration::from_secs(5);
/// How long a test reply stands in for a live speed.
const TEST_SHOWN: Duration = Duration::from_secs(10);

/// `v` if it is a speed worth scaling a gauge to.
pub fn believable(v: f64) -> Option<f64> {
    (v.is_finite() && v > 0.0 && v <= FASTEST).then_some(v)
}

/// Shows that this computer holds the key without sending it.
pub fn proof(key: &str, nonce: &[u8]) -> Option<[u8; 32]> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).ok()?;
    mac.update(b"omlx-live-v1");
    mac.update(nonce);
    Some(mac.finalize().into_bytes().into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Writing,
    Reading,
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    pub state: State,
    pub tps: f64,
    /// Past the first moments of a reply, whose rates are nonsense.
    pub steady: bool,
}

pub fn parse(reply: &Value) -> Option<Reading> {
    if reply["v"].as_u64() != Some(1) {
        return None;
    }
    Some(Reading {
        state: match reply["state"].as_str()? {
            "writing" => State::Writing,
            "reading" => State::Reading,
            "idle" => State::Idle,
            _ => return None,
        },
        tps: reply["tps"]
            .as_f64()
            .filter(|v| (0.0..=FASTEST).contains(v))?,
        steady: reply["steady"].as_bool()?,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shows {
    /// Nothing has answered yet.
    Waiting,
    Writing,
    Reading,
    Idle,
    /// There is no live speed, so the host's average.
    Average,
    Test,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub shows: Shows,
    pub value: Option<f64>,
    /// The speed at the far end of the scale.
    pub full: f64,
}

impl View {
    /// Where the needle points, 0 to 1.
    pub fn fraction(&self, speed: f64) -> f64 {
        (speed / self.full).clamp(0.0, 1.0)
    }
}

/// The speedometer of one host.
#[derive(Clone, Debug, Default)]
pub struct Gauge {
    max: Option<f64>,
    /// The latest speeds of unbroken steady writing, at most `RUN`.
    run: VecDeque<f64>,
    reading: Option<Reading>,
    failures: u32,
    test: Option<(f64, Instant)>,
    unsaved: Option<Instant>,
}

impl Gauge {
    pub fn new(max: Option<f64>) -> Gauge {
        Gauge {
            max: max.and_then(believable),
            ..Gauge::default()
        }
    }

    /// The best average speed held for `RUN` seconds of writing.
    pub fn max(&self) -> Option<f64> {
        self.max
    }

    pub fn unavailable(&self) -> bool {
        self.failures >= 3
    }

    /// Time between polls.
    pub fn interval(&self) -> Duration {
        Duration::from_secs(if self.unavailable() { 15 } else { 1 })
    }

    /// The outcome of one poll, None if it failed.
    pub fn sample(&mut self, reading: Option<Reading>, now: Instant) {
        let Some(r) = reading else {
            self.failures = self.failures.saturating_add(1);
            return;
        };
        self.failures = 0;
        self.test = None;
        self.reading = Some(r);
        if r.state != State::Writing || !r.steady {
            self.run.clear();
            return;
        }
        self.run.push_back(r.tps);
        if self.run.len() > RUN {
            self.run.pop_front();
        }
        if self.run.len() < RUN {
            return;
        }
        let mean = self.run.iter().sum::<f64>() / RUN as f64;
        if let Some(v) = believable(mean).filter(|v| *v > self.max.unwrap_or(0.0)) {
            self.max = Some(v);
            self.unsaved = Some(now);
        }
    }

    /// The speed of a test reply, used only while there is no live speed. Too
    /// short a reply to count towards the maximum.
    pub fn test_speed(&mut self, tps: f64, now: Instant) {
        if self.unavailable() {
            self.test = believable(tps).map(|v| (v, now + TEST_SHOWN));
        }
    }

    pub fn reset(&mut self) {
        self.max = None;
        self.run.clear();
        self.unsaved = None;
    }

    /// True once when the maximum should be written: it has held for a while, or
    /// the app is `closing`.
    pub fn due_save(&mut self, now: Instant, closing: bool) -> bool {
        let due = self
            .unsaved
            .is_some_and(|since| closing || now.duration_since(since) >= SETTLE);
        if due {
            self.unsaved = None;
        }
        due
    }

    pub fn view(&self, average: Option<f64>, now: Instant) -> View {
        let average = average.and_then(believable);
        let (shows, value) = if self.unavailable() {
            match self.test.filter(|(_, until)| *until > now) {
                Some((tps, _)) => (Shows::Test, Some(tps)),
                None => (Shows::Average, average),
            }
        } else {
            match self.reading {
                Some(r) => match r.state {
                    State::Writing => (Shows::Writing, Some(r.tps)),
                    State::Reading => (Shows::Reading, Some(0.0)),
                    State::Idle => (Shows::Idle, Some(0.0)),
                },
                None => (Shows::Waiting, None),
            }
        };
        let known = self.max.into_iter().chain(average);
        View {
            shows,
            value,
            full: known.reduce(f64::max).unwrap_or(50.0),
        }
    }
}

/// 112, 89.6: one decimal, only when there is one.
pub fn short(v: f64) -> String {
    let text = format!("{v:.1}");
    text.strip_suffix(".0")
        .map(str::to_string)
        .unwrap_or(text)
}
