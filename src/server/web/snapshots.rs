use super::*;

pub(super) async fn load(app: &Arc<App>, host: String, id: String) -> R<Arc<crate::repo::Snapshot>> {
    if !valid_name(&host) || !valid_name(&id) {
        return Err(err(StatusCode::BAD_REQUEST, "bad snapshot reference"));
    }
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.snapshot(&host, &id))
        .await
        .map_err(|e| anyhow::anyhow!(e))?
        .map_err(|e| err(StatusCode::NOT_FOUND, format!("{e:#}")))
}

pub(super) fn entry_json(e: &Entry) -> Value {
    json!({"path": e.path, "kind": e.kind.to_string(), "mode": e.mode, "uid": e.uid, "gid": e.gid, "size": e.size,
           "mtime": e.mtime / 1_000_000_000, "target": e.target, "hash": e.hash})
}

pub(super) async fn snap_info(State(app): St, _u: User, Path((host, id)): Path<(String, String)>) -> R<Json<Value>> {
    let s = load(&app, host.clone(), id.clone()).await?;
    let row = rows(&app.db(), "SELECT * FROM snapshots WHERE host=?1 AND id=?2", params![host, id])?;
    let dbs: Vec<Value> = s
        .entries
        .iter()
        .filter(|e| e.path.starts_with("/_db/") && e.kind == 'f')
        .map(entry_json)
        .collect();
    Ok(Json(
        json!({"row": row.first(), "kind": s.kind, "parent": s.parent, "warnings": s.warnings, "entries": s.entries.len(), "dbs": dbs,
               "containers": s.containers}),
    ))
}

pub(super) fn parent_of(p: &str) -> &str {
    match p.rfind('/') {
        Some(0) if p.len() > 1 => "/",
        Some(i) if i > 0 => &p[..i],
        _ => "",
    }
}

#[derive(Deserialize)]
pub(super) struct PathQ {
    #[serde(default)]
    path: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    fmt: String,
    #[serde(default)]
    other: String,
}

pub(super) async fn snap_ls(State(app): St, _u: User, Path((host, id)): Path<(String, String)>, Query(q): Query<PathQ>) -> R<Json<Value>> {
    let s = load(&app, host, id).await?;
    let dir = if q.path.is_empty() { "/" } else { q.path.trim_end_matches('/') };
    let dir = if dir.is_empty() { "/" } else { dir };
    let mut items: Vec<Value> = s
        .entries
        .iter()
        .filter(|e| e.path != "/" && parent_of(&e.path) == dir)
        .map(entry_json)
        .collect();
    // The "/_db" virtual folder holds the database dumps.
    if dir == "/" && s.entries.iter().any(|e| e.path.starts_with("/_db/")) && !s.entries.iter().any(|e| e.path == "/_db") {
        items.push(json!({"path": "/_db", "kind": "d", "size": 0, "mode": 0o700, "mtime": s.finished}));
    }
    // Dump folders below /_db only exist as path prefixes of the dump files.
    let virt: std::collections::BTreeSet<String> = if dir == "/_db" || dir.starts_with("/_db/") {
        let prefix = format!("{dir}/");
        s.entries
            .iter()
            .filter_map(|e| e.path.strip_prefix(&prefix))
            .filter_map(|rest| rest.split_once('/').map(|(first, _)| format!("{prefix}{first}")))
            .collect()
    } else {
        Default::default()
    };
    for v in virt {
        items.push(json!({"path": v, "kind": "d", "size": 0, "mode": 0o700, "mtime": s.finished}));
    }
    items.sort_by(|a, b| (a["kind"] != "d", a["path"].as_str()).cmp(&(b["kind"] != "d", b["path"].as_str())));
    // Which container used a path (as a volume or bind mount) at backup time.
    for it in items.iter_mut() {
        let p = it["path"].as_str().unwrap_or("").to_string();
        if let Some((c, dst)) = container_of(&s.containers, &p) {
            it["container"] = json!(format!("{c}:{dst}"));
        }
    }
    Ok(Json(json!({"path": dir, "items": items})))
}

