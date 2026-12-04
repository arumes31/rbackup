//! Web UI: embedded static assets plus a JSON API behind session login.

use super::{App, R, St, db, err, sched, select_entries};
use crate::repo::{Entry, valid_name};
use anyhow::Result;
use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header, request::Parts};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

const INDEX: &str = include_str!("../../web/index.html");
/// UI modules (plain ES modules, no build step), served at /js/<name>.
const JS: &[(&str, &str)] = &[
    ("core.js", include_str!("../../web/js/core.js")),
    ("ui.js", include_str!("../../web/js/ui.js")),
    ("session.js", include_str!("../../web/js/session.js")),
    ("jobs.js", include_str!("../../web/js/jobs.js")),
    ("restore.js", include_str!("../../web/js/restore.js")),
    ("admin.js", include_str!("../../web/js/admin.js")),
    ("main.js", include_str!("../../web/js/main.js")),
    ("util.js", include_str!("../../web/js/util.js")),
    ("charts.js", include_str!("../../web/js/charts.js")),
    ("calendar.js", include_str!("../../web/js/calendar.js")),
];
const APP_CSS: &str = include_str!("../../web/app.css");
const SESSION_TTL: i64 = 12 * 3600;
static DUMMY_HASH: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| hash_password("rbackup-no-such-user").unwrap_or_default());

pub struct User {
    pub name: String,
    pub role: String,
}

impl User {
    fn admin(&self) -> R<()> {
        if self.role == "admin" {
            Ok(())
        } else {
            Err(err(StatusCode::FORBIDDEN, "admin role required"))
        }
    }
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            (k == name).then(|| v.to_string())
        })
}

impl FromRequestParts<Arc<App>> for User {
    type Rejection = super::ApiError;
    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Self::Rejection> {
        // Cross-site requests cannot set custom headers without CORS: cheap CSRF guard.
        if parts.method != Method::GET && parts.headers.get("x-rbackup").is_none() {
            return Err(err(StatusCode::FORBIDDEN, "missing x-rbackup header"));
        }
        let tok = cookie(&parts.headers, "rb_session").ok_or_else(|| err(StatusCode::UNAUTHORIZED, "login required"))?;
        // Sessions live in SQLite (token hashed) so they survive server restarts.
        let c = app.db();
        let now = db::now();
        c.execute("DELETE FROM sessions WHERE expires < ?1", [now])?;
        let th = crate::repo::hash_hex(tok.as_bytes());
        let row: Option<(String, String)> = c
            .query_row(
                "SELECT s.user, u.role FROM sessions s JOIN users u ON u.name = s.user WHERE s.token_hash=?1",
                [&th],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (name, role) = row.ok_or_else(|| err(StatusCode::UNAUTHORIZED, "login required"))?;
        c.execute("UPDATE sessions SET expires=?1 WHERE token_hash=?2", params![now + SESSION_TTL, th])?;
        Ok(User { name, role })
    }
}

pub fn hash_password(p: &str) -> Result<String> {
    let salt = SaltString::generate(&mut argon2::password_hash::rand_core::OsRng);
    Ok(Argon2::default()
        .hash_password(p.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .to_string())
}

fn verify_password(p: &str, h: &str) -> bool {
    PasswordHash::new(h)
        .map(|ph| Argon2::default().verify_password(p.as_bytes(), &ph).is_ok())
        .unwrap_or(false)
}

/// First start: create `admin` with a random password, written to <data>/initial-admin-password.
pub fn ensure_admin(c: &Connection, data: &std::path::Path) -> Result<()> {
    let f = data.join("initial-admin-password");
    // files written by older versions were readable by other host users
    if f.exists() {
        std::fs::set_permissions(&f, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    }
    let n: i64 = c.query_row("SELECT count(*) FROM users", [], |r| r.get(0))?;
    if n > 0 {
        return Ok(());
    }
    let pw = std::env::var("RBACKUP_ADMIN_PASSWORD").unwrap_or_else(|_| hex::encode(rand::random::<[u8; 12]>()));
    c.execute(
        "INSERT INTO users(name, hash, role) VALUES ('admin', ?1, 'admin')",
        [hash_password(&pw)?],
    )?;
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        // owner-only from the start: the data directory may be readable by other host users
        let mut w = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&f)?;
        w.write_all(format!("{pw}\n").as_bytes())?;
    }
    eprintln!("created user 'admin'; password written to {}", f.display());
    Ok(())
}

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/", get(|h: HeaderMap| async move { asset(&h, "text/html; charset=utf-8", INDEX) }))
        .route("/js/{name}", get(js_module))
        .route(
            "/app.css",
            get(|h: HeaderMap| async move { asset(&h, "text/css; charset=utf-8", APP_CSS) }),
        )
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/login", post(login).layer(DefaultBodyLimit::max(super::PREAUTH_BODY_LIMIT)))
        .route("/api/logout", post(logout))
        .route("/api/me", get(me))
        .route("/api/events", get(events))
        .route("/api/dashboard", get(dashboard))
        .route("/api/hosts", get(hosts).post(host_add))
        .route("/api/hosts/{name}", get(host_get).put(host_put).delete(host_delete))
        .route("/api/hosts/{name}/run", post(host_run))
        .route("/api/hosts/{name}/detect", post(host_detect))
        .route("/api/hosts/{name}/token", post(host_token))
        .route("/api/hosts/{name}/rotate-key", post(host_rotate))
        .route("/api/hosts/{name}/update-agent", post(host_update))
        .route("/api/hosts/{name}/snapshots", get(host_snapshots))
        .route("/api/snapshots/{host}/{id}", get(snap_info).delete(snap_delete))
        .route("/api/snapshots/{host}/{id}/ls", get(snap_ls))
        .route("/api/snapshots/{host}/{id}/search", get(snap_search))
        .route("/api/snapshots/{host}/{id}/download", get(snap_download))
        .route("/api/snapshots/{host}/{id}/diff", get(snap_diff))
        .route("/api/snapshots/{host}/{id}/protect", put(snap_protect))
        .route("/api/restore", post(restore))
        .route("/api/dbrestore", post(dbrestore))
        .route("/api/jobs", get(jobs))
        .route("/api/jobs/{id}", get(job_get))
        .route("/api/jobs/{id}/cancel", post(job_cancel))
        .route("/api/health", get(health))
        .route("/api/health/verify", post(health_verify))
        .route("/api/settings", get(settings_get).put(settings_put))
        .route("/api/settings/test-mail", post(test_mail))
        .route("/api/users", get(users).post(user_add))
        .route("/api/users/{name}", delete(user_delete).put(user_put))
        .route("/api/key", post(key_export))
        .route("/api/audit", get(audit_list))
        .route("/api/alerts", get(alerts_list))
        .route("/api/alerts/{id}", get(alert_get))
        .route("/api/alerts/{id}/ack", post(alert_ack))
        .route("/api/hosts/{name}/history", get(file_history))
        .route("/api/snapshots/{host}/{id}/estimate", post(snap_estimate))
        .route("/api/snapshots/{host}/{id}/preview", get(snap_preview))
}

