//! Click-to-connect against the shared test values and a mock host on loopback.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use omlx_client::client::{self, Problem, ProblemKind};
use omlx_client::easy_pair::{self as ep, Bytes32, Failure, State};
use omlx_client::net::{self, Adapter};
use omlx_client::pairing::Pairing;
use omlx_client::report;
use serde_json::{json, Value};

const PAIRING: &str = "omlx://Mac-mini.local:8000#test-key";
const HOST_SECRET: Bytes32 = [7; 32];
const HOST_NONCE: Bytes32 = [9; 32];
const ID: &str = "000102030405060708090a0b0c0d0e0f";

fn vector() -> Value {
    serde_json::from_str(include_str!("../../tests/pairing-vector.json")).unwrap()
}

fn bytes(v: &Value) -> Vec<u8> {
    STANDARD.decode(v.as_str().unwrap()).unwrap()
}

fn b32(v: &Value) -> Bytes32 {
    bytes(v).try_into().unwrap()
}

#[test]
fn matches_the_shared_test_values() {
    let v = vector();
    let (c_secret, h_secret) = (b32(&v["client_secret"]), b32(&v["host_secret"]));
    let (c_pub, h_pub) = (b32(&v["client_pub"]), b32(&v["host_pub"]));
    let (c_nonce, h_nonce) = (b32(&v["client_nonce"]), b32(&v["host_nonce"]));
    assert_eq!(ep::public_key(&c_secret), c_pub);
    assert_eq!(ep::public_key(&h_secret), h_pub);

    let commit = ep::commit(&c_pub, &c_nonce, v["name"].as_str().unwrap());
    assert_eq!(commit, b32(&v["commit"]));
    assert_ne!(ep::commit(&c_pub, &c_nonce, "Another PC"), commit);
    let t = ep::transcript(&commit, &h_pub, &h_nonce, &c_pub, &c_nonce);
    assert_eq!(t, b32(&v["transcript"]));
    assert_eq!(ep::number(&t), v["number"].as_str().unwrap());
    assert_eq!(ep::spaced("166888"), "166 888");

    // both directions: each side reaches the key, one seals and the other opens
    let key = ep::shared_key(&c_secret, &h_pub, &t).unwrap();
    assert_eq!(key, b32(&v["key"]));
    assert_eq!(ep::shared_key(&h_secret, &c_pub, &t), Some(key));
    let plain = v["plaintext"].as_str().unwrap().as_bytes();
    let sealed = ep::seal(&key, &t, plain).unwrap();
    assert_eq!(sealed, bytes(&v["box"]));
    assert_eq!(ep::open(&key, &t, &sealed).unwrap(), plain);
    let pairing = ep::open_pairing(&key, &t, &sealed).unwrap();
    assert!(pairing.host == "Mac-mini.local" && pairing.key == "test-key");

    for i in [0, sealed.len() - 1] {
        let mut bad = sealed.clone();
        bad[i] ^= 1;
        assert!(ep::open(&key, &t, &bad).is_none());
    }
    let mut other = t;
    other[0] ^= 1;
    assert!(ep::open(&key, &other, &sealed).is_none());
    assert!(ep::shared_key(&c_secret, &[0; 32], &t).is_none());
}

