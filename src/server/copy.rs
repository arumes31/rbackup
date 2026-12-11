//! Copy backups: mirror the encrypted repository to a second place (a directory such as a USB
//! disk or NFS mount, or an S3 bucket). The copy holds only encrypted data; with the repository
//! key it is a complete repository (`rbackup dr-list <copy> <key>`, after downloading it from S3).
//!
//! Consistency: the snapshot list is taken first, so every copied snapshot's chunks are already
//! on disk when the chunk files are copied; snapshots go after the data, `format` last, and files
//! that are gone from the repository are deleted from the copy at the end. GC waits for a
//! running copy (`App::copy_lock`).

use super::s3::{S3, S3Config};
use super::{App, db, sched};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Target settings as stored (JSON in copy_targets.config).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct TargetConfig {
    /// "path" or "s3"
    pub kind: String,
    /// path targets: absolute directory
    #[serde(default)]
    pub path: String,
    /// s3 targets
    #[serde(default)]
    pub s3: S3Config,
}

pub const SECRET_MASK: &str = "********";

/// `p` with symlinks resolved, also when it does not exist yet (its nearest existing ancestor
/// is resolved and the rest appended): a link must not hide that a path is inside another.
fn resolved(p: &Path) -> PathBuf {
    let mut rest = vec![];
    let mut base = p;
    loop {
        if let Ok(c) = base.canonicalize() {
            return rest.iter().rev().fold(c, |a, n| a.join(n));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                base = parent;
            }
            _ => return p.to_path_buf(),
        }
    }
}

impl TargetConfig {
    pub fn validate(&self, repo_root: &Path) -> Result<()> {
        match self.kind.as_str() {
            "path" => {
                let p = Path::new(&self.path);
                if !p.is_absolute() || self.path.contains("/../") || self.path.ends_with("/..") {
                    bail!("the copy directory must be an absolute path");
                }
                let (root, target) = (resolved(repo_root), resolved(p));
                if target.starts_with(&root) || root.starts_with(&target) {
                    bail!("the copy directory must be outside the repository");
                }
            }
            "s3" => {
                S3::new(self.s3.clone())?;
            }
            _ => bail!("copy target type must be path or s3"),
        }
        Ok(())
    }

    /// For the UI: the secret key is never sent back.
    pub fn masked(&self) -> TargetConfig {
        let mut c = self.clone();
        if !c.s3.secret_key.is_empty() {
            c.s3.secret_key = SECRET_MASK.into();
        }
        c
    }
}

pub enum Backend {
    Dir(PathBuf),
    S3(Box<S3>),
}

impl Backend {
    pub fn open(cfg: &TargetConfig) -> Result<Backend> {
        Ok(match cfg.kind.as_str() {
            "path" => {
                let p = PathBuf::from(&cfg.path);
                if !p.is_dir() {
                    bail!("{} is not a directory (not mounted?)", p.display());
                }
                Backend::Dir(p)
            }
            _ => Backend::S3(Box::new(S3::new(cfg.s3.clone())?)),
        })
    }

    fn list(&self) -> Result<HashMap<String, u64>> {
        Ok(match self {
            Backend::Dir(root) => {
                let mut m = HashMap::new();
                for e in walkdir::WalkDir::new(root).min_depth(1) {
                    let e = e?;
                    if e.file_type().is_file() && !e.file_name().to_string_lossy().starts_with(".tmp-") {
                        let rel = crate::plat::slashes(e.path().strip_prefix(root)?);
                        m.insert(rel, e.metadata()?.len());
                    }
                }
                m
            }
            Backend::S3(s) => s.list()?.into_iter().collect(),
        })
    }

    fn put(&self, rel: &str, data: &[u8]) -> Result<()> {
        match self {
            Backend::Dir(root) => {
                let dst = root.join(rel);
                let dir = dst.parent().context("no parent")?;
                fs::create_dir_all(dir)?;
                let tmp = dir.join(format!(".tmp-{}", rand::random::<u64>()));
                fs::write(&tmp, data)?;
                fs::OpenOptions::new().write(true).open(&tmp)?.sync_all()?;
                fs::rename(&tmp, &dst)?;
                Ok(())
            }
            Backend::S3(s) => s.put(rel, data),
        }
    }

