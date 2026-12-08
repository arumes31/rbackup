use super::*;

/// URL agents use to reach the server: the UI may be opened through a reverse proxy
/// (with SSO in front) that agents cannot pass, so the enroll command must not use it.
pub(super) fn agent_url() -> Option<String> {
    std::env::var("RBACKUP_AGENT_URL").ok().filter(|s| !s.is_empty()).or_else(|| {
        let l = std::env::var("RBACKUP_LISTEN").ok()?;
        (!l.starts_with("0.0.0.0") && !l.starts_with("[::]")).then(|| format!("http://{l}"))
    })
}

// ---------- dashboard & hosts ----------

pub(super) fn host_status(c: &Connection, name: &str, paused: i64, last_seen: Option<i64>) -> R<Value> {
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

pub(super) async fn dashboard(State(app): St, _u: User) -> R<Json<Value>> {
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
    let (free, total) = super::super::disk_space(app.repo.root());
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

pub(super) async fn hosts(State(app): St, _u: User) -> R<Json<Vec<Value>>> {
    Ok(Json(rows(&app.db(), "SELECT name FROM hosts ORDER BY name", [])?))
}

#[derive(Deserialize)]
pub(super) struct NewHost {
    name: String,
}

pub(super) async fn host_add(State(app): St, u: User, Json(h): Json<NewHost>) -> R<Json<Value>> {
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

pub(super) async fn host_get(State(app): St, _u: User, Path(name): Path<String>) -> R<Json<Value>> {
    let c = app.db();
    let mut v = rows(
        &c,
        "SELECT name, schedule, tz, includes, excludes, stop_services, retention, full_day, paused, bwlimit_kbit, one_fs, fs_snapshot, per_db_dumps, gfs, bw_schedule, ignore, pitr, pitr_interval, last_seen, agent_version, agent_hostname, detect, health, enroll_token IS NOT NULL AS pending_enroll, agent_key_hash IS NOT NULL AS enrolled FROM hosts WHERE name=?1",
        [&name],
    )?;
    let mut h = v.pop().ok_or_else(|| err(StatusCode::NOT_FOUND, "no such host"))?;
    for k in [
        "includes",
        "excludes",
        "stop_services",
        "detect",
        "health",
        "gfs",
        "bw_schedule",
        "ignore",
        "pitr",
    ] {
        if let Some(s) = h[k].as_str() {
            h[k] = serde_json::from_str(s).unwrap_or(Value::Null);
        }
    }
    h["status"] = host_status(&c, &name, h["paused"].as_i64().unwrap_or(0), h["last_seen"].as_i64())?;
    h["default_excludes"] = serde_json::from_str(&db::setting(&c, "default_excludes")).unwrap_or(Value::Null);
    h["default_tz"] = json!(db::setting(&c, "tz"));
    h["default_ignore"] = json!(super::super::policy::DEFAULT_IGNORE);
    h["bwlimit_now"] = json!(super::super::host_bwlimit(&c, &name)?);
    Ok(Json(h))
}

#[derive(Deserialize)]
pub(super) struct HostCfg {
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
    /// GFS retention; all zero = off
    #[serde(default)]
    gfs: Option<super::super::policy::Gfs>,
    /// bandwidth windows ("<days> HH:MM-HH:MM <kbit>")
    #[serde(default)]
    bw_schedule: Option<Vec<String>>,
    /// file name patterns never backed up
    #[serde(default)]
    ignore: Option<Vec<String>>,
    /// database containers with point-in-time recovery
    #[serde(default)]
    pitr: Option<Vec<String>>,
    /// minutes between log uploads
    #[serde(default)]
    pitr_interval: Option<i64>,
}

pub(super) fn clean_paths(v: Vec<String>) -> R<Vec<String>> {
    // Windows agents: C:/Users is stored as /C:/Users, the form their restore points use
    let v: Vec<String> = v
        .into_iter()
        .map(|s| crate::plat::to_logical(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    if v.iter()
        .any(|p| !(p.starts_with('/') || p.starts_with('*') || p.strip_prefix("volume:").is_some_and(valid_volume)))
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "paths must be absolute, *suffix patterns or volume:<docker volume name> (volume:* = all volumes)",
        ));
    }
    Ok(v)
}

/// Docker volume names: [a-zA-Z0-9][a-zA-Z0-9_.-]*, or "*" for all volumes.
fn valid_volume(n: &str) -> bool {
    n == "*"
        || (n.len() <= 255
            && n.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && n.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)))
}

/// Ignore patterns: names with * and ? wildcards (or absolute path patterns), no empty lines.
fn clean_ignore(v: Vec<String>) -> R<Vec<String>> {
    let v: Vec<String> = v.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if v.iter()
        .any(|p| p.len() > 255 || p.contains('\0') || (p.contains('/') && !p.starts_with('/')))
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "ignore patterns are file names (e.g. *.tmp) or absolute paths (e.g. /home/*/.cache)",
        ));
    }
    Ok(v)
}

