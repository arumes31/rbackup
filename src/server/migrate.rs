//! One-time migration of a format 1 repository (plain BLAKE3 chunk ids, which reveal whether a
//! known file is stored) to keyed chunk ids (format 2).
//!
//! Resumable at every step: each chunk is stored again under its new id and made durable
//! before its row in `chunk_map` is committed; manifests are then rewritten one at a time
//! (each records `keyed`). Old chunks stay until the final GC, so a crash or restart simply
//! continues (the server resumes a migration at startup). Backups and restores wait in the
//! queue while it runs.

use super::{App, db, sched};
use crate::repo::{ChunkIds, Format, Snapshot, hash_hex, key_of};
use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Map rows committed per transaction (after one repo sync).
const BATCH: usize = 2000;

/// Reserve the run (refused while maintenance runs) and start it in the background.
pub fn start(app: &Arc<App>, user: &str) -> Result<i64> {
    if app.repo.format() == Format::Keyed {
        bail!("the repository already uses keyed chunk ids");
    }
    let job = {
        let c = app.db();
        let running: i64 = c.query_row("SELECT count(*) FROM jobs WHERE kind='maintenance' AND status='running'", [], |r| {
            r.get(0)
        })?;
        if running > 0 {
            bail!("maintenance is running; try again when it has finished");
        }
        // Old chunks stay until the end, so the new copies need about the repository's size.
        if app.repo.format() == Format::Plain {
            let need = app.repo.size() + (db::setting(&c, "min_free_gb").parse::<u64>().unwrap_or(5) << 30);
            let free = app.free_bytes();
            if free < need {
                bail!(
                    "not enough free space: the migration needs {} GiB free (repository size plus min_free_gb), {} GiB are free",
                    need >> 30,
                    free >> 30
                );
            }
        }
        let job = db::create_job(&c, "-", "maintenance", &serde_json::json!({"migrate": true}), user, None, None)?;
        c.execute("UPDATE jobs SET status='running', started=?1 WHERE id=?2", params![db::now(), job])?;
        db::audit(&c, user, "migrate-chunk-ids", "");
        job
    };
    let a = app.clone();
    tokio::spawn(async move {
        let a2 = a.clone();
        let r = tokio::task::spawn_blocking(move || run(&a2, job))
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("migration panicked: {e}")));
        a.gc_running.store(false, Ordering::SeqCst);
        let error = r.as_ref().err().map(|e| format!("{e:#}")).unwrap_or_default();
        if !error.is_empty() {
            let _ = db::append_log(&a.db(), job, &[format!("PROBLEM: {error}")]);
        }
        let _ = a.db().execute(
            "UPDATE jobs SET status=?1, finished=?2, error=?3 WHERE id=?4",
            params![if error.is_empty() { "success" } else { "failed" }, db::now(), error, job],
        );
        if !error.is_empty() {
            sched::alert(&a, &format!("job:{job}"), "[rbackup] chunk id migration failed", &error).await;
        }
    });
    Ok(job)
}

