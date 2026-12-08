//! Point-in-time recovery on the server: log upload jobs every few minutes, log manifests
//! (repo `pitr/<host>/`, indexed in `pitr_logs`), their retention, and restore plans.
//!
//! A log manifest holds files `/_pitr/<container>/<engine>/<file>`: WAL segments (`.partial`
//! for the one being written) or binlog files, as spooled by the agent's streamer. A restore
//! combines the newest restore point before the target time that has a base for the
//! container (`/_db/<ctr>/pitr-base.tar` or the MySQL dump) with every log uploaded after it.

use super::{App, db};
use crate::repo::{Repo, Snapshot};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Queue a log upload for every host whose interval has passed; drop old successful ones.
pub fn schedule(c: &Connection, now: i64) -> Result<()> {
    let hosts: Vec<(String, i64)> = c
        .prepare("SELECT name, pitr_interval FROM hosts WHERE pitr NOT IN ('', '[]') AND paused=0 AND agent_key_hash IS NOT NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (h, interval) in hosts {
        let (last, pending): (i64, i64) = c.query_row(
            "SELECT coalesce(max(created), 0), count(CASE WHEN status IN ('queued','running') THEN 1 END) FROM jobs WHERE host=?1 AND kind='pitr'",
            [&h],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if pending == 0 && now - last >= interval.max(1) * 60 {
            db::create_job(c, &h, "pitr", &serde_json::json!({}), "scheduler", None, None)?;
        }
    }
    // A log upload every few minutes would bury the session history.
    c.execute(
        "DELETE FROM jobs WHERE kind='pitr' AND status='success' AND created < ?1",
        [now - 2 * 86400],
    )?;
    Ok(())
}

/// Store a committed log manifest.
pub fn commit(app: &App, s: &Snapshot) -> Result<()> {
    app.repo.save_log(s)?;
    insert_row(&app.db(), s)
}

fn insert_row(c: &Connection, s: &Snapshot) -> Result<()> {
    let mut ctrs: Vec<&str> = s
        .entries
        .iter()
        .filter_map(|e| e.path.strip_prefix("/_pitr/")?.split('/').next())
        .collect();
    ctrs.sort();
    ctrs.dedup();
    c.execute(
        "INSERT OR REPLACE INTO pitr_logs(host, id, started, finished, ctrs, size) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            s.host,
            s.id,
            s.started,
            s.finished,
            serde_json::to_string(&ctrs)?,
            s.entries.iter().map(|e| e.size).sum::<u64>() as i64
        ],
    )?;
    Ok(())
}

/// Rows for log manifests in the repo (after the database was lost) and none for gone ones.
pub fn reindex(c: &Connection, repo: &Repo) -> Result<()> {
    for host in repo.log_hosts()? {
        for id in repo.list_logs(&host)? {
            let known: Option<i64> = c
                .query_row("SELECT 1 FROM pitr_logs WHERE host=?1 AND id=?2", params![host, id], |r| r.get(0))
                .optional()?;
            if known.is_none() {
                insert_row(c, &repo.load_log(&host, &id)?)?;
            }
        }
    }
    let rows: Vec<(String, String)> = c
        .prepare("SELECT host, id FROM pitr_logs")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (h, id) in rows {
        if !repo.list_logs(&h)?.contains(&id) {
            c.execute("DELETE FROM pitr_logs WHERE host=?1 AND id=?2", params![h, id])?;
        }
    }
    Ok(())
}

