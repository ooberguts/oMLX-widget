//! Self-update from this repository's latest GitHub release.
//!
//! A release is used only if it has `oMLX-Client-Windows-x64.exe` with a sha256
//! digest and a newer version. The running exe is renamed aside (Windows allows
//! that), the download takes its place and is started. The old exe is kept until
//! the new one has shown its window; if it does not, the old one is put back.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::Agent;

pub const API: &str = "https://api.github.com/repos/ooberguts/oMLX-widget/releases/latest";
pub const ASSET: &str = "oMLX-Client-Windows-x64.exe";
const DOWNLOADS: &str = "https://github.com/ooberguts/oMLX-widget/releases/download/";
const MAX_SIZE: u64 = 200 * 1024 * 1024;
/// Passed to the new exe with the file it must create once its window is up.
pub const AFTER_UPDATE: &str = "--after-update";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    /// Lowercase hex.
    pub sha256: String,
}

/// `1.2.3` or `v1.2.3`; anything else (a prerelease suffix) is not comparable.
pub fn parse_version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let mut out = [0; 3];
    for slot in &mut out {
        let part = parts.next()?;
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    matches!((parse_version(candidate), parse_version(current)), (Some(a), Some(b)) if a > b)
}

fn parse_digest(digest: &str) -> Option<String> {
    let hex = digest.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hex.to_ascii_lowercase())
}

/// The update on offer in a `releases/latest` reply, if any.
pub fn parse_release(reply: &Value, current: &str) -> Option<Release> {
    if reply["draft"].as_bool() == Some(true) || reply["prerelease"].as_bool() == Some(true) {
        return None;
    }
    let tag = reply["tag_name"].as_str()?;
    if !is_newer(tag, current) {
        return None;
    }
    let asset = reply["assets"]
        .as_array()?
        .iter()
        .find(|a| a["name"] == ASSET)?;
    let url = asset["browser_download_url"].as_str()?;
    if !url.starts_with(DOWNLOADS) {
        return None;
    }
    Some(Release {
        version: tag.strip_prefix('v').unwrap_or(tag).to_string(),
        url: url.to_string(),
        sha256: parse_digest(asset["digest"].as_str()?)?,
    })
}

fn agent() -> Agent {
    Agent::config_builder()
        .https_only(true)
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(600)))
        .user_agent(concat!("omlx-client/", env!("APP_VERSION")))
        .build()
        .into()
}

/// Ask GitHub for an update.
pub fn check(current: &str) -> Result<Option<Release>, String> {
    let failed = |e: ureq::Error| format!("Could not check for updates: {e}");
    let mut reply = agent()
        .get(API)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(failed)?;
    let text = reply.body_mut().read_to_string().map_err(failed)?;
    let json = serde_json::from_str(&text)
        .map_err(|_| "Could not check for updates: unreadable answer.".to_string())?;
    Ok(parse_release(&json, current))
}

pub fn sha256_hex(data: &mut impl Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let n = data.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn beside(exe: &Path, extension: &str) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(".");
    name.push(extension);
    PathBuf::from(name)
}

/// The paths an update uses, all beside the exe so renames stay on one volume.
pub struct Files {
    pub exe: PathBuf,
    pub new: PathBuf,
    pub old: PathBuf,
    pub failed: PathBuf,
    /// Created by the new exe to say it started.
    pub started: PathBuf,
}

impl Files {
    pub fn for_exe(exe: &Path) -> Files {
        Files {
            exe: exe.to_path_buf(),
            new: beside(exe, "new"),
            old: beside(exe, "old"),
            failed: beside(exe, "failed"),
            started: beside(exe, "started"),
        }
    }
}

/// Write `data` to the `.new` file, keeping it only if its digest matches.
pub fn save_verified(data: &mut impl Read, files: &Files, sha256: &str) -> Result<(), String> {
    let result = (|| -> io::Result<String> {
        let mut out = fs::File::create(&files.new)?;
        let size = io::copy(&mut data.take(MAX_SIZE + 1), &mut out)?;
        if size > MAX_SIZE {
            return Err(io::Error::other("the download is too large"));
        }
        out.flush()?;
        out.sync_all()?;
        drop(out);
        sha256_hex(&mut fs::File::open(&files.new)?)
    })();
    let problem = match result {
        Ok(actual) if actual == sha256 => return Ok(()),
        Ok(_) => "The download does not match its published checksum; nothing was changed.".into(),
        Err(e) => {
            format!("Could not save the update: {e}. The app must be in a folder you can write to.")
        }
    };
    let _ = fs::remove_file(&files.new);
    Err(problem)
}

