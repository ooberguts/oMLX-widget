//! How many tokens this PC has used, for good. Hermes records its own use in
//! each profile's `state.db`, but may delete old chats, so the app adds it up
//! in a ledger of its own.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::hermes;

/// How long to wait while Hermes is writing its database.
const BUSY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Includes `cached`.
    pub prompt: u64,
    pub cached: u64,
    pub output: u64,
    pub requests: u64,
}

impl Counts {
    /// Both sides combined by `f`, field by field.
    fn each(self, other: Counts, f: impl Fn(u64, u64) -> u64) -> Counts {
        Counts {
            prompt: f(self.prompt, other.prompt),
            cached: f(self.cached, other.cached),
            output: f(self.output, other.output),
            requests: f(self.requests, other.requests),
        }
    }

    pub fn plus(self, other: Counts) -> Counts {
        self.each(other, u64::saturating_add)
    }

    /// Tokens in and out.
    pub fn tokens(self) -> u64 {
        self.prompt.saturating_add(self.output)
    }

    /// As the ledger writes it.
    fn list(self) -> [u64; 4] {
        [self.prompt, self.cached, self.output, self.requests]
    }

    fn from_json(value: &Value) -> Option<Counts> {
        match value.as_array()?.as_slice() {
            [prompt, cached, output, requests] => Some(Counts {
                prompt: prompt.as_u64()?,
                cached: cached.as_u64()?,
                output: output.as_u64()?,
                requests: requests.as_u64()?,
            }),
            _ => None,
        }
    }
}

/// What one Hermes session has used of one model, so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The same for this row every time it is read.
    pub key: String,
    /// The local date it was last used, `YYYY-MM-DD`.
    pub day: String,
    pub counts: Counts,
}

/// Why a database could not be counted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// This version of Hermes does not record its use.
    TooOld,
    Failed(String),
}

/// `name:port`, ready to compare.
fn normal(authority: &str) -> Option<String> {
    let (host, port) = authority.rsplit_once(':')?;
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    Some(format!("{host}:{port}"))
}

/// The `name:port` of a URL, ready to compare.
fn authority(url: &str) -> Option<String> {
    let (_, rest) = url.trim().split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    normal(rest[..end].rsplit('@').next()?)
}

/// The rows of one database that used a model at one of `hosts` (`name:port`),
/// or through a provider called oMLX. The database is never written.
pub fn read(db: &Path, hosts: &[String]) -> Result<Vec<Row>, Problem> {
    if !db.exists() {
        return Ok(Vec::new());
    }
    query(db, hosts)
        .map_err(|e| {
            Problem::Failed(format!("Could not read {}: {e}", db.display()))
        })?
        .ok_or(Problem::TooOld)
}

/// None if the database has no usage table.
fn query(path: &Path, hosts: &[String]) -> rusqlite::Result<Option<Vec<Row>>> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(BUSY)?;

    let mut pragma = db.prepare("PRAGMA table_info(session_model_usage)")?;
    let columns = pragma
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if columns.is_empty() {
        return Ok(None);
    }
    // columns that older versions of Hermes do not have
    let optional = |name: &str| {
        if columns.iter().any(|c| c == name) {
            format!("CAST({name} AS TEXT)")
        } else {
            "''".to_string()
        }
    };
    let sql = format!(
        "SELECT CAST(session_id AS TEXT), CAST(model AS TEXT), CAST(billing_provider AS TEXT),
            CAST(billing_base_url AS TEXT), {}, {},
            CAST(input_tokens AS INTEGER), CAST(cache_read_tokens AS INTEGER),
            CAST(cache_write_tokens AS INTEGER), CAST(output_tokens AS INTEGER),
            CAST(api_call_count AS INTEGER),
            COALESCE(date(COALESCE(last_seen, first_seen), 'unixepoch', 'localtime'),
                date('now', 'localtime'))
        FROM session_model_usage",
        optional("billing_mode"),
        optional("task"),
    );

    let wanted: Vec<String> = hosts.iter().filter_map(|h| normal(h)).collect();
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query([])?;
    let mut found = Vec::new();
    while let Some(r) = rows.next()? {
        let text = |i: usize| -> rusqlite::Result<String> {
            Ok(r.get::<_, Option<String>>(i)?.unwrap_or_default())
        };
        let count = |i: usize| -> rusqlite::Result<u64> {
            let n = r.get::<_, Option<i64>>(i)?.unwrap_or(0);
            Ok(u64::try_from(n).unwrap_or(0))
        };
        let id = [text(0)?, text(1)?, text(2)?, text(3)?, text(4)?, text(5)?];
        let ours = matches!(id[2].as_str(), "omlx" | "custom:omlx")
            || authority(&id[3]).is_some_and(|a| wanted.contains(&a));
        if !ours {
            continue;
        }
        let (input, cached, written) = (count(6)?, count(7)?, count(8)?);
        // without the database's path: a cloned profile repeats the same sessions
        let digest = Sha256::digest(id.join("\x1f").as_bytes());
        found.push(Row {
            key: STANDARD.encode(&digest[..12]),
            day: r.get(11)?,
            counts: Counts {
                prompt: input.saturating_add(cached).saturating_add(written),
                cached,
                output: count(9)?,
                requests: count(10)?,
            },
        });
    }
    Ok(Some(found))
}

