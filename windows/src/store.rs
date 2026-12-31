//! What is remembered between runs: the client key in Windows Credential
//! Manager, everything else in `%APPDATA%\oMLX Client\settings.json`.

use std::collections::BTreeMap;
use std::fs;
use std::net::Ipv4Addr;
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::live;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    /// `http://HOST:PORT` of the paired host.
    pub origin: Option<String>,
    /// The host's IPv4 address that last worked, for when its name does not.
    pub address: Option<Ipv4Addr>,
    pub auto_update: bool,
    /// An update that failed to start; not installed automatically again.
    pub failed_version: Option<String>,
    /// The best average speed seen from each host, by origin.
    pub best_tps: BTreeMap<String, f64>,
}

pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("OMLX_CLIENT_DATA") {
        return Some(dir.into());
    }
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("oMLX Client"))
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config").join("omlx-client"))
    }
}

impl Settings {
    fn from_json(text: &str) -> Settings {
        let j: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let text = |k: &str| j[k].as_str().map(str::to_string);
        Settings {
            origin: text("origin"),
            address: text("address").and_then(|a| a.parse().ok()),
            auto_update: j["auto_update"].as_bool().unwrap_or(false),
            failed_version: text("failed_version"),
            best_tps: j["best_tps"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(host, v)| Some((host.clone(), live::believable(v.as_f64()?)?)))
                .collect(),
        }
    }

    fn to_json(&self) -> String {
        json!({
            "origin": self.origin,
            "address": self.address,
            "auto_update": self.auto_update,
            "failed_version": self.failed_version,
            "best_tps": self.best_tps,
        })
        .to_string()
    }

    pub fn load() -> Settings {
        data_dir()
            .and_then(|d| fs::read_to_string(d.join("settings.json")).ok())
            .map(|t| Settings::from_json(&t))
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let dir = data_dir().ok_or("no settings folder")?;
        fs::create_dir_all(&dir)
            .and_then(|_| {
                crate::hermes::write_private(&dir.join("settings.json"), self.to_json().as_bytes())
            })
            .map_err(|e| format!("could not save settings: {e}"))
    }
}

/// The paired host's client key.
#[cfg(windows)]
pub mod secret {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND, FILETIME};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    pub const TARGET: &str = "ai.omlx.widget/remote-client-key";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub fn save(target: &str, key: &str) -> Result<(), String> {
        let mut name = wide(target);
        let mut user = wide("oMLX Client");
        let mut blob = key.as_bytes().to_vec();
        let credential = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            Comment: std::ptr::null_mut(),
            LastWritten: FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            CredentialBlobSize: u32::try_from(blob.len()).map_err(|_| "the key is too long")?,
            CredentialBlob: blob.as_mut_ptr(),
            // stays on this PC; does not roam with a domain profile
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: std::ptr::null_mut(),
            UserName: user.as_mut_ptr(),
        };
        // SAFETY: every pointer in `credential` outlives the call.
        if unsafe { CredWriteW(&credential, 0) } == 0 {
            // SAFETY: reads the thread's last error.
            let code = unsafe { GetLastError() };
            return Err(format!(
                "Windows Credential Manager refused the key (error {code})"
            ));
        }
        Ok(())
    }

    pub fn load(target: &str) -> Option<String> {
        let name = wide(target);
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: on success `found` points to a credential that CredFree releases.
        unsafe {
            if CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) == 0 {
                return None;
            }
            let c = &*found;
            let key = (!c.CredentialBlob.is_null()).then(|| {
                std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
            });
            CredFree(found.cast());
            String::from_utf8(key?).ok()
        }
    }

    pub fn delete(target: &str) -> Result<(), String> {
        let name = wide(target);
        // SAFETY: `name` is a terminated string.
        if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            // SAFETY: reads the thread's last error.
            let code = unsafe { GetLastError() };
            if code != ERROR_NOT_FOUND {
                return Err(format!("could not remove the key (error {code})"));
            }
        }
        Ok(())
    }
}

/// Elsewhere (development only) the key lives in memory and is never stored.
#[cfg(not(windows))]
pub mod secret {
    use std::collections::HashMap;
    use std::sync::Mutex;

    pub const TARGET: &str = "ai.omlx.widget/remote-client-key";
    static KEYS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

    pub fn save(target: &str, key: &str) -> Result<(), String> {
        let mut keys = KEYS.lock().unwrap_or_else(|e| e.into_inner());
        keys.get_or_insert_default()
            .insert(target.into(), key.into());
        Ok(())
    }

    pub fn load(target: &str) -> Option<String> {
        KEYS.lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()?
            .get(target)
            .cloned()
    }

    pub fn delete(target: &str) -> Result<(), String> {
        if let Some(keys) = KEYS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            keys.remove(target);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        let s = Settings {
            origin: Some("http://h:1".into()),
            address: Some(Ipv4Addr::new(192, 168, 1, 5)),
            auto_update: true,
            failed_version: Some("9.0.0".into()),
            best_tps: [("http://h:1".to_string(), 112.5)].into(),
        };
        assert_eq!(Settings::from_json(&s.to_json()), s);
        assert_eq!(Settings::from_json("not json"), Settings::default());
        assert!(!s.to_json().contains("key"));
    }

    #[test]
    fn reads_settings_saved_without_an_address() {
        let s = Settings::from_json(
            r#"{"origin":"http://h.local:8000","auto_update":true,"failed_version":null}"#,
        );
        assert_eq!(s.origin.as_deref(), Some("http://h.local:8000"));
        assert!(s.auto_update);
        assert_eq!(s.address, None);
        assert!(s.best_tps.is_empty());
    }

    #[test]
    fn ignores_a_bad_maximum() {
        let s = Settings::from_json(r#"{"best_tps":{"a":-1,"b":"9","c":1e9,"d":112}}"#);
        assert_eq!(s.best_tps, [("d".to_string(), 112.0)].into());
    }

    #[test]
    fn ignores_the_momentary_peaks_of_older_versions() {
        let s = Settings::from_json(r#"{"max_tps":{"a":962}}"#);
        assert!(s.best_tps.is_empty());
    }

    #[test]
    fn keeps_a_key_until_forgotten() {
        // A target of its own, so the real pairing is never touched.
        let target = format!("ai.omlx.widget/test-{}", std::process::id());
        secret::save(&target, "sk-test").unwrap();
        assert_eq!(secret::load(&target).as_deref(), Some("sk-test"));
        secret::delete(&target).unwrap();
        assert_eq!(secret::load(&target), None);
        secret::delete(&target).unwrap();
    }
}
