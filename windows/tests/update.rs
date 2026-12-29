//! Version and digest checks, and replacing the exe with rollback.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use omlx_client::update::{self, Files, Lock};
use serde_json::{json, Value};

const HASH_OF_NEW: &str = "11507a0e2f5e69d5dfa40a62a1bd7b6ee57e6bcd85c67c9b8431b36fff21c437";

fn release(tag: &str) -> Value {
    json!({
        "tag_name": tag, "draft": false, "prerelease": false,
        "assets": [
            {"name": "oMLX-Widget.zip", "browser_download_url": "x", "digest": "sha256:00"},
            {"name": "oMLX-Client-Windows-x64.exe",
             "browser_download_url": format!("https://github.com/ooberguts/oMLX-widget/releases/download/{tag}/oMLX-Client-Windows-x64.exe"),
             "digest": format!("sha256:{}", "AB".repeat(32))},
        ],
    })
}

#[test]
fn compares_versions_as_numbers() {
    assert!(update::is_newer("v2.0.10", "2.0.9"));
    assert!(update::is_newer("10.0.0", "9.9.9"));
    for not_newer in [
        "2.0.0",
        "v1.9.9",
        "v2.1",
        "2.1.0.1",
        "v2.1.0-rc1",
        "latest",
        "v2.+1.0",
        "",
    ] {
        assert!(!update::is_newer(not_newer, "2.0.0"), "{not_newer}");
    }
}

#[test]
fn takes_only_a_newer_release_with_a_verifiable_exe() {
    let found = update::parse_release(&release("v2.1.0"), "2.0.0").unwrap();
    assert_eq!(found.version, "2.1.0");
    assert_eq!(found.sha256, "ab".repeat(32));
    assert_eq!(update::parse_release(&release("v2.0.0"), "2.0.0"), None);

    let change = |f: fn(&mut Value)| {
        let mut r = release("v2.1.0");
        f(&mut r);
        update::parse_release(&r, "2.0.0")
    };
    assert_eq!(change(|r| r["prerelease"] = json!(true)), None);
    assert_eq!(change(|r| r["draft"] = json!(true)), None);
    assert_eq!(
        change(|r| {
            r["assets"].as_array_mut().unwrap().pop();
        }),
        None
    );
    assert_eq!(change(|r| r["assets"][1]["digest"] = json!(null)), None);
    assert_eq!(
        change(|r| r["assets"][1]["digest"] = json!("sha256:abc")),
        None
    );
    assert_eq!(
        change(|r| r["assets"][1]["digest"] = json!(format!("md5:{}", "a".repeat(64)))),
        None
    );
    assert_eq!(
        change(|r| r["assets"][1]["browser_download_url"] = json!("https://example.com/x.exe")),
        None
    );
    assert_eq!(change(|r| *r = json!({"message": "Not Found"})), None);
}

/// A folder holding an "installed app", removed when dropped.
struct App {
    dir: PathBuf,
    files: Files,
}

impl App {
    fn new(name: &str) -> App {
        let dir =
            std::env::temp_dir().join(format!("omlx-client-update-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let files = Files::for_exe(&dir.join("oMLX Client.exe"));
        fs::write(&files.exe, "old").unwrap();
        App { dir, files }
    }

    fn contents(&self) -> String {
        fs::read_to_string(&self.files.exe).unwrap()
    }

    fn download(&self) {
        update::save_verified(&mut &b"new"[..], &self.files, HASH_OF_NEW).unwrap();
    }

    fn entries(&self) -> usize {
        fs::read_dir(&self.dir).unwrap().count()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn keeps_a_download_only_if_its_digest_matches() {
    assert_eq!(update::sha256_hex(&mut &b"new"[..]).unwrap(), HASH_OF_NEW);
    let app = App::new("digest");
    let error = update::save_verified(&mut &b"tampered"[..], &app.files, HASH_OF_NEW).unwrap_err();
    assert!(error.contains("checksum"), "{error}");
    assert!(!app.files.new.exists());
    app.download();
    assert_eq!(fs::read_to_string(&app.files.new).unwrap(), "new");
    assert_eq!(app.contents(), "old");
}

/// Stands in for starting the new exe: a script, which is handed the flag and
/// marker path that the updater appends.
struct Fake(PathBuf);

impl Fake {
    fn new(behaviour: &str, test: &str) -> Fake {
        let dir =
            std::env::temp_dir().join(format!("omlx-client-fake-{}-{test}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (name, script) = if cfg!(windows) {
            let script = match behaviour {
                "up" => "@echo ok> \"%~2\"\r\n@ping -n 3 127.0.0.1 >nul\r\n",
                "crash" => "@exit /b 3\r\n",
                _ => "@ping -n 6 127.0.0.1 >nul\r\n",
            };
            ("fake.cmd", script)
        } else {
            let script = match behaviour {
                // $1 is the flag, $2 the marker
                "up" => "echo ok > \"$2\"\nsleep 1\n",
                "crash" => "exit 3\n",
                _ => "exec sleep 30\n",
            };
            ("fake.sh", script)
        };
        let path = dir.join(name);
        fs::write(&path, script).unwrap();
        Fake(path)
    }

    fn command(&self) -> Command {
        if cfg!(windows) {
            Command::new(&self.0)
        } else {
            let mut c = Command::new("sh");
            c.arg(&self.0);
            c
        }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

#[test]
fn swaps_in_a_version_that_starts_and_keeps_the_old_one() {
    let app = App::new("good");
    app.download();
    let fake = Fake::new("up", "good");
    update::replace_and_start(&app.files, fake.command(), Duration::from_secs(20)).unwrap();
    assert_eq!(app.contents(), "new");
    assert_eq!(fs::read_to_string(&app.files.old).unwrap(), "old");
    assert!(!app.files.started.exists());
    update::clean_up(&app.files.exe);
    assert_eq!(app.entries(), 1);
}

#[test]
fn puts_the_old_version_back_when_the_new_one_fails() {
    for (script, wait, words) in [
        ("crash", 20, "stopped at once"),
        ("hang", 1, "did not start in time"),
    ] {
        let app = App::new(script);
        app.download();
        let fake = Fake::new(script, script);
        let error =
            update::replace_and_start(&app.files, fake.command(), Duration::from_secs(wait))
                .unwrap_err();
        assert!(error.contains(words), "{error}");
        assert_eq!(app.contents(), "old");
        assert_eq!(app.entries(), 1, "{script}");
    }
    let app = App::new("unstartable");
    app.download();
    let missing = Command::new(app.dir.join("no-such-program"));
    let error = update::replace_and_start(&app.files, missing, Duration::from_secs(1)).unwrap_err();
    assert!(error.contains("could not be started"), "{error}");
    assert_eq!(app.contents(), "old");
}

#[test]
fn leaves_the_app_alone_without_a_download() {
    let app = App::new("nothing");
    let fake = Fake::new("up", "nothing");
    let error =
        update::replace_and_start(&app.files, fake.command(), Duration::from_secs(1)).unwrap_err();
    assert!(error.contains("Could not replace"), "{error}");
    assert_eq!(app.contents(), "old");
}

#[test]
fn only_reports_to_its_own_marker() {
    let app = App::new("marker");
    let other = app.dir.join("somewhere-else");
    update::report_started(&other, &app.files.exe);
    assert!(!other.exists());
}

#[test]
fn one_update_at_a_time() {
    let app = App::new("lock");
    let path = app.dir.join("lock");
    let held = Lock::take(&path).unwrap();
    assert!(Lock::take(&path).is_none());
    drop(held);
    assert!(Lock::take(&path).is_some());
}
