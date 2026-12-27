//! The pairing code, `omlx://HOST:PORT#KEY`. Same rules as the Swift parser.

/// Deliberately not `Debug`, so the key cannot end up in a log by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct Pairing {
    pub host: String,
    pub port: u16,
    pub key: String,
}

impl Pairing {
    pub fn origin(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    /// Strictly `omlx://HOST:PORT#KEY`. Anything else is rejected.
    pub fn parse(text: &str) -> Option<Pairing> {
        let rest = text.trim().strip_prefix("omlx://")?;
        let (authority, key) = rest.split_once('#')?;
        let (host, port) = split_authority(authority)?;
        if key.is_empty() || !key.bytes().all(|b| b > 0x20 && b < 0x7F) {
            return None;
        }
        Some(Pairing {
            host,
            port,
            key: key.to_string(),
        })
    }

    /// Rebuild from a stored `http://HOST:PORT` origin and the stored key.
    pub fn from_saved(origin: &str, key: &str) -> Option<Pairing> {
        let authority = origin.strip_prefix("http://")?;
        Pairing::parse(&format!("omlx://{authority}#{key}"))
    }
}

fn split_authority(authority: &str) -> Option<(String, u16)> {
    let (host, port) = authority.rsplit_once(':')?;
    let host_ok = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if !host_ok || port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u32 = port.parse().ok()?;
    if port == 0 || port > 65535 {
        return None;
    }
    Some((host.to_string(), port as u16))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_a_host_code() {
        let p = Pairing::parse("  omlx://Mac-mini.local:8000#sk-abc_123#x\r\n").unwrap();
        assert_eq!(p.host, "Mac-mini.local");
        assert_eq!(p.port, 8000);
        assert_eq!(p.key, "sk-abc_123#x");
        assert_eq!(p.origin(), "http://Mac-mini.local:8000");
    }

    #[test]
    fn rejects_everything_else() {
        for bad in [
            "",
            "Mac-mini.local:8000#k",
            "http://Mac-mini.local:8000#k",
            "OMLX://Mac-mini.local:8000#k",
            "omlx://Mac-mini.local:8000",
            "omlx://Mac-mini.local#k",
            "omlx://:8000#k",
            "omlx://Mac-mini.local:#k",
            "omlx://Mac-mini.local:0#k",
            "omlx://Mac-mini.local:65536#k",
            "omlx://Mac-mini.local:99999999999999999999#k",
            "omlx://Mac-mini.local:+80#k",
            "omlx://Mac-mini.local:8000#",
            "omlx://Mac-mini.local:8000#a b",
            "omlx://Mac-mini.local:8000#a\nb",
            "omlx://Mac-mini.local:8000#clé",
            "omlx://user@host:8000#k",
            "omlx://host/path:8000#k",
            "omlx://[::1]:8000#k",
            "omlx://a:b:8000#k",
            "omlx://hôst:8000#k",
        ] {
            assert!(Pairing::parse(bad).is_none(), "accepted {bad:?}");
        }
    }

    #[test]
    fn saved_pairing_round_trips() {
        let p = Pairing::from_saved("http://h.local:9000", "k").unwrap();
        assert_eq!((p.host.as_str(), p.port), ("h.local", 9000));
        assert!(Pairing::from_saved("https://h.local:9000", "k").is_none());
    }
}