    /// Write a file of unknown size (an export archive): atomically in a directory, multipart on S3.
    pub fn put_stream(&self, rel: &str, write: &mut dyn FnMut(&mut dyn std::io::Write) -> Result<()>) -> Result<()> {
        match self {
            Backend::Dir(root) => {
                let dst = root.join(rel);
                let dir = dst.parent().context("no parent")?;
                fs::create_dir_all(dir)?;
                let tmp = dir.join(format!(".tmp-{}", rand::random::<u64>()));
                let r = (|| {
                    // an export is unencrypted backup data: owner-only
                    let f = crate::plat::create_mode(fs::OpenOptions::new().write(true).create_new(true), 0o600).open(&tmp)?;
                    let mut f = std::io::BufWriter::new(f);
                    write(&mut f)?;
                    f.into_inner().map_err(|e| e.into_error())?.sync_all()?;
                    fs::rename(&tmp, &dst)?;
                    Ok(())
                })();
                if r.is_err() {
                    let _ = fs::remove_file(&tmp);
                }
                r
            }
            Backend::S3(s) => s.put_stream(rel, write),
        }
    }

    fn delete(&self, rel: &str) -> Result<()> {
        match self {
            Backend::Dir(root) => match fs::remove_file(root.join(rel)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            },
            Backend::S3(s) => s.delete(rel),
        }
    }
}

/// Write, read back and remove a test file on the target.
pub fn test_target(cfg: &TargetConfig) -> Result<()> {
    let t = Backend::open(cfg)?;
    let key = format!("rbackup-test-{}", rand::random::<u32>());
    let body = b"rbackup copy target test";
    t.put(&key, body)?;
    let back = match &t {
        Backend::Dir(root) => fs::read(root.join(&key))?,
        Backend::S3(s) => s.get(&key)?,
    };
    t.delete(&key)?;
    if back != body {
        bail!("the test file read back differs");
    }
    Ok(())
}

/// Repository files below `dir` (relative to the repo root) with size and mtime.
fn local_files(root: &Path, dir: &str) -> Result<Vec<(String, u64, i64)>> {
    let mut v = vec![];
    if !root.join(dir).exists() {
        return Ok(v);
    }
    for e in walkdir::WalkDir::new(root.join(dir)).min_depth(1) {
        let e = e?;
        if e.file_type().is_file() && !e.file_name().to_string_lossy().starts_with(".tmp-") {
            let m = e.metadata()?;
            let rel = crate::plat::slashes(e.path().strip_prefix(root)?);
            v.push((rel, m.len(), crate::plat::mtime(&m)));
        }
    }
    v.sort();
    Ok(v)
}

pub fn load_target(app: &App, name: &str) -> Result<TargetConfig> {
    let cfg: Option<String> = app
        .db()
        .query_row("SELECT config FROM copy_targets WHERE name=?1", [name], |r| r.get(0))
        .optional()?;
    Ok(serde_json::from_str(&cfg.with_context(|| format!("no copy target {name:?}"))?)?)
}

/// Start a copy job in the background; refused while one runs for the same target.
pub fn start(app: &Arc<App>, name: &str, user: &str) -> Result<i64> {
    load_target(app, name)?;
    let job = {
        let c = app.db();
        let running: i64 = c.query_row(
            "SELECT count(*) FROM jobs WHERE kind='copy' AND status IN ('running','queued') AND json_extract(params, '$.target')=?1",
            [name],
            |r| r.get(0),
        )?;
        if running > 0 {
            bail!("a copy to {name} is already running");
        }
        let job = db::create_job(&c, "-", "copy", &serde_json::json!({"target": name}), user, None, None)?;
        c.execute("UPDATE jobs SET status='running', started=?1 WHERE id=?2", params![db::now(), job])?;
        job
    };
    let (a, name) = (app.clone(), name.to_string());
    tokio::spawn(async move {
        let (a2, n2) = (a.clone(), name.clone());
        let r = tokio::task::spawn_blocking(move || run(&a2, job, &n2))
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("copy panicked: {e}")));
        let (status, error, result) = match &r {
            Ok(v) => ("success", String::new(), v.to_string()),
            Err(e) => ("failed", format!("{e:#}"), String::new()),
        };
        if !error.is_empty() {
            let _ = db::append_log(&a.db(), job, &[format!("PROBLEM: {error}")]);
        }
        {
            let c = a.db();
            let _ = c.execute(
                "UPDATE jobs SET status=?1, finished=?2, error=?3, result=?4 WHERE id=?5",
                params![status, db::now(), error, result, job],
            );
            let _ = c.execute(
                "UPDATE copy_targets SET last_job=?1, last_status=?2, last_ts=?3 WHERE name=?4",
                params![job, status, db::now(), name],
            );
        }
        if !error.is_empty() {
            sched::alert(&a, &format!("copy:{name}"), &format!("[rbackup] copy backup {name} failed"), &error).await;
        }
    });
    Ok(job)
}