/// Container whose mount source contains `path`, with the path inside the container.
pub(super) fn container_of(cs: &[crate::repo::Container], path: &str) -> Option<(String, String)> {
    cs.iter()
        .flat_map(|c| c.mounts.iter().map(move |(src, dst)| (c, src, dst)))
        .filter(|(_, src, _)| {
            let s = src.trim_end_matches('/');
            !s.is_empty() && (path == s || (path.starts_with(s) && path.as_bytes().get(s.len()) == Some(&b'/')))
        })
        .max_by_key(|(_, src, _)| src.len())
        .map(|(c, src, dst)| (c.name.clone(), format!("{}{}", dst, &path[src.trim_end_matches('/').len()..])))
}

pub(super) async fn snap_search(
    State(app): St,
    _u: User,
    Path((host, id)): Path<(String, String)>,
    Query(q): Query<PathQ>,
) -> R<Json<Value>> {
    let s = load(&app, host, id).await?;
    let needle = q.q.to_lowercase();
    if needle.len() < 2 {
        return Err(err(StatusCode::BAD_REQUEST, "search needs at least 2 characters"));
    }
    let hits: Vec<Value> = s
        .entries
        .iter()
        .filter(|e| e.path.to_lowercase().contains(&needle))
        .take(500)
        .map(entry_json)
        .collect();
    Ok(Json(json!({"items": hits})))
}

/// Streams repo chunks of one file as a `Read`.
pub(super) struct ChunkReader {
    repo: Arc<crate::repo::Repo>,
    chunks: std::vec::IntoIter<String>,
    buf: Vec<u8>,
    pos: usize,
}

