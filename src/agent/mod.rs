//! rbackup agent: runs as root on each backed-up host, dials out to the server and
//! executes the closed set of commands in `proto::Command`.

mod backup;
mod client;
pub mod db;
mod fsx;
mod pitr;
mod report;
mod restore;
mod update;
mod upload;

use backup::*;
pub use client::*;
use report::*;
pub use restore::*;
pub use update::*;

use crate::plat;
use crate::proto::BackupJob;
use crate::proto::{Command, DbInfo, Enroll, EnrollReply, Finish, Health, Progress, ProgressReply};
use crate::repo::{ChunkIds, Entry, Snapshot};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use upload::Uploader;

#[cfg(unix)]
pub const CONFIG: &str = "/etc/rbackup/agent.json";
// shortcut: assumes ProgramData on C:, read %ProgramData% if a host has it elsewhere
#[cfg(windows)]
pub const CONFIG: &str = "C:/ProgramData/rbackup/agent.json";
/// Agent state (update probation, later caches). Excluded from backups.
#[cfg(unix)]
pub const STATE_DIR: &str = "/var/lib/rbackup";
#[cfg(windows)]
pub const STATE_DIR: &str = "C:/ProgramData/rbackup/state";

/// Backups should not slow down the services on the host: low CPU and lowest best-effort I/O priority,
/// inherited by every thread and child process (systemd sets the same; OpenRC does not).
fn lower_priority() {
    // SAFETY: plain syscalls on the calling process; failures only leave the default priority.
    #[cfg(unix)]
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS as _, 0, 10);
    }
    // ioprio_set(IOPRIO_WHO_PROCESS, self, IOPRIO_CLASS_BE << 13 | 7): lowest best-effort.
    // Not "idle": on a busy disk that could starve the walk while services are stopped.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::syscall(libc::SYS_ioprio_set, 1, 0, (2 << 13) | 7);
    }
}

/// `rbackup check`: what a new binary must manage before it replaces the running agent:
/// read the config and authenticate one poll.
pub fn check() -> Result<()> {
    let cfg = load_config()?;
    Client::new(&cfg.server, &cfg.key).poll(false, true)?;
    println!("ok");
    Ok(())
}

pub fn run_agent() -> Result<()> {
    let exe = std::env::current_exe()?;
    update_probation(&exe);
    lower_priority();
    let cfg = load_config()?;
    let c = Client::new(&cfg.server, &cfg.key);
    eprintln!("rbackup agent {} -> {}", env!("CARGO_PKG_VERSION"), cfg.server);
    let mut start = true;
    loop {
        let polled = c.poll(start, false);
        if polled.is_ok() {
            if start {
                confirm_update(&exe);
            }
            start = false;
        }
        match polled {
            Ok(Some(cmd)) => {
                let job = cmd.job();
                eprintln!("job {job}: {}", describe(&cmd));
                let mut rep = Reporter::new(&c, job);
                let res = execute(&c, &cmd, &mut rep);
                let fin = match res {
                    Ok(result) => Finish {
                        ok: true,
                        error: String::new(),
                        result,
                    },
                    Err(e) => {
                        eprintln!("job {job} failed: {e:#}");
                        Finish {
                            ok: false,
                            error: format!("{e:#}"),
                            result: serde_json::Value::Null,
                        }
                    }
                };
                rep.flush();
                if let Err(e) = c.post_json::<_, serde_json::Value>(&format!("/api/agent/job/{job}/finish"), &fin) {
                    eprintln!("report finish: {e:#}");
                }
                if matches!(cmd, Command::Update { .. }) && fin.ok {
                    eprintln!("updated, exiting for restart");
                    std::process::exit(0);
                }
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("poll: {e:#}");
                std::thread::sleep(Duration::from_secs(15));
            }
        }
    }
}

