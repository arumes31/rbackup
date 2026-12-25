use super::*;

pub(super) fn fetch_entries(c: &Client, job: i64) -> Result<Vec<Entry>> {
    let z = c.get(&format!("/api/agent/job/{job}/entries"))?;
    Ok(serde_json::from_slice(&crate::repo::decode_limited(&z, MANIFEST_LIMIT)?)?)
}

/// Decompressed size cap for a manifest from the server (it accepts up to 2 GiB).
pub(super) const MANIFEST_LIMIT: usize = 2 << 30;

/// Download a file's chunks into `out`; `done` counts restored bytes for the progress.
pub(super) fn fetch_file(
    c: &Client,
    e: &Entry,
    out: &mut dyn Write,
    limit: Option<&upload::Limiter>,
    done: &mut u64,
    live: Option<&upload::Live>,
    ids: ChunkIds,
) -> Result<()> {
    let mut hasher = blake3::Hasher::new();
    for h in &e.chunks {
        let z = c.get(&format!("/api/agent/chunk/{h}"))?;
        if let Some(l) = limit {
            l.take(z.len());
        }
        let data = crate::repo::decode_limited(&z, crate::repo::MAX_CHUNK_BYTES)?;
        if ids.of(&data) != *h {
            bail!("chunk {h} corrupt in transit");
        }
        hasher.update(&data);
        out.write_all(&data)?;
        *done += data.len() as u64;
        if let Some(l) = live {
            l.read.store(*done, std::sync::atomic::Ordering::Relaxed);
            l.cancelled()?;
        }
    }
    if let Some(h) = &e.hash
        && hasher.finalize().to_hex().as_str() != h
    {
        bail!("{}: content hash mismatch", e.path);
    }
    Ok(())
}

/// Join a snapshot path below a restore target without letting it escape.
pub fn target_path(target: &str, p: &str) -> Result<PathBuf> {
    // on Windows `\` separates too
    let safe = if cfg!(windows) {
        crate::repo::safe_path_any_sep(p)
    } else {
        crate::repo::safe_path(p)
    };
    if !safe {
        bail!("refusing path with ..: {p}");
    }
    // a component with a drive or root (`C:x`, `\\x`) would replace the target when joined
    if cfg!(windows) && !target.is_empty() && plat::relative(p).split('/').any(|c| c.contains(['\\', ':'])) {
        bail!("refusing path that is not a plain Windows file name: {p}");
    }
    Ok(if target.is_empty() {
        plat::native(p)
    } else {
        plat::join(Path::new(target), &plat::relative(p))
    })
}

/// A symlink between the restore target and `dst` (inclusive) would redirect the write outside
/// the target, e.g. a link restored earlier from the same snapshot, or one already on disk.
/// Restoring to the original location (no target), only links owned by root are followed
/// (/bin -> usr/bin): a user's link (~/docs -> /etc) would turn root's writes against the host.
pub fn through_symlink(target: &str, dst: &Path) -> bool {
    let link = |a: &Path| a.symlink_metadata().ok().filter(|m| m.file_type().is_symlink());
    if target.is_empty() {
        return trusted_path(dst, 0).is_none();
    }
    let t = Path::new(target);
    dst.ancestors()
        .take_while(|a| *a != t && a.starts_with(t))
        .any(|a| link(a).is_some())
}

/// `p` with the links on the way resolved; None when one of them is not owned by root, also one
/// reached through a root-owned link (/srv/app -> /home/alice/current -> /etc). On Windows None for
/// any link or junction: their owner is not known here.
fn trusted_path(p: &Path, depth: u8) -> Option<PathBuf> {
    if depth > 40 {
        return None; // a loop, or deeper than the kernel follows: refuse
    }
    let mut out = PathBuf::new();
    for c in p.components() {
        if c == std::path::Component::ParentDir {
            out.pop();
            continue;
        }
        let parent = out.clone();
        out.push(c);
        if let Ok(m) = out.symlink_metadata()
            && m.file_type().is_symlink()
        {
            if cfg!(windows) || plat::unix_meta(&m).1 != 0 {
                return None;
            }
            out = trusted_path(&parent.join(fs::read_link(&out).ok()?), depth + 1)?;
        }
    }
    Some(out)
}

