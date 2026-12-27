//! Persistence, port of `nexthopd/store.py` (0.2.26) reshaped for the
//! protocol: minute rows and events kept locally for seven days, tests, an
//! upload queue of ready-to-send JSON lines, and a small key/value table for
//! the probe config and enrolment state. SQLite in WAL mode; additive
//! migrations only; `close_orphans` on start.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::kicks::Cause;
use crate::minute::MinuteRow;
use crate::score;
use crate::wire::{EventRecord, ModuleRecord, TestRecord};

/// Bumped on every schema change; every bump adds a fixture database under
/// `tests/fixtures/store-v<N>.sqlite` that the migration test must read.
///
/// v2 (2026-10-06): `network_number`. v3 (2026-10-08): the minute's `watched`
/// column and the `minute_watched` index, so Reliability reads a week of
/// minutes without parsing one row (`design/reliability-per-network.md`,
/// "Reading it cheaply"). v4 (2026-12-09): `module_results`, a measurement
/// module's results ([`Store::put_module`]). v5 (2026-12-25): the event's
/// `cause`, who ended a Wi-Fi association and why (`crate::kicks`). v6
/// (2026-12-25): `hours`, an hour's row folded once the hour is over and
/// kept for a year ([`Store::fold_hours`]). v7 (2026-12-25): the event's
/// `ap`, the person's names for the access points a Wi-Fi event was about
/// (`crate::wifinames`), never an address. v8 (2026-12-26): the minute's
/// `idx`, the index the agent scored it at as it closed
/// ([`Store::put_scored_minute`]), local only and never in the row's JSON,
/// which is the upload. Each is added by
/// [`Store::migrate`], to a new history as to an old one, so `SCHEMA` below
/// stays the v2 tables.
///
/// An older agent handed a newer history (a downgrade) opens it as it is:
/// `migrate` only moves a version up, and every step is additive, so a
/// table or column it does not know is left alone.
pub const SCHEMA_VERSION: i64 = 8;

/// Whether a stored minute row is watched time, over its JSON: not measured
/// under a sign-in page, and its router probe not refused
/// (`design/blocked-and-no-network.md` §3, `design/sign-in-pages.md`).
/// The rule as the store has always read it; since v3 it fills the
/// `watched` column of a row written without one (the migration, or an
/// older agent writing after it), and reads a history that has no column
/// at all. [`minute_watched`] is the same rule over the row itself, which
/// `put_minute` writes; a test holds the two equal.
const WATCHED_SQL: &str = "NOT coalesce(json_extract(row, '$.captive'), 0)
             AND NOT EXISTS (
               SELECT 1 FROM json_each(row, '$.blocked')
               WHERE json_extract(value, '$.leg') = 'local'
             )";

/// [`WATCHED_SQL`] over the row itself, for `put_minute`'s column.
fn minute_watched(row: &MinuteRow) -> bool {
    !row.captive && !row.blocked.iter().any(|b| b.leg == "local")
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
  key TEXT PRIMARY KEY, value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS minute (
  ts INTEGER PRIMARY KEY, row TEXT NOT NULL,
  lag REAL, local_p50 REAL, edge_p50 REAL, internet_p50 REAL, network TEXT
);
CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts INTEGER NOT NULL, ended_ts INTEGER, kind TEXT, severity TEXT,
  leg TEXT, detail TEXT
);
CREATE INDEX IF NOT EXISTS events_ts ON events(ts);
CREATE TABLE IF NOT EXISTS tests (
  ts INTEGER PRIMARY KEY, kind TEXT, engine TEXT,
  down_mbps REAL, up_mbps REAL, ping_idle REAL, ping_loaded REAL,
  jitter REAL, bytes INTEGER, ok INTEGER, network TEXT, row TEXT
);
CREATE INDEX IF NOT EXISTS tests_kind_ts ON tests(kind, ts);
CREATE TABLE IF NOT EXISTS queue (
  id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, line TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS network_number (
  n INTEGER PRIMARY KEY AUTOINCREMENT, fingerprint TEXT NOT NULL UNIQUE
);
"#;

/// The hours table (v6): one row an hour, `ts` the hour's start on the
/// computer's clock, `row` a [`crate::hours::HourRow`].
const HOURS_TABLE: &str = "CREATE TABLE IF NOT EXISTS hours (
  ts INTEGER PRIMARY KEY, network TEXT, row TEXT NOT NULL
);";

/// The most hours one [`Store::fold_hours`] folds.
pub const FOLD_HOURS_A_CALL: i64 = 6;

/// Where the hours are folded through: the end of the last hour folded.
pub const META_HOURS_THROUGH: &str = "hours_through";

/// An hour the history keeps, with the network most of its minutes were
/// on, by its fingerprint and number.
#[derive(Clone, Debug, PartialEq)]
pub struct KeptHour {
    pub row: crate::hours::HourRow,
    pub network: Option<String>,
    pub number: Option<u32>,
}

/// [`Store::footprint`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Footprint {
    /// The oldest minute row kept, `None` with none.
    pub oldest_minute: Option<i64>,
    /// Speed checks since the asked time, and the bytes they moved.
    pub checks: u32,
    pub check_bytes: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub ts: i64,
    pub ended_ts: Option<i64>,
    pub kind: String,
    pub severity: String,
    pub leg: String,
    pub detail: String,
    /// Who ended the Wi-Fi association and why, on a `roam` or
    /// `disassociate` the `kicks` module explained (v5). Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Cause>,
    /// The person's names for the access points a Wi-Fi event was about
    /// (v7, design/wifi-names.md): in the history only, never queued and
    /// never in a report. Absent when neither end has a name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ap: Option<crate::wifinames::ApPair>,
}

/// The newest event of a kind, and how many events of another kind began at
/// or after it ([`Store::recent_events_and_newest`]).
#[derive(Clone, Debug, PartialEq)]
pub struct NewestSince {
    pub event: Event,
    pub since: i64,
}

/// [`Store::recent_events_and_newest`]'s one statement: the recent events
/// with no count, then the newest event of the kind with its count. No
/// table aliases: `newest_ts` is the outer row's own name, so the count's
/// `ts` is its own table's.
/// `{cause}` is [`Store::cause_col`]'s.
const RECENT_AND_NEWEST_SQL: &str = "
    SELECT * FROM (
      SELECT id, ts, ended_ts, kind, severity, leg, detail, {cause}, {ap}, NULL FROM events
      WHERE ts >= ?1 AND ts <= ?6
      ORDER BY ts DESC, id DESC LIMIT ?2
    )
    UNION ALL
    SELECT id, newest_ts, ended_ts, kind, severity, leg, detail, cause, ap,
      (SELECT count(*) FROM events WHERE ts >= newest_ts AND ts <= ?6 AND kind = ?5)
    FROM (
      SELECT id, ts AS newest_ts, ended_ts, kind, severity, leg, detail, {cause} AS cause,
        {ap} AS ap FROM events
      WHERE ts >= ?4 AND ts <= ?6 AND kind = ?3
      ORDER BY ts DESC, id DESC LIMIT 1
    )";

/// The network a minute was measured on (`Store::minute_networks_between`).
#[derive(Clone, Debug, PartialEq)]
pub struct MinuteNetwork {
    pub ts: i64,
    pub fingerprint: String,
    pub kind: crate::wire::NetworkKind,
}

/// A network as the whole history holds it (`Store::kept_networks`).
#[derive(Clone, Debug, PartialEq)]
pub struct KeptNetwork {
    pub fingerprint: String,
    /// The first and last minute (or check) measured on it.
    pub first: i64,
    pub last: i64,
    /// How many minutes it holds.
    pub minutes: u32,
    /// The newest public address read on it, and that read's country.
    pub public_ip: Option<String>,
    pub country: Option<String>,
    /// Its number (`network_number`): given the first time a minute or a
    /// check was stored on it, kept while the history holds it and never
    /// given to another. A history the agent has not numbered yet (read
    /// before it upgraded the file) gets the next numbers free, in the
    /// order its networks were first seen.
    pub number: u32,
}

/// `(fraction fully down, count of disruptions, fraction disrupted)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutageStats {
    pub outage_fraction: f64,
    pub disruptions: i64,
    pub disruption_fraction: f64,
    /// Outages charged, by count: with `disruptions`, the dropouts a
    /// network's first hour is described by before it has a Reliability
    /// (design/reliability-per-network.md). Not in the reference.
    pub outages: i64,
}

/// Past this between the end of one minute row's minute and the start of
/// the next row, nobody was watching (spec 1.2.0, Nexthop 0.2.43
/// `UNWATCHED_GAP_S`). The minute flush drifts a little past every 60 s and
/// so occasionally skips a bucket, which leaves exactly 60 s; twice that is
/// not drift.
pub const UNWATCHED_GAP_S: f64 = 120.0;

/// Reliability over a window as the agent scores it: the component, and
/// what it was charged against, so a panel or a report can say "watched 14
/// of 24 h" beside it. One place, because the tray, the panel and the text
/// report must not disagree about what was watched.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WatchedReliability {
    /// `None` below `score::RELIABILITY_MIN_WATCHED_S` watched.
    pub score: Option<f64>,
    pub watched_s: f64,
    /// The watched time the window aims for, `score::RELIABILITY_WINDOW_S`:
    /// what "watched 14 of 24 h" is out of.
    pub window_s: f64,
    /// The window's own figures, for a caller that shows them.
    pub stats: OutageStats,
}

/// How far back Reliability may look for a network's watched day: the
/// agent keeps seven days of minute rows (`history_days`), and the sink
/// reads the same span.
pub const RELIABILITY_LOOKBACK_S: f64 = 7.0 * 86_400.0;

/// The span Reliability is charged over on one network, and that
/// network's minutes in it.
#[derive(Clone, Debug, PartialEq)]
pub struct ReliabilityWindow {
    /// Seconds back from `now`, between `score::RELIABILITY_WINDOW_S` and
    /// [`RELIABILITY_LOOKBACK_S`].
    pub seconds: f64,
    /// This network's watched minute rows in the span, ascending: the
    /// input `unwatched_of` expects, so every minute spent elsewhere is a
    /// gap and nothing in it is charged here.
    pub minute_ts: Vec<i64>,
}

/// Reliability's window on the network `here`
/// (`design/reliability-per-network.md`): walk back through that network's
/// watched minutes until a day of them is gathered, never further than the
/// look-back. A laptop home again in the evening has yesterday's home hours
/// at once, and a night asleep no longer thins the day. With less than a day
/// of this network in the look-back, the window is the whole look-back.
///
/// `rows` are `(ts, network)` of the watched minute rows in
/// `[now - RELIABILITY_LOOKBACK_S - 60, now]`, ascending; `here` is the
/// network being scored, compared as stored (a minute with no network
/// matches only `None`).
pub fn reliability_window(
    rows: &[(i64, Option<String>)],
    here: Option<&str>,
    now: f64,
) -> ReliabilityWindow {
    let day = crate::score::RELIABILITY_WINDOW_S;
    let mine: Vec<i64> = rows
        .iter()
        .filter(|(ts, network)| *ts as f64 <= now && network.as_deref() == here)
        .map(|(ts, _)| *ts)
        .collect();
    let need = (day / 60.0).round() as usize;
    let seconds = if mine.len() >= need {
        let oldest = mine[mine.len() - need] as f64;
        (now - oldest).clamp(day, RELIABILITY_LOOKBACK_S)
    } else {
        RELIABILITY_LOOKBACK_S
    };
    let lo = (now - seconds) as i64 - 60;
    ReliabilityWindow {
        seconds,
        minute_ts: mine.into_iter().filter(|&ts| ts >= lo).collect(),
    }
}

/// Port of `Store.unwatched` over minute-row timestamps: the stretches of
/// `[now - seconds, now]` nobody was watching, as `(start, end)`.
///
/// The agent writes a minute row every minute it runs, through an outage as
/// well, so the minute table already records when it was looking. A row
/// proves only the minute it names, so a stretch is under-reported by up to
/// a minute at each end rather than over, and `now` counts as watched: the
/// caller is the running agent. `minute_ts` must be ascending and hold the
/// rows in `[int(now - seconds) - 60, int(now)]`, as the query selects.
pub fn unwatched_of(minute_ts: &[i64], seconds: f64, now: f64) -> Vec<(f64, f64)> {
    let start = now - seconds;
    let mut gaps = Vec::new();
    let mut edge = start;
    for ts in minute_ts
        .iter()
        .map(|&t| t as f64)
        .chain(std::iter::once(now))
    {
        if ts - edge > UNWATCHED_GAP_S {
            gaps.push((edge, f64::min(ts, now)));
        }
        edge = f64::max(edge, ts + 60.0);
    }
    gaps
}

/// Port of `Store.outage_stats(unwatched=)` over `(ts, ended_ts, kind)`
/// rows: every outage or disruption clipped to the window, minus its overlap
/// with each unwatched stretch; one with nothing left is neither counted nor
/// charged; the fractions are shares of the watched part of the window.
pub fn outage_stats_of(
    events: impl IntoIterator<Item = (i64, Option<i64>, String)>,
    seconds: f64,
    now: f64,
    unwatched: &[(f64, f64)],
) -> OutageStats {
    let start = now - seconds;
    let mut down = 0.0;
    let mut disrupted = 0.0;
    let mut disruptions = 0;
    let mut outages = 0;
    for (ts, ended, kind) in events {
        if kind != "outage" && kind != "disruption" {
            continue;
        }
        if ended.is_some_and(|e| e < start as i64) {
            continue;
        }
        let begin = f64::max(ts as f64, start);
        let end = f64::min(ended.map(|e| e as f64).unwrap_or(now), now);
        let length = (end - begin)
            - unwatched
                .iter()
                .map(|&(a, b)| f64::max(0.0, f64::min(end, b) - f64::max(begin, a)))
                .sum::<f64>();
        if length <= 0.0 {
            continue;
        }
        if kind == "outage" {
            outages += 1;
            down += length;
        } else {
            disruptions += 1;
            disrupted += length;
        }
    }
    let span = seconds - unwatched.iter().map(|&(a, b)| b - a).sum::<f64>();
    OutageStats {
        outage_fraction: if span > 0.0 { down / span } else { 0.0 },
        disruptions,
        disruption_fraction: if span > 0.0 { disrupted / span } else { 0.0 },
        outages,
    }
}

/// The database's path with its folder resolved on Unix, where SQLite's
/// no-follow refuses a link anywhere in the path and a Mac's temporary or
/// home folder can be behind one (see [`Store::open_existing`]). The file
/// itself is left as named, so a link there is still refused. A folder
/// that cannot be resolved is left as given, for SQLite to refuse in its
/// own words.
fn folder_resolved(path: &Path) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        match (path.parent(), path.file_name()) {
            (Some(dir), Some(name)) if !dir.as_os_str().is_empty() => std::fs::canonicalize(dir)
                .map(|d| d.join(name))
                .unwrap_or_else(|_| path.to_path_buf()),
            _ => path.to_path_buf(),
        }
    }
    #[cfg(not(unix))]
    {
        path.to_path_buf()
    }
}

