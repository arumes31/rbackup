//! Point-in-time recovery on the agent. A sidecar container per opted-in database shares the
//! database container's network and streams its transaction log into a spool on the host:
//! `pg_receivewal` (WAL segments, `.partial` while being written) or `mariadb-binlog` /
//! `mysqlbinlog --raw --stop-never` (binlog files). It restarts with Docker
//! (`--restart unless-stopped`), so the log keeps flowing while the agent restarts. A log
//! upload job sends the spool as a log manifest and then deletes what is complete.
//!
//! shortcut: databases in containers only (the streamer runs from the database's own image);
//! native services would need the client tools on the host.

use super::*;

const SPOOL: &str = "/var/lib/rbackup/pitr";
const PREFIX: &str = "rbackup-pitr-";

/// Streamer script for MySQL/MariaDB: continue with the newest spooled file (or the last one
/// uploaded), else start at the server's current binlog.
const MYSQL_STREAM_SH: &str = r#"cd /spool || exit 1
B="$(command -v mariadb-binlog || command -v mysqlbinlog)"; C="$(command -v mariadb || command -v mysql)"
last=$(ls | sort | tail -n 1)
[ -n "$last" ] || last=$(cat .last 2>/dev/null)
[ -n "$last" ] || last=$("$C" -h127.0.0.1 -u"$RB_USER" -N -e 'SHOW BINARY LOGS' | tail -n 1 | cut -f1)
[ -n "$last" ] || { echo "no binary log: start the server with --log-bin"; sleep 60; exit 1; }
exec "$B" -h127.0.0.1 -u"$RB_USER" --read-from-remote-server --raw --stop-never --result-file=/spool/ "$last""#;

fn spool(ctr: &str) -> PathBuf {
    Path::new(SPOOL).join(ctr)
}

fn args(a: &[String]) -> Vec<&str> {
    a.iter().map(String::as_str).collect()
}

/// Spooled log files (no dot files), sorted by name.
fn spooled(dir: &Path) -> Result<Vec<(String, fs::Metadata)>> {
    let mut v = vec![];
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        let m = e.metadata()?;
        if !name.starts_with('.') && m.is_file() {
            v.push((name, m));
        }
    }
    v.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(v)
}

/// Leave a note in a spool. The streamer container can write there: a link it put under that
/// name is replaced, never followed (it would lead root's write to any file of the host).
pub(super) fn note(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(dir.parent().unwrap_or(dir))?;
    f.write_all(data)?;
    f.persist(dir.join(name))?;
    Ok(())
}

/// Bring the streamers in line with `wanted` (container names): start missing ones, recreate
/// ones whose database container changed, remove the others (with their spool). Returns
/// warnings.
pub(super) fn sync(ctrs: &[db::Ctr], dbs: &[DbInfo], wanted: &[String]) -> Vec<String> {
    let mut warn = vec![];
    for name in wanted {
        let d = dbs
            .iter()
            .find(|d| &d.container == name && matches!(d.engine.as_str(), "postgres" | "mysql"));
        let r = match d {
            Some(d) => ensure(ctrs, d),
            None => Err(anyhow!("no running PostgreSQL or MySQL/MariaDB container of that name")),
        };
        if let Err(e) = r {
            warn.push(format!("point-in-time recovery for {name}: {e:#}"));
        }
    }
    if let Ok(out) = db::run(&["docker", "ps", "-a", "--format", "{{.Names}}", "--filter", "label=rbackup=pitr"]) {
        for n in out.lines().map(str::trim).filter(|n| !n.is_empty()) {
            let ctr = n.strip_prefix(PREFIX).unwrap_or(n);
            if !wanted.iter().any(|w| w == ctr) {
                let _ = db::run(&["docker", "rm", "-f", n]);
                let _ = fs::remove_dir_all(spool(ctr));
            }
        }
    }
    warn
}

