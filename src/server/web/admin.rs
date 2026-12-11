use super::*;

#[derive(Deserialize)]
pub(super) struct JobsQ {
    #[serde(default)]
    host: String,
    #[serde(default)]
    limit: i64,
}

pub(super) async fn jobs(State(app): St, _u: User, Query(q): Query<JobsQ>) -> R<Json<Vec<Value>>> {
    let limit = if q.limit <= 0 { 100 } else { q.limit.min(1000) };
    let sql = "SELECT id, host, kind, status, created, started, finished, progress, bytes_new, bytes_read, error, user, params FROM jobs WHERE (?1='' OR host=?1) ORDER BY id DESC LIMIT ?2";
    Ok(Json(rows(&app.db(), sql, params![q.host, limit])?))
}

pub(super) async fn job_get(State(app): St, _u: User, Path(id): Path<i64>) -> R<Json<Value>> {
    let mut v = rows(&app.db(), "SELECT * FROM jobs WHERE id=?1", [id])?;
    v.pop().map(Json).ok_or_else(|| err(StatusCode::NOT_FOUND, "no such job"))
}

pub(super) async fn job_cancel(State(app): St, u: User, Path(id): Path<i64>) -> R<StatusCode> {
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

/// Continue a failed or cancelled restore: files it restored completely are skipped.
pub(super) async fn job_resume(State(app): St, u: User, Path(id): Path<i64>) -> R<Json<Value>> {
    u.admin()?;
    let c = app.db();
    let job: Option<(String, String, String, String)> = c
        .query_row("SELECT host, kind, status, params FROM jobs WHERE id=?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((host, kind, status, p)) = job else {
        return Err(err(StatusCode::NOT_FOUND, "no such job"));
    };
    if kind != "restore" || !matches!(status.as_str(), "failed" | "cancelled") {
        return Err(err(StatusCode::CONFLICT, "only failed or cancelled restores can be resumed"));
    }
    let Some(new) = super::super::resume_restore(&c, &host, id, &p, &u.name, i64::MAX)? else {
        return Err(err(
            StatusCode::CONFLICT,
            "this restore cannot be resumed (dry run, or the agent is older than 0.6.0)",
        ));
    };
    db::append_log(&c, id, &[format!("resumed as job {new} by {}", u.name)])?;
    db::audit(&c, &u.name, "restore-resume", &format!("{id} -> {new}"));
    Ok(Json(json!({"job": new})))
}

// ---------- health ----------

pub(super) async fn health(State(app): St, _u: User) -> R<Json<Value>> {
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
    let (free, total) = super::super::disk_space(app.repo.root());
    let packs = app.repo.pack_stats();
    Ok(Json(json!({
        "maintenance": maint, "test_restores": verify, "alerts": alerts, "stats": stats,
        "logical": {"all": logical_all, "latest": logical_latest},
        "forecast": sched::forecast_from_db(&c),
        "bad_chunks": bad_chunks,
        "packs": {"packs": packs.0, "chunks": packs.1},
        "disk": {"free": free, "total": total, "repo": db::setting(&c, "repo_size").parse::<u64>().unwrap_or(0)},
        "last_verify": serde_json::from_str::<Value>(&db::setting(&c, "last_verify")).unwrap_or(Value::Null),
        "chunk_ids": match app.repo.format() {
            crate::repo::Format::Plain => "plain",
            crate::repo::Format::Migrating => "migrating",
            crate::repo::Format::Keyed => "keyed",
        },
        "agents_before_0_6": c
            .prepare("SELECT name, coalesce(agent_version,'') FROM hosts WHERE agent_key_hash IS NOT NULL")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(|r| r.ok())
            .filter(|(_, v)| crate::proto::version(v) < (0, 6, 0))
            .map(|(n, _)| n)
            .collect::<Vec<_>>(),
    })))
}

pub(super) async fn health_migrate(State(app): St, u: User) -> R<Json<Value>> {
    u.admin()?;
    let job = super::super::migrate::start(&app, &u.name).map_err(|e| err(StatusCode::CONFLICT, format!("{e:#}")))?;
    Ok(Json(json!({"job": job})))
}

#[derive(Deserialize)]
pub(super) struct VerifyReq {
    #[serde(default)]
    full: bool,
}

pub(super) async fn health_verify(State(app): St, u: User, Json(v): Json<VerifyReq>) -> R<Json<Value>> {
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

pub(super) const SETTING_KEYS: &[&str] = &[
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

pub(super) async fn settings_get(State(app): St, u: User) -> R<Json<Value>> {
    let c = app.db();
    let mut m = serde_json::Map::new();
    let admin = u.admin().is_ok();
    for k in SETTING_KEYS {
        // the mail account is the admins' business
        let v = if !admin && k.starts_with("smtp_") && *k != "smtp_port" && *k != "smtp_tls" {
            String::new()
        } else {
            db::setting(&c, k)
        };
        m.insert(
            k.to_string(),
            json!(if *k == "smtp_pass" && !v.is_empty() {
                "********".to_string()
            } else {
                v
            }),
        );
    }
    // read-only: set on the server (RBACKUP_RETENTION_LOCK_DAYS)
    m.insert("retention_lock_days".into(), json!(sched::retention_lock_days()));
    Ok(Json(Value::Object(m)))
}

pub(super) async fn settings_put(State(app): St, u: User, Json(v): Json<HashMap<String, String>>) -> R<StatusCode> {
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
            // line breaks would inject SMTP commands or mail headers
            _ => k.starts_with("smtp_") && val.contains(['\r', '\n', '\0']),
        };
        if bad {
            return Err(err(StatusCode::BAD_REQUEST, format!("invalid value for {k}")));
        }
        db::set_setting(&c, k, val)?;
    }
    db::audit(&c, &u.name, "settings", &v.keys().cloned().collect::<Vec<_>>().join(","));
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn test_mail(State(app): St, u: User) -> R<Json<Value>> {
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

#[derive(Deserialize)]
pub(super) struct KeyReq {
    password: String,
}

/// Repository key export for disaster recovery; re-asks the password.
pub(super) async fn key_export(State(app): St, u: User, Json(k): Json<KeyReq>) -> R<Json<Value>> {
    u.admin()?;
    // same throttling as a login: a stolen session must not guess the password quickly
    let _gate = login_gate(&app, &u.name).await?;
    let (ok, row) = check_password(&app, &u.name, &k.password).await?;
    // and the password was not changed while it was being checked
    let current: Option<String> = app
        .db()
        .query_row("SELECT hash FROM users WHERE name=?1", [&u.name], |r| r.get(0))
        .optional()?;
    if !ok || current != row.map(|r| r.0) {
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        db::audit(&app.db(), &u.name, "key-export-failed", "");
        return Err(err(StatusCode::FORBIDDEN, "wrong password"));
    }
    let path = std::env::var("RBACKUP_KEY")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| app.data.join("keys/repo.key"));
    let key = std::fs::read_to_string(path).map_err(anyhow::Error::from)?;
    db::audit(&app.db(), &u.name, "key-export", "");
    Ok(Json(json!({"key": key.trim()})))
}

pub(super) async fn audit_list(State(app): St, u: User) -> R<Json<Vec<Value>>> {
    u.admin()?;
    Ok(Json(rows(
        &app.db(),
        "SELECT ts, user, action, detail FROM audit ORDER BY id DESC LIMIT 300",
        [],
    )?))
}

pub(super) async fn alerts_list(State(app): St, _u: User) -> R<Json<Vec<Value>>> {
    Ok(Json(rows(
        &app.db(),
        "SELECT id, ts, key, subject, body, mailed, ack_by, ack_ts, ack_note FROM alerts ORDER BY id DESC LIMIT 300",
        [],
    )?))
}

pub(super) async fn alert_get(State(app): St, _u: User, Path(id): Path<i64>) -> R<Json<Value>> {
    let mut v = rows(
        &app.db(),
        "SELECT id, ts, key, subject, body, mailed, ack_by, ack_ts, ack_note FROM alerts WHERE id=?1",
        [id],
    )?;
    v.pop().map(Json).ok_or_else(|| err(StatusCode::NOT_FOUND, "no such alert"))
}

#[derive(Deserialize)]
pub(super) struct AckReq {
    #[serde(default)]
    note: String,
}

pub(super) async fn alert_ack(State(app): St, u: User, Path(id): Path<i64>, Json(a): Json<AckReq>) -> R<StatusCode> {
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