pub(super) async fn host_put(State(app): St, u: User, Path(name): Path<String>, Json(h): Json<HostCfg>) -> R<StatusCode> {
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
    if h.gfs.is_some_and(|g| !g.valid()) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "GFS: at most 3660 daily, 520 weekly, 1200 monthly, 100 yearly",
        ));
    }
    let bw_schedule = match h.bw_schedule {
        Some(v) => {
            let v: Vec<String> = v.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            for l in &v {
                super::super::policy::BwRule::parse(l).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
            }
            Some(json!(v).to_string())
        }
        None => None,
    };
    let ignore = h.ignore.map(clean_ignore).transpose()?.map(|v| json!(v).to_string());
    let gfs = h.gfs.map(|g| if g.enabled() { json!(g).to_string() } else { String::new() });
    let pitr = match h.pitr {
        Some(v) => {
            let v: Vec<String> = v.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            if v.iter().any(|n| n == "*" || !valid_volume(n)) {
                return Err(err(StatusCode::BAD_REQUEST, "point-in-time recovery: database container names"));
            }
            Some(json!(v).to_string())
        }
        None => None,
    };
    if h.pitr_interval.is_some_and(|m| !(5..=1440).contains(&m)) {
        return Err(err(StatusCode::BAD_REQUEST, "log upload interval: 5 to 1440 minutes"));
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
        "UPDATE hosts SET bwlimit_kbit=coalesce(?1, bwlimit_kbit), one_fs=coalesce(?2, one_fs), fs_snapshot=coalesce(?3, fs_snapshot), per_db_dumps=coalesce(?4, per_db_dumps),
         gfs=coalesce(?5, gfs), bw_schedule=coalesce(?6, bw_schedule), ignore=coalesce(?7, ignore),
         pitr=coalesce(?8, pitr), pitr_interval=coalesce(?9, pitr_interval) WHERE name=?10",
        params![h.bwlimit_kbit, h.one_fs, h.fs_snapshot, h.per_db_dumps, gfs, bw_schedule, ignore, pitr, h.pitr_interval, name],
    )?;
    db::audit(&c, &u.name, "host-edit", &name);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn host_delete(State(app): St, u: User, Path(name): Path<String>) -> R<StatusCode> {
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
pub(super) struct RunReq {
    #[serde(default)]
    full: bool,
}

/// Oldest agent that understands a job. Older agents ignore unknown fields (a dry-run restore
/// would really restore) and cannot parse unknown commands, so such jobs are refused up front.
/// `keyed`: the repository uses keyed chunk ids, which agents before 0.6.0 cannot compute.
pub(crate) fn min_agent_version(kind: &str, p: &Value, keyed: bool) -> Option<&'static str> {
    match kind {
        "pitr" | "pitrrestore" => Some("0.6.0"),
        "backup" | "restore" | "dbrestore" if keyed => Some("0.6.0"),
        "rotate" => Some("0.5.0"),
        // older agents ignore these: a dry run would restore, no_meta would set owners anyway,
        // and inherited ACLs would stay on files the backup recorded without ACLs
        "restore" if p["resume"].as_bool() == Some(true) => Some("0.6.0"),
        "restore"
            if p["dry_run"].as_bool() == Some(true) || p["no_meta"].as_bool() == Some(true) || p["strip_acls"].as_bool() == Some(true) =>
        {
            Some("0.5.0")
        }
        "dbrestore" if p["engine"] == "pgrestore" => Some("0.5.0"),
        _ => None,
    }
}

pub(super) fn agent_supports(host: &str, have: &str, kind: &str, p: &Value, keyed: bool) -> R<()> {
    if let Some(min) = min_agent_version(kind, p, keyed)
        && crate::proto::version(have) < crate::proto::version(min)
    {
        return Err(err(
            StatusCode::CONFLICT,
            format!("the agent on {host} is version {have}; this needs {min} or newer (update the agent first)"),
        ));
    }
    Ok(())
}

pub(super) fn queue(app: &App, u: &User, host: &str, kind: &str, p: Value) -> R<Json<Value>> {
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
    agent_supports(host, agent_version.as_deref().unwrap_or(""), kind, &p, app.repo.chunk_ids().keyed())?;
    // checked under the same lock prune holds while it removes a restore point's row
    if matches!(kind, "restore" | "dbrestore" | "pitrrestore") {
        let snap = p["snapshot"].as_str().or(p["base"][0].as_str()).unwrap_or("");
        let src = p["src_host"].as_str().unwrap_or(host);
        let exists: Option<i64> = c
            .query_row("SELECT 1 FROM snapshots WHERE host=?1 AND id=?2", params![src, snap], |r| r.get(0))
            .optional()?;
        if exists.is_none() {
            return Err(err(
                StatusCode::NOT_FOUND,
                "that restore point no longer exists (pruned meanwhile?)",
            ));
        }
    }
    let id = db::create_job(&c, host, kind, &p, &u.name, None, None)?;
    db::audit(&c, &u.name, kind, &format!("{host} job {id} {p}"));
    Ok(Json(json!({"job": id})))
}

pub(super) async fn host_run(State(app): St, u: User, Path(name): Path<String>, Json(r): Json<RunReq>) -> R<Json<Value>> {
    u.admin()?;
    queue(&app, &u, &name, "backup", json!({"full": r.full}))
}

pub(super) async fn host_detect(State(app): St, u: User, Path(name): Path<String>) -> R<Json<Value>> {
    u.admin()?;
    queue(&app, &u, &name, "detect", json!({}))
}

pub(super) async fn host_update(State(app): St, u: User, Path(name): Path<String>) -> R<Json<Value>> {
    u.admin()?;
    queue(&app, &u, &name, "update", json!({}))
}

pub(super) async fn host_rotate(State(app): St, u: User, Path(name): Path<String>) -> R<Json<Value>> {
    u.admin()?;
    queue(&app, &u, &name, "rotate", json!({}))
}

pub(super) async fn host_token(State(app): St, u: User, Path(name): Path<String>) -> R<Json<Value>> {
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

pub(super) async fn host_snapshots(State(app): St, _u: User, Path(name): Path<String>) -> R<Json<Vec<Value>>> {
    Ok(Json(rows(
        &app.db(),
        "SELECT * FROM snapshots WHERE host=?1 ORDER BY id DESC",
        [&name],
    )?))
}

// ---------- snapshots ----------