/// Where the restore target really is; with `create`, made owner-only when missing. Below a folder
/// everyone can write to (/var/tmp) any user could have made it first and would own what is restored.
pub(super) fn prepare_target(target: &str, create: bool) -> Result<PathBuf> {
    let t = trusted_path(Path::new(target), 0)
        .with_context(|| format!("{target} leads through a link that is not trusted: name the real folder instead"))?;
    if create && t.symlink_metadata().is_err() {
        fs::create_dir_all(t.parent().unwrap_or(&t))?;
        plat::create_private_dir(&t).with_context(|| format!("creating {target}"))?;
    }
    let theirs = |m: &fs::Metadata| ![0, plat::euid()].contains(&plat::unix_meta(m).1);
    // A network share can report one fixed owner for everything, also for a file made just now:
    // there that owner says nothing about who made a folder. Any other owner still does: NFS that
    // only maps root to nobody reports real users.
    let fixed_owner = || {
        let at = t.ancestors().find(|a| a.is_dir())?;
        let m = tempfile::tempfile_in(at).ok()?.metadata().ok()?;
        theirs(&m).then(|| (plat::device(&m), plat::unix_meta(&m).1))
    };
    let foreign = |a: &Path| {
        let shared = a
            .parent()
            .and_then(|p| p.metadata().ok())
            .is_some_and(|m| plat::unix_meta(&m).0 & 0o002 != 0);
        shared
            && a.metadata()
                .is_ok_and(|m| theirs(&m) && fixed_owner() != Some((plat::device(&m), plat::unix_meta(&m).1)))
    };
    if t.ancestors().any(foreign) {
        bail!("{target} belongs to another user in a folder everyone can write to: restore to a new folder, or one owned by root");
    }
    Ok(t)
}

/// Checks the folder `dir` (see `through_symlink`) and holds it open. On Linux the returned path
/// leads to that open folder even if its name is given to another one meanwhile.
/// shortcut: other systems have no such path and use the name that was checked, switch to openat
/// if restores below folders of untrusted users matter there.
pub(super) fn pin(target: &str, dir: &Path) -> Result<(Option<fs::File>, PathBuf)> {
    let real = if target.is_empty() {
        trusted_path(dir, 0)
    } else {
        (!through_symlink(target, dir)).then(|| dir.to_path_buf())
    };
    let real = real.with_context(|| format!("{} leads through a symlink that is not trusted", dir.display()))?;
    let f = plat::open_dir(&real)?;
    #[cfg(target_os = "linux")]
    if let Some(f) = f {
        if plat::real_path(&f, &real)? != real {
            bail!("{} was replaced during the restore", dir.display());
        }
        let at = format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&f));
        return Ok((Some(f), at.into()));
    }
    Ok((f, real))
}

/// Owner, mode, extended attributes and mtime (in that order: chown clears capabilities).
/// `file` is the open file or folder: by the time its metadata is set, its name may lead
/// elsewhere. None: `path` is a symlink (never followed), or a folder on Windows.
/// Returns the number of extended attributes that could not be set.
pub(super) fn set_meta(path: &Path, file: Option<&fs::File>, e: &Entry, keep_owner: bool, strip_acls: bool) -> usize {
    let mut failed = 0;
    if keep_owner {
        if let Some(f) = file {
            let _ = plat::set_file_owner(f, e.uid, e.gid);
            let _ = plat::set_file_mode(f, e.mode);
            // A default ACL of the target directory is inherited by new files; the backup
            // recorded the real ACLs, so drop any the original did not have.
            if strip_acls {
                for acl in ["system.posix_acl_access", "system.posix_acl_default"] {
                    if !e.xattrs.iter().any(|(n, _)| n == acl) {
                        fsx::remove_xattr(f, acl);
                    }
                }
            }
        } else {
            let _ = plat::lchown(path, e.uid, e.gid);
            if e.kind != 'l' {
                let _ = plat::set_mode(path, e.mode);
            }
        }
        failed = fsx::write_xattrs(path, file, &e.xattrs);
    }
    let _ = match file {
        Some(f) => plat::set_file_mtime(f, e.mtime),
        None if e.kind != 'l' => plat::set_mtime(path, e.mtime),
        None => Ok(()),
    };
    failed
}

/// Reads a child's stderr on a thread (first MiB kept): read only after stdin was fed, a loader
/// with more than a pipe's worth of messages would block, and the restore with it.
pub(super) fn drain_stderr(child: &mut std::process::Child) -> std::thread::JoinHandle<String> {
    let err = child.stderr.take();
    std::thread::spawn(move || {
        let mut s = vec![];
        if let Some(mut e) = err {
            let _ = (&mut e).take(1 << 20).read_to_end(&mut s);
            let _ = std::io::copy(&mut e, &mut std::io::sink());
        }
        String::from_utf8_lossy(&s).into_owned()
    })
}

