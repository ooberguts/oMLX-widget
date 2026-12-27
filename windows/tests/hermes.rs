//! The config edit, compared with what the Mac app's `hermes.py` writes.
//!
//! `fixtures/*.hermes-py.yaml` were written by `Resources/hermes.py`. With
//! `OMLX_PYTHON` naming a Python that has PyYAML, it is also run live and both
//! results are compared as PyYAML reads them. To rewrite the fixtures, also set
//! `OMLX_WRITE_FIXTURES=1`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use omlx_client::hermes::{self, Target};
use omlx_client::yaml::{self, Map, Node};

const CASES: [(&str, u64); 5] = [
    ("full", 131072),
    ("scalar-model", 0),
    ("empty", 8192),
    ("merge", 65536),
    ("missing", 100000),
];
const BASE_URL: &str = "http://Mac-mini.local:8000/v1";
const KEY: &str = "sk-test-0123:#'\"x";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// A scratch folder that is removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("omlx-client-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn profile_with(scratch: &Scratch, case: &str) -> PathBuf {
    let home = scratch.0.join(case);
    fs::create_dir_all(&home).unwrap();
    let input = fixtures().join(format!("{case}.yaml"));
    if input.exists() {
        fs::copy(input, home.join("config.yaml")).unwrap();
    }
    home
}

fn target(context: u64) -> Target<'static> {
    Target {
        model: "local",
        base_url: BASE_URL,
        api_key: KEY,
        context,
    }
}

