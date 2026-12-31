//! The calls a client makes to a host: the model list, status, live speed and
//! a chat test.
//! Only ever with the client key, never through a proxy, never following a
//! redirect (which could carry the key somewhere else).

use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Value};
use ureq::config::IpFamily;
use ureq::Agent;

use crate::live;
use crate::pairing::Pairing;
use crate::usage::{self, Stats};

const MAX_BODY: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProblemKind {
    Unreachable,
    Rejected,
    Error,
}

/// Why a host could not be used, in words for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub kind: ProblemKind,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    /// Context window in tokens, 0 when the host does not say.
    pub context: u64,
    pub loaded: bool,
    /// For an alias, the model it stands for.
    pub target: Option<String>,
}

/// The text models a host offers, aliases first and `local` before the others.
pub fn model_list(reply: &Value) -> Vec<Model> {
    let mut out: Vec<Model> = Vec::new();
    for m in reply["models"].as_array().into_iter().flatten() {
        let Some(id) = m["id"].as_str() else { continue };
        if m["source_model_id"].is_string() {
            continue;
        }
        let kind = m["model_type"].as_str().unwrap_or("llm");
        if kind != "llm" && kind != "vlm" {
            continue;
        }
        let context = m["max_context_window"].as_u64().unwrap_or(0);
        let loaded = m["loaded"].as_bool().unwrap_or(false);
        out.push(Model {
            id: id.to_string(),
            context,
            loaded,
            target: None,
        });
        if let Some(alias) = m["model_alias"].as_str().filter(|a| !a.is_empty()) {
            out.insert(
                0,
                Model {
                    id: alias.to_string(),
                    context,
                    loaded,
                    target: Some(id.to_string()),
                },
            );
        }
    }
    if let Some(i) = out
        .iter()
        .position(|m| m.id == "local" && m.target.is_some())
    {
        let local = out.remove(i);
        out.insert(0, local);
    }
    out
}

/// How long to wait for a name lookup, and then for a connection, before the
/// next way of reaching the host is tried.
const REACH: Duration = Duration::from_secs(3);

pub(crate) fn agent(connect: Duration, total: Duration) -> Agent {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        // the host listens on IPv4; a .local name also resolves to IPv6
        .ip_family(IpFamily::Ipv4Only)
        .timeout_resolve(Some(connect))
        .timeout_connect(Some(connect))
        .timeout_global(Some(total))
        .user_agent(concat!("omlx-client/", env!("APP_VERSION")))
        .build()
        .into()
}

/// Where to send requests: by name, or to the address that has been working.
pub fn base_url(p: &Pairing, via: Option<Ipv4Addr>) -> String {
    match via {
        Some(ip) => format!("http://{ip}:{}", p.port),
        None => p.origin(),
    }
}

/// Run `attempt` against the host by name, then at the address mDNS gives, then
/// at the one remembered. It ends at the first that works or refuses the key: a
/// VPN or DNS server may send `.local` names to some other machine, so an answer
/// that makes no sense is no reason to stop. Also returns the address that was
/// needed, None if the name did.
pub fn by_any_route<T>(
    p: &Pairing,
    mdns: impl FnOnce() -> Option<Ipv4Addr>,
    remembered: Option<Ipv4Addr>,
    mut attempt: impl FnMut(&str) -> Result<T, Problem>,
) -> (Result<T, Problem>, Option<Ipv4Addr>) {
    let settled = |r: &Result<T, Problem>| match r {
        Ok(_) => true,
        Err(e) => e.kind == ProblemKind::Rejected,
    };
    let mut failed = (attempt(&base_url(p, None)), None);
    if settled(&failed.0) {
        return failed;
    }
    let found = mdns();
    let mut tried = None;
    for ip in [found, remembered].into_iter().flatten() {
        if tried == Some(ip) {
            continue;
        }
        tried = Some(ip);
        let result = attempt(&base_url(p, Some(ip)));
        if settled(&result) {
            return (result, Some(ip));
        }
        // a host that answers something says more than one that does not
        let silent =
            |r: &Result<T, Problem>| matches!(r, Err(e) if e.kind == ProblemKind::Unreachable);
        if silent(&failed.0) && !silent(&result) {
            failed = (result, Some(ip));
        }
    }
    failed
}

fn system_ipv4(host: &str, port: u16) -> Option<IpAddr> {
    (host, port)
        .to_socket_addrs()
        .ok()?
        .map(|a| a.ip())
        .find(|ip| ip.is_ipv4())
}

/// The host's IPv4 address, for places that cannot resolve `.local` names (WSL).
pub fn host_ipv4(p: &Pairing) -> Option<IpAddr> {
    system_ipv4(&p.host, p.port)
        .filter(|ip| !ip.is_loopback())
        .or_else(|| {
            let found = crate::discover::resolve(&p.host);
            found.first().copied().map(IpAddr::V4)
        })
}

fn unreachable(host: &str, error: &ureq::Error) -> Problem {
    Problem {
        kind: ProblemKind::Unreachable,
        detail: format!(
            "Can't reach {host}. Check that it is awake, on the same network and sharing is on. ({error})"
        ),
    }
}