pub(super) fn pct(done: u64, total: u64) -> String {
    if total == 0 {
        "100%".into()
    } else {
        format!("{:.1}%", done as f64 * 100.0 / total as f64)
    }
}

/// Time left at the average rate so far, e.g. "ETA 3m 20s".
pub(super) fn eta(done: u64, total: u64, started: Instant) -> String {
    let secs = started.elapsed().as_secs_f64();
    if done == 0 || secs < 1.0 || done >= total {
        return String::new();
    }
    let left = ((total - done) as f64 / (done as f64 / secs)) as u64;
    format!(", ETA {}m {}s", left / 60, left % 60)
}

pub struct RestoreOpts<'a> {
    pub target: &'a str,
    pub overwrite: &'a str,
    pub bwlimit_kbit: u64,
    pub dry_run: bool,
    pub no_meta: bool,
    pub strip_acls: bool,
    pub ids: ChunkIds,
    pub resume: bool,
}

/// A file or link at `dst` that an earlier, interrupted run of the same restore finished:
/// restored files get the recorded size and mtime only after their last byte (temp + rename).
pub(super) fn already_restored(dst: &Path, e: &Entry) -> bool {
    let Ok(m) = dst.symlink_metadata() else { return false };
    match e.kind {
        'f' => m.is_file() && m.len() == e.size && plat::mtime(&m) == plat::kept_mtime(e.mtime),
        'l' => m.file_type().is_symlink() && fs::read_link(dst).ok().as_deref() == e.target.as_deref().map(Path::new),
        _ => false,
    }
}

