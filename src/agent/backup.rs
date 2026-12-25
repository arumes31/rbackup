use super::*;

/// Mount points whose filesystem is not real local storage (proc, tmpfs, overlay, network, ...).
pub(super) fn pseudo_mounts() -> Vec<String> {
    let mut v: Vec<String> = fsx::mounts()
        .into_iter()
        .filter(|m| !fsx::REAL_FS.contains(&m.fstype.as_str()) && m.point != "/")
        .map(|m| m.point)
        .collect();
    for line in fs::read_to_string("/proc/swaps").unwrap_or_default().lines().skip(1) {
        if let Some(p) = line.split_whitespace().next()
            && p.starts_with('/')
            && !p.starts_with("/dev/")
        {
            v.push(p.to_string());
        }
    }
    v
}

pub struct Excludes(Vec<String>, Vec<String>);

/// `*` matches any run of characters, `?` one character (bytes; names are not normalized).
pub fn glob(pat: &[u8], s: &[u8]) -> bool {
    let (mut p, mut i) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        if p < pat.len() && (pat[p] == b'?' || pat[p] == s[i]) {
            p += 1;
            i += 1;
        } else if p < pat.len() && pat[p] == b'*' {
            star = Some((p, i));
            p += 1;
        } else if let Some((sp, si)) = star {
            p = sp + 1;
            i = si + 1;
            star = Some((sp, si + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == b'*')
}

impl Excludes {
    pub fn new(list: impl IntoIterator<Item = String>) -> Self {
        Excludes(
            list.into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(|s| if s.len() > 1 { s.trim_end_matches('/').to_string() } else { s })
                .collect(),
            vec![],
        )
    }
    /// Ignore patterns: a name pattern (`*.tmp`) is matched against each file and directory
    /// name, a pattern starting with `/` against the whole path (`/home/*/.cache`).
    pub fn with_ignore(mut self, patterns: &[String]) -> Self {
        self.1 = patterns.iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
        self
    }
    /// Prefix match on whole path components; "*suffix" matches file name endings.
    pub fn matches(&self, p: &str) -> bool {
        self.0.iter().any(|ex| match ex.strip_prefix('*') {
            Some(suf) => p.ends_with(suf),
            None => p == ex || (p.starts_with(ex.as_str()) && p.as_bytes().get(ex.len()) == Some(&b'/')),
        }) || self.ignored(p)
    }
    fn ignored(&self, p: &str) -> bool {
        if self.1.is_empty() {
            return false;
        }
        let name = p.rsplit('/').next().unwrap_or(p);
        self.1.iter().any(|g| {
            if g.starts_with('/') {
                glob(g.as_bytes(), p.as_bytes())
            } else {
                glob(g.as_bytes(), name.as_bytes())
            }
        })
    }
    /// Excludes that still apply below `include`: an explicit include wins over an exclude
    /// covering it (e.g. include /mnt/usb1 despite the default /mnt exclude).
    pub fn for_include(&self, include: &str) -> Excludes {
        let inc = if include.len() > 1 {
            include.trim_end_matches('/')
        } else {
            include
        };
        let covers = |ex: &str| !ex.starts_with('*') && (inc == ex || (inc.starts_with(ex) && inc.as_bytes().get(ex.len()) == Some(&b'/')));
        Excludes(self.0.iter().filter(|ex| !covers(ex)).cloned().collect(), self.1.clone())
    }
}

/// Replace `volume:<name>` (`volume:*` = every volume) by the volumes' mount points.
pub(super) fn expand_volumes(list: &[String], rep: &mut Reporter, warnings: &mut Vec<String>) -> Vec<String> {
    let mut out = vec![];
    for item in list {
        let Some(name) = item.strip_prefix("volume:") else {
            out.push(item.clone());
            continue;
        };
        let names: Vec<String> = if name == "*" {
            match std::process::Command::new("docker").args(["volume", "ls", "-q"]).output() {
                Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect(),
                Ok(o) => {
                    warnings.push(format!(
                        "volume:*: docker volume ls failed: {}",
                        String::from_utf8_lossy(&o.stderr).trim()
                    ));
                    continue;
                }
                Err(e) => {
                    warnings.push(format!("volume:*: cannot run docker: {e}"));
                    continue;
                }
            }
        } else {
            vec![name.to_string()]
        };
        for n in names.iter().filter(|n| !n.is_empty()) {
            match std::process::Command::new("docker")
                .args(["volume", "inspect", "--format", "{{.Mountpoint}}", n])
                .output()
            {
                Ok(o) if o.status.success() => {
                    let mp = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    if mp.starts_with('/') {
                        rep.log(format!("volume {n}: {mp}"));
                        out.push(mp);
                    } else {
                        warnings.push(format!("volume {n}: no local mount point (driver without a host path?)"));
                    }
                }
                Ok(o) => warnings.push(format!("volume {n}: {}", String::from_utf8_lossy(&o.stderr).trim())),
                Err(e) => warnings.push(format!("volume {n}: cannot run docker: {e}")),
            }
        }
    }
    out
}

pub(super) fn meta_entry(path: &str, m: &fs::Metadata, kind: char) -> Entry {
    let (mode, uid, gid, ino) = plat::unix_meta(m);
    Entry {
        path: path.to_string(),
        kind,
        mode,
        uid,
        gid,
        mtime: plat::mtime(m),
        ctime: plat::ctime(m),
        ino,
        size: if kind == 'f' { m.len() } else { 0 },
        target: None,
        chunks: vec![],
        hash: None,
        sqlite: false,
        xattrs: vec![],
        sparse: kind == 'f' && plat::sparse(m),
        wal: None,
    }
}

pub(super) fn is_sqlite(f: &fs::File, len: u64) -> bool {
    let mut magic = [0u8; 16];
    len >= 512 && plat::read_exact_at(f, &mut magic, 0).is_ok() && &magic == b"SQLite format 3\0"
}

/// Consistent copy of a live SQLite database through the online backup API.
pub(super) fn sqlite_copy(src: &Path, tmpdir: &Path) -> Result<PathBuf> {
    use rusqlite::{Connection, OpenFlags};
    let dst = tmpdir.join(format!("sqlite-{}.db", rand::random::<u64>()));
    let mut flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    // `src` is the file's real path here (plat::real_path): a link on it was put there since
    if cfg!(target_os = "linux") {
        flags |= OpenFlags::SQLITE_OPEN_NOFOLLOW;
    }
    let s = Connection::open_with_flags(src, flags)?;
    s.busy_timeout(Duration::from_secs(30))?;
    let mut d = Connection::open(&dst)?;
    {
        let b = rusqlite::backup::Backup::new(&s, &mut d)?;
        b.run_to_completion(i32::MAX, Duration::from_millis(50), None)?;
    }
    drop(d);
    Ok(dst)
}

/// Services stopped for the backup; restarted on every exit path (also on panic via Drop).
pub(super) struct Stopped(Vec<(bool, String)>);

impl Stopped {
    pub(super) fn restart(&mut self) -> Vec<String> {
        let mut log = vec![];
        for (docker, name) in self.0.drain(..).rev() {
            let r = if docker {
                db::run(&["docker", "start", &name])
            } else {
                db::run(&["systemctl", "start", &name])
            };
            log.push(match r {
                Ok(_) => format!("restarted {name}"),
                Err(e) => format!("ERROR restarting {name}: {e:#}"),
            });
        }
        log
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        for l in self.restart() {
            eprintln!("{l}");
        }
    }
}

pub(super) const SQLITE_MAX: u64 = 4 << 30;
#[cfg(unix)]
pub(super) const PARENT_CACHE: &str = "/var/lib/rbackup/parent.json.zst";
#[cfg(unix)]
pub(super) const CHECKPOINT: &str = "/var/lib/rbackup/checkpoint.json.zst";
#[cfg(windows)]
pub(super) const PARENT_CACHE: &str = "C:/ProgramData/rbackup/state/parent.json.zst";
#[cfg(windows)]
pub(super) const CHECKPOINT: &str = "C:/ProgramData/rbackup/state/checkpoint.json.zst";

/// Where database copies are staged. Windows has no owner-only mode for a new folder: it inherits
/// the permissions the installer gave the agent's own one.
#[cfg(unix)]
const STAGING: &str = "/var/tmp";
#[cfg(windows)]
pub(super) const STAGING: &str = STATE_DIR;

/// Agent state holds file lists of the host: root-only directory and files.
pub(super) fn write_state(path: &str, data: &[u8]) -> Result<()> {
    fs::create_dir_all(STATE_DIR)?;
    plat::set_mode(Path::new(STATE_DIR), 0o700)?;
    let tmp = format!("{path}.tmp");
    {
        let mut f = plat::create_mode(fs::OpenOptions::new().write(true).create(true).truncate(true), 0o600).open(&tmp)?;
        f.write_all(data)?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Parent snapshot (the newest restore point). The agent keeps the last one it committed;
/// the server only sends the manifest when that is no longer the newest one.
/// The parent manifest, from the local cache while it is still the newest. A cached manifest
/// with the other kind of chunk ids (the repository was migrated) is not used.
pub(super) fn fetch_parent(c: &Client, keyed: bool) -> Result<Option<Snapshot>> {
    let cached: Option<Snapshot> = fs::read(PARENT_CACHE)
        .ok()
        .and_then(|z| zstd::decode_all(&z[..]).ok())
        .and_then(|j| serde_json::from_slice::<Snapshot>(&j).ok())
        .filter(|s| s.keyed == keyed);
    let have = cached.as_ref().map(|s| s.id.as_str()).unwrap_or("");
    let (status, z) = c.get_status(&format!("/api/agent/parent?have={have}"))?;
    if status == 204 && cached.is_some() {
        return Ok(cached);
    }
    if z.is_empty() {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&crate::repo::decode_limited(
        &z,
        super::restore::MANIFEST_LIMIT,
    )?)?)
}

/// Entries of an interrupted backup whose chunks the server still has: files with unchanged
/// metadata are not read again when the backup is retried.
#[derive(Serialize, Deserialize, Default)]
pub(super) struct CheckpointFile {
    /// written by a full backup (whose entries were all read, not reused)
    full: bool,
    entries: Vec<Entry>,
}

pub(super) fn load_checkpoint(c: &Client, full: bool) -> HashMap<String, Entry> {
    let fresh = fs::metadata(CHECKPOINT)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(48 * 3600));
    if !fresh {
        let _ = fs::remove_file(CHECKPOINT);
        return HashMap::new();
    }
    let cp: CheckpointFile = fs::read(CHECKPOINT)
        .ok()
        .and_then(|z| zstd::decode_all(&z[..]).ok())
        .and_then(|j| serde_json::from_slice(&j).ok())
        .unwrap_or_default();
    // A full backup reads every file: only resume one from an interrupted full backup.
    if full && !cp.full {
        return HashMap::new();
    }
    let entries = cp.entries;
    // Chunks of an unfinished run are unreferenced, so maintenance may have removed them.
    let uniq: Vec<String> = entries
        .iter()
        .flat_map(|e| e.chunks.iter().cloned())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut missing: HashSet<String> = HashSet::new();
    for part in uniq.chunks(2000) {
        match c.post_json::<_, Vec<String>>("/api/agent/missing", &part) {
            Ok(m) => missing.extend(m),
            Err(_) => return HashMap::new(),
        }
    }
    entries
        .into_iter()
        .filter(|e| e.kind == 'f' && !e.chunks.iter().any(|h| missing.contains(h)))
        .map(|e| (e.path.clone(), e))
        .collect()
}

/// Saves the entries walked so far every few minutes (after their chunks are uploaded).
pub(super) struct Checkpoint {
    every: Duration,
    last: Instant,
    full: bool,
    /// a local write failed: no more checkpoints this run (the backup itself goes on)
    off: bool,
}

impl Checkpoint {
    pub(super) fn new(full: bool) -> Checkpoint {
        let secs = std::env::var("RBACKUP_CHECKPOINT_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(300);
        Checkpoint {
            every: Duration::from_secs(secs),
            last: Instant::now(),
            full,
            off: false,
        }
    }
    pub(super) fn due(&self) -> bool {
        !self.off && self.last.elapsed() >= self.every
    }
    /// Upload failures are fatal; a failing local write only disables checkpoints.
    pub(super) fn save(&mut self, up: &mut Uploader, entries: &[Entry], rep: &mut Reporter) -> Result<()> {
        up.flush()?;
        let cp = CheckpointFile {
            full: self.full,
            entries: entries
                .iter()
                .filter(|e| e.kind == 'f' && !e.path.starts_with("/_db/"))
                .cloned()
                .collect(),
        };
        let written = serde_json::to_vec(&cp)
            .map_err(anyhow::Error::from)
            .and_then(|j| Ok(zstd::encode_all(&j[..], 3)?))
            .and_then(|z| write_state(CHECKPOINT, &z));
        if let Err(e) = written {
            rep.log(format!("checkpoint not written ({e:#}); this run cannot be resumed"));
            self.off = true;
        }
        self.last = Instant::now();
        Ok(())
    }
}

/// Per-run file counts for the session details.
#[derive(Default, Serialize)]
pub(super) struct Stats {
    files: u64,
    unchanged: u64,
    resumed: u64,
    new_files: u64,
    changed: u64,
    deleted: u64,
}

pub(super) struct Opts<'a> {
    full: bool,
    per_db_dumps: bool,
    one_fs: bool,
    fs_snapshot: bool,
    tag: String,
    prev: &'a HashMap<&'a str, &'a Entry>,
    resume: &'a HashMap<String, Entry>,
    /// ignore patterns of the job
    ignore: &'a [String],
    /// database containers with point-in-time recovery
    pitr: &'a [String],
}

pub(super) fn backup(c: &Client, b: &BackupJob, rep: &mut Reporter) -> Result<serde_json::Value> {
    let BackupJob {
        job,
        ref snapshot_id,
        full,
        ref includes,
        ref excludes,
        stop_services: ref stop,
        bwlimit_kbit,
        one_fs,
        fs_snapshot,
        per_db_dumps,
        ref chunk_ids,
        ref ignore,
        ref pitr,
    } = *b;
    let ids = ChunkIds::from_wire(chunk_ids)?;
    let started = crate::clock::now();
    let hostname = plat::hostname();
    let parent = fetch_parent(c, ids.keyed())?;
    // Borrowed, not copied: on small hosts a second copy of a large manifest means swapping.
    let prev: HashMap<&str, &Entry> = parent
        .as_ref()
        .map(|p| p.entries.iter().map(|e| (e.path.as_str(), e)).collect())
        .unwrap_or_default();
    let resume = load_checkpoint(c, full);
    let limiter = upload::Limiter::new(bwlimit_kbit);
    let _ = rep.live.limiter.set(limiter.clone());
    let mut up = Uploader::new(c, Some(limiter), rep.live.clone());
    up.ids = ids;
    // Chunks of the parent snapshot exist on the server (the server verified them at commit
    // and drops entries with chunks it lost from the parent it sends).
    for e in prev.values().copied().chain(resume.values()) {
        up.known.extend(e.chunks.iter().cloned());
    }
    rep.log(format!(
        "{} backup of {hostname}, parent {}{}",
        if full { "full" } else { "incremental" },
        parent.as_ref().map(|p| p.id.as_str()).unwrap_or("none"),
        if bwlimit_kbit > 0 {
            format!(", upload limit {bwlimit_kbit} kbit/s")
        } else {
            String::new()
        }
    ));
    if !resume.is_empty() {
        rep.log(format!(
            "resuming: {} files of an interrupted run are already uploaded",
            resume.len()
        ));
    }

    // unpredictable and created fresh: another local user cannot prepare it in advance
    let tmpdir = PathBuf::from(format!("{STAGING}/rbackup-{job}-{:016x}", rand::random::<u64>()));
    fs::create_dir_all(STAGING)?;
    plat::create_private_dir(&tmpdir)?;
    // Staged database copies: private to the agent, and not a directory another user prepared.
    #[cfg(unix)]
    {
        let m = fs::symlink_metadata(&tmpdir)?;
        if !m.is_dir() || std::os::unix::fs::MetadataExt::uid(&m) != plat::euid() {
            bail!("{} is not a directory owned by the agent", tmpdir.display());
        }
        fs::set_permissions(&tmpdir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    }
    let o = Opts {
        full,
        per_db_dumps,
        one_fs,
        fs_snapshot,
        tag: job.to_string(),
        prev: &prev,
        resume: &resume,
        ignore,
        pitr,
    };
    let res = backup_inner(&mut up, &o, includes, excludes, stop, &tmpdir, rep);
    let parent_id = parent.as_ref().map(|p| p.id.clone());
    drop(o);
    drop(prev);
    drop(parent); // free the old manifest before the new one is serialised
    let _ = fs::remove_dir_all(&tmpdir);
    let (entries, warnings, dbs, containers, stats) = res?;

    let snap = Snapshot {
        id: snapshot_id.to_string(),
        host: String::new(), // filled in by the server from the agent identity
        kind: if full { "full" } else { "incremental" }.into(),
        started,
        finished: crate::clock::now(),
        parent: parent_id,
        entries,
        warnings: warnings.clone(),
        containers,
        xattrs: true,
        keyed: ids.keyed(),
    };
    let json = serde_json::to_vec(&snap)?;
    let z = zstd::encode_all(&json[..], 3)?;
    c.send_bytes("POST", &format!("/api/agent/job/{job}/snapshot"), &z)?;
    // Committed: this is the next run's parent, the checkpoint is obsolete.
    if let Err(e) = write_state(PARENT_CACHE, &z) {
        rep.log(format!("could not cache the manifest locally: {e:#}"));
    }
    let _ = fs::remove_file(CHECKPOINT);
    let files = snap.entries.iter().filter(|e| e.kind == 'f').count();
    let size: u64 = snap.entries.iter().map(|e| e.size).sum();
    rep.totals(up.bytes_new(), up.bytes_read);
    rep.log(format!(
        "done: {files} files, {size} bytes, {} bytes read, {} new bytes uploaded, {} warnings",
        up.bytes_read,
        up.bytes_new(),
        warnings.len()
    ));
    Ok(
        serde_json::json!({"files": files, "size": size, "bytes_new": up.bytes_new(), "bytes_read": up.bytes_read,
        "warnings": warnings, "dbs": dbs, "stats": stats}),
    )
}

pub(super) type Inner = (Vec<Entry>, Vec<String>, Vec<DbInfo>, Vec<crate::repo::Container>, Stats);

pub(super) fn backup_inner(
    up: &mut Uploader,
    o: &Opts,
    includes: &[String],
    excludes: &[String],
    stop: &[String],
    tmpdir: &Path,
    rep: &mut Reporter,
) -> Result<Inner> {
    let mut warnings: Vec<String> = vec![];
    // Windows paths (`C:/Users`) as restore point paths (`/C:/Users`)
    let logical = |l: Vec<String>| l.iter().map(|p| plat::to_logical(p)).collect::<Vec<_>>();
    let includes = &logical(expand_volumes(includes, rep, &mut warnings));
    let excludes = &logical(expand_volumes(excludes, rep, &mut warnings));
    let mut entries: Vec<Entry> = vec![];
    let now = crate::clock::now_nanos();

    // 1. Databases: logical dumps streamed straight into the snapshot.
    let ctrs = db::containers();
    let containers = ctrs
        .iter()
        .map(|c| crate::repo::Container {
            name: c.name.clone(),
            image: c.image.clone(),
            mounts: c.mounts.clone(),
        })
        .collect();
    let dbs = db::detect(&ctrs);
    // log streamers first: they must already run when the base backups below are taken
    for w in super::pitr::sync(&ctrs, &dbs, o.pitr) {
        rep.log(format!("WARNING {w}"));
        warnings.push(w);
    }
    let mut db_excludes = vec![];
    for d in &dbs {
        let label = if d.container.is_empty() {
            format!("native {}", d.engine)
        } else {
            format!("{} ({})", d.container, d.engine)
        };
        if d.method == "bgsave" {
            match db::redis_bgsave(d, &ctrs) {
                Ok(()) => rep.log(format!("redis BGSAVE ok: {label}")),
                Err(e) => warnings.push(format!("redis BGSAVE {label}: {e:#}")),
            }
            continue;
        }
        let mut last_err = None;
        for tcp in [false, true] {
            if tcp && d.engine != "postgres" {
                break;
            }
            let pitr = !d.container.is_empty() && o.pitr.contains(&d.container);
            match dump_one(up, d, &ctrs, tcp, tmpdir, now, pitr) {
                Ok(e) => {
                    rep.log(format!("dumped {label}: {} bytes", e.size));
                    entries.push(e);
                    if pitr && d.engine == "postgres" {
                        match db::pg_basebackup_cmd(d, &ctrs).and_then(|a| stream_cmd(up, &a, tmpdir)) {
                            Ok((chunks, hash, size)) => {
                                rep.log(format!("base backup for point-in-time recovery of {label}: {size} bytes"));
                                entries.push(file_entry(format!("/_db/{}/pitr-base.tar", d.container), size, chunks, hash, now));
                            }
                            Err(e) => warnings.push(format!(
                                "base backup {label}: {e:#} (no point-in-time recovery from this restore point)"
                            )),
                        }
                    }
                    if d.engine == "postgres" && o.per_db_dumps {
                        dump_each_db(up, d, &ctrs, tcp, tmpdir, now, rep, &mut entries, &mut warnings);
                    }
                    if !d.data_dir.is_empty() {
                        db_excludes.push(d.data_dir.clone());
                    }
                    last_err = None;
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(e) = last_err {
            warnings.push(format!("DB DUMP FAILED {label}: {e:#} (raw files kept instead)"));
            rep.log(format!("DB dump failed {label}: {e:#}"));
        }
        rep.tick(format!("dumping databases ({} done)", entries.len()), up.bytes_new(), up.bytes_read)?;
    }

    // 2. Stop-fallback services (restarted by the guard no matter how we leave).
    let mut stopped = Stopped(vec![]);
    for s in stop {
        let is_docker = ctrs.iter().any(|c| &c.name == s);
        let r = if is_docker {
            db::run(&["docker", "stop", "-t", "60", s])
        } else {
            db::run(&["systemctl", "stop", s])
        };
        match r {
            Ok(_) => {
                rep.log(format!("stopped {s}"));
                stopped.0.push((is_docker, s.clone()));
            }
            Err(e) => warnings.push(format!("could not stop {s}: {e:#}")),
        }
    }
    let stop_started = Instant::now();

    // 3. File walk.
    let mut ex: Vec<String> = excludes.to_vec();
    ex.extend(pseudo_mounts());
    ex.extend(db_excludes);
    ex.push(plat::to_logical(&tmpdir.to_string_lossy()));
    ex.push(plat::to_logical(
        Path::new(CONFIG).parent().and_then(Path::to_str).unwrap_or("/etc/rbackup"),
    ));
    ex.push(plat::to_logical(STATE_DIR));
    let ex = Excludes::new(ex).with_ignore(o.ignore);
    if !o.ignore.is_empty() {
        rep.log(format!("ignoring {}", o.ignore.join(" ")));
    }
    let mut stats = Stats::default();
    // status for the time until the first file is done (one huge file can take minutes)
    rep.tick("reading files".into(), up.bytes_new(), up.bytes_read)?;
    let walk_res = walk(up, o, includes, &ex, tmpdir, rep, &mut entries, &mut warnings, &mut stats);

    let downtime = stop_started.elapsed().as_secs();
    let had_stops = !stopped.0.is_empty();
    for l in stopped.restart() {
        if l.starts_with("ERROR") {
            warnings.push(l.clone());
        }
        rep.log(l);
    }
    if had_stops {
        rep.log(format!("services were stopped for {downtime}s"));
    }
    walk_res?;
    up.flush()?;
    Ok((entries, warnings, dbs, containers, stats))
}

/// A regular file entry for generated data (dumps, base backups, logs), root-owned and private.
pub(super) fn file_entry(path: String, size: u64, chunks: Vec<String>, hash: String, mtime: i64) -> Entry {
    Entry {
        path,
        kind: 'f',
        mode: 0o600,
        uid: 0,
        gid: 0,
        mtime,
        ctime: mtime,
        ino: 0,
        size,
        target: None,
        chunks,
        hash: Some(hash),
        sqlite: false,
        xattrs: vec![],
        sparse: false,
        wal: None,
    }
}

pub(super) fn dump_one(up: &mut Uploader, d: &DbInfo, ctrs: &[db::Ctr], tcp: bool, tmpdir: &Path, now: i64, pitr: bool) -> Result<Entry> {
    // a dump that fails half way is refused by stream_cmd, never stored as if complete
    let (chunks, hash, size) = stream_cmd(up, &db::dump_cmd(d, ctrs, tcp, pitr)?, tmpdir)?;
    if size == 0 {
        bail!("empty dump");
    }
    let who = if d.container.is_empty() { "host" } else { d.container.as_str() };
    let ext = if d.engine == "mongo" { "archive" } else { "sql" };
    Ok(file_entry(format!("/_db/{who}/{}.{ext}", d.engine), size, chunks, hash, now))
}

/// Every database of a Postgres server on its own (pg_dump -Fc), next to the full
/// pg_dumpall: lets one database or one table be restored. Failures are warnings only.
#[allow(clippy::too_many_arguments)]
pub(super) fn dump_each_db(
    up: &mut Uploader,
    d: &DbInfo,
    ctrs: &[db::Ctr],
    tcp: bool,
    tmpdir: &Path,
    now: i64,
    rep: &mut Reporter,
    entries: &mut Vec<Entry>,
    warnings: &mut Vec<String>,
) {
    let names = match db::pg_list_cmd(d, ctrs, tcp).and_then(|a| {
        let args: Vec<&str> = a.iter().map(String::as_str).collect();
        db::run(&args)
    }) {
        Ok(out) => out,
        Err(e) => {
            warnings.push(format!("listing databases of {}: {e:#}", d.container));
            return;
        }
    };
    let who = if d.container.is_empty() { "host" } else { d.container.as_str() };
    for name in names.lines().map(str::trim).filter(|n| !n.is_empty()) {
        if !db::valid_db_name(name) {
            rep.log(format!("database {name:?} has an unusual name: only in the full dump"));
            continue;
        }
        let r = db::pg_dump_db_cmd(d, ctrs, tcp, name).and_then(|args| stream_cmd(up, &args, tmpdir));
        match r {
            Ok((chunks, hash, size)) => entries.push(file_entry(format!("/_db/{who}/postgres/{name}.dump"), size, chunks, hash, now)),
            Err(e) => warnings.push(format!("pg_dump {name} in {who}: {e:#} (still in the full dump)")),
        }
    }
}

/// Run a command and chunk its stdout; fails on a non-zero exit (a partial dump is useless).
pub(super) fn stream_cmd(up: &mut Uploader, args: &[String], tmpdir: &Path) -> Result<(Vec<String>, String, u64)> {
    let errf = tmpdir.join(format!("cmd-err-{}", rand::random::<u32>()));
    let mut child = db::command(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&errf)?)
        .spawn()?;
    let out = child.stdout.take().context("no stdout")?;
    let streamed = up.stream(out);
    let status = child.wait()?;
    let err = fs::read_to_string(&errf).unwrap_or_default();
    let _ = fs::remove_file(&errf);
    let r = streamed?;
    if !status.success() {
        bail!("exit {status}: {}", err.lines().rev().take(3).collect::<Vec<_>>().join(" | "));
    }
    Ok(r)
}

/// Fingerprint of a SQLite database on disk: size and mtime of the file and of its -wal
/// ("-" when there is none), and whether either changed in the last 2 s.
pub(super) fn sqlite_source(db: &Path) -> Option<(String, bool)> {
    let m = fs::metadata(db).ok()?;
    let now = crate::clock::now_nanos();
    let fresh = |t: i64| now - t < 2_000_000_000;
    let t = plat::mtime(&m);
    let (wal, wal_fresh) = match fs::metadata(format!("{}-wal", db.display())) {
        Ok(w) => {
            let wt = plat::mtime(&w);
            (format!("{}:{wt}", w.len()), fresh(wt))
        }
        Err(_) => ("-".into(), false),
    };
    Some((format!("{}:{t}|{wal}", m.len()), fresh(t) || wal_fresh))
}

/// Fingerprint for the entry: only when it was the same before the copy and after its upload
/// (a transaction committed meanwhile would not be in the copy) and nothing changed in the
/// last 2 s (a write in the same timestamp tick could go unseen).
pub(super) fn sqlite_signature(before: Option<(String, bool)>, after: Option<(String, bool)>) -> Option<String> {
    match (before, after) {
        (Some((a, false)), Some((b, false))) if a == b => Some(a),
        _ => None,
    }
}

/// A SQLite database whose file and -wal are unchanged since its online copy was taken.
/// (The entry's size is the copy's; the fingerprint carries the source file's size.)
pub(super) fn reusable_sqlite(p: &Entry, en: &Entry, path: &Path) -> bool {
    p.sqlite
        && p.wal.is_some()
        && p.mtime == en.mtime
        && p.ctime == en.ctime
        && p.ino == en.ino
        && !p.chunks.is_empty()
        && sqlite_source(path).map(|s| s.0) == p.wal
}

/// Unchanged since `p` was captured (same size, times and inode): its chunks can be reused.
pub(super) fn reusable(p: &Entry, en: &Entry) -> bool {
    p.kind == 'f'
        && p.size == en.size
        && p.mtime == en.mtime
        && p.ctime == en.ctime
        && p.ino == en.ino
        && !p.sqlite
        && (p.size == 0 || !p.chunks.is_empty())
}

/// Take over the stored content of `p`. For an unchanged database that is its earlier online
/// copy, whose size is not that of the live file.
pub(super) fn reuse(en: &mut Entry, p: &Entry) {
    en.chunks = p.chunks.clone();
    en.hash = p.hash.clone();
    en.size = p.size;
    en.sqlite = p.sqlite;
    en.wal = p.wal.clone();
}

/// Where to read each include from: (walk root, path it has on the live system, stay on one
/// filesystem). With filesystem snapshots, each filesystem below the include is read from
/// its own snapshot where the filesystem supports it.
pub(super) fn walk_roots(
    o: &Opts,
    inc: &str,
    ex: &Excludes,
    tmpdir: &Path,
    snaps: &mut Vec<fsx::FsSnapshot>,
    rep: &mut Reporter,
    warnings: &mut Vec<String>,
) -> Vec<(PathBuf, String, bool)> {
    if !o.fs_snapshot {
        return vec![(plat::native(inc), inc.to_string(), o.one_fs)];
    }
    let ms = fsx::mounts();
    if snaps.is_empty() {
        // Snapshots left behind by an agent that was killed mid-backup.
        for l in fsx::cleanup_stale(&ms) {
            rep.log(l);
        }
    }
    let inc_t = if inc.len() > 1 { inc.trim_end_matches('/') } else { inc };
    let segs = if o.one_fs {
        vec![inc_t.to_string()]
    } else {
        fsx::segments(&ms, inc_t, |p| ex.matches(p))
    };
    let mut roots = vec![];
    for seg in segs {
        let Some(m) = fsx::mount_of(&ms, &seg) else {
            roots.push((plat::native(&seg), seg, true));
            continue;
        };
        if !snaps.iter().any(|s| s.mount_point == m.point) {
            match fsx::snapshot(m, &format!("{}-{}", o.tag, snaps.len()), tmpdir) {
                Ok(Some(s)) => {
                    rep.log(format!("{} snapshot of {} for this backup", s.kind, m.point));
                    snaps.push(s);
                }
                Ok(None) => rep.log(format!("no snapshot support for {} ({}), reading it live", m.point, m.fstype)),
                Err(e) => warnings.push(format!("snapshot of {} failed, read live instead: {e:#}", m.point)),
            }
        }
        let root = match snaps.iter().find(|s| s.mount_point == m.point) {
            Some(s) => plat::join(&s.root, seg.get(m.point.len()..).unwrap_or("")),
            None => plat::native(&seg),
        };
        roots.push((root, seg, true));
    }
    roots
}

#[allow(clippy::too_many_arguments)]
pub(super) fn walk(
    up: &mut Uploader,
    o: &Opts,
    includes: &[String],
    ex: &Excludes,
    tmpdir: &Path,
    rep: &mut Reporter,
    entries: &mut Vec<Entry>,
    warnings: &mut Vec<String>,
    stats: &mut Stats,
) -> Result<()> {
    let mut sqlite_dbs: HashSet<String> = HashSet::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut ck = Checkpoint::new(o.full);
    // Snapshots are removed (dropped) when the walk ends, however it ends.
    let mut snaps: Vec<fsx::FsSnapshot> = vec![];
    for inc in includes {
        if cfg!(windows) && !plat::drive(inc) {
            warnings.push(format!("{inc}: a Windows include starts with a drive, e.g. C:/Users"));
            continue;
        }
        let ex = &ex.for_include(inc);
        let roots = walk_roots(o, inc, ex, tmpdir, &mut snaps, rep, warnings);
        // Mount points walked as their own root: a snapshot of the parent filesystem would show
        // what is hidden under them on the parent volume.
        let mount_roots: Vec<String> = roots.iter().map(|r| r.1.clone()).collect();
        for (root, logical_root, same_fs) in roots {
            let mut it = walkdir::WalkDir::new(&root)
                .follow_links(false)
                .same_file_system(same_fs)
                .into_iter()
                .filter_entry(|e| {
                    let lp = fsx::logical(&root, &logical_root, e.path());
                    !ex.matches(&lp) && (lp == logical_root || !mount_roots.contains(&lp))
                });
            while let Some(e) = it.next() {
                let e = match e {
                    Ok(e) => e,
                    Err(err) => {
                        // Files deleted while we walk are normal churn, not a problem; a missing
                        // include itself (typo, renamed folder) is.
                        let vanished = err.depth() > 0 && err.io_error().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                        if !vanished && warnings.len() < 1000 {
                            warnings.push(format!("walk: {err}"));
                        }
                        continue;
                    }
                };
                // Paths are stored as text: a lossy name (two names differing in one invalid byte become the same text) would
                // restore under a wrong name or hide a second file, so say so instead.
                if e.path().to_str().is_none() {
                    warnings.push(format!("{}: name is not valid UTF-8, not backed up", e.path().to_string_lossy()));
                    if e.file_type().is_dir() {
                        it.skip_current_dir();
                    }
                    continue;
                }
                let path = fsx::logical(&root, &logical_root, e.path());
                if !seen.insert(path.clone()) {
                    continue;
                }
                let m = match e.metadata() {
                    Ok(m) => m,
                    Err(err) => {
                        if err.io_error().is_none_or(|e| e.kind() != std::io::ErrorKind::NotFound) {
                            warnings.push(format!("{path}: {err}"));
                        }
                        continue;
                    }
                };
                let ft = m.file_type();
                let kind = if ft.is_dir() {
                    'd'
                } else if ft.is_symlink() {
                    'l'
                } else if ft.is_file() {
                    'f'
                } else {
                    continue; // devices, sockets, FIFOs
                };
                let mut en = meta_entry(&path, &m, kind);
                // Read for unchanged files too, or incrementals would drop them until the next full.
                en.xattrs = fsx::read_xattrs(e.path());
                if kind == 'l' {
                    en.target = fs::read_link(e.path()).ok().map(|t| t.to_string_lossy().into_owned());
                }
                if kind != 'f' {
                    entries.push(en);
                    continue;
                }
                stats.files += 1;
                let from_parent = if o.full {
                    None
                } else {
                    o.prev
                        .get(path.as_str())
                        .copied()
                        .filter(|p| reusable(p, &en) || reusable_sqlite(p, &en, e.path()))
                };
                let from_resume = || o.resume.get(&path).filter(|p| reusable(p, &en));
                if let Some(p) = from_parent.or_else(from_resume) {
                    if from_parent.is_some() {
                        stats.unchanged += 1;
                    } else {
                        stats.resumed += 1;
                    }
                    reuse(&mut en, p);
                    if p.sqlite {
                        sqlite_dbs.insert(path.clone());
                    }
                    entries.push(en);
                } else {
                    let read = plat::open_regular(e.path()).map_err(anyhow::Error::from).and_then(|(f, m)| {
                        // owner and mode of the file that is read, whatever its name led to before
                        en = Entry {
                            xattrs: std::mem::take(&mut en.xattrs),
                            ..meta_entry(&path, &m, 'f')
                        };
                        file_content(up, f, &m, e.path(), tmpdir)
                    });
                    match read {
                        Ok((chunks, hash, size, sqlite, copied, warn, sig)) => {
                            // A database is never reused by incrementals (WAL writes keep the
                            // mtime); its -wal/-shm are only dropped when the online copy worked.
                            en.sqlite = sqlite;
                            if copied {
                                sqlite_dbs.insert(path.clone());
                                en.wal = sig;
                            }
                            if let Some(w) = warn {
                                warnings.push(w);
                            }
                            if o.prev.get(path.as_str()).is_some_and(|p| p.kind == 'f') {
                                stats.changed += 1;
                            } else {
                                stats.new_files += 1;
                            }
                            en.chunks = chunks;
                            en.hash = Some(hash);
                            en.size = size;
                            entries.push(en);
                        }
                        Err(err) => {
                            let vanished = err
                                .downcast_ref::<std::io::Error>()
                                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                            if !vanished {
                                warnings.push(format!("{path}: {err:#}"));
                            }
                        }
                    }
                }
                // Time-based: few large files must report progress as well as many small ones.
                if rep.due() {
                    if ck.due() {
                        ck.save(up, entries, rep)?;
                    }
                    rep.tick(
                        format!(
                            "{} files ({} unchanged), {} MiB read",
                            stats.files,
                            stats.unchanged + stats.resumed,
                            up.bytes_read >> 20
                        ),
                        up.bytes_new(),
                        up.bytes_read,
                    )?;
                }
            }
        }
    }
    drop(snaps);
    stats.deleted = o
        .prev
        .values()
        .filter(|p| p.kind == 'f' && !p.path.starts_with("/_db/") && !seen.contains(&p.path))
        .count() as u64;
    // A copy made with the backup API is self-contained: restoring an old WAL/journal next
    // to it would corrupt it, so leave those out.
    if !sqlite_dbs.is_empty() {
        entries.retain(|e| {
            let base = e
                .path
                .strip_suffix("-wal")
                .or_else(|| e.path.strip_suffix("-shm"))
                .or_else(|| e.path.strip_suffix("-journal"));
            !base.is_some_and(|b| sqlite_dbs.contains(b))
        });
        rep.log(format!(
            "{} SQLite databases copied with the online backup API (or unchanged since)",
            sqlite_dbs.len()
        ));
    }
    rep.log(format!(
        "{} files walked: {} unchanged, {} resumed, {} new, {} changed, {} deleted since parent",
        stats.files, stats.unchanged, stats.resumed, stats.new_files, stats.changed, stats.deleted
    ));
    Ok(())
}

/// (chunks, hash, size, is a SQLite database, captured with the online backup API, warning,
/// source fingerprint for reusing the copy)
pub(super) type Content = (Vec<String>, String, u64, bool, bool, Option<String>, Option<String>);

pub(super) fn file_content(up: &mut Uploader, f: fs::File, m: &fs::Metadata, p: &Path, tmpdir: &Path) -> Result<Content> {
    let mut sqlite_warn = None;
    let sqlite = m.len() <= SQLITE_MAX && is_sqlite(&f, m.len());
    if sqlite {
        let before = sqlite_source(p);
        match plat::real_path(&f, p).map_err(Into::into).and_then(|p| sqlite_copy(&p, tmpdir)) {
            Ok(copy) => {
                let r = fs::File::open(&copy).map_err(Into::into).and_then(|f| up.file(f));
                let _ = fs::remove_file(&copy);
                let (c, h, s) = r?;
                let sig = sqlite_signature(before, sqlite_source(p));
                return Ok((c, h, s, true, true, None, sig));
            }
            Err(e) => {
                sqlite_warn = Some(format!(
                    "SQLITE COPY FAILED {}: {e:#} (raw copy kept, may be inconsistent)",
                    p.display()
                ))
            }
        }
    }
    let (c, h, s) = up.file(f)?;
    Ok((c, h, s, sqlite, false, sqlite_warn, None))
}
