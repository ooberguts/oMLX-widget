//! Hermes often runs inside WSL, where this app does not edit it. Find it, so the
//! user can be offered a config block to paste.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub distro: String,
    /// The Hermes folder inside the distribution.
    pub home: String,
}

/// `wsl.exe --list --quiet` writes UTF-16 unless `WSL_UTF8` is honoured.
pub fn parse_distros(output: &[u8]) -> Vec<String> {
    let text = if output.iter().skip(1).step_by(2).any(|&b| b == 0) {
        let units: Vec<u16> = output
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(output).into_owned()
    };
    text.lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\0' || c == '\u{feff}'))
        .filter(|l| !l.is_empty() && !l.starts_with("docker-desktop"))
        .map(str::to_string)
        .collect()
}

#[cfg(windows)]
fn run(args: &[&str]) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = Command::new("wsl.exe")
        .args(args)
        .env("WSL_UTF8", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match child.try_wait().ok()? {
            Some(status) if status.success() => break,
            Some(_) => return None,
            None if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    // the answers are a few lines, well within the pipe's buffer
    let mut out = Vec::new();
    child.stdout.take()?.read_to_end(&mut out).ok()?;
    Some(out)
}

/// Distributions that have a Hermes folder. May take seconds: it starts them.
#[cfg(windows)]
pub fn find() -> Vec<Install> {
    const SCRIPT: &str = "h=\"${HERMES_HOME:-$HOME/.hermes}\"; \
        { [ -f \"$h/config.yaml\" ] || [ -f \"$h/SOUL.md\" ]; } && printf %s \"$h\"";
    let Some(list) = run(&["--list", "--quiet"]) else {
        return Vec::new();
    };
    parse_distros(&list)
        .into_iter()
        .filter_map(|distro| {
            let out = run(&["--distribution", &distro, "--exec", "sh", "-c", SCRIPT])?;
            let home = String::from_utf8_lossy(&out).trim().to_string();
            (!home.is_empty()).then_some(Install { distro, home })
        })
        .collect()
}

#[cfg(not(windows))]
pub fn find() -> Vec<Install> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_encodings() {
        let utf16: Vec<u8> = "\u{feff}Ubuntu\r\ndocker-desktop\r\nDebian\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(parse_distros(&utf16), ["Ubuntu", "Debian"]);
        assert_eq!(parse_distros(b"Ubuntu-24.04\n"), ["Ubuntu-24.04"]);
        assert!(parse_distros(b"").is_empty());
    }
}