async fn js_module(headers: HeaderMap, Path(name): Path<String>) -> R<Response> {
    let (_, body) = JS
        .iter()
        .find(|(n, _)| *n == name)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such module"))?;
    Ok(asset(&headers, "text/javascript; charset=utf-8", body))
}

/// True when the client lists gzip in Accept-Encoding with a non-zero quality.
/// shortcut: `*` is ignored (browsers always name gzip), so such clients get identity.
fn accepts_gzip(headers: &HeaderMap) -> bool {
    let zero_q = |a: &str| {
        a.split_once('=')
            .is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case("q") && v.trim().parse::<f32>().is_ok_and(|q| q <= 0.0))
    };
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| {
            let mut p = t.split(';').map(str::trim);
            p.next().is_some_and(|n| n.eq_ignore_ascii_case("gzip")) && !p.any(zero_q)
        })
}

/// An embedded asset; gzipped once on first use and sent compressed when the client accepts it.
fn asset(headers: &HeaderMap, ctype: &'static str, body: &'static str) -> Response {
    static GZ: std::sync::LazyLock<std::sync::Mutex<HashMap<usize, Vec<u8>>>> = std::sync::LazyLock::new(Default::default);
    let base = [
        (header::CONTENT_TYPE, ctype),
        (header::CACHE_CONTROL, "no-cache"),
        (header::VARY, "accept-encoding"),
    ];
    if !accepts_gzip(headers) {
        return (base, body).into_response();
    }
    let gz = GZ
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(body.as_ptr() as usize)
        .or_insert_with(|| gzip(body.as_bytes()))
        .clone();
    (base, [(header::CONTENT_ENCODING, "gzip")], gz).into_response()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    // writing into a Vec cannot fail
    let _ = e.write_all(data);
    e.finish().unwrap_or_default()
}

fn rows(c: &Connection, sql: &str, p: impl rusqlite::Params) -> R<Vec<Value>> {
    let mut st = c.prepare(sql)?;
    let names: Vec<String> = st.column_names().map(|s| s.to_string()).collect();
    let v = st
        .query_map(p, |r| {
            let mut m = serde_json::Map::new();
            for (i, n) in names.iter().enumerate() {
                let v = match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Null => Value::Null,
                    rusqlite::types::ValueRef::Integer(x) => json!(x),
                    rusqlite::types::ValueRef::Real(x) => json!(x),
                    rusqlite::types::ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                    rusqlite::types::ValueRef::Blob(_) => Value::Null,
                };
                m.insert(n.clone(), v);
            }
            Ok(Value::Object(m))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(v)
}

// ---------- auth ----------

#[derive(Deserialize)]
struct Login {
    user: String,
    pass: String,
}

async fn login(State(app): St, Json(l): Json<Login>) -> R<Response> {
    // Bounded wait: a flood of bad logins must not queue real users for minutes.
    let Ok(_gate) = tokio::time::timeout(std::time::Duration::from_secs(5), app.login_gate.lock()).await else {
        return Err(err(StatusCode::TOO_MANY_REQUESTS, "too many login attempts, try again shortly"));
    };
    let row: Option<(String, String)> = app
        .db()
        .query_row("SELECT hash, role FROM users WHERE name=?1", [&l.user], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    // Unknown users cost a hash check too, so response times do not reveal which names exist.
    let ok = match &row {
        Some((h, _)) => verify_password(&l.pass, h),
        None => {
            verify_password(&l.pass, &DUMMY_HASH);
            false
        }
    };
    if !ok {
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        let user: String = l.user.chars().take(64).collect();
        db::audit(&app.db(), &user, "login-failed", "");
        return Err(err(StatusCode::UNAUTHORIZED, "wrong user or password"));
    }
    drop(_gate);
    let role = row.map(|r| r.1).unwrap_or_default();
    let tok = hex::encode(rand::random::<[u8; 32]>());
    app.db().execute(
        "INSERT INTO sessions(token_hash, user, expires) VALUES (?1, ?2, ?3)",
        params![crate::repo::hash_hex(tok.as_bytes()), l.user, db::now() + SESSION_TTL],
    )?;
    db::audit(&app.db(), &l.user, "login", "");
    Ok((
        [(
            header::SET_COOKIE,
            format!("rb_session={tok}; Path=/; HttpOnly; SameSite=Strict; Max-Age={SESSION_TTL}"),
        )],
        Json(json!({"user": l.user, "role": role})),
    )
        .into_response())
}

async fn logout(State(app): St, headers: HeaderMap) -> impl IntoResponse {
    if let Some(t) = cookie(&headers, "rb_session") {
        let _ = app
            .db()
            .execute("DELETE FROM sessions WHERE token_hash=?1", [crate::repo::hash_hex(t.as_bytes())]);
    }
    [(header::SET_COOKIE, "rb_session=; Path=/; Max-Age=0".to_string())]
}

async fn me(u: User) -> Json<Value> {
    Json(json!({"user": u.name, "role": u.role, "version": env!("CARGO_PKG_VERSION"), "agent_url": agent_url()}))
}

/// Server-sent events: "change" whenever a job changes, a comment every 25 s as keep-alive.
async fn events(State(app): St, _u: User) -> Response {
    use tokio::io::AsyncWriteExt;
    let mut changes = app.events.subscribe();
    let mut stop = app.shutdown.subscribe();
    let (rd, mut wr) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        if wr
            .write_all(
                b"retry: 5000

",
            )
            .await
            .is_err()
        {
            return;
        }
        loop {
            let msg: &[u8] = tokio::select! {
                r = changes.changed() => if r.is_err() { break } else { b"event: change
data: {}

" },
                _ = stop.wait_for(|s| *s) => break,
                _ = tokio::time::sleep(std::time::Duration::from_secs(25)) => b": ping

",
            };
            // Ends when the browser went away, stops reading for 30 s, or the server shuts down.
            let sent = tokio::select! {
                r = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                    wr.write_all(msg).await?;
                    wr.flush().await
                }) => matches!(r, Ok(Ok(()))),
                _ = stop.wait_for(|s| *s) => false,
            };
            if !sent {
                break;
            }
        }
    });
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
            // nginx (the reverse proxy in front of the UI) must not buffer the stream
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        Body::from_stream(tokio_util::io::ReaderStream::new(rd)),
    )
        .into_response()
}