impl std::io::Read for ChunkReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.pos >= self.buf.len() {
            let Some(h) = self.chunks.next() else { return Ok(0) };
            self.buf = self.repo.get_chunk(&h).map_err(std::io::Error::other)?;
            self.pos = 0;
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Bytes stored for `e`, read from its chunks.
fn stored_size(repo: &crate::repo::Repo, e: &Entry) -> Result<u64> {
    let mut n = Count(std::io::sink(), 0);
    crate::repo::restore_file(repo, e, &mut n)?;
    Ok(n.1)
}

pub(super) fn write_archive(
    repo: Arc<crate::repo::Repo>,
    entries: Vec<Entry>,
    base: String,
    zip: bool,
    w: impl std::io::Write,
) -> Result<()> {
    let strip = parent_of(&base).to_string();
    let rel = |p: &str| -> Result<String> {
        let r = p.strip_prefix(&strip).unwrap_or(p).trim_start_matches('/');
        // a name that could climb out of the extraction folder fails the archive, not silently
        anyhow::ensure!(crate::repo::safe_path_any_sep(r), "unsafe name for an archive: {p:?}");
        Ok(r.to_string())
    };
    if zip {
        use zip::write::SimpleFileOptions;
        let mut z = zip::ZipWriter::new_stream(w);
        for e in &entries {
            let name = rel(&e.path)?;
            if name.is_empty() {
                continue;
            }
            let opts = SimpleFileOptions::default()
                .unix_permissions(e.mode)
                .large_file(e.size > u32::MAX as u64);
            match e.kind {
                'd' => z.add_directory(format!("{name}/"), opts)?,
                'f' => {
                    z.start_file(name, opts.compression_method(zip::CompressionMethod::Deflated))?;
                    let mut r = ChunkReader {
                        repo: repo.clone(),
                        chunks: e.chunks.clone().into_iter(),
                        buf: vec![],
                        pos: 0,
                    };
                    std::io::copy(&mut r, &mut z)?;
                }
                'l' => z.add_symlink(name, e.target.clone().unwrap_or_default(), opts)?,
                _ => {}
            }
        }
        z.finish()?;
    } else {
        let mut t = tar::Builder::new(zstd::Encoder::new(w, 3)?);
        for e in &entries {
            let name = rel(&e.path)?;
            if name.is_empty() {
                continue;
            }
            let mut h = tar::Header::new_gnu();
            h.set_mode(e.mode);
            h.set_uid(e.uid as u64);
            h.set_gid(e.gid as u64);
            h.set_mtime((e.mtime / 1_000_000_000).max(0) as u64);
            match e.kind {
                'd' => {
                    h.set_entry_type(tar::EntryType::Directory);
                    h.set_size(0);
                    t.append_data(&mut h, &name, std::io::empty())?;
                }
                'f' => {
                    // agents up to 0.6.0 gave a reused database copy the size of the live file
                    let size = if e.sqlite { stored_size(&repo, e)? } else { e.size };
                    h.set_size(size);
                    let mut r = std::io::Read::take(
                        ChunkReader {
                            repo: repo.clone(),
                            chunks: e.chunks.clone().into_iter(),
                            buf: vec![],
                            pos: 0,
                        },
                        size,
                    );
                    t.append_data(&mut h, &name, &mut r)?;
                    // content past the announced size would be read as further archive entries
                    let exact = r.limit() == 0 && std::io::Read::read(&mut r.into_inner(), &mut [0])? == 0;
                    anyhow::ensure!(exact, "{:?}: stored content and recorded size differ", e.path);
                }
                'l' => {
                    h.set_entry_type(tar::EntryType::Symlink);
                    h.set_size(0);
                    t.append_link(&mut h, &name, e.target.as_deref().unwrap_or(""))?;
                }
                _ => {}
            }
        }
        // only here: after an error the end is missing, and the archive does not pass for complete
        t.into_inner()?.finish()?;
    }
    Ok(())
}

/// What a task writes, and an error instead of the end when the task failed: the client must not
/// take a file that stops early for a complete one.
pub(super) struct Download {
    pub rd: tokio::io::DuplexStream,
    pub done: tokio::task::JoinHandle<Result<()>>,
}

impl tokio::io::AsyncRead for Download {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        std::task::ready!(std::pin::Pin::new(&mut self.rd).poll_read(cx, buf))?;
        if buf.filled().len() > before {
            return std::task::Poll::Ready(Ok(()));
        }
        let failed = !matches!(std::task::ready!(std::pin::Pin::new(&mut self.done).poll(cx)), Ok(Ok(())));
        std::task::Poll::Ready(if failed {
            Err(std::io::Error::other("download failed"))
        } else {
            Ok(())
        })
    }
}