fn run(app: &Arc<App>, job: i64, name: &str) -> Result<serde_json::Value> {
    let log = |s: String| {
        let _ = db::append_log(&app.db(), job, &[s]);
    };
    let cfg = load_target(app, name)?;
    let target = Backend::open(&cfg)?;
    let _gc = app.copy_lock.lock().unwrap_or_else(|p| p.into_inner());
    let root = app.repo.root().to_path_buf();
    log(format!(
        "copy to {name} ({})",
        if cfg.kind == "path" {
            cfg.path.clone()
        } else {
            format!(
                "s3 {}/{}{}",
                cfg.s3.endpoint,
                cfg.s3.bucket,
                if cfg.s3.prefix.is_empty() {
                    String::new()
                } else {
                    format!("/{}", cfg.s3.prefix)
                }
            )
        }
    ));
    // Snapshots first (see the module docs), then the data they reference.
    let mut snaps = local_files(&root, "snapshots")?;
    let restore_points = snaps.len();
    snaps.extend(local_files(&root, "pitr")?);
    let mut data = local_files(&root, "packs")?;
    data.extend(local_files(&root, "chunks")?);
    let remote = target.list()?;
    log(format!(
        "{} files in the repository, {} in the copy",
        snaps.len() + data.len(),
        remote.len()
    ));
    let state: HashMap<String, (u64, i64)> = app
        .db()
        .prepare("SELECT path, size, mtime FROM copy_state WHERE target=?1")?
        .query_map([name], |r| {
            Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)?)))
        })?
        .collect::<Result<_, _>>()?;
    let (mut sent, mut bytes) = (0u64, 0u64);
    let total = data.len() + snaps.len();
    let mut next_report = 10;
    for (i, (rel, size, mtime)) in data.iter().chain(snaps.iter()).enumerate() {
        let current = remote.get(rel) == Some(size) && state.get(rel) == Some(&(*size, *mtime));
        if !current {
            let body = match fs::read(root.join(rel)) {
                Ok(b) => b,
                // a manifest pruned since the listing; vanished chunk data would leave the copy
                // short, so that fails the run (the next one lists the rewritten pack)
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !rel.starts_with("packs/") && !rel.starts_with("chunks/") => {
                    continue;
                }
                Err(e) => return Err(e).with_context(|| rel.clone()),
            };
            target.put(rel, &body)?;
            app.db().execute(
                "INSERT OR REPLACE INTO copy_state(target, path, size, mtime) VALUES (?1, ?2, ?3, ?4)",
                params![name, rel, body.len() as i64, mtime],
            )?;
            sent += 1;
            bytes += body.len() as u64;
        }
        let pct = (i + 1) * 100 / total.max(1);
        if pct >= next_report && total > 200 {
            log(format!("{pct}% ({sent} files, {} MiB sent)", bytes >> 20));
            next_report = pct / 10 * 10 + 10;
        }
    }
    let format = fs::read(root.join("format")).unwrap_or_else(|_| b"1\n".to_vec());
    target.put("format", &format)?;
    // Files no longer in the repository (pruned snapshots, rewritten packs, collected chunks).
    let keep: HashSet<&str> = data
        .iter()
        .chain(snaps.iter())
        .map(|(r, _, _)| r.as_str())
        .chain(["format"])
        .collect();
    let mut deleted = 0u64;
    for rel in remote.keys() {
        let ours = ["chunks/", "packs/", "snapshots/", "pitr/"].iter().any(|p| rel.starts_with(p));
        if ours && !keep.contains(rel.as_str()) {
            target.delete(rel)?;
            app.db()
                .execute("DELETE FROM copy_state WHERE target=?1 AND path=?2", params![name, rel])?;
            deleted += 1;
        }
    }
    log(format!(
        "done: {sent} files ({} MiB) sent, {deleted} removed, {} restore points in the copy",
        bytes >> 20,
        restore_points
    ));
    Ok(serde_json::json!({"sent": sent, "bytes": bytes, "deleted": deleted, "snapshots": restore_points}))
}