fn status_problem(host: &str, code: u16) -> Option<Problem> {
    let (kind, detail) = match code {
        200 => return None,
        401 | 403 => (
            ProblemKind::Rejected,
            format!("{host} rejected the key. It may have been reset: copy a new pairing code on that Mac and paste it here."),
        ),
        503 => (ProblemKind::Error, format!("{host} is still starting up.")),
        _ => (ProblemKind::Error, format!("Unexpected reply from {host} (HTTP {code}).")),
    };
    Some(Problem { kind, detail })
}

/// GET /v1/models/status, by any route. See [`by_any_route`].
pub fn models(
    p: &Pairing,
    remembered: Option<Ipv4Addr>,
) -> (Result<Vec<Model>, Problem>, Option<Ipv4Addr>) {
    by_any_route(
        p,
        || crate::discover::resolve(&p.host).first().copied(),
        remembered,
        |base| models_at(base, p),
    )
}

pub fn models_at(base: &str, p: &Pairing) -> Result<Vec<Model>, Problem> {
    let mut reply = agent(REACH, Duration::from_secs(10))
        .get(format!("{base}/v1/models/status"))
        .header("Authorization", format!("Bearer {}", p.key))
        .call()
        .map_err(|e| unreachable(&p.host, &e))?;
    let code = reply.status().as_u16();
    if let Some(problem) = status_problem(&p.host, code) {
        return Err(problem);
    }
    let json: Option<Value> = reply
        .body_mut()
        .with_config()
        .limit(MAX_BODY)
        .read_to_string()
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok());
    match json {
        Some(j) if j["models"].is_array() => Ok(model_list(&j)),
        _ => Err(Problem {
            kind: ProblemKind::Error,
            detail: format!("Unexpected reply from {} (HTTP {code}).", p.host),
        }),
    }
}

/// GET /api/status. None if it cannot be had (an older host has no such path),
/// which says nothing about the connection.
pub fn status_at(base: &str, p: &Pairing) -> Option<Stats> {
    let mut reply = agent(REACH, Duration::from_secs(5))
        .get(format!("{base}/api/status"))
        .header("Authorization", format!("Bearer {}", p.key))
        .call()
        .ok()?;
    if reply.status().as_u16() != 200 {
        return None;
    }
    let text = reply
        .body_mut()
        .with_config()
        .limit(MAX_BODY)
        .read_to_string()
        .ok()?;
    usage::read(&serde_json::from_str(&text).ok()?)
}

/// Where the host's `/live` is, by the route that works.
pub fn live_url(p: &Pairing, via: Option<Ipv4Addr>) -> String {
    let host = via.map_or_else(|| p.host.clone(), |ip| ip.to_string());
    format!("http://{host}:{}", crate::easy_pair::PORT)
}

/// POST /live on the pairing port. The key stays here; only a proof of it goes.
pub fn live_at(base: &str, p: &Pairing) -> Option<live::Reading> {
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).ok()?;
    let body = json!({
        "v": 1,
        "nonce": STANDARD.encode(nonce),
        "proof": STANDARD.encode(live::proof(&p.key, &nonce)?),
    });
    let wait = Duration::from_secs(3);
    let mut reply = agent(wait, wait)
        .post(format!("{base}/live"))
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .ok()?;
    if reply.status().as_u16() != 200 {
        return None;
    }
    let text = reply
        .body_mut()
        .with_config()
        .limit(4096)
        .read_to_string()
        .ok()?;
    live::parse(&serde_json::from_str(&text).ok()?)
}

/// POST /v1/chat/completions. The limits are generous: a thinking model spends
/// tokens before it answers, and a first request may have to load the model.
/// Returns how fast the answer was written, if the host says.
pub fn chat_test(
    p: &Pairing,
    via: Option<Ipv4Addr>,
    model: &str,
) -> Result<Option<f64>, String> {
    // the route the model list just came by; a chat is not sent twice
    chat_test_at(&base_url(p, via), p, model, Duration::from_secs(300))
}

pub fn chat_test_at(
    base: &str,
    p: &Pairing,
    model: &str,
    timeout: Duration,
) -> Result<Option<f64>, String> {
    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": "Reply with: ok"}],
        "max_tokens": 900,
    });
    let mut reply = agent(REACH, timeout)
        .post(format!("{base}/v1/chat/completions"))
        .header("Authorization", format!("Bearer {}", p.key))
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(|e| match e {
            ureq::Error::Timeout(t)
                if !matches!(t, ureq::Timeout::Resolve | ureq::Timeout::Connect) =>
            {
                format!(
                "No answer from {} within {} seconds. The model may still be loading; try again.",
                p.host,
                timeout.as_secs()
            )
            }
            e => unreachable(&p.host, &e).detail,
        })?;
    let code = reply.status().as_u16();
    if code == 401 || code == 403 {
        return Err(status_problem(&p.host, code)
            .map(|p| p.detail)
            .unwrap_or_default());
    }
    let json: Value = reply
        .body_mut()
        .with_config()
        .limit(MAX_BODY)
        .read_to_string()
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    if let Some(e) = json.get("error").filter(|e| e.is_object()) {
        let message = e["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| e.to_string());
        return Err(format!("HTTP {code}: {message}"));
    }
    if let Some(detail) = json["detail"].as_str() {
        return Err(format!("HTTP {code}: {detail}"));
    }
    if code == 200 && json["choices"].as_array().is_some_and(|c| !c.is_empty()) {
        Ok(usage::tps(&json["usage"]["generation_tokens_per_second"]))
    } else {
        Err(format!("HTTP {code}: unexpected reply"))
    }
}
