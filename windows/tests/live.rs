//! The speedometer's rules.

use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use omlx_client::live::{self, Gauge, Reading, Shows, State, View};
use serde_json::{json, Value};

fn writing(tps: f64, steady: bool) -> Option<Reading> {
    Some(Reading {
        state: State::Writing,
        tps,
        steady,
    })
}

#[test]
fn matches_the_shared_proof() {
    let v: Value = serde_json::from_str(include_str!("../../tests/live-vector.json")).unwrap();
    let bytes = |name: &str| STANDARD.decode(v[name].as_str().unwrap()).unwrap();
    let proof = live::proof(v["key"].as_str().unwrap(), &bytes("nonce")).unwrap();
    assert_eq!(proof.to_vec(), bytes("proof"));
}

#[test]
fn odd_replies_are_refused() {
    let ok = json!({"v": 1, "state": "writing", "tps": 97, "steady": true});
    assert_eq!(live::parse(&ok), writing(97.0, true));
    for (name, bad) in [
        ("v", json!(2)),
        ("state", json!("fast")),
        ("tps", json!(-1)),
        ("tps", json!(1e9)),
        ("tps", json!("9")),
        ("steady", json!(1)),
    ] {
        let mut reply = ok.clone();
        reply[name] = bad.clone();
        assert_eq!(live::parse(&reply), None, "{name} {bad}");
    }
}

#[test]
fn the_far_end_is_the_fastest_steady_speed() {
    let t = Instant::now();
    let at = |s| t + Duration::from_secs(s);
    let mut g = Gauge::default();
    assert_eq!(g.view(None, t).full, 50.0);
    assert_eq!(g.view(Some(89.6), t).full, 89.6);

    // an unsteady sample moves the needle but never raises the maximum
    g.sample(writing(962.0, false), t);
    let v = g.view(Some(89.6), t);
    assert_eq!(g.max(), None);
    assert_eq!(v.fraction(v.value.unwrap()), 1.0);

    g.sample(writing(112.0, true), at(1));
    g.sample(writing(56.0, true), at(2));
    let v = g.view(Some(89.6), at(2));
    assert_eq!((g.max(), v.full, v.fraction(56.0)), (Some(112.0), 112.0, 0.5));
    assert_eq!((v.fraction(-5.0), v.fraction(500.0)), (0.0, 1.0));

    assert!(!g.due_save(at(5), false));
    assert!(g.due_save(at(6), false));
    assert!(!g.due_save(at(60), false));
    g.sample(writing(120.0, true), at(61));
    assert!(g.due_save(at(61), true));

    g.reset();
    assert_eq!(g.max(), None);
    for bad in [f64::NAN, f64::INFINITY, -1.0, 0.0, 10_001.0] {
        assert_eq!(Gauge::new(Some(bad)).max(), None, "{bad}");
    }
}

#[test]
fn reading_and_idle_rest_the_needle() {
    let t = Instant::now();
    let mut g = Gauge::new(Some(112.0));
    for (state, shows) in [(State::Reading, Shows::Reading), (State::Idle, Shows::Idle)] {
        g.sample(
            Some(Reading {
                state,
                tps: 0.0,
                steady: false,
            }),
            t,
        );
        let expected = View {
            shows,
            value: Some(0.0),
            full: 112.0,
        };
        assert_eq!(g.view(Some(89.6), t), expected);
    }
}

#[test]
fn without_live_speed_it_shows_the_average() {
    let t = Instant::now();
    let at = |s| t + Duration::from_secs(s);
    let mut g = Gauge::new(Some(112.0));
    g.sample(None, t);
    g.sample(None, t);
    g.test_speed(70.0, t);
    assert!(!g.unavailable());
    assert_eq!(g.interval(), Duration::from_secs(1));
    assert_eq!(g.view(Some(89.6), t).shows, Shows::Waiting);

    g.sample(None, t);
    assert_eq!(g.interval(), Duration::from_secs(15));
    let v = g.view(Some(89.6), t);
    assert_eq!((v.shows, v.value), (Shows::Average, Some(89.6)));

    // a test reply stands in for a while, without raising the maximum
    g.test_speed(56.0, t);
    assert_eq!(g.view(Some(89.6), at(1)).value, Some(56.0));
    assert_eq!(g.view(Some(89.6), at(11)).shows, Shows::Average);
    assert_eq!(g.max(), Some(112.0));

    g.sample(writing(10.0, true), at(20));
    assert_eq!(g.view(None, at(20)).shows, Shows::Writing);
}

#[test]
fn speeds_in_words() {
    assert_eq!(live::short(112.0), "112");
    assert_eq!(live::short(89.6), "89.6");
    assert_eq!(live::short(0.0), "0");
}
