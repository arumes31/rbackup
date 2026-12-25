//! rbackup server: agent API, web UI API, scheduler and maintenance.

mod copy;
pub mod db;
mod migrate;
mod pitr;
mod policy;
mod s3;
mod sched;
mod web;

use crate::proto::{Command, Enroll, EnrollReply, Finish, Progress, ProgressReply};
use crate::repo::{Repo, Snapshot, load_or_create_key, valid_hash, valid_name};
use anyhow::{Context, Result};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// A running web download, counted in `App::readers` while it lives.
pub struct Reader(Arc<App>);

impl Reader {
    pub fn new(app: &Arc<App>) -> Self {
        app.readers.fetch_add(1, Ordering::SeqCst);
        Reader(app.clone())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.0.readers.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct App {
    pub db: Mutex<Connection>,
    pub repo: Arc<Repo>,
    pub data: PathBuf,
    /// Set while GC runs; no backup is dispatched and no chunk accepted meanwhile.
    pub gc_running: AtomicBool,
    /// Held by a running copy backup; GC waits for it (the copy reads packs and chunks).
    pub copy_lock: Mutex<()>,
    /// Running web downloads (they read chunks); GC waits while any runs.
    pub readers: std::sync::atomic::AtomicUsize,
    /// Signature of an agent binary: (path, mtime, hex), computed once per build, not per request.
    pub sig_cache: Mutex<Option<(PathBuf, std::time::SystemTime, String)>>,
    pub snap_cache: Mutex<Vec<(String, Arc<Snapshot>)>>,
    /// Signs the agent binaries handed out for self-update (agents pin the public key).
    pub sign: ed25519_dalek::SigningKey,
    /// Changes whenever a job changes (one DB query per second, shared by all /api/events streams).
    pub events: tokio::sync::watch::Sender<String>,
    /// Flipped on shutdown so long-lived event streams end and graceful shutdown can finish.
    pub shutdown: tokio::sync::watch::Sender<bool>,
    pub gates: Gates,
}

/// Concurrency limits for expensive requests.
pub struct Gates {
    /// Password checks for one user name run one at a time, so parallel requests cannot skip the
    /// delay after a failed login (about one guess per second per name). Names share 64 slots:
    /// a flood against one name does not lock out the others.
    pub login: Vec<tokio::sync::Mutex<()>>,
    /// Argon2 checks at once (CPU).
    pub argon: Arc<tokio::sync::Semaphore>,
    /// Chunk batches buffered at once (each up to CHUNK_BODY_LIMIT).
    pub chunks: Arc<tokio::sync::Semaphore>,
    /// Manifests parsed at once (each may expand to SNAPSHOT_JSON_LIMIT).
    pub snapshot: Arc<tokio::sync::Semaphore>,
    /// Chunks a running restore job may read: (job id, chunk ids), a few recent jobs.
    pub chunk_scope: Mutex<Vec<(i64, Arc<HashSet<String>>)>>,
}

impl Default for Gates {
    fn default() -> Self {
        Gates {
            login: (0..64).map(|_| tokio::sync::Mutex::new(())).collect(),
            argon: Arc::new(tokio::sync::Semaphore::new(4)),
            chunks: Arc::new(tokio::sync::Semaphore::new(8)),
            snapshot: Arc::new(tokio::sync::Semaphore::new(1)),
            chunk_scope: Mutex::new(vec![]),
        }
    }
}

pub type St = State<Arc<App>>;

/// Body limit for chunk batches (agents send at most 16 MiB plus one chunk).
const CHUNK_BODY_LIMIT: usize = 64 << 20;
/// Body limit for a compressed snapshot manifest, and the JSON it may expand to.
const SNAPSHOT_BODY_LIMIT: usize = 512 << 20;
const SNAPSHOT_JSON_LIMIT: u64 = 2 << 30;
/// Body limit for every other route (JSON requests).
const API_BODY_LIMIT: usize = 4 << 20;
/// Body limit for routes reachable without credentials (login, enrollment).
pub const PREAUTH_BODY_LIMIT: usize = 64 << 10;

pub struct ApiError(pub StatusCode, pub String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

pub fn err(code: StatusCode, msg: impl Into<String>) -> ApiError {
    ApiError(code, msg.into())
}

pub type R<T> = std::result::Result<T, ApiError>;

impl App {
    pub fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Load a snapshot manifest through a small in-memory cache.
    pub fn snapshot(self: &Arc<Self>, host: &str, id: &str) -> Result<Arc<Snapshot>> {
        let key = format!("{host}/{id}");
        if let Some((_, s)) = self
            .snap_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|(k, _)| *k == key)
        {
            return Ok(s.clone());
        }
        let s = Arc::new(self.repo.load_snapshot(host, id)?);
        let mut c = self.snap_cache.lock().unwrap_or_else(|p| p.into_inner());
        c.insert(0, (key, s.clone()));
        c.truncate(4);
        Ok(s)
    }

    pub fn forget_snapshot(&self, host: &str, id: &str) {
        let key = format!("{host}/{id}");
        self.snap_cache.lock().unwrap_or_else(|p| p.into_inner()).retain(|(k, _)| *k != key);
    }

    pub fn free_bytes(&self) -> u64 {
        disk_space(self.repo.root()).0
    }
}

/// (free, total) bytes of the filesystem holding `p`; zeros when it cannot be read.
pub use crate::plat::disk_space;

/// The database holds the mail and S3 secrets: its folder is for the service user only, also one
/// an earlier version created with other permissions.
fn private_db_dir(data: &std::path::Path) -> Result<PathBuf> {
    let dir = data.join("db");
    std::fs::create_dir_all(&dir)?;
    if let Err(e) = crate::plat::set_mode(&dir, 0o700) {
        eprintln!("WARNING: cannot restrict {} to this user: {e}", dir.display());
    }
    Ok(dir)
}

pub async fn run_server() -> Result<()> {
    let data = PathBuf::from(std::env::var("RBACKUP_DATA").unwrap_or_else(|_| "/data".into()));
    let listen = std::env::var("RBACKUP_LISTEN").unwrap_or_else(|_| "0.0.0.0:8470".into());
    let key_path = std::env::var("RBACKUP_KEY")
        .map(PathBuf::from)
        .unwrap_or_else(|_| data.join("keys/repo.key"));
    let db_dir = private_db_dir(&data)?;
    let key = load_or_create_key(&key_path)?;
    let repo = Arc::new(Repo::open(&data.join("repo"), key)?);
    let sign = ed25519_dalek::SigningKey::from_bytes(&load_or_create_key(&data.join("keys/agent-sign.key"))?);
    let conn = db::open(&db_dir.join("rbackup.db"))?;
    web::ensure_admin(&conn, &data)?;
    reindex(&conn, &repo)?;
    pitr::reindex(&conn, &repo)?;
    // Jobs that were running when the server stopped will never report back.
    conn.execute(
        "UPDATE jobs SET status='failed', error='server restarted while job was running', finished=?1 WHERE status='running' AND kind IN ('maintenance','verify','copy','export')",
        [db::now()],
    )?;
    let app = Arc::new(App {
        db: Mutex::new(conn),
        repo,
        data,
        gc_running: AtomicBool::new(false),
        copy_lock: Mutex::new(()),
        readers: Default::default(),
        sig_cache: Default::default(),
        snap_cache: Mutex::new(vec![]),
        sign,
        events: tokio::sync::watch::channel(String::new()).0,
        shutdown: tokio::sync::watch::channel(false).0,
        gates: Default::default(),
    });
    tokio::spawn(watch_changes(app.clone()));
    let a = app.clone();
    tokio::task::spawn_blocking(move || {
        {
            // rewrites packs: no copy may list them meanwhile
            let _copy = a.copy_lock.lock().unwrap_or_else(|p| p.into_inner());
            match a.repo.check_recent(std::time::Duration::from_secs(24 * 3600)) {
                Ok((n, bad)) => {
                    eprintln!("startup check: {n} recent chunks verified, {} damaged removed", bad.len());
                    db::record_bad_chunks(&a.db(), &bad, "damaged after an unclean shutdown");
                }
                Err(e) => eprintln!("startup check failed: {e:#}"),
            }
        }
        // An interrupted chunk id migration continues, after the check: a chunk torn by the
        // crash is removed first instead of being taken as already migrated.
        if a.repo.format() == crate::repo::Format::Migrating {
            match migrate::start(&a, "server") {
                Ok(job) => eprintln!("resuming the chunk id migration (job {job})"),
                Err(e) => eprintln!("cannot resume the chunk id migration: {e:#}"),
            }
        }
    });
    let a = app.clone();
    tokio::task::spawn_blocking(move || {
        let size = a.repo.size();
        let _ = db::set_setting(&a.db(), "repo_size", &size.to_string());
    });
    // maintenance refuses to start while the repository is migrating, so it cannot keep the
    // migration above from resuming
    tokio::spawn(sched::run(app.clone()));
    let router = Router::new()
        // Unauthenticated: a small body limit, not the 512 MiB chunk-upload one.
        .route(
            "/api/agent/enroll",
            post(agent_enroll).layer(DefaultBodyLimit::max(PREAUTH_BODY_LIMIT)),
        )
        .route("/api/agent/poll", get(agent_poll))
        .route("/api/agent/parent", get(agent_parent))
        .route("/api/agent/missing", post(agent_missing))
        .route("/api/agent/chunks", post(agent_put_chunks))
        .route("/api/agent/chunk/{hash}", get(agent_get_chunk))
        .route("/api/agent/job/{id}/progress", post(agent_progress))
        .route("/api/agent/job/{id}/snapshot", post(agent_snapshot))
        .route("/api/agent/job/{id}/entries", get(agent_entries))
        .route("/api/agent/job/{id}/finish", post(agent_finish))
        .route("/api/agent/sign-key", get(agent_sign_key))
        .route("/agent/binary", get(agent_binary))
        .route("/agent/binary.sig", get(agent_binary_sig))
        .merge(web::routes())
        // chunk and manifest uploads read their bodies themselves, after authentication
        .layer(DefaultBodyLimit::max(API_BODY_LIMIT))
        .layer(axum::middleware::map_response(web::security_headers))
        .with_state(app.clone());
    let l = tokio::net::TcpListener::bind(&listen)
        .await
        .with_context(|| format!("bind {listen}"))?;
    eprintln!("rbackup server {} listening on {listen}", env!("CARGO_PKG_VERSION"));
    axum::serve(l, router)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            app.shutdown.send_replace(true);
        })
        .await?;
    Ok(())
}

