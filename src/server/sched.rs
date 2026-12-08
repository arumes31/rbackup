//! Scheduler, retention, maintenance (GC + verification + test restores), health alerts, mail.

use super::{App, db};
use crate::clock;
use anyhow::{Result, bail};
use rand::seq::SliceRandom;
use rusqlite::{OptionalExtension, params};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub async fn run(app: Arc<App>) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
    loop {
        tick.tick().await;
        let a = app.clone();
        let alerts = tokio::task::spawn_blocking(move || tick_once(&a)).await;
        match alerts {
            Ok(Ok(list)) => {
                for (k, s, b) in list {
                    alert(&app, &k, &s, &b).await;
                }
            }
            Ok(Err(e)) => eprintln!("scheduler: {e:#}"),
            Err(e) => eprintln!("scheduler panicked: {e}"),
        }
    }
}

/// Deterministic 0..15 min start offset so hosts do not all start at once.
fn jitter(host: &str) -> i64 {
    (blake3::hash(host.as_bytes()).as_bytes()[0] as i64 * 900) / 256
}

/// Today's start of a host's backup: its schedule plus the jitter, but never past the day's
/// last minute: a start after midnight belongs to tomorrow, where it moves again (never runs).
fn start_time(local: &jiff::ZonedDateTime, hm: (i8, i8), host: &str) -> Option<i64> {
    let start = clock::at(local, hm)? + jitter(host);
    Some(clock::at(local, (23, 59)).map_or(start, |last| start.min(last)))
}

type Alerts = Vec<(String, String, String)>;