pub(super) async fn snap_download(
    State(app): St,
    u: User,
    headers: HeaderMap,
    Path((host, id)): Path<(String, String)>,
    Query(q): Query<PathQ>,
) -> R<Response> {
    // Downloads hand out backup contents (incl. DB dumps and secrets): admins only.
    u.admin()?;
    let s = load(&app, host.clone(), id.clone()).await?;
    let path = if q.path.is_empty() { "/".to_string() } else { q.path.clone() };
    let mut sel = select_entries(&s, std::slice::from_ref(&path));
    if sel.is_empty() && path != "/_db" {
        return Err(err(StatusCode::NOT_FOUND, "path not in snapshot"));
    }
    let single = sel.len() == 1 && sel[0].kind == 'f';
    // counted as a reader first, then GC checked (GC does the reverse): never both at once
    let reading = super::super::Reader::new(&app);
    if app.gc_running.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "maintenance is running; try again in a few minutes",
        ));
    }
    if single && sel[0].sqlite {
        let (repo, e) = (app.repo.clone(), sel[0].clone());
        sel[0].size = tokio::task::spawn_blocking(move || stored_size(&repo, &e))
            .await
            .map_err(|e| anyhow::anyhow!(e))??;
    }
    // Single files can be resumed (HTTP range requests); archives are generated on the fly.
    let range = if single {
        headers
            .get(header::RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|h| crate::repo::parse_range(h, sel[0].size))
    } else {
        None
    };
    if range.is_none_or(|(a, _)| a == 0) {
        db::audit(&app.db(), &u.name, "download", &format!("{host}/{id}:{path}"));
    }
    let name = path.rsplit('/').find(|s| !s.is_empty()).unwrap_or("root").to_string();
    let repo = app.repo.clone();
    let (rd, wr) = tokio::io::duplex(256 * 1024);
    let zip = q.fmt == "zip";
    let size = if single { sel[0].size } else { 0 };
    let filename = if single {
        name.clone()
    } else if zip {
        format!("{host}-{id}-{name}.zip")
    } else {
        format!("{host}-{id}-{name}.tar.zst")
    };
    let done = tokio::task::spawn_blocking(move || {
        let _reading = reading;
        let mut w = tokio_util::io::SyncIoBridge::new(wr);
        let r = if let Some((a, b)) = range {
            crate::repo::restore_range(&repo, &sel[0], a, b, &mut w)
        } else if single {
            crate::repo::restore_file(&repo, &sel[0], &mut w)
        } else {
            write_archive(repo, sel, path, zip, &mut w)
        };
        if let Err(e) = &r {
            eprintln!("download failed: {e:#}");
        }
        let _ = std::io::Write::flush(&mut w);
        r
    });
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(Download { rd, done }));
    let safe: String = filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' })
        .collect();
    let mut resp = (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{safe}\"")),
        ],
        body,
    )
        .into_response();
    if single {
        let h = resp.headers_mut();
        h.insert(header::ACCEPT_RANGES, header::HeaderValue::from_static("bytes"));
        let (len, status) = match range {
            Some((a, b)) => {
                h.insert(
                    header::CONTENT_RANGE,
                    header::HeaderValue::from_str(&format!("bytes {a}-{b}/{size}")).map_err(anyhow::Error::from)?,
                );
                (b - a + 1, StatusCode::PARTIAL_CONTENT)
            }
            None => (size, StatusCode::OK),
        };
        h.insert(header::CONTENT_LENGTH, header::HeaderValue::from(len));
        *resp.status_mut() = status;
    }
    Ok(resp)
}

#[derive(Deserialize)]
pub(super) struct ExportReq {
    target: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    fmt: String,
}

/// Counts the bytes written through it.
struct Count<W>(W, u64);

impl<W: std::io::Write> std::io::Write for Count<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(b)?;
        self.1 += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// Write a restore point (or a folder of it) as tar.zst / zip to a copy target, as a server job.