/// How YAML 1.1 reads the kinds of value the fixtures use.
fn resolve(node: &Node) -> String {
    match node {
        Node::Str(s) => format!("str {s:?}"),
        Node::Plain(s) => match s.as_str() {
            "" | "~" | "null" => "null".into(),
            "yes" | "true" | "on" => "bool true".into(),
            "no" | "false" | "off" => "bool false".into(),
            _ if s.starts_with(|c: char| c.is_ascii_digit()) => {
                // PyYAML writes 1_000 back as 1000; a date stays a date
                format!("number {}", s.replace('_', ""))
            }
            _ => format!("str {s:?}"),
        },
        Node::Seq(items) => format!(
            "[{}]",
            items.iter().map(resolve).collect::<Vec<_>>().join(", ")
        ),
        Node::Map(Map(pairs)) => format!(
            "{{{}}}",
            pairs
                .iter()
                .map(|(k, v)| format!("{}: {}", resolve(k), resolve(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn read(path: &Path) -> Node {
    yaml::parse(&fs::read_to_string(path).unwrap())
        .unwrap()
        .unwrap()
}

#[test]
fn edits_like_hermes_py() {
    let python = std::env::var("OMLX_PYTHON").ok();
    let write = std::env::var_os("OMLX_WRITE_FIXTURES").is_some();
    let scratch = Scratch::new("compare");
    for (case, context) in CASES {
        let ours = profile_with(&scratch, case);
        hermes::apply(&ours, target(context)).unwrap();
        let expected = fixtures().join(format!("{case}.hermes-py.yaml"));

        if let Some(python) = &python {
            let theirs = profile_with(&scratch, &format!("py-{case}"));
            let input = fixtures().join(format!("{case}.yaml"));
            if input.exists() {
                fs::copy(input, theirs.join("config.yaml")).unwrap();
            }
            run_hermes_py(python, &theirs, context);
            same_to_pyyaml(
                python,
                &ours.join("config.yaml"),
                &theirs.join("config.yaml"),
            );
            if write {
                let text = fs::read_to_string(theirs.join("config.yaml")).unwrap();
                fs::write(&expected, text.replace("\r\n", "\n")).unwrap();
            }
        }

        assert_eq!(
            resolve(&read(&ours.join("config.yaml"))),
            resolve(&read(&expected)),
            "{case}"
        );
    }
}

fn run_hermes_py(python: &str, home: &Path, context: u64) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../Resources/hermes.py");
    let mut child = Command::new(python)
        .arg("-I")
        .arg(script)
        .args([
            "apply",
            "--api-key-stdin",
            "--model",
            "local",
            "--base-url",
            BASE_URL,
        ])
        .arg("--home")
        .arg(home)
        .args(["--ctx", &context.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{KEY}").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("\"ok\": true"), "{text}");
}

/// The real judge: PyYAML loads both files as the same objects, types and order.
fn same_to_pyyaml(python: &str, a: &Path, b: &Path) {
    const CHECK: &str = "import sys,yaml\n\
        load=lambda p: repr(yaml.safe_load(open(p,encoding='utf-8')))\n\
        a,b=load(sys.argv[1]),load(sys.argv[2])\n\
        sys.exit(0 if a==b else 'ours:   '+a+'\\ntheirs: '+b)";
    let out = Command::new(python)
        .args(["-I", "-c", CHECK])
        .arg(a)
        .arg(b)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn backs_up_then_replaces_and_keeps_the_rest() {
    let scratch = Scratch::new("backup");
    let home = profile_with(&scratch, "full");
    let original = fs::read(home.join("config.yaml")).unwrap();

    let first = hermes::apply(&home, target(131072)).unwrap();
    assert_eq!(fs::read(first.backup.as_ref().unwrap()).unwrap(), original);
    assert_eq!(first.warning, None);
    // a second apply in the same second must not overwrite the first backup
    let second = hermes::apply(&home, target(1000)).unwrap();
    assert_ne!(first.backup, second.backup);
    assert_eq!(fs::read(first.backup.unwrap()).unwrap(), original);
    assert!(second.warning.unwrap().contains("64000"));

    let text = fs::read_to_string(home.join("config.yaml")).unwrap();
    for line in [
        "  reasoning_effort: \"off\"",
        "  enabled: yes",
        "  disabled: \"no\"",
        "  version: \"1.10\"",
        "  temperature: 0.7",
        "  context_length: 1000",
        "    extra_setting: stays",
        "    api_key: keep-me",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
    for gone in ["max_tokens", "lmstudio", "127.0.0.1"] {
        assert!(!text.contains(gone), "{gone}");
    }
    assert!(fs::read_dir(&home).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .ends_with(".tmp")));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(home.join("config.yaml"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn leaves_an_unreadable_config_alone() {
    let scratch = Scratch::new("broken");
    for bad in [&b"model: [1,\n"[..], b"a: !thing x\n", b"\xff\xfe\x00"] {
        fs::write(scratch.0.join("config.yaml"), bad).unwrap();
        let error = hermes::apply(&scratch.0, target(0)).unwrap_err();
        assert!(error.contains("could not parse"), "{error}");
        assert_eq!(fs::read(scratch.0.join("config.yaml")).unwrap(), bad);
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 1);
    }
}

#[cfg(unix)]
#[test]
fn writes_through_a_symlinked_config() {
    let scratch = Scratch::new("link");
    let real = scratch.0.join("real.yaml");
    fs::write(&real, "a: 1\n").unwrap();
    std::os::unix::fs::symlink(&real, scratch.0.join("config.yaml")).unwrap();
    hermes::apply(&scratch.0, target(0)).unwrap();
    assert!(fs::symlink_metadata(scratch.0.join("config.yaml"))
        .unwrap()
        .is_symlink());
    assert!(fs::read_to_string(real).unwrap().contains("provider: omlx"));
}

#[test]
fn lists_profiles_as_hermes_py_does() {
    let scratch = Scratch::new("profiles");
    let root = &scratch.0;
    fs::write(
        root.join("config.yaml"),
        "model:\n  provider: openai\n  default: gpt\n",
    )
    .unwrap();
    for (name, soul, config) in [
        (
            "work",
            true,
            Some("model:\n  provider: omlx\nproviders:\n  omlx:\n    base_url: http://h/v1\n"),
        ),
        ("blank", true, None),
        ("no-soul", false, Some("model: {}\n")),
        (".hidden", true, None),
        ("default", true, None),
    ] {
        let home = root.join("profiles").join(name);
        fs::create_dir_all(&home).unwrap();
        if soul {
            fs::write(home.join("SOUL.md"), "").unwrap();
        }
        if let Some(c) = config {
            fs::write(home.join("config.yaml"), c).unwrap();
        }
    }
    let found = hermes::discover(root);
    let names: Vec<&str> = found.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["default", "blank", "work"]);
    assert_eq!(found[0].provider.as_deref(), Some("openai"));
    assert!(found[2].wired && found[2].base_url.as_deref() == Some("http://h/v1"));
    assert_eq!(hermes::preferred(&found, "h"), 2);
    assert_eq!(hermes::preferred(&found[..2], "h"), 1);
    assert_eq!(hermes::preferred(&found[..1], "h"), 0);
}

#[test]
fn finds_the_hermes_root_as_hermes_does() {
    let root = |vars: &[(&str, &str)], windows| {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        hermes::root_from(
            move |n| vars.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()),
            windows,
        )
    };
    let local = [("LOCALAPPDATA", "/u/AppData/Local"), ("USERPROFILE", "/u")];
    assert_eq!(
        root(&local, true),
        Some(Path::new("/u/AppData/Local").join("hermes"))
    );
    assert_eq!(
        root(&[("USERPROFILE", "/u")], true),
        Some(Path::new("/u").join("AppData").join("Local").join("hermes"))
    );
    assert_eq!(
        root(&[("HOME", "/h")], false),
        Some(Path::new("/h").join(".hermes"))
    );
    assert_eq!(
        root(&[("HERMES_HOME", "/custom"), local[0]], true),
        Some("/custom".into())
    );
    assert_eq!(
        root(&[("HERMES_HOME", "/custom/profiles/work")], true),
        Some("/custom".into())
    );
    assert_eq!(
        root(&[("HERMES_HOME", "  "), ("HOME", "/h")], false),
        Some(Path::new("/h").join(".hermes"))
    );
}

#[test]
fn offers_a_block_to_paste() {
    let block = hermes::config_block(Target {
        model: "local",
        base_url: "http://10.0.0.2:8000/v1",
        api_key: "K",
        context: 131072,
    });
    assert_eq!(
        block,
        "providers:\n  omlx:\n    name: oMLX\n    base_url: http://10.0.0.2:8000/v1\n    api_key: K\n    api_mode: chat_completions\n    default_model: local\nmodel:\n  provider: omlx\n  default: local\n  context_length: 131072\n"
    );
}
