//! Point a Hermes Agent profile at the host. The edits are those of the Mac
//! app's `Resources/hermes.py`.
//!
//! Where Hermes lives follows its `hermes_constants.py`: `HERMES_HOME` if set,
//! otherwise `%LOCALAPPDATA%\hermes` on Windows and `~/.hermes` elsewhere.
//! Named profiles are `<root>/profiles/<name>`.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::yaml::{self, Map, Node};

/// Hermes refuses to launch below this.
pub const MIN_CONTEXT: u64 = 64_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub home: PathBuf,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    /// Already pointed at an `omlx` provider.
    pub wired: bool,
}

/// The Hermes root for this environment. `var` looks up an environment variable.
pub fn root_from(var: impl Fn(&str) -> Option<String>, windows: bool) -> Option<PathBuf> {
    let get = |name: &str| {
        var(name)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let user_home = || get(if windows { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let suffix = var("HERMES_DATA_DIR_SUFFIX").unwrap_or_default();
    let native = if windows {
        get("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| user_home().map(|h| h.join("AppData").join("Local")))
            .map(|base| base.join(format!("hermes{suffix}")))
    } else {
        user_home().map(|h| h.join(format!(".hermes{suffix}")))
    };
    let Some(mut set) = get("HERMES_HOME") else {
        return native;
    };
    if let Some(rest) = set.strip_prefix('~') {
        if rest.is_empty() || rest.starts_with(['/', '\\']) {
            set = format!("{}{rest}", user_home()?.display());
        }
    }
    let path = PathBuf::from(set);
    // HERMES_HOME may name one profile: the others are beside it.
    match (path.parent(), path.parent().and_then(Path::file_name)) {
        (Some(profiles), Some(name)) if name == "profiles" => {
            profiles.parent().map(Path::to_path_buf)
        }
        _ => Some(path),
    }
}

pub fn root() -> Option<PathBuf> {
    root_from(|n| std::env::var(n).ok(), cfg!(windows))
}

fn describe(name: &str, home: &Path) -> Profile {
    let config = fs::read_to_string(home.join("config.yaml"))
        .ok()
        .and_then(|t| yaml::parse(&t).ok().flatten())
        .and_then(|n| match n {
            Node::Map(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    let model = config.map_at("model");
    let omlx = config.map_at("providers").map_at("omlx");
    let provider = model.get_text("provider").map(str::to_string);
    Profile {
        name: name.to_string(),
        home: home.to_path_buf(),
        wired: provider.as_deref() == Some("omlx") && !omlx.0.is_empty(),
        provider,
        model: model.get_text("default").map(str::to_string),
        base_url: omlx
            .get_text("base_url")
            .or_else(|| model.get_text("base_url"))
            .map(str::to_string),
    }
}

/// The root profile plus every named one (SOUL.md is the marker).
pub fn discover(root: &Path) -> Vec<Profile> {
    let mut out = Vec::new();
    if root.join("SOUL.md").exists() || root.join("config.yaml").exists() {
        out.push(describe("default", root));
    }
    let mut named: Vec<PathBuf> = fs::read_dir(root.join("profiles"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    named.sort();
    for home in named {
        let Some(name) = home.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name == "default" || !home.join("SOUL.md").exists() {
            continue;
        }
        out.push(describe(name, &home));
    }
    out
}

/// Which profile to preselect. Never `default` if another will do: that is
/// usually the primary cloud profile.
pub fn preferred(profiles: &[Profile], host: &str) -> usize {
    profiles
        .iter()
        .position(|p| p.wired)
        .or_else(|| {
            let host = host.to_ascii_lowercase();
            profiles.iter().position(|p| {
                p.base_url
                    .as_ref()
                    .is_some_and(|u| u.to_ascii_lowercase().contains(&host))
            })
        })
        .or_else(|| {
            profiles
                .iter()
                .position(|p| p.name.to_ascii_lowercase().contains("omlx"))
        })
        .or_else(|| profiles.iter().position(|p| p.name != "default"))
        .unwrap_or(0)
}

#[derive(Clone, Copy)]
pub struct Target<'a> {
    pub model: &'a str,
    pub base_url: &'a str,
    pub api_key: &'a str,
    /// The model's context window, 0 if unknown.
    pub context: u64,
}

/// The config after the edit, as `hermes.py apply` makes it.
pub fn edit(mut config: Map, target: Target) -> Map {
    let string = |s: &str| Node::Str(s.to_string());

    let mut providers = config.map_at("providers");
    let mut entry = providers.map_at("omlx");
    entry.set("name", string("oMLX"));
    entry.set("base_url", string(target.base_url));
    entry.set("api_key", string(target.api_key));
    entry.set("api_mode", string("chat_completions"));
    entry.set("default_model", string(target.model));
    providers.set("omlx", Node::Map(entry));
    config.set("providers", Node::Map(providers));

    let mut model = config.map_at("model");
    // Keys a previous provider left behind confuse Hermes.
    for stale in [
        "base_url",
        "api_key",
        "api",
        "api_mode",
        "transport",
        "lmstudio_load_mode",
    ] {
        model.remove(stale);
    }
    model.set("provider", string("omlx"));
    model.set("default", string(target.model));
    if target.context > 0 {
        model.set("context_length", Node::Plain(target.context.to_string()));
    } else {
        model.remove("context_length");
    }
    model.remove("max_tokens");
    config.set("model", Node::Map(model));
    config
}

#[derive(Debug, PartialEq, Eq)]
pub struct Applied {
    pub config: PathBuf,
    pub backup: Option<PathBuf>,
    pub warning: Option<String>,
}

/// Back up `config.yaml`, then replace it atomically.
pub fn apply(home: &Path, target: Target) -> Result<Applied, String> {
    let path = home.join("config.yaml");
    let old = match fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    let mut config = Map::default();
    if let Some(bytes) = &old {
        let unreadable = |e: String| {
            format!(
                "could not parse {}: {e}. It was not changed.",
                path.display()
            )
        };
        let text = std::str::from_utf8(bytes).map_err(|e| unreadable(e.to_string()))?;
        if let Some(Node::Map(m)) = yaml::parse(text).map_err(unreadable)? {
            config = m;
        }
    }

    let backup = match &old {
        Some(bytes) => Some(back_up(&path, bytes).map_err(|e| format!("backup failed: {e}"))?),
        None => None,
    };

    let text = yaml::emit(&edit(config, target));
    // Write through a symlinked config rather than replacing the link.
    let real = match fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_symlink() => {
            fs::canonicalize(&path).map_err(|e| format!("write failed: {e}"))?
        }
        _ => path.clone(),
    };
    fs::create_dir_all(home)
        .and_then(|_| write_private(&real, text.as_bytes()))
        .map_err(|e| format!("write failed: {e}"))?;

    let warning = (target.context > 0 && target.context < MIN_CONTEXT).then(|| {
        format!(
            "Hermes wants at least {MIN_CONTEXT} tokens of context; this model offers {}.",
            target.context
        )
    });
    Ok(Applied {
        config: path,
        backup,
        warning,
    })
}

/// Only its owner may read it where the platform has file modes; on Windows it
/// inherits the profile folder's permissions.
fn create_new_private(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// `config.yaml.bak.YYYYmmdd-HHMMSS`, never overwriting an earlier backup.
fn back_up(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let stamp = format!(".bak.{}", timestamp());
    for n in 0..100 {
        let name = if n == 0 {
            stamp.clone()
        } else {
            format!("{stamp}-{n}")
        };
        let backup = with_suffix(path, &name);
        match create_new_private(&backup) {
            Ok(mut f) => {
                f.write_all(bytes)?;
                f.sync_all()?;
                return Ok(backup);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("too many backups in the same second"))
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = with_suffix(path, &format!(".{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let result = (|| {
        let mut f = create_new_private(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        // Windows refuses the swap while another program holds the file open.
        let mut tries = 0;
        loop {
            match fs::rename(&tmp, path) {
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied && tries < 20 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                other => return other,
            }
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Local time on Windows, UTC elsewhere.
fn timestamp() -> String {
    #[cfg(windows)]
    {
        // SAFETY: GetLocalTime only fills the struct it is given.
        let t = unsafe {
            let mut t = std::mem::zeroed();
            windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
            t
        };
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        )
    }
    #[cfg(not(windows))]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        utc_stamp(secs)
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn utc_stamp(secs: u64) -> String {
    // Howard Hinnant's civil_from_days.
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let t = secs % 86_400;
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        t / 3600,
        t / 60 % 60,
        t % 60
    )
}

/// The same settings as text to merge by hand, for a Hermes this app cannot
/// edit (in WSL). `key` may be a placeholder for display.
pub fn config_block(target: Target) -> String {
    let mut block = edit(Map::default(), target);
    if target.context == 0 {
        block.map_at("model").remove("context_length");
    }
    block.remove("max_tokens");
    yaml::emit(&block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_stamps() {
        assert_eq!(utc_stamp(0), "19700101-000000");
        assert_eq!(utc_stamp(1_709_164_800), "20240229-000000");
        assert_eq!(utc_stamp(1_798_415_999), "20261227-235959");
    }
}