/// URL agents use to reach the server: the UI may be opened through a reverse proxy
/// (with SSO in front) that agents cannot pass, so the enroll command must not use it.
fn agent_url() -> Option<String> {
    std::env::var("RBACKUP_AGENT_URL").ok().filter(|s| !s.is_empty()).or_else(|| {
        let l = std::env::var("RBACKUP_LISTEN").ok()?;
        (!l.starts_with("0.0.0.0") && !l.starts_with("[::]")).then(|| format!("http://{l}"))
    })
}

// ---------- dashboard & hosts ----------

fn host_status(c: &Connection, name: &str, paused: i64, last_seen: Option<i64>) -> R<Value> {
    let now = db::now();
    let last_job = rows(
        c,
        "SELECT id, status, kind, finished, error FROM jobs WHERE host=?1 AND kind='backup' AND status NOT IN ('queued','running') ORDER BY id DESC LIMIT 1",
        [name],
    )?;
    let running = rows(
        c,
        "SELECT id, kind, progress, started FROM jobs WHERE host=?1 AND status IN ('queued','running') ORDER BY id LIMIT 1",
        [name],
    )?;
    let last_ok: Option<i64> = c
        .query_row("SELECT max(finished) FROM snapshots WHERE host=?1", [name], |r| r.get(0))
        .optional()?
        .flatten();
    let online = last_seen.is_some_and(|t| t > now - 90);
    let last_status = last_job.first().and_then(|j| j["status"].as_str()).unwrap_or("");
    let state = if paused != 0 {
        "paused"
    } else if last_ok.is_none_or(|t| t < now - 26 * 3600) || last_status == "failed" || last_status == "missed" {
        "red"
    } else if last_status == "warning" || !online {
        "yellow"
    } else {
        "green"
    };
    Ok(json!({"state": state, "online": online, "last_ok": last_ok, "last_job": last_job.first(), "active": running.first()}))
}

async fn dashboard(State(app): St, _u: User) -> R<Json<Value>> {
    let c = app.db();
    let mut hosts = rows(
        &c,
        "SELECT h.name, h.paused, h.last_seen, h.agent_version, h.schedule, h.tz, h.health, h.agent_key_hash IS NOT NULL AS enrolled,
           (SELECT count(*) FROM snapshots s WHERE s.host=h.name) AS snapshots,
           (SELECT coalesce(sum(bytes_new),0) FROM snapshots s WHERE s.host=h.name) AS stored,
           (SELECT size FROM snapshots s WHERE s.host=h.name ORDER BY id DESC LIMIT 1) AS size
         FROM hosts h ORDER BY h.name",
        [],
    )?;
    for h in hosts.iter_mut() {
        let name = h["name"].as_str().unwrap_or("").to_string();
        h["status"] = host_status(&c, &name, h["paused"].as_i64().unwrap_or(0), h["last_seen"].as_i64())?;
        h["health"] = h["health"]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
    }
    let failures = rows(
        &c,
        "SELECT id, host, kind, status, error, started, created, finished FROM jobs WHERE status IN ('failed','missed','warning') AND coalesce(finished, created) > ?1 AND NOT EXISTS (SELECT 1 FROM jobs j2 WHERE j2.host = jobs.host AND j2.kind = jobs.kind AND j2.status = 'success' AND j2.id > jobs.id) ORDER BY id DESC LIMIT 15",
        [db::now() - 3 * 86400],
    )?;
    let (free, total) = super::disk_space(app.repo.root());
    Ok(Json(json!({
        "hosts": hosts, "failures": failures, "default_tz": db::setting(&c, "tz"),
        "server_version": env!("CARGO_PKG_VERSION"),
        // never exported: the UI reminds admins (without the key the backups are unreadable)
        "key_exported": c.query_row("SELECT count(*) FROM audit WHERE action='key-export'", [], |r| r.get::<_, i64>(0))? > 0,
        "forecast": sched::forecast_from_db(&c),
        "disk": {"free": free, "total": total, "repo": db::setting(&c, "repo_size").parse::<u64>().unwrap_or(0)},
        "last_verify": serde_json::from_str::<Value>(&db::setting(&c, "last_verify")).unwrap_or(Value::Null),
    })))
}

async fn hosts(State(app): St, _u: User) -> R<Json<Vec<Value>>> {
    Ok(Json(rows(&app.db(), "SELECT name FROM hosts ORDER BY name", [])?))
}

#[derive(Deserialize)]
struct NewHost {
    name: String,
}

async fn host_add(State(app): St, u: User, Json(h): Json<NewHost>) -> R<Json<Value>> {
    u.admin()?;
    if !valid_name(&h.name) || h.name == "-" {
        return Err(err(StatusCode::BAD_REQUEST, "host name: letters, digits, - _ . only"));
    }
    let tok = hex::encode(rand::random::<[u8; 24]>());
    let c = app.db();
    c.execute(
        "INSERT INTO hosts(name, enroll_token, created) VALUES (?1, ?2, ?3)",
        params![h.name, tok, db::now()],
    )
    .map_err(|e| err(StatusCode::CONFLICT, e.to_string()))?;
    db::audit(&c, &u.name, "host-add", &h.name);
    Ok(Json(json!({"name": h.name, "token": tok})))
}

async fn host_get(State(app): St, _u: User, Path(name): Path<String>) -> R<Json<Value>> {
    let c = app.db();
    let mut v = rows(
        &c,
        "SELECT name, schedule, tz, includes, excludes, stop_services, retention, full_day, paused, bwlimit_kbit, one_fs, fs_snapshot, per_db_dumps, last_seen, agent_version, agent_hostname, detect, health, enroll_token IS NOT NULL AS pending_enroll, agent_key_hash IS NOT NULL AS enrolled FROM hosts WHERE name=?1",
        [&name],
    )?;
    let mut h = v.pop().ok_or_else(|| err(StatusCode::NOT_FOUND, "no such host"))?;
    for k in ["includes", "excludes", "stop_services", "detect", "health"] {
        if let Some(s) = h[k].as_str() {
            h[k] = serde_json::from_str(s).unwrap_or(Value::Null);
        }
    }
    h["status"] = host_status(&c, &name, h["paused"].as_i64().unwrap_or(0), h["last_seen"].as_i64())?;
    h["default_excludes"] = serde_json::from_str(&db::setting(&c, "default_excludes")).unwrap_or(Value::Null);
    h["default_tz"] = json!(db::setting(&c, "tz"));
    Ok(Json(h))
}