pub(super) fn restore(c: &Client, job: i64, o: &RestoreOpts, rep: &mut Reporter) -> Result<serde_json::Value> {
    let entries = fetch_entries(c, job)?;
    let total: u64 = entries.iter().filter(|e| e.kind == 'f').map(|e| e.size).sum();
    let where_to = if o.target.is_empty() { "original location" } else { o.target };
    rep.log(format!(
        "{} {} entries ({} bytes) to {where_to}{}",
        if o.dry_run { "dry run: would restore" } else { "restoring" },
        entries.len(),
        total,
        if o.no_meta { ", without owner/permissions" } else { "" }
    ));
    let target = if o.target.is_empty() {
        PathBuf::new()
    } else {
        prepare_target(o.target, !o.dry_run)?
    };
    if o.dry_run {
        return restore_plan(&entries, o, rep);
    }
    let target = target.to_str().context("the target path is not valid UTF-8")?;
    let limit = Some(upload::Limiter::new(o.bwlimit_kbit));
    let live = rep.live.clone();
    if let Some(l) = &limit {
        let _ = live.limiter.set(l.clone());
    }
    let started = Instant::now();
    let (mut files, mut skipped, mut errors, mut done, mut xattr_failed) = (0u64, 0u64, 0u64, 0u64, 0usize);
    let mut resumed = 0u64;
    if o.resume {
        rep.log("resuming: files restored completely by the interrupted run are skipped");
    }
    let mut dirs = vec![];
    for e in &entries {
        let mut dst = target_path(target, &e.path)?;
        let before = done;
        let res: Result<bool> = (|| match e.kind {
            // a file or link at dst itself is replaced by the rename below, never followed
            _ if through_symlink(target, if e.kind == 'd' { &dst } else { dst.parent().unwrap_or(&dst) }) => {
                bail!(
                    "refusing to restore through a symlink (below the target, or not owned by root): {}",
                    dst.display()
                )
            }
            'd' => {
                fs::create_dir_all(&dst)?;
                if o.resume {
                    // temp files of the interrupted run (written, never renamed into place)
                    let (_open, at) = pin(target, &dst)?;
                    for f in fs::read_dir(at).into_iter().flatten().flatten() {
                        if f.file_name().to_string_lossy().starts_with(".rbackup-tmp-") {
                            let _ = fs::remove_file(f.path());
                        }
                    }
                }
                dirs.push((dst.clone(), e));
                Ok(true)
            }
            'l' | 'f' => {
                let (Some(parent), Some(name)) = (dst.parent(), dst.file_name()) else {
                    bail!("not a file name")
                };
                fs::create_dir_all(parent)?;
                let (_open, at) = pin(target, parent)?;
                dst = at.join(name);
                if o.resume {
                    // rename mode wrote new files under their own name, existing ones next to it
                    let renamed = PathBuf::from(format!("{}.rbackup-restored", dst.display()));
                    if already_restored(&dst, e) || (o.overwrite == "rename" && already_restored(&renamed, e)) {
                        resumed += 1;
                        return Ok(false);
                    }
                }
                if dst.symlink_metadata().is_ok() {
                    match o.overwrite {
                        "overwrite" => {}
                        "rename" => dst = PathBuf::from(format!("{}.rbackup-restored", dst.display())),
                        _ => return Ok(false),
                    }
                }
                let tmp = dst.with_file_name(format!(".rbackup-tmp-{}", rand::random::<u64>()));
                let file = if e.kind == 'l' {
                    plat::symlink(e.target.as_deref().unwrap_or(""), &tmp)?;
                    None
                } else {
                    // The default permissions (umask, default ACLs) are kept for restores without
                    // metadata, but the content stays owner-only until complete: a restored
                    // /etc/shadow must not be readable meanwhile. The file is still empty here.
                    let f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
                    let default_perm = f.metadata()?.permissions();
                    plat::set_file_mode(&f, 0o600)?;
                    let written = if e.sparse {
                        let mut w = fsx::SparseWriter::new(f);
                        fetch_file(c, e, &mut w, limit.as_deref(), &mut done, Some(&*live), o.ids).and_then(|_| Ok(w.finish()?))
                    } else {
                        let mut f = f;
                        fetch_file(c, e, &mut f, limit.as_deref(), &mut done, Some(&*live), o.ids).map(|_| f)
                    };
                    let f = match written {
                        Ok(f) => f,
                        Err(err) => {
                            let _ = fs::remove_file(&tmp);
                            return Err(err);
                        }
                    };
                    f.sync_all()?;
                    if o.no_meta {
                        f.set_permissions(default_perm)?;
                    }
                    Some(f)
                };
                xattr_failed += set_meta(&tmp, file.as_ref(), e, !o.no_meta, o.strip_acls);
                drop(file); // Windows does not rename an open file
                fs::rename(&tmp, &dst)?;
                Ok(true)
            }
            _ => Ok(false),
        })();
        match res {
            Ok(true) if e.kind == 'f' => files += 1,
            Ok(true) => {}
            Ok(false) => {
                skipped += 1;
                done += e.size;
            }
            Err(err) => {
                errors += 1;
                done = before + e.size;
                rep.log(format!("ERROR {}: {err:#}", e.path));
            }
        }
        rep.tick(
            format!(
                "{} of {} MiB ({}){}: {files} files restored, {skipped} skipped, {errors} errors",
                done >> 20,
                total >> 20,
                pct(done, total),
                eta(done, total, started)
            ),
            0,
            done,
        )?;
    }
    // Directory metadata last, deepest first, so file writes do not bump mtimes again.
    for (d, e) in dirs.iter().rev() {
        // checked again: a directory may have been swapped for a symlink while files were written
        match pin(target, d) {
            Ok((f, at)) => xattr_failed += set_meta(&at, f.as_ref(), e, !o.no_meta, o.strip_acls),
            Err(err) => rep.log(format!("ERROR {}: {err:#}, metadata not set", d.display())),
        }
    }
    if xattr_failed > 0 {
        rep.log(format!(
            "{xattr_failed} extended attributes could not be set (e.g. SELinux labels on a host without SELinux)"
        ));
    }
    rep.totals(0, done);
    rep.log(format!(
        "restore finished: {files} files ({done} bytes), {skipped} skipped{}, {errors} errors",
        if resumed > 0 {
            format!(" ({resumed} already restored by the interrupted run)")
        } else {
            String::new()
        }
    ));
    if errors > 0 {
        bail!("{errors} entries failed to restore");
    }
    Ok(serde_json::json!({"files": files, "skipped": skipped, "resumed": resumed, "bytes": done}))
}