/// The local dates of the last `n` days, oldest first.
pub fn last_days(n: u32) -> Vec<String> {
    let days = || -> rusqlite::Result<Vec<String>> {
        let db = Connection::open_in_memory()?;
        let mut statement = db.prepare(
            "WITH RECURSIVE ago(n) AS (SELECT ?1 - 1 UNION ALL SELECT n - 1 FROM ago WHERE n > 0)
            SELECT date('now', 'localtime', '-' || n || ' days') FROM ago ORDER BY n DESC",
        )?;
        let dates = statement.query_map([i64::from(n)], |r| r.get(0))?;
        dates.collect()
    };
    days().unwrap_or_default()
}

/// The ledger.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    /// What was used on each local date.
    pub days: BTreeMap<String, Counts>,
    /// The most each row has said, so that it is only counted once.
    pub seen: BTreeMap<String, Counts>,
}

impl History {
    /// Count what `rows` have gained since they were last seen. True if anything.
    pub fn merge(&mut self, rows: &[Row]) -> bool {
        let mut changed = false;
        for row in rows {
            let seen = self.seen.get(&row.key).copied().unwrap_or_default();
            let gained = row.counts.each(seen, u64::saturating_sub);
            if gained == Counts::default() {
                continue;
            }
            let day = self.days.entry(row.day.clone()).or_default();
            *day = day.plus(gained);
            self.seen
                .insert(row.key.clone(), seen.each(row.counts, Ord::max));
            changed = true;
        }
        changed
    }

    pub fn total(&self) -> Counts {
        self.since("")
    }

    /// What was used on `day` and after.
    pub fn since(&self, day: &str) -> Counts {
        self.days
            .range(day.to_string()..)
            .fold(Counts::default(), |sum, (_, c)| sum.plus(*c))
    }

    pub fn first_day(&self) -> Option<&str> {
        self.days.keys().next().map(String::as_str)
    }

    fn to_json(&self) -> String {
        let lists = |map: &BTreeMap<String, Counts>| {
            map.iter()
                .map(|(k, c)| (k.clone(), c.list()))
                .collect::<BTreeMap<_, _>>()
        };
        json!({"v": 1, "days": lists(&self.days), "seen": lists(&self.seen)}).to_string()
    }

    fn from_json(text: &[u8]) -> Option<History> {
        let j: Value = serde_json::from_slice(text).ok()?;
        if j["v"].as_u64() != Some(1) {
            return None;
        }
        let map = |value: &Value| -> Option<BTreeMap<String, Counts>> {
            value
                .as_object()?
                .iter()
                .map(|(k, v)| Some((k.clone(), Counts::from_json(v)?)))
                .collect()
        };
        Some(History {
            days: map(&j["days"])?,
            seen: map(&j["seen"])?,
        })
    }

    /// An empty ledger if there is none yet. One that makes no sense is set
    /// aside, and fills again from Hermes. One that cannot be read is an error,
    /// so that it is not written over.
    pub fn load(path: &Path) -> Result<History, String> {
        let failed = |e: io::Error| format!("Could not read {}: {e}", path.display());
        let text = match fs::read(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(History::default()),
            Err(e) => return Err(failed(e)),
        };
        if let Some(history) = History::from_json(&text) {
            return Ok(history);
        }
        let aside = path.with_extension("json.bad");
        fs::copy(path, aside).map_err(failed)?;
        Ok(History::default())
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        path.parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|_| hermes::write_private(path, self.to_json().as_bytes()))
            .map_err(|e| format!("Could not save the token history: {e}"))
    }
}

/// What the window shows of the ledger.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub total: Counts,
    pub first_day: Option<String>,
    /// The last 30 days, oldest first.
    pub days: Vec<(String, Counts)>,
    /// Some database records its use.
    pub found: bool,
    /// Some database is from a Hermes that does not.
    pub too_old: bool,
    pub problem: Option<String>,
}

impl Snapshot {
    pub fn today(&self) -> Counts {
        self.days.last().map(|(_, c)| *c).unwrap_or_default()
    }

    /// Today and the six days before.
    pub fn week(&self) -> Counts {
        self.days
            .iter()
            .rev()
            .take(7)
            .fold(Counts::default(), |sum, (_, c)| sum.plus(*c))
    }
}

/// Bring the ledger in `file` up to date with the Hermes profiles in `homes`.
/// `writes` is held only while the ledger is, not while Hermes is read.
pub fn refresh(
    file: &Path,
    homes: &[PathBuf],
    hosts: &[String],
    writes: &Mutex<()>,
) -> Result<Snapshot, String> {
    let mut shown = Snapshot::default();
    let mut rows = Vec::new();
    for home in homes {
        let db = home.join("state.db");
        if !db.exists() {
            continue;
        }
        match read(&db, hosts) {
            Ok(more) => {
                shown.found = true;
                rows.extend(more);
            }
            Err(Problem::TooOld) => shown.too_old = true,
            Err(Problem::Failed(e)) => shown.problem = Some(e),
        }
    }

    let _writes = writes.lock().unwrap_or_else(|e| e.into_inner());
    let mut history = History::load(file)?;
    if history.merge(&rows) {
        if let Err(e) = history.save(file) {
            shown.problem = Some(e);
        }
    }
    shown.total = history.total();
    shown.first_day = history.first_day().map(str::to_string);
    shown.days = last_days(30)
        .into_iter()
        .map(|day| {
            let counts = history.days.get(&day).copied().unwrap_or_default();
            (day, counts)
        })
        .collect();
    Ok(shown)
}