#[derive(Deserialize)]
struct HostCfg {
    schedule: String,
    #[serde(default)]
    tz: String,
    includes: Vec<String>,
    excludes: Vec<String>,
    stop_services: Vec<String>,
    retention: i64,
    full_day: i64,
    paused: bool,
    #[serde(default)]
    bwlimit_kbit: Option<i64>,
    #[serde(default)]
    one_fs: Option<bool>,
    #[serde(default)]
    fs_snapshot: Option<bool>,
    #[serde(default)]
    per_db_dumps: Option<bool>,
}

fn clean_paths(v: Vec<String>) -> R<Vec<String>> {
    let v: Vec<String> = v.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if v.iter().any(|p| !(p.starts_with('/') || p.starts_with('*'))) {
        return Err(err(StatusCode::BAD_REQUEST, "paths must be absolute (or *suffix patterns)"));
    }
    Ok(v)
}

async fn host_put(State(app): St, u: User, Path(name): Path<String>, Json(h): Json<HostCfg>) -> R<StatusCode> {
    u.admin()?;
    if !h.schedule.trim().is_empty() && crate::clock::parse_hm(&h.schedule).is_none() {
        return Err(err(StatusCode::BAD_REQUEST, "schedule must be HH:MM (or empty to disable)"));
    }
    if !h.tz.is_empty() && !crate::clock::valid_tz(&h.tz) {
        return Err(err(StatusCode::BAD_REQUEST, "unknown time zone"));
    }
    if h.bwlimit_kbit.is_some_and(|b| !(0..=100_000_000).contains(&b)) {
        return Err(err(StatusCode::BAD_REQUEST, "bandwidth limit: 0 (unlimited) to 100000000 kbit/s"));
    }
    if !(1..=365).contains(&h.retention) || !(0..=7).contains(&h.full_day) {
        return Err(err(StatusCode::BAD_REQUEST, "retention 1-365, full day 0 (Sun) - 6, 7 = never"));
    }
    let includes = clean_paths(h.includes)?;
    if includes.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "at least one include path"));
    }
    let stop: Vec<String> = h
        .stop_services
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if stop.iter().any(|s| !valid_name(s) && !s.ends_with(".service")) {
        return Err(err(StatusCode::BAD_REQUEST, "invalid service/container name"));
    }
    let c = app.db();
    let n = c.execute(
        "UPDATE hosts SET schedule=?1, tz=?2, includes=?3, excludes=?4, stop_services=?5, retention=?6, full_day=?7, paused=?8 WHERE name=?9",
        params![
            h.schedule.trim(),
            h.tz,
            json!(includes).to_string(),
            json!(clean_paths(h.excludes)?).to_string(),
            json!(stop).to_string(),
            h.retention,
            h.full_day,
            h.paused as i64,
            name
        ],
    )?;
    if n == 0 {
        return Err(err(StatusCode::NOT_FOUND, "no such host"));
    }
    // Options sent as null/absent keep their value.
    c.execute(
        "UPDATE hosts SET bwlimit_kbit=coalesce(?1, bwlimit_kbit), one_fs=coalesce(?2, one_fs), fs_snapshot=coalesce(?3, fs_snapshot), per_db_dumps=coalesce(?4, per_db_dumps) WHERE name=?5",
        params![h.bwlimit_kbit, h.one_fs, h.fs_snapshot, h.per_db_dumps, name],
    )?;
    db::audit(&c, &u.name, "host-edit", &name);
    Ok(StatusCode::NO_CONTENT)
}

async fn host_delete(State(app): St, u: User, Path(name): Path<String>) -> R<StatusCode> {
    u.admin()?;
    let c = app.db();
    let snaps: i64 = c.query_row("SELECT count(*) FROM snapshots WHERE host=?1", [&name], |r| r.get(0))?;
    if snaps > 0 {
        return Err(err(
            StatusCode::CONFLICT,
            "delete its snapshots first (or pause the host to keep them)",
        ));
    }
    c.execute("DELETE FROM hosts WHERE name=?1", [&name])?;
    db::audit(&c, &u.name, "host-delete", &name);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct RunReq {
    #[serde(default)]
    full: bool,
}

/// Oldest agent that understands a job. Older agents ignore unknown fields (a dry-run restore
/// would really restore) and cannot parse unknown commands, so such jobs are refused up front.
pub(super) fn min_agent_version(kind: &str, p: &Value) -> Option<&'static str> {
    match kind {
        "rotate" => Some("0.5.0"),
        // older agents ignore these: a dry run would restore, no_meta would set owners anyway,
        // and inherited ACLs would stay on files the backup recorded without ACLs
        "restore"
            if p["dry_run"].as_bool() == Some(true) || p["no_meta"].as_bool() == Some(true) || p["strip_acls"].as_bool() == Some(true) =>
        {
            Some("0.5.0")
        }
        "dbrestore" if p["engine"] == "pgrestore" => Some("0.5.0"),
        _ => None,
    }
}

fn agent_supports(host: &str, have: &str, kind: &str, p: &Value) -> R<()> {
    if let Some(min) = min_agent_version(kind, p)
        && crate::proto::version(have) < crate::proto::version(min)
    {
        return Err(err(
            StatusCode::CONFLICT,
            format!("the agent on {host} is version {have}; this needs {min} or newer (update the agent first)"),
        ));
    }
    Ok(())
}

fn queue(app: &App, u: &User, host: &str, kind: &str, p: Value) -> R<Json<Value>> {
    let c = app.db();
    let agent: Option<Option<String>> = c
        .query_row(
            "SELECT agent_version FROM hosts WHERE name=?1 AND agent_key_hash IS NOT NULL",
            [host],
            |r| r.get(0),
        )
        .optional()?;
    let Some(agent_version) = agent else {
        return Err(err(StatusCode::BAD_REQUEST, "host has no enrolled agent"));
    };
    agent_supports(host, agent_version.as_deref().unwrap_or(""), kind, &p)?;
    let id = db::create_job(&c, host, kind, &p, &u.name, None, None)?;
    db::audit(&c, &u.name, kind, &format!("{host} job {id} {p}"));
    Ok(Json(json!({"job": id})))
}