/// Dry run: what a restore with these options would do, without writing anything.
pub(super) fn restore_plan(entries: &[Entry], o: &RestoreOpts, rep: &mut Reporter) -> Result<serde_json::Value> {
    let (mut new, mut replace, mut skip, mut rename, mut bytes) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut shown = 0;
    for e in entries {
        let dst = target_path(o.target, &e.path)?;
        let refused = through_symlink(o.target, if e.kind == 'd' { &dst } else { dst.parent().unwrap_or(&dst) });
        if e.kind == 'd' && !refused {
            continue;
        }
        let action = if refused {
            skip += 1;
            "refuse (passes through a symlink below the target)"
        } else if dst.symlink_metadata().is_err() {
            new += 1;
            "new"
        } else {
            match o.overwrite {
                "overwrite" => {
                    replace += 1;
                    "overwrite"
                }
                "rename" => {
                    rename += 1;
                    "write *.rbackup-restored next to it"
                }
                _ => {
                    skip += 1;
                    "skip (exists)"
                }
            }
        };
        if !action.starts_with("skip") && !action.starts_with("refuse") {
            bytes += e.size;
        }
        if shown < 200 {
            rep.log(format!("{action}: {}", dst.display()));
            shown += 1;
        }
    }
    rep.log(format!(
        "dry run: {new} new, {replace} overwritten, {rename} renamed copies, {skip} skipped, {bytes} bytes to write"
    ));
    Ok(serde_json::json!({"dry_run": true, "new": new, "overwrite": replace, "rename": rename, "skip": skip, "bytes": bytes}))
}

#[allow(clippy::too_many_arguments)]
/// Writer that reports "<done> of <total> MiB (<pct>), ~<eta> left" every 2 seconds.
pub(super) struct LoadProgress<W: Write, F: Fn(String)> {
    inner: W,
    done: u64,
    total: u64,
    started: Instant,
    last: Instant,
    status: F,
}

impl<W: Write, F: Fn(String)> LoadProgress<W, F> {
    pub(super) fn new(inner: W, total: u64, status: F) -> Self {
        let now = Instant::now();
        status(format!("loading: 0 of {} MiB", total >> 20));
        LoadProgress {
            inner,
            done: 0,
            total,
            started: now,
            last: now,
            status,
        }
    }
}

impl<W: Write, F: Fn(String)> Write for LoadProgress<W, F> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.done += n as u64;
        if self.last.elapsed() >= Duration::from_secs(2) || self.done == self.total {
            self.last = Instant::now();
            (self.status)(format!(
                "loading: {} of {} MiB ({}){}",
                self.done >> 20,
                self.total >> 20,
                pct(self.done, self.total),
                eta(self.done, self.total, self.started)
            ));
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn db_restore(
    c: &Client,
    job: i64,
    engine: &str,
    container: &str,
    database: &str,
    table: &str,
    ids: ChunkIds,
    rep: &mut Reporter,
) -> Result<serde_json::Value> {
    let entries = fetch_entries(c, job)?;
    let [e] = entries.as_slice() else {
        bail!("expected exactly one dump file")
    };
    // A full PostgreSQL dump drops the databases first: never start a load that cannot finish.
    let uniq: Vec<&String> = e.chunks.iter().collect::<HashSet<_>>().into_iter().collect();
    for part in uniq.chunks(2000) {
        let missing: Vec<String> = c.post_json("/api/agent/missing", &part)?;
        if !missing.is_empty() {
            bail!(
                "{} chunks of {} are missing on the server; nothing was loaded",
                missing.len(),
                e.path
            );
        }
    }
    let ctrs = db::containers();
    let args = db::load_cmd(engine, container, &ctrs, database, table)?;
    rep.log(format!(
        "loading {} ({} bytes) into {} {engine}{}{}",
        e.path,
        e.size,
        if container.is_empty() { "native" } else { container },
        if database.is_empty() {
            String::new()
        } else {
            format!(", database {database}")
        },
        if table.is_empty() {
            String::new()
        } else {
            format!(", table {table} only")
        }
    ));
    let mut child = db::command(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let errs = drain_stderr(&mut child);
    let stdin = child.stdin.take().context("no stdin")?;
    let mut w = LoadProgress::new(stdin, e.size, rep.status_setter());
    let fed = fetch_file(c, e, &mut w, None, &mut 0, Some(rep.live.as_ref()), ids);
    drop(w);
    if fed.is_ok() {
        rep.tick("all data sent; waiting for the database to finish loading".into(), 0, e.size)?;
    }
    let status = child.wait()?;
    // the loader's own message first: a load that stops on an error otherwise shows "Broken pipe"
    for l in errs.join().unwrap_or_default().lines().take(50) {
        rep.log(l.to_string());
    }
    fed?;
    if !status.success() {
        bail!("load exited with {status}");
    }
    Ok(serde_json::json!({"loaded": e.path}))
}
