//! Click-to-connect pairing. Both screens show the same number, the user presses
//! Allow on the host, and the pairing string comes back encrypted.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use hkdf::Hkdf;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use ureq::Agent;
use x25519_dalek::{x25519, X25519_BASEPOINT_BYTES};

use crate::client;
use crate::net::clean_name;
use crate::pairing::Pairing;

/// Where the host listens for pairing.
pub const PORT: u16 = 47113;

const MAX_REPLY: u64 = 4096;
/// Just beyond the host's own limit for a shown prompt.
const APPROVAL: Duration = Duration::from_secs(125);
const SWEEP_AT_ONCE: usize = 48;

pub type Bytes32 = [u8; 32];

fn hash(parts: &[&[u8]]) -> Bytes32 {
    let mut h = Sha256::new();
    for part in parts {
        h.update(part);
    }
    h.finalize().into()
}

pub fn public_key(secret: &Bytes32) -> Bytes32 {
    x25519(*secret, X25519_BASEPOINT_BYTES)
}

pub fn commit(c_pub: &Bytes32, c_nonce: &Bytes32, name: &str) -> Bytes32 {
    hash(&[b"omlx-pair-v1 commit", c_pub, c_nonce, name.as_bytes()])
}

pub fn transcript(
    commit: &Bytes32,
    h_pub: &Bytes32,
    h_nonce: &Bytes32,
    c_pub: &Bytes32,
    c_nonce: &Bytes32,
) -> Bytes32 {
    hash(&[
        b"omlx-pair-v1 transcript",
        commit,
        h_pub,
        h_nonce,
        c_pub,
        c_nonce,
    ])
}

/// Six digits, zero padded.
pub fn number(transcript: &Bytes32) -> String {
    let h = hash(&[b"omlx-pair-v1 code", transcript]);
    let mut first = [0; 8];
    first.copy_from_slice(&h[..8]);
    format!("{:06}", u64::from_be_bytes(first) % 1_000_000)
}

/// `482 913`
pub fn spaced(number: &str) -> String {
    match number.split_at_checked(3) {
        Some((a, b)) => format!("{a} {b}"),
        None => number.to_string(),
    }
}

/// None if the other side sent a key that makes the secret all zero.
pub fn shared_key(secret: &Bytes32, theirs: &Bytes32, transcript: &Bytes32) -> Option<Bytes32> {
    let shared = x25519(*secret, *theirs);
    if shared == [0; 32] {
        return None;
    }
    let mut key = [0; 32];
    Hkdf::<Sha256>::new(Some(transcript), &shared)
        .expand(b"omlx-pair-v1 key", &mut key)
        .ok()?;
    Some(key)
}

/// The key is used once, so the nonce is all zero.
pub fn seal(key: &Bytes32, transcript: &Bytes32, plaintext: &[u8]) -> Option<Vec<u8>> {
    let payload = Payload {
        msg: plaintext,
        aad: transcript,
    };
    ChaCha20Poly1305::new(&(*key).into())
        .encrypt(&Nonce::default(), payload)
        .ok()
}

pub fn open(key: &Bytes32, transcript: &Bytes32, sealed: &[u8]) -> Option<Vec<u8>> {
    let payload = Payload {
        msg: sealed,
        aad: transcript,
    };
    ChaCha20Poly1305::new(&(*key).into())
        .decrypt(&Nonce::default(), payload)
        .ok()
}

/// The pairing string out of an approved box.
pub fn open_pairing(key: &Bytes32, transcript: &Bytes32, sealed: &[u8]) -> Option<Pairing> {
    let plain: Value = serde_json::from_slice(&open(key, transcript, sealed)?).ok()?;
    Pairing::parse(plain["pairing"].as_str()?)
}

fn bytes32(value: &Value) -> Option<Bytes32> {
    STANDARD.decode(value.as_str()?).ok()?.try_into().ok()
}

/// The host's `/pair/start` reply.
pub struct Started {
    pub id: String,
    pub public: Bytes32,
    pub nonce: Bytes32,
}