async fn host_run(State(app): St, u: User, Path(name): Path<String>, Json(r): Json<RunReq>) -> R<Json<Value>> {
    u.admin()?;
    queue(&app, &u, &name, "backup", json!({"full": r.full}))
}

async fn host_detect(State(app): St, u: User, Path(name): Path<String>) -> R<Json<Value>> {
    u.admin()?;
    queue(&app, &u, &name, "detect", json!({}))
}

async fn host_update(State(app): St, u: User, Path(name): Path<String>) -> R<Json<Value>> {
    u.admin()?;
    queue(&app, &u, &name, "update", json!({}))
}

async fn host_rotate(State(app): St, u: User, Path(name): Path<String>) -> R<Json<Value>> {
    u.admin()?;
    queue(&app, &u, &name, "rotate", json!({}))
}

async fn host_token(State(app): St, u: User, Path(name): Path<String>) -> R<Json<Value>> {
    u.admin()?;
    let tok = hex::encode(rand::random::<[u8; 24]>());
    let c = app.db();
    // A new enrollment revokes a pending rotated key too.
    if c.execute(
        "UPDATE hosts SET enroll_token=?1, agent_key_hash_new=NULL WHERE name=?2",
        params![tok, name],
    )? == 0
    {
        return Err(err(StatusCode::NOT_FOUND, "no such host"));
    }
    db::audit(&c, &u.name, "host-token", &name);
    Ok(Json(json!({"token": tok})))
}

async fn host_snapshots(State(app): St, _u: User, Path(name): Path<String>) -> R<Json<Vec<Value>>> {
    Ok(Json(rows(
        &app.db(),
        "SELECT * FROM snapshots WHERE host=?1 ORDER BY id DESC",
        [&name],
    )?))
}

// ---------- snapshots ----------

async fn load(app: &Arc<App>, host: String, id: String) -> R<Arc<crate::repo::Snapshot>> {
    if !valid_name(&host) || !valid_name(&id) {
        return Err(err(StatusCode::BAD_REQUEST, "bad snapshot reference"));
    }
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.snapshot(&host, &id))
        .await
        .map_err(|e| anyhow::anyhow!(e))?
        .map_err(|e| err(StatusCode::NOT_FOUND, format!("{e:#}")))
}

fn entry_json(e: &Entry) -> Value {
    json!({"path": e.path, "kind": e.kind.to_string(), "mode": e.mode, "uid": e.uid, "gid": e.gid, "size": e.size,
           "mtime": e.mtime / 1_000_000_000, "target": e.target, "hash": e.hash})
}