/// Publish a fingerprint of the job table once a second; event streams wake up when it changes.
async fn watch_changes(app: Arc<App>) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    loop {
        tick.tick().await;
        let a = app.clone();
        let fp = tokio::task::spawn_blocking(move || {
            a.db()
                .query_row(
                    "SELECT coalesce(max(last_update),0) || ':' || count(*) || ':' || total(finished) || ':' || (SELECT count(*) FROM snapshots) FROM jobs",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default();
        app.events.send_if_modified(|cur| {
            let changed = *cur != fp;
            if changed {
                *cur = fp;
            }
            changed
        });
    }
}

/// Rebuild snapshot rows from the repo (e.g. after the database was lost).
fn reindex(c: &Connection, repo: &Repo) -> Result<()> {
    let mut n = 0;
    // One unreadable manifest (or a stray folder) is reported and skipped: after losing the
    // database this is how the other restore points become reachable again.
    for host in repo.hosts()? {
        let Ok(ids) = repo.list_snapshots(&host) else {
            eprintln!("reindex: skipping snapshots/{host}: not a host folder");
            continue;
        };
        if ids.is_empty() {
            continue; // a deleted host's empty folder must not bring it back
        }
        c.execute(
            "INSERT OR IGNORE INTO hosts(name, paused, created) VALUES (?1, 1, ?2)",
            params![host, db::now()],
        )?;
        for id in ids {
            let known: Option<i64> = c
                .query_row("SELECT 1 FROM snapshots WHERE host=?1 AND id=?2", params![host, id], |r| r.get(0))
                .optional()?;
            if known.is_none() {
                match repo.load_snapshot(&host, &id) {
                    Ok(s) => {
                        insert_snapshot_row(c, &s, 0, 0)?;
                        n += 1;
                    }
                    Err(e) => eprintln!("reindex: skipping restore point {host}/{id}: {e:#}"),
                }
            }
        }
    }
    // Rows whose manifest is gone.
    let rows: Vec<(String, String)> = c
        .prepare("SELECT host, id FROM snapshots")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (h, id) in rows {
        // only when the folder could be listed: an I/O error must not drop rows (and their flags)
        if repo.list_snapshots(&h).is_ok_and(|ids| !ids.contains(&id)) {
            c.execute("DELETE FROM snapshots WHERE host=?1 AND id=?2", params![h, id])?;
        }
    }
    if n > 0 {
        eprintln!("reindexed {n} snapshots from the repo");
    }
    Ok(())
}

fn insert_snapshot_row(c: &Connection, s: &Snapshot, job: i64, bytes_new: u64) -> Result<()> {
    let files = s.entries.iter().filter(|e| e.kind == 'f').count() as i64;
    let size: u64 = s.entries.iter().map(|e| e.size).sum();
    let dbs = s.entries.iter().filter(|e| e.path.starts_with("/_db/")).count() as i64;
    c.execute(
        "INSERT OR REPLACE INTO snapshots(host, id, kind, started, finished, files, size, bytes_new, warnings, dbs, job)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            s.host,
            s.id,
            s.kind,
            s.started,
            s.finished,
            files,
            size as i64,
            bytes_new as i64,
            s.warnings.len() as i64,
            dbs,
            job
        ],
    )?;
    Ok(())
}

// ---------- agent API ----------

fn agent_host(app: &App, headers: &HeaderMap) -> R<String> {
    let key = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|k| !k.is_empty())
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "missing agent key"))?;
    let h = crate::repo::hash_hex(key.as_bytes());
    let c = app.db();
    let row: Option<(String, bool)> = c
        .query_row(
            "SELECT name, agent_key_hash_new IS ?1 FROM hosts WHERE agent_key_hash=?1 OR agent_key_hash_new=?1",
            [&h],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (name, is_new) = row.ok_or_else(|| err(StatusCode::UNAUTHORIZED, "unknown agent"))?;
    if is_new {
        // First request with the rotated key: the old key stops working now.
        c.execute(
            "UPDATE hosts SET agent_key_hash=agent_key_hash_new, agent_key_hash_new=NULL WHERE name=?1",
            [&name],
        )?;
        db::audit(&c, "agent", "key-rotated", &name);
    }
    c.execute("UPDATE hosts SET last_seen=?1 WHERE name=?2", params![db::now(), name])?;
    Ok(name)
}

