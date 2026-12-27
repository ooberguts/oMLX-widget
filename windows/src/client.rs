//! The two calls a client makes to a host: the model list and a chat test.
//! Only ever with the client key, never through a proxy, never following a
//! redirect (which could carry the key somewhere else).

use std::net::{IpAddr, ToSocketAddrs};
use std::time::Duration;

use serde_json::{json, Value};
use ureq::config::IpFamily;
use ureq::Agent;

use crate::pairing::Pairing;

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

fn agent(timeout: Duration) -> Agent {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        // the host listens on IPv4; a .local name also resolves to IPv6
        .ip_family(IpFamily::Ipv4Only)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(timeout))
        .user_agent(concat!("omlx-client/", env!("APP_VERSION")))
        .build()
        .into()
}

/// Where to send requests. Windows usually resolves `NAME.local` itself; when it
/// does not, ask over mDNS and use the address.
pub fn base_url(p: &Pairing) -> String {
    // resolve_ipv4 only answers for `.local` names
    if system_ipv4(&p.host, p.port).is_none() {
        if let Some(ip) = crate::discover::resolve_ipv4(&p.host) {
            return format!("http://{ip}:{}", p.port);
        }
    }
    p.origin()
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
        .or_else(|| crate::discover::resolve_ipv4(&p.host).map(IpAddr::V4))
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

/// GET /v1/models/status
pub fn models(p: &Pairing) -> Result<Vec<Model>, Problem> {
    models_at(&base_url(p), p)
}

pub fn models_at(base: &str, p: &Pairing) -> Result<Vec<Model>, Problem> {
    let mut reply = agent(Duration::from_secs(10))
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

/// POST /v1/chat/completions. The limits are generous: a thinking model spends
/// tokens before it answers, and a first request may have to load the model.
pub fn chat_test(p: &Pairing, model: &str) -> Result<(), String> {
    chat_test_at(&base_url(p), p, model, Duration::from_secs(300))
}

pub fn chat_test_at(base: &str, p: &Pairing, model: &str, timeout: Duration) -> Result<(), String> {
    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": "Reply with: ok"}],
        "max_tokens": 900,
    });
    let mut reply = agent(timeout)
        .post(format!("{base}/v1/chat/completions"))
        .header("Authorization", format!("Bearer {}", p.key))
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(|e| match e {
            ureq::Error::Timeout(_) => format!(
                "No answer from {} within {} seconds. The model may still be loading; try again.",
                p.host,
                timeout.as_secs()
            ),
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
        Ok(())
    } else {
        Err(format!("HTTP {code}: unexpected reply"))
    }
}
