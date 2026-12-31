//! The lifetime token history, from small Hermes databases.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use omlx_client::history::{self, Counts, History, Problem, Row};
use rusqlite::{params, Connection};

const THEN: f64 = 1_800_000_000.0;
const DAY: f64 = 86_400.0;
const MAC: &str = "http://Mac-mini.local:8000/v1";
/// What each row added by `add` counts.
const ONE: Counts = Counts {
    prompt: 111,
    cached: 100,
    output: 5,
    requests: 1,
};

/// A scratch folder that is removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let id = std::process::id();
        let dir = std::env::temp_dir().join(format!("omlx-history-test-{id}-{name}"));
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

fn hosts() -> Vec<String> {
    vec!["Mac-mini.local:8000".to_string()]
}

/// A database as Hermes makes it, still open as Hermes would have it.
fn hermes_db(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))
        .unwrap();
    db.execute_batch(
        "CREATE TABLE session_model_usage (
            session_id TEXT, model TEXT, billing_provider TEXT, billing_base_url TEXT,
            billing_mode TEXT, task TEXT, api_call_count INTEGER, input_tokens INTEGER,
            output_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER,
            reasoning_tokens INTEGER, first_seen REAL, last_seen REAL,
            PRIMARY KEY (session_id, model, billing_provider, billing_base_url,
                billing_mode, task))",
    )
    .unwrap();
    db
}

fn add(db: &Connection, session: &str, provider: &str, url: &str) {
    db.execute(
        "INSERT INTO session_model_usage
            VALUES (?1, 'local', ?2, ?3, '', '', 1, 10, 5, 100, 1, 2, ?4, ?4)",
        params![session, provider, url, THEN],
    )
    .unwrap();
}

fn read(path: &Path) -> Vec<Row> {
    history::read(path, &hosts()).unwrap()
}

/// The local date of a time.
fn date(time: f64) -> String {
    Connection::open_in_memory()
        .unwrap()
        .query_row("SELECT date(?1, 'unixepoch', 'localtime')", [time], |r| {
            r.get(0)
        })
        .unwrap()
}

#[test]
fn counts_only_this_host_and_omlx() {
    let scratch = Scratch::new("hosts");
    let path = scratch.0.join("state.db");
    let db = hermes_db(&path);
    add(&db, "host", "custom", "http://mac-MINI.local.:8000/v1");
    add(&db, "provider", "omlx", "http://10.0.0.9:9/v1");
    add(&db, "custom", "custom:omlx", "");
    add(&db, "cloud", "openrouter", "https://openrouter.ai/api/v1");
    add(&db, "port", "custom", "http://Mac-mini.local:8001/v1");
    add(&db, "name", "custom", "http://other.local:8000/v1");
    let rows = read(&path);
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!((row.counts, &row.day), (ONE, &date(THEN)));
    }
}

#[test]
fn each_token_is_counted_once_on_the_day_it_was_used() {
    let scratch = Scratch::new("merge");
    let path = scratch.0.join("state.db");
    let db = hermes_db(&path);
    add(&db, "a", "omlx", MAC);
    // the writer is still open and nothing has been checkpointed
    assert!(scratch.0.join("state.db-wal").exists());

    let mut history = History::default();
    assert!(history.merge(&read(&path)));
    assert!(!history.merge(&read(&path)));
    assert_eq!(history.total(), ONE);

    let later = THEN + 3.0 * DAY;
    db.execute(
        "UPDATE session_model_usage SET input_tokens = input_tokens + 7, last_seen = ?1",
        [later],
    )
    .unwrap();
    assert!(history.merge(&read(&path)));
    let gained = Counts {
        prompt: 7,
        ..Counts::default()
    };
    assert_eq!(history.since(&date(later)), gained);
    assert_eq!(history.total(), ONE.plus(gained));
    assert_eq!(history.first_day(), Some(date(THEN).as_str()));

    // Hermes deleting the chat takes nothing back
    db.execute("DELETE FROM session_model_usage", []).unwrap();
    drop(db);
    assert!(!history.merge(&read(&path)));
    assert_eq!(history.total(), ONE.plus(gained));
}

#[test]
fn reads_older_databases() {
    let scratch = Scratch::new("old");
    let new = scratch.0.join("new.db");
    let db = hermes_db(&new);
    add(&db, "a", "omlx", MAC);

    let old = scratch.0.join("old.db");
    let db = Connection::open(&old).unwrap();
    db.execute_batch(
        "CREATE TABLE session_model_usage (
            session_id TEXT, model TEXT, billing_provider TEXT, billing_base_url TEXT,
            api_call_count INTEGER, input_tokens INTEGER, output_tokens INTEGER,
            cache_read_tokens INTEGER, cache_write_tokens INTEGER,
            reasoning_tokens INTEGER, first_seen REAL, last_seen REAL)",
    )
    .unwrap();
    db.execute(
        "INSERT INTO session_model_usage
            VALUES ('a', 'local', 'omlx', ?1, 1, 10, 5, 100, 1, 2, ?2, NULL)",
        params![MAC, THEN],
    )
    .unwrap();
    // the same row, so that an upgrade of Hermes does not count it twice
    assert_eq!(read(&old), read(&new));

    let none = scratch.0.join("none.db");
    let db = Connection::open(&none).unwrap();
    db.execute_batch("CREATE TABLE sessions (id TEXT)").unwrap();
    assert_eq!(history::read(&none, &hosts()), Err(Problem::TooOld));

    let missing = scratch.0.join("missing.db");
    assert_eq!(history::read(&missing, &hosts()), Ok(Vec::new()));
    assert!(!missing.exists());
}

#[test]
fn the_ledger_is_kept() {
    let scratch = Scratch::new("file");
    let file = scratch.0.join("data").join("history.json");
    assert_eq!(History::load(&file), Ok(History::default()));

    let mut history = History::default();
    history.merge(&[Row {
        key: "k".to_string(),
        day: "2026-12-30".to_string(),
        counts: ONE,
    }]);
    history.save(&file).unwrap();
    assert_eq!(History::load(&file), Ok(history));

    for bad in ["nonsense", r#"{"v":2,"days":{},"seen":{}}"#] {
        fs::write(&file, bad).unwrap();
        assert_eq!(History::load(&file), Ok(History::default()));
        let aside = fs::read_to_string(file.with_extension("json.bad")).unwrap();
        assert_eq!(aside, bad);
    }
}

#[test]
fn one_bad_database_does_not_lose_the_others() {
    let scratch = Scratch::new("refresh");
    let homes: Vec<PathBuf> = ["good", "broken", "empty"]
        .iter()
        .map(|name| scratch.0.join(name))
        .collect();
    for home in &homes {
        fs::create_dir_all(home).unwrap();
    }
    let db = hermes_db(&homes[0].join("state.db"));
    add(&db, "a", "omlx", MAC);
    let broken = homes[1].join("state.db");
    fs::write(broken, "not a database ".repeat(100)).unwrap();

    let file = scratch.0.join("history.json");
    let writes = Mutex::new(());
    for _ in 0..2 {
        let shown = history::refresh(&file, &homes, &hosts(), &writes).unwrap();
        assert_eq!(shown.total, ONE);
        assert_eq!(shown.days.len(), 30);
        assert!(shown.found && !shown.too_old);
        assert!(shown.problem.is_some());
    }
}

#[test]
fn days_run_oldest_first() {
    let days = history::last_days(30);
    assert_eq!(days.len(), 30);
    assert!(days.windows(2).all(|pair| pair[0] < pair[1]));
}