fn tick_once(app: &Arc<App>) -> Result<Alerts> {
    let mut alerts = vec![];
    let now = db::now();
    let (maintenance_due, day_key) = {
        let c = app.db();
        let def_tz = db::setting(&c, "tz");
        let retry_until = clock::parse_hm(&db::setting(&c, "retry_until")).unwrap_or((9, 0));
        // 1. Daily schedule.
        let hosts: Vec<(String, String, String, i64, i64)> = c
            .prepare("SELECT name, schedule, tz, full_day, paused FROM hosts WHERE agent_key_hash IS NOT NULL")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<Result<_, _>>()?;
        for (name, schedule, tz, full_day, paused) in &hosts {
            if *paused != 0 || schedule.trim().is_empty() {
                continue;
            }
            let local = clock::now_in(&clock::tz(tz, &def_tz));
            let Some(t) = clock::parse_hm(schedule) else {
                continue;
            };
            let Some(start) = start_time(&local, t, name) else {
                continue;
            };
            let day = local.date().to_string();
            if now < start {
                continue;
            }
            let exists: Option<i64> = c
                .query_row(
                    "SELECT id FROM jobs WHERE host=?1 AND kind='backup' AND sched_day=?2",
                    params![name, day],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_some() {
                continue;
            }
            let mut deadline = clock::at(&local, retry_until).unwrap_or(start + 4 * 3600);
            if deadline <= start {
                deadline = start + 4 * 3600;
            }
            if now > deadline {
                continue; // schedule was changed to a time already past the retry window
            }
            let has_snap: i64 = c.query_row("SELECT count(*) FROM snapshots WHERE host=?1", [name], |r| r.get(0))?;
            let full = has_snap == 0 || local.weekday().to_sunday_zero_offset() as i64 == *full_day;
            db::create_job(
                &c,
                name,
                "backup",
                &serde_json::json!({"full": full, "scheduled": true}),
                "scheduler",
                Some(deadline),
                Some(&day),
            )?;
        }
        // Point-in-time recovery: transaction log uploads every few minutes.
        super::pitr::schedule(&c, now)?;
        // 2. Missed: still queued after the retry window (agent offline).
        let missed: Vec<(i64, String)> = c
            .prepare("SELECT id, host FROM jobs WHERE status='queued' AND deadline IS NOT NULL AND deadline < ?1")?
            .query_map([now], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (id, host) in missed {
            c.execute(
                "UPDATE jobs SET status='missed', error='agent did not pick up the job before the retry deadline', finished=?1 WHERE id=?2",
                params![now, id],
            )?;
            alerts.push((
                format!("job:{id}"),
                format!("[rbackup] backup MISSED on {host}"),
                format!("Job {id}: the agent on {host} was offline for the whole backup window."),
            ));
        }
        // 3. Stale: running agent jobs without any sign of life for 30 minutes.
        let stale: Vec<(i64, String, String)> = c
            .prepare(
                "SELECT id, host, kind FROM jobs WHERE status='running' AND kind NOT IN ('maintenance','verify','copy','export') AND last_update < ?1",
            )?
            .query_map([now - 1800], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        for (id, host, kind) in stale {
            c.execute(
                "UPDATE jobs SET status='failed', error='no progress from agent for 30 minutes', finished=?1 WHERE id=?2",
                params![now, id],
            )?;
            alerts.push((
                format!("job:{id}"),
                format!("[rbackup] {kind} FAILED on {host}"),
                format!("Job {id}: agent stopped reporting progress."),
            ));
        }
        // 4. Health: stale backups, offline agents, disk space.
        for (name, _, _, _, paused) in &hosts {
            if *paused != 0 {
                continue;
            }
            let last_ok: Option<i64> = c
                .query_row("SELECT max(finished) FROM snapshots WHERE host=?1", [name], |r| r.get(0))
                .optional()?
                .flatten();
            let created: i64 = c.query_row("SELECT coalesce(created, 0) FROM hosts WHERE name=?1", [name], |r| r.get(0))?;
            if last_ok.unwrap_or(created) < now - 26 * 3600 && created < now - 26 * 3600 {
                alerts.push((
                    format!("stale:{name}"),
                    format!("[rbackup] no successful backup of {name} for over 26 hours"),
                    "Check the dashboard and the job log.".into(),
                ));
            }
        }
        let free = app.free_bytes();
        let warn: u64 = db::setting(&c, "warn_free_gb").parse().unwrap_or(15);
        if free < warn << 30 {
            alerts.push((
                "disk".into(),
                "[rbackup] backup disk low on space".into(),
                format!("Only {:.1} GB free on the backup disk.", free as f64 / (1u64 << 30) as f64),
            ));
        }
        // 5. Daily maintenance after today's backups are done.
        let local = clock::now_in(&clock::tz("", &def_tz));
        let day_key = local.date().to_string();
        let done = db::setting(&c, "maintenance_day") == day_key;
        let active: i64 = c.query_row(
            // queued jobs without a deadline (started by hand for an offline agent) would wait
            // forever and must not block maintenance
            "SELECT count(*) FROM jobs WHERE kind='backup' AND (status='running' OR (status='queued' AND deadline IS NOT NULL))",
            [],
            |r| r.get(0),
        )?;
        let earliest = hosts.iter().filter_map(|h| clock::parse_hm(&h.1)).min().unwrap_or((5, 0));
        let minute_of_day = local.hour() as i32 * 60 + local.minute() as i32;
        let after = minute_of_day > earliest.0 as i32 * 60 + earliest.1 as i32 + 30;
        (!done && active == 0 && after && local.hour() < 23, day_key)
    };
    if maintenance_due {
        let local = clock::now_in(&clock::tz("", &db::setting(&app.db(), "tz")));
        let full_verify = local.day() == 1;
        let test_restore = local.weekday() == jiff::civil::Weekday::Sunday;
        // the day counts as done only once a run starts: one refused (another run, a migration) retries
        if let Some(job) = start_maintenance(app, full_verify, test_restore, "scheduler")? {
            // not `?`: returning here would leave the reserved job running and block every later run
            if let Err(e) = db::set_setting(&app.db(), "maintenance_day", &day_key) {
                eprintln!("maintenance: cannot record the day: {e:#}");
            }
            alerts.extend(maintenance(app, job, full_verify, test_restore));
            // copies run after GC, so they do not send data that is about to be collected
            super::copy::start_all(app);
        }
    }
    Ok(alerts)
}

/// Delete the oldest unprotected snapshots beyond the host's retention.
pub fn prune_host(app: &Arc<App>, host: &str) -> Result<Vec<String>> {
    #[allow(clippy::type_complexity)]
    let (retention, gfs, tz, snaps): (i64, Option<super::policy::Gfs>, jiff::tz::TimeZone, Vec<(String, i64, i64)>) = {
        let c = app.db();
        let (r, gfs, tz): (i64, String, String) = c
            .query_row("SELECT retention, gfs, tz FROM hosts WHERE name=?1", [host], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?
            .unwrap_or((14, String::new(), String::new()));
        let tz = clock::tz(&tz, &db::setting(&c, "tz"));
        let s = c
            .prepare("SELECT id, protected, coalesce(finished, started, 0) FROM snapshots WHERE host=?1 ORDER BY id")?
            .query_map([host], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<Vec<(String, i64, i64)>, _>>()?;
        (r.max(1), super::policy::Gfs::parse(&gfs), tz, s)
    };
    // GFS keeps the newest restore point of each recent day/week/month/year on top.
    let by_time: Vec<(String, i64)> = snaps.iter().map(|(id, _, f)| (id.clone(), *f)).collect();
    let gfs_keep = gfs.map(|g| g.keep(&by_time, &tz)).unwrap_or_default();
    let finished: HashMap<&str, i64> = snaps.iter().map(|(id, _, f)| (id.as_str(), *f)).collect();
    let snaps: Vec<(String, i64)> = snaps.iter().map(|(id, p, _)| (id.clone(), *p)).collect();
    let now = db::now();
    let mut deleted = vec![];
    for id in to_prune(&snaps, retention) {
        if gfs_keep.contains(id.as_str()) {
            continue;
        }
        if locked_until(finished[id.as_str()], now).is_some() {
            continue; // kept until the retention lock expires; pruned by a later run
        }
        {
            // A restore of it, queued or running, keeps it. Checked, the manifest deleted and then
            // the row, all under the database lock, where restores are queued only for restore
            // points that have a row (a failed delete keeps the row, so a later run retries).
            let c = app.db();
            let used: i64 = c.query_row(
                "SELECT count(*) FROM jobs WHERE status IN ('queued','running') AND kind IN ('restore','dbrestore','pitrrestore')
                 AND json_extract(params, '$.src_host')=?1
                 AND coalesce(json_extract(params, '$.snapshot'), json_extract(params, '$.base[0]'))=?2",
                params![host, id],
                |r| r.get(0),
            )?;
            if used > 0 {
                continue;
            }
            app.repo.delete_snapshot(host, id)?;
            c.execute("DELETE FROM snapshots WHERE host=?1 AND id=?2", params![host, id])?;
        }
        app.forget_snapshot(host, id);
        deleted.push(id.clone());
    }
    let logs = super::pitr::prune(app, host)?;
    if logs > 0 {
        deleted.push(format!("{logs} log uploads older than the oldest restore point"));
    }
    Ok(deleted)
}

/// Retention lock: restore points younger than this many days cannot be deleted, neither by
/// retention nor by an admin, so a stolen admin login cannot wipe recent backups. Set on the
/// server only (`RBACKUP_RETENTION_LOCK_DAYS`, default 7, 0 = off), never through the UI.
pub fn retention_lock_days() -> i64 {
    std::env::var("RBACKUP_RETENTION_LOCK_DAYS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(7)
        .clamp(0, 3650)
}

/// When a restore point finished at `finished` may be deleted, if that is still in the future.
pub fn locked_until(finished: i64, now: i64) -> Option<i64> {
    let until = finished + retention_lock_days() * 86400;
    (until > now).then_some(until)
}

/// Oldest unprotected snapshots beyond `retention` (snaps sorted oldest first, with their
/// protected flag). The newest unprotected one (normally the backup that just finished) is
/// never pruned, even when protected restore points fill the retention.
fn to_prune(snaps: &[(String, i64)], retention: i64) -> Vec<&String> {
    let unprotected: Vec<&String> = snaps.iter().filter(|(_, p)| *p == 0).map(|(id, _)| id).collect();
    let excess = (snaps.len() as i64 - retention).max(0) as usize;
    let n = excess.min(unprotected.len().saturating_sub(1));
    unprotected.into_iter().take(n).collect()
}

fn dump_header_ok(path: &str, head: &[u8]) -> bool {
    let s = String::from_utf8_lossy(&head[..head.len().min(4096)]);
    if path.ends_with("/postgres.sql") {
        s.contains("PostgreSQL database")
    } else if path.ends_with("/mysql.sql") {
        s.contains("MySQL dump") || s.contains("MariaDB dump")
    } else if path.ends_with(".dump") {
        head.starts_with(b"PGDMP")
    } else if path.ends_with(".archive") {
        head.len() >= 4 && head[..4] == [0x6d, 0xe2, 0x99, 0x81]
    } else {
        !head.is_empty()
    }
}

/// Reserve a maintenance run: creates its job as running, or None while another run is
/// active (two GCs would rewrite the same packs). Checked and started under one database lock
/// so two callers cannot both pass.
pub fn start_maintenance(app: &App, full_verify: bool, test_restore: bool, user: &str) -> Result<Option<i64>> {
    let c = app.db();
    let running: i64 = c.query_row("SELECT count(*) FROM jobs WHERE kind='maintenance' AND status='running'", [], |r| {
        r.get(0)
    })?;
    // a migration (also one about to resume at startup) owns the repository until it ends
    if running > 0 || app.repo.format() == crate::repo::Format::Migrating {
        return Ok(None);
    }
    let job = db::create_job(
        &c,
        "-",
        "maintenance",
        &serde_json::json!({"full_verify": full_verify, "test_restore": test_restore}),
        user,
        None,
        None,
    )?;
    c.execute("UPDATE jobs SET status='running', started=?1 WHERE id=?2", params![db::now(), job])?;
    Ok(Some(job))
}

/// Jobs that read or write chunks; new ones wait in the queue while `gc_running` is set.
const CHUNK_JOBS: &str = "'backup','pitr','restore','dbrestore','pitrrestore'";

/// Runs `f` with the repository to itself: no job that reads or writes chunks running, no copy
/// or export (they hold `copy_lock`), no web download (`readers`); new ones wait meanwhile.
/// None when busy now.
pub fn exclusive<T>(app: &App, f: impl FnOnce() -> T) -> Option<T> {
    let _copy = app.copy_lock.try_lock().ok()?;
    if app.repo.format() == crate::repo::Format::Migrating {
        return None; // the migration owns the repository (and gc_running) until it ends
    }
    {
        // checked and set under the database lock, which dispatch holds while it starts a job
        let c = app.db();
        let sql = format!("SELECT count(*) FROM jobs WHERE kind IN ({CHUNK_JOBS}) AND status='running'");
        if c.query_row(&sql, [], |r| r.get::<_, i64>(0)).ok()? > 0 {
            return None;
        }
        app.gc_running.store(true, Ordering::SeqCst);
    }
    // downloads count themselves before they check gc_running: one side always sees the other
    if app.readers.load(Ordering::SeqCst) > 0 {
        app.gc_running.store(false, Ordering::SeqCst);
        return None;
    }
    let r = f();
    app.gc_running.store(false, Ordering::SeqCst);
    Some(r)
}

/// `exclusive`, retried every 30 s for up to an hour.
fn wait_exclusive<T>(app: &App, f: impl FnOnce() -> T) -> Option<T> {
    let mut f = Some(f);
    for _ in 0..120 {
        if let Some(r) = exclusive(app, || (f.take().expect("runs once"))()) {
            return Some(r);
        }
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
    None
}

/// Removes chunks verification found damaged and lists them as damaged, so the next backups
/// upload them again. Caller holds the repository exclusively.
fn remove_damaged(app: &App, job: i64, damaged: &[String]) {
    let mut removed = vec![];
    let mut lines = vec![];
    // checked again: when removal was deferred, a later run may have removed it and a backup
    // uploaded a good copy since, which must stay
    for h in damaged.iter().filter(|h| matches!(app.repo.check_chunk(h), Ok(Some(_)))) {
        match app.repo.remove_chunk(h) {
            Ok(()) => removed.push(h.clone()),
            Err(e) => lines.push(format!("PROBLEM: removing damaged chunk {h}: {e:#}")),
        }
    }
    db::record_bad_chunks(&app.db(), &removed, "failed verification");
    lines.push(format!(
        "{} damaged chunks removed; the next backups upload them again where the file still exists",
        removed.len()
    ));
    let _ = db::append_log(&app.db(), job, &lines);
}

/// Drops damaged-chunk records of chunks no restore point references any more: they never come
/// back (nothing uploads them), and while listed every backup downloads its whole parent.
fn forget_lost_chunks(app: &App) -> Result<usize> {
    let used = app.repo.referenced_chunks()?;
    let c = app.db();
    let listed: Vec<String> = c
        .prepare("SELECT hash FROM bad_chunks")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut n = 0;
    let is_used = |h: &str| crate::repo::key_of(h).is_none_or(|k| used.contains(&k));
    for h in listed.iter().filter(|h| !is_used(h)) {
        n += c.execute("DELETE FROM bad_chunks WHERE hash=?1", [h])?;
    }
    Ok(n)
}

/// GC, chunk verification and (optionally) test restores for a job from `start_maintenance`.
/// The job always ends: an error marks it failed, so it never blocks later runs.
pub fn maintenance(app: &Arc<App>, job: i64, full_verify: bool, test_restore: bool) -> Alerts {
    match run_maintenance(app, job, full_verify, test_restore) {
        Ok(alerts) => alerts,
        Err(e) => {
            let msg = format!("{e:#}");
            let _ = db::append_log(&app.db(), job, &[format!("PROBLEM: {msg}")]);
            let _ = app.db().execute(
                "UPDATE jobs SET status='failed', finished=?1, error=?2 WHERE id=?3",
                params![db::now(), msg, job],
            );
            vec![(format!("job:{job}"), "[rbackup] maintenance failed".into(), msg)]
        }
    }
}

fn run_maintenance(app: &Arc<App>, job: i64, full_verify: bool, test_restore: bool) -> Result<Alerts> {
    let log = |s: String| {
        let _ = db::append_log(&app.db(), job, &[s]);
    };
    let mut problems: Vec<String> = vec![];

    // Retention for every host (also catches retention changes made in the UI).
    let hosts: Vec<String> = app
        .db()
        .prepare("SELECT name FROM hosts")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for h in &hosts {
        match prune_host(app, h) {
            Ok(d) if !d.is_empty() => log(format!("pruned {h}: {}", d.join(", "))),
            Ok(_) => {}
            Err(e) => problems.push(format!("prune {h}: {e:#}")),
        }
    }

    match exclusive(app, || (app.repo.gc(), app.repo.repack_loose(), forget_lost_chunks(app))) {
        None => log("gc skipped: a backup, restore, copy or download is running".into()),
        Some((r, packed, forgotten)) => {
            match r {
                Ok((n, b)) => log(format!("gc: removed {n} unreferenced chunks ({} MiB)", b >> 20)),
                Err(e) => problems.push(format!("gc: {e:#}")),
            }
            match packed {
                Ok(0) => {}
                Ok(n) => log(format!("moved {n} small chunk files into packs")),
                Err(e) => problems.push(format!("repack: {e:#}")),
            }
            match forgotten {
                Ok(0) => {}
                Ok(n) => log(format!("{n} damaged chunks no restore point uses any more: no longer listed")),
                Err(e) => problems.push(format!("damaged chunk list: {e:#}")),
            }
        }
    }

    // Chunk verification: decrypt + re-hash a random sample (all on full_verify).
    let mut chunks = app.repo.all_chunks()?;
    let pct: usize = if full_verify {
        100
    } else {
        db::setting(&app.db(), "verify_percent").parse().unwrap_or(5)
    };
    chunks.shuffle(&mut rand::thread_rng());
    let n = (chunks.len() * pct).div_ceil(100);
    let mut damaged = vec![];
    for h in chunks.iter().take(n) {
        match app.repo.check_chunk(h) {
            Ok(None) => {}
            Ok(Some(why)) => {
                problems.push(format!("chunk {h}: {why}"));
                damaged.push(h.clone());
            }
            // a read error (I/O, too many open files) proves nothing about the data: kept
            Err(e) => problems.push(format!("chunk {h} could not be read: {e:#} (kept; checked again next time)")),
        }
    }
    // listed at once, so a removal deferred past a restart is not forgotten: listed chunks still
    // stored and still damaged are removed by this or a later run (pending from earlier ones too)
    db::record_bad_chunks(&app.db(), &damaged, "failed verification");
    let listed: Vec<String> = app
        .db()
        .prepare("SELECT hash FROM bad_chunks")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for h in listed {
        if !damaged.contains(&h) && app.repo.has_chunk(&h) && matches!(app.repo.check_chunk(&h), Ok(Some(_))) {
            damaged.push(h);
        }
    }
    let bad = damaged.len();
    if !damaged.is_empty() {
        // removed only with the repository to ourselves (a backup may just have been told a chunk
        // exists); when busy, a background thread retries, so the scheduler is not held up
        let a = app.clone();
        let d = damaged.clone();
        if exclusive(app, || remove_damaged(&a, job, &d)).is_none() {
            log(format!("{bad} damaged chunks are removed as soon as no job uses the repository"));
            let a = app.clone();
            std::thread::spawn(move || {
                // after this maintenance run: its test restores read chunks too
                let running = |a: &App| {
                    a.db()
                        .query_row("SELECT status='running' FROM jobs WHERE id=?1", [job], |r| r.get(0))
                        .unwrap_or(false)
                };
                while running(&a) {
                    std::thread::sleep(std::time::Duration::from_secs(30));
                }
                if wait_exclusive(&a, || remove_damaged(&a, job, &damaged)).is_none() {
                    let msg = format!(
                        "PROBLEM: {bad} damaged chunks not removed: jobs kept running for an hour; the next maintenance run removes them"
                    );
                    let _ = db::append_log(&a.db(), job, &[msg]);
                }
            });
        }
    }
    log(format!("verify: checked {n} of {} chunks ({pct}%), {bad} bad", chunks.len()));
    let (packs, packed) = app.repo.pack_stats();
    log(format!("{packed} chunks stored in {packs} packs"));
    let size = app.repo.size();
    db::set_setting(&app.db(), "repo_size", &size.to_string())?;
    // One sample per day for the disk forecast.
    app.db().execute(
        "INSERT OR REPLACE INTO stats(day, ts, repo, free) VALUES (?1, ?2, ?3, ?4)",
        params![clock::utc("%Y-%m-%d").to_string(), db::now(), size as i64, app.free_bytes() as i64],
    )?;
    db::set_setting(
        &app.db(),
        "last_verify",
        &serde_json::json!({"ts": db::now(), "checked": n, "total": chunks.len(), "bad": bad}).to_string(),
    )?;

    // SQLite upkeep; VACUUM only with the monthly full verification (it rewrites the whole file).
    // separate statement: a guard in the match scrutinee would live through the arms (log locks too)
    let upkeep = db::optimize(&app.db(), full_verify);
    match upkeep {
        Ok((a, b)) => log(format!(
            "database: analyzed{} ({} KiB -> {} KiB)",
            if full_verify { ", vacuumed" } else { "" },
            a >> 10,
            b >> 10
        )),
        Err(e) => problems.push(format!("database upkeep: {e:#}")),
    }

    if test_restore {
        for h in &hosts {
            let last: Option<String> = app
                .db()
                .query_row("SELECT id FROM snapshots WHERE host=?1 ORDER BY id DESC LIMIT 1", [h], |r| r.get(0))
                .optional()?;
            let Some(id) = last else { continue };
            let res = test_restore_snapshot(app, h, &id);
            let verdict = match &res {
                Ok(msg) => {
                    log(format!("test restore {h}/{id}: ok ({msg})"));
                    format!("ok {}: {msg}", clock::utc("%Y-%m-%d"))
                }
                Err(e) => {
                    problems.push(format!("test restore {h}/{id}: {e:#}"));
                    format!("FAILED {}: {e:#}", clock::utc("%Y-%m-%d"))
                }
            };
            app.db()
                .execute("UPDATE snapshots SET verify=?1 WHERE host=?2 AND id=?3", params![verdict, h, id])?;
        }
    }

    for p in &problems {
        log(format!("PROBLEM: {p}"));
    }
    let status = if problems.is_empty() { "success" } else { "failed" };
    app.db().execute(
        "UPDATE jobs SET status=?1, finished=?2, error=?3, result=?4 WHERE id=?5",
        params![
            status,
            db::now(),
            problems.first().cloned().unwrap_or_default(),
            serde_json::json!({"problems": problems.len(), "verified": n, "bad": bad}).to_string(),
            job
        ],
    )?;
    Ok(if problems.is_empty() {
        vec![]
    } else {
        vec![(
            format!("job:{job}"),
            "[rbackup] maintenance/verification found problems".into(),
            problems.join("\n"),
        )]
    })
}

/// Restore a sample of files and every DB dump into memory and check them against the manifest.
pub fn test_restore_snapshot(app: &Arc<App>, host: &str, id: &str) -> Result<String> {
    let s = app.snapshot(host, id)?;
    let mut files: Vec<&crate::repo::Entry> = s
        .entries
        .iter()
        .filter(|e| e.kind == 'f' && e.size > 0 && !e.path.starts_with("/_db/"))
        .collect();
    files.shuffle(&mut rand::thread_rng());
    let mut n = 0;
    for e in files.iter().take(25) {
        crate::repo::restore_file(&app.repo, e, &mut std::io::sink())?;
        n += 1;
    }
    let dumps: Vec<&crate::repo::Entry> = s.entries.iter().filter(|e| e.path.starts_with("/_db/")).collect();
    for d in &dumps {
        let mut head = vec![];
        if let Some(first) = d.chunks.first() {
            head = app.repo.get_chunk(first)?;
        }
        crate::repo::restore_file(&app.repo, d, &mut std::io::sink())?;
        if !dump_header_ok(&d.path, &head) {
            bail!("{} does not look like a valid dump", d.path);
        }
    }
    Ok(format!("{n} files and {} DB dumps restored and hash-verified", dumps.len()))
}

/// Days until the backup disk is full, from the free space of the last 30 daily samples
/// (least-squares slope). None while there are fewer than 3 samples or space is not shrinking.
pub fn forecast(samples: &[(i64, i64)]) -> serde_json::Value {
    let n = samples.len() as f64;
    if samples.len() < 3 {
        return serde_json::json!({"samples": samples.len()});
    }
    let mx = samples.iter().map(|s| s.0 as f64).sum::<f64>() / n;
    let my = samples.iter().map(|s| s.1 as f64).sum::<f64>() / n;
    let (mut sxy, mut sxx) = (0.0, 0.0);
    for (x, y) in samples {
        sxy += (*x as f64 - mx) * (*y as f64 - my);
        sxx += (*x as f64 - mx).powi(2);
    }
    let per_day = if sxx > 0.0 { sxy / sxx * 86400.0 } else { 0.0 }; // bytes of free space per day
    let free = samples.last().map(|s| s.1).unwrap_or(0) as f64;
    let days = (per_day < 0.0).then(|| (free / -per_day).floor() as i64);
    serde_json::json!({"samples": samples.len(), "free_change_per_day": per_day as i64, "days_until_full": days})
}

pub fn forecast_from_db(c: &rusqlite::Connection) -> serde_json::Value {
    let rows: Vec<(i64, i64)> = c
        .prepare("SELECT ts, free FROM stats ORDER BY day DESC LIMIT 30")
        .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
        .unwrap_or_default();
    let mut rows = rows;
    rows.reverse();
    forecast(&rows)
}

/// Record an alert (once per key and day) and mail it when SMTP is configured.
pub async fn alert(app: &Arc<App>, key: &str, subject: &str, body: &str) {
    let day = clock::utc("%Y-%m-%d").to_string();
    let inserted = app
        .db()
        .execute(
            "INSERT OR IGNORE INTO alerts(ts, key, day, subject, body, mailed) VALUES (?1, ?2, ?3, ?4, ?5, '')",
            params![db::now(), key, day, subject, body],
        )
        .unwrap_or(0);
    if inserted == 0 {
        return;
    }
    eprintln!("ALERT {subject}");
    let a = app.clone();
    let (s, b, k) = (subject.to_string(), body.to_string(), key.to_string());
    let res = tokio::task::spawn_blocking(move || send_mail(&a, &s, &b)).await;
    let status = match res {
        Ok(Ok(true)) => "sent".to_string(),
        Ok(Ok(false)) => "smtp not configured".to_string(),
        Ok(Err(e)) => format!("error: {e:#}"),
        Err(e) => format!("error: {e}"),
    };
    let _ = app
        .db()
        .execute("UPDATE alerts SET mailed=?1 WHERE key=?2 AND day=?3", params![status, k, day]);
}

pub fn send_mail(app: &App, subject: &str, body: &str) -> Result<bool> {
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::{Message, SmtpTransport, Transport};
    let (host, port, user, pass, from, to, tls) = {
        let c = app.db();
        (
            db::setting(&c, "smtp_host"),
            db::setting(&c, "smtp_port").parse::<u16>().unwrap_or(587),
            db::setting(&c, "smtp_user"),
            db::setting(&c, "smtp_pass"),
            db::setting(&c, "smtp_from"),
            db::setting(&c, "smtp_to"),
            db::setting(&c, "smtp_tls"),
        )
    };
    if host.is_empty() || to.is_empty() || from.is_empty() {
        return Ok(false);
    }
    let mut msg = Message::builder().from(from.parse()?).subject(subject);
    for t in to.split([',', ';']).map(str::trim).filter(|t| !t.is_empty()) {
        msg = msg.to(t.parse()?);
    }
    let msg = msg.body(body.to_string())?;
    let mut b = match tls.as_str() {
        "tls" => SmtpTransport::relay(&host)?,
        "none" => SmtpTransport::builder_dangerous(&host),
        _ => SmtpTransport::starttls_relay(&host)?,
    }
    .port(port)
    .timeout(Some(std::time::Duration::from_secs(30)));
    if !user.is_empty() {
        b = b.credentials(Credentials::new(user, pass));
    }
    b.build().send(&msg)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_schedule_still_starts_the_same_day() {
        let tz = jiff::tz::TimeZone::get("Europe/Berlin").unwrap();
        let day = tz.to_zoned_datetime(jiff::civil::date(2026, 12, 6).at(23, 55, 0, 0)).unwrap();
        let host = (0..200).map(|i| format!("h{i}")).find(|h| jitter(h) >= 600).unwrap();
        let start = start_time(&day, (23, 50), &host).unwrap();
        assert_eq!(start, clock::at(&day, (23, 59)).unwrap(), "capped at the day's last minute");
        assert!(day.timestamp().as_second() >= start - 240, "due within the same day");
        let early = start_time(&day, (5, 0), &host).unwrap();
        assert_eq!(early, clock::at(&day, (5, 0)).unwrap() + jitter(&host));
    }

    #[test]
    fn jitter_in_range() {
        for h in ["a", "web-01", "db-eu-2", "x".repeat(60).as_str()] {
            let j = jitter(h);
            assert!((0..900).contains(&j));
        }
    }

    #[test]
    fn retention() {
        let s = |v: &[(u8, i64)]| v.iter().map(|(i, p)| (format!("s{i}"), *p)).collect::<Vec<_>>();
        // plain: the oldest beyond the limit go
        assert_eq!(to_prune(&s(&[(1, 0), (2, 0), (3, 0)]), 2), ["s1"]);
        // protected ones count but are kept
        assert_eq!(to_prune(&s(&[(1, 1), (2, 0), (3, 0)]), 2), ["s2"]);
        // protected ones fill the retention: the new backup stays
        assert!(to_prune(&s(&[(1, 1), (2, 1), (3, 0)]), 2).is_empty());
        assert_eq!(to_prune(&s(&[(1, 1), (2, 0), (3, 1), (4, 0)]), 2), ["s2"]);
        assert!(to_prune(&s(&[(1, 0)]), 1).is_empty());
    }

    #[test]
    fn retention_lock() {
        // default 7 days (the variable is only set by the integration test's server)
        let now = 1_000_000_000;
        assert_eq!(retention_lock_days(), 7);
        assert_eq!(locked_until(now - 86400, now), Some(now + 6 * 86400));
        assert_eq!(locked_until(now - 7 * 86400, now), None);
        assert_eq!(locked_until(0, now), None);
    }

    #[test]
    fn disk_forecast() {
        let day = 86400;
        // 10 GB free, shrinking by 1 GB a day
        let s: Vec<(i64, i64)> = (0..5).map(|i| (i * day, (14 - i) << 30)).collect();
        let f = forecast(&s);
        assert_eq!(f["days_until_full"], 10);
        assert_eq!(f["free_change_per_day"].as_i64().unwrap() >> 20, -1024);
        let growing: Vec<(i64, i64)> = (0..5).map(|i| (i * day, (10 + i) << 30)).collect();
        assert!(forecast(&growing)["days_until_full"].is_null());
        assert!(forecast(&s[..2])["days_until_full"].is_null());
    }

    #[test]
    fn dump_headers() {
        assert!(dump_header_ok("/_db/x/postgres/app.dump", b"PGDMP"));
        assert!(!dump_header_ok("/_db/x/postgres/app.dump", b"-- SQL"));
        assert!(dump_header_ok("/_db/x/postgres.sql", b"--\n-- PostgreSQL database cluster dump\n"));
        assert!(dump_header_ok("/_db/x/mysql.sql", b"-- MariaDB dump 10.19"));
        assert!(!dump_header_ok("/_db/x/mysql.sql", b"ERROR 1045"));
    }
}