pub(super) async fn snap_export(
    State(app): St,
    u: User,
    Path((host, id)): Path<(String, String)>,
    Json(r): Json<ExportReq>,
) -> R<Json<Value>> {
    u.admin()?;
    let cfg = super::super::copy::load_target(&app, &r.target).map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    let s = load(&app, host.clone(), id.clone()).await?;
    let path = if r.path.is_empty() { "/".to_string() } else { r.path.clone() };
    let sel = select_entries(&s, std::slice::from_ref(&path));
    if sel.is_empty() {
        return Err(err(StatusCode::NOT_FOUND, "path not in snapshot"));
    }
    let zip = r.fmt == "zip";
    let name = path.rsplit('/').find(|s| !s.is_empty()).unwrap_or("root");
    let key: String = format!("{host}-{id}-{name}.{}", if zip { "zip" } else { "tar.zst" })
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' })
        .collect();
    let key = format!("exports/{key}");
    let job = {
        let c = app.db();
        let p = json!({"src_host": host, "snapshot": id, "path": path, "fmt": if zip { "zip" } else { "tar.zst" }, "target": r.target, "key": key});
        let job = db::create_job(&c, "-", "export", &p, &u.name, None, None)?;
        c.execute("UPDATE jobs SET status='running', started=?1 WHERE id=?2", params![db::now(), job])?;
        db::audit(&c, &u.name, "export", &format!("{host}/{id}:{path} -> {}", r.target));
        job
    };
    let a = app.clone();
    tokio::spawn(async move {
        let a2 = a.clone();
        let res = tokio::task::spawn_blocking(move || -> Result<Value> {
            let log = |s: String| {
                let _ = db::append_log(&a2.db(), job, &[s]);
            };
            let t = super::super::copy::Backend::open(&cfg)?;
            // GC skips while this is held: the chunks being read stay
            let _gc = a2.copy_lock.lock().unwrap_or_else(|p| p.into_inner());
            log(format!("exporting {path} ({} entries) to {} as {key}", sel.len(), r.target));
            let (mut sel, mut bytes) = (Some(sel), 0u64);
            t.put_stream(&key, &mut |w| {
                let mut c = Count(w, 0);
                write_archive(a2.repo.clone(), sel.take().unwrap_or_default(), path.clone(), zip, &mut c)?;
                bytes = c.1;
                Ok(())
            })?;
            log(format!("done: {} MiB written", bytes >> 20));
            Ok(json!({"key": key, "bytes": bytes}))
        })
        .await
        .unwrap_or_else(|e| Err(anyhow::anyhow!("export panicked: {e}")));
        let c = a.db();
        let (status, error, result) = match &res {
            Ok(v) => ("success", String::new(), v.to_string()),
            Err(e) => ("failed", format!("{e:#}"), String::new()),
        };
        if !error.is_empty() {
            let _ = db::append_log(&c, job, &[format!("PROBLEM: {error}")]);
        }
        let _ = c.execute(
            "UPDATE jobs SET status=?1, finished=?2, error=?3, result=?4, bytes_read=?5 WHERE id=?6",
            params![
                status,
                db::now(),
                error,
                result,
                res.as_ref().map_or(0, |v| v["bytes"].as_i64().unwrap_or(0)),
                job
            ],
        );
    });
    Ok(Json(json!({"job": job})))
}

pub(super) async fn snap_diff(
    State(app): St,
    _u: User,
    Path((host, id)): Path<(String, String)>,
    Query(q): Query<PathQ>,
) -> R<Json<Value>> {
    let a = load(&app, host.clone(), q.other.clone()).await?;
    let b = load(&app, host, id).await?;
    let old: HashMap<&str, &Entry> = a.entries.iter().map(|e| (e.path.as_str(), e)).collect();
    let new: HashMap<&str, &Entry> = b.entries.iter().map(|e| (e.path.as_str(), e)).collect();
    let cap = 2000;
    let mut added: Vec<Value> = b
        .entries
        .iter()
        .filter(|e| !old.contains_key(e.path.as_str()))
        .map(entry_json)
        .collect();
    let mut removed: Vec<Value> = a
        .entries
        .iter()
        .filter(|e| !new.contains_key(e.path.as_str()))
        .map(entry_json)
        .collect();
    let mut changed: Vec<Value> = b
        .entries
        .iter()
        .filter(|e| {
            old.get(e.path.as_str())
                .is_some_and(|o| o.kind != e.kind || o.hash != e.hash || o.target != e.target || o.mode != e.mode)
        })
        .map(entry_json)
        .collect();
    let counts = json!({"added": added.len(), "removed": removed.len(), "changed": changed.len()});
    added.truncate(cap);
    removed.truncate(cap);
    changed.truncate(cap);
    Ok(Json(
        json!({"counts": counts, "added": added, "removed": removed, "changed": changed}),
    ))
}

#[derive(Deserialize)]
pub(super) struct Protect {
    protected: bool,
}