async fn agent_enroll(State(app): St, axum::Json(e): axum::Json<Enroll>) -> R<axum::Json<EnrollReply>> {
    if e.token.len() < 16 {
        return Err(err(StatusCode::FORBIDDEN, "invalid token"));
    }
    let c = app.db();
    let host: Option<String> = c
        .query_row("SELECT name FROM hosts WHERE enroll_token=?1", [&e.token], |r| r.get(0))
        .optional()?;
    let host = host.ok_or_else(|| err(StatusCode::FORBIDDEN, "invalid or used token"))?;
    let key = hex::encode(rand::random::<[u8; 32]>());
    c.execute(
        "UPDATE hosts SET enroll_token=NULL, agent_key_hash=?1, agent_key_hash_new=NULL, agent_hostname=?2, last_seen=?3 WHERE name=?4",
        params![crate::repo::hash_hex(key.as_bytes()), e.hostname, db::now(), host],
    )?;
    db::audit(&c, "agent", "enroll", &format!("{host} ({})", e.hostname));
    Ok(axum::Json(EnrollReply {
        host,
        key,
        sign_key: hex::encode(app.sign.verifying_key().as_bytes()),
    }))
}

#[derive(serde::Deserialize)]
struct PollQ {
    #[serde(default)]
    version: String,
    /// JSON proto::Health
    #[serde(default)]
    health: String,
    /// first poll after the agent process started
    #[serde(default)]
    start: bool,
    /// a new agent binary checking that it can start and authenticate (before an update)
    #[serde(default)]
    probation: bool,
}