/// A read that failed may succeed a moment later (I/O hiccup): three tries, a second apart.
fn retry<T>(f: impl Fn() -> Result<T>) -> Result<T> {
    for _ in 0..2 {
        if let Ok(v) = f() {
            return Ok(v);
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    f()
}

fn run(app: &Arc<App>, job: i64) -> Result<()> {
    let log = |s: String| {
        let _ = db::append_log(&app.db(), job, &[s]);
    };
    if app.repo.format() == Format::Keyed {
        return Ok(());
    }
    // No backup is dispatched and no chunk accepted from here on; restores wait for Migrating.
    app.gc_running.store(true, Ordering::SeqCst);
    app.repo.set_format(Format::Migrating)?;
    // a chunk removal that took the repository just before (it clears gc_running when done)
    // finishes first; later ones see Migrating and keep out
    drop(app.copy_lock.lock().unwrap_or_else(|p| p.into_inner()));
    app.gc_running.store(true, Ordering::SeqCst);
    let mut waited = false;
    loop {
        let busy: i64 = app.db().query_row(
            "SELECT count(*) FROM jobs WHERE status='running' AND kind IN ('backup','restore','dbrestore','pitr','pitrrestore')",
            [],
            |r| r.get(0),
        )?;
        if busy == 0 {
            break;
        }
        if !waited {
            log(format!("waiting for {busy} running backups/restores to finish"));
            waited = true;
        }
        std::thread::sleep(std::time::Duration::from_secs(10));
    }
    app.db().execute_batch(
        "CREATE TABLE IF NOT EXISTS chunk_map(old BLOB PRIMARY KEY, new BLOB NOT NULL) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS chunk_map_new ON chunk_map(new);",
    )?;
    let ids = app.repo.chunk_ids();
    let ChunkIds::Keyed(_) = ids else {
        bail!("chunk ids are not keyed while migrating")
    };

    // 1. Every chunk again under its keyed id.
    let all = app.repo.all_chunks()?;
    log(format!("phase 1/3: re-storing {} chunks under keyed ids", all.len()));
    let (mut copied, mut skipped, mut damaged) = (0usize, 0usize, vec![]);
    let mut batch: Vec<([u8; 32], [u8; 32])> = vec![];
    let mut next_report = 10;
    let flush = |batch: &mut Vec<([u8; 32], [u8; 32])>| -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        app.repo.sync()?; // the new copies are durable before the map says they exist
        let mut c = app.db();
        let tx = c.transaction()?;
        for (o, n) in batch.iter() {
            tx.execute(
                "INSERT OR REPLACE INTO chunk_map(old, new) VALUES (?1, ?2)",
                params![&o[..], &n[..]],
            )?;
        }
        tx.commit()?;
        batch.clear();
        Ok(())
    };
    for (i, h) in all.iter().enumerate() {
        let Some(k) = key_of(h) else { continue };
        let known: bool = app
            .db()
            .query_row("SELECT 1 FROM chunk_map WHERE old=?1 OR new=?1 LIMIT 1", [&k[..]], |_| Ok(()))
            .optional()?
            .is_some();
        if known {
            skipped += 1;
            continue;
        }
        let z = match app.repo.get_chunk_compressed(h) {
            Ok(z) => z,
            Err(e) => {
                log(format!("chunk {h}: {e:#} (left out; the next backups upload it again)"));
                damaged.push(h.clone());
                continue;
            }
        };
        let plain = zstd::decode_all(&z[..])?;
        if hash_hex(&plain) != *h {
            if ids.of(&plain) != *h {
                log(format!("chunk {h}: content does not match its id (left out)"));
                damaged.push(h.clone());
            }
            continue; // already keyed
        }
        let new = ids.of(&plain);
        app.repo.put_chunk(&new, &z)?;
        batch.push((k, key_of(&new).expect("valid id")));
        copied += 1;
        if batch.len() >= BATCH {
            flush(&mut batch)?;
        }
        let pct = (i + 1) * 100 / all.len().max(1);
        if pct >= next_report {
            log(format!("phase 1/3: {pct}% ({} of {} chunks)", i + 1, all.len()));
            next_report = pct / 10 * 10 + 10;
        }
    }
    flush(&mut batch)?;
    db::record_bad_chunks(&app.db(), &damaged, "unreadable during the chunk id migration");
    log(format!(
        "phase 1/3 done: {copied} chunks re-stored, {skipped} already done, {} damaged",
        damaged.len()
    ));

    // 2. Manifests: map every chunk id; a manifest marked keyed is done.
    let (mut rewritten, mut unmapped) = (0usize, vec![]);
    let map_ids = |s: &mut Snapshot, unmapped: &mut Vec<String>| -> Result<()> {
        let c = app.db();
        let mut q = c.prepare_cached("SELECT new FROM chunk_map WHERE old=?1")?;
        for e in &mut s.entries {
            for ch in &mut e.chunks {
                let Some(k) = key_of(ch) else { continue };
                match q.query_row([&k[..]], |r| r.get::<_, Vec<u8>>(0)).optional()? {
                    Some(n) => *ch = hex::encode(n),
                    // missing before the migration: stays listed as damaged, so the
                    // next backup reads the file again and uploads it keyed
                    None => unmapped.push(ch.clone()),
                }
            }
        }
        s.keyed = true;
        Ok(())
    };
    // transaction logs (point-in-time recovery) first: they are not listed anywhere else
    // An unreadable manifest is retried, then listed; the format is only switched once all are
    // converted (see below).
    let mut unreadable = vec![];
    for host in app.repo.log_hosts()? {
        for id in app.repo.list_logs(&host)? {
            let mut s = match retry(|| app.repo.load_log(&host, &id)) {
                Ok(s) => s,
                Err(e) => {
                    unreadable.push(format!("pitr/{host}/{id}.snap: {e:#}"));
                    continue;
                }
            };
            if !s.keyed {
                map_ids(&mut s, &mut unmapped)?;
                app.repo.save_log(&s)?;
            }
        }
    }
    for host in app.repo.hosts()? {
        for id in app.repo.list_snapshots(&host)? {
            let mut s = match retry(|| app.repo.load_snapshot(&host, &id)) {
                Ok(s) => s,
                Err(e) => {
                    unreadable.push(format!("snapshots/{host}/{id}.snap: {e:#}"));
                    continue;
                }
            };
            if s.keyed {
                continue;
            }
            map_ids(&mut s, &mut unmapped)?;
            app.repo.save_snapshot(&s)?;
            app.forget_snapshot(&host, &id);
            rewritten += 1;
        }
    }
    // recorded before any stop below: the converted manifests are not visited again
    unmapped.sort();
    unmapped.dedup();
    db::record_bad_chunks(&app.db(), &unmapped, "missing during the chunk id migration");
    // Every other manifest is converted; switching the format now would strand these with plain
    // ids (and GC would take their chunks), so the migration stops here and can be resumed.
    if !unreadable.is_empty() {
        for u in &unreadable {
            log(format!("PROBLEM: unreadable manifest {u}"));
        }
        bail!(
            "{} manifests could not be read (listed in the log): move them out of the repository if they are damaged, then restart the server to finish the migration",
            unreadable.len()
        );
    }
    log(format!(
        "phase 2/3 done: {rewritten} restore points rewritten, {} referenced chunks were already missing",
        unmapped.len()
    ));

    // 3. Damaged-chunk records of old ids that were migrated are resolved; then the old chunks go.
    {
        let c = app.db();
        c.execute(
            "DELETE FROM bad_chunks WHERE EXISTS (SELECT 1 FROM chunk_map m WHERE lower(hex(m.old)) = bad_chunks.hash)",
            [],
        )?;
    }
    app.repo.set_format(Format::Keyed)?;
    // packs are rewritten: no copy may be listing them meanwhile
    let (n, bytes) = {
        let _copy = app.copy_lock.lock().unwrap_or_else(|p| p.into_inner());
        app.repo.gc()?
    };
    app.db().execute_batch("DROP TABLE IF EXISTS chunk_map;")?;
    log(format!(
        "phase 3/3 done: {n} old chunks removed ({} MiB); the repository uses keyed chunk ids",
        bytes >> 20
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::{Entry, Repo, Snapshot, restore_file};
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    fn app(dir: &std::path::Path) -> Arc<App> {
        Arc::new(App {
            db: Mutex::new(db::open(&dir.join("t.db")).unwrap()),
            repo: Arc::new(Repo::open(&dir.join("repo"), [9u8; 32]).unwrap()),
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

    fn file(path: &str, chunks: Vec<String>, whole: &[u8]) -> Entry {
        Entry {
            path: path.into(),
            kind: 'f',
            mode: 0o644,
            uid: 0,
            gid: 0,
            mtime: 0,
            ctime: 0,
            ino: 0,
            size: whole.len() as u64,
            target: None,
            chunks,
            hash: Some(hash_hex(whole)),
            sqlite: false,
            xattrs: vec![],
            sparse: false,
            wal: None,
        }
    }

    #[test]
    fn plain_repository_is_migrated_and_restorable() {
        let d = tempfile::tempdir().unwrap();
        // a format 1 repository: plain ids, one loose (incompressible) and one packed chunk
        std::fs::create_dir_all(d.path().join("repo")).unwrap();
        std::fs::write(d.path().join("repo/format"), "1\n").unwrap();
        let a = app(d.path());
        assert_eq!(a.repo.format(), Format::Plain);
        let big: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let small = b"small chunk".to_vec();
        for c in [&big, &small] {
            a.repo.put_chunk(&hash_hex(c), &zstd::encode_all(&c[..], 1).unwrap()).unwrap();
        }
        let s = Snapshot {
            id: "20260101T000000Z".into(),
            host: "h".into(),
            entries: vec![
                file("/big", vec![hash_hex(&big)], &big),
                file("/small", vec![hash_hex(&small)], &small),
                file("/lost", vec![hash_hex(b"never stored")], b"never stored"),
            ],
            ..Default::default()
        };
        a.repo.save_snapshot(&s).unwrap();

        run(&a, 1).unwrap();

        assert_eq!(a.repo.format(), Format::Keyed);
        assert_eq!(std::fs::read_to_string(d.path().join("repo/format")).unwrap().trim(), "2");
        let m = a.repo.load_snapshot("h", "20260101T000000Z").unwrap();
        assert!(m.keyed);
        let ids = a.repo.chunk_ids();
        assert_eq!(m.entries[0].chunks, [ids.of(&big)]);
        assert_eq!(m.entries[1].chunks, [ids.of(&small)]);
        // old plain chunks are gone, the files restore from the keyed ones
        assert!(!a.repo.has_chunk(&hash_hex(&big)) && !a.repo.has_chunk(&hash_hex(&small)));
        for (e, want) in m.entries[..2].iter().zip([&big, &small]) {
            let mut out = vec![];
            restore_file(&a.repo, e, &mut out).unwrap();
            assert_eq!(&out, want);
        }
        // a chunk missing before stays listed as damaged (the next backup re-reads the file)
        let bad: Vec<String> = a
            .db()
            .prepare("SELECT hash FROM bad_chunks")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(bad, [hash_hex(b"never stored")]);
        // plain ids are refused now
        assert!(
            a.repo
                .put_chunk(&hash_hex(&small), &zstd::encode_all(&small[..], 1).unwrap())
                .is_err()
        );
        // a second run finds nothing to do
        run(&a, 2).unwrap();
        assert_eq!(a.repo.load_snapshot("h", "20260101T000000Z").unwrap().entries, m.entries);
    }

    #[test]
    fn interrupted_migration_resumes() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("repo")).unwrap();
        std::fs::write(d.path().join("repo/format"), "1\n").unwrap();
        let a = app(d.path());
        let data = b"some data".to_vec();
        a.repo
            .put_chunk(&hash_hex(&data), &zstd::encode_all(&data[..], 1).unwrap())
            .unwrap();
        a.repo
            .save_snapshot(&Snapshot {
                id: "s1".into(),
                host: "h".into(),
                entries: vec![file("/f", vec![hash_hex(&data)], &data)],
                ..Default::default()
            })
            .unwrap();
        // as if the server stopped mid-way: format says migrating, both ids are valid
        a.repo.set_format(Format::Migrating).unwrap();
        drop(a);
        let a = app(d.path());
        assert_eq!(a.repo.format(), Format::Migrating);
        run(&a, 1).unwrap();
        let m = a.repo.load_snapshot("h", "s1").unwrap();
        let mut out = vec![];
        restore_file(&a.repo, &m.entries[0], &mut out).unwrap();
        assert_eq!(out, data);
    }
}