/// `path` as an SQLite URI that opens it with `immutable=1`. Every byte but
/// the unreserved ones and the separators is percent-encoded, so a folder
/// named `a #1` or `100%` stays that folder, and a Windows drive path is
/// written `/C:/…`, the form SQLite's URI rules give for one. A UNC path
/// has an authority SQLite refuses, so such a history fails to open rather
/// than opening something else.
fn immutable_uri(path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(unix)]
    let bytes: Vec<u8> = {
        use std::os::unix::ffi::OsStrExt;
        absolute.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let bytes: Vec<u8> = {
        let forward = absolute.to_string_lossy().replace('\\', "/");
        let drive = forward.strip_prefix("//?/").unwrap_or(&forward);
        if drive.starts_with('/') {
            drive.as_bytes().to_vec()
        } else {
            format!("/{drive}").into_bytes()
        }
    };
    // Built a piece at a time: the scheme on its own is no address.
    let mut uri = String::from("file://");
    for b in bytes {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            uri.push(char::from(b));
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri.push_str("?immutable=1");
    uri
}

pub struct Store {
    db: Connection,
    /// The events table has its `cause` column (v5), once seen: a reader
    /// that does not migrate can be handed an older history, and one the
    /// agent migrates later gains it.
    has_cause: std::cell::Cell<bool>,
    /// The hours table is there (v6), once seen.
    has_hours: std::cell::Cell<bool>,
    /// [`META_HOURS_THROUGH`] as last read or written: the minute loop asks
    /// every minute whether an hour has ended, and reads nothing for it.
    hours_through: std::cell::Cell<Option<i64>>,
    /// The events table has its `ap` column (v7), once seen, as for `cause`.
    has_ap: std::cell::Cell<bool>,
    /// The minute table has its `idx` column (v8), once seen.
    has_idx: std::cell::Cell<bool>,
    /// SQLite row changes made through [`Store::meta_set_quiet`], subtracted
    /// from `total_changes` so the `last_alive` heartbeat does not advance
    /// [`Store::generation`] and invalidate unrelated read caches (2026-12-05).
    quiet_changes: std::cell::Cell<u64>,
}

impl Store {
    fn wrap(db: Connection) -> Self {
        Store {
            db,
            has_cause: std::cell::Cell::new(false),
            has_hours: std::cell::Cell::new(false),
            hours_through: std::cell::Cell::new(None),
            has_ap: std::cell::Cell::new(false),
            has_idx: std::cell::Cell::new(false),
            quiet_changes: std::cell::Cell::new(0),
        }
    }

    pub fn open(path: &Path) -> Result<Store, StoreError> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        db.execute_batch(SCHEMA)?;
        let store = Store::wrap(db);
        store.migrate()?;
        Ok(store)
    }

    /// Open the agent's database only if it is there, and never through a
    /// symbolic link: for a reader beside the running agent (a report
    /// file's collector, `reportfile::gather`), which must not create a
    /// database in a directory that has none, nor be pointed at another
    /// file. Nothing is written: no schema, no migration, no journal mode,
    /// which the agent that owns the file has already set.
    ///
    /// On Unix, SQLite's no-follow refuses a link anywhere in the path, not
    /// only the file, and a Mac's temporary folder is behind one (`/var` is
    /// `/private/var`), as a home folder can be: the release's macOS job
    /// could not open a history it had just written (2026-09-29). So the
    /// folder is resolved first, and the file itself is still refused if it
    /// is a link. A folder that cannot be resolved is left as given, for
    /// SQLite to refuse in its own words.
    pub fn open_existing(path: &Path) -> Result<Store, StoreError> {
        use rusqlite::OpenFlags;
        let db = Connection::open_with_flags(
            folder_resolved(path),
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        Ok(Store::wrap(db))
    }

    /// Open the agent's database for reading only, for a reader that must
    /// change nothing in the state directory (`hopsense-agent mcp`): no file
    /// is created, the database and its write-ahead log are never written,
    /// and the agent's lock is never taken. A missing database is an error,
    /// never a new one. A symbolic link is refused and a linked folder on
    /// the way resolved first, as in [`Store::open_existing`].
    ///
    /// A read-only connection to a WAL database creates the `-wal` and
    /// `-shm` files beside it when they are not there, and cannot take them
    /// away again when it closes, because it may not checkpoint (seen with
    /// SQLite 3.53, 2026-10-05). So which open is used depends on what is
    /// there:
    ///
    /// * Both files present: an agent is running, or stopped without
    ///   closing. `SQLITE_OPEN_READ_ONLY` reads the log beside the
    ///   database, so the newest minutes are seen. Like every WAL reader it
    ///   takes a read mark in `-shm`, the shared index of the log, which
    ///   holds no data; after a crash it rebuilds that index there. The log
    ///   is read, never checkpointed.
    /// * Either missing: the agent closed the database, which folded the
    ///   log into it and removed both. `immutable=1` reads the file alone,
    ///   without locks and without creating either. A `-wal` with no `-shm`
    ///   beside it is not read, so the answer may miss the newest minutes:
    ///   stale, never wrong.
    ///
    /// One race is left, and it is benign: an agent that exits between the
    /// look and the open leaves the read-only open to create an empty
    /// `-wal` and a `-shm`, which the agent's next start uses and removes.
    pub fn open_read_only(path: &Path) -> Result<Store, StoreError> {
        use rusqlite::OpenFlags;
        let resolved = folder_resolved(path);
        let beside = |suffix: &str| {
            let mut name = resolved.as_os_str().to_owned();
            name.push(suffix);
            std::fs::symlink_metadata(std::path::PathBuf::from(name)).is_ok()
        };
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = if beside("-wal") && beside("-shm") {
            log::debug!("history: read-only beside its log, {}", resolved.display());
            Connection::open_with_flags(&resolved, flags)?
        } else {
            log::debug!("history: read-only and immutable, {}", resolved.display());
            Connection::open_with_flags(
                immutable_uri(&resolved),
                flags | OpenFlags::SQLITE_OPEN_URI,
            )?
        };
        // Already refused by the open; said again so that no statement this
        // connection is ever handed can write, whichever open was used.
        db.execute_batch("PRAGMA query_only = ON")?;
        Ok(Store::wrap(db))
    }

    pub fn open_in_memory() -> Result<Store, StoreError> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        let store = Store::wrap(db);
        store.migrate()?;
        Ok(store)
    }

    /// Additive migrations keyed on `PRAGMA user_version`.
    ///
    /// The agent's other commands (`doctor`, `enrol`, `leave`) open the
    /// history with [`Store::open`] beside the running agent, as the panel
    /// did until 2026-10-12, so two processes can arrive here at once: the
    /// version is read again under the write lock, and a column already
    /// there is not added twice.
    fn migrate(&self) -> Result<(), StoreError> {
        let version: i64 = self.db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < SCHEMA_VERSION {
            // Future ALTER TABLE ADD COLUMN steps go here, one per version.
            let tx = rusqlite::Transaction::new_unchecked(
                &self.db,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version < 2 {
                // v2: networks numbered in the order the history kept
                // first saw them, the order the assistants' tools used.
                for n in self.kept_networks()? {
                    self.number_network(&n.fingerprint)?;
                }
            }
            if version < 3 {
                // v3: whether each minute is watched time, beside the row,
                // and an index that holds everything Reliability reads, so
                // a week of minutes is read without touching one row's
                // JSON. The rows already there are filled below.
                if !self.has_watched_column()? {
                    tx.execute_batch("ALTER TABLE minute ADD COLUMN watched INTEGER")?;
                }
                tx.execute_batch(
                    "CREATE INDEX IF NOT EXISTS minute_watched ON minute(watched, ts, network)",
                )?;
            }
            if version < 4 {
                // v4: measurement modules' results, a table of their own.
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS module_results (
                       id INTEGER PRIMARY KEY, ts INTEGER NOT NULL,
                       kind TEXT NOT NULL, row TEXT NOT NULL
                     );
                     CREATE INDEX IF NOT EXISTS module_results_kind_ts
                       ON module_results(kind, ts);",
                )?;
            }
            if version < 5 && !self.cause_column()? {
                // v5: who ended a Wi-Fi association, and why, as JSON.
                tx.execute_batch("ALTER TABLE events ADD COLUMN cause TEXT")?;
            }
            if version < 6 {
                // v6: an hour's row, folded from its minutes once the hour
                // is over, kept for a year after the minutes are gone.
                // `network` is the fingerprint most of its minutes were on,
                // so the network keeps its number while an hour names it.
                tx.execute_batch(HOURS_TABLE)?;
            }
            if version < 7 && !self.ap_column()? {
                // v7: the person's names for the access points a Wi-Fi
                // event was about, as JSON; never an address.
                tx.execute_batch("ALTER TABLE events ADD COLUMN ap TEXT")?;
            }
            if version < 8 && !self.idx_column()? {
                // v8: the index the agent scored each minute at as it
                // closed; `NULL` for a minute it withheld one for, and for
                // every minute an older agent wrote.
                tx.execute_batch("ALTER TABLE minute ADD COLUMN idx INTEGER")?;
            }
            if version < SCHEMA_VERSION {
                tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
            }
            tx.commit()?;
        }
        self.fill_watched()
    }

    /// Whether this history's events table has the `cause` column (v5),
    /// asked of the file until it says yes.
    fn cause_column(&self) -> Result<bool, StoreError> {
        if self.has_cause.get() {
            return Ok(true);
        }
        let has: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('events') WHERE name = 'cause')",
            [],
            |r| r.get(0),
        )?;
        self.has_cause.set(has);
        Ok(has)
    }

    /// The `cause` column to read, or nothing in its place.
    fn cause_col(&self) -> Result<&'static str, StoreError> {
        Ok(if self.cause_column()? {
            "cause"
        } else {
            "NULL"
        })
    }

    /// Whether the events table has its `ap` column (v7), as
    /// [`Store::cause_column`] asks for `cause`.
    fn ap_column(&self) -> Result<bool, StoreError> {
        if self.has_ap.get() {
            return Ok(true);
        }
        let has: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('events') WHERE name = 'ap')",
            [],
            |r| r.get(0),
        )?;
        self.has_ap.set(has);
        Ok(has)
    }

    /// Whether the minute table has its `idx` column (v8), as
    /// [`Store::cause_column`] asks for `cause`.
    fn idx_column(&self) -> Result<bool, StoreError> {
        if self.has_idx.get() {
            return Ok(true);
        }
        let has: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('minute') WHERE name = 'idx')",
            [],
            |r| r.get(0),
        )?;
        self.has_idx.set(has);
        Ok(has)
    }

    /// The `cause` and `ap` columns to read, each nothing in its place on
    /// an older history.
    fn event_extra_cols(&self) -> Result<String, StoreError> {
        let ap = if self.ap_column()? { "ap" } else { "NULL" };
        Ok(format!("{}, {ap}", self.cause_col()?))
    }

    /// Whether this history's minute table has the `watched` column (v3).
    /// A reader that does not migrate ([`Store::open_read_only`],
    /// [`Store::open_existing`]) can be handed an older one.
    fn has_watched_column(&self) -> Result<bool, StoreError> {
        Ok(self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('minute') WHERE name = 'watched')",
            [],
            |r| r.get(0),
        )?)
    }

    /// Fill `watched` on every minute row that has none, from the row's
    /// JSON by the rule the store always read it with: once for the rows
    /// a v2 history held, and again for any an older agent wrote after the
    /// upgrade (a newer command can upgrade the file under an agent not yet
    /// restarted on the update). Looked for first, so an open with nothing
    /// to fill takes no write lock.
    fn fill_watched(&self) -> Result<(), StoreError> {
        let missing: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM minute WHERE watched IS NULL)",
            [],
            |r| r.get(0),
        )?;
        if missing {
            self.db.execute(
                &format!("UPDATE minute SET watched = ({WATCHED_SQL}) WHERE watched IS NULL"),
                [],
            )?;
        }
        Ok(())
    }

    /// Number a network the first time something is stored on it. A
    /// network's number never changes and is never given to another; an
    /// `INSERT OR IGNORE` would spend one on every row of a numbered
    /// network.
    fn number_network(&self, fingerprint: &str) -> Result<(), StoreError> {
        if fingerprint.is_empty() {
            return Ok(());
        }
        self.db.execute(
            "INSERT INTO network_number (fingerprint)
             SELECT ?1 WHERE NOT EXISTS
               (SELECT 1 FROM network_number WHERE fingerprint = ?1)",
            [fingerprint],
        )?;
        Ok(())
    }

    // ---------------------------------------------------------------- meta

    pub fn meta_get(&self, key: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .db
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn meta_set(&self, key: &str, value: &str) -> Result<(), StoreError> {
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Write a `meta` row without advancing [`Store::generation`]. Reserved
    /// for the `last_alive` heartbeat, which only start-up reads and nothing
    /// cached behind `generation()` depends on (2026-12-05).
    pub fn meta_set_quiet(&self, key: &str, value: &str) -> Result<(), StoreError> {
        let before = self.db.total_changes();
        let res = self.meta_set(key, value);
        let delta = self.db.total_changes().saturating_sub(before);
        self.quiet_changes
            .set(self.quiet_changes.get().saturating_add(delta));
        res
    }

    /// Forget a key: what an enrolment wrote goes back to never having
    /// been written when the device leaves.
    pub fn meta_delete(&self, key: &str) -> Result<(), StoreError> {
        self.db.execute("DELETE FROM meta WHERE key = ?1", [key])?;
        Ok(())
    }

    // -------------------------------------------------------------- minutes

    /// Store the row and queue its JSON line for upload.
    pub fn put_minute(&self, row: &MinuteRow) -> Result<(), StoreError> {
        self.write_minute(row, true, None)
    }

    /// Store the row in local history without pushing it to the upload queue.
    /// Used while the agent is not enrolled: S06 drops pre-enrolment queued
    /// records at enrolment anyway, so queueing 1,440 JSON rows a day only
    /// doubles write traffic and database size (2026-12-05).
    pub fn put_minute_local(&self, row: &MinuteRow) -> Result<(), StoreError> {
        self.write_minute(row, false, None)
    }

    /// Store the row with the index the agent scored it at as it closed
    /// (v8, `Daemon::flush_minute`), queued for upload when `queue`. The
    /// index is kept beside the row, never in its JSON: the upload stays
    /// what it was, and the sink scores the minute itself.
    pub fn put_scored_minute(
        &self,
        row: &MinuteRow,
        index: Option<i64>,
        queue: bool,
    ) -> Result<(), StoreError> {
        self.write_minute(row, queue, index)
    }

    fn write_minute(
        &self,
        row: &MinuteRow,
        queue: bool,
        index: Option<i64>,
    ) -> Result<(), StoreError> {
        let json = serde_json::to_string(row)?;
        // One statement either way, so a minute is one write; a history
        // opened without migrating has no column for the index.
        let with_idx = self.idx_column()?;
        let sql = if with_idx {
            "INSERT OR REPLACE INTO minute (ts, row, lag, local_p50, edge_p50, internet_p50, network, watched, idx)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"
        } else {
            "INSERT OR REPLACE INTO minute (ts, row, lag, local_p50, edge_p50, internet_p50, network, watched)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
        };
        let (lag, edge, watched) = (
            row.lag(),
            row.edge.as_ref().and_then(|e| e.p50),
            minute_watched(row),
        );
        let network = row.network.as_ref().map(|n| n.fingerprint.clone());
        let mut values: Vec<&dyn rusqlite::ToSql> = vec![
            &row.ts,
            &json,
            &lag,
            &row.local.p50,
            &edge,
            &row.internet.p50,
            &network,
            &watched,
        ];
        if with_idx {
            values.push(&index);
        }
        self.db.execute(sql, values.as_slice())?;
        if let Some(n) = &row.network {
            self.number_network(&n.fingerprint)?;
        }
        if queue {
            self.queue_push(row.ts, &json)?;
        }
        Ok(())
    }

    pub fn last_minute(&self) -> Result<Option<MinuteRow>, StoreError> {
        let json: Option<String> = self
            .db
            .query_row("SELECT row FROM minute ORDER BY ts DESC LIMIT 1", [], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(match json {
            Some(j) => Some(serde_json::from_str(&j)?),
            None => None,
        })
    }

    /// The newest stored minute's timestamp, without decoding its JSON row.
    pub fn last_minute_ts(&self) -> Result<Option<i64>, StoreError> {
        Ok(self
            .db
            .query_row("SELECT MAX(ts) FROM minute", [], |r| r.get(0))?)
    }

    pub fn minutes_since(&self, since_ts: i64) -> Result<Vec<MinuteRow>, StoreError> {
        let mut stmt = self
            .db
            .prepare("SELECT row FROM minute WHERE ts >= ?1 ORDER BY ts")?;
        let rows = stmt.query_map([since_ts], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    /// Each minute's round trip since `since_ts`, oldest first: the
    /// internet leg's median, from the column `put_minute` writes beside
    /// the row, for a reader that wants nothing else, so no row's JSON is
    /// read. The tray's hour reads it every 2 s; its 60 rows took 0.7 ms
    /// parsed whole and take 0.01 ms from a column (this laptop's history,
    /// 2026-10-12, when the hour drew the Lag column).
    pub fn round_trips_since(&self, since_ts: i64) -> Result<Vec<(i64, Option<f64>)>, StoreError> {
        let mut stmt = self
            .db
            .prepare_cached("SELECT ts, internet_p50 FROM minute WHERE ts >= ?1 ORDER BY ts")?;
        let rows = stmt.query_map([since_ts], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The minute rows whose `ts` is in `[from, to)`, oldest first: a
    /// report file's window (`spec/report-v1.md`), which ends at the export
    /// minute's start and must not take the minute being written.
    /// The minute rows in `[from, to)`, oldest first, each with the index
    /// the agent scored it at as it closed (v8): `None` where it withheld
    /// one, and for every minute of an older agent or history.
    pub fn scored_minutes_between(
        &self,
        from: i64,
        to: i64,
    ) -> Result<Vec<(MinuteRow, Option<i64>)>, StoreError> {
        let idx = if self.idx_column()? { "idx" } else { "NULL" };
        let mut stmt = self.db.prepare(&format!(
            "SELECT row, {idx} FROM minute WHERE ts >= ?1 AND ts < ?2 ORDER BY ts"
        ))?;
        let rows = stmt.query_map(params![from, to], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (json, index) = r?;
            out.push((serde_json::from_str(&json)?, index));
        }
        Ok(out)
    }

    pub fn minutes_between(&self, from: i64, to: i64) -> Result<Vec<MinuteRow>, StoreError> {
        let mut stmt = self
            .db
            .prepare("SELECT row FROM minute WHERE ts >= ?1 AND ts < ?2 ORDER BY ts")?;
        let rows = stmt.query_map(params![from, to], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    /// The minute rows in `[from, to)` that carry the public address the
    /// internet saw, oldest first: where a report file names a network
    /// from when none of its minutes in the window did. The path is taken
    /// a key at a time, so the egress test does not read it as a host.
    pub fn public_minutes_between(&self, from: i64, to: i64) -> Result<Vec<MinuteRow>, StoreError> {
        let mut stmt = self.db.prepare(
            "SELECT row FROM minute WHERE ts >= ?1 AND ts < ?2
             AND json_extract(json_extract(row, '$.network'), '$.public') IS NOT NULL
             ORDER BY ts",
        )?;
        let rows = stmt.query_map(params![from, to], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    /// The network of each minute in `[from, to)` that names one, oldest
    /// first: its start, fingerprint and kind, read without parsing the
    /// rows, for placing events, which store no network, on the minutes
    /// around them.
    pub fn minute_networks_between(
        &self,
        from: i64,
        to: i64,
    ) -> Result<Vec<MinuteNetwork>, StoreError> {
        let mut stmt = self.db.prepare(
            "SELECT ts, network, row -> '$.network' ->> '$.kind' FROM minute
             WHERE ts >= ?1 AND ts < ?2 AND network IS NOT NULL AND network != ''
             ORDER BY ts",
        )?;
        let rows = stmt.query_map(params![from, to], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (ts, fingerprint, kind) = row?;
            // A row whose kind cannot be read is not placed on a network:
            // fewer events named, never one named wrong.
            let kind = kind.and_then(|k| serde_json::from_value(serde_json::Value::String(k)).ok());
            if let Some(kind) = kind {
                out.push(MinuteNetwork {
                    ts,
                    fingerprint,
                    kind,
                });
            }
        }
        Ok(out)
    }

    // --------------------------------------------------------------- events

    pub fn open_event(
        &self,
        ts: i64,
        kind: &str,
        severity: &str,
        leg: &str,
        detail: &str,
    ) -> Result<i64, StoreError> {
        self.db.execute(
            "INSERT INTO events (ts, kind, severity, leg, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![ts, kind, severity, leg, detail],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    /// Close the event and queue its record for upload.
    pub fn close_event(&self, event_id: i64, ended_ts: i64) -> Result<(), StoreError> {
        self.db.execute(
            "UPDATE events SET ended_ts = ?1 WHERE id = ?2",
            params![ended_ts, event_id],
        )?;
        if let Some(ev) = self.event(event_id)? {
            let rec = EventRecord::new(
                &ev.kind,
                &ev.leg,
                ev.ts,
                ev.ended_ts,
                &ev.severity,
                &ev.detail,
            );
            self.queue_push(ev.ts, &serde_json::to_string(&rec)?)?;
        }
        Ok(())
    }

    /// Close an event and replace its detail, the way the reference's
    /// `close_event(detail=…)` does for an event whose text is only known
    /// when it ends (a disconnection's duration, a rate drop's floor).
    pub fn close_event_with_detail(
        &self,
        event_id: i64,
        ended_ts: i64,
        detail: &str,
    ) -> Result<(), StoreError> {
        self.db.execute(
            "UPDATE events SET ended_ts = ?1, detail = ?2 WHERE id = ?3",
            params![ended_ts, detail, event_id],
        )?;
        if let Some(ev) = self.event(event_id)? {
            let rec = EventRecord::new(
                &ev.kind,
                &ev.leg,
                ev.ts,
                ev.ended_ts,
                &ev.severity,
                &ev.detail,
            );
            self.queue_push(ev.ts, &serde_json::to_string(&rec)?)?;
        }
        Ok(())
    }

    /// Store one closed `away` interval: a stretch this agent was not
    /// measuring.
    ///
    /// Written closed, because an away is only ever *stored* once the agent
    /// is back and can say how long it was gone. The open half of the pair
    /// is the dying gasp, which never touches this database — it has a
    /// second and a half and it spends it on the wire.
    ///
    /// It takes no `reason`: that rides on the wire record only
    /// ([`Store::queue_away`]), so the local `events` table needs no new
    /// column and no migration. The local page reads the sentence in
    /// `detail`, which says the same thing in words.
    pub fn put_away(&self, ts: i64, ended_ts: i64, detail: &str) -> Result<i64, StoreError> {
        let leg = ""; // an away is about the machine, not about a leg
        self.db.execute(
            "INSERT INTO events (ts, ended_ts, kind, severity, leg, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![ts, ended_ts, crate::away::AWAY_KIND, "ok", leg, detail],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    /// Queue the wire record for one closed `away`.
    ///
    /// Separate from storing it, because the two can disagree: an absence
    /// older than the sink's replay horizon still belongs in the local
    /// history and does not belong in the queue, where it would buy a
    /// rejection instead of an answer.
    pub fn queue_away(
        &self,
        ts: i64,
        ended_ts: i64,
        reason: &str,
        detail: &str,
    ) -> Result<(), StoreError> {
        let rec = EventRecord::away(ts, Some(ended_ts), reason, detail);
        self.queue_push(ts, &serde_json::to_string(&rec)?)
    }

    /// Port of `Store.close_orphans`: close what a previous run left open, at
    /// the shortest span the store accepts — undercharging is the safe
    /// direction. Returns how many.
    ///
    /// `ts + 1` is not a measurement and this sweep does not offer it as
    /// one. A row is here because the process stopped while the row was
    /// open, so the onset is the only part of it anybody watched: the end
    /// is unknown, and the sweep says so in the detail
    /// ([`crate::leg::ENDED_UNKNOWN`]) rather than leaving a plausible
    /// duration behind. A one-second outage in a history table is worse
    /// than a visibly stuck one, because it looks fine for ever.
    ///
    /// The reason it can stay a *short* invented span rather than needing a
    /// state of its own on the wire: an orphan never reaches the wire. The
    /// only two paths from the `events` table to the queue are
    /// [`Store::close_event`] and [`Store::close_event_with_detail`], both
    /// of which take an end the agent observed, and this sweep is neither.
    /// So the fiction is bounded by this database and the shortest span is
    /// the one that charges a subscriber's provider for the least time we
    /// did not watch.
    pub fn close_orphans(&self) -> Result<usize, StoreError> {
        let n = self.db.execute(
            "UPDATE events SET ended_ts = ts + 1, detail = COALESCE(detail, '') || ?1
             WHERE ended_ts IS NULL",
            params![crate::leg::ENDED_UNKNOWN],
        )?;
        Ok(n)
    }

    /// Interval events of `kinds` a previous run left open (`vpn`, `tether`)
    /// end where that run was last alive, marked as not seen to end. Without
    /// a last-alive mark, or one before the interval began, they are left to
    /// [`Store::close_orphans`].
    pub fn close_orphan_intervals(
        &self,
        kinds: &[&str],
        last_alive: Option<i64>,
    ) -> Result<usize, StoreError> {
        let Some(at) = last_alive else {
            return Ok(0);
        };
        let mut n = 0;
        for kind in kinds {
            n += self.db.execute(
                "UPDATE events SET ended_ts = ?1, detail = COALESCE(detail, '') || ?2
                 WHERE ended_ts IS NULL AND kind = ?3 AND ts < ?1",
                params![at, crate::leg::ENDED_UNKNOWN, kind],
            )?;
        }
        Ok(n)
    }

    pub fn event(&self, id: i64) -> Result<Option<Event>, StoreError> {
        let sql = format!(
            "SELECT id, ts, ended_ts, kind, severity, leg, detail, {} FROM events WHERE id = ?1",
            self.event_extra_cols()?
        );
        Ok(self.db.query_row(&sql, [id], Self::row_event).optional()?)
    }

    fn row_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<Event> {
        Ok(Event {
            id: r.get(0)?,
            ts: r.get(1)?,
            ended_ts: r.get(2)?,
            kind: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            severity: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            leg: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
            detail: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
            // A cause that does not read is none: fewer explained, never
            // one explained wrong.
            cause: r
                .get::<_, Option<String>>(7)?
                .and_then(|c| serde_json::from_str(&c).ok()),
            // Names that do not read are none: the sentence stands alone.
            ap: r
                .get::<_, Option<String>>(8)?
                .and_then(|c| serde_json::from_str(&c).ok()),
        })
    }

    /// An instant event the `kicks` module explained: written closed, with
    /// `detail` and its cause in the history, and queued with `wire_detail`
    /// and the cause only when `upload_cause` (the upload gate,
    /// `modules::decide`), else with `wire_detail` alone.
    #[allow(clippy::too_many_arguments)]
    pub fn put_caused_instant(
        &self,
        ts: i64,
        kind: &str,
        severity: &str,
        leg: &str,
        detail: &str,
        wire_detail: &str,
        cause: &Cause,
        upload_cause: bool,
    ) -> Result<i64, StoreError> {
        self.db.execute(
            "INSERT INTO events (ts, ended_ts, kind, severity, leg, detail, cause)
             VALUES (?1, ?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                ts,
                kind,
                severity,
                leg,
                detail,
                serde_json::to_string(cause)?
            ],
        )?;
        let id = self.db.last_insert_rowid();
        let mut rec = EventRecord::new(kind, leg, ts, Some(ts), severity, wire_detail);
        rec.cause = upload_cause.then(|| cause.clone());
        self.queue_push(ts, &serde_json::to_string(&rec)?)?;
        Ok(id)
    }

    /// Keep the person's names for the access points an event was about
    /// beside it (v7). Local only: the event's queued record, made when it
    /// was written or closed, is not touched, and nothing is queued here.
    pub fn set_event_ap(
        &self,
        event_id: i64,
        ap: &crate::wifinames::ApPair,
    ) -> Result<(), StoreError> {
        if !self.ap_column()? {
            return Ok(());
        }
        self.db.execute(
            "UPDATE events SET ap = ?1 WHERE id = ?2",
            params![serde_json::to_string(ap)?, event_id],
        )?;
        Ok(())
    }

    /// [`Store::close_event_with_detail`] for an event the `kicks` module
    /// explained, the cause kept and sent as [`Store::put_caused_instant`]
    /// does.
    pub fn close_event_caused(
        &self,
        event_id: i64,
        ended_ts: i64,
        detail: &str,
        wire_detail: &str,
        cause: &Cause,
        upload_cause: bool,
    ) -> Result<(), StoreError> {
        self.db.execute(
            "UPDATE events SET ended_ts = ?1, detail = ?2, cause = ?3 WHERE id = ?4",
            params![ended_ts, detail, serde_json::to_string(cause)?, event_id],
        )?;
        if let Some(ev) = self.event(event_id)? {
            let mut rec = EventRecord::new(
                &ev.kind,
                &ev.leg,
                ev.ts,
                ev.ended_ts,
                &ev.severity,
                wire_detail,
            );
            rec.cause = upload_cause.then(|| cause.clone());
            self.queue_push(ev.ts, &serde_json::to_string(&rec)?)?;
        }
        Ok(())
    }

    /// Port of `Store.events`: events overlapping the window, newest first.
    pub fn events(&self, seconds: f64, limit: usize, now: f64) -> Result<Vec<Event>, StoreError> {
        let start = (now - seconds) as i64;
        let mut stmt = self.db.prepare(&format!(
            "SELECT id, ts, ended_ts, kind, severity, leg, detail, {} FROM events
             WHERE ts >= ?1 OR ended_ts IS NULL OR ended_ts >= ?1
             ORDER BY ts DESC LIMIT ?2",
            self.event_extra_cols()?
        ))?;
        let rows = stmt.query_map(params![start, limit as i64], Self::row_event)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// The events that overlap `[from, to)`, oldest first, at most `limit`
    /// of them (the newest kept): a report file's window. An event still
    /// open overlaps it from its start on, as in [`Store::events`], and an
    /// event that began before `from` is in it while it lasted into it.
    pub fn events_between(
        &self,
        from: i64,
        to: i64,
        limit: usize,
    ) -> Result<Vec<Event>, StoreError> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT id, ts, ended_ts, kind, severity, leg, detail, cause, ap FROM (
               SELECT id, ts, ended_ts, kind, severity, leg, detail, {} AS cause, {} AS ap
               FROM events
               WHERE ts < ?2 AND (ended_ts IS NULL OR ended_ts >= ?1)
               ORDER BY ts DESC, id DESC LIMIT ?3
             ) ORDER BY ts, id",
            self.cause_col()?,
            if self.ap_column()? { "ap" } else { "NULL" }
        ))?;
        let rows = stmt.query_map(params![from, to, limit as i64], Self::row_event)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Port of `Store.unwatched`: see [`unwatched_of`].
    ///
    /// A minute whose router probe the machine refused is not a watched
    /// one, and nor is a minute measured under a sign-in page: no outage
    /// could be judged in either (`design/blocked-and-no-network.md` §3,
    /// `design/sign-in-pages.md`). The sink's `MinuteTimestamps`
    /// has always left them out; this reader did not, so after a day with
    /// Local Network access refused the panel charged a later outage
    /// against 24 watched hours where the dashboard charged it against two
    /// (2026-09-23). Same rule, both sides.
    ///
    /// Only the tests call it, to hold that rule to the query; Reliability
    /// reads the same rows itself ([`Store::reliability`]).
    #[cfg(test)]
    pub fn unwatched(&self, seconds: f64, now: f64) -> Result<Vec<(f64, f64)>, StoreError> {
        let start = now - seconds;
        let ts: Vec<i64> = self
            .watched_rows((start as i64) - 60, now as i64)?
            .into_iter()
            .map(|(ts, _)| ts)
            .collect();
        Ok(unwatched_of(&ts, seconds, now))
    }

    /// Port of `Store.outage_stats(unwatched=)`: see [`outage_stats_of`].
    pub fn outage_stats(
        &self,
        seconds: f64,
        now: f64,
        unwatched: &[(f64, f64)],
    ) -> Result<OutageStats, StoreError> {
        let start = now - seconds;
        let mut stmt = self.db.prepare(
            "SELECT ts, ended_ts, kind FROM events
             WHERE kind IN ('outage', 'disruption') AND (ended_ts IS NULL OR ended_ts >= ?1)",
        )?;
        let rows = stmt.query_map([start as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let events = rows.collect::<Result<Vec<_>, _>>()?;
        Ok(outage_stats_of(events, seconds, now, unwatched))
    }

    /// `(ts, network)` of the watched minute rows in `[from, to]`,
    /// ascending: `unwatched`'s rows, with the network each was on.
    ///
    /// Read from the `watched` column through the `minute_watched` index,
    /// which holds all three, so no row's JSON is read: Reliability asks
    /// for a week of minutes every two seconds, and reading them parsed
    /// 9,800 rows of 2.3 KB each, 91 ms a call on a laptop (2026-10-08). A
    /// row with no value yet (an older agent wrote it after the upgrade)
    /// is judged from its JSON as before, and so is a whole history from
    /// before v3, which a reader that does not migrate can be handed.
    fn watched_rows(&self, from: i64, to: i64) -> Result<Vec<(i64, Option<String>)>, StoreError> {
        let sql = if self.has_watched_column()? {
            format!(
                "SELECT ts, network FROM minute
                 WHERE watched = 1 AND ts >= ?1 AND ts <= ?2
                 UNION ALL
                 SELECT ts, network FROM minute
                 WHERE watched IS NULL AND ts >= ?1 AND ts <= ?2 AND {WATCHED_SQL}
                 ORDER BY ts"
            )
        } else {
            format!(
                "SELECT ts, network FROM minute WHERE ts >= ?1 AND ts <= ?2
                 AND {WATCHED_SQL}
                 ORDER BY ts"
            )
        };
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map(params![from, to], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// The network of the newest minute row at or before `now`: the one
    /// Reliability is about, as the sink scores each minute against its
    /// own row's network. `None` without any row, or on a row with none.
    fn newest_network(&self, now: f64) -> Result<Option<String>, StoreError> {
        Ok(self
            .db
            .query_row(
                "SELECT network FROM minute WHERE ts <= ?1 ORDER BY ts DESC LIMIT 1",
                [now as i64],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// The reference daemon's `reliability(now)`, on the network the
    /// machine is on (design/reliability-per-network.md): the day
    /// of watched time on that network, charged against what was watched.
    pub fn reliability(&self, now: f64) -> Result<WatchedReliability, StoreError> {
        let here = self.newest_network(now)?;
        let rows = self.watched_rows((now - RELIABILITY_LOOKBACK_S) as i64 - 60, now as i64)?;
        let window = reliability_window(&rows, here.as_deref(), now);
        let gaps = unwatched_of(&window.minute_ts, window.seconds, now);
        let watched_s = window.seconds - gaps.iter().map(|&(a, b)| b - a).sum::<f64>();
        let stats = self.outage_stats(window.seconds, now, &gaps)?;
        Ok(WatchedReliability {
            score: crate::score::reliability(
                stats.outage_fraction,
                stats.disruptions,
                stats.disruption_fraction,
                Some(watched_s),
            ),
            watched_s,
            window_s: crate::score::RELIABILITY_WINDOW_S,
            stats,
        })
    }

    // ---------------------------------------------------------------- tests

    pub fn put_test(&self, rec: &TestRecord) -> Result<(), StoreError> {
        let json = serde_json::to_string(rec)?;
        self.db.execute(
            "INSERT OR REPLACE INTO tests (ts, kind, engine, down_mbps, up_mbps, ping_idle, ping_loaded, jitter, bytes, ok, network, row)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                rec.ts,
                rec.kind,
                rec.engine,
                rec.down_mbps,
                rec.up_mbps,
                rec.ping_idle,
                rec.ping_loaded,
                rec.jitter,
                rec.bytes.map(|b| b as i64),
                rec.ok as i64,
                rec.network.fingerprint,
                json,
            ],
        )?;
        self.number_network(&rec.network.fingerprint)?;
        self.queue_push(rec.ts, &json)
    }

    /// The most recent tests of one kind on one network through one tunnel
    /// (or through none), newest first. A check describes the network it ran
    /// on, so another network's figure says nothing about this one; and a
    /// check through a VPN describes the tunnel, so mixing it into the home
    /// line's history would lower that line's normal and excuse a real
    /// slowdown (`design/vpn.md`). Keyed by (network, vpn): `vpn`
    /// is the test record's tunnel identity, `None` for no tunnel. Read from
    /// the stored record, so rows written before the field exist match
    /// `None`, which is what they were.
    pub fn tests_on(
        &self,
        network: &str,
        vpn: Option<&str>,
        kind: &str,
        limit: usize,
        _now: f64,
    ) -> Result<Vec<TestRecord>, StoreError> {
        let mut stmt = self.db.prepare(
            "SELECT row FROM tests WHERE kind = ?1 AND network = ?2 AND ok = 1
             AND json_extract(row, '$.vpn') IS ?4
             ORDER BY ts DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![kind, network, limit as i64, vpn], |r| {
            r.get::<_, String>(0)
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    /// Every stored test whose `ts` is in `[from, to)`, oldest first, passed
    /// or failed, on any network: a report file's window, which carries the
    /// checks as they were stored (`spec/report-v1.md`).
    pub fn tests_between(&self, from: i64, to: i64) -> Result<Vec<TestRecord>, StoreError> {
        let mut stmt = self
            .db
            .prepare("SELECT row FROM tests WHERE ts >= ?1 AND ts < ?2 ORDER BY ts")?;
        let rows = stmt.query_map(params![from, to], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    // -------------------------------------------------------------- modules

    /// A measurement module's result (2026-12-09), kept and queued for the
    /// sink as a `module` record. A table of its own rather than `tests`:
    /// that one is keyed by `ts` alone, so a result in the same second as a
    /// content check would replace it, and every one of its rows is read back
    /// as a content check.
    pub fn put_module(&self, rec: &ModuleRecord) -> Result<(), StoreError> {
        let json = serde_json::to_string(rec)?;
        self.db.execute(
            "INSERT INTO module_results (ts, kind, row) VALUES (?1, ?2, ?3)",
            params![rec.ts, rec.kind, json],
        )?;
        self.queue_push(rec.ts, &json)
    }

    /// A module's result kept on this computer and not queued: one whose
    /// upload gate is shut (`modules::decide`), such as a peak test run
    /// with no service asking for it, or one the person has not agreed to
    /// send. It is never sent later either: a gate opened afterwards opens
    /// for results made afterwards.
    pub fn put_module_unsent(&self, rec: &ModuleRecord) -> Result<(), StoreError> {
        let json = serde_json::to_string(rec)?;
        self.db.execute(
            "INSERT INTO module_results (ts, kind, row) VALUES (?1, ?2, ?3)",
            params![rec.ts, rec.kind, json],
        )?;
        Ok(())
    }

    /// Every stored result of one module whose `ts` is in `[from, to)`,
    /// oldest first, results of one second in the order they were stored.
    pub fn modules_between(
        &self,
        kind: &str,
        from: i64,
        to: i64,
    ) -> Result<Vec<ModuleRecord>, StoreError> {
        let mut stmt = self.db.prepare(
            "SELECT row FROM module_results WHERE kind = ?1 AND ts >= ?2 AND ts < ?3
             ORDER BY ts, id",
        )?;
        let rows = stmt.query_map(params![kind, from, to], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    /// This network's passed content checks over the baseline window, newest
    /// first, as the bare figures the model selects from.
    ///
    /// Columns rather than the stored JSON: the agent reads this again each
    /// time its store has been written (through the daemon's read cache),
    /// over a window of up to thirty days of hourly checks, so parsing each
    /// row's record would be a needless cost. Keyed by (network, vpn)
    /// exactly as [`Store::tests_on`] is, and for the same reasons.
    ///
    /// The band a check ran on (`band_mhz`, 2026-11-15) is read from the
    /// record only for checks inside [`score::SPEED_FRESH_S`] of `now`, the
    /// only ones the rule can count; older ones carry `None`, which only
    /// the normal reads, and the normal takes no band.
    pub fn speed_history(
        &self,
        network: &str,
        vpn: Option<&str>,
        now: f64,
    ) -> Result<Vec<score::SpeedCheck>, StoreError> {
        if network.is_empty() {
            return Ok(Vec::new());
        }
        let since = (now - score::BASELINE_DAYS * 86_400.0) as i64;
        let fresh = (now - score::SPEED_FRESH_S).floor() as i64;
        let mut stmt = self.db.prepare(
            "SELECT ts, down_mbps, up_mbps,
                    CASE WHEN ts >= ?5 THEN json_extract(row, '$.band_mhz') END
             FROM tests
             WHERE kind = 'content' AND network = ?1 AND ok = 1
             AND json_extract(row, '$.vpn') IS ?2
             AND ts >= ?3 AND ts <= ?4 AND down_mbps IS NOT NULL
             ORDER BY ts DESC",
        )?;
        let rows = stmt.query_map(params![network, vpn, since, now as i64, fresh], |r| {
            Ok(score::SpeedCheck {
                ts: r.get::<_, i64>(0)? as f64,
                down_mbps: r.get::<_, f64>(1)?,
                up_mbps: r.get::<_, Option<f64>>(2)?,
                // Anything but a whole number in range is no band.
                band_mhz: r
                    .get_ref(3)?
                    .as_i64_or_null()
                    .ok()
                    .flatten()
                    .and_then(|b| u32::try_from(b).ok()),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// When the newest event of `kind` began, at or before `now`.
    pub fn last_event_ts(&self, kind: &str, now: f64) -> Result<Option<f64>, StoreError> {
        let ts: Option<i64> = self.db.query_row(
            "SELECT MAX(ts) FROM events WHERE kind = ?1 AND ts <= ?2",
            params![kind, now as i64],
            |r| r.get(0),
        )?;
        Ok(ts.map(|t| t as f64))
    }

    /// Two questions about the events in one read, for a window that asks
    /// both on every refresh: the events that began at or after
    /// `recent_from`, newest first and at most `limit` of them; and the
    /// newest event of `kind` that began at or after `kind_from`, with how
    /// many events of `counted` began at or after it. Both up to `now`.
    ///
    /// Asked by kind, so a busy day cannot push the one event that matters
    /// out of a list capped for something else. Every part walks
    /// `events_ts` over its own span, never the whole table.
    pub fn recent_events_and_newest(
        &self,
        recent_from: i64,
        limit: usize,
        kind: &str,
        kind_from: i64,
        counted: &str,
        now: f64,
    ) -> Result<(Vec<Event>, Option<NewestSince>), StoreError> {
        let mut stmt = self.db.prepare(
            &RECENT_AND_NEWEST_SQL
                .replace("{cause}", self.cause_col()?)
                .replace("{ap}", if self.ap_column()? { "ap" } else { "NULL" }),
        )?;
        let rows = stmt.query_map(
            params![
                recent_from,
                limit as i64,
                kind,
                kind_from,
                counted,
                now as i64
            ],
            |r| Ok((Self::row_event(r)?, r.get::<_, Option<i64>>(9)?)),
        )?;
        let (mut recent, mut newest) = (Vec::new(), None);
        for row in rows {
            match row? {
                (event, Some(since)) => newest = Some(NewestSince { event, since }),
                (event, None) => recent.push(event),
            }
        }
        Ok((recent, newest))
    }

    /// What this machine's own history holds, for the panel's Settings
    /// (2026-10-08): its oldest minute, and the speed checks since `from`
    /// with the data they moved. Two small reads, the oldest row by its
    /// key and the checks by `tests_kind_ts`; never a minute row's text.
    pub fn footprint(&self, from: i64) -> Result<Footprint, StoreError> {
        let oldest_minute: Option<i64> =
            self.db
                .query_row("SELECT MIN(ts) FROM minute", [], |r| r.get(0))?;
        let (checks, bytes): (i64, Option<i64>) = self.db.query_row(
            "SELECT COUNT(*), SUM(bytes) FROM tests WHERE kind = 'content' AND ts >= ?1",
            [from],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(Footprint {
            oldest_minute,
            checks: checks.max(0) as u32,
            check_bytes: bytes.unwrap_or(0).max(0) as u64,
        })
    }

    /// Every network the history holds, by fingerprint, first seen first:
    /// its number, when its minutes begin and end, how many there are, and
    /// the newest public address read on it. A network only a check ran on
    /// (no minute yet) is listed from its checks. One list for every answer
    /// that names networks, so a network is named the same in each of them
    /// and in every answer after, whatever the history has pruned since.
    pub fn kept_networks(&self) -> Result<Vec<KeptNetwork>, StoreError> {
        let mut stmt = self.db.prepare(
            "SELECT network, MIN(ts), MAX(ts), SUM(minutes) FROM (
                 SELECT network, ts, 1 AS minutes FROM minute
                 WHERE network IS NOT NULL AND network != ''
                 UNION ALL
                 SELECT network, ts, 0 AS minutes FROM tests
                 WHERE network IS NOT NULL AND network != ''
             )
             GROUP BY network ORDER BY MIN(ts), network",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(KeptNetwork {
                fingerprint: r.get(0)?,
                first: r.get(1)?,
                last: r.get(2)?,
                minutes: r.get::<_, i64>(3)?.max(0) as u32,
                public_ip: None,
                country: None,
                number: 0,
            })
        })?;
        let mut out = rows.collect::<Result<Vec<_>, _>>()?;
        let (numbered, mut issued) = self.network_numbers()?;
        for n in &mut out {
            n.number = match numbered.get(&n.fingerprint) {
                Some(&k) => k,
                None => {
                    issued += 1;
                    issued
                }
            };
        }
        // One key a step: a dotted path reads as a host name to the egress
        // gate (`tests/egress.rs`).
        let mut newest = self.db.prepare(
            "SELECT row -> '$.network' -> '$.public' ->> '$.ip',
                    row -> '$.network' -> '$.public' ->> '$.country'
             FROM minute
             WHERE network = ?1 AND row -> '$.network' -> '$.public' ->> '$.ip' IS NOT NULL
             ORDER BY ts DESC LIMIT 1",
        )?;
        for n in &mut out {
            let seen = newest
                .query_row(params![n.fingerprint], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .optional()?;
            if let Some((ip, country)) = seen {
                n.public_ip = Some(ip);
                n.country = country;
            }
        }
        Ok(out)
    }

    /// The numbers given so far, and the highest ever given, which
    /// `sqlite_sequence` keeps after its network is pruned. None on a
    /// history the agent has not upgraded yet, which a read-only reader
    /// cannot upgrade either.
    fn network_numbers(&self) -> Result<(std::collections::HashMap<String, u32>, u32), StoreError> {
        let numbering: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master
                            WHERE type = 'table' AND name = 'network_number')",
            [],
            |r| r.get(0),
        )?;
        if !numbering {
            return Ok((Default::default(), 0));
        }
        let number = |n: i64| n.clamp(0, i64::from(u32::MAX)) as u32;
        let mut stmt = self
            .db
            .prepare("SELECT fingerprint, n FROM network_number")?;
        let numbered = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, number(r.get(1)?))))?
            .collect::<Result<std::collections::HashMap<_, _>, _>>()?;
        let issued: Option<i64> = self
            .db
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'network_number'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let top = numbered.values().copied().max().unwrap_or(0);
        Ok((numbered, number(issued.unwrap_or(0)).max(top)))
    }

    // ---------------------------------------------------------------- queue

    pub fn queue_push(&self, ts: i64, line: &str) -> Result<(), StoreError> {
        self.db.execute(
            "INSERT INTO queue (ts, line) VALUES (?1, ?2)",
            params![ts, line],
        )?;
        Ok(())
    }

    /// Oldest first.
    pub fn queue_peek(&self, limit: usize) -> Result<Vec<(i64, String)>, StoreError> {
        let mut stmt = self
            .db
            .prepare("SELECT id, line FROM queue ORDER BY id LIMIT ?1")?;
        // Never `as`: `usize::MAX as i64` is -1, which SQLite reads as no
        // limit at all (security review S13).
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt.query_map([limit], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn queue_ack(&self, ids: &[i64]) -> Result<(), StoreError> {
        let tx = self.db.unchecked_transaction()?;
        for id in ids {
            tx.execute("DELETE FROM queue WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Keep at most `max_lines`, dropping the oldest. The backstop for an
    /// agent that has nowhere to upload yet.
    pub fn queue_trim(&self, max_lines: i64) -> Result<usize, StoreError> {
        let n = self.db.execute(
            "DELETE FROM queue WHERE id NOT IN (SELECT id FROM queue ORDER BY id DESC LIMIT ?1)",
            [max_lines],
        )?;
        Ok(n)
    }

    /// Empty the queue. Leaving a service: nothing measured under that
    /// enrolment may reach whichever one comes next. The local tables are
    /// not touched.
    pub fn queue_clear(&self) -> Result<usize, StoreError> {
        Ok(self.db.execute("DELETE FROM queue", [])?)
    }

    /// Drop every queued record starting before `from_ts`, the moment this
    /// device was enrolled: consent covers what was measured from then on and
    /// nothing before (security review S06). Returns how many went.
    ///
    /// Every record is dated by the start of what it covers: an event, a check
    /// and an absence start at `ts`, and a minute row stamped `T` holds the
    /// half-open wall-clock minute `[T, T + 60)` (2026-12-05). A minute that
    /// started before `from_ts` is dropped even if it ends after it; one
    /// starting at or after `from_ts` contains only post-enrolment samples and
    /// is kept. The local tables keep all of it.
    pub fn queue_drop_before(&self, from_ts: i64) -> Result<usize, StoreError> {
        Ok(self
            .db
            .execute("DELETE FROM queue WHERE ts < ?1", [from_ts])?)
    }

    /// A number that moves whenever this connection writes anything except
    /// quiet heartbeat rows (`Store::meta_set_quiet`): SQLite's
    /// `total_changes` minus changes performed quietly. What a reader caches
    /// a figure against, so it is read again only after cached rows can have
    /// changed (2026-12-05).
    pub fn generation(&self) -> u64 {
        self.db
            .total_changes()
            .saturating_sub(self.quiet_changes.get())
    }

    /// SQLite's `PRAGMA data_version`: moves on this connection whenever
    /// another connection commits a write to the database. Used by read-only
    /// readers (the panel) to skip re-reading history when nothing changed.
    pub fn data_version(&self) -> Result<i64, StoreError> {
        Ok(self.db.query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }

    pub fn queue_len(&self) -> Result<i64, StoreError> {
        Ok(self
            .db
            .query_row("SELECT COUNT(*) FROM queue", [], |r| r.get(0))?)
    }

    // ---------------------------------------------------------------- hours

    /// Whether this history has the hours table (v6), asked of the file
    /// until it says yes: a reader that does not migrate can be handed an
    /// older one, which has no hours to read.
    fn has_hours(&self) -> Result<bool, StoreError> {
        if self.has_hours.get() {
            return Ok(true);
        }
        let has: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'hours')",
            [],
            |r| r.get(0),
        )?;
        self.has_hours.set(has);
        Ok(has)
    }

    /// Fold every hour that ended by `now` and is not folded yet into its
    /// row, on a clock `tz_offset_s` east of UTC; how many were written.
    ///
    /// Called by the minute loop after each minute; it reads nothing until
    /// an hour has ended, then that hour's minutes once. A history without
    /// hours has every hour its minutes hold folded (a week, once), at most
    /// [`FOLD_HOURS_A_CALL`] hours a call. An hour is folded from the
    /// minutes the history has for it and never again: a minute written into an hour already folded (a
    /// clock stepped back) stays a minute. A clock whose offset moved
    /// starts its next hour where the last one ended, so no minute is in
    /// two hours; that hour has fewer minutes and says so.
    pub fn fold_hours(&self, now: i64, tz_offset_s: i64) -> Result<usize, StoreError> {
        use crate::hours::{hour_start, row};
        let end = hour_start(now, tz_offset_s);
        let through = match self.hours_through.get() {
            Some(t) => Some(t),
            None => {
                let t = self
                    .meta_get(META_HOURS_THROUGH)?
                    .and_then(|v| v.parse::<i64>().ok());
                self.hours_through.set(t);
                t
            }
        };
        if through.is_some_and(|t| t >= end) {
            return Ok(0);
        }
        // The first minute not folded yet: a history the agent was away
        // from for days resumes there, not in the empty hours between.
        let next: Option<i64> = self.db.query_row(
            "SELECT MIN(ts) FROM minute WHERE ts >= ?1 AND ts < ?2",
            params![through.unwrap_or(i64::MIN), end],
            |r| r.get(0),
        )?;
        let from = match (through, next) {
            (Some(t), Some(n)) => t.max(hour_start(n, tz_offset_s)),
            (None, Some(n)) => hour_start(n, tz_offset_s),
            (_, None) => end,
        };
        // A week of minutes is 1.8 s of parsing on a laptop (2026-12-25):
        // a history without hours is folded a few hours a minute, never in
        // one stall of the loop.
        let end = end.min(from + FOLD_HOURS_A_CALL * crate::hours::HOUR_S);
        let tx = self.db.unchecked_transaction()?;
        let (numbered, _) = self.network_numbers()?;
        let minutes = self.scored_minutes_between(from, end)?;
        let mut buckets: std::collections::BTreeMap<i64, Vec<&MinuteRow>> = Default::default();
        let mut indices: std::collections::BTreeMap<i64, Vec<Option<i64>>> = Default::default();
        for (m, index) in &minutes {
            let t = hour_start(m.ts, tz_offset_s).max(from);
            buckets.entry(t).or_default().push(m);
            indices.entry(t).or_default().push(*index);
        }
        let mut written = 0;
        let mut put =
            tx.prepare("INSERT OR REPLACE INTO hours (ts, network, row) VALUES (?1, ?2, ?3)")?;
        for (t, ms) in &buckets {
            // Most of its minutes; a tie goes to the network numbered first.
            let mut votes: std::collections::BTreeMap<(u32, &str), usize> = Default::default();
            for m in ms {
                if let Some(n) = m.network.as_ref().filter(|n| !n.fingerprint.is_empty()) {
                    let number = numbered.get(&n.fingerprint).copied().unwrap_or(u32::MAX);
                    *votes.entry((number, n.fingerprint.as_str())).or_default() += 1;
                }
            }
            let network = votes
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.0.cmp(&a.0.0)))
                .map(|((_, fp), _)| fp.to_string());
            let scored = indices.get(t).into_iter().flatten().copied();
            let json = serde_json::to_string(&row(*t, ms).scored(scored))?;
            put.execute(params![t, network, json])?;
            written += 1;
        }
        drop(put);
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![META_HOURS_THROUGH, end.to_string()],
        )?;
        tx.commit()?;
        self.hours_through.set(Some(end));
        Ok(written)
    }

    /// The hours that start in `[from, to)`, oldest first; none from a
    /// history that keeps no hours.
    pub fn hours_between(&self, from: i64, to: i64) -> Result<Vec<KeptHour>, StoreError> {
        if !self.has_hours()? {
            return Ok(Vec::new());
        }
        let (numbered, _) = self.network_numbers()?;
        let mut stmt = self.db.prepare_cached(
            "SELECT network, row FROM hours WHERE ts >= ?1 AND ts < ?2 ORDER BY ts",
        )?;
        let rows = stmt.query_map(params![from, to], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (network, json) = r?;
            out.push(KeptHour {
                row: serde_json::from_str(&json)?,
                number: network.as_ref().and_then(|n| numbered.get(n).copied()),
                network,
            });
        }
        Ok(out)
    }

    /// Every network the kept hours name, with its first and last hour:
    /// for a document of hours older than any minute (`hopsense-agent
    /// query`), whose networks [`Store::kept_networks`] no longer lists.
    pub fn hour_networks(&self) -> Result<Vec<KeptNetwork>, StoreError> {
        if !self.has_hours()? {
            return Ok(Vec::new());
        }
        let (numbered, _) = self.network_numbers()?;
        let mut stmt = self.db.prepare(
            "SELECT network, MIN(ts), MAX(ts) FROM hours
             WHERE network IS NOT NULL AND network != ''
             GROUP BY network ORDER BY MIN(ts), network",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (fingerprint, first, last) = r?;
            let Some(&number) = numbered.get(&fingerprint) else {
                continue;
            };
            out.push(KeptNetwork {
                fingerprint,
                first,
                last,
                minutes: 0,
                public_ip: None,
                country: None,
                number,
            });
        }
        Ok(out)
    }

    // ---------------------------------------------------------- maintenance

    /// Port of `Store.prune` (hours kept a year, as the reference keeps
    /// them), plus the queue's own horizon: lines older than
    /// `queue_days` are dropped — the sink will never see them, and saying
    /// so beats an unbounded queue. A network's number goes with the last
    /// of its minutes and checks: the history keeps no list of every
    /// network this computer was ever on. Its number is not given again.
    /// Modules' results go with the minutes of their day.
    pub fn prune(&self, minute_days: i64, queue_days: i64, now: f64) -> Result<(), StoreError> {
        let now = now as i64;
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM minute WHERE ts < ?1",
            [now - minute_days * 86400],
        )?;
        tx.execute(
            "DELETE FROM events WHERE ts < ?1",
            [now - minute_days * 86400],
        )?;
        tx.execute(
            "DELETE FROM tests WHERE ts < ?1",
            [now - minute_days * 86400],
        )?;
        tx.execute(
            "DELETE FROM module_results WHERE ts < ?1",
            [now - minute_days * 86400],
        )?;
        tx.execute(
            "DELETE FROM queue WHERE ts < ?1",
            [now - queue_days * 86400],
        )?;
        if self.has_hours()? {
            tx.execute(
                "DELETE FROM hours WHERE ts < ?1",
                [now - crate::hours::KEEP_HOURS_DAYS * 86400],
            )?;
        }
        let hours = if self.has_hours()? {
            " UNION SELECT network FROM hours WHERE network IS NOT NULL"
        } else {
            ""
        };
        tx.execute(
            &format!(
                "DELETE FROM network_number WHERE fingerprint NOT IN (
                 SELECT network FROM minute WHERE network IS NOT NULL
                 UNION SELECT network FROM tests WHERE network IS NOT NULL{hours})"
            ),
            [],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// The panel's footprint: the oldest minute, and only speed checks in
    /// the window, with the data they moved; nothing on an empty store.
    #[test]
    fn the_footprint_counts_the_oldest_minute_and_the_weeks_speed_checks() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.footprint(0).unwrap(), Footprint::default());
        for ts in [1_000, 1_060, 1_120] {
            s.put_minute(&row(ts)).unwrap();
        }
        let check = |ts: i64, bytes: Option<u64>| {
            let mut rec = content(ts, "f", None, 100.0);
            rec.bytes = bytes;
            s.put_test(&rec).unwrap();
        };
        check(500, Some(9_000_000));
        check(2_000, Some(40_000_000));
        check(3_000, None);
        let f = s.footprint(1_000).unwrap();
        assert_eq!(f.oldest_minute, Some(1_000));
        assert_eq!(
            (f.checks, f.check_bytes),
            (2, 40_000_000),
            "the one before the window is not counted"
        );
    }

    use super::*;
    use crate::series::Stats;
    use crate::wire::{Link, Network, NetworkKind};

    fn row(ts: i64) -> MinuteRow {
        MinuteRow {
            observed: Default::default(),
            kind: "minute".into(),
            ts,
            local: Stats {
                count: 10,
                p50: Some(2.0),
                ..Stats::default()
            },
            edge: None,
            internet: Stats {
                count: 10,
                p50: Some(9.0),
                p75: Some(9.5),
                loss: Some(0.0),
                jitter: Some(0.1),
                ..Stats::default()
            },
            wan: None,
            pairs: None,
            instruments: vec!["icmp-anchor".into()],
            lag_icmp: None,
            lag_idle: None,
            lag_loaded: None,
            drain_ms: None,
            drain_settled: None,
            drain_source: None,
            drain_unresolved: None,
            rx_bps: None,
            tx_bps: None,
            rx_pps: None,
            tx_pps: None,
            traffic: None,
            load: "idle".into(),
            link: Link::other(),
            network: Some(Network {
                fingerprint: "f".into(),
                kind: NetworkKind::Private,
                gateway: None,
                public: None,
            }),
            metered: false,
            tz_offset_s: Some(19800),
            vpn: None,
            blocked: Vec::new(),
            captive: false,
            outage: None,
        }
    }

    fn content(ts: i64, network: &str, vpn: Option<&str>, down: f64) -> TestRecord {
        TestRecord {
            kind_tag: "test".into(),
            kind: "content".into(),
            ts,
            engine: "cloudflare".into(),
            down_mbps: Some(down),
            up_mbps: Some(down / 5.0),
            ping_idle: None,
            ping_loaded: None,
            jitter: None,
            bytes: Some(14_000_000),
            ok: true,
            network: Network::new(network, NetworkKind::Private),
            dns_ms: None,
            connect_ms: None,
            tls_ms: None,
            wait_ms: None,
            ttfb_ms: None,
            vpn: vpn.map(str::to_string),
            quiet_s: None,
            awake_s: None,
            asked: false,
            failure: None,
            band_mhz: None,
        }
    }

    /// Speed's own-network baseline is keyed by (network, vpn): a check
    /// through a tunnel is never the home line's history, nor the reverse,
    /// and another exit of the same tunnel is another history.
    #[test]
    fn tests_are_keyed_by_network_and_tunnel() {
        let s = Store::open_in_memory().unwrap();
        s.put_test(&content(100, "home", None, 300.0)).unwrap();
        s.put_test(&content(200, "home", Some("wg0@AMS"), 80.0))
            .unwrap();
        s.put_test(&content(300, "home", Some("wg0@FRA"), 60.0))
            .unwrap();
        s.put_test(&content(400, "cafe", None, 40.0)).unwrap();
        let downs = |network: &str, vpn: Option<&str>| -> Vec<f64> {
            s.tests_on(network, vpn, "content", 10, 1000.0)
                .unwrap()
                .iter()
                .filter_map(|t| t.down_mbps)
                .collect()
        };
        assert_eq!(downs("home", None), [300.0]);
        assert_eq!(downs("home", Some("wg0@AMS")), [80.0]);
        assert_eq!(downs("home", Some("wg0@FRA")), [60.0]);
        assert_eq!(downs("cafe", None), [40.0]);
        assert!(downs("cafe", Some("wg0@AMS")).is_empty());
    }

    /// The store's job is now only to hand the model the right rows: this
    /// network, through this tunnel, passed, newest first, inside the
    /// baseline window. The rule that reads them is
    /// `score::speed_from_history`, shared with the sink and pinned by
    /// `probe/spec/speed-vectors.json`.
    /// The newest band change at or before now is where Speed's checks
    /// start (`score::speed_from_history`'s `link_since`).
    #[test]
    fn the_newest_event_of_a_kind_is_found_and_the_future_is_not() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.last_event_ts("band-change", 1_000.0).unwrap(), None);
        s.open_event(
            100,
            "band-change",
            "info",
            "local",
            "Moved to 2.4 GHz from 5 GHz",
        )
        .unwrap();
        s.open_event(
            400,
            "band-change",
            "info",
            "local",
            "Moved to 5 GHz from 2.4 GHz",
        )
        .unwrap();
        s.open_event(500, "outage", "critical", "wan", "x").unwrap();
        s.open_event(2_000, "band-change", "info", "local", "later")
            .unwrap();
        assert_eq!(
            s.last_event_ts("band-change", 1_000.0).unwrap(),
            Some(400.0)
        );
        assert_eq!(s.last_event_ts("band-change", 399.0).unwrap(), Some(100.0));
    }

    #[test]
    fn speed_history_is_this_line_alone_newest_first() {
        let s = Store::open_in_memory().unwrap();
        let now = 100.0 * 86_400.0;
        s.put_test(&content(now as i64 - 3600, "home", None, 100.0))
            .unwrap();
        s.put_test(&content(now as i64 - 60, "home", None, 200.0))
            .unwrap();
        s.put_test(&content(now as i64 - 120, "home", Some("wg0@AMS"), 50.0))
            .unwrap();
        s.put_test(&content(now as i64 - 180, "cafe", None, 40.0))
            .unwrap();
        let mut failed = content(now as i64 - 30, "home", None, 1.0);
        failed.ok = false;
        s.put_test(&failed).unwrap();
        // Older than the window.
        s.put_test(&content(
            (now - (score::BASELINE_DAYS + 1.0) * 86_400.0) as i64,
            "home",
            None,
            900.0,
        ))
        .unwrap();

        let downs: Vec<f64> = s
            .speed_history("home", None, now)
            .unwrap()
            .iter()
            .map(|c| c.down_mbps)
            .collect();
        assert_eq!(
            downs,
            [200.0, 100.0],
            "newest first, this line, passed only"
        );
        assert_eq!(
            s.speed_history("home", Some("wg0@AMS"), now).unwrap().len(),
            1
        );
        assert!(s.speed_history("", None, now).unwrap().is_empty());
    }

    /// The band a check ran on is read only where the rule can count the
    /// check, inside the three hours; a record from before the field, or a
    /// check the band moved under, reads as no band at all.
    #[test]
    fn speed_history_reads_a_checks_band_only_inside_the_three_hours() {
        let s = Store::open_in_memory().unwrap();
        let now = 100.0 * 86_400.0;
        let banded = |ts: i64, band: u32| TestRecord {
            band_mhz: Some(band),
            ..content(ts, "home", None, 100.0)
        };
        s.put_test(&banded(now as i64 - 600, 5180)).unwrap();
        s.put_test(&content(now as i64 - 1200, "home", None, 100.0))
            .unwrap();
        s.put_test(&banded((now - score::SPEED_FRESH_S) as i64, 2437))
            .unwrap();
        s.put_test(&banded((now - score::SPEED_FRESH_S) as i64 - 1, 5745))
            .unwrap();
        let bands: Vec<Option<u32>> = s
            .speed_history("home", None, now)
            .unwrap()
            .iter()
            .map(|c| c.band_mhz)
            .collect();
        assert_eq!(bands, [Some(5180), None, Some(2437), None]);
    }

    /// A minute with the router probe refused, or under a sign-in page, is
    /// not watched time: the sink has always left both out of Reliability's
    /// denominator and the agent now does too.
    #[test]
    fn refused_router_and_sign_in_minutes_are_not_watched() {
        let s = Store::open_in_memory().unwrap();
        let now = 10_000.0;
        let mut ts = 7_000;
        while ts <= 9_940 {
            let mut r = row(ts);
            if ts < 8_000 {
                r.blocked = vec![crate::wire::BlockedProbe {
                    leg: "local".into(),
                    instrument: "gateway".into(),
                    reason: "No route to host".into(),
                    since: 7_000,
                }];
            } else if ts < 9_000 {
                r.captive = true;
            }
            s.put_minute(&r).unwrap();
            ts += 60;
        }
        let gaps = s.unwatched(3_000.0, now).unwrap();
        let unwatched: f64 = gaps.iter().map(|(a, b)| b - a).sum();
        // Only the last thousand seconds were watched.
        assert!(
            unwatched >= 1_900.0,
            "refused and captive minutes counted as watched: {gaps:?}"
        );

        // A refusal of some other leg's probe does not unwatch the minute.
        let s = Store::open_in_memory().unwrap();
        let mut ts = 7_000;
        while ts <= 9_940 {
            let mut r = row(ts);
            r.blocked = vec![crate::wire::BlockedProbe {
                leg: "internet".into(),
                instrument: "tcp-anchor".into(),
                reason: "refused".into(),
                since: 7_000,
            }];
            s.put_minute(&r).unwrap();
            ts += 60;
        }
        let gaps = s.unwatched(3_000.0, now).unwrap();
        assert!(
            gaps.iter().map(|(a, b)| b - a).sum::<f64>() < 120.0,
            "{gaps:?}"
        );
    }

    #[test]
    fn minute_round_trip_and_queue() {
        let s = Store::open_in_memory().unwrap();
        s.put_minute(&row(120)).unwrap();
        s.put_minute(&row(180)).unwrap();
        assert_eq!(s.last_minute().unwrap().unwrap().ts, 180);
        assert_eq!(s.minutes_since(150).unwrap().len(), 1);
        assert_eq!(s.queue_len().unwrap(), 2);
        let peek = s.queue_peek(10).unwrap();
        assert_eq!(peek.len(), 2);
        assert!(peek[0].1.contains("\"ts\":120"));
        s.queue_ack(&[peek[0].0]).unwrap();
        assert_eq!(s.queue_len().unwrap(), 1);
        for ts in 0..10 {
            s.queue_push(ts, "x").unwrap();
        }
        assert_eq!(s.queue_trim(4).unwrap(), 7);
        assert_eq!(s.queue_len().unwrap(), 4);
        // The newest survive.
        assert_eq!(s.queue_peek(1).unwrap()[0].1, "x");
    }

    /// The tray's hour reads the column and not the row: the two must say
    /// the same round trip for every minute, a minute without one included.
    #[test]
    fn a_minutes_stored_round_trip_is_the_rows_own() {
        let s = Store::open_in_memory().unwrap();
        for (i, ts) in (60..=600).step_by(60).enumerate() {
            let mut r = row(ts);
            r.internet.p50 = Some(8.0 + i as f64);
            r.internet.p75 = Some(9.0 + 3.0 * i as f64);
            if i == 4 {
                r.internet = Stats::default();
            }
            s.put_minute(&r).unwrap();
        }
        let want: Vec<(i64, Option<f64>)> = s
            .minutes_since(180)
            .unwrap()
            .iter()
            .map(|r| (r.ts, r.internet.p50))
            .collect();
        assert_eq!(s.round_trips_since(180).unwrap(), want);
        // Eight minutes, one without a round trip and seven each with its
        // own, so equal lists mean each minute got its own.
        let mut trips: Vec<f64> = want.iter().filter_map(|(_, t)| *t).collect();
        trips.dedup();
        assert_eq!((want.len(), trips.len()), (8, 7));
    }

    /// S06: a record measured before the enrolment never reaches the sink
    /// it enrolled with. The boundary cases are the ones a strict `ts <`
    /// would get wrong: a minute row stamped just after the enrolment
    /// still holds the minute before its flush.
    #[test]
    fn nothing_measured_before_the_enrolment_stays_queued_and_history_is_kept() {
        let s = Store::open_in_memory().unwrap();
        let enrolled_at = 10_030;
        for ts in [9_900, 9_960, 10_020, 10_080, 10_140] {
            s.put_minute(&row(ts)).unwrap();
        }
        // Events and checks start at their own `ts`.
        let before = EventRecord::new("disruption", "wan", 10_000, Some(10_010), "warn", "x");
        let after = EventRecord::new("disruption", "wan", 10_040, Some(10_050), "warn", "x");
        for e in [&before, &after] {
            s.queue_push(e.ts, &serde_json::to_string(e).unwrap())
                .unwrap();
        }
        // A line that is not JSON at all is dated by its `ts` alone and does
        // not make the statement fail.
        s.queue_push(10_050, "not json").unwrap();
        s.queue_push(10_020, "not json either").unwrap();

        let dropped = s.queue_drop_before(enrolled_at).unwrap();
        let left: Vec<String> = s
            .queue_peek(100)
            .unwrap()
            .into_iter()
            .map(|l| l.1)
            .collect();
        // Three minutes starting before `enrolled_at` (including 10_020, which
        // covers [10_020, 10_080) and ends after `enrolled_at`), the event that
        // began before, and the unparseable line dated before. `10_080` covers
        // [10_080, 10_140) — wholly after `enrolled_at` — so it stays queued.
        assert_eq!(dropped, 5, "{left:?}");
        let minutes: Vec<&String> = left
            .iter()
            .filter(|l| l.contains("\"type\":\"minute\""))
            .collect();
        assert_eq!(minutes.len(), 2, "{left:?}");
        assert!(minutes[0].contains("\"ts\":10080"), "{left:?}");
        assert!(minutes[1].contains("\"ts\":10140"), "{left:?}");
        assert!(left.iter().any(|l| l.contains("\"ts\":10040")));
        assert!(left.iter().any(|l| l == "not json"));
        assert_eq!(
            s.minutes_since(0).unwrap().len(),
            5,
            "the local history keeps every minute"
        );
        // Running it again finds nothing more.
        assert_eq!(s.queue_drop_before(enrolled_at).unwrap(), 0);
        // A minute starting at `from_ts` itself (`ts == from_ts`, covering
        // `[from_ts, from_ts + 60)`) is kept, while earlier records go.
        assert_eq!(s.queue_drop_before(10_080).unwrap(), 2);
        let at_boundary: Vec<String> = s
            .queue_peek(100)
            .unwrap()
            .into_iter()
            .map(|l| l.1)
            .collect();
        assert_eq!(at_boundary.len(), 2, "{at_boundary:?}");
        assert!(at_boundary[0].contains("\"ts\":10080"), "{at_boundary:?}");
        assert!(at_boundary[1].contains("\"ts\":10140"), "{at_boundary:?}");
    }

    #[test]
    fn leaving_empties_the_queue_and_forgets_meta_but_keeps_history() {
        let s = Store::open_in_memory().unwrap();
        s.put_minute(&row(120)).unwrap();
        s.put_minute(&row(180)).unwrap();
        s.meta_set("tenant", "Example ISP").unwrap();
        s.meta_set("last_alive", "5").unwrap();
        assert_eq!(s.queue_clear().unwrap(), 2);
        assert_eq!(s.queue_len().unwrap(), 0);
        s.meta_delete("tenant").unwrap();
        s.meta_delete("never-written").unwrap();
        assert_eq!(s.meta_get("tenant").unwrap(), None);
        assert_eq!(s.meta_get("last_alive").unwrap().as_deref(), Some("5"));
        assert_eq!(s.minutes_since(0).unwrap().len(), 2);
    }

    #[test]
    fn a_write_interrupted_before_commit_is_not_there_on_reopen_and_never_duplicates() {
        // WAL journal: a transaction another connection began and never
        // committed (a killed process) leaves nothing behind; the row the
        // next run writes for the same minute replaces rather than doubles.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        {
            let s = Store::open(&path).unwrap();
            s.put_minute(&row(120)).unwrap();
        }
        {
            // The "crashing" writer: begins, inserts, dies without commit.
            let raw = Connection::open(&path).unwrap();
            raw.execute_batch("BEGIN").unwrap();
            raw.execute(
                "INSERT INTO minute (ts, row) VALUES (180, '{\"type\":\"minute\"}')",
                [],
            )
            .unwrap();
            raw.execute("INSERT INTO queue (ts, line) VALUES (180, 'half')", [])
                .unwrap();
            drop(raw); // no COMMIT
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(
            s.minutes_since(0).unwrap().len(),
            1,
            "the uncommitted row is gone"
        );
        assert_eq!(s.queue_len().unwrap(), 1, "and so is its queue line");
        // The same minute flushed again (a restart inside the minute).
        s.put_minute(&row(120)).unwrap();
        assert_eq!(
            s.minutes_since(0).unwrap().len(),
            1,
            "one row per minute, replaced"
        );
        assert_eq!(s.close_orphans().unwrap(), 0);
    }

    #[test]
    fn events_and_outage_stats() {
        let s = Store::open_in_memory().unwrap();
        let id = s
            .open_event(1000, "outage", "critical", "wan", "d")
            .unwrap();
        let orphan = s
            .open_event(500, "outage", "critical", "local", "d")
            .unwrap();
        assert_eq!(s.close_orphans().unwrap(), 2);
        assert_eq!(s.event(orphan).unwrap().unwrap().ended_ts, Some(501));
        assert!(
            s.event(orphan)
                .unwrap()
                .unwrap()
                .detail
                .ends_with(crate::leg::ENDED_UNKNOWN),
            "a swept orphan must not read as a measured one-second outage"
        );
        assert_eq!(
            s.queue_len().unwrap(),
            0,
            "and an invented end never reaches the wire"
        );
        // Re-open a fresh one and close it properly: it lands in the queue.
        let id2 = s
            .open_event(2000, "disruption", "warn", "wan", "blip")
            .unwrap();
        s.close_event(id2, 2003).unwrap();
        assert_eq!(s.queue_len().unwrap(), 1);
        let st = s.outage_stats(10_000.0, 5000.0, &[]).unwrap();
        assert_eq!(st.disruptions, 1);
        assert!((st.disruption_fraction - 3.0 / 10_000.0).abs() < 1e-12);
        assert!((st.outage_fraction - 2.0 / 10_000.0).abs() < 1e-12);
        let _ = id;
        assert_eq!(s.events(10_000.0, 10, 5000.0).unwrap().len(), 3);
        s.meta_set("k", "v").unwrap();
        assert_eq!(s.meta_get("k").unwrap().as_deref(), Some("v"));
        assert_eq!(s.meta_get("nope").unwrap(), None);
    }

    #[test]
    fn a_swept_orphan_is_not_a_one_second_outage() {
        // 2026-09-10: an outage stranded open on a live laptop was closed
        // by this sweep at `ts + 1` on the next start, and the history was
        // left holding a tidy one-second outage for an event that had been
        // open for ninety minutes. The stuck row was visibly wrong and
        // somebody complained inside the hour; the one-second row looks
        // right for ever. The span stays short — it is the least time we
        // can charge — but nothing may read it as a duration we measured.
        let s = Store::open_in_memory().unwrap();
        let id = s
            .open_event(
                1_000,
                "outage",
                "critical",
                "local",
                crate::leg::LOCAL.outage_detail,
            )
            .unwrap();
        assert_eq!(s.close_orphans().unwrap(), 1);
        let ev = s.event(id).unwrap().unwrap();
        assert_eq!(ev.ended_ts, Some(1_001));
        assert!(
            ev.detail.contains("not known"),
            "the row must say the end was never observed: {ev:?}"
        );
        assert!(
            ev.detail.starts_with(crate::leg::LOCAL.outage_detail),
            "and it must still say what it was: {ev:?}"
        );
        // Sweeping twice must not stack the sentence: the row is closed now.
        assert_eq!(s.close_orphans().unwrap(), 0);
    }

    #[test]
    fn an_away_is_stored_closed_and_queued_with_its_reason() {
        let s = Store::open_in_memory().unwrap();
        let id = s
            .put_away(1000, 4600, "the machine was going to sleep")
            .unwrap();
        assert_eq!(
            s.queue_len().unwrap(),
            0,
            "storing an away does not queue it: the two decisions differ"
        );
        s.queue_away(1000, 4600, "sleep", "the machine was going to sleep")
            .unwrap();
        let ev = s.event(id).unwrap().unwrap();
        assert_eq!(ev.kind, "away");
        assert_eq!(ev.severity, "ok", "an absence is not a fault");
        assert_eq!(ev.leg, "", "and it is about no leg");
        assert_eq!(ev.ended_ts, Some(4600));
        let line = &s.queue_peek(10).unwrap()[0].1;
        assert!(line.contains(r#""kind":"away""#), "{line}");
        assert!(line.contains(r#""reason":"sleep""#), "{line}");
        assert!(line.contains(r#""ended_ts":4600"#), "{line}");
        assert!(!line.contains(r#""leg""#), "no leg on the wire: {line}");
        // It is stored closed, so the orphan sweep has nothing to say
        // about it: an away is only ever written once we are back.
        assert_eq!(s.close_orphans().unwrap(), 0);
    }

    /// The query `unwatched` reads with: a row a minute before the window
    /// still proves its minute, a row after `now` is not evidence of the
    /// past, and the minute rows are the only source (spec 1.2.0).
    #[test]
    fn unwatched_reads_the_minute_rows_in_the_window_and_a_minute_before() {
        let s = Store::open_in_memory().unwrap();
        let now = 10_020.0;
        // Watched from 6360 (one minute before the hour) to 7560, then a nap
        // to 9000, then to now; a stray row after now must not close the nap.
        for ts in (6360..=7500).step_by(60).chain((9000..=9960).step_by(60)) {
            s.put_minute(&row(ts)).unwrap();
        }
        s.put_minute(&row(20_000)).unwrap();
        let gaps = s.unwatched(3600.0, now).unwrap();
        assert_eq!(gaps, vec![(7560.0, 9000.0)]);
        // Nothing at all in the window is the whole window.
        let empty = Store::open_in_memory().unwrap();
        assert_eq!(
            empty.unwatched(3600.0, now).unwrap(),
            vec![(now - 3600.0, now)]
        );
    }

    /// An old row written across a sleep — before the 0.2.43 seam fix a
    /// suspend could be stored as an outage — is charged only the minutes
    /// that were watched, and the score says what it was charged against.
    #[test]
    fn a_suspend_stored_as_an_outage_is_charged_only_where_it_was_watched() {
        let s = Store::open_in_memory().unwrap();
        let now = 200_000.0;
        let day = crate::score::RELIABILITY_WINDOW_S;
        // Awake the first 7 h of the day and the last 7 h; asleep between.
        let from = (now - day) as i64 / 60 * 60;
        for ts in (from..=(now as i64)).step_by(60) {
            let ago = now as i64 - ts;
            if ago <= 7 * 3600 || ago >= 17 * 3600 {
                s.put_minute(&row(ts)).unwrap();
            }
        }
        let id = s
            .open_event(now as i64 - 17 * 3600, "outage", "critical", "wan", "d")
            .unwrap();
        s.close_event(id, now as i64 - 7 * 3600 + 30).unwrap();
        let naive = s.outage_stats(day, now, &[]).unwrap();
        assert!(naive.outage_fraction > 0.4, "the stored row is ten hours");
        let rel = s.reliability(now).unwrap();
        assert!(
            (rel.watched_s - 14.0 * 3600.0).abs() <= 180.0,
            "watched {}",
            rel.watched_s
        );
        assert!(
            rel.score.unwrap() > 99.0,
            "charged only its watched edges: {:?}",
            rel.score
        );
        // An hour watched in a day of nothing is below nothing: withheld.
        let thin = Store::open_in_memory().unwrap();
        for ts in ((now as i64 - 3000)..=(now as i64)).step_by(60) {
            thin.put_minute(&row(ts)).unwrap();
        }
        let r = thin.reliability(now).unwrap();
        assert!(r.watched_s < crate::score::RELIABILITY_MIN_WATCHED_S);
        assert_eq!(r.score, None, "too thin to judge is withheld, never 100");
    }

    /// An hour is folded once it has ended, from the minutes it holds, and
    /// never read again; the hour still going is left to its minutes.
    #[test]
    fn an_hour_is_folded_once_it_is_over() {
        let s = Store::open_in_memory().unwrap();
        for ts in [3_600, 3_660, 3_720, 7_200, 7_260] {
            s.put_minute(&row(ts)).unwrap();
        }
        assert_eq!(
            s.fold_hours(7_199, 0).unwrap(),
            0,
            "the first has not ended"
        );
        assert_eq!(s.fold_hours(7_200, 0).unwrap(), 1);
        assert_eq!(s.fold_hours(7_260, 0).unwrap(), 0);
        assert_eq!(
            s.fold_hours(10_799, 0).unwrap(),
            0,
            "the second has not ended"
        );
        assert_eq!(s.fold_hours(10_800, 0).unwrap(), 1);
        let hours = s.hours_between(0, i64::MAX).unwrap();
        assert_eq!(
            hours
                .iter()
                .map(|h| (h.row.t, h.row.minutes))
                .collect::<Vec<_>>(),
            [(3_600, 3), (7_200, 2)]
        );
        assert_eq!(hours[0].row.internet.p50_ms, Some(9.0));
        assert_eq!(hours[0].network.as_deref(), Some("f"));
        assert_eq!(hours[0].number, Some(1));
        // The watermark is the history's: a new reader of it folds nothing.
        assert_eq!(
            s.meta_get(META_HOURS_THROUGH).unwrap().as_deref(),
            Some("10800")
        );
    }

    /// A week of minutes is folded a few hours a call, and an absence of
    /// days costs no calls.
    #[test]
    fn a_history_without_hours_is_folded_a_few_hours_a_call() {
        let s = Store::open_in_memory().unwrap();
        for h in (0..20).chain(100..102) {
            s.put_minute(&row(h * 3_600 + 60)).unwrap();
        }
        let now = 103 * 3_600;
        let calls: Vec<usize> = (0..6).map(|_| s.fold_hours(now, 0).unwrap()).collect();
        assert_eq!(calls, [6, 6, 6, 2, 2, 0]);
        assert_eq!(s.hours_between(0, i64::MAX).unwrap().len(), 22);
    }

    /// Hours start on the computer's clock: half an hour east of UTC, the
    /// hour starts on the half hour.
    #[test]
    fn hours_follow_the_computers_clock() {
        let s = Store::open_in_memory().unwrap();
        for ts in [1_740, 1_860, 5_340, 5_460] {
            s.put_minute(&row(ts)).unwrap();
        }
        s.fold_hours(9_000, 1_800).unwrap();
        let hours = s.hours_between(i64::MIN, i64::MAX).unwrap();
        assert_eq!(
            hours
                .iter()
                .map(|h| (h.row.t, h.row.minutes))
                .collect::<Vec<_>>(),
            [(-1_800, 1), (1_800, 2), (5_400, 1)]
        );
    }

    /// The hours outlive the minutes, keep their network's number while
    /// they name it, and go after a year.
    #[test]
    fn the_hours_are_kept_for_a_year() {
        let s = Store::open_in_memory().unwrap();
        s.put_minute(&row_on(3_600, "home")).unwrap();
        s.fold_hours(7_200, 0).unwrap();
        let day = 86_400.0;
        s.prune(7, 7, 3_600.0 + 30.0 * day).unwrap();
        assert!(s.minutes_since(0).unwrap().is_empty());
        let hours = s.hours_between(0, i64::MAX).unwrap();
        assert_eq!(hours.len(), 1);
        assert_eq!(hours[0].number, Some(1));
        let named = s.hour_networks().unwrap();
        assert_eq!(named.len(), 1);
        assert_eq!((named[0].number, named[0].first), (1, 3_600));
        s.prune(
            7,
            7,
            3_600.0 + (crate::hours::KEEP_HOURS_DAYS as f64 + 1.0) * day,
        )
        .unwrap();
        assert!(s.hours_between(0, i64::MAX).unwrap().is_empty());
    }

    /// A reader handed a history from before the hours reads none.
    #[test]
    fn a_history_without_hours_has_none_to_read() {
        let s = Store::open_in_memory().unwrap();
        s.db.execute_batch("DROP TABLE hours").unwrap();
        s.has_hours.set(false);
        assert!(s.hours_between(0, i64::MAX).unwrap().is_empty());
        assert!(s.hour_networks().unwrap().is_empty());
        s.prune(7, 7, 1e9).unwrap();
    }

    fn row_on(ts: i64, network: &str) -> MinuteRow {
        let mut r = row(ts);
        r.network.as_mut().unwrap().fingerprint = network.into();
        r
    }

    fn put_run(s: &Store, network: &str, from: i64, to: i64) {
        for ts in (from..to).step_by(60) {
            s.put_minute(&row_on(ts, network)).unwrap();
        }
    }

    fn put_event(s: &Store, kind: &str, from: i64, to: i64) {
        let id = s.open_event(from, kind, "critical", "wan", "d").unwrap();
        s.close_event(id, to).unwrap();
    }

    /// One list of networks for every answer that names one: first seen
    /// first, the newest public address read on each, and a network only a
    /// check ran on still listed.
    #[test]
    fn kept_networks_lists_each_network_once_first_seen_first() {
        let s = Store::open_in_memory().unwrap();
        put_run(&s, "office", 10 * H, 10 * H + 600);
        put_run(&s, "home", 0, 600);
        put_run(&s, "home", 20 * H, 20 * H + 120);
        let mut seen = row_on(20 * H + 120, "home");
        seen.network.as_mut().unwrap().public = Some(crate::wire::PublicAddr {
            ip: "203.0.113.9".into(),
            country: Some("IN".into()),
            colo: None,
        });
        s.put_minute(&seen).unwrap();
        // An older address on it is not the newest.
        let mut older = row_on(60, "home");
        older.network.as_mut().unwrap().public = Some(crate::wire::PublicAddr {
            ip: "198.51.100.1".into(),
            country: None,
            colo: None,
        });
        s.put_minute(&older).unwrap();
        s.put_test(&content(30 * H, "cafe", None, 50.0)).unwrap();
        let n = s.kept_networks().unwrap();
        let names: Vec<&str> = n.iter().map(|k| k.fingerprint.as_str()).collect();
        assert_eq!(names, ["home", "office", "cafe"]);
        assert_eq!((n[0].first, n[0].last, n[0].minutes), (0, 20 * H + 120, 13));
        assert_eq!(n[0].public_ip.as_deref(), Some("203.0.113.9"));
        assert_eq!(n[0].country.as_deref(), Some("IN"));
        assert_eq!((n[1].minutes, n[1].public_ip.as_deref()), (10, None));
        assert_eq!(
            (n[2].first, n[2].minutes),
            (30 * H, 0),
            "a check alone, no minute"
        );
        let numbers: Vec<u32> = n.iter().map(|k| k.number).collect();
        assert_eq!(numbers, [2, 1, 3], "numbered as they were first stored");
    }

    fn numbers(s: &Store) -> Vec<(String, u32)> {
        s.kept_networks()
            .unwrap()
            .into_iter()
            .map(|n| (n.fingerprint, n.number))
            .collect()
    }

    fn named(pairs: &[(&str, u32)]) -> Vec<(String, u32)> {
        pairs.iter().map(|&(f, n)| (f.to_string(), n)).collect()
    }

    /// A network keeps its number while the history holds it, whatever is
    /// pruned before it, and a number is never given to another network.
    /// Numbered from first-seen order instead, the network a computer was
    /// on was `n1` at 13:14 and `n7` at 18:46 (2026-10-06).
    #[test]
    fn a_network_keeps_its_number_through_pruning_and_none_is_given_twice() {
        let s = Store::open_in_memory().unwrap();
        let day = 86_400;
        put_run(&s, "hotel", 0, 600);
        put_run(&s, "home", day, day + 600);
        s.put_test(&content(2 * day, "cafe", None, 50.0)).unwrap();
        put_run(&s, "home", 3 * day, 3 * day + 600);
        assert_eq!(
            numbers(&s),
            named(&[("hotel", 1), ("home", 2), ("cafe", 3)])
        );
        // The hotel's day has left the seven kept.
        s.prune(7, 7, (8 * day) as f64).unwrap();
        assert_eq!(numbers(&s), named(&[("home", 2), ("cafe", 3)]));
        // A network new to the history takes a new number, and so does
        // the hotel, back after it was pruned: never its old one.
        put_run(&s, "office", 8 * day, 8 * day + 600);
        put_run(&s, "hotel", 8 * day + 600, 8 * day + 1200);
        assert_eq!(
            numbers(&s),
            named(&[("home", 2), ("cafe", 3), ("office", 4), ("hotel", 5)])
        );
    }

    /// A history the agent has not numbered yet, as a read-only reader
    /// finds one beside an agent that has not upgraded it, is numbered in
    /// first-seen order, and the upgrade keeps that order.
    #[test]
    fn a_history_older_than_the_numbers_is_numbered_first_seen_first() {
        let s = Store::open_in_memory().unwrap();
        put_run(&s, "office", 10 * H, 10 * H + 600);
        put_run(&s, "home", 0, 600);
        s.db.execute_batch("DROP TABLE network_number; PRAGMA user_version = 1")
            .unwrap();
        let first_seen = named(&[("home", 1), ("office", 2)]);
        assert_eq!(numbers(&s), first_seen);
        // The upgrade the agent's next start makes.
        s.db.execute_batch(SCHEMA).unwrap();
        s.migrate().unwrap();
        assert_eq!(numbers(&s), first_seen);
        put_run(&s, "cafe", 20 * H, 20 * H + 60);
        assert_eq!(numbers(&s)[2], ("cafe".to_string(), 3));
    }

    const H: i64 = 3600;

    /// design/reliability-per-network.md: a morning of outages at
    /// home set the office's score in the afternoon. The office is charged
    /// only what happened on the office's network.
    #[test]
    fn an_outage_on_another_network_is_not_charged_to_this_one() {
        let s = Store::open_in_memory().unwrap();
        let now = 1_000_000;
        put_run(&s, "home", now - 30 * H, now - 3 * H);
        put_event(&s, "outage", now - 6 * H, now - 5 * H);
        put_run(&s, "office", now - 3 * H, now);
        let r = s.reliability(now as f64).unwrap();
        assert!(
            (r.watched_s - 3.0 * 3600.0).abs() <= 120.0,
            "watched {}",
            r.watched_s
        );
        assert_eq!(
            r.score,
            Some(100.0),
            "home's hour down followed the machine to the office"
        );
        assert_eq!(r.stats.outages, 0);
    }

    /// Home again in the evening: yesterday's home hours are there at once,
    /// its outage with them, and the afternoon elsewhere is not a gap in
    /// home's day but simply not home's.
    #[test]
    fn back_on_a_network_its_own_day_is_there_at_once() {
        let s = Store::open_in_memory().unwrap();
        let now = 1_000_000;
        put_run(&s, "home", now - 40 * H, now - 10 * H);
        put_event(&s, "outage", now - 20 * H, now - 20 * H + 1800);
        put_run(&s, "office", now - 10 * H, now - 600);
        put_run(&s, "home", now - 600, now);
        let r = s.reliability(now as f64).unwrap();
        assert!(
            (r.watched_s - 86_400.0).abs() <= 180.0,
            "a day of home, watched {}",
            r.watched_s
        );
        assert_eq!(r.stats.outages, 1);
        let score = r.score.expect("a full day is scored");
        assert!(
            (score - 97.9).abs() < 0.2,
            "half an hour down in a day: {score}"
        );
    }

    /// A day asleep does not thin the window: it reaches past the night.
    #[test]
    fn a_night_asleep_does_not_thin_the_day() {
        let s = Store::open_in_memory().unwrap();
        let now = 1_000_000;
        put_run(&s, "home", now - 50 * H, now - 16 * H);
        put_run(&s, "home", now - 2 * H, now);
        let r = s.reliability(now as f64).unwrap();
        assert!(
            (r.watched_s - 86_400.0).abs() <= 180.0,
            "watched {}",
            r.watched_s
        );
    }

    /// A network's first hour is withheld, with its dropouts counted so the
    /// caption can say what was seen instead of a dash.
    #[test]
    fn a_new_networks_first_hour_is_withheld_and_counts_its_dropouts() {
        let s = Store::open_in_memory().unwrap();
        let now = 1_000_000;
        put_run(&s, "home", now - 30 * H, now - 20 * 60);
        put_event(&s, "disruption", now - 25 * H, now - 25 * H + 3);
        put_run(&s, "cafe", now - 20 * 60, now);
        put_event(&s, "disruption", now - 600, now - 597);
        let r = s.reliability(now as f64).unwrap();
        assert_eq!(r.score, None, "twenty minutes is not a day's figure");
        assert!(
            (r.watched_s - 1200.0).abs() <= 60.0,
            "watched {}",
            r.watched_s
        );
        assert_eq!(
            (r.stats.outages, r.stats.disruptions),
            (0, 1),
            "the café's blip, not home's"
        );
    }

    #[test]
    fn an_away_never_becomes_an_outage_in_the_local_statistics() {
        // The gap must stay a gap. `outage_stats` is what the local page
        // and the score read, and it counts outages and disruptions; an
        // absence is neither, and a machine asleep for an hour must not
        // read as an hour without internet.
        let s = Store::open_in_memory().unwrap();
        s.put_away(1000, 4600, "asleep").unwrap();
        let st = s.outage_stats(10_000.0, 5000.0, &[]).unwrap();
        assert_eq!(st.disruptions, 0);
        assert_eq!(st.outage_fraction, 0.0);
        assert_eq!(st.disruption_fraction, 0.0);
    }

    /// A report file's window ends at the export minute's start: the
    /// minute being written is not in it, and the first minute is.
    #[test]
    fn a_report_window_is_half_open() {
        let s = Store::open_in_memory().unwrap();
        for ts in [60, 120, 180, 240] {
            s.put_minute(&row(ts)).unwrap();
        }
        let ts: Vec<i64> = s
            .minutes_between(120, 240)
            .unwrap()
            .iter()
            .map(|r| r.ts)
            .collect();
        assert_eq!(ts, [120, 180]);
        s.put_test(&content(119, "f", None, 10.0)).unwrap();
        s.put_test(&content(120, "f", None, 20.0)).unwrap();
        let mut failed = content(200, "f", None, 0.0);
        failed.ok = false;
        failed.down_mbps = None;
        s.put_test(&failed).unwrap();
        s.put_test(&content(240, "f", None, 30.0)).unwrap();
        let tests = s.tests_between(120, 240).unwrap();
        assert_eq!(
            tests.iter().map(|t| t.ts).collect::<Vec<_>>(),
            [120, 200],
            "a failed check is a record the window carries"
        );
    }

    /// The public address a network was last seen with may come from the
    /// day before the window; only rows that carry one are read for it.
    #[test]
    fn only_rows_with_a_public_address_are_read_for_one() {
        let s = Store::open_in_memory().unwrap();
        let mut seen = row(60);
        seen.network.as_mut().unwrap().public = Some(crate::wire::PublicAddr {
            ip: "203.0.113.9".into(),
            country: Some("IN".into()),
            colo: None,
        });
        s.put_minute(&seen).unwrap();
        s.put_minute(&row(120)).unwrap();
        let rows = s.public_minutes_between(0, 600).unwrap();
        assert_eq!(rows.iter().map(|r| r.ts).collect::<Vec<_>>(), [60]);
    }

    /// The newest event of a kind is found however many others came after
    /// it, every event of the counted kind since it is counted, and the
    /// recent list is cut to its own span and limit.
    #[test]
    fn the_newest_of_a_kind_is_found_behind_a_busy_day() {
        let s = Store::open_in_memory().unwrap();
        let at = |ts: i64, kind: &str, detail: &str| {
            let id = s.open_event(ts, kind, "info", "local", detail).unwrap();
            s.close_event(id, ts).unwrap();
        };
        at(1_000, "band-change", "Moved to 5 GHz from 2.4 GHz");
        at(1_000, "rate-drop", "before the newest move");
        at(10_000, "band-change", "Moved to 2.4 GHz from 5 GHz");
        for i in 0..70 {
            let kind = if i % 7 == 0 { "rate-drop" } else { "roam" };
            at(20_000 + i * 300, kind, "d");
        }
        at(90_000, "rate-drop", "after now");
        let now = 50_000.0;
        let (recent, newest) = s
            .recent_events_and_newest(39_000, 60, "band-change", 0, "rate-drop", now)
            .unwrap();
        let newest = newest.expect("the move behind seventy events");
        assert_eq!(newest.event.ts, 10_000);
        assert_eq!(newest.event.detail, "Moved to 2.4 GHz from 5 GHz");
        assert_eq!(
            newest.since, 10,
            "every drop since the move, none before it or after now"
        );
        let ts: Vec<i64> = recent.iter().map(|e| e.ts).collect();
        assert_eq!(
            ts,
            [40_700, 40_400, 40_100, 39_800, 39_500, 39_200],
            "newest first, in the span"
        );
        let (recent, _) = s
            .recent_events_and_newest(39_000, 2, "band-change", 0, "rate-drop", now)
            .unwrap();
        assert_eq!(recent.len(), 2, "the limit holds");
        // Outside the kind's span, or with none of the kind, there is none.
        let (_, none) = s
            .recent_events_and_newest(48_000, 60, "band-change", 10_001, "rate-drop", now)
            .unwrap();
        assert_eq!(none, None);
        let (_, none) = s
            .recent_events_and_newest(48_000, 60, "channel-change", 0, "rate-drop", now)
            .unwrap();
        assert_eq!(none, None);
    }

    /// Each part of the read walks the events' index over its own span.
    #[test]
    fn the_newest_of_a_kind_is_read_through_the_events_index() {
        let s = Store::open_in_memory().unwrap();
        let mut stmt =
            s.db.prepare(&format!(
                "EXPLAIN QUERY PLAN {}",
                RECENT_AND_NEWEST_SQL
                    .replace("{cause}", "cause")
                    .replace("{ap}", "ap")
            ))
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map(params![0, 60, "band-change", 0, "rate-drop", 100], |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        // The table's three reads (the recent list, the newest of the kind,
        // the count since it); the scans of the subqueries' own rows are
        // not reads of the table.
        let reads: Vec<&String> = plan
            .iter()
            .filter(|d| {
                (d.starts_with("SCAN") || d.starts_with("SEARCH")) && !d.contains("(subquery")
            })
            .collect();
        assert_eq!(reads.len(), 3, "{plan:?}");
        for d in reads {
            assert!(d.starts_with("SEARCH"), "{d}: {plan:?}");
            assert!(d.contains("USING INDEX events_ts"), "{d}: {plan:?}");
        }
    }

    /// Events overlapping the window: one that began before it and ended
    /// inside it, one still open, one inside; not one that ended before it
    /// or began at its end. Past the limit the newest are kept.
    #[test]
    fn events_overlapping_a_window_keep_the_newest_past_the_limit() {
        let s = Store::open_in_memory().unwrap();
        let closed = |ts: i64, end: i64, kind: &str| {
            let id = s.open_event(ts, kind, "warn", "local", "d").unwrap();
            s.close_event(id, end).unwrap();
        };
        closed(10, 50, "before");
        closed(90, 130, "into");
        closed(150, 160, "inside");
        closed(200, 210, "at-the-end");
        s.open_event(170, "open", "critical", "wan", "d").unwrap();
        let kinds = |limit: usize| -> Vec<String> {
            s.events_between(100, 200, limit)
                .unwrap()
                .into_iter()
                .map(|e| e.kind)
                .collect()
        };
        assert_eq!(kinds(100), ["into", "inside", "open"]);
        assert_eq!(kinds(2), ["inside", "open"], "the newest are kept");
    }

    /// A reader beside the agent opens the database that is there, never
    /// creates one, and never follows a link to another file.
    #[test]
    fn a_reader_neither_creates_a_history_nor_follows_a_link_to_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        assert!(Store::open_existing(&path).is_err());
        assert!(!path.exists(), "nothing was created");
        Store::open(&path).unwrap().put_minute(&row(60)).unwrap();
        let reader = Store::open_existing(&path).unwrap();
        assert_eq!(reader.minutes_between(0, 120).unwrap().len(), 1);
        #[cfg(unix)]
        {
            let link = dir.path().join("linked.db");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(
                Store::open_existing(&link).is_err(),
                "a symbolic link is refused"
            );
            // A linked folder on the way is the machine's layout (a Mac's
            // temporary folder is one): the file behind it is opened.
            let folder = dir.path().join("folder-link");
            std::os::unix::fs::symlink(dir.path(), &folder).unwrap();
            let through = Store::open_existing(&folder.join("history.db"))
                .expect("a history behind a linked folder opens");
            assert_eq!(through.minutes_between(0, 120).unwrap().len(), 1);
            assert!(
                Store::open_existing(&folder.join("linked.db")).is_err(),
                "and a linked file behind it is still refused"
            );
        }
    }

    /// Every file in `dir` with its bytes, for a reader that must leave the
    /// folder as it found it.
    fn folder(dir: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap_or_default(),
                )
            })
            .collect()
    }

    /// The agent closed its history, so the log is folded in and gone. A
    /// plain read-only open would create `-wal` and `-shm` beside it and
    /// leave them there (2026-10-05); this one creates nothing, writes
    /// nothing, and refuses a write it is handed.
    #[test]
    fn a_read_only_reader_beside_a_closed_history_creates_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        {
            let s = Store::open(&path).unwrap();
            s.put_minute(&row(60)).unwrap();
            s.meta_set("k", "v").unwrap();
        }
        let before = folder(dir.path());
        assert_eq!(before.len(), 1, "the writer's close removed its log");
        {
            let reader = Store::open_read_only(&path).unwrap();
            assert_eq!(reader.minutes_between(0, 120).unwrap().len(), 1);
            assert_eq!(reader.meta_get("k").unwrap().as_deref(), Some("v"));
            assert!(reader.meta_set("k", "w").is_err(), "a write was accepted");
            assert!(reader.put_minute(&row(120)).is_err());
            assert!(reader.reliability(200.0).is_ok());
        }
        assert_eq!(folder(dir.path()), before, "the reader changed the folder");
        // A history that is not there is not made.
        let absent = dir.path().join("absent.db");
        assert!(Store::open_read_only(&absent).is_err());
        assert_eq!(folder(dir.path()), before, "a missing history was created");
    }

    /// The agent is running: the newest minutes are in its log, not yet in
    /// the database, and a reader must see them. The reader may take its
    /// read mark in `-shm`, the log's shared index, which every reader
    /// writes; the database and the log are untouched.
    #[test]
    fn a_read_only_reader_sees_a_running_agents_newest_minutes_and_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let agent = Store::open(&path).unwrap();
        agent.put_minute(&row(60)).unwrap();
        assert!(dir.path().join("history.db-wal").exists());
        assert!(dir.path().join("history.db-shm").exists());
        let reader = Store::open_read_only(&path).unwrap();
        assert_eq!(reader.minutes_between(0, 600).unwrap().len(), 1);
        agent.put_minute(&row(120)).unwrap();
        assert_eq!(
            reader.minutes_between(0, 600).unwrap().len(),
            2,
            "a minute the agent wrote after the open was not seen"
        );
        let before = folder(dir.path());
        assert!(reader.meta_set("k", "v").is_err(), "a write was accepted");
        assert_eq!(reader.minutes_between(0, 600).unwrap().len(), 2);
        drop(reader);
        let after = folder(dir.path());
        assert_eq!(
            after.keys().collect::<Vec<_>>(),
            before.keys().collect::<Vec<_>>(),
            "a file appeared or went"
        );
        for name in ["history.db", "history.db-wal"] {
            assert_eq!(after[name], before[name], "the reader wrote {name}");
        }
        // The agent carries on as before.
        agent.put_minute(&row(180)).unwrap();
        assert_eq!(agent.minutes_since(0).unwrap().len(), 3);
    }

    /// An agent that died left its log beside the database, unfolded. A
    /// reader sees the minutes in it, and folds nothing in: that is the
    /// agent's job at its next start.
    #[test]
    fn a_read_only_reader_reads_a_crashed_agents_log_without_folding_it_in() {
        let live = tempfile::tempdir().unwrap();
        let path = live.path().join("history.db");
        let agent = Store::open(&path).unwrap();
        for ts in [60, 120, 180] {
            agent.put_minute(&row(ts)).unwrap();
        }
        // The files as a crash would leave them: copied while the agent
        // still holds the database open. Read and written rather than
        // `fs::copy`, whose sharing on Windows an open database refuses.
        let crashed = tempfile::tempdir().unwrap();
        for name in ["history.db", "history.db-wal", "history.db-shm"] {
            let bytes = std::fs::read(live.path().join(name)).unwrap();
            std::fs::write(crashed.path().join(name), bytes).unwrap();
        }
        drop(agent);
        let before = folder(crashed.path());
        assert!(
            !before["history.db-wal"].is_empty(),
            "the minutes are in the log"
        );
        let reader = Store::open_read_only(&crashed.path().join("history.db")).unwrap();
        assert_eq!(reader.minutes_between(0, 600).unwrap().len(), 3);
        drop(reader);
        let after = folder(crashed.path());
        assert_eq!(after.len(), before.len(), "a file appeared");
        for name in ["history.db", "history.db-wal"] {
            assert_eq!(after[name], before[name], "the reader wrote {name}");
        }
    }

    /// Like the report's reader: never through a link to the file, but
    /// through a linked folder on the way, which is a Mac's own layout.
    #[cfg(unix)]
    #[test]
    fn a_read_only_reader_follows_no_link_but_reads_through_a_linked_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        Store::open(&path).unwrap().put_minute(&row(60)).unwrap();
        let link = dir.path().join("linked.db");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(Store::open_read_only(&link).is_err(), "a link was followed");
        let folder_link = dir.path().join("folder-link");
        std::os::unix::fs::symlink(dir.path(), &folder_link).unwrap();
        let through = Store::open_read_only(&folder_link.join("history.db"))
            .expect("a history behind a linked folder opens");
        assert_eq!(through.minutes_between(0, 120).unwrap().len(), 1);
    }

    /// The immutable open goes through a URI, where a space, a `#` or a `%`
    /// in a folder's name would otherwise end or change the path. A Mac's
    /// state folder has a space in it (`Application Support`).
    #[test]
    fn a_history_in_a_folder_named_with_spaces_hashes_and_percents_opens() {
        let dir = tempfile::tempdir().unwrap();
        let odd = dir.path().join("Application Support #1 100%");
        std::fs::create_dir(&odd).unwrap();
        let path = odd.join("history.db");
        Store::open(&path).unwrap().put_minute(&row(60)).unwrap();
        let before = folder(&odd);
        let reader = Store::open_read_only(&path).expect("the odd folder opens");
        assert_eq!(reader.minutes_between(0, 120).unwrap().len(), 1);
        drop(reader);
        assert_eq!(folder(&odd), before);
    }

    #[test]
    fn the_immutable_uri_escapes_what_a_uri_would_read_as_its_own() {
        #[cfg(unix)]
        assert_eq!(
            immutable_uri(Path::new("/s/Application Support/a #1?/100%/history.db")),
            "file:///s/Application%20Support/a%20%231%3F/100%25/history.db?immutable=1"
        );
        #[cfg(windows)]
        assert_eq!(
            immutable_uri(Path::new(r"C:\Users\a b\AppData\Local\HopSense\history.db")),
            "file:///C:/Users/a%20b/AppData/Local/HopSense/history.db?immutable=1"
        );
    }

    /// Security review S13: `usize::MAX as i64` was -1, which SQLite reads
    /// as no limit. A limit too large for SQLite is its largest instead.
    #[test]
    fn a_queue_peek_limit_beyond_sqlites_range_is_not_negative() {
        let store = Store::open_in_memory().unwrap();
        for i in 0..3 {
            store
                .queue_push(1_789_000_000 + i, &format!("line {i}"))
                .unwrap();
        }
        assert_eq!(store.queue_peek(usize::MAX).unwrap().len(), 3);
        assert_eq!(store.queue_peek(2).unwrap().len(), 2);
    }

    fn refused(leg: &str) -> crate::wire::BlockedProbe {
        crate::wire::BlockedProbe {
            leg: leg.into(),
            instrument: "gateway".into(),
            reason: "No route to host".into(),
            since: 0,
        }
    }

    /// `(watched, the JSON rule over the stored row)` for the minute at `ts`.
    fn watched_both_ways(s: &Store, ts: i64) -> (Option<bool>, bool) {
        s.db.query_row(
            &format!("SELECT watched, ({WATCHED_SQL}) FROM minute WHERE ts = ?1"),
            [ts],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }

    /// The column `put_minute` writes is the rule the store always read
    /// the minute's JSON with, for every combination it can hold: a
    /// sign-in page, the router's probe refused, another leg's refused, both.
    #[test]
    fn a_minutes_watched_column_agrees_with_its_own_json() {
        let s = Store::open_in_memory().unwrap();
        let cases: [(bool, &[&str], bool); 7] = [
            (false, &[], true),
            (true, &[], false),
            (false, &["local"], false),
            (false, &["internet"], true),
            (false, &["edge", "internet"], true),
            (false, &["internet", "local"], false),
            (true, &["internet"], false),
        ];
        for (i, (captive, legs, watched)) in cases.iter().enumerate() {
            let ts = 60 * (i as i64 + 1);
            let mut r = row(ts);
            r.captive = *captive;
            r.blocked = legs.iter().map(|l| refused(l)).collect();
            s.put_minute(&r).unwrap();
            assert_eq!(
                watched_both_ways(&s, ts),
                (Some(*watched), *watched),
                "captive {captive}, refused {legs:?}"
            );
        }
    }

    /// The v2 history as it was: the same rows, no `watched` column, no
    /// index, at version 2.
    fn as_v2(path: &Path) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(
            "DROP INDEX minute_watched;
             ALTER TABLE minute DROP COLUMN watched;
             PRAGMA user_version = 2;",
        )
        .unwrap();
    }

    /// Two networks, a sign-in page, the router refused, an outage and a
    /// disruption: every way a minute is or is not watched time.
    fn a_mixed_week(s: &Store, now: i64) {
        put_run(s, "home", now - 40 * H, now - 10 * H);
        put_run(s, "office", now - 10 * H, now - 3 * H);
        for ts in ((now - 3 * H)..now).step_by(60) {
            let mut r = row_on(ts, "home");
            if ts < now - 2 * H {
                r.captive = true;
            } else if ts < now - H {
                r.blocked = vec![refused("local")];
            } else if ts < now - H / 2 {
                r.blocked = vec![refused("internet")];
            }
            s.put_minute(&r).unwrap();
        }
        put_event(s, "outage", now - 20 * H, now - 20 * H + 1800);
        put_event(s, "disruption", now - 30 * 60, now - 30 * 60 + 5);
    }

    /// A v2 history reads the same Reliability before its upgrade (from the
    /// rows' JSON, as a reader that does not migrate reads it) and after
    /// (from the column the upgrade fills), and the reader before it left
    /// the file as it was.
    #[test]
    fn a_v2_history_upgrades_with_the_same_reliability() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let now = 1_000_000;
        {
            let s = Store::open(&path).unwrap();
            a_mixed_week(&s, now);
        }
        as_v2(&path);
        let before_file = std::fs::read(&path).unwrap();
        let before = {
            let reader = Store::open_read_only(&path).unwrap();
            assert!(!reader.has_watched_column().unwrap());
            reader.reliability(now as f64).unwrap()
        };
        let existing = Store::open_existing(&path)
            .unwrap()
            .reliability(now as f64)
            .unwrap();
        assert_eq!(existing, before);
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before_file,
            "the readers changed the v2 file"
        );
        // Charged against home's own day: neither the office's hours nor
        // the sign-in page's nor the refused router's are watched.
        assert!(before.score.is_some(), "{before:?}");
        assert_eq!((before.stats.outages, before.stats.disruptions), (1, 1));

        let upgraded = Store::open(&path).unwrap();
        let version: i64 = upgraded
            .db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let unfilled: i64 = upgraded
            .db
            .query_row(
                "SELECT count(*) FROM minute WHERE watched IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unfilled, 0, "every row was filled");
        let disagree: i64 = upgraded
            .db
            .query_row(
                &format!("SELECT count(*) FROM minute WHERE watched != ({WATCHED_SQL})"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(disagree, 0);
        assert_eq!(upgraded.reliability(now as f64).unwrap(), before);
        // And a second open finds nothing left to do.
        drop(upgraded);
        assert_eq!(
            Store::open(&path).unwrap().reliability(now as f64).unwrap(),
            before
        );
    }

    /// A newer command opens the history with `Store::open` and so can
    /// upgrade it under an agent not yet restarted on the update, which goes
    /// on writing minutes with no `watched`. Those are judged from their JSON until
    /// the next open fills them, never counted as unwatched.
    #[test]
    fn a_minute_an_older_agent_writes_after_the_upgrade_is_judged_from_its_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let now = 1_000_000;
        let reference = {
            let s = Store::open(&path).unwrap();
            a_mixed_week(&s, now);
            s.reliability(now as f64).unwrap()
        };
        // The older agent's write: its INSERT names no `watched`.
        let s = Store::open(&path).unwrap();
        s.db.execute(
            "UPDATE minute SET watched = NULL WHERE ts >= ?1",
            [now - 3 * H],
        )
        .unwrap();
        assert_eq!(s.reliability(now as f64).unwrap(), reference);
        drop(s);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(
            watched_both_ways(&reopened, now - 3 * H),
            (Some(false), false)
        );
        assert_eq!(watched_both_ways(&reopened, now - 60), (Some(true), true));
        assert_eq!(reopened.reliability(now as f64).unwrap(), reference);
    }

    /// A minute row the size the agent writes (about 2 KB of JSON: the
    /// observed instruments, an HTTP trace's phases, the three legs).
    fn full_row(ts: i64, network: &str) -> MinuteRow {
        let stats = |p50: f64| Stats {
            count: 60,
            loss: Some(0.0),
            p50: Some(p50),
            p75: Some(p50 * 1.1),
            p95: Some(p50 * 1.8),
            jitter: Some(1.27),
            last: Some(p50 * 0.97),
            max: Some(p50 * 3.3),
        };
        let observed = |p50: f64| crate::minute::ObservedStats {
            stats: stats(p50),
            phases: Default::default(),
            whose: None,
            changed: false,
            resolver: None,
        };
        let mut r = row_on(ts, network);
        r.local = stats(2.31);
        r.internet = stats(9.73);
        r.wan = Some(stats(7.42));
        r.instruments = vec!["icmp-anchor".into(), "tcp-anchor".into(), "tcp-cf".into()];
        r.observed = [
            ("dns-common", 8.21),
            ("dns-resolver", 9.71),
            ("quic-anchor", 6.81),
            ("quic-google", 6.44),
        ]
        .into_iter()
        .map(|(k, p)| (k.to_string(), observed(p)))
        .collect();
        r.observed.insert(
            "http-trace".into(),
            crate::minute::ObservedStats {
                stats: stats(35.65),
                phases: [("connect", 9.29), ("tls", 19.72), ("wait", 6.64)]
                    .into_iter()
                    .map(|(k, p)| (k.to_string(), stats(p)))
                    .collect(),
                whose: None,
                changed: false,
                resolver: None,
            },
        );
        r.lag_icmp = Some(12.4);
        r.lag_idle = Some(11.9);
        r.lag_loaded = Some(48.2);
        r.rx_bps = Some(184_000.0);
        r.tx_bps = Some(22_000.0);
        r.rx_pps = Some(31.6);
        r.tx_pps = Some(28.3);
        r.traffic = Some(crate::traffic::MinuteTraffic {
            span_s: 59.8,
            rx_bytes: 1_382_744,
            tx_bytes: 211_096,
            rx_packets: 1_904,
            tx_packets: 1_655,
            rx_mean_bps: 184_982.1,
            tx_mean_bps: 28_240.6,
            rx_peak_bps: Some(1_904_221.3),
            tx_peak_bps: Some(96_310.4),
            rx_mean_pps: 31.8,
            tx_mean_pps: 27.7,
            rx_peak_pps: Some(212.3),
            tx_peak_pps: Some(140.7),
        });
        r.link = Link::of_kind("wifi");
        r.link.rssi_dbm = Some(-58);
        r.link.band_mhz = Some(5_180);
        r.link.width_mhz = Some(80);
        r.link.tx_rate_mbps = Some(866);
        r.link.rx_rate_mbps = Some(780);
        r.link.phy = Some("ac".into());
        r.link.ack_failure_pct = Some(0.4);
        r.link.co_channel_aps = Some(3);
        r
    }

    /// The query plan of the store's own read of watched minutes.
    fn watched_rows_plan(s: &Store) -> String {
        let sql = format!(
            "EXPLAIN QUERY PLAN SELECT ts, network FROM minute
             WHERE watched = 1 AND ts >= ?1 AND ts <= ?2
             UNION ALL
             SELECT ts, network FROM minute
             WHERE watched IS NULL AND ts >= ?1 AND ts <= ?2 AND {WATCHED_SQL}
             ORDER BY ts"
        );
        let mut stmt = s.db.prepare(&sql).unwrap();
        stmt.query_map(params![0, 1], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n")
    }

    /// The fastest of `n` runs, in milliseconds: the figure noise cannot
    /// raise.
    fn fastest_ms(n: usize, mut f: impl FnMut()) -> f64 {
        (0..n)
            .map(|_| {
                let t0 = std::time::Instant::now();
                f();
                t0.elapsed().as_secs_f64() * 1000.0
            })
            .fold(f64::INFINITY, f64::min)
    }

    /// The agent asks for Reliability every two seconds, and it read a week
    /// of minute rows' JSON to do it: 91 ms a call on a laptop with 9,800
    /// rows (2026-10-08), most of the agent's CPU, and growing with the
    /// history up to the seven days kept. The watched minutes now come from
    /// an index that holds everything the read needs, so no row is touched.
    /// The plan says so on any machine; the timing is a bound the JSON read
    /// fails by a wide margin. On that laptop, 10,080 rows: Reliability 9 ms
    /// and the rows' JSON alone 158 ms in this test's debug build, 1.8 and
    /// 77 ms in release.
    ///
    /// The bound is the rows' own read on the same machine, a fifth of it,
    /// and no figure in milliseconds: one of 40 ms failed on CI's runners
    /// with nothing slower (42.7 ms on 2026-11-12, where the rows' JSON took
    /// 366), and a read that went back to the rows fails this one anywhere.
    #[test]
    fn reliability_over_a_full_week_reads_the_index_and_not_the_rows() {
        let s = Store::open_in_memory().unwrap();
        let now = 1_000_000_i64;
        let week = (RELIABILITY_LOOKBACK_S as i64) / 60;
        s.db.execute_batch("BEGIN").unwrap();
        for i in 0..week {
            let ts = now - (week - i) * 60;
            let network = if (i / 600) % 3 == 2 { "office" } else { "home" };
            s.put_minute(&full_row(ts, network)).unwrap();
        }
        s.db.execute_batch("COMMIT").unwrap();
        let size: i64 =
            s.db.query_row(
                "SELECT CAST(avg(length(row)) AS INTEGER) FROM minute",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(size > 1_800, "rows the size the agent writes: {size} B");

        let plan = watched_rows_plan(&s);
        assert!(
            plan.contains("COVERING INDEX minute_watched"),
            "watched minutes are read from the index alone:\n{plan}"
        );
        assert!(
            !plan.contains("SCAN minute"),
            "a scan reads every row's JSON:\n{plan}"
        );

        let r = s.reliability(now as f64).unwrap();
        assert!(r.score.is_some(), "{r:?}");
        let indexed = fastest_ms(5, || {
            s.reliability(now as f64).unwrap();
        });
        let json_sql = format!(
            "SELECT ts, network FROM minute WHERE ts >= ?1 AND ts <= ?2
             AND {WATCHED_SQL} ORDER BY ts"
        );
        let from = now - RELIABILITY_LOOKBACK_S as i64 - 60;
        let json = fastest_ms(3, || {
            let mut stmt = s.db.prepare(&json_sql).unwrap();
            let n = stmt
                .query_map(params![from, now], |r| r.get::<_, i64>(0))
                .unwrap()
                .count();
            assert_eq!(n as i64, week);
        });
        eprintln!(
            "a week of minutes: reliability {indexed:.1} ms; the rows' JSON alone {json:.1} ms"
        );
        assert!(
            indexed * 5.0 < json,
            "Reliability over a week took {indexed:.1} ms, no cheaper than reading the rows: \
             {json:.1} ms"
        );
    }

    #[test]
    fn meta_set_quiet_persists_without_advancing_generation() {
        let s = Store::open_in_memory().unwrap();
        let g0 = s.generation();
        // Both insert and update via meta_set_quiet hold generation steady.
        s.meta_set_quiet("last_alive", "100").unwrap();
        assert_eq!(s.meta_get("last_alive").unwrap().as_deref(), Some("100"));
        assert_eq!(s.generation(), g0, "quiet insert must not move generation");
        s.meta_set_quiet("last_alive", "110").unwrap();
        assert_eq!(s.meta_get("last_alive").unwrap().as_deref(), Some("110"));
        assert_eq!(s.generation(), g0, "quiet update must not move generation");

        // Every ordinary meta write, delete, and table write still moves it.
        s.meta_set("tenant", "Example ISP").unwrap();
        let g1 = s.generation();
        assert!(g1 > g0, "ordinary meta_set must move generation");
        s.meta_set_quiet("last_alive", "120").unwrap();
        assert_eq!(s.generation(), g1, "quiet write after ordinary holds g1");
        s.meta_delete("last_alive").unwrap();
        let g2 = s.generation();
        assert!(g2 > g1, "meta_delete must move generation");
        s.queue_push(120, "{}").unwrap();
        assert!(s.generation() > g2, "queue_push must move generation");
    }

    #[test]
    fn prune_runs_in_a_single_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("history.db")).unwrap();
        let old = 1_000_000i64;
        let now = (old + 40 * 86_400) as f64;
        s.put_minute(&row_on(old, "net-old")).unwrap();
        s.put_away(old, old + 60, "gone").unwrap();
        s.put_test(&content(old, "net-old", None, 50.0)).unwrap();

        // Fail mid-prune on `queue` to prove prior table deletes roll back.
        s.db.execute_batch(
            "CREATE TEMP TRIGGER abort_prune BEFORE DELETE ON queue \
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();
        assert!(s.prune(30, 7, now).is_err());
        let minutes: i64 =
            s.db.query_row("SELECT COUNT(*) FROM minute", [], |r| r.get(0))
                .unwrap();
        let events: i64 =
            s.db.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
                .unwrap();
        let tests: i64 =
            s.db.query_row("SELECT COUNT(*) FROM tests", [], |r| r.get(0))
                .unwrap();
        assert_eq!(
            (minutes, events, tests),
            (1, 1, 1),
            "mid-prune failure must roll back earlier DELETEs"
        );

        s.db.execute_batch("DROP TRIGGER temp.abort_prune;")
            .unwrap();
        s.prune(30, 7, now).unwrap();
        assert_eq!(s.queue_len().unwrap(), 0);
        let remaining: i64 =
            s.db.query_row("SELECT COUNT(*) FROM minute", [], |r| r.get(0))
                .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn put_minute_local_stores_history_without_queueing() {
        let s = Store::open_in_memory().unwrap();
        s.put_minute_local(&row_on(120, "net-a")).unwrap();
        assert_eq!(s.last_minute().unwrap().map(|r| r.ts), Some(120));
        assert_eq!(s.queue_len().unwrap(), 0);
        s.put_minute(&row_on(180, "net-a")).unwrap();
        assert_eq!(s.last_minute().unwrap().map(|r| r.ts), Some(180));
        assert_eq!(s.queue_len().unwrap(), 1);
    }

    /// A capacity run's result, one direction and stream count.
    fn capacity(ts: i64, direction: crate::wire::Direction, streams: u8) -> ModuleRecord {
        ModuleRecord {
            kind_tag: "module".into(),
            kind: "capacity".into(),
            ts,
            ok: true,
            target: "cloudflare".into(),
            network: Network::new("home", NetworkKind::Private),
            direction: Some(direction),
            streams: Some(streams),
            seconds: Some(5.0),
            mbps: Some(312.5),
            bytes: Some(195_312_500),
            retrans_pct: None,
            rtt_ms: Some(11.2),
            ooo_pct: None,
            dest: None,
            reached: None,
            hops: None,
            changed: None,
            changed_ttl: None,
            changed_from: None,
            failure: None,
            vpn: None,
            band_mhz: None,
            once: None,
            lag: None,
        }
    }

    /// A result whose upload gate is shut is kept and read back like any
    /// other, and never queued.
    #[test]
    fn a_module_result_kept_unsent_is_never_queued() {
        use crate::wire::Direction;
        let s = Store::open_in_memory().unwrap();
        let mut peak = capacity(1_000, Direction::Down, 4);
        peak.kind = "peak".into();
        s.put_module_unsent(&peak).unwrap();
        assert_eq!(s.queue_len().unwrap(), 0);
        assert_eq!(s.modules_between("peak", 0, 2_000).unwrap(), vec![peak]);
    }

    /// A module's result is kept and queued beside a content check of the
    /// same second without replacing it, as a `tests` row would (that
    /// table is keyed by `ts` alone), and the checks read back as checks.
    #[test]
    fn module_results_store_and_queue_and_do_not_disturb_tests() {
        use crate::wire::Direction;
        let s = Store::open_in_memory().unwrap();
        let check = content(1_000, "home", None, 300.0);
        let up = capacity(1_000, Direction::Up, 1);
        let down = capacity(1_000, Direction::Down, 4);
        s.put_test(&check).unwrap();
        s.put_module(&up).unwrap();
        s.put_module(&down).unwrap();

        assert_eq!(s.tests_between(0, 2_000).unwrap(), vec![check.clone()]);
        assert_eq!(
            s.modules_between("capacity", 0, 2_000).unwrap(),
            vec![up.clone(), down.clone()],
            "both results of one second, in the order stored"
        );
        assert!(s.modules_between("oneway", 0, 2_000).unwrap().is_empty());
        assert!(
            s.modules_between("capacity", 1_001, 2_000)
                .unwrap()
                .is_empty()
        );
        assert!(
            s.modules_between("capacity", 0, 1_000).unwrap().is_empty(),
            "the window is half-open"
        );

        let queued: Vec<String> = s
            .queue_peek(10)
            .unwrap()
            .into_iter()
            .map(|(_, l)| l)
            .collect();
        assert_eq!(queued.len(), 3);
        assert_eq!(
            serde_json::from_str::<TestRecord>(&queued[0]).unwrap(),
            check
        );
        assert_eq!(
            serde_json::from_str::<ModuleRecord>(&queued[1]).unwrap(),
            up
        );
        assert_eq!(
            serde_json::from_str::<ModuleRecord>(&queued[2]).unwrap(),
            down
        );
    }

    /// The v3 history as it was: no `module_results`, at version 3.
    fn as_v3(path: &Path) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(
            "DROP INDEX module_results_kind_ts;
             DROP TABLE module_results;
             PRAGMA user_version = 3;",
        )
        .unwrap();
    }

    /// An existing v3 history gains `module_results` on the agent's next
    /// open and keeps what it held.
    #[test]
    fn schema_4_migrates_an_existing_v3_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        {
            let s = Store::open(&path).unwrap();
            s.put_minute(&row_on(60, "home")).unwrap();
            s.put_test(&content(120, "home", None, 300.0)).unwrap();
        }
        as_v3(&path);
        let has_table = |s: &Store| -> bool {
            s.db.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'module_results')",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert!(!has_table(&Store::open_read_only(&path).unwrap()));

        let s = Store::open(&path).unwrap();
        assert!(has_table(&s));
        let version: i64 =
            s.db.query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(s.minutes_since(0).unwrap().len(), 1);
        assert_eq!(s.tests_between(0, 1_000).unwrap().len(), 1);
        s.put_module(&capacity(180, crate::wire::Direction::Up, 1))
            .unwrap();
        assert_eq!(s.modules_between("capacity", 0, 1_000).unwrap().len(), 1);
    }

    /// A history a newer agent left (after a downgrade, or a newer
    /// command run beside this agent) opens as it is: its version is not
    /// lowered, a table this code does not know is left alone, and the
    /// history is read and written as before. `migrate` only ever moves a
    /// version up; 0.1.86's is this same code.
    #[test]
    fn a_history_from_a_newer_agent_opens_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        {
            let s = Store::open(&path).unwrap();
            s.put_minute(&row_on(60, "home")).unwrap();
        }
        let newer = SCHEMA_VERSION + 1;
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE later (x INTEGER); PRAGMA user_version = {newer};"
            ))
            .unwrap();
        assert_eq!(
            Store::open_read_only(&path)
                .unwrap()
                .minutes_since(0)
                .unwrap()
                .len(),
            1
        );
        let s = Store::open(&path).unwrap();
        s.put_minute(&row_on(120, "home")).unwrap();
        s.put_module(&capacity(120, crate::wire::Direction::Up, 1))
            .unwrap();
        assert_eq!(s.minutes_since(0).unwrap().len(), 2);
        let (version, later): (i64, i64) =
            s.db.query_row(
                "SELECT (SELECT user_version FROM pragma_user_version),
                        (SELECT count(*) FROM sqlite_master WHERE name = 'later')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((version, later), (newer, 1));
    }

    /// Module results leave with the minutes of their day.
    #[test]
    fn module_results_are_pruned_with_the_minutes() {
        use crate::wire::Direction;
        let s = Store::open_in_memory().unwrap();
        let day = 86_400;
        s.put_module(&capacity(0, Direction::Up, 1)).unwrap();
        s.put_module(&capacity(7 * day, Direction::Up, 1)).unwrap();
        s.prune(7, 7, (8 * day) as f64).unwrap();
        let kept: Vec<i64> = s
            .modules_between("capacity", 0, 9 * day)
            .unwrap()
            .iter()
            .map(|m| m.ts)
            .collect();
        assert_eq!(kept, [7 * day]);
    }

    #[test]
    fn data_version_moves_when_another_connection_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let writer = Store::open(&path).unwrap();
        writer.put_minute_local(&row_on(60, "home")).unwrap();

        let reader = Store::open_read_only(&path).unwrap();
        let v1 = reader.data_version().unwrap();
        assert_eq!(
            reader.data_version().unwrap(),
            v1,
            "unchanged database keeps the same data_version"
        );

        writer.put_minute_local(&row_on(120, "home")).unwrap();
        let v2 = reader.data_version().unwrap();
        assert_ne!(
            v2, v1,
            "commit from another connection must move PRAGMA data_version"
        );
        assert_eq!(reader.data_version().unwrap(), v2);
    }
}
