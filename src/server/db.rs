//! SQLite: configuration, jobs, run history, users. Snapshot rows are a cache of the repo
//! and are rebuilt from it at startup (`reindex`).

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

pub const SCHEMA: &str = r#"
PRAGMA journal_mode=WAL;
PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS users(id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, hash TEXT NOT NULL, role TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS hosts(
  id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, enroll_token TEXT, agent_key_hash TEXT,
  schedule TEXT NOT NULL DEFAULT '05:00', tz TEXT NOT NULL DEFAULT '',
  includes TEXT NOT NULL DEFAULT '["/"]', excludes TEXT NOT NULL DEFAULT '[]', stop_services TEXT NOT NULL DEFAULT '[]',
  retention INTEGER NOT NULL DEFAULT 14, full_day INTEGER NOT NULL DEFAULT 0, paused INTEGER NOT NULL DEFAULT 0,
  last_seen INTEGER, agent_version TEXT, agent_hostname TEXT, detect TEXT, created INTEGER);
CREATE TABLE IF NOT EXISTS jobs(
  id INTEGER PRIMARY KEY, host TEXT NOT NULL, kind TEXT NOT NULL, params TEXT NOT NULL DEFAULT '{}',
  status TEXT NOT NULL, created INTEGER, started INTEGER, finished INTEGER, deadline INTEGER, sched_day TEXT,
  progress TEXT NOT NULL DEFAULT '', bytes_new INTEGER NOT NULL DEFAULT 0, log TEXT NOT NULL DEFAULT '',
  error TEXT NOT NULL DEFAULT '', result TEXT NOT NULL DEFAULT '', cancel INTEGER NOT NULL DEFAULT 0,
  last_update INTEGER, user TEXT NOT NULL DEFAULT '');
CREATE INDEX IF NOT EXISTS jobs_host ON jobs(host, id);
CREATE INDEX IF NOT EXISTS jobs_status ON jobs(status);
CREATE TABLE IF NOT EXISTS snapshots(
  host TEXT NOT NULL, id TEXT NOT NULL, kind TEXT, started INTEGER, finished INTEGER, files INTEGER, size INTEGER,
  bytes_new INTEGER, warnings INTEGER, dbs INTEGER, protected INTEGER NOT NULL DEFAULT 0, job INTEGER,
  verify TEXT NOT NULL DEFAULT '', PRIMARY KEY(host, id));
CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS alerts(id INTEGER PRIMARY KEY, ts INTEGER, key TEXT, day TEXT, subject TEXT, body TEXT, mailed TEXT, UNIQUE(key, day));
CREATE TABLE IF NOT EXISTS sessions(token_hash TEXT PRIMARY KEY, user TEXT NOT NULL, expires INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS audit(id INTEGER PRIMARY KEY, ts INTEGER, user TEXT, action TEXT, detail TEXT);
CREATE TABLE IF NOT EXISTS bad_chunks(hash TEXT PRIMARY KEY, ts INTEGER, reason TEXT);
CREATE TABLE IF NOT EXISTS copy_targets(name TEXT PRIMARY KEY, config TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1,
  last_job INTEGER, last_status TEXT, last_ts INTEGER);
CREATE TABLE IF NOT EXISTS copy_state(target TEXT NOT NULL, path TEXT NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL, PRIMARY KEY(target, path)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS pitr_logs(host TEXT NOT NULL, id TEXT NOT NULL, started INTEGER, finished INTEGER,
  ctrs TEXT NOT NULL DEFAULT '[]', size INTEGER, PRIMARY KEY(host, id));
CREATE TABLE IF NOT EXISTS stats(day TEXT PRIMARY KEY, ts INTEGER, repo INTEGER, free INTEGER);
"#;

pub const DEFAULT_EXCLUDES: &str = r#"["/proc","/sys","/dev","/run","/tmp","/var/tmp","/mnt","/media","/lost+found",
"/var/cache","/var/log/journal","/var/lib/docker/overlay2","/var/lib/docker/image","/var/lib/docker/containers",
"/var/lib/docker/buildkit","/var/lib/docker/tmp","/var/lib/containerd","/snap","/var/lib/snapd","/swap.img","/swapfile"]"#;

/// (table, column, declaration) added by later versions.
const COLUMNS: &[(&str, &str, &str)] = &[
    // point-in-time recovery: database containers whose transaction log is streamed (JSON list)
    ("hosts", "pitr", "TEXT NOT NULL DEFAULT '[]'"),
    // minutes between log uploads
    ("hosts", "pitr_interval", "INTEGER NOT NULL DEFAULT 15"),
    // agent-reported health: load, uptime, disk, memory, OS, kernel, clock skew (JSON)
    ("hosts", "health", "TEXT"),
    // pending agent key during a rotation; both keys work until the agent uses the new one
    ("hosts", "agent_key_hash_new", "TEXT"),
    // upload/download limit in kbit/s (0 = unlimited)
    ("hosts", "bwlimit_kbit", "INTEGER NOT NULL DEFAULT 0"),
    // stay on the filesystem of each include
    ("hosts", "one_fs", "INTEGER NOT NULL DEFAULT 0"),
    // read from btrfs/ZFS/LVM snapshots where possible
    ("hosts", "fs_snapshot", "INTEGER NOT NULL DEFAULT 0"),
    ("jobs", "bytes_read", "INTEGER NOT NULL DEFAULT 0"),
    // pg_dump -Fc per database next to pg_dumpall (selective restores)
    ("hosts", "per_db_dumps", "INTEGER NOT NULL DEFAULT 1"),
    // when the agent process last started (its first poll); older long polls dispatch nothing
    ("hosts", "agent_start", "INTEGER NOT NULL DEFAULT 0"),
    // acknowledged alerts: who, when, note
    ("alerts", "ack_by", "TEXT"),
    ("alerts", "ack_ts", "INTEGER"),
    ("alerts", "ack_note", "TEXT"),
    // GFS retention (JSON {daily, weekly, monthly, yearly}), '' = off
    ("hosts", "gfs", "TEXT NOT NULL DEFAULT ''"),
    // bandwidth windows, JSON list of "<days> HH:MM-HH:MM <kbit>"
    ("hosts", "bw_schedule", "TEXT NOT NULL DEFAULT '[]'"),
    // file name patterns never backed up (policy::DEFAULT_IGNORE; existing jobs get them too)
    (
        "hosts",
        "ignore",
        r##"TEXT NOT NULL DEFAULT '["*.tmp","*.temp","*.swp","*.swo","*~",".#*","~$*","*.part","*.crdownload",".~lock.*#"]'"##,
    ),
    // login time: sessions end SESSION_MAX_AGE after it, however active (0 = before this column)
    ("sessions", "created", "INTEGER NOT NULL DEFAULT 0"),
];

/// Chunks found damaged and removed: agents re-read the files that used them.
pub fn record_bad_chunks(c: &Connection, hashes: &[String], reason: &str) {
    for h in hashes {
        let _ = c.execute(
            "INSERT OR REPLACE INTO bad_chunks(hash, ts, reason) VALUES (?1, ?2, ?3)",
            params![h, now(), reason],
        );
    }
}

fn add_column(c: &Connection, table: &str, col: &str, decl: &str) -> Result<()> {
    let exists: bool = c
        .prepare(&format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name=?1"))?
        .exists([col])?;
    if !exists {
        c.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"))?;
    }
    Ok(())
}

pub fn open(path: &std::path::Path) -> Result<Connection> {
    let c = Connection::open(path)?;
    c.busy_timeout(std::time::Duration::from_secs(10))?;
    // WAL lets the UI read while a backup commits; it silently stays "delete" on filesystems
    // without shared memory (some network mounts), so check what SQLite actually chose.
    let mode: String = c.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    if mode.eq_ignore_ascii_case("wal") {
        // In WAL mode NORMAL only risks the last commits on power loss, never corruption.
        c.execute_batch("PRAGMA synchronous=NORMAL;")?;
    } else {
        eprintln!("warning: SQLite journal mode is {mode:?}, not WAL (filesystem without shared memory?)");
    }
    c.execute_batch(SCHEMA)?;
    // Columns added after the first release (CREATE TABLE IF NOT EXISTS keeps old tables as they are).
    for (table, col, decl) in COLUMNS {
        add_column(&c, table, col, decl)?;
    }
    // Older servers stored the upload count of the last-but-one progress report; repair those rows.
    c.execute_batch(
        "UPDATE snapshots SET bytes_new=(SELECT j.bytes_new FROM jobs j WHERE j.id=snapshots.job)
         WHERE bytes_new < (SELECT j.bytes_new FROM jobs j WHERE j.id=snapshots.job)",
    )?;
    let defaults = [
        ("tz", "UTC"),
        ("max_parallel", "3"),
        ("default_excludes", DEFAULT_EXCLUDES),
        ("retry_until", "09:00"),
        ("verify_percent", "5"),
        ("min_free_gb", "5"),
        ("warn_free_gb", "15"),
        ("smtp_port", "587"),
        ("smtp_tls", "starttls"),
    ];
    for (k, v) in defaults {
        c.execute("INSERT OR IGNORE INTO settings(key, value) VALUES (?1, ?2)", params![k, v])?;
    }
    Ok(c)
}

/// Daily upkeep: fold the WAL back into the database, refresh the planner statistics and,
/// when `vacuum` is set, rebuild the file to return the space of deleted rows.
/// Returns (bytes before, bytes after).
pub fn optimize(c: &Connection, vacuum: bool) -> Result<(i64, i64)> {
    let size = |c: &Connection| -> Result<i64> {
        Ok(c.query_row(
            "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()",
            [],
            |r| r.get(0),
        )?)
    };
    let before = size(c)?;
    c.execute_batch("ANALYZE; PRAGMA optimize;")?;
    if vacuum {
        c.execute_batch("VACUUM;")?;
    }
    let busy: i64 = c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    if busy != 0 {
        bail!("WAL checkpoint incomplete: a reader kept the database busy (retried at the next upkeep)");
    }
    Ok((before, size(c)?))
}

pub fn setting(c: &Connection, k: &str) -> String {
    c.query_row("SELECT value FROM settings WHERE key=?1", [k], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub fn set_setting(c: &Connection, k: &str, v: &str) -> Result<()> {
    c.execute(
        "INSERT INTO settings(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![k, v],
    )?;
    Ok(())
}

pub fn audit(c: &Connection, user: &str, action: &str, detail: &str) {
    let _ = c.execute(
        "INSERT INTO audit(ts, user, action, detail) VALUES (?1, ?2, ?3, ?4)",
        params![crate::clock::now(), user, action, detail],
    );
}

pub fn now() -> i64 {
    crate::clock::now()
}

pub fn append_log(c: &Connection, job: i64, lines: &[String]) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let ts = jiff::ZonedDateTime::now().strftime("%H:%M:%S").to_string();
    let mut text = String::new();
    for l in lines {
        text.push_str(&format!("{ts} {l}\n"));
    }
    // Cap the stored log at ~2 MB per job.
    c.execute(
        "UPDATE jobs SET log = CASE WHEN length(log) > 2000000 THEN log ELSE log || ?2 END, last_update=?3 WHERE id=?1",
        params![job, text, now()],
    )?;
    Ok(())
}

pub fn create_job(
    c: &Connection,
    host: &str,
    kind: &str,
    params_json: &serde_json::Value,
    user: &str,
    deadline: Option<i64>,
    sched_day: Option<&str>,
) -> Result<i64> {
    c.execute(
        "INSERT INTO jobs(host, kind, params, status, created, deadline, sched_day, user, last_update) VALUES (?1, ?2, ?3, 'queued', ?4, ?5, ?6, ?7, ?4)",
        params![host, kind, params_json.to_string(), now(), deadline, sched_day, user],
    )?;
    Ok(c.last_insert_rowid())
}

#[cfg(test)]
mod tests {
    #[test]
    fn migrations_are_idempotent() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.db");
        // a database from an older version: hosts without the new columns
        rusqlite::Connection::open(&p)
            .unwrap()
            .execute_batch("CREATE TABLE hosts(id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL);")
            .unwrap();
        super::open(&p).unwrap();
        let c = super::open(&p).unwrap();
        c.execute("UPDATE hosts SET health='{}', agent_key_hash_new=NULL", []).unwrap();
    }

    #[test]
    fn open_repairs_snapshot_new_bytes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.db");
        let c = super::open(&p).unwrap();
        c.execute_batch(
            "INSERT INTO jobs(id, host, kind, status, bytes_new) VALUES (7, 'h', 'backup', 'success', 1000);
             INSERT INTO snapshots(host, id, bytes_new, job) VALUES ('h', 'a', 0, 7), ('h', 'b', 5, NULL);",
        )
        .unwrap();
        let c = super::open(&p).unwrap();
        let get = |id: &str| -> i64 {
            c.query_row("SELECT bytes_new FROM snapshots WHERE id=?1", [id], |r| r.get(0))
                .unwrap()
        };
        assert_eq!((get("a"), get("b")), (1000, 5));
    }

    #[test]
    fn wal_and_optimize() {
        let d = tempfile::tempdir().unwrap();
        let c = super::open(&d.path().join("t.db")).unwrap();
        let mode: String = c.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        for i in 0..2000 {
            super::audit(&c, "u", "a", &"x".repeat(200 + i % 7));
        }
        c.execute("DELETE FROM audit", []).unwrap();
        let (before, after) = super::optimize(&c, true).unwrap();
        assert!(after < before, "{before} -> {after}");
        super::optimize(&c, false).unwrap();
    }
}
