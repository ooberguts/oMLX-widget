//! The host calls, against a small local mock.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use omlx_client::client::{self, ProblemKind};
use omlx_client::pairing::Pairing;

const MODELS: &str = r#"{"models":[
  {"id":"Qwen-30B","model_type":"llm","max_context_window":131072,"loaded":true,"model_alias":"local"},
  {"id":"Gemma-VL","model_type":"vlm","model_alias":"eyes"},
  {"id":"embed","model_type":"embedding"},
  {"id":"Qwen-30B:fast","source_model_id":"Qwen-30B"},
  {"id":"plain","max_context_window":8192,"model_alias":""},
  {"model_type":"llm"}
]}"#;

/// Answers one request per connection with what `reply` returns, and hands the
/// requests (head and body) back for inspection.
fn mock(
    reply: impl Fn(&str) -> (u16, String, Duration) + Send + 'static,
) -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (seen, requests) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream: TcpStream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let request = head + "\n" + &String::from_utf8(body).unwrap();
            let (code, text, delay) = reply(&request);
            let _ = seen.send(request);
            std::thread::sleep(delay);
            let _ = write!(
                stream,
                "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (base, requests)
}

fn answering(code: u16, text: &str) -> (String, Receiver<String>) {
    let text = text.to_string();
    mock(move |_| (code, text.clone(), Duration::ZERO))
}

fn pairing() -> Pairing {
    Pairing::parse("omlx://127.0.0.1:8000#sk-test-key").unwrap()
}

#[test]
fn lists_text_models_alias_first() {
    let (base, requests) = answering(200, MODELS);
    let models = client::models_at(&base, &pairing()).unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["local", "eyes", "Qwen-30B", "Gemma-VL", "plain"]);
    assert_eq!(models[0].target.as_deref(), Some("Qwen-30B"));
    assert_eq!(models[0].context, 131072);
    assert!(models[0].loaded);

    let request = requests.recv().unwrap().to_ascii_lowercase();
    assert!(request.starts_with("get /v1/models/status http/1.1"));
    assert!(request.contains("authorization: bearer sk-test-key"));
}

#[test]
fn says_why_a_host_cannot_be_used() {
    for (code, body, kind, words) in [
        (401, "{}", ProblemKind::Rejected, "rejected the key"),
        (403, "{}", ProblemKind::Rejected, "rejected the key"),
        (503, "{}", ProblemKind::Error, "still starting"),
        (302, "", ProblemKind::Error, "HTTP 302"),
        (200, "<html>", ProblemKind::Error, "HTTP 200"),
    ] {
        let (base, _requests) = answering(code, body);
        let problem = client::models_at(&base, &pairing()).unwrap_err();
        assert_eq!(problem.kind, kind, "{code}");
        assert!(problem.detail.contains(words), "{}", problem.detail);
        assert!(!problem.detail.contains("sk-test-key"));
    }
    // nothing listens here any more
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let problem = client::models_at(&format!("http://127.0.0.1:{port}"), &pairing()).unwrap_err();
    assert_eq!(problem.kind, ProblemKind::Unreachable);
    assert!(
        problem.detail.starts_with("Can't reach 127.0.0.1."),
        "{}",
        problem.detail
    );
}

#[test]
fn a_chat_test_leaves_room_for_thinking() {
    // a thinking model may spend everything on reasoning and still have answered
    let (base, requests) = answering(
        200,
        r#"{"choices":[{"message":{"content":null},"finish_reason":"length"}]}"#,
    );
    client::chat_test_at(&base, &pairing(), "local", Duration::from_secs(5)).unwrap();
    let request = requests.recv().unwrap();
    assert!(request.starts_with("POST /v1/chat/completions HTTP/1.1"));
    let body: serde_json::Value =
        serde_json::from_str(request.split("\n\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["model"], "local");
    assert_eq!(body["max_tokens"], 900);
}

#[test]
fn a_chat_test_says_how_fast_when_the_host_does() {
    for (usage, speed) in [
        (r#"{"generation_tokens_per_second":92.4}"#, Some(92.4)),
        (r#"{"generation_tokens_per_second":-1}"#, None),
        (r#"{"generation_tokens_per_second":"fast"}"#, None),
        ("null", None),
    ] {
        let body = format!(r#"{{"choices":[{{}}],"usage":{usage}}}"#);
        let (base, _requests) = answering(200, &body);
        let got = client::chat_test_at(&base, &pairing(), "m", Duration::from_secs(5));
        assert_eq!(got, Ok(speed), "{usage}");
    }
}

#[test]
fn reads_the_host_status() {
    let (base, requests) = answering(
        200,
        r#"{"total_requests":3,"total_prompt_tokens":100,"total_cached_tokens":40,
            "total_completion_tokens":20,"avg_generation_tps":89.6}"#,
    );
    let status = client::status_at(&base, &pairing()).unwrap();
    assert_eq!(status.totals.prompt, 100);
    assert_eq!(status.writing, Some(89.6));
    let request = requests.recv().unwrap().to_ascii_lowercase();
    assert!(request.starts_with("get /api/status http/1.1"));
    assert!(request.contains("authorization: bearer sk-test-key"));

    // an older host, or one that answers nonsense, just has no numbers
    for (code, body) in [(404, "{}"), (500, ""), (200, "<html>"), (200, "{}")] {
        let (base, _requests) = answering(code, body);
        assert!(client::status_at(&base, &pairing()).is_none(), "{code}");
    }
}

#[test]
fn asks_for_live_speed_without_sending_the_key() {
    let (base, requests) = answering(
        200,
        r#"{"v":1,"state":"writing","tps":97.0,"steady":true}"#,
    );
    let reading = client::live_at(&base, &pairing()).unwrap();
    assert_eq!(reading.tps, 97.0);
    let request = requests.recv().unwrap();
    assert!(request.starts_with("POST /live HTTP/1.1"));
    assert!(!request.contains("sk-test-key"));
    let body: serde_json::Value =
        serde_json::from_str(request.split("\n\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["v"], 1);
    assert!(body["nonce"].is_string() && body["proof"].is_string());

    for (code, body) in [(403, "{}"), (404, "{}"), (200, "<html>")] {
        let (base, _requests) = answering(code, body);
        assert!(client::live_at(&base, &pairing()).is_none(), "{code}");
    }
    assert_eq!(
        client::live_url(&pairing(), Some([10, 0, 0, 5].into())),
        "http://10.0.0.5:47113"
    );
}

#[test]
fn reports_a_failed_chat_test() {
    for (code, body, words) in [
        (401, "{}", "rejected the key"),
        (
            500,
            r#"{"error":{"message":"out of memory"}}"#,
            "out of memory",
        ),
        (404, r#"{"detail":"no such model"}"#, "no such model"),
        (200, r#"{"choices":[]}"#, "unexpected reply"),
    ] {
        let (base, _requests) = answering(code, body);
        let error =
            client::chat_test_at(&base, &pairing(), "m", Duration::from_secs(5)).unwrap_err();
        assert!(error.contains(words), "{error}");
    }
    let (base, _requests) = mock(|_| (200, "{}".into(), Duration::from_secs(3)));
    let error = client::chat_test_at(&base, &pairing(), "m", Duration::from_secs(1)).unwrap_err();
    assert!(error.contains("may still be loading"), "{error}");
}
