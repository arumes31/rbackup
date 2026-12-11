use super::*;
use crate::server::copy::{self, SECRET_MASK, TargetConfig};

#[derive(Deserialize)]
pub(super) struct CopyReq {
    #[serde(default)]
    name: String,
    #[serde(default = "yes")]
    enabled: bool,
    config: TargetConfig,
}

fn yes() -> bool {
    true
}

pub(super) async fn copies_list(State(app): St, u: User) -> R<Json<Value>> {
    let admin = u.admin().is_ok();
    let c = app.db();
    let mut out = vec![];
    let mut q = c.prepare("SELECT name, config, enabled, last_job, last_status, last_ts FROM copy_targets ORDER BY name")?;
    let rows = q.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, bool>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<i64>>(5)?,
        ))
    })?;
    for row in rows {
        let (name, cfg, enabled, last_job, last_status, last_ts) = row?;
        let mut cfg: TargetConfig = serde_json::from_str(&cfg).unwrap_or_default();
        if !admin {
            cfg.s3.access_key = String::new();
        }
        out.push(json!({"name": name, "enabled": enabled, "config": cfg.masked(), "last_job": last_job, "last_status": last_status, "last_ts": last_ts}));
    }
    Ok(Json(json!(out)))
}

/// Keep the stored secret when the UI sends the mask back.
fn with_secret(app: &App, name: &str, mut cfg: TargetConfig) -> TargetConfig {
    if cfg.s3.secret_key == SECRET_MASK {
        cfg.s3.secret_key = copy::load_target(app, name).map(|c| c.s3.secret_key).unwrap_or_default();
    }
    cfg
}

pub(super) async fn copy_add(State(app): St, u: User, Json(r): Json<CopyReq>) -> R<StatusCode> {
    u.admin()?;
    if !valid_name(&r.name) {
        return Err(err(StatusCode::BAD_REQUEST, "name: letters, digits, - _ . (max 64)"));
    }
    r.config
        .validate(app.repo.root())
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    let c = app.db();
    let n = c.execute(
        "INSERT OR IGNORE INTO copy_targets(name, config, enabled) VALUES (?1, ?2, ?3)",
        params![r.name, serde_json::to_string(&r.config).map_err(anyhow::Error::from)?, r.enabled],
    )?;
    if n == 0 {
        return Err(err(StatusCode::CONFLICT, "a copy target with this name exists"));
    }
    db::audit(&c, &u.name, "copy-add", &r.name);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn copy_put(State(app): St, u: User, Path(name): Path<String>, Json(r): Json<CopyReq>) -> R<StatusCode> {
    u.admin()?;
    let cfg = with_secret(&app, &name, r.config);
    cfg.validate(app.repo.root())
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    let c = app.db();
    let n = c.execute(
        "UPDATE copy_targets SET config=?1, enabled=?2 WHERE name=?3",
        params![serde_json::to_string(&cfg).map_err(anyhow::Error::from)?, r.enabled, name],
    )?;
    if n == 0 {
        return Err(err(StatusCode::NOT_FOUND, "no such copy target"));
    }
    // another place: what was copied before says nothing about it
    c.execute("DELETE FROM copy_state WHERE target=?1", [&name])?;
    db::audit(&c, &u.name, "copy-edit", &name);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn copy_delete(State(app): St, u: User, Path(name): Path<String>) -> R<StatusCode> {
    u.admin()?;
    let c = app.db();
    c.execute("DELETE FROM copy_targets WHERE name=?1", [&name])?;
    c.execute("DELETE FROM copy_state WHERE target=?1", [&name])?;
    db::audit(&c, &u.name, "copy-delete", &format!("{name} (the copied data is left in place)"));
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn copy_run(State(app): St, u: User, Path(name): Path<String>) -> R<Json<Value>> {
    u.admin()?;
    let job = copy::start(&app, &name, &u.name).map_err(|e| err(StatusCode::CONFLICT, format!("{e:#}")))?;
    db::audit(&app.db(), &u.name, "copy-run", &name);
    Ok(Json(json!({"job": job})))
}

/// Write, read back and delete a small object, so a wrong key or path shows up at once.
pub(super) async fn copy_test(State(app): St, u: User, Json(r): Json<CopyReq>) -> R<Json<Value>> {
    u.admin()?;
    let cfg = with_secret(&app, &r.name, r.config);
    cfg.validate(app.repo.root())
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    let res = tokio::task::spawn_blocking(move || copy::test_target(&cfg))
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    res.map_err(|e| err(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    Ok(Json(json!({"ok": true})))
}