#[test]
fn replies_are_checked_strictly() {
    let ok = STANDARD.encode([1; 32]);
    let start = |id: &str, public: &str, nonce: &str| {
        ep::parse_started(&json!({"id": id, "pub": public, "nonce": nonce})).is_some()
    };
    assert!(start(ID, &ok, &ok));
    for length in [0, 31, 33] {
        let wrong = STANDARD.encode(vec![1; length]);
        assert!(!start(ID, &wrong, &ok));
        assert!(!start(ID, &ok, &wrong));
    }
    assert!(!start(ID, ok.trim_end_matches('='), &ok));
    assert!(!start(ID, "!!!!", &ok));
    assert!(!start("abc", &ok, &ok));
    assert!(!start(&"g".repeat(32), &ok, &ok));

    for (name, state) in [
        ("waiting", State::Waiting),
        ("denied", State::Denied),
        ("expired", State::Expired),
    ] {
        assert_eq!(ep::parse_poll(&json!({ "state": name })), Some(state));
    }
    let sealed = STANDARD.encode([0; 16]);
    assert_eq!(
        ep::parse_poll(&json!({"state": "approved", "box": sealed})),
        Some(State::Approved(vec![0; 16]))
    );
    for bad in [
        json!({"state": "approved"}),
        json!({"state": "approved", "box": "AAAA"}),
        json!({"state": "approved", "box": "not base64"}),
        json!({"state": "yes"}),
        json!({}),
    ] {
        assert_eq!(ep::parse_poll(&bad), None, "{bad}");
    }

    let hello = ep::parse_hello(&json!({"v": 1, "name": "Mac\u{202e} mini\n", "port": 8000}));
    assert_eq!(hello.unwrap().name, "Mac mini");
    for bad in [
        json!({"v": 2, "name": "m", "port": 8000}),
        json!({"v": 1, "name": "m", "port": 0}),
        json!({"v": 1, "name": "m", "port": 65536}),
        json!({"v": 1, "port": 8000}),
    ] {
        assert!(ep::parse_hello(&bad).is_none(), "{bad}");
    }
}

/// Every request a mock host saw: path, headers and body.
type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