/// Command for the log, without secrets (the rotated key).
fn describe(cmd: &Command) -> String {
    let mut cmd = cmd.clone();
    match &mut cmd {
        Command::RotateKey { job, .. } => return format!("RotateKey {{ job: {job}, key: <redacted> }}"),
        Command::Backup(BackupJob { chunk_ids, .. })
        | Command::Restore { chunk_ids, .. }
        | Command::DbRestore { chunk_ids, .. }
        | Command::PitrUpload { chunk_ids, .. }
        | Command::PitrRestore { chunk_ids, .. }
            if !chunk_ids.is_empty() =>
        {
            *chunk_ids = "<keyed>".into()
        }
        _ => {}
    }
    format!("{cmd:?}")
}

fn execute(c: &Client, cmd: &Command, rep: &mut Reporter) -> Result<serde_json::Value> {
    match cmd {
        Command::Backup(b) => backup(c, b, rep),
        Command::Restore {
            job,
            target,
            overwrite,
            bwlimit_kbit,
            dry_run,
            no_meta,
            strip_acls,
            chunk_ids,
            resume,
        } => restore(
            c,
            *job,
            &RestoreOpts {
                target,
                overwrite,
                bwlimit_kbit: *bwlimit_kbit,
                dry_run: *dry_run,
                no_meta: *no_meta,
                strip_acls: *strip_acls,
                ids: ChunkIds::from_wire(chunk_ids)?,
                resume: *resume,
            },
            rep,
        ),
        Command::DbRestore {
            job,
            engine,
            container,
            database,
            table,
            chunk_ids,
        } => db_restore(c, *job, engine, container, database, table, ChunkIds::from_wire(chunk_ids)?, rep),
        Command::PitrUpload {
            job,
            snapshot_id,
            containers,
            chunk_ids,
        } => pitr::upload(c, *job, snapshot_id, containers, ChunkIds::from_wire(chunk_ids)?, rep),
        Command::PitrRestore {
            job,
            engine,
            target,
            time,
            chunk_ids,
        } => pitr::restore(c, *job, engine, target, *time, ChunkIds::from_wire(chunk_ids)?, rep),
        Command::Detect { .. } => {
            let ctrs = db::containers();
            Ok(serde_json::json!({
                "dbs": db::detect(&ctrs),
                "containers": ctrs.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
                "version": env!("CARGO_PKG_VERSION"),
            }))
        }
        Command::Update { .. } => self_update(c, rep),
        Command::RotateKey { key, .. } => {
            if key.len() < 32 {
                bail!("rotated key too short");
            }
            let mut cfg = load_config()?;
            cfg.key = key.clone();
            save_config(&cfg)?;
            // The finish report already uses the new key; the server then retires the old one.
            c.set_key(key);
            rep.log("agent key rotated");
            Ok(serde_json::json!({"rotated": true}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes() {
        let ex = Excludes::new(["/proc".to_string(), "/var/lib/docker/overlay2/".into(), "*.tmp".into()]);
        assert!(ex.matches("/proc"));
        assert!(ex.matches("/proc/1/maps"));
        assert!(!ex.matches("/processes"));
        assert!(ex.matches("/var/lib/docker/overlay2/abc"));
        assert!(!ex.matches("/var/lib/docker/volumes"));
        assert!(ex.matches("/home/x/a.tmp"));
        let ex = Excludes::new(["/mnt".to_string(), "/mnt/usb1/cache".into(), "/proc".into()]);
        let sub = ex.for_include("/mnt/usb1");
        assert!(!sub.matches("/mnt/usb1"));
        assert!(!sub.matches("/mnt/usb1/other"));
        assert!(sub.matches("/mnt/usb1/cache/x"));
        assert!(ex.for_include("/").matches("/mnt/usb1"));
        // an include of "/" overrides an exclude of "/"
        assert!(!Excludes::new(["/".to_string()]).for_include("/").matches("/etc"));
    }

    #[test]
    fn resume_recognizes_finished_files() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f");
        fs::write(&p, b"hello").unwrap();
        let mut e = meta_entry("/f", &fs::metadata(&p).unwrap(), 'f');
        e.mtime = 1_700_000_000_123_456_789;
        assert!(!already_restored(&p, &e), "mtime not set yet: an unfinished file");
        let f = fs::File::options().write(true).open(&p).unwrap();
        set_meta(&p, Some(&f), &e, false, false);
        assert!(already_restored(&p, &e));
        e.size = 6;
        assert!(!already_restored(&p, &e));
        assert!(!already_restored(&d.path().join("missing"), &e));
        #[cfg(unix)] // Windows: creating symlinks needs a privilege
        {
            plat::symlink("target", d.path().join("l")).unwrap();
            let mut l = e.clone();
            l.kind = 'l';
            l.target = Some("target".into());
            assert!(already_restored(&d.path().join("l"), &l));
            l.target = Some("other".into());
            assert!(!already_restored(&d.path().join("l"), &l));
        }
    }

    #[test]
    fn binlog_positions() {
        let maria = "-- MariaDB dump
--
-- CHANGE MASTER TO MASTER_LOG_FILE='binlog.000002', MASTER_LOG_POS=325;
";
        assert_eq!(pitr::binlog_position(maria), Some(("binlog.000002".into(), 325)));
        let mysql = "-- CHANGE REPLICATION SOURCE TO SOURCE_LOG_FILE='mysql-bin.000010', SOURCE_LOG_POS=157;";
        assert_eq!(pitr::binlog_position(mysql), Some(("mysql-bin.000010".into(), 157)));
        assert_eq!(
            pitr::binlog_position(
                "-- no position here
CREATE TABLE t (x int);"
            ),
            None
        );
    }

    #[test]
    fn load_progress_reports() {
        let seen = std::sync::Mutex::new(vec![]);
        let mut w = LoadProgress::new(Vec::new(), 10, |s| seen.lock().unwrap().push(s));
        w.write_all(b"12345").unwrap();
        w.write_all(b"67890").unwrap();
        let v = seen.lock().unwrap();
        assert_eq!(v.first().unwrap(), "loading: 0 of 0 MiB");
        assert!(v.last().unwrap().contains("(100.0%)"), "{v:?}");
    }

    #[test]
    fn ignore_patterns() {
        for (p, s, want) in [
            ("*.tmp", "a.tmp", true),
            ("*.tmp", "a.tmpx", false),
            ("*~", "notes.txt~", true),
            (".#*", ".#lock", true),
            ("~$*", "~$report.docx", true),
            ("?.swp", "a.swp", true),
            ("?.swp", "ab.swp", false),
            ("*a*b*c", "xxaybbzc", true),
            ("*a*b*c", "xxaybbz", false),
            ("", "", true),
            ("*", "", true),
        ] {
            assert_eq!(glob(p.as_bytes(), s.as_bytes()), want, "{p} {s}");
        }
        let ex = Excludes::new(["/proc".to_string()]).with_ignore(&["*.tmp".into(), "/home/*/.cache".into(), " ".into()]);
        assert!(ex.matches("/srv/x/build.tmp"));
        assert!(ex.matches("/home/ann/.cache"));
        assert!(!ex.matches("/srv/.cache")); // path patterns only match where they say
        assert!(!ex.matches("/home/ann/notes.txt"));
        // ignore patterns survive for_include
        assert!(ex.for_include("/srv").matches("/srv/a.tmp"));
    }

    #[test]
    fn binary_signatures() {
        use ed25519_dalek::Signer;
        let k = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        let pk = hex::encode(k.verifying_key().as_bytes());
        let bin = b"agent binary".repeat(1000);
        let sig = hex::encode(k.sign(&bin).to_bytes());
        verify_binary(&pk, &bin, &sig).unwrap();
        let mut bad = bin.clone();
        bad[5] ^= 1;
        assert!(verify_binary(&pk, &bad, &sig).is_err());
        let other = hex::encode(ed25519_dalek::SigningKey::from_bytes(&[1u8; 32]).verifying_key().as_bytes());
        assert!(verify_binary(&other, &bin, &sig).is_err());
        assert!(verify_binary(&pk, &bin, "zz").is_err());
    }

    #[test]
    fn unchanged_sqlite_is_reused_until_its_wal_changes() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("app.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES (1);")
            .unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(60);
        for p in [db.clone(), d.path().join("app.db-wal")] {
            fs::File::options().write(true).open(&p).unwrap().set_modified(old).unwrap();
        }
        let m = fs::metadata(&db).unwrap();
        let mut prev = meta_entry("/app.db", &m, 'f');
        prev.sqlite = true;
        prev.chunks = vec!["x".repeat(64)];
        prev.size = 1; // the copy's size differs from the live file's: must not matter
        prev.wal = sqlite_signature(sqlite_source(&db), sqlite_source(&db));
        assert!(prev.wal.is_some());
        let mut now = meta_entry("/app.db", &fs::metadata(&db).unwrap(), 'f');
        assert!(reusable_sqlite(&prev, &now, &db));
        reuse(&mut now, &prev);
        assert_eq!((now.size, now.sqlite), (1, true), "the size of the copy that is reused");
        // a write that only reaches the WAL changes the WAL signature, not the database file
        conn.execute("INSERT INTO t VALUES (2)", []).unwrap();
        let now = meta_entry("/app.db", &fs::metadata(&db).unwrap(), 'f');
        assert!(!reusable_sqlite(&prev, &now, &db));
        // changed within the last 2 s, or between copy and upload: no signature
        let fresh = sqlite_source(&db);
        assert!(fresh.as_ref().unwrap().1);
        assert!(sqlite_signature(fresh.clone(), fresh).is_none());
        assert!(sqlite_signature(Some(("a".into(), false)), Some(("b".into(), false))).is_none());
    }

    #[test]
    #[cfg(unix)] // Windows: creating symlinks needs a privilege
    fn symlinks_below_the_target_are_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("restore");
        fs::create_dir_all(t.join("etc")).unwrap();
        plat::symlink("/etc", t.join("link")).unwrap();
        let ts = t.to_str().unwrap();
        assert!(!through_symlink(ts, &t.join("etc")));
        assert!(through_symlink(ts, &t.join("link")));
        assert!(through_symlink(ts, &t.join("link/cron.d")));
        // original location: a link not owned by root is refused (as root, the test hands it to uid 1000)
        let _ = plat::lchown(&t.join("link"), 1000, 1000);
        let root_link = plat::unix_meta(&t.join("link").symlink_metadata().unwrap()).1 == 0;
        if !root_link {
            assert!(through_symlink("", &t.join("link/cron.d")));
            // reached through another (as root: root-owned) link, the user's hop still counts
            plat::symlink(t.join("link"), t.join("via")).unwrap();
            assert!(through_symlink("", &t.join("via/cron.d")));
        } // else: running as root without CAP_CHOWN, no foreign link to test with
        assert!(!through_symlink("", &t.join("etc")));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_file_swapped_for_a_link_or_fifo_is_not_read() {
        let d = tempfile::tempdir().unwrap();
        let secret = d.path().join("secret.db");
        let conn = rusqlite::Connection::open(&secret).unwrap();
        conn.execute_batch("CREATE TABLE t(x)").unwrap();
        let link = d.path().join("mine.db");
        plat::symlink(&secret, &link).unwrap();
        assert!(plat::open_regular(&link).is_err());
        assert!(sqlite_copy(&link, d.path()).is_err());
        let fifo = d.path().join("fifo");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        assert!(plat::open_regular(&fifo).is_err(), "and does not wait for a writer");
        let (f, m) = plat::open_regular(&secret).unwrap();
        assert_eq!(m.len(), fs::metadata(&secret).unwrap().len());
        assert_eq!(plat::real_path(&f, &secret).unwrap(), secret.canonicalize().unwrap());
    }

    #[test]
    #[cfg(unix)]
    fn spool_notes_replace_a_planted_link() {
        let d = tempfile::tempdir().unwrap();
        let (dir, victim) = (d.path().join("db"), d.path().join("host-file"));
        fs::create_dir(&dir).unwrap();
        fs::write(&victim, "host").unwrap();
        plat::symlink(&victim, dir.join(".last")).unwrap();
        pitr::note(&dir, ".last", b"binlog.000002").unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"host");
        assert_eq!(plat::open_regular(&dir.join(".last")).unwrap().1.len(), 13);
    }

    /// A server with one restore job of these files; `on_chunk` runs before each chunk is sent.
    #[cfg(unix)]
    fn serve(files: Vec<(Entry, Vec<u8>)>, on_chunk: impl Fn() + Send + 'static) -> Client {
        use std::io::BufRead;
        let (mut entries, mut chunks) = (vec![], HashMap::new());
        for (mut e, data) in files {
            let h = crate::repo::hash_hex(&data);
            (e.size, e.chunks) = (data.len() as u64, vec![h.clone()]);
            chunks.insert(h, zstd::encode_all(&data[..], 1).unwrap());
            entries.push(e);
        }
        let entries = zstd::encode_all(&serde_json::to_vec(&entries).unwrap()[..], 1).unwrap();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = std::io::BufReader::new(s.try_clone().unwrap());
                let (mut req, mut len) = (String::new(), 0);
                r.read_line(&mut req).unwrap();
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    if h.trim().is_empty() {
                        break;
                    }
                }
                std::io::copy(&mut r.take(len), &mut std::io::sink()).unwrap();
                let path = req.split(' ').nth(1).unwrap();
                let body = if path.ends_with("/entries") {
                    &entries[..]
                } else if let Some((_, h)) = path.split_once("/chunk/") {
                    on_chunk();
                    &chunks[h][..]
                } else {
                    br#"{"cancel":false}"#
                };
                write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len()).unwrap();
                s.write_all(body).unwrap();
            }
        });
        Client::new(&url, "key")
    }

    #[test]
    #[cfg(unix)]
    fn a_base_backup_cannot_lead_out_of_the_data_directory() {
        let d = tempfile::tempdir().unwrap();
        let (file, folder) = (d.path().join("host-file"), d.path().join("host-folder"));
        fs::write(&file, "host").unwrap();
        fs::create_dir(&folder).unwrap();
        let (_, uid, gid, _) = plat::unix_meta(&fs::metadata(d.path()).unwrap());
        let segment = "000000010000000000000001";
        for (i, (link, to, usable)) in [
            ("PG_VERSION", &file, false),
            ("postgresql.auto.conf", &file, false),
            ("recovery.signal", &file, false),
            ("pitr_wal", &folder, true),
            (format!("pitr_wal/{segment}").as_str(), &file, true),
        ]
        .into_iter()
        .enumerate()
        {
            let mut t = tar::Builder::new(vec![]);
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o600);
            h.set_uid(uid.into());
            h.set_gid(gid.into());
            if link != "PG_VERSION" {
                h.set_size(3);
                t.append_data(&mut h.clone(), "PG_VERSION", &b"17\n"[..]).unwrap();
            }
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            t.append_link(&mut h, link, to).unwrap();
            let e = |p: &str| file_entry(p.into(), 0, vec![], String::new(), 0);
            let mut files = vec![
                (e("/_db/pg/pitr-base.tar"), t.into_inner().unwrap()),
                (e(&format!("/_pitr/pg/postgres/{segment}")), b"wal".to_vec()),
            ];
            files.iter_mut().for_each(|(e, _)| e.hash = None);
            let c = serve(files, || ());
            let target = d.path().join(format!("data{i}"));
            let r = pitr::restore(
                &c,
                1,
                "postgres",
                target.to_str().unwrap(),
                1_700_000_000,
                ChunkIds::Plain,
                &mut Reporter::new(&c, 1),
            );
            assert_eq!(r.is_ok(), usable, "{link}: {r:?}");
            assert_eq!(fs::read(&file).unwrap(), b"host", "{link}");
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 0, "{link}");
            if usable {
                assert_eq!(fs::read(target.join("pitr_wal").join(segment)).unwrap(), b"wal");
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_dry_run_reports_folders_that_would_be_refused() {
        let d = tempfile::tempdir().unwrap();
        plat::symlink("/etc", d.path().join("link")).unwrap();
        let folder = |p: &str| {
            let mut e = file_entry(p.into(), 0, vec![], String::new(), 0);
            e.kind = 'd';
            e
        };
        let c = serve(vec![(folder("/link"), vec![]), (folder("/new"), vec![])], || {});
        let o = RestoreOpts {
            target: d.path().to_str().unwrap(),
            overwrite: "overwrite",
            bwlimit_kbit: 0,
            dry_run: true,
            no_meta: false,
            strip_acls: false,
            ids: ChunkIds::Plain,
            resume: false,
        };
        let plan = restore(&c, 1, &o, &mut Reporter::new(&c, 1)).unwrap();
        assert_eq!((&plan["skip"], &plan["new"]), (&1.into(), &0.into()), "{plan}");
        assert!(!d.path().join("new").exists());
    }

    #[test]
    #[cfg(unix)]
    fn swapping_the_temp_file_does_not_redirect_its_metadata() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (target, victim) = (d.path().join("restore"), d.path().join("host-file"));
        fs::create_dir(&target).unwrap();
        fs::write(&victim, "host").unwrap();
        plat::set_mode(&victim, 0o600).unwrap();
        let mut e = file_entry("/f".into(), 0, vec![], String::new(), 0);
        (e.mode, e.hash) = (0o666, None);
        let (t, v) = (target.clone(), victim.clone());
        let c = serve(vec![(e, b"data".to_vec())], move || {
            // what the owner of the folder can do while the file downloads
            for f in fs::read_dir(&t).unwrap().flatten() {
                fs::remove_file(f.path()).unwrap();
                plat::symlink(&v, f.path()).unwrap();
            }
        });
        for no_meta in [false, true] {
            let o = RestoreOpts {
                target: target.to_str().unwrap(),
                overwrite: "overwrite",
                bwlimit_kbit: 0,
                dry_run: false,
                no_meta,
                strip_acls: false,
                ids: ChunkIds::Plain,
                resume: false,
            };
            restore(&c, 1, &o, &mut Reporter::new(&c, 1)).unwrap();
            let m = fs::metadata(&victim).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o600, "no_meta: {no_meta}");
        }
        plat::symlink(&target, d.path().join("folder")).unwrap();
        assert!(
            plat::open_dir(&d.path().join("folder")).is_err(),
            "nor is a link taken for a folder"
        );
        assert!(plat::open_dir(&target).unwrap().is_some());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn writes_stay_in_the_folder_that_was_checked() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().canonicalize().unwrap().join("restore");
        let elsewhere = d.path().join("elsewhere");
        fs::create_dir_all(t.join("sub")).unwrap();
        fs::create_dir(&elsewhere).unwrap();
        let ts = t.to_str().unwrap();
        for target in [ts, ""] {
            let (_open, at) = pin(target, &t.join("sub")).unwrap();
            fs::rename(t.join("sub"), t.join("moved")).unwrap();
            plat::symlink(&elsewhere, t.join("sub")).unwrap();
            fs::write(at.join("f"), "x").unwrap();
            assert!(t.join("moved/f").exists());
            assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
            assert!(pin(ts, &t.join("sub")).is_err(), "already swapped");
            fs::remove_file(t.join("sub")).unwrap();
            fs::rename(t.join("moved"), t.join("sub")).unwrap();
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_target_another_user_prepared_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let mode = |p: &Path| plat::unix_meta(&fs::metadata(p).unwrap()).0 & 0o7777;
        let shared = d.path().canonicalize().unwrap().join("shared");
        fs::create_dir(&shared).unwrap();
        plat::set_mode(&shared, 0o1777).unwrap();
        let t = shared.join("restore");
        assert_eq!(prepare_target(t.to_str().unwrap(), false).unwrap(), t);
        assert!(!t.exists(), "a dry run creates nothing");
        for _ in 0..2 {
            assert_eq!(prepare_target(t.to_str().unwrap(), true).unwrap(), t, "new, then its own");
            assert_eq!(mode(&t), 0o700);
        }
        plat::symlink(&t, shared.join("link")).unwrap();
        if plat::lchown(&t, 1000, 1000).is_err() || plat::lchown(&shared.join("link"), 1000, 1000).is_err() {
            return; // not root: no folder of another user to test with
        }
        assert!(prepare_target(t.to_str().unwrap(), true).is_err());
        assert!(prepare_target(t.to_str().unwrap(), false).is_err());
        assert!(prepare_target(t.join("below").to_str().unwrap(), true).is_err());
        assert!(prepare_target(shared.join("link/x").to_str().unwrap(), true).is_err());
        // a share that maps root to nobody: only a folder of nobody can be the agent's own
        #[cfg(target_os = "linux")]
        for (owner, ok) in [(1000, false), (65534, true)] {
            plat::set_mode(d.path(), 0o755).unwrap();
            plat::set_mode(&t, 0o777).unwrap();
            plat::lchown(&t, owner, owner).unwrap();
            // SAFETY: changes only the user this thread works on files as
            unsafe { libc::setfsuid(65534) };
            let r = prepare_target(t.to_str().unwrap(), true);
            unsafe { libc::setfsuid(0) };
            assert_eq!(r.is_ok(), ok, "owner {owner}: {r:?}");
        }
        plat::set_mode(&shared, 0o755).unwrap();
        assert!(
            prepare_target(t.to_str().unwrap(), true).is_ok(),
            "a user's folder elsewhere is a choice"
        );
    }

    #[test]
    #[cfg(windows)]
    fn junctions_are_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let (real, link) = (d.path().join("real"), d.path().join("link"));
        fs::create_dir(&real).unwrap();
        // a junction, unlike a symlink, needs no privilege
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .status();
        assert!(made.unwrap().success());
        assert!(!through_symlink("", &real.join("f")));
        assert!(through_symlink("", &link.join("f")));
        assert!(prepare_target(link.to_str().unwrap(), true).is_err());
    }

    #[test]
    #[cfg(windows)]
    fn database_copies_are_staged_in_the_protected_folder() {
        assert!(Path::new(STAGING).starts_with(Path::new(CONFIG).parent().unwrap()));
    }

    #[test]
    fn target_paths() {
        assert_eq!(target_path("", "/etc/x").unwrap(), PathBuf::from("/etc/x"));
        assert_eq!(target_path("/restore", "/etc/x").unwrap(), PathBuf::from("/restore/etc/x"));
        assert!(target_path("/restore", "/etc/../../root").is_err());
    }

    #[test]
    fn sqlite_online_copy() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("app.db");
        let conn = rusqlite::Connection::open(&p).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES (42);")
            .unwrap();
        // Data is still in the WAL (connection open): the copy must contain it anyway.
        let f = fs::File::open(&p).unwrap();
        assert!(is_sqlite(&f, f.metadata().unwrap().len()));
        let copy = sqlite_copy(&p, d.path()).unwrap();
        let c2 = rusqlite::Connection::open(&copy).unwrap();
        let v: i64 = c2.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 42);
    }
}