/// Start every enabled copy target (after the daily maintenance).
pub fn start_all(app: &Arc<App>) {
    let names: Vec<String> = app
        .db()
        .prepare("SELECT name FROM copy_targets WHERE enabled=1 ORDER BY name")
        .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
        .unwrap_or_default();
    for n in names {
        if let Err(e) = start(app, &n, "scheduler") {
            eprintln!("copy {n}: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::{Entry, Repo, Snapshot};
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    fn app(dir: &Path) -> Arc<App> {
        Arc::new(App {
            db: Mutex::new(db::open(&dir.join("t.db")).unwrap()),
            repo: Arc::new(Repo::open(&dir.join("repo"), [3u8; 32]).unwrap()),
            data: dir.to_path_buf(),
            gc_running: AtomicBool::new(false),
            copy_lock: Mutex::new(()),
            readers: Default::default(),
            sig_cache: Default::default(),
            snap_cache: Mutex::new(vec![]),
            sign: ed25519_dalek::SigningKey::from_bytes(&[1u8; 32]),
            events: tokio::sync::watch::channel(String::new()).0,
            shutdown: tokio::sync::watch::channel(false).0,
            gates: Default::default(),
        })
    }

    fn snap(a: &App, id: &str, data: &[u8]) {
        let h = a.repo.chunk_ids().of(data);
        a.repo.put_chunk(&h, &zstd::encode_all(data, 1).unwrap()).unwrap();
        a.repo
            .save_snapshot(&Snapshot {
                id: id.into(),
                host: "h".into(),
                keyed: true,
                entries: vec![Entry {
                    path: "/f".into(),
                    kind: 'f',
                    mode: 0o644,
                    uid: 0,
                    gid: 0,
                    mtime: 0,
                    ctime: 0,
                    ino: 0,
                    size: data.len() as u64,
                    target: None,
                    chunks: vec![h],
                    hash: Some(crate::repo::hash_hex(data)),
                    sqlite: false,
                    xattrs: vec![],
                    sparse: false,
                    wal: None,
                }],
                ..Default::default()
            })
            .unwrap();
    }

    #[test]
    fn directory_copy_mirrors_and_is_a_readable_repository() {
        let d = tempfile::tempdir().unwrap();
        let a = app(d.path());
        let dst = d.path().join("copy");
        fs::create_dir_all(&dst).unwrap();
        let cfg = TargetConfig {
            kind: "path".into(),
            path: dst.to_string_lossy().into(),
            ..Default::default()
        };
        cfg.validate(a.repo.root()).unwrap();
        a.db()
            .execute(
                "INSERT INTO copy_targets(name, config, enabled) VALUES ('usb', ?1, 1)",
                [serde_json::to_string(&cfg).unwrap()],
            )
            .unwrap();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(2654435761) >> 7) as u8).collect();
        snap(&a, "s1", &big);
        snap(&a, "s2", b"small file");

        let r = run(&a, 1, "usb").unwrap();
        assert_eq!(r["snapshots"], 2);
        // the copy opens as a repository with the same key and restores
        let copy = Repo::open(&dst, [3u8; 32]).unwrap();
        assert_eq!(copy.format(), a.repo.format());
        let s = copy.load_snapshot("h", "s1").unwrap();
        let mut out = vec![];
        crate::repo::restore_file(&copy, &s.entries[0], &mut out).unwrap();
        assert_eq!(out, big);
        // nothing changed: nothing sent
        assert_eq!(run(&a, 2, "usb").unwrap()["sent"], 0);
        // a deleted restore point and its collected chunk disappear from the copy
        a.repo.delete_snapshot("h", "s1").unwrap();
        a.repo.gc().unwrap();
        let r = run(&a, 3, "usb").unwrap();
        assert!(r["deleted"].as_u64().unwrap() >= 2, "{r}");
        assert!(Repo::open(&dst, [3u8; 32]).unwrap().load_snapshot("h", "s1").is_err());
        // a target inside the repository is refused
        let bad = TargetConfig {
            kind: "path".into(),
            path: a.repo.root().join("x").to_string_lossy().into(),
            ..Default::default()
        };
        assert!(bad.validate(a.repo.root()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn target_through_a_symlink_into_the_repository_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        std::os::unix::fs::symlink(&repo, d.path().join("link")).unwrap();
        let t = |p: PathBuf| TargetConfig {
            kind: "path".into(),
            path: p.to_string_lossy().into(),
            ..Default::default()
        };
        assert!(t(d.path().join("link/new/dir")).validate(&repo).is_err());
        assert!(t(d.path().join("elsewhere/dir")).validate(&repo).is_ok());
    }
}