/// Serves what `reply` returns for a path and body. None hangs up.
fn mock(
    mut reply: impl FnMut(&str, &Value) -> Option<(u16, String)> + Send + 'static,
) -> (SocketAddr, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Seen::default();
    let record = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                let line = line.to_ascii_lowercase();
                if let Some(v) = line.strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let path = head.split(' ').nth(1).unwrap_or("").to_string();
            record
                .lock()
                .unwrap()
                .push((path.clone(), head, body.clone()));
            let Some((code, text)) = reply(&path, &body) else {
                continue;
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (address, seen)
}

/// A host that follows the protocol; `polls` are the states it reports in turn,
/// the last one for ever.
fn host(polls: &'static [&'static str]) -> (SocketAddr, Seen) {
    let mut commit = [0; 32];
    let mut name = String::new();
    let mut transcript = [0; 32];
    let mut key = [0; 32];
    let mut asked = 0;
    let h_pub = ep::public_key(&HOST_SECRET);
    mock(move |path, body| {
        let reply = match path {
            "/pair/start" => {
                commit = b32(&body["commit"]);
                name = body["name"].as_str().unwrap().to_string();
                json!({"id": ID, "pub": STANDARD.encode(h_pub), "nonce": STANDARD.encode(HOST_NONCE)})
            }
            "/pair/reveal" => {
                let (c_pub, c_nonce) = (b32(&body["pub"]), b32(&body["nonce"]));
                if body["id"] != ID || ep::commit(&c_pub, &c_nonce, &name) != commit {
                    return Some((400, r#"{"error":"bad commit"}"#.into()));
                }
                transcript = ep::transcript(&commit, &h_pub, &HOST_NONCE, &c_pub, &c_nonce);
                key = ep::shared_key(&HOST_SECRET, &c_pub, &transcript).unwrap();
                json!({"ok": true})
            }
            "/pair/poll" => {
                let state = polls[asked.min(polls.len() - 1)];
                asked += 1;
                match state {
                    "approved" | "tampered" => {
                        let plain = json!({ "pairing": PAIRING }).to_string();
                        let mut sealed = ep::seal(&key, &transcript, plain.as_bytes()).unwrap();
                        if state == "tampered" {
                            sealed[0] ^= 1;
                        }
                        json!({"state": "approved", "box": STANDARD.encode(sealed)})
                    }
                    "drop" => return None,
                    "gone" => return Some((404, r#"{"error":"no such request"}"#.into())),
                    other => json!({ "state": other }),
                }
            }
            "/pair/cancel" => json!({"ok": true}),
            "/pair/hello" => json!({"v": 1, "name": "Mock Mac", "port": 8000}),
            _ => return Some((404, "{}".into())),
        };
        Some((200, reply.to_string()))
    })
}

const TICK: Duration = Duration::from_millis(5);

fn run(hosts: &[SocketAddr]) -> (Result<ep::Paired, Failure>, Option<String>) {
    let mut number = None;
    let result = ep::pair(hosts, "Test PC", &AtomicBool::new(false), TICK, |n| {
        number = Some(n.to_string())
    });
    (result, number)
}

fn paths(seen: &Seen) -> Vec<String> {
    seen.lock().unwrap().iter().map(|r| r.0.clone()).collect()
}

fn closed_port() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

#[test]
fn pairs_after_waiting_and_a_dropped_poll() {
    let (address, seen) = host(&["waiting", "drop", "approved"]);
    let (result, number) = run(&[address]);
    let paired = result.ok().unwrap();
    assert_eq!(paired.address, address);
    assert!(paired.pairing == Pairing::parse(PAIRING).unwrap());
    let number = number.unwrap();
    assert!(number.len() == 6 && number.bytes().all(|b| b.is_ascii_digit()));
    assert_eq!(
        paths(&seen),
        [
            "/pair/start",
            "/pair/reveal",
            "/pair/poll",
            "/pair/poll",
            "/pair/poll"
        ]
    );
    for (_, head, _) in seen.lock().unwrap().iter() {
        assert!(head.contains("content-type: application/json"), "{head}");
        assert!(!head.contains("origin:"), "{head}");
    }
    assert_eq!(seen.lock().unwrap()[0].2["v"], 1);
}

#[test]
fn each_attempt_has_fresh_keys() {
    let commit = || {
        let (address, seen) = host(&["approved"]);
        run(&[address]).0.ok().unwrap();
        let first = seen.lock().unwrap()[0].2["commit"].clone();
        first
    };
    assert_ne!(commit(), commit());
}

#[test]
fn says_how_an_attempt_ended() {
    for (polls, failure) in [
        (&["waiting", "denied"][..], Failure::Denied),
        (&["expired"][..], Failure::Expired),
        (&["gone"][..], Failure::Expired),
        (&["maybe"][..], Failure::BadReply),
        (&["tampered"][..], Failure::BadReply),
        (&["drop"][..], Failure::Unreachable),
    ] {
        let (address, _) = host(polls);
        assert_eq!(run(&[address]).0.err(), Some(failure), "{polls:?}");
    }
}

#[test]
fn cancel_tells_the_host() {
    let (address, seen) = host(&["waiting"]);
    let cancel = AtomicBool::new(false);
    let result = ep::pair(&[address], "Test PC", &cancel, TICK, |_| {
        cancel.store(true, Ordering::Relaxed)
    });
    assert_eq!(result.err(), Some(Failure::Cancelled));
    assert_eq!(
        paths(&seen),
        ["/pair/start", "/pair/reveal", "/pair/cancel"]
    );
    assert_eq!(seen.lock().unwrap()[2].2["id"], ID);
}

#[test]
fn explains_a_host_that_will_not_start() {
    for (code, body, failure) in [
        (409, "{}".to_string(), Failure::Busy),
        (429, "{}".to_string(), Failure::DeniedRecently),
        (403, "{}".to_string(), Failure::BadReply),
        (302, String::new(), Failure::BadReply),
        (200, "<html>".to_string(), Failure::BadReply),
        (
            200,
            format!(r#"{{"x":"{}"}}"#, "a".repeat(5000)),
            Failure::BadReply,
        ),
    ] {
        let (address, seen) = mock(move |_, _| Some((code, body.clone())));
        assert_eq!(run(&[address]).0.err(), Some(failure), "{code}");
        assert_eq!(paths(&seen), ["/pair/start"]);
    }
    assert_eq!(run(&[closed_port()]).0.err(), Some(Failure::NoListener));
    assert_eq!(run(&[]).0.err(), Some(Failure::Unreachable));
    assert!(Failure::NoListener
        .text("Mac mini")
        .contains("Update and open oMLX Widget on that Mac, or paste a pairing code"));
}

#[test]
fn tries_the_next_address() {
    let (dead, _) = mock(|_, _| None);
    let (address, _) = host(&["approved"]);
    let (result, _) = run(&[closed_port(), dead, address]);
    assert_eq!(result.ok().unwrap().address, address);
}

#[test]
fn searching_finds_a_host_by_hello() {
    let (address, seen) = host(&["waiting"]);
    let found = Mutex::new(Vec::new());
    ep::sweep(
        &[Ipv4Addr::LOCALHOST],
        address.port(),
        &AtomicBool::new(false),
        |ip, hello| found.lock().unwrap().push((ip, hello.name, hello.port)),
    );
    assert_eq!(
        found.into_inner().unwrap(),
        [(Ipv4Addr::LOCALHOST, "Mock Mac".to_string(), 8000)]
    );
    assert_eq!(paths(&seen), ["/pair/hello"]);
}

fn ip(text: &str) -> Ipv4Addr {
    text.parse().unwrap()
}

fn adapter(address: &str, prefix: u8) -> Adapter {
    Adapter {
        name: "eth".into(),
        ip: ip(address),
        prefix,
    }
}

#[test]
fn orders_addresses_worth_trying() {
    let adapters = [adapter("192.168.1.20", 24), adapter("172.20.0.1", 20)];
    let order = net::order(
        [
            "127.0.0.1",
            "169.254.3.4",
            "10.9.9.9",
            "192.168.1.5",
            "0.0.0.0",
            "172.20.3.3",
            "192.168.1.5",
        ]
        .map(ip),
        &adapters,
    );
    assert_eq!(order, ["192.168.1.5", "172.20.3.3", "10.9.9.9"].map(ip));
}

#[test]
fn searches_only_the_private_subnets_around_this_pc() {
    let targets = net::sweep_targets(&[adapter("192.168.1.20", 24)]);
    assert_eq!(targets.len(), 253);
    assert!(!targets.contains(&ip("192.168.1.20")));
    assert!(!targets.contains(&ip("192.168.1.0")) && !targets.contains(&ip("192.168.1.255")));
    // a large subnet is cut to the /24 around the address
    let targets = net::sweep_targets(&[adapter("10.1.2.3", 8)]);
    assert_eq!(targets.len(), 253);
    assert!(targets.iter().all(|t| t.octets()[..3] == [10, 1, 2]));
    // a small one is left as it is
    assert_eq!(net::sweep_targets(&[adapter("192.168.1.1", 30)]).len(), 1);
    // public and carrier-grade ranges are not searched
    for other in ["8.8.8.8", "100.64.0.1", "172.32.0.1"] {
        assert!(net::sweep_targets(&[adapter(other, 24)]).is_empty());
    }
}

#[test]
fn reads_a_bare_address() {
    for (text, host, port) in [
        (" 192.168.1.5 ", "192.168.1.5", None),
        ("192.168.1.5:47200", "192.168.1.5", Some(47200)),
        ("Mac-mini.local", "Mac-mini.local", None),
        ("Mac-mini:47113", "Mac-mini", Some(47113)),
    ] {
        assert_eq!(net::parse_address(text), Some((host.to_string(), port)));
    }
    let long = "k".repeat(48);
    for bad in [
        "",
        "http://192.168.1.5",
        "omlx://host:8000#k",
        "host:8000#k",
        "host:",
        "host:0",
        "host:65536",
        "host:+1",
        "999.1.1.1",
        "192.168.1",
        "a b",
        "user@host",
        "::1",
        long.as_str(),
    ] {
        assert_eq!(net::parse_address(bad), None, "{bad:?}");
    }
}

#[test]
fn cleans_names_from_the_network() {
    assert_eq!(
        net::clean_name("  Mac\u{202e}\u{2066} mini\u{0}\r\n "),
        "Mac mini"
    );
    assert_eq!(net::clean_name(&"é".repeat(100)).chars().count(), 40);
    assert_eq!(net::clean_name("\u{200b}"), "");
}

fn unreachable() -> Problem {
    Problem {
        kind: ProblemKind::Unreachable,
        detail: "no".into(),
    }
}

/// Which bases are tried, and the address that was needed.
fn route(
    works: &str,
    mdns: Option<&str>,
    remembered: Option<&str>,
) -> (Vec<String>, bool, Option<Ipv4Addr>) {
    let p = Pairing::parse("omlx://Mac.local:8000#k").unwrap();
    let mut tried = Vec::new();
    let (result, via) = client::by_any_route(
        &p,
        || mdns.map(ip),
        remembered.map(ip),
        |base| {
            tried.push(base.to_string());
            if base.contains(works) {
                Ok(())
            } else {
                Err(unreachable())
            }
        },
    );
    (tried, result.is_ok(), via)
}

#[test]
fn tries_the_name_then_mdns_then_the_remembered_address() {
    let all = [
        "http://Mac.local:8000",
        "http://10.0.0.1:8000",
        "http://10.0.0.2:8000",
    ];
    let (first, second) = (Some("10.0.0.1"), Some("10.0.0.2"));
    let (tried, ok, via) = route("Mac.local", first, second);
    assert_eq!(
        (tried.as_slice(), ok, via),
        (&all.map(String::from)[..1], true, None)
    );
    let (tried, ok, via) = route("10.0.0.1", first, second);
    assert_eq!(tried, all[..2]);
    assert_eq!((ok, via), (true, Some(ip("10.0.0.1"))));
    let (tried, ok, via) = route("10.0.0.2", first, second);
    assert_eq!(tried, all);
    assert_eq!((ok, via), (true, Some(ip("10.0.0.2"))));
    let (tried, ok, via) = route("nothing", first, first);
    assert_eq!(tried, all[..2]);
    assert_eq!((ok, via), (false, None));

    // an answer, even a refusal of the key, ends the search
    let p = Pairing::parse("omlx://Mac.local:8000#k").unwrap();
    let mut calls = 0;
    let (result, _) = client::by_any_route(
        &p,
        || panic!("not asked"),
        Some(ip("10.0.0.2")),
        |_| {
            calls += 1;
            Err::<(), _>(Problem {
                kind: ProblemKind::Rejected,
                detail: "key".into(),
            })
        },
    );
    assert_eq!(
        (result.unwrap_err().kind, calls),
        (ProblemKind::Rejected, 1)
    );
}

#[test]
fn a_stranger_answering_to_the_name_does_not_end_the_search() {
    let p = Pairing::parse("omlx://Mac.local:8000#k").unwrap();
    let (result, via) = client::by_any_route(
        &p,
        || None,
        Some(ip("10.0.0.2")),
        |base| {
            if base.contains("10.0.0.2") {
                return Ok(());
            }
            Err(Problem {
                kind: ProblemKind::Error,
                detail: "Unexpected reply".into(),
            })
        },
    );
    assert_eq!((result.is_ok(), via), (true, Some(ip("10.0.0.2"))));
}

#[test]
fn details_name_what_was_tried() {
    let (open, closed) = (closed_port(), closed_port());
    let listener = TcpListener::bind(open).unwrap();
    let text = report::build(&report::Subject {
        problem: "Can't reach it.".into(),
        name: None,
        addresses: vec![Ipv4Addr::LOCALHOST],
        api_port: listener.local_addr().unwrap().port(),
        pair_port: closed.port(),
        found: 0,
    });
    assert!(text.starts_with(&format!("oMLX Client {}", omlx_client::VERSION)));
    assert!(text.contains("Can't reach it."));
    assert!(text.contains(&format!("Connect to {open}: ok")), "{text}");
    assert!(
        text.contains(&format!("Connect to {closed}: failed")),
        "{text}"
    );
    assert!(text.contains("This PC's networks:"));
}