pub(super) async fn snap_protect(
    State(app): St,
    u: User,
    Path((host, id)): Path<(String, String)>,
    Json(p): Json<Protect>,
) -> R<StatusCode> {
    u.admin()?;
    let c = app.db();
    c.execute(
        "UPDATE snapshots SET protected=?1 WHERE host=?2 AND id=?3",
        params![p.protected as i64, host, id],
    )?;
    db::audit(
        &c,
        &u.name,
        if p.protected { "protect" } else { "unprotect" },
        &format!("{host}/{id}"),
    );
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn snap_delete(State(app): St, u: User, Path((host, id)): Path<(String, String)>) -> R<StatusCode> {
    u.admin()?;
    let finished: Option<i64> = app
        .db()
        .query_row(
            "SELECT coalesce(finished, started, 0) FROM snapshots WHERE host=?1 AND id=?2",
            params![host, id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(until) = finished.and_then(|f| sched::locked_until(f, db::now())) {
        return Err(err(
            StatusCode::CONFLICT,
            format!(
                "restore point is locked until {} (retention lock: {} days)",
                jiff::Timestamp::from_second(until)
                    .map(|t| t.strftime("%Y-%m-%d %H:%M UTC").to_string())
                    .unwrap_or_default(),
                sched::retention_lock_days()
            ),
        ));
    }
    app.repo.delete_snapshot(&host, &id)?;
    app.forget_snapshot(&host, &id);
    let c = app.db();
    c.execute("DELETE FROM snapshots WHERE host=?1 AND id=?2", params![host, id])?;
    db::audit(&c, &u.name, "snapshot-delete", &format!("{host}/{id}"));
    Ok(StatusCode::NO_CONTENT)
}

// ---------- restore ----------

#[derive(Deserialize)]
pub(super) struct RestoreReq {
    host: String,
    snapshot: String,
    paths: Vec<String>,
    target_host: String,
    #[serde(default)]
    target_path: String,
    #[serde(default)]
    overwrite: String,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    no_meta: bool,
}

pub(super) async fn restore(State(app): St, u: User, Json(r): Json<RestoreReq>) -> R<Json<Value>> {
    u.admin()?;
    if r.paths.is_empty() || r.paths.iter().any(|p| !p.starts_with('/') || !crate::repo::safe_path(p)) {
        return Err(err(StatusCode::BAD_REQUEST, "select absolute paths to restore"));
    }
    if !r.target_path.is_empty()
        && (!(crate::plat::to_logical(&r.target_path).starts_with('/') || r.target_path.starts_with("\\\\"))
            || !crate::repo::safe_path_any_sep(&r.target_path))
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "target path must be absolute (empty = original location)",
        ));
    }
    let ow = match r.overwrite.as_str() {
        "overwrite" | "rename" => r.overwrite.clone(),
        _ => "skip".into(),
    };
    let snap = load(&app, r.host.clone(), r.snapshot.clone()).await?;
    queue(
        &app,
        &u,
        &r.target_host,
        "restore",
        json!({"src_host": r.host, "snapshot": r.snapshot, "paths": r.paths, "target": r.target_path, "overwrite": ow,
               "dry_run": r.dry_run, "no_meta": r.no_meta, "strip_acls": snap.xattrs}),
    )
}

#[derive(Deserialize)]
pub(super) struct DbRestoreReq {
    host: String,
    snapshot: String,
    path: String,
    target_host: String,
    #[serde(default)]
    container: String,
    confirm: String,
    /// per-database dumps (.dump): target database, default the dumped one
    #[serde(default)]
    database: String,
    /// per-database dumps: restore only this table ([schema.]table)
    #[serde(default)]
    table: String,
}