/// Logs older than the oldest restore point of the host can never be replayed (no base before
/// them): delete them. Returns how many went.
pub fn prune(app: &App, host: &str) -> Result<usize> {
    let oldest: Option<i64> = app
        .db()
        .query_row("SELECT min(started) FROM snapshots WHERE host=?1", [host], |r| r.get(0))?;
    let Some(oldest) = oldest else { return Ok(0) };
    let old: Vec<String> = app
        .db()
        .prepare("SELECT id FROM pitr_logs WHERE host=?1 AND finished < ?2")?
        .query_map(params![host, oldest], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in &old {
        app.repo.delete_log(host, id)?;
        app.db()
            .execute("DELETE FROM pitr_logs WHERE host=?1 AND id=?2", params![host, id])?;
    }
    Ok(old.len())
}

/// What a point-in-time restore of container `ctr` to unix time `time` needs.
#[derive(Debug, PartialEq)]
pub struct Plan {
    pub engine: String,
    /// restore point and path of the base
    pub base: (String, String),
    /// (log manifest, path) in replay order
    pub logs: Vec<(String, String)>,
}

pub fn plan(app: &Arc<App>, host: &str, ctr: &str, time: i64) -> Result<Plan> {
    let snaps: Vec<(String, i64)> = app
        .db()
        .prepare("SELECT id, started FROM snapshots WHERE host=?1 AND finished <= ?2 ORDER BY id DESC")?
        .query_map(params![host, time], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut base = None;
    for (id, started) in snaps {
        let s = app.snapshot(host, &id)?;
        for (engine, path) in [
            ("postgres", format!("/_db/{ctr}/pitr-base.tar")),
            ("mysql", format!("/_db/{ctr}/mysql.sql")),
        ] {
            if base.is_none() && s.entries.iter().any(|e| e.path == path) {
                base = Some((engine, id.clone(), path, started));
            }
        }
        if base.is_some() {
            break;
        }
    }
    let (engine, snap, path, started) =
        base.with_context(|| format!("no restore point of {ctr} with a point-in-time base before that time"))?;
    let logs: Vec<(String, i64)> = app
        .db()
        .prepare("SELECT id, finished FROM pitr_logs WHERE host=?1 AND finished >= ?2 AND EXISTS (SELECT 1 FROM json_each(ctrs) WHERE value=?3) ORDER BY id")?
        .query_map(params![host, started, ctr], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    // some upload must end after the target time
    let first_after = logs.iter().position(|(_, f)| *f >= time).with_context(|| match logs.last() {
        Some((_, f)) => format!("the logs of {ctr} reach only until {}", fmt_time(*f)),
        None => format!("no logs of {ctr} were uploaded after restore point {snap}"),
    })?;
    // Recovery to a time needs a log record after it, which that upload need not hold yet (it
    // can end before the next change): take later uploads too, until the next restore point
    // has started (bounds the download to about one backup interval).
    let next: Option<i64> = app.db().query_row(
        "SELECT min(started) FROM snapshots WHERE host=?1 AND started > ?2",
        params![host, time],
        |r| r.get(0),
    )?;
    let end = match next {
        Some(n) => logs.iter().position(|(_, f)| *f >= n).unwrap_or(logs.len() - 1).max(first_after),
        None => logs.len() - 1,
    };
    let prefix = format!("/_pitr/{ctr}/{engine}/");
    // file name -> (log manifest, path); later uploads of a file replace earlier ones
    let mut files: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (id, _) in &logs[..=end] {
        let s = app.repo.load_log(host, id)?;
        for e in s.entries.iter().filter(|e| e.kind == 'f') {
            if let Some(name) = e.path.strip_prefix(&prefix) {
                files.insert(name.to_string(), (id.clone(), e.path.clone()));
            }
        }
    }
    // a WAL segment uploaded while being written and again when complete: the complete one
    let complete: Vec<String> = files.keys().filter(|n| !n.ends_with(".partial")).cloned().collect();
    for n in complete {
        files.remove(&format!("{n}.partial"));
    }
    if files.is_empty() {
        bail!("no logs of {ctr} were uploaded after restore point {snap}");
    }
    Ok(Plan {
        engine: engine.to_string(),
        base: (snap, path),
        logs: files.into_values().collect(),
    })
}

/// Per container: the time range a point-in-time restore can reach (first restore point with
/// a base, last log upload).
pub fn ranges(app: &App, host: &str) -> Result<serde_json::Value> {
    let c = app.db();
    let first: Option<i64> = c.query_row("SELECT min(finished) FROM snapshots WHERE host=?1", [host], |r| r.get(0))?;
    let mut last: HashMap<String, (i64, i64)> = HashMap::new();
    let rows: Vec<(String, i64, i64)> = c
        .prepare("SELECT ctrs, finished, size FROM pitr_logs WHERE host=?1")?
        .query_map([host], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (ctrs, finished, size) in rows {
        for ctr in serde_json::from_str::<Vec<String>>(&ctrs).unwrap_or_default() {
            let e = last.entry(ctr).or_default();
            e.0 = e.0.max(finished);
            e.1 += size;
        }
    }
    Ok(serde_json::json!(
        last.into_iter()
            .map(|(ctr, (until, bytes))| serde_json::json!({"container": ctr, "from": first, "until": until, "bytes": bytes}))
            .collect::<Vec<_>>()
    ))
}

fn fmt_time(t: i64) -> String {
    jiff::Timestamp::from_second(t).map(|t| t.to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::Entry;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    fn app(dir: &std::path::Path) -> Arc<App> {
        Arc::new(App {
            db: Mutex::new(db::open(&dir.join("t.db")).unwrap()),
            repo: Arc::new(Repo::open(&dir.join("repo"), [7u8; 32]).unwrap()),
            data: dir.to_path_buf(),
            gc_running: AtomicBool::new(false),
            copy_lock: Mutex::new(()),
            readers: Default::default(),
            sig_cache: Default::default(),
            snap_cache: Mutex::new(vec![]),
            sign: ed25519_dalek::SigningKey::from_bytes(&[1u8; 32]),
            events: tokio::sync::watch::channel(String::new()).0,
            shutdown: tokio::sync::watch::channel(false).0,
            login_gate: tokio::sync::Mutex::new(()),
        })
    }

    fn file(path: &str) -> Entry {
        Entry {
            path: path.into(),
            kind: 'f',
            mode: 0o600,
            uid: 0,
            gid: 0,
            mtime: 0,
            ctime: 0,
            ino: 0,
            size: 1,
            target: None,
            chunks: vec![],
            hash: None,
            sqlite: false,
            xattrs: vec![],
            sparse: false,
            wal: None,
        }
    }

    fn manifest(id: &str, t: i64, files: &[&str]) -> Snapshot {
        Snapshot {
            id: id.into(),
            host: "h".into(),
            kind: "pitr".into(),
            started: t,
            finished: t,
            parent: None,
            entries: files.iter().map(|p| file(p)).collect(),
            warnings: vec![],
            containers: vec![],
            xattrs: false,
            keyed: true,
        }
    }

    #[test]
    fn restore_plan_combines_base_and_logs() {
        let d = tempfile::tempdir().unwrap();
        let a = app(d.path());
        let mut s = manifest("b1", 1000, &["/_db/pg/pitr-base.tar", "/_db/pg/postgres.sql"]);
        s.kind = "full".into();
        a.repo.save_snapshot(&s).unwrap();
        super::super::insert_snapshot_row(&a.db(), &s, 0, 0).unwrap();
        let w = "/_pitr/pg/postgres/";
        commit(&a, &manifest("l0", 900, &[&format!("{w}0A")])).unwrap(); // before the base
        commit(&a, &manifest("l1", 1100, &[&format!("{w}01"), &format!("{w}02.partial")])).unwrap();
        commit(&a, &manifest("l2", 1200, &[&format!("{w}02"), &format!("{w}03.partial")])).unwrap();
        commit(&a, &manifest("l3", 1300, &[&format!("{w}03.partial")])).unwrap();
        commit(&a, &manifest("l4", 1400, &[&format!("{w}04.partial")])).unwrap();
        // a later restore point without a base (only bounds the logs)
        let mut s2 = manifest("b2", 1250, &["/etc/x"]);
        s2.kind = "incremental".into();
        a.repo.save_snapshot(&s2).unwrap();
        super::super::insert_snapshot_row(&a.db(), &s2, 0, 0).unwrap();
        let p = plan(&a, "h", "pg", 1150).unwrap();
        assert_eq!(p.engine, "postgres");
        assert_eq!(p.base, ("b1".into(), "/_db/pg/pitr-base.tar".into()));
        // l2 ends after the target but may hold nothing after it: l3 (first upload after the
        // next restore point started) comes too, l4 does not
        assert_eq!(
            p.logs,
            [
                ("l1".to_string(), format!("{w}01")),
                ("l2".into(), format!("{w}02")),
                ("l3".into(), format!("{w}03.partial"))
            ]
        );
        assert!(plan(&a, "h", "pg", 999).is_err(), "before the first base");
        let e = plan(&a, "h", "pg", 5000).unwrap_err().to_string();
        assert!(e.contains("reach only until"), "{e}");
        assert!(plan(&a, "h", "other", 1150).is_err());
        assert_eq!(ranges(&a, "h").unwrap()[0]["until"], 1400);
        // retention: logs before the oldest restore point go
        assert_eq!(prune(&a, "h").unwrap(), 1);
        assert_eq!(a.repo.list_logs("h").unwrap(), ["l1", "l2", "l3", "l4"]);
    }
}