async fn agent_poll(State(app): St, headers: HeaderMap, Query(q): Query<PollQ>) -> R<Response> {
    let host = agent_host(&app, &headers)?;
    // milliseconds: an old poll and the restarted agent's first poll in the same second
    let began = crate::clock::now_nanos() / 1_000_000;
    if q.probation {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    {
        let c = app.db();
        let prev_version: String = c.query_row("SELECT coalesce(agent_version, '') FROM hosts WHERE name=?1", [&host], |r| r.get(0))?;
        c.execute("UPDATE hosts SET agent_version=?1 WHERE name=?2", params![q.version, host])?;
        if let Ok(h) = serde_json::from_str::<crate::proto::Health>(&q.health) {
            let mut v = serde_json::to_value(&h).unwrap_or_default();
            v["skew"] = serde_json::json!(h.t - db::now());
            v["ts"] = serde_json::json!(db::now());
            c.execute("UPDATE hosts SET health=?1 WHERE name=?2", params![v.to_string(), host])?;
        }
        if q.start {
            c.execute("UPDATE hosts SET agent_start=?1 WHERE name=?2", params![began, host])?;
            // An update that restarted the agent before its finish report arrived: the new
            // version polling is the proof it worked.
            c.execute(
                "UPDATE jobs SET status='success', finished=?1, last_update=?1, result=json_object('version', ?3) WHERE host=?2 AND status='running' AND kind='update' AND ?3 != ?4 AND coalesce(started, 0) < ?5",
                params![db::now(), host, q.version, prev_version, began],
            )?;
            // This poll authenticated, so a rotation in flight is over (promoted or lost).
            c.execute("UPDATE hosts SET agent_key_hash_new=NULL WHERE name=?1", [&host])?;
            // Restores the restart interrupts continue on their own (up to 3 times each).
            let interrupted: Vec<(i64, String, String)> = c
                .prepare(
                    "SELECT id, params, user FROM jobs WHERE host=?1 AND status='running' AND kind='restore' AND coalesce(started, 0) < ?2",
                )?
                .query_map(params![host, began], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?;
            // A restarted agent has forgotten whatever it was doing: do not wait 30 minutes for it.
            let n = c.execute(
                "UPDATE jobs SET status='failed', error='agent restarted while the job was running', finished=?1, last_update=?1 WHERE host=?2 AND status='running' AND coalesce(started, 0) < ?3",
                params![db::now(), host, began],
            )?;
            if n > 0 {
                eprintln!("{host}: agent restarted, {n} running jobs marked failed");
            }
            for (id, p, user) in interrupted {
                if let Some(new) = resume_restore(&c, &host, id, &p, &user, 3)? {
                    db::append_log(&c, id, &[format!("resumed as job {new}")])?;
                }
            }
        }
    }
    for _ in 0..25 {
        if let Some(cmd) = dispatch(&app, &host, began)? {
            return Ok(axum::Json(cmd).into_response());
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        app.db()
            .execute("UPDATE hosts SET last_seen=?1 WHERE name=?2", params![db::now(), host])?;
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Queue a restore that continues job `id` (skipping what it finished); None after
/// `max_resumes` resumes of the same restore, for dry runs and for agents that cannot resume.
pub fn resume_restore(c: &Connection, host: &str, id: i64, params_json: &str, user: &str, max_resumes: i64) -> Result<Option<i64>> {
    let mut p: serde_json::Value = serde_json::from_str(params_json)?;
    let resumes = p["resumes"].as_i64().unwrap_or(0);
    let agent: String = c.query_row("SELECT coalesce(agent_version,'') FROM hosts WHERE name=?1", [host], |r| r.get(0))?;
    if resumes >= max_resumes || p["dry_run"].as_bool() == Some(true) || crate::proto::version(&agent) < (0, 6, 0) {
        return Ok(None);
    }
    p["resume"] = serde_json::json!(true);
    p["resumes"] = serde_json::json!(resumes + 1);
    p["resume_of"] = serde_json::json!(id);
    Ok(Some(db::create_job(c, host, "restore", &p, user, None, None)?))
}

/// Bandwidth limit of a host right now: its first matching window, else its base limit.
pub fn host_bwlimit(c: &Connection, host: &str) -> Result<u64> {
    let (base, rules, tz): (i64, String, String) =
        c.query_row("SELECT bwlimit_kbit, bw_schedule, tz FROM hosts WHERE name=?1", [host], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let tz = crate::clock::tz(&tz, &db::setting(c, "tz"));
    Ok(policy::bw_limit(
        &json_list(&rules),
        base.max(0) as u64,
        &tz,
        jiff::Timestamp::now(),
    ))
}

fn json_list(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

/// Hand the oldest queued job of this host to its agent, honouring the parallel limit.
fn dispatch(app: &App, host: &str, poll_began: i64) -> R<Option<Command>> {
    let c = app.db();
    // A long poll of an agent process that has since restarted: its socket is dead.
    let started: i64 = c.query_row("SELECT agent_start FROM hosts WHERE name=?1", [host], |r| r.get(0))?;
    if started > poll_began {
        return Ok(None);
    }
    // An agent runs one job at a time.
    let busy: i64 = c.query_row("SELECT count(*) FROM jobs WHERE host=?1 AND status='running'", [host], |r| r.get(0))?;
    if busy > 0 {
        return Ok(None);
    }
    let job: Option<(i64, String, String)> = c
        .query_row(
            "SELECT id, kind, params FROM jobs WHERE host=?1 AND status='queued' ORDER BY id LIMIT 1",
            [host],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, kind, p)) = job else { return Ok(None) };
    let p: serde_json::Value = serde_json::from_str(&p).unwrap_or_default();
    // Checked again here: the agent may be an older version than when the job was queued.
    if let Some(min) = web::min_agent_version(&kind, &p, app.repo.chunk_ids().keyed()) {
        let have: String = c.query_row("SELECT coalesce(agent_version,'') FROM hosts WHERE name=?1", [host], |r| r.get(0))?;
        if crate::proto::version(&have) < crate::proto::version(min) {
            c.execute(
                "UPDATE jobs SET status='failed', error=?1, finished=?2, last_update=?2 WHERE id=?3",
                params![format!("agent {have} is too old for this job (needs {min})"), db::now(), id],
            )?;
            return Ok(None);
        }
    }
    // While chunk ids are migrated or GC runs, jobs that read or write chunks wait in the queue.
    if (app.repo.format() == crate::repo::Format::Migrating || app.gc_running.load(Ordering::SeqCst))
        && matches!(kind.as_str(), "backup" | "restore" | "dbrestore" | "pitr" | "pitrrestore")
    {
        return Ok(None);
    }
    let chunk_ids = app.repo.chunk_ids().to_wire();
    let cmd = match kind.as_str() {
        "backup" => {
            let max: i64 = db::setting(&c, "max_parallel").parse().unwrap_or(3);
            let running: i64 = c.query_row("SELECT count(*) FROM jobs WHERE kind='backup' AND status='running'", [], |r| {
                r.get(0)
            })?;
            if running >= max {
                return Ok(None);
            }
            #[allow(clippy::type_complexity)]
            let (includes, excludes, stop, one_fs, fs_snapshot, per_db, ignore, pitr): (
                String,
                String,
                String,
                bool,
                bool,
                bool,
                String,
                String,
            ) = c.query_row(
                "SELECT includes, excludes, stop_services, one_fs, fs_snapshot, per_db_dumps, ignore, pitr FROM hosts WHERE name=?1",
                [host],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )?;
            let bwlimit = host_bwlimit(&c, host)?;
            let mut ex = json_list(&db::setting(&c, "default_excludes"));
            ex.extend(json_list(&excludes));
            let snapshot_id = crate::clock::utc("%Y%m%dT%H%M%SZ");
            // The agent may commit only this id: it must not overwrite or plant other restore points.
            c.execute(
                "UPDATE jobs SET params=json_set(params, '$.snapshot_id', ?1) WHERE id=?2",
                params![snapshot_id, id],
            )?;
            let agent: String = c.query_row("SELECT coalesce(agent_version,'') FROM hosts WHERE name=?1", [host], |r| r.get(0))?;
            if crate::proto::version(&agent) < (0, 5, 0) && (bwlimit > 0 || one_fs || fs_snapshot || per_db) {
                db::append_log(
                    &c,
                    id,
                    &[format!(
                        "WARNING: agent {agent} ignores the bandwidth limit, one-filesystem, snapshot and per-database options; update the agent"
                    )],
                )?;
            }
            Command::Backup(crate::proto::BackupJob {
                job: id,
                snapshot_id,
                full: p["full"].as_bool().unwrap_or(false),
                includes: json_list(&includes),
                excludes: ex,
                stop_services: json_list(&stop),
                bwlimit_kbit: bwlimit,
                one_fs,
                fs_snapshot,
                per_db_dumps: per_db,
                chunk_ids,
                ignore: json_list(&ignore),
                pitr: json_list(&pitr),
            })
        }
        "pitr" => {
            let containers: String = c.query_row("SELECT pitr FROM hosts WHERE name=?1", [host], |r| r.get(0))?;
            let snapshot_id = crate::clock::utc("%Y%m%dT%H%M%SZ");
            c.execute(
                "UPDATE jobs SET params=json_set(params, '$.snapshot_id', ?1) WHERE id=?2",
                params![snapshot_id, id],
            )?;
            Command::PitrUpload {
                job: id,
                snapshot_id,
                containers: json_list(&containers),
                chunk_ids,
            }
        }
        "pitrrestore" => Command::PitrRestore {
            job: id,
            engine: p["engine"].as_str().unwrap_or("").into(),
            target: p["target"].as_str().unwrap_or("").into(),
            time: p["time"].as_i64().unwrap_or(0),
            chunk_ids,
        },
        "restore" => Command::Restore {
            job: id,
            target: p["target"].as_str().unwrap_or("").into(),
            overwrite: p["overwrite"].as_str().unwrap_or("skip").into(),
            bwlimit_kbit: host_bwlimit(&c, host)?,
            dry_run: p["dry_run"].as_bool().unwrap_or(false),
            no_meta: p["no_meta"].as_bool().unwrap_or(false),
            strip_acls: p["strip_acls"].as_bool().unwrap_or(false),
            chunk_ids,
            resume: p["resume"].as_bool().unwrap_or(false),
        },
        "dbrestore" => Command::DbRestore {
            job: id,
            engine: p["engine"].as_str().unwrap_or("").into(),
            container: p["container"].as_str().unwrap_or("").into(),
            database: p["database"].as_str().unwrap_or("").into(),
            table: p["table"].as_str().unwrap_or("").into(),
            chunk_ids,
        },
        "detect" => Command::Detect { job: id },
        "rotate" => {
            // The new key exists only in this command and as a hash in the database.
            let key = hex::encode(rand::random::<[u8; 32]>());
            c.execute(
                "UPDATE hosts SET agent_key_hash_new=?1 WHERE name=?2",
                params![crate::repo::hash_hex(key.as_bytes()), host],
            )?;
            Command::RotateKey { job: id, key }
        }
        "update" => Command::Update { job: id },
        _ => return Ok(None),
    };
    c.execute(
        "UPDATE jobs SET status='running', started=?1, last_update=?1 WHERE id=?2",
        params![db::now(), id],
    )?;
    Ok(Some(cmd))
}

fn running_job(app: &App, host: &str, id: i64) -> R<(String, serde_json::Value)> {
    let c = app.db();
    let row: Option<(String, String)> = c
        .query_row(
            "SELECT kind, params FROM jobs WHERE id=?1 AND host=?2 AND status='running'",
            params![id, host],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (kind, p) = row.ok_or_else(|| err(StatusCode::NOT_FOUND, "no such running job for this agent"))?;
    Ok((kind, serde_json::from_str(&p).unwrap_or_default()))
}

#[derive(serde::Deserialize)]
struct ParentQ {
    /// snapshot id of the manifest the agent has cached
    #[serde(default)]
    have: String,
}

async fn agent_parent(State(app): St, headers: HeaderMap, Query(q): Query<ParentQ>) -> R<Response> {
    let host = agent_host(&app, &headers)?;
    let last: Option<String> = app
        .db()
        .query_row("SELECT id FROM snapshots WHERE host=?1 ORDER BY id DESC LIMIT 1", [&host], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(id) = last else {
        return Ok(Vec::<u8>::new().into_response());
    };
    // Chunks lost to damage: entries using them are left out of the parent, so the agent reads
    // those files again and uploads the chunks anew (healing older restore points as well).
    let bad: HashSet<String> = app
        .db()
        .prepare("SELECT hash FROM bad_chunks")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if bad.is_empty() && !q.have.is_empty() && q.have == id {
        return Ok(StatusCode::NO_CONTENT.into_response()); // the agent's cached copy is current
    }
    let app2 = app.clone();
    Ok(tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        let s = app2.snapshot(&host, &id)?;
        if !bad.is_empty() {
            let mut healed = (*s).clone();
            healed.entries.retain(|e| !e.chunks.iter().any(|h| bad.contains(h)));
            return Ok(zstd::encode_all(&serde_json::to_vec(&healed)?[..], 3)?);
        }
        Ok(zstd::encode_all(&serde_json::to_vec(&*s)?[..], 3)?)
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))??
    .into_response())
}

async fn agent_missing(State(app): St, headers: HeaderMap, axum::Json(hashes): axum::Json<Vec<String>>) -> R<axum::Json<Vec<String>>> {
    let host = agent_host(&app, &headers)?;
    // only within a job that uploads or loads chunks: not a free existence oracle
    let busy: i64 = app.db().query_row(
        "SELECT count(*) FROM jobs WHERE host=?1 AND status='running' AND kind IN ('backup','pitr','dbrestore','restore')",
        [&host],
        |r| r.get(0),
    )?;
    if busy == 0 {
        return Err(err(StatusCode::FORBIDDEN, "no running backup or restore job"));
    }
    let repo = app.repo.clone();
    let v = tokio::task::spawn_blocking(move || {
        hashes
            .into_iter()
            .filter(|h| valid_hash(h) && !repo.has_chunk(h))
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))?;
    Ok(axum::Json(v))
}

/// Split a batch upload body into (hash, zstd bytes) pairs.
pub fn parse_batch(body: &[u8]) -> Result<Vec<(String, &[u8])>> {
    let mut out = vec![];
    let mut i = 0;
    while i < body.len() {
        anyhow::ensure!(body.len() >= i + 68, "truncated batch header");
        let h = std::str::from_utf8(&body[i..i + 64])?.to_string();
        anyhow::ensure!(valid_hash(&h), "invalid hash in batch");
        let n = u32::from_be_bytes(body[i + 64..i + 68].try_into()?) as usize;
        anyhow::ensure!(body.len() >= i + 68 + n, "truncated batch chunk");
        out.push((h, &body[i + 68..i + 68 + n]));
        i += 68 + n;
    }
    Ok(out)
}

/// Read a request body only after the agent authenticated (a stranger must not make the server
/// buffer hundreds of MiB).
async fn agent_body(body: Body, limit: usize) -> R<Bytes> {
    // a stalled upload must not hold its permit forever (agents give up after 600 s themselves)
    tokio::time::timeout(std::time::Duration::from_secs(660), axum::body::to_bytes(body, limit))
        .await
        .map_err(|_| err(StatusCode::REQUEST_TIMEOUT, "upload too slow"))?
        .map_err(|e| err(StatusCode::PAYLOAD_TOO_LARGE, e.to_string()))
}

async fn agent_put_chunks(State(app): St, headers: HeaderMap, body: Body) -> R<StatusCode> {
    let host = agent_host(&app, &headers)?;
    // owned: released when the blocking work below ends, not when a client disconnects
    let permit = app.gates.chunks.clone().acquire_owned().await.map_err(anyhow::Error::from)?;
    let body = agent_body(body, CHUNK_BODY_LIMIT).await?;
    // Uploads are a sign of life: one huge file can take longer than the stale-job limit.
    app.db().execute(
        "UPDATE jobs SET last_update=?1 WHERE host=?2 AND status='running'",
        params![db::now(), host],
    )?;
    if app.gc_running.load(Ordering::SeqCst) {
        return Err(err(StatusCode::SERVICE_UNAVAILABLE, "maintenance running"));
    }
    let min_free: u64 = db::setting(&app.db(), "min_free_gb").parse().unwrap_or(5);
    if app.free_bytes() < min_free << 30 {
        return Err(err(
            StatusCode::INSUFFICIENT_STORAGE,
            format!("backup disk has less than {min_free} GB free, refusing data"),
        ));
    }
    let repo = app.repo.clone();
    let written = tokio::task::spawn_blocking(move || -> Result<u64> {
        let _permit = permit;
        let mut n = 0;
        for (h, z) in parse_batch(&body)? {
            n += repo.put_chunk(&h, z)?;
        }
        Ok(n)
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))?
    .map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    // Running total between maintenance runs (which recompute the exact size).
    app.db().execute(
        "INSERT INTO settings(key, value) VALUES ('repo_size', ?1) ON CONFLICT(key) DO UPDATE SET value = CAST(CAST(value AS INTEGER) + ?1 AS TEXT)",
        [written as i64],
    )?;
    Ok(StatusCode::NO_CONTENT)
}

async fn agent_get_chunk(State(app): St, headers: HeaderMap, Path(hash): Path<String>) -> R<Vec<u8>> {
    let host = agent_host(&app, &headers)?;
    let repo = app.repo.clone();
    tokio::task::spawn_blocking(move || {
        if !chunk_scope(&app, &host)?.contains(&hash) {
            return Err(err(StatusCode::FORBIDDEN, "chunk not part of this host's restore job"));
        }
        // 404 for a chunk that is gone, so the agent fails the file at once instead of retrying
        if !repo.has_chunk(&hash) {
            return Err(err(StatusCode::NOT_FOUND, format!("chunk {hash} missing")));
        }
        Ok(repo.get_chunk_compressed(&hash)?)
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))?
}

async fn agent_progress(
    State(app): St,
    headers: HeaderMap,
    Path(id): Path<i64>,
    axum::Json(p): axum::Json<Progress>,
) -> R<axum::Json<ProgressReply>> {
    let host = agent_host(&app, &headers)?;
    running_job(&app, &host, id)?;
    let c = app.db();
    db::append_log(&c, id, &p.log)?;
    c.execute(
        "UPDATE jobs SET progress=?1, bytes_new=?2, bytes_read=?3, last_update=?4 WHERE id=?5",
        params![p.status, p.bytes_new as i64, p.bytes_read as i64, db::now(), id],
    )?;
    let (cancel, kind): (i64, String) = c.query_row("SELECT cancel, kind FROM jobs WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let bwlimit_kbit = match kind.as_str() {
        "backup" | "restore" => Some(host_bwlimit(&c, &host)?),
        _ => None,
    };
    Ok(axum::Json(ProgressReply {
        cancel: cancel != 0,
        bwlimit_kbit,
    }))
}

async fn agent_snapshot(State(app): St, headers: HeaderMap, Path(id): Path<i64>, body: Body) -> R<StatusCode> {
    let host = agent_host(&app, &headers)?;
    let (kind, p) = running_job(&app, &host, id)?;
    if kind != "backup" && kind != "pitr" {
        return Err(err(StatusCode::BAD_REQUEST, "not a backup job"));
    }
    // only hosts with a running backup get here, so bodies in flight are few; the permit bounds
    // parsing and is not held while a slow agent is still sending
    let body = agent_body(body, SNAPSHOT_BODY_LIMIT).await?;
    let permit = app.gates.snapshot.clone().acquire_owned().await.map_err(anyhow::Error::from)?;
    // the job may have ended while the body was arriving
    running_job(&app, &host, id)?;
    let dispatched: i64 = app
        .db()
        .query_row("SELECT coalesce(started,0) FROM jobs WHERE id=?1", [id], |r| r.get(0))?;
    let host2 = host.clone();
    let app2 = app.clone();
    tokio::task::spawn_blocking(move || -> R<()> {
        let _permit = permit;
        // streamed, bounded JSON: a small body cannot expand without bound
        let json = std::io::Read::take(
            zstd::stream::read::Decoder::new(&body[..]).map_err(anyhow::Error::from)?,
            SNAPSHOT_JSON_LIMIT,
        );
        let mut s: Snapshot = serde_json::from_reader(json).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
        s.host = host.clone();
        if !snapshot_id_allowed(&p, &s.id) {
            return Err(err(StatusCode::BAD_REQUEST, "bad snapshot id"));
        }
        // archives and restores write these paths: no climbing out of the target
        if let Some(e) = s.entries.iter().find(|e| !crate::repo::safe_path(&e.path)) {
            return Err(err(StatusCode::BAD_REQUEST, format!("unsafe path in snapshot: {:?}", e.path)));
        }
        // the agent's clock must not date a restore point into the past or future (retention
        // lock and point-in-time ordering use these)
        let now = db::now();
        s.finished = now;
        s.started = s.started.clamp(dispatched.min(now), now); // min: the server clock may step back
        // An agent that ignored the chunk id key (too old) would commit unkeyed ids.
        if s.keyed != app2.repo.chunk_ids().keyed() {
            return Err(err(
                StatusCode::CONFLICT,
                "the snapshot's chunk ids do not match the repository format (update the agent)",
            ));
        }
        // Per-run health check: every referenced chunk must be present before we commit.
        let mut uniq = HashSet::new();
        for e in &s.entries {
            for ch in &e.chunks {
                uniq.insert(ch.as_str());
            }
        }
        let missing: Vec<String> = uniq.iter().filter(|h| !app2.repo.has_chunk(h)).map(|h| h.to_string()).collect();
        if !missing.is_empty() {
            // Lost from the repository (the agent assumed them stored from its parent): as bad
            // chunks the next parent leaves out the files using them, which are read again.
            // only well-formed ids: a malformed one could never heal and would warn forever
            let lost: Vec<String> = missing.iter().filter(|h| crate::repo::valid_hash(h)).cloned().collect();
            db::record_bad_chunks(&app2.db(), &lost, "missing at snapshot commit");
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("{} referenced chunks are missing, snapshot rejected", missing.len()),
            ));
        }
        // Make all uploaded chunks durable before the snapshot that references them.
        app2.repo.sync()?;
        if kind == "pitr" {
            if s.entries.iter().any(|e| !e.path.starts_with("/_pitr/")) {
                return Err(err(StatusCode::BAD_REQUEST, "a log upload holds only /_pitr/ entries"));
            }
            s.kind = "pitr".into();
            pitr::commit(&app2, &s)?;
            let c = app2.db();
            db::append_log(&c, id, &[format!("logs stored ({} files)", s.entries.len())])?;
            return Ok(());
        }
        app2.repo.save_snapshot(&s)?;
        let c = app2.db();
        let healed: Vec<String> = c
            .prepare("SELECT hash FROM bad_chunks")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?
            .into_iter()
            // stored and intact: a damaged chunk still waiting for removal is not healed
            .filter(|h| matches!(app2.repo.check_chunk(h), Ok(None)) && app2.repo.has_chunk(h))
            .collect();
        for h in &healed {
            c.execute("DELETE FROM bad_chunks WHERE hash=?1", [h])?;
        }
        if !healed.is_empty() {
            db::append_log(&c, id, &[format!("{} damaged chunks uploaded again (healed)", healed.len())])?;
        }
        let bytes_new: i64 = c.query_row("SELECT bytes_new FROM jobs WHERE id=?1", [id], |r| r.get(0))?;
        insert_snapshot_row(&c, &s, id, bytes_new as u64)?;
        db::append_log(
            &c,
            id,
            &[format!(
                "snapshot {} committed: {} unique chunks verified present",
                s.id,
                uniq.len()
            )],
        )?;
        c.execute(
            "UPDATE jobs SET result=json_set(CASE WHEN result='' THEN '{}' ELSE result END, '$.snapshot', ?1) WHERE id=?2",
            params![s.id, id],
        )?;
        Ok(())
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))??;
    let a = app.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = sched::prune_host(&a, &host2) {
            eprintln!("prune {host2}: {e:#}");
        }
    });
    Ok(StatusCode::NO_CONTENT)
}

/// A backup job may commit only the snapshot id it was dispatched with. Jobs dispatched before
/// ids were recorded (in flight across a server update) still need a valid id.
fn snapshot_id_allowed(job_params: &serde_json::Value, id: &str) -> bool {
    valid_name(id) && job_params["snapshot_id"].as_str().is_none_or(|want| want == id)
}

/// Entries a restore job needs: everything at or below the selected paths.
pub fn select_entries(s: &Snapshot, paths: &[String]) -> Vec<crate::repo::Entry> {
    s.entries
        .iter()
        .filter(|e| {
            paths.iter().any(|p| {
                // "//" trims to "": everything, the same as "/"
                let p = p.trim_end_matches('/');
                p.is_empty() || e.path == p || (e.path.starts_with(p) && e.path.as_bytes().get(p.len()) == Some(&b'/'))
            })
        })
        .cloned()
        .collect()
}

/// Entries a restore-type job reads (and so the chunks it may fetch).
fn job_entries(app: &Arc<App>, kind: &str, p: &serde_json::Value) -> R<Vec<crate::repo::Entry>> {
    let src_host = p["src_host"].as_str().unwrap_or("");
    if kind == "pitrrestore" {
        let find = |s: &Snapshot, path: &str| {
            s.entries
                .iter()
                .find(|e| e.path == path)
                .cloned()
                .context("file gone from the repository")
        };
        let base = app.snapshot(src_host, p["base"][0].as_str().unwrap_or(""))?;
        let mut sel = vec![find(&base, p["base"][1].as_str().unwrap_or(""))?];
        let mut logs: std::collections::HashMap<String, Snapshot> = std::collections::HashMap::new();
        for l in p["logs"].as_array().into_iter().flatten() {
            let (log, path) = (l[0].as_str().unwrap_or(""), l[1].as_str().unwrap_or(""));
            if !logs.contains_key(log) {
                logs.insert(log.to_string(), app.repo.load_log(src_host, log)?);
            }
            sel.push(find(&logs[log], path)?);
        }
        return Ok(sel);
    }
    let paths: Vec<String> = match kind {
        "restore" => serde_json::from_value(p["paths"].clone()).unwrap_or_default(),
        "dbrestore" => vec![p["path"].as_str().unwrap_or("").to_string()],
        _ => return Err(err(StatusCode::BAD_REQUEST, "job has no entries")),
    };
    let s = app.snapshot(src_host, p["snapshot"].as_str().unwrap_or(""))?;
    let mut sel = select_entries(&s, &paths);
    if kind == "dbrestore" {
        sel.retain(|e| e.kind == 'f');
    }
    Ok(sel)
}

async fn agent_entries(State(app): St, headers: HeaderMap, Path(id): Path<i64>) -> R<Vec<u8>> {
    let host = agent_host(&app, &headers)?;
    let (kind, p) = running_job(&app, &host, id)?;
    tokio::task::spawn_blocking(move || -> R<Vec<u8>> {
        let sel = job_entries(&app, &kind, &p)?;
        Ok(zstd::encode_all(&serde_json::to_vec(&sel).map_err(anyhow::Error::from)?[..], 3).map_err(anyhow::Error::from)?)
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))?
}

/// Chunks the host's running restore job may fetch; an agent cannot read other hosts' data.
fn chunk_scope(app: &Arc<App>, host: &str) -> R<Arc<HashSet<String>>> {
    let job: Option<(i64, String, String)> = app
        .db()
        .query_row(
            "SELECT id, kind, params FROM jobs WHERE host=?1 AND status='running' AND kind IN ('restore','dbrestore','pitrrestore') ORDER BY id DESC LIMIT 1",
            [host],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (id, kind, p) = job.ok_or_else(|| err(StatusCode::FORBIDDEN, "no running restore job"))?;
    if let Some((_, set)) = app
        .gates
        .chunk_scope
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(j, _)| *j == id)
    {
        return Ok(set.clone());
    }
    let p: serde_json::Value = serde_json::from_str(&p).unwrap_or_default();
    let set: Arc<HashSet<String>> = Arc::new(job_entries(app, &kind, &p)?.into_iter().flat_map(|e| e.chunks).collect());
    let mut c = app.gates.chunk_scope.lock().unwrap_or_else(|p| p.into_inner());
    // shortcut: parallel first requests of a job each build the set; restores fetch one chunk at a time
    if let Some((_, s)) = c.iter().find(|(j, _)| *j == id) {
        return Ok(s.clone());
    }
    c.insert(0, (id, set.clone()));
    c.truncate(8);
    Ok(set)
}

async fn agent_finish(State(app): St, headers: HeaderMap, Path(id): Path<i64>, body: Body) -> R<StatusCode> {
    let host = agent_host(&app, &headers)?;
    let (kind, _) = running_job(&app, &host, id)?;
    // read after authentication: a backup with many warnings sends several MiB
    let f: Finish =
        serde_json::from_slice(&agent_body(body, CHUNK_BODY_LIMIT).await?).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    // the job may have ended (and another started) while the body was arriving
    running_job(&app, &host, id)?;
    let subject = {
        let c = app.db();
        let (cancel, prev): (i64, String) =
            c.query_row("SELECT cancel, result FROM jobs WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut result: serde_json::Value = serde_json::from_str(&prev).unwrap_or(serde_json::json!({}));
        if let (Some(obj), Some(new)) = (result.as_object_mut(), f.result.as_object()) {
            for (k, v) in new {
                obj.insert(k.clone(), v.clone());
            }
        }
        let committed = result.get("snapshot").is_some();
        let warnings = result["warnings"].as_array().map(|a| a.len()).unwrap_or(0);
        let mut error = f.error.clone();
        let status = if cancel != 0 && !f.ok {
            "cancelled"
        } else if !f.ok {
            "failed"
        } else if kind == "backup" && !committed {
            error = "agent finished without committing a snapshot".into();
            "failed"
        } else if warnings > 0 {
            "warning"
        } else {
            "success"
        };
        c.execute(
            "UPDATE jobs SET status=?1, error=?2, result=?3, finished=?4, last_update=?4 WHERE id=?5",
            params![status, error, result.to_string(), db::now(), id],
        )?;
        if kind == "backup" {
            // The agent's last progress report (final upload count) arrives after the snapshot commit.
            c.execute(
                "UPDATE snapshots SET bytes_new=(SELECT bytes_new FROM jobs WHERE id=?1) WHERE job=?1",
                [id],
            )?;
        }
        if kind == "rotate" && !f.ok {
            c.execute("UPDATE hosts SET agent_key_hash_new=NULL WHERE name=?1", [&host])?;
        }
        if kind == "detect" && f.ok {
            c.execute("UPDATE hosts SET detect=?1 WHERE name=?2", params![f.result.to_string(), host])?;
        }
        if kind == "backup" && f.ok && f.result.get("dbs").is_some() {
            let det = serde_json::json!({"dbs": f.result["dbs"], "containers": serde_json::Value::Null});
            let old: Option<String> = c
                .query_row("SELECT detect FROM hosts WHERE name=?1", [&host], |r| r.get(0))
                .optional()?
                .flatten();
            let mut merged: serde_json::Value = old.and_then(|o| serde_json::from_str(&o).ok()).unwrap_or(det.clone());
            merged["dbs"] = det["dbs"].clone();
            c.execute("UPDATE hosts SET detect=?1 WHERE name=?2", params![merged.to_string(), host])?;
        }
        let subject = match status {
            "failed" => Some(format!("[rbackup] {kind} FAILED on {host}")),
            "warning" => Some(format!("[rbackup] {kind} on {host} finished with {warnings} warnings")),
            _ => None,
        };
        let body = format!(
            "Job {id} ({kind}) on {host}: {status}\n{error}\n\nWarnings:\n{}",
            result["warnings"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str()).take(50).collect::<Vec<_>>().join("\n"))
                .unwrap_or_default()
        );
        subject.map(|s| (s, body))
    };
    if let Some((s, b)) = subject {
        sched::alert(&app, &format!("job:{id}"), &s, &b).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Deserialize)]
struct ArchQ {
    #[serde(default)]
    arch: String,
    /// empty from agents before 0.6.0: linux
    #[serde(default)]
    os: String,
}

/// Agent binary for deployment/self-update. Other architectures are shipped next to the
/// server binary as /usr/local/share/rbackup/rbackup-<arch>.
async fn agent_binary(Query(q): Query<ArchQ>) -> R<Response> {
    // streamed: tens of MB per request are not held in memory
    let f = tokio::fs::File::open(agent_binary_path(&q.arch, &q.os)?)
        .await
        .map_err(anyhow::Error::from)?;
    Ok(axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(f)).into_response())
}

/// Ed25519 signature (hex) of the agent binary; agents verify it before replacing themselves.
async fn agent_binary_sig(State(app): St, Query(q): Query<ArchQ>) -> R<String> {
    use ed25519_dalek::Signer;
    let path = agent_binary_path(&q.arch, &q.os)?;
    let mtime = tokio::fs::metadata(&path)
        .await
        .and_then(|m| m.modified())
        .map_err(anyhow::Error::from)?;
    // unauthenticated: read and sign each build once, not on every request
    if let Some((p, t, sig)) = app.sig_cache.lock().unwrap_or_else(|p| p.into_inner()).as_ref()
        && *p == path
        && *t == mtime
    {
        return Ok(sig.clone());
    }
    let bin = tokio::fs::read(&path).await.map_err(anyhow::Error::from)?;
    let sig = hex::encode(app.sign.sign(&bin).to_bytes());
    *app.sig_cache.lock().unwrap_or_else(|p| p.into_inner()) = Some((path, mtime, sig.clone()));
    Ok(sig)
}

/// Public signing key for agents enrolled before keys were pinned at enrollment.
async fn agent_sign_key(State(app): St, headers: HeaderMap) -> R<String> {
    agent_host(&app, &headers)?;
    Ok(hex::encode(app.sign.verifying_key().as_bytes()))
}

fn agent_binary_path(arch: &str, os: &str) -> R<PathBuf> {
    let arch = if arch.is_empty() { std::env::consts::ARCH } else { arch };
    if !matches!(os, "" | "linux") {
        if !matches!(os, "windows" | "macos" | "freebsd") || !matches!(arch, "x86_64" | "aarch64") {
            return Err(err(StatusCode::BAD_REQUEST, "unsupported platform"));
        }
        let exe = if os == "windows" { ".exe" } else { "" };
        let p = PathBuf::from(format!("/usr/local/share/rbackup/rbackup-{os}-{arch}{exe}"));
        if !p.exists() {
            return Err(err(StatusCode::NOT_FOUND, format!("no agent build for {os}/{arch} on this server")));
        }
        return Ok(p);
    }
    let path = match arch {
        "x86_64" | "aarch64" => {
            let p = PathBuf::from(format!("/usr/local/share/rbackup/rbackup-{arch}"));
            if p.exists() {
                p
            } else if arch == std::env::consts::ARCH {
                std::env::current_exe().map_err(anyhow::Error::from)?
            } else {
                return Err(err(StatusCode::NOT_FOUND, format!("no agent build for {arch}")));
            }
        }
        _ => return Err(err(StatusCode::BAD_REQUEST, "unsupported architecture")),
    };
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_selection_stops_at_name_boundaries() {
        let e = |p: &str| crate::repo::Entry {
            path: p.into(),
            kind: 'f',
            ..serde_json::from_str(r#"{"path":"","kind":"f","mode":0,"uid":0,"gid":0,"mtime":0,"ctime":0,"ino":0,"size":0}"#).unwrap()
        };
        let s = Snapshot {
            entries: ["/data", "/data/a", "/data2/b", "/etc/x"].map(e).to_vec(),
            ..serde_json::from_str(r#"{"host":"h","id":"i","kind":"full","started":0,"finished":0,"entries":[]}"#).unwrap()
        };
        let sel = |p: &str| select_entries(&s, &[p.to_string()]).into_iter().map(|e| e.path).collect::<Vec<_>>();
        assert_eq!(sel("/data"), ["/data", "/data/a"]);
        assert_eq!(sel("/data/"), ["/data", "/data/a"]);
        assert_eq!(sel("/data/a"), ["/data/a"]);
        assert_eq!(sel("/").len(), 4);
        assert_eq!(sel("//").len(), 4);
        assert!(sel("/dat").is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn an_existing_database_folder_is_closed_to_others() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("db")).unwrap();
        crate::plat::set_mode(&d.path().join("db"), 0o755).unwrap();
        let dir = private_db_dir(d.path()).unwrap();
        assert_eq!(crate::plat::unix_meta(&std::fs::metadata(dir).unwrap()).0, 0o700);
    }

    #[test]
    fn snapshot_ids() {
        let p = serde_json::json!({"full": false, "snapshot_id": "20261201T020000Z"});
        assert!(snapshot_id_allowed(&p, "20261201T020000Z"));
        assert!(!snapshot_id_allowed(&p, "20251201T020000Z"));
        assert!(!snapshot_id_allowed(&p, "99999999T999999Z"));
        // job dispatched by an older server: any valid id
        assert!(snapshot_id_allowed(&serde_json::json!({}), "20261201T020000Z"));
        assert!(!snapshot_id_allowed(&serde_json::json!({}), "../x"));
    }

    #[test]
    fn batch_parse() {
        let h = crate::repo::hash_hex(b"x");
        let mut b = h.as_bytes().to_vec();
        b.extend_from_slice(&3u32.to_be_bytes());
        b.extend_from_slice(b"abc");
        let v = parse_batch(&b).unwrap();
        assert_eq!(v, vec![(h.clone(), &b"abc"[..])]);
        assert!(parse_batch(&b[..b.len() - 1]).is_err());
        assert!(parse_batch(b"zz").is_err());
    }
}
