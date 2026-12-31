//! The Usage card's sums and words.

use omlx_client::usage::{self, Totals, Usage};
use serde_json::{json, Value};

fn reply(requests: u64, prompt: u64, cached: u64, completion: u64, uptime: u64) -> Value {
    json!({
        "uptime_seconds": uptime, "total_requests": requests, "total_prompt_tokens": prompt,
        "total_cached_tokens": cached, "total_completion_tokens": completion,
        "active_requests": 1, "waiting_requests": 0,
        "avg_prefill_tps": 512.25, "avg_generation_tps": 89.6,
    })
}

fn run(replies: &[Value]) -> Usage {
    let mut u = Usage::default();
    for r in replies {
        u.update(usage::read(r));
    }
    u
}

fn totals(requests: u64, prompt: u64, cached: u64, completion: u64) -> Totals {
    Totals {
        requests,
        prompt,
        cached,
        completion,
    }
}

#[test]
fn adds_the_increases_seen_since_the_first_reply() {
    let mut u = run(&[reply(5, 100, 40, 20, 100)]);
    assert_eq!(u.opened, totals(0, 0, 0, 0));
    u.update(usage::read(&reply(6, 150, 60, 30, 106)));
    u.update(usage::read(&reply(8, 400, 60, 90, 112)));
    assert_eq!(u.opened, totals(3, 300, 20, 70));
}

#[test]
fn a_restart_keeps_what_was_added_and_counts_from_zero() {
    let before = [reply(5, 100, 40, 20, 100), reply(6, 150, 60, 30, 106)];
    for (after, expected) in [
        (reply(1, 10, 0, 4, 2), totals(2, 60, 20, 14)),
        // a counter that went down says so even if the uptime does not
        (reply(1, 900, 0, 4, 200), totals(2, 950, 20, 14)),
        // so does the uptime, when every counter has passed its old value
        (reply(7, 200, 70, 40, 50), totals(8, 250, 90, 50)),
    ] {
        let mut u = run(&before);
        u.update(usage::read(&after));
        assert_eq!(u.opened, expected);
    }
}

#[test]
fn a_missed_reply_loses_nothing() {
    let mut u = run(&[reply(5, 100, 40, 20, 100), Value::Null]);
    assert!(u.now.is_none());
    u.update(usage::read(&reply(6, 150, 60, 30, 112)));
    assert_eq!(u.opened, totals(1, 50, 20, 10));
}

#[test]
fn does_not_believe_odd_values() {
    for bad in [
        json!(-1),
        json!(1.5),
        json!("7"),
        json!(null),
        json!(true),
        json!(u64::MAX),
    ] {
        let mut r = reply(1, 2, 3, 4, 5);
        r["total_prompt_tokens"] = bad.clone();
        assert!(usage::read(&r).is_none(), "{bad}");
    }
    for bad in [json!(null), json!("no"), json!([]), json!({})] {
        assert!(usage::read(&bad).is_none(), "{bad}");
    }
    let mut r = reply(1, 2, 3, 4, 5);
    r["avg_generation_tps"] = json!(0);
    r["avg_prefill_tps"] = json!(1e300);
    r["active_requests"] = json!(-2);
    r["waiting_requests"] = json!("x");
    r["uptime_seconds"] = json!(-5);
    let s = usage::read(&r).unwrap();
    assert_eq!((s.writing, s.reading, s.uptime), (None, None, None));
    assert_eq!((s.active, s.waiting), (0, 0));
}

#[test]
fn words() {
    for (n, text) in [
        (0, "0"),
        (950, "950"),
        (1000, "1.0K"),
        (12_300, "12.3K"),
        (999_999, "1.0M"),
        (48_400_000, "48.4M"),
        (1_200_000_000, "1.2B"),
        (1_000_000_000_000_000, "1000.0T"),
    ] {
        assert_eq!(usage::compact(n), text);
    }
    assert_eq!(usage::speed(Some(89.6)), "89.6 tok/s");
    assert_eq!(usage::speed(Some(12345.6)), "12346 tok/s");
    assert_eq!(usage::speed(None), "—");
    assert_eq!(usage::ago(30.0), "just now");
    assert_eq!(usage::ago(300.0), "5 min ago");
    assert_eq!(usage::ago(82_805.0), "23 h ago");
    assert_eq!(usage::ago(259_200.0), "3 d ago");
    assert_eq!(usage::busy(1, 0).as_deref(), Some("Working on 1 request"));
    assert_eq!(usage::busy(0, 2).as_deref(), Some("2 waiting"));
    assert_eq!(
        usage::busy(3, 2).as_deref(),
        Some("Working on 3 requests · 2 waiting")
    );
    assert_eq!(usage::busy(0, 0), None);
}