pub(super) async fn dbrestore(State(app): St, u: User, Json(r): Json<DbRestoreReq>) -> R<Json<Value>> {
    u.admin()?;
    // Docker's own rule for names ([a-zA-Z0-9][a-zA-Z0-9_.-]*), which allows more than 64 chars
    let docker_name = |s: &str| {
        s.len() <= 255
            && s.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    };
    if !r.container.is_empty() && !docker_name(&r.container) {
        return Err(err(StatusCode::BAD_REQUEST, "invalid container name"));
    }
    let per_db = r.path.ends_with(".dump") && r.path.contains("/postgres/");
    let database = if per_db && r.database.is_empty() {
        r.path.rsplit('/').next().unwrap_or("").trim_end_matches(".dump").to_string()
    } else {
        r.database.clone()
    };
    if per_db && (!crate::agent::db::valid_db_name(&database) || !(r.table.is_empty() || crate::agent::db::valid_db_name(&r.table))) {
        return Err(err(StatusCode::BAD_REQUEST, "invalid database or table name"));
    }
    let mut want = if r.container.is_empty() {
        format!("{}/native", r.target_host)
    } else {
        format!("{}/{}", r.target_host, r.container)
    };
    if per_db {
        want = format!("{want}/{database}");
    }
    if r.confirm != want {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("type \"{want}\" to confirm overwriting that database"),
        ));
    }
    let engine = if per_db {
        "pgrestore"
    } else if r.path.ends_with("/postgres.sql") {
        "postgres"
    } else if r.path.ends_with("/mysql.sql") {
        "mysql"
    } else if r.path.ends_with("/mongo.archive") {
        "mongo"
    } else {
        return Err(err(StatusCode::BAD_REQUEST, "not a database dump"));
    };
    let s = load(&app, r.host.clone(), r.snapshot.clone()).await?;
    if !s.entries.iter().any(|e| e.path == r.path) {
        return Err(err(StatusCode::NOT_FOUND, "dump not in snapshot"));
    }
    queue(
        &app,
        &u,
        &r.target_host,
        "dbrestore",
        json!({"src_host": r.host, "snapshot": r.snapshot, "path": r.path, "engine": engine, "container": r.container,
               "database": database, "table": r.table}),
    )
}

// ---------- jobs ----------

#[derive(Deserialize)]
pub(super) struct HistoryQ {
    path: String,
}

/// One file across all restore points of a host, newest first.
pub(super) async fn file_history(State(app): St, _u: User, Path(host): Path<String>, Query(q): Query<HistoryQ>) -> R<Json<Vec<Value>>> {
    if !valid_name(&host) || !q.path.starts_with('/') {
        return Err(err(StatusCode::BAD_REQUEST, "bad host or path"));
    }
    let ids: Vec<String> = app
        .db()
        .prepare("SELECT id FROM snapshots WHERE host=?1 ORDER BY id DESC")?
        .query_map([&host], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let repo = app.repo.clone();
    let out = tokio::task::spawn_blocking(move || -> Result<Vec<Value>> {
        let mut out = vec![];
        for id in ids {
            // read directly: walking every manifest must not evict the browsing cache
            let s = repo.load_snapshot(&host, &id)?;
            out.push(match s.entries.iter().find(|e| e.path == q.path) {
                Some(e) => json!({"snapshot": id, "exists": true, "kind": e.kind.to_string(), "size": e.size,
                                  "mtime": e.mtime / 1_000_000_000, "hash": e.hash}),
                None => json!({"snapshot": id, "exists": false}),
            });
        }
        Ok(out)
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))??;
    Ok(Json(out))
}

#[derive(Deserialize)]
pub(super) struct EstimateReq {
    paths: Vec<String>,
}

/// Files, folders and bytes a restore of these paths would write.
pub(super) async fn snap_estimate(
    State(app): St,
    _u: User,
    Path((host, id)): Path<(String, String)>,
    Json(r): Json<EstimateReq>,
) -> R<Json<Value>> {
    let s = load(&app, host, id).await?;
    let sel = select_entries(&s, &r.paths);
    let files = sel.iter().filter(|e| e.kind == 'f').count();
    let dirs = sel.iter().filter(|e| e.kind == 'd').count();
    let bytes: u64 = sel.iter().filter(|e| e.kind == 'f').map(|e| e.size).sum();
    Ok(Json(json!({"files": files, "dirs": dirs, "bytes": bytes})))
}

/// Content type for an inline preview. Only types a browser shows without running anything
/// from the file: raster images, PDF, and plain text (HTML, SVG and the like are shown as
/// text). None for binary files.
pub fn preview_type(path: &str, head: &[u8]) -> Option<&'static str> {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    // the extension and the file's own signature must agree
    let (ctype, magic): (&str, &[u8]) = match ext.as_str() {
        "png" => ("image/png", b"\x89PNG"),
        "jpg" | "jpeg" => ("image/jpeg", b"\xff\xd8\xff"),
        "gif" => ("image/gif", b"GIF8"),
        "webp" => ("image/webp", b"RIFF"),
        "bmp" => ("image/bmp", b"BM"),
        "ico" => ("image/x-icon", b"\0\0\x01\0"),
        "pdf" => ("application/pdf", b"%PDF-"),
        _ => ("", b""),
    };
    if !ctype.is_empty() && head.starts_with(magic) && (ext != "webp" || head.get(8..12) == Some(b"WEBP")) {
        return Some(ctype);
    }
    let sample = &head[..head.len().min(8192)];
    if sample.contains(&0) {
        return None;
    }
    // a multi-byte character may be cut at the end of the sample
    match std::str::from_utf8(sample) {
        Ok(_) => Some("text/plain; charset=utf-8"),
        Err(e) if e.valid_up_to() + 4 > sample.len() && e.error_len().is_none() => Some("text/plain; charset=utf-8"),
        Err(_) => None,
    }
}