/// exe -> .old, .new -> exe. On failure the exe is left where it was.
fn swap(files: &Files) -> Result<(), String> {
    let failed = |e: io::Error| format!("Could not replace the app: {e}");
    match fs::remove_file(&files.old) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(failed(e)),
        _ => {}
    }
    fs::rename(&files.exe, &files.old).map_err(failed)?;
    if let Err(e) = rename_when_free(&files.new, &files.exe) {
        let _ = fs::rename(&files.old, &files.exe);
        return Err(failed(e));
    }
    Ok(())
}

/// An antivirus may hold a new file open for a moment.
fn rename_when_free(from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match fs::rename(from, to) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && tries < 50 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            other => return other,
        }
    }
}

/// Put `.old` back. The new exe may be missing (an antivirus may take it).
fn roll_back(files: &Files) -> io::Result<()> {
    let _ = fs::remove_file(&files.failed);
    if files.exe.exists() {
        fs::rename(&files.exe, &files.failed)?;
    }
    fs::rename(&files.old, &files.exe)?;
    let _ = fs::remove_file(&files.failed);
    Ok(())
}

/// Swap the verified `.new` file in, start it and wait until it says it is up.
/// On `Ok` the caller must exit; on `Err` the old exe is back in place.
pub fn replace_and_start(
    files: &Files,
    mut command: Command,
    wait: Duration,
) -> Result<(), String> {
    let _ = fs::remove_file(&files.started);
    swap(files)?;
    command.arg(AFTER_UPDATE).arg(&files.started);
    let problem = match command.spawn() {
        Err(e) => format!("the new version could not be started: {e}"),
        Ok(mut child) => {
            let deadline = Instant::now() + wait;
            loop {
                if files.started.exists() {
                    // removing it tells the new exe it may delete the old one
                    let _ = fs::remove_file(&files.started);
                    return Ok(());
                }
                match child.try_wait() {
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(100))
                    }
                    Ok(Some(status)) => {
                        break format!("the new version stopped at once ({status})")
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break "the new version did not start in time".to_string();
                    }
                }
            }
        }
    };
    match roll_back(files) {
        Ok(()) => Err(format!("Update undone: {problem}.")),
        Err(e) => Err(format!(
            "Update failed: {problem}, and the old version could not be restored ({e}). It is at {}",
            files.old.display()
        )),
    }
}

/// Why an install did not happen.
pub enum InstallError {
    /// Worth trying again later.
    Retry(String),
    /// This version does not start here.
    Broken(String),
}

/// Download, verify, swap and start `release`. On `Ok` the caller must exit.
pub fn install(release: &Release, exe: &Path) -> Result<(), InstallError> {
    let files = Files::for_exe(exe);
    let retry = |m: &str| InstallError::Retry(m.to_string());
    let _lock = Lock::take(&beside(exe, "lock"))
        .ok_or_else(|| retry("Another copy of the app is updating. Try again in a few minutes."))?;
    // another copy may already have updated the file this one was started from
    if fs::File::open(exe)
        .and_then(|mut f| sha256_hex(&mut f))
        .is_ok_and(|h| h == release.sha256)
    {
        return Err(retry(
            "The update is already installed. Close the app and open it again.",
        ));
    }
    let failed = |e: ureq::Error| InstallError::Retry(format!("Download failed: {e}"));
    let mut reply = agent().get(&release.url).call().map_err(failed)?;
    let mut body = reply.body_mut().with_config().limit(MAX_SIZE + 1).reader();
    save_verified(&mut body, &files, &release.sha256).map_err(InstallError::Retry)?;
    replace_and_start(&files, Command::new(exe), Duration::from_secs(60))
        .map_err(InstallError::Broken)
}

/// Held while one copy of the app updates. A lock left by a crash expires.
pub struct Lock(PathBuf);

impl Lock {
    pub fn take(path: &Path) -> Option<Lock> {
        let stale = fs::metadata(path)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > Duration::from_secs(900)));
        if stale {
            let _ = fs::remove_file(path);
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .ok()?;
        Some(Lock(path.to_path_buf()))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// In the new exe, once its window is up: say so, then remove the old exe after
/// the old process has seen the message and gone.
pub fn report_started(marker: &Path, exe: &Path) {
    let files = Files::for_exe(exe);
    // only ever a marker named for this exe (compared by name: Windows may spell
    // the folder differently)
    let named_for_us = marker
        .file_name()
        .zip(files.started.file_name())
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
    if !named_for_us || fs::write(marker, b"ok").is_err() {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..600 {
            std::thread::sleep(Duration::from_millis(200));
            if !files.started.exists() && remove_if_present(&files.old) {
                return;
            }
        }
    });
}

fn remove_if_present(path: &Path) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(e) => e.kind() == io::ErrorKind::NotFound,
    }
}

/// At a normal start: clear what an earlier update left behind.
pub fn clean_up(exe: &Path) {
    let files = Files::for_exe(exe);
    // not `.started`: another copy may be in the middle of an update
    for path in [files.old, files.failed] {
        remove_if_present(&path);
    }
}