async fn snap_info(State(app): St, _u: User, Path((host, id)): Path<(String, String)>) -> R<Json<Value>> {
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

fn parent_of(p: &str) -> &str {
    match p.rfind('/') {
        Some(0) if p.len() > 1 => "/",
        Some(i) if i > 0 => &p[..i],
        _ => "",
    }
}

#[derive(Deserialize)]
struct PathQ {
    #[serde(default)]
    path: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    fmt: String,
    #[serde(default)]
    other: String,
}

async fn snap_ls(State(app): St, _u: User, Path((host, id)): Path<(String, String)>, Query(q): Query<PathQ>) -> R<Json<Value>> {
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
fn container_of(cs: &[crate::repo::Container], path: &str) -> Option<(String, String)> {
    cs.iter()
        .flat_map(|c| c.mounts.iter().map(move |(src, dst)| (c, src, dst)))
        .filter(|(_, src, _)| {
            let s = src.trim_end_matches('/');
            !s.is_empty() && (path == s || (path.starts_with(s) && path.as_bytes().get(s.len()) == Some(&b'/')))
        })
        .max_by_key(|(_, src, _)| src.len())
        .map(|(c, src, dst)| (c.name.clone(), format!("{}{}", dst, &path[src.trim_end_matches('/').len()..])))
}

async fn snap_search(State(app): St, _u: User, Path((host, id)): Path<(String, String)>, Query(q): Query<PathQ>) -> R<Json<Value>> {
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
struct ChunkReader {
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

fn write_archive(repo: Arc<crate::repo::Repo>, entries: Vec<Entry>, base: String, zip: bool, w: impl std::io::Write) -> Result<()> {
    let strip = parent_of(&base).to_string();
    let rel = |p: &str| p.strip_prefix(&strip).unwrap_or(p).trim_start_matches('/').to_string();
    if zip {
        use zip::write::SimpleFileOptions;
        let mut z = zip::ZipWriter::new_stream(w);
        for e in &entries {
            let name = rel(&e.path);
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
        let mut t = tar::Builder::new(zstd::Encoder::new(w, 3)?.auto_finish());
        for e in &entries {
            let name = rel(&e.path);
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
                    h.set_size(e.size);
                    let r = ChunkReader {
                        repo: repo.clone(),
                        chunks: e.chunks.clone().into_iter(),
                        buf: vec![],
                        pos: 0,
                    };
                    t.append_data(&mut h, &name, r)?;
                }
                'l' => {
                    h.set_entry_type(tar::EntryType::Symlink);
                    h.set_size(0);
                    t.append_link(&mut h, &name, e.target.as_deref().unwrap_or(""))?;
                }
                _ => {}
            }
        }
        t.into_inner()?;
    }
    Ok(())
}

async fn snap_download(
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
    let sel = select_entries(&s, std::slice::from_ref(&path));
    if sel.is_empty() && path != "/_db" {
        return Err(err(StatusCode::NOT_FOUND, "path not in snapshot"));
    }
    let single = sel.len() == 1 && sel[0].kind == 'f';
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
    tokio::task::spawn_blocking(move || {
        let mut w = tokio_util::io::SyncIoBridge::new(wr);
        let r = if let Some((a, b)) = range {
            crate::repo::restore_range(&repo, &sel[0], a, b, &mut w)
        } else if single {
            crate::repo::restore_file(&repo, &sel[0], &mut w)
        } else {
            write_archive(repo, sel, path, zip, &mut w)
        };
        if let Err(e) = r {
            eprintln!("download failed: {e:#}");
        }
        let _ = std::io::Write::flush(&mut w);
    });
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(rd));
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

async fn snap_diff(State(app): St, _u: User, Path((host, id)): Path<(String, String)>, Query(q): Query<PathQ>) -> R<Json<Value>> {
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
struct Protect {
    protected: bool,
}

async fn snap_protect(State(app): St, u: User, Path((host, id)): Path<(String, String)>, Json(p): Json<Protect>) -> R<StatusCode> {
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

async fn snap_delete(State(app): St, u: User, Path((host, id)): Path<(String, String)>) -> R<StatusCode> {
    u.admin()?;
    app.repo.delete_snapshot(&host, &id)?;
    app.forget_snapshot(&host, &id);
    let c = app.db();
    c.execute("DELETE FROM snapshots WHERE host=?1 AND id=?2", params![host, id])?;
    db::audit(&c, &u.name, "snapshot-delete", &format!("{host}/{id}"));
    Ok(StatusCode::NO_CONTENT)
}

// ---------- restore ----------

#[derive(Deserialize)]
struct RestoreReq {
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

async fn restore(State(app): St, u: User, Json(r): Json<RestoreReq>) -> R<Json<Value>> {
    u.admin()?;
    if r.paths.is_empty() || r.paths.iter().any(|p| !p.starts_with('/') || p.contains("/../")) {
        return Err(err(StatusCode::BAD_REQUEST, "select absolute paths to restore"));
    }
    if !r.target_path.is_empty() && !r.target_path.starts_with('/') {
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
struct DbRestoreReq {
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

async fn dbrestore(State(app): St, u: User, Json(r): Json<DbRestoreReq>) -> R<Json<Value>> {
    u.admin()?;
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
struct JobsQ {
    #[serde(default)]
    host: String,
    #[serde(default)]
    limit: i64,
}

async fn jobs(State(app): St, _u: User, Query(q): Query<JobsQ>) -> R<Json<Vec<Value>>> {
    let limit = if q.limit <= 0 { 100 } else { q.limit.min(1000) };
    let sql = "SELECT id, host, kind, status, created, started, finished, progress, bytes_new, bytes_read, error, user, params FROM jobs WHERE (?1='' OR host=?1) ORDER BY id DESC LIMIT ?2";
    Ok(Json(rows(&app.db(), sql, params![q.host, limit])?))
}

async fn job_get(State(app): St, _u: User, Path(id): Path<i64>) -> R<Json<Value>> {
    let mut v = rows(&app.db(), "SELECT * FROM jobs WHERE id=?1", [id])?;
    v.pop().map(Json).ok_or_else(|| err(StatusCode::NOT_FOUND, "no such job"))
}

async fn job_cancel(State(app): St, u: User, Path(id): Path<i64>) -> R<StatusCode> {
    u.admin()?;
    let c = app.db();
    c.execute("UPDATE jobs SET cancel=1, last_update=?1 WHERE id=?2", params![db::now(), id])?;
    c.execute(
        "UPDATE jobs SET status='cancelled', finished=?1 WHERE id=?2 AND status='queued'",
        params![db::now(), id],
    )?;
    db::audit(&c, &u.name, "job-cancel", &id.to_string());
    Ok(StatusCode::NO_CONTENT)
}

// ---------- health ----------

async fn health(State(app): St, _u: User) -> R<Json<Value>> {
    let c = app.db();
    let maint = rows(
        &c,
        "SELECT id, status, started, finished, error, result FROM jobs WHERE kind='maintenance' ORDER BY id DESC LIMIT 20",
        [],
    )?;
    let verify = rows(
        &c,
        "SELECT host, id, verify FROM snapshots WHERE verify != '' ORDER BY id DESC LIMIT 50",
        [],
    )?;
    let alerts = rows(
        &c,
        "SELECT id, ts, key, subject, mailed, ack_by, ack_ts, ack_note FROM alerts ORDER BY id DESC LIMIT 30",
        [],
    )?;
    let stats = rows(
        &c,
        "SELECT day, ts, repo, free FROM (SELECT * FROM stats ORDER BY day DESC LIMIT 90) ORDER BY day",
        [],
    )?;
    let logical_all: i64 = c.query_row("SELECT coalesce(sum(size), 0) FROM snapshots", [], |r| r.get(0))?;
    let logical_latest: i64 = c.query_row(
        "SELECT coalesce(sum(size), 0) FROM snapshots s WHERE id = (SELECT max(id) FROM snapshots WHERE host = s.host)",
        [],
        |r| r.get(0),
    )?;
    let bad_chunks: i64 = c.query_row("SELECT count(*) FROM bad_chunks", [], |r| r.get(0))?;
    let (free, total) = super::disk_space(app.repo.root());
    let packs = app.repo.pack_stats();
    Ok(Json(json!({
        "maintenance": maint, "test_restores": verify, "alerts": alerts, "stats": stats,
        "logical": {"all": logical_all, "latest": logical_latest},
        "forecast": sched::forecast_from_db(&c),
        "bad_chunks": bad_chunks,
        "packs": {"packs": packs.0, "chunks": packs.1},
        "disk": {"free": free, "total": total, "repo": db::setting(&c, "repo_size").parse::<u64>().unwrap_or(0)},
        "last_verify": serde_json::from_str::<Value>(&db::setting(&c, "last_verify")).unwrap_or(Value::Null),
    })))
}

#[derive(Deserialize)]
struct VerifyReq {
    #[serde(default)]
    full: bool,
}

async fn health_verify(State(app): St, u: User, Json(v): Json<VerifyReq>) -> R<Json<Value>> {
    u.admin()?;
    // Reserved here, so "started" is only answered when the run really starts.
    let Some(job) = sched::start_maintenance(&app, v.full, true, &u.name)? else {
        return Err(err(StatusCode::CONFLICT, "maintenance is already running"));
    };
    db::audit(&app.db(), &u.name, "verify", if v.full { "full" } else { "sample" });
    let a = app.clone();
    tokio::spawn(async move {
        let a2 = a.clone();
        if let Ok(alerts) = tokio::task::spawn_blocking(move || sched::maintenance(&a2, job, v.full, true)).await {
            for (k, s, b) in alerts {
                sched::alert(&a, &k, &s, &b).await;
            }
        }
    });
    Ok(Json(json!({"started": true})))
}

// ---------- settings, users, key, audit ----------

const SETTING_KEYS: &[&str] = &[
    "tz",
    "max_parallel",
    "default_excludes",
    "retry_until",
    "verify_percent",
    "min_free_gb",
    "warn_free_gb",
    "smtp_host",
    "smtp_port",
    "smtp_user",
    "smtp_pass",
    "smtp_from",
    "smtp_to",
    "smtp_tls",
];

async fn settings_get(State(app): St, _u: User) -> R<Json<Value>> {
    let c = app.db();
    let mut m = serde_json::Map::new();
    for k in SETTING_KEYS {
        let v = db::setting(&c, k);
        m.insert(
            k.to_string(),
            json!(if *k == "smtp_pass" && !v.is_empty() {
                "********".to_string()
            } else {
                v
            }),
        );
    }
    Ok(Json(Value::Object(m)))
}

async fn settings_put(State(app): St, u: User, Json(v): Json<HashMap<String, String>>) -> R<StatusCode> {
    u.admin()?;
    let c = app.db();
    for (k, val) in &v {
        if !SETTING_KEYS.contains(&k.as_str()) {
            return Err(err(StatusCode::BAD_REQUEST, format!("unknown setting {k}")));
        }
        if k == "smtp_pass" && val == "********" {
            continue;
        }
        let bad = match k.as_str() {
            "tz" => !crate::clock::valid_tz(val),
            "retry_until" => crate::clock::parse_hm(val).is_none(),
            // 0 parallel backups would stop every backup
            "max_parallel" => !val.parse::<u32>().is_ok_and(|n| n >= 1),
            "verify_percent" | "min_free_gb" | "warn_free_gb" | "smtp_port" => val.parse::<u32>().is_err(),
            "default_excludes" => serde_json::from_str::<Vec<String>>(val).is_err(),
            "smtp_tls" => !["starttls", "tls", "none"].contains(&val.as_str()),
            _ => false,
        };
        if bad {
            return Err(err(StatusCode::BAD_REQUEST, format!("invalid value for {k}")));
        }
        db::set_setting(&c, k, val)?;
    }
    db::audit(&c, &u.name, "settings", &v.keys().cloned().collect::<Vec<_>>().join(","));
    Ok(StatusCode::NO_CONTENT)
}

async fn test_mail(State(app): St, u: User) -> R<Json<Value>> {
    u.admin()?;
    let a = app.clone();
    let r = tokio::task::spawn_blocking(move || sched::send_mail(&a, "[rbackup] test mail", "SMTP settings work."))
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    match r {
        Ok(true) => Ok(Json(json!({"ok": true}))),
        Ok(false) => Err(err(StatusCode::BAD_REQUEST, "SMTP host, from and to must be set")),
        Err(e) => Err(err(StatusCode::BAD_GATEWAY, format!("{e:#}"))),
    }
}

async fn users(State(app): St, u: User) -> R<Json<Vec<Value>>> {
    u.admin()?;
    Ok(Json(rows(&app.db(), "SELECT name, role FROM users ORDER BY name", [])?))
}

#[derive(Deserialize)]
struct NewUser {
    #[serde(default)]
    name: String,
    #[serde(default)]
    role: String,
    password: String,
}

async fn user_add(State(app): St, u: User, Json(n): Json<NewUser>) -> R<StatusCode> {
    u.admin()?;
    if !valid_name(&n.name) || n.password.len() < 10 || !["admin", "viewer"].contains(&n.role.as_str()) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "name (letters/digits), password >= 10 chars, role admin|viewer",
        ));
    }
    let c = app.db();
    c.execute(
        "INSERT INTO users(name, hash, role) VALUES (?1, ?2, ?3)",
        params![n.name, hash_password(&n.password)?, n.role],
    )
    .map_err(|e| err(StatusCode::CONFLICT, e.to_string()))?;
    db::audit(&c, &u.name, "user-add", &n.name);
    Ok(StatusCode::NO_CONTENT)
}

async fn user_put(State(app): St, u: User, headers: HeaderMap, Path(name): Path<String>, Json(n): Json<NewUser>) -> R<StatusCode> {
    if u.name != name {
        u.admin()?;
    }
    if n.password.len() < 10 {
        return Err(err(StatusCode::BAD_REQUEST, "password >= 10 chars"));
    }
    let hash = hash_password(&n.password)?;
    let c = app.db();
    c.execute("UPDATE users SET hash=?1 WHERE name=?2", params![hash, name])?;
    // A new password ends the user's other sessions (the caller's own stays logged in).
    let own = cookie(&headers, "rb_session")
        .map(|t| crate::repo::hash_hex(t.as_bytes()))
        .unwrap_or_default();
    c.execute("DELETE FROM sessions WHERE user=?1 AND token_hash != ?2", params![name, own])?;
    db::audit(&c, &u.name, "password", &name);
    Ok(StatusCode::NO_CONTENT)
}

async fn user_delete(State(app): St, u: User, Path(name): Path<String>) -> R<StatusCode> {
    u.admin()?;
    if u.name == name {
        return Err(err(StatusCode::BAD_REQUEST, "cannot delete yourself"));
    }
    let c = app.db();
    c.execute("DELETE FROM users WHERE name=?1", [&name])?;
    c.execute("DELETE FROM sessions WHERE user=?1", [&name])?;
    db::audit(&c, &u.name, "user-delete", &name);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct KeyReq {
    password: String,
}

/// Repository key export for disaster recovery; re-asks the password.
async fn key_export(State(app): St, u: User, Json(k): Json<KeyReq>) -> R<Json<Value>> {
    u.admin()?;
    let h: String = app
        .db()
        .query_row("SELECT hash FROM users WHERE name=?1", [&u.name], |r| r.get(0))?;
    if !verify_password(&k.password, &h) {
        return Err(err(StatusCode::FORBIDDEN, "wrong password"));
    }
    let path = std::env::var("RBACKUP_KEY")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| app.data.join("keys/repo.key"));
    let key = std::fs::read_to_string(path).map_err(anyhow::Error::from)?;
    db::audit(&app.db(), &u.name, "key-export", "");
    Ok(Json(json!({"key": key.trim()})))
}

async fn audit_list(State(app): St, u: User) -> R<Json<Vec<Value>>> {
    u.admin()?;
    Ok(Json(rows(
        &app.db(),
        "SELECT ts, user, action, detail FROM audit ORDER BY id DESC LIMIT 300",
        [],
    )?))
}

async fn alerts_list(State(app): St, _u: User) -> R<Json<Vec<Value>>> {
    Ok(Json(rows(
        &app.db(),
        "SELECT id, ts, key, subject, body, mailed, ack_by, ack_ts, ack_note FROM alerts ORDER BY id DESC LIMIT 300",
        [],
    )?))
}

async fn alert_get(State(app): St, _u: User, Path(id): Path<i64>) -> R<Json<Value>> {
    let mut v = rows(
        &app.db(),
        "SELECT id, ts, key, subject, body, mailed, ack_by, ack_ts, ack_note FROM alerts WHERE id=?1",
        [id],
    )?;
    v.pop().map(Json).ok_or_else(|| err(StatusCode::NOT_FOUND, "no such alert"))
}

#[derive(Deserialize)]
struct AckReq {
    #[serde(default)]
    note: String,
}

async fn alert_ack(State(app): St, u: User, Path(id): Path<i64>, Json(a): Json<AckReq>) -> R<StatusCode> {
    u.admin()?;
    let note: String = a.note.chars().take(500).collect();
    let c = app.db();
    let n = c.execute(
        "UPDATE alerts SET ack_by=?1, ack_ts=?2, ack_note=?3 WHERE id=?4 AND ack_ts IS NULL",
        params![u.name, db::now(), note, id],
    )?;
    if n == 0 {
        return Err(err(StatusCode::CONFLICT, "no such alert or already acknowledged"));
    }
    db::audit(&c, &u.name, "alert-ack", &id.to_string());
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct HistoryQ {
    path: String,
}

/// One file across all restore points of a host, newest first.
async fn file_history(State(app): St, _u: User, Path(host): Path<String>, Query(q): Query<HistoryQ>) -> R<Json<Vec<Value>>> {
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
struct EstimateReq {
    paths: Vec<String>,
}

/// Files, folders and bytes a restore of these paths would write.
async fn snap_estimate(State(app): St, _u: User, Path((host, id)): Path<(String, String)>, Json(r): Json<EstimateReq>) -> R<Json<Value>> {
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
    match ext.as_str() {
        "png" => return Some("image/png"),
        "jpg" | "jpeg" => return Some("image/jpeg"),
        "gif" => return Some("image/gif"),
        "webp" => return Some("image/webp"),
        "bmp" => return Some("image/bmp"),
        "ico" => return Some("image/x-icon"),
        "pdf" => return Some("application/pdf"),
        _ => {}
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
async fn snap_preview(State(app): St, u: User, Path((host, id)): Path<(String, String)>, Query(q): Query<PathQ>) -> R<Response> {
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
    let (ctype, data) = tokio::task::spawn_blocking(move || -> R<(&'static str, Vec<u8>)> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_assets_are_gzipped_when_accepted() {
        let h = |v: &str| {
            let mut m = HeaderMap::new();
            m.insert(header::ACCEPT_ENCODING, v.parse().unwrap());
            m
        };
        assert!(accepts_gzip(&h("gzip, deflate, br")));
        assert!(accepts_gzip(&h("br;q=1.0, gzip;q=0.5")));
        assert!(!accepts_gzip(&h("gzip;q=0, br")));
        assert!(!accepts_gzip(&h("gzip;Q=0.000")));
        assert!(!accepts_gzip(&h("*, gzip;q=0")));
        assert!(!accepts_gzip(&h("*")));
        assert!(!accepts_gzip(&HeaderMap::new()));
        let r = asset(&h("gzip"), "text/css", APP_CSS);
        assert_eq!(r.headers()[header::CONTENT_ENCODING], "gzip");
        let r = asset(&HeaderMap::new(), "text/css", APP_CSS);
        assert!(r.headers().get(header::CONTENT_ENCODING).is_none());
        let mut out = String::new();
        std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&gzip(APP_CSS.as_bytes())[..]), &mut out).unwrap();
        assert_eq!(out, APP_CSS);
    }

    #[test]
    fn parents() {
        assert_eq!(parent_of("/etc"), "/");
        assert_eq!(parent_of("/etc/ssh/sshd_config"), "/etc/ssh");
        assert_eq!(parent_of("/"), "");
    }

    #[test]
    fn every_ui_module_is_served() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/web/js");
        let mut on_disk: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".js"))
            .collect();
        on_disk.sort();
        let mut served: Vec<String> = JS.iter().map(|(n, _)| n.to_string()).collect();
        served.sort();
        assert_eq!(on_disk, served);
    }

    #[test]
    fn old_agents_get_no_jobs_they_misunderstand() {
        assert!(agent_supports("h", "0.4.0", "rotate", &json!({})).is_err());
        assert!(agent_supports("h", "", "rotate", &json!({})).is_err());
        assert!(agent_supports("h", "0.5.0", "rotate", &json!({})).is_ok());
        assert!(agent_supports("h", "0.4.0", "backup", &json!({})).is_ok());
        // an old agent ignores dry_run and would really restore
        assert!(agent_supports("h", "0.4.0", "restore", &json!({"dry_run": true})).is_err());
        assert!(agent_supports("h", "0.4.0", "restore", &json!({"dry_run": false})).is_ok());
    }

    #[test]
    fn containers_of_paths() {
        let cs = vec![crate::repo::Container {
            name: "db".into(),
            image: "postgres".into(),
            mounts: vec![
                ("/srv/pg".into(), "/var/lib/postgresql/data".into()),
                ("/srv/pg/conf".into(), "/etc/pg".into()),
            ],
        }];
        assert_eq!(
            container_of(&cs, "/srv/pg/base").unwrap(),
            ("db".into(), "/var/lib/postgresql/data/base".into())
        );
        assert_eq!(container_of(&cs, "/srv/pg/conf/x").unwrap().1, "/etc/pg/x");
        assert_eq!(container_of(&cs, "/srv/pg").unwrap().1, "/var/lib/postgresql/data");
        assert!(container_of(&cs, "/srv/pgx").is_none());
    }

    #[test]
    fn preview_types() {
        assert_eq!(preview_type("/a/photo.JPG", b"\xff\xd8"), Some("image/jpeg"));
        assert_eq!(preview_type("/a/doc.pdf", b"%PDF"), Some("application/pdf"));
        assert_eq!(
            preview_type("/etc/nginx.conf", b"server { listen 80; }"),
            Some("text/plain; charset=utf-8")
        );
        // markup is shown as text, never rendered
        assert_eq!(
            preview_type("/srv/x.svg", b"<svg onload=alert(1)>"),
            Some("text/plain; charset=utf-8")
        );
        assert_eq!(preview_type("/srv/x.html", b"<script>"), Some("text/plain; charset=utf-8"));
        assert_eq!(preview_type("/bin/ls", b"\x7fELF\x02\x01\x01\x00"), None);
        // UTF-8 cut in the middle of a character at the end of the sample is still text
        let mut s = "ä".repeat(10).into_bytes();
        s.pop();
        assert_eq!(preview_type("/notes.txt", &s), Some("text/plain; charset=utf-8"));
        assert_eq!(preview_type("/x.dat", &[0xff, 0xfe, 0x41, 0x41, 0x41, 0x41, 0x41, 0x41]), None);
    }

    #[test]
    fn passwords() {
        let h = hash_password("correct horse").unwrap();
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("wrong", &h));
    }
}