pub fn parse_started(reply: &Value) -> Option<Started> {
    let id = reply["id"].as_str()?;
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(Started {
        id: id.to_string(),
        public: bytes32(&reply["pub"])?,
        nonce: bytes32(&reply["nonce"])?,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Waiting,
    Denied,
    Expired,
    Approved(Vec<u8>),
}

pub fn parse_poll(reply: &Value) -> Option<State> {
    Some(match reply["state"].as_str()? {
        "waiting" => State::Waiting,
        "denied" => State::Denied,
        "expired" => State::Expired,
        // at least the authentication tag
        "approved" => State::Approved(
            STANDARD
                .decode(reply["box"].as_str()?)
                .ok()
                .filter(|b| b.len() >= 16)?,
        ),
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Cancelled,
    Denied,
    /// The host refuses for a while after Don't Allow.
    DeniedRecently,
    Expired,
    Busy,
    /// Something answered, but nothing listens for pairing.
    NoListener,
    Unreachable,
    BadReply,
}

impl Failure {
    /// Words for the user. `host` is what they clicked or typed.
    pub fn text(self, host: &str) -> String {
        match self {
            Failure::Cancelled => "Cancelled.".into(),
            Failure::Denied => format!("{host} did not allow this PC. To ask again, wait a minute."),
            Failure::DeniedRecently => format!("{host} said no a moment ago. Wait a minute, then try again."),
            Failure::Expired => "The request ran out before Allow was pressed. Try again.".into(),
            Failure::Busy => format!("{host} is answering another request. Try again in a minute."),
            Failure::NoListener => format!(
                "{host} isn't ready to pair. Update and open oMLX Widget on that Mac, or paste a pairing code. Sharing must be on."
            ),
            Failure::Unreachable => format!(
                "Can't reach {host}. Check that it is awake and on the same network. A VPN on either computer can also block this."
            ),
            Failure::BadReply => format!(
                "{host} sent a reply this app doesn't understand. Update both, or paste a pairing code."
            ),
        }
    }
}

enum CallError {
    Refused,
    Transport,
    Status(u16),
    Bad,
}

impl CallError {
    fn failure(&self) -> Failure {
        match self {
            CallError::Refused => Failure::NoListener,
            CallError::Transport => Failure::Unreachable,
            CallError::Status(409) => Failure::Busy,
            CallError::Status(429) => Failure::DeniedRecently,
            CallError::Status(_) | CallError::Bad => Failure::BadReply,
        }
    }
}

fn agent() -> Agent {
    // Windows takes about two seconds to report a refused connection
    client::agent(Duration::from_secs(4), Duration::from_secs(6))
}

fn call(agent: &Agent, host: SocketAddr, path: &str, body: &Value) -> Result<Value, CallError> {
    let mut reply = agent
        .post(format!("http://{host}/pair/{path}"))
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(|e| match e {
            ureq::Error::Io(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                CallError::Refused
            }
            ureq::Error::Io(_) | ureq::Error::Timeout(_) | ureq::Error::ConnectionFailed => {
                CallError::Transport
            }
            _ => CallError::Bad,
        })?;
    let code = reply.status().as_u16();
    if code != 200 {
        return Err(CallError::Status(code));
    }
    reply
        .body_mut()
        .with_config()
        .limit(MAX_REPLY)
        .read_to_string()
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(Value::is_object)
        .ok_or(CallError::Bad)
}

fn random() -> Option<Bytes32> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes)
}

/// This computer's name as the host will show it.
pub fn computer_name() -> String {
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .map(|n| clean_name(&n))
        .find(|n| !n.is_empty())
        .unwrap_or_else(|| "A computer".into())
}

pub struct Paired {
    pub pairing: Pairing,
    /// The address that answered.
    pub address: SocketAddr,
}

/// Run one attempt, trying `hosts` in turn until one answers. `show` gets the
/// number once the host is asking its user. Blocks until there is an outcome or
/// `cancel` is set.
pub fn pair(
    hosts: &[SocketAddr],
    name: &str,
    cancel: &AtomicBool,
    interval: Duration,
    show: impl FnOnce(&str),
) -> Result<Paired, Failure> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    let (Some(secret), Some(c_nonce)) = (random(), random()) else {
        return Err(Failure::BadReply);
    };
    let c_pub = public_key(&secret);
    // the host shows, and may check, a cleaned name: send it that way
    let name = clean_name(name);
    let commit = commit(&c_pub, &c_nonce, &name);
    let start = json!({"v": 1, "name": name, "commit": STANDARD.encode(commit)});

    let agent = agent();
    let mut failure = Failure::Unreachable;
    let mut answered = None;
    for &host in hosts {
        if cancelled() {
            return Err(Failure::Cancelled);
        }
        match call(&agent, host, "start", &start) {
            Ok(reply) => {
                answered = Some((host, parse_started(&reply).ok_or(Failure::BadReply)?));
                break;
            }
            // the host itself answered: no other address will differ
            Err(e @ CallError::Status(409 | 429)) => return Err(e.failure()),
            // the most telling failure of any address wins
            Err(e) => {
                let this = e.failure();
                if failure == Failure::Unreachable {
                    failure = this;
                }
            }
        }
    }
    let Some((address, started)) = answered else {
        return Err(failure);
    };

    let id = json!({ "id": started.id });
    let give_up = |why: Failure| {
        let _ = call(&agent, address, "cancel", &id);
        Err(why)
    };
    if cancelled() {
        return give_up(Failure::Cancelled);
    }
    let t = transcript(&commit, &started.public, &started.nonce, &c_pub, &c_nonce);
    let Some(key) = shared_key(&secret, &started.public, &t) else {
        return give_up(Failure::BadReply);
    };
    let reveal = json!({
        "id": started.id,
        "pub": STANDARD.encode(c_pub),
        "nonce": STANDARD.encode(c_nonce),
    });
    if let Err(e) = call(&agent, address, "reveal", &reveal) {
        return give_up(e.failure());
    }
    show(&number(&t));

    let deadline = Instant::now() + APPROVAL;
    let mut misses = 0;
    loop {
        let next = Instant::now() + interval;
        while !cancelled() && Instant::now() < next {
            std::thread::sleep(interval.min(Duration::from_millis(50)));
        }
        if cancelled() {
            return give_up(Failure::Cancelled);
        }
        if Instant::now() > deadline {
            return give_up(Failure::Expired);
        }
        let state = match call(&agent, address, "poll", &id) {
            Ok(reply) => parse_poll(&reply),
            // a dropped request on Wi-Fi is not the end of the attempt
            Err(CallError::Refused | CallError::Transport) if misses < 4 => {
                misses += 1;
                continue;
            }
            // the host no longer knows the request
            Err(CallError::Status(_)) => return Err(Failure::Expired),
            Err(e) => return give_up(e.failure()),
        };
        misses = 0;
        match state {
            Some(State::Waiting) => {}
            Some(State::Denied) => return Err(Failure::Denied),
            Some(State::Expired) => return Err(Failure::Expired),
            Some(State::Approved(sealed)) => {
                if cancelled() {
                    return Err(Failure::Cancelled);
                }
                let pairing = open_pairing(&key, &t, &sealed).ok_or(Failure::BadReply)?;
                return Ok(Paired { pairing, address });
            }
            None => return give_up(Failure::BadReply),
        }
    }
}

/// A host that answered `/pair/hello`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    pub name: String,
    pub port: u16,
}

pub fn parse_hello(reply: &Value) -> Option<Hello> {
    if reply["v"].as_u64() != Some(1) {
        return None;
    }
    Some(Hello {
        name: clean_name(reply["name"].as_str()?),
        port: u16::try_from(reply["port"].as_u64()?)
            .ok()
            .filter(|p| *p > 0)?,
    })
}

/// Ask every address for `/pair/hello`, a few dozen at a time.
pub fn sweep(
    targets: &[Ipv4Addr],
    port: u16,
    cancel: &AtomicBool,
    found: impl Fn(Ipv4Addr, Hello) + Sync,
) {
    let agent = client::agent(Duration::from_millis(800), Duration::from_millis(2000));
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..SWEEP_AT_ONCE.min(targets.len()) {
            scope.spawn(|| {
                while !cancel.load(Ordering::Relaxed) {
                    let Some(&ip) = targets.get(next.fetch_add(1, Ordering::Relaxed)) else {
                        break;
                    };
                    let hello = call(&agent, (ip, port).into(), "hello", &json!({}))
                        .ok()
                        .and_then(|r| parse_hello(&r));
                    if let Some(hello) = hello {
                        found(ip, hello);
                    }
                }
            });
        }
    });
}