/// Inline preview of one file (admins: it shows backup contents). Text: the first 512 KiB.
pub(super) async fn snap_preview(State(app): St, u: User, Path((host, id)): Path<(String, String)>, Query(q): Query<PathQ>) -> R<Response> {
    u.admin()?;
    let s = load(&app, host.clone(), id.clone()).await?;
    let e = s
        .entries
        .iter()
        .find(|e| e.path == q.path && e.kind == 'f')
        .cloned()
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "file not in this restore point"))?;
    let repo = app.repo.clone();
    let path = e.path.clone();
    // as for downloads: counted as a reader first, then GC checked
    let reading = super::super::Reader::new(&app);
    if app.gc_running.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "maintenance is running; try again in a few minutes",
        ));
    }
    let (ctype, data) = tokio::task::spawn_blocking(move || -> R<(&'static str, Vec<u8>)> {
        let _reading = reading;
        let mut head = vec![];
        if e.size > 0 {
            crate::repo::restore_range(&repo, &e, 0, e.size.min(8192) - 1, &mut head)?;
        }
        let ctype =
            preview_type(&path, &head).ok_or_else(|| err(StatusCode::UNSUPPORTED_MEDIA_TYPE, "binary file: download it instead"))?;
        let limit: u64 = if ctype.starts_with("text/") {
            512 << 10
        } else if ctype == "application/pdf" {
            50 << 20
        } else {
            20 << 20
        };
        if !ctype.starts_with("text/") && e.size > limit {
            return Err(err(StatusCode::PAYLOAD_TOO_LARGE, "too large to preview: download it instead"));
        }
        let mut data = vec![];
        if e.size > 0 {
            crate::repo::restore_range(&repo, &e, 0, e.size.min(limit) - 1, &mut data)?;
        }
        Ok((ctype, data))
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))??;
    db::audit(&app.db(), &u.name, "preview", &format!("{host}/{id}:{}", q.path));
    let csp = if ctype == "application/pdf" {
        "default-src 'none'; img-src 'self'; style-src 'unsafe-inline'"
    } else {
        "sandbox; default-src 'none'; img-src 'self'"
    };
    Ok((
        [
            (header::CONTENT_TYPE, ctype.to_string()),
            (header::CONTENT_DISPOSITION, "inline".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            (header::CONTENT_SECURITY_POLICY, csp.to_string()),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
        ],
        data,
    )
        .into_response())
}