/// Start the streamer of database container `d` unless it already runs for this container.
fn ensure(ctrs: &[db::Ctr], d: &DbInfo) -> Result<()> {
    let c = ctrs.iter().find(|c| c.name == d.container).context("container is not running")?;
    let id = db::run(&["docker", "inspect", "-f", "{{.Id}}", &c.name])?.trim().to_string();
    let name = format!("{PREFIX}{}", c.name);
    let state = db::run(&[
        "docker",
        "inspect",
        "-f",
        "{{.State.Running}} {{index .Config.Labels \"rbackup.db\"}}",
        &name,
    ])
    .unwrap_or_default();
    if state.trim() == format!("true {id}") {
        return Ok(());
    }
    let _ = db::run(&["docker", "rm", "-f", &name]);
    let dir = spool(&c.name);
    fs::create_dir_all(&dir)?;
    // raw logs hold database contents: the state directory stays owner-only
    plat::set_mode(Path::new(STATE_DIR), 0o700)?;
    let s = |x: &str| x.to_string();
    let mut a = vec![
        s("docker"),
        s("run"),
        s("-d"),
        s("--name"),
        name.clone(),
        s("--restart"),
        s("unless-stopped"),
    ];
    a.extend([s("--network"), format!("container:{}", c.name), s("--label"), s("rbackup=pitr")]);
    a.extend([
        s("--label"),
        format!("rbackup.db={id}"),
        s("-v"),
        format!("{}:/spool", dir.display()),
    ]);
    match d.engine.as_str() {
        "postgres" => {
            let (env, conn) = db::pg_conn(c, true);
            for e in env {
                a.extend([s("-e"), e]);
            }
            a.extend([s("--entrypoint"), s("pg_receivewal"), c.image.clone(), s("-D"), s("/spool")]);
            a.extend(conn);
        }
        _ => {
            let (user, pw) = db::mysql_login(c);
            a.extend([s("-e"), format!("RB_USER={user}")]);
            if let Some(pw) = pw {
                a.extend([s("-e"), format!("MYSQL_PWD={pw}")]);
            }
            a.extend([s("--entrypoint"), s("sh"), c.image.clone(), s("-c"), s(MYSQL_STREAM_SH)]);
        }
    }
    db::run(&args(&a))?;
    // the base backup that follows must lie inside the streamed log
    for _ in 0..20 {
        if !spooled(&dir)?.is_empty() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let logs = db::run(&["docker", "logs", "--tail", "3", &name]).unwrap_or_default();
    bail!("the log streamer wrote nothing within 10 s: {}", logs.trim())
}

/// Upload the spooled logs of `wanted` as log manifest `snapshot_id`.
pub(super) fn upload(
    c: &Client,
    job: i64,
    snapshot_id: &str,
    wanted: &[String],
    ids: ChunkIds,
    rep: &mut Reporter,
) -> Result<serde_json::Value> {
    let ctrs = db::containers();
    let dbs = db::detect(&ctrs);
    let warnings = sync(&ctrs, &dbs, wanted);
    for w in &warnings {
        rep.log(format!("WARNING {w}"));
    }
    let started = crate::clock::now();
    // per container: engine, spool, files, what was uploaded last time
    let mut plan = vec![];
    for name in wanted {
        let Some(d) = dbs.iter().find(|d| &d.container == name) else {
            continue;
        };
        let dir = spool(name);
        let Ok(files) = spooled(&dir) else { continue };
        let prev: HashMap<String, (u64, i64)> = plat::open_regular(&dir.join(".uploaded"))
            .ok()
            .and_then(|(f, _)| serde_json::from_reader(std::io::BufReader::new(f.take(1 << 20))).ok())
            .unwrap_or_default();
        plan.push((name, d.engine.clone(), dir, files, prev));
    }
    let changed = plan
        .iter()
        .any(|(_, _, _, files, prev)| files.iter().any(|(f, m)| prev.get(f) != Some(&(m.len(), plat::mtime(m)))));
    if !changed {
        rep.log("no new log data");
        return Ok(serde_json::json!({"files": 0, "warnings": warnings}));
    }
    let mut up = Uploader::new(c, None, rep.live.clone());
    up.ids = ids;
    let (mut entries, mut complete, mut state) = (vec![], vec![], vec![]);
    for (name, engine, dir, files, _) in &plan {
        let newest = files.last().map(|f| f.0.clone());
        let mut uploaded = HashMap::new();
        for (f, m) in files {
            let mtime = plat::mtime(m);
            let (chunks, hash, size) = up.stream(plat::open_regular(&dir.join(f))?.0)?;
            entries.push(file_entry(format!("/_pitr/{name}/{engine}/{f}"), size, chunks, hash, mtime));
            // WAL: renamed from .partial when full; binlog: every file but the one being written
            let done = if engine == "postgres" {
                !f.ends_with(".partial")
            } else {
                Some(f) != newest.as_ref()
            };
            if done {
                complete.push(dir.join(f));
            } else {
                uploaded.insert(f.clone(), (size, mtime));
            }
        }
        state.push((dir.clone(), uploaded, newest));
        rep.tick(format!("uploading logs ({} files)", entries.len()), up.bytes_new(), up.bytes_read)?;
    }
    up.flush()?;
    let snap = Snapshot {
        id: snapshot_id.to_string(),
        host: String::new(),
        kind: "pitr".into(),
        started,
        finished: crate::clock::now(),
        parent: None,
        entries,
        warnings: warnings.clone(),
        containers: vec![],
        xattrs: false,
        keyed: ids.keyed(),
    };
    let z = zstd::encode_all(&serde_json::to_vec(&snap)?[..], 3)?;
    c.send_bytes("POST", &format!("/api/agent/job/{job}/snapshot"), &z)?;
    // stored on the server: complete files leave the spool
    for f in &complete {
        let _ = fs::remove_file(f);
    }
    for (dir, uploaded, newest) in state {
        let _ = note(&dir, ".uploaded", &serde_json::to_vec(&uploaded)?);
        if let Some(n) = newest {
            let _ = note(&dir, ".last", n.as_bytes());
        }
    }
    rep.totals(up.bytes_new(), up.bytes_read);
    rep.log(format!(
        "{} log files uploaded ({} complete, removed from the spool), {} new bytes",
        snap.entries.len(),
        complete.len(),
        up.bytes_new()
    ));
    Ok(serde_json::json!({"files": snap.entries.len(), "bytes_new": up.bytes_new(), "warnings": warnings}))
}

fn stop_time(time: i64, fmt: &str) -> Result<String> {
    Ok(jiff::Timestamp::from_second(time)?.strftime(fmt).to_string())
}

pub(super) fn restore(
    c: &Client,
    job: i64,
    engine: &str,
    target: &str,
    time: i64,
    ids: ChunkIds,
    rep: &mut Reporter,
) -> Result<serde_json::Value> {
    let entries = fetch_entries(c, job)?;
    let (base, logs) = entries.split_first().context("nothing to restore")?;
    rep.log(format!(
        "point-in-time restore to {} UTC: base {} ({} bytes), {} log files",
        stop_time(time, "%Y-%m-%d %H:%M:%S")?,
        base.path,
        base.size,
        logs.len()
    ));
    match engine {
        "postgres" => restore_pg(c, base, logs, target, time, ids, rep),
        "mysql" => restore_mysql(c, job, base, logs, target, time, ids, rep),
        e => bail!("no point-in-time restore for {e}"),
    }
}

/// A data directory at `target` that recovers until `time` when PostgreSQL starts on it.
fn restore_pg(
    c: &Client,
    base: &Entry,
    logs: &[Entry],
    target: &str,
    time: i64,
    ids: ChunkIds,
    rep: &mut Reporter,
) -> Result<serde_json::Value> {
    let dir = Path::new(target);
    if dir.symlink_metadata().is_ok() && fs::read_dir(dir).map(|mut d| d.next().is_some()).unwrap_or(true) {
        bail!("{target} exists and is not an empty directory");
    }
    fs::create_dir_all(dir)?;
    plat::set_mode(dir, 0o700)?;
    // the base tar is unpacked while it downloads
    let (rd, mut wr) = std::io::pipe()?;
    let (c2, base2, live) = (c.clone(), base.clone(), rep.live.clone());
    let feeder = std::thread::spawn(move || {
        let r = fetch_file(&c2, &base2, &mut wr, None, &mut 0, Some(&*live), ids);
        drop(wr);
        r
    });
    let mut ar = tar::Archive::new(rd);
    ar.set_preserve_permissions(true);
    ar.set_preserve_ownerships(true);
    let unpacked = ar.unpack(dir);
    drop(ar); // a failed unpack ends the download (broken pipe)
    feeder.join().map_err(|_| anyhow!("download thread panicked"))??;
    unpacked.context("unpacking the base backup")?;
    // The base comes from the database container. Links are normal in it (tablespaces), but one
    // under a name used below would lead root's reads and writes out of the data directory.
    for name in ["PG_VERSION", "postgresql.auto.conf", "recovery.signal"] {
        if dir.join(name).symlink_metadata().is_ok_and(|m| !m.is_file()) {
            bail!("the base backup holds {name} as something other than a file: not used");
        }
    }
    let owner = fs::metadata(dir.join("PG_VERSION")).context("the base backup has no PG_VERSION")?;
    let (_, uid, gid, _) = plat::unix_meta(&owner);
    // always a new folder: the base may hold one, left over from an earlier restore or planted
    let wal = dir.join("pitr_wal");
    if wal.symlink_metadata().is_ok() {
        fs::remove_dir_all(&wal)?;
    }
    fs::create_dir(&wal)?;
    let mut bytes = 0u64;
    for (i, e) in logs.iter().enumerate() {
        let name = e.path.rsplit('/').next().unwrap_or_default();
        // recovery asks for segments by their full name
        let dst = wal.join(name.trim_end_matches(".partial"));
        let mut f = fs::File::create(&dst)?;
        fetch_file(c, e, &mut f, None, &mut bytes, Some(&*rep.live), ids)?;
        f.sync_all()?;
        rep.tick(format!("{} of {} log files", i + 1, logs.len()), 0, bytes)?;
    }
    let mut conf = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(dir.join("postgresql.auto.conf"))?;
    write!(
        conf,
        "\n# point-in-time recovery set up by rbackup\nrestore_command = 'cp pitr_wal/%f \"%p\"'\nrecovery_target_time = '{}'\nrecovery_target_action = 'promote'\n",
        stop_time(time, "%Y-%m-%d %H:%M:%S+00")?
    )?;
    drop(conf);
    fs::write(dir.join("recovery.signal"), "")?;
    for p in walkdir::WalkDir::new(&wal)
        .into_iter()
        .flatten()
        .map(|e| e.into_path())
        .chain([dir.join("recovery.signal"), dir.join("postgresql.auto.conf")])
    {
        plat::lchown(&p, uid, gid)?;
    }
    let version = fs::read_to_string(dir.join("PG_VERSION")).unwrap_or_default();
    rep.log(format!(
        "done: start PostgreSQL {} with {target} as its data directory (e.g. docker run -v {target}:/var/lib/postgresql/data postgres:{}); it replays the log until the target time and opens. pitr_wal/ can be deleted afterwards.",
        version.trim(),
        version.trim()
    ));
    Ok(serde_json::json!({"target": target, "logs": logs.len()}))
}

/// Binlog file and position recorded by a dump made with --master-data / --source-data.
pub(super) fn binlog_position(head: &str) -> Option<(String, u64)> {
    let line = head.lines().find(|l| l.contains("_LOG_FILE='") && l.contains("_LOG_POS="))?;
    let file = line.split("_LOG_FILE='").nth(1)?.split('\'').next()?.to_string();
    let pos = line
        .split("_LOG_POS=")
        .nth(1)?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    Some((file, pos.parse().ok()?))
}

/// Writer that keeps the first 64 KiB it passes on.
struct Head<W: Write>(W, Vec<u8>);

impl<W: Write> Write for Head<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(b)?;
        let room = (64usize << 10).saturating_sub(self.1.len());
        self.1.extend_from_slice(&b[..n.min(room)]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// Load the dump into container `target`, then replay the binlogs from the dump's position
/// until `time`.
#[allow(clippy::too_many_arguments)]
fn restore_mysql(
    c: &Client,
    job: i64,
    base: &Entry,
    logs: &[Entry],
    target: &str,
    time: i64,
    ids: ChunkIds,
    rep: &mut Reporter,
) -> Result<serde_json::Value> {
    let ctrs = db::containers();
    let ctr = ctrs.iter().find(|x| x.name == target).context("target container is not running")?;
    let load = db::load_cmd("mysql", target, &ctrs, "", "")?;
    let mut child = db::command(&load)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let errs = super::restore::drain_stderr(&mut child);
    let mut w = Head(child.stdin.take().context("no stdin")?, vec![]);
    rep.log(format!("loading {} into {target}", base.path));
    let fed = fetch_file(c, base, &mut w, None, &mut 0, Some(&*rep.live), ids);
    let Head(stdin, head) = w;
    drop(stdin);
    let status = child.wait()?;
    let err = errs.join().unwrap_or_default();
    if fed.is_err() || !status.success() {
        let msg = err.lines().take(5).collect::<Vec<_>>().join(" | ");
        fed.with_context(|| format!("loader said: {msg}"))?;
        bail!("load exited with {status}: {msg}");
    }
    let (first, pos) = binlog_position(&String::from_utf8_lossy(&head))
        .context("the dump records no binlog position (made before point-in-time recovery was on for this database?)")?;
    rep.log(format!("dump loaded; replaying binlogs from {first} position {pos}"));
    let (user, pw) = db::mysql_login(ctr);
    let stop = stop_time(time, "%Y-%m-%d %H:%M:%S")?;
    let tmp = format!("/tmp/rbackup-binlog-{job}-{:016x}", rand::random::<u64>());
    let mut replayed = 0;
    let mut todo: Vec<&Entry> = logs.iter().collect();
    todo.sort_by(|a, b| a.path.cmp(&b.path));
    for e in todo {
        let name = e.path.rsplit('/').next().unwrap_or_default();
        if name < first.as_str() {
            continue;
        }
        // into the container first: the decoder needs a seekable file
        let mut cp = std::process::Command::new("docker")
            .args(["exec", "-i", target, "sh", "-c", "set -C; cat > \"$1\"", "sh", &tmp])
            .stdin(Stdio::piped())
            .spawn()?;
        let mut stdin = cp.stdin.take().context("no stdin")?;
        let fed = fetch_file(c, e, &mut stdin, None, &mut 0, Some(&*rep.live), ids);
        drop(stdin);
        let st = cp.wait()?;
        fed?;
        if !st.success() {
            bail!("copying {name} into {target} failed");
        }
        let s = |x: &str| x.to_string();
        let mut a = vec![s("docker"), s("exec"), s("-e"), s("TZ=UTC"), s("-e"), format!("RB_USER={user}")];
        if let Some(pw) = &pw {
            a.extend([s("-e"), format!("MYSQL_PWD={pw}")]);
        }
        a.extend([
            s(target),
            s("sh"),
            s("-c"),
            s(r#"f="$1"; shift; B="$(command -v mariadb-binlog || command -v mysqlbinlog)"; C="$(command -v mariadb || command -v mysql)"; { "$B" "$@" "$f"; echo $? > "$f.rc"; } | "$C" -u"$RB_USER"; s=$?; r=$(cat "$f.rc"); rm -f "$f" "$f.rc"; [ "$r" = 0 ] || exit "$r"; exit $s"#),
            s("sh"),
            tmp.clone(),
            format!("--stop-datetime={stop}"),
        ]);
        if name == first {
            a.push(format!("--start-position={pos}"));
        }
        db::run(&args(&a)).with_context(|| format!("replaying {name}"))?;
        replayed += 1;
        rep.tick(format!("replayed {replayed} binlog files"), 0, 0)?;
    }
    rep.log(format!("done: {replayed} binlog files replayed until {stop} UTC"));
    Ok(serde_json::json!({"target": target, "replayed": replayed}))
}
