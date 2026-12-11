//! Point-in-time recovery API: log coverage, upload now, restore to a time.

use super::*;

/// Per opted-in container: from (first restore point) until (last log upload).
pub(super) async fn pitr_ranges(State(app): St, _u: User, Path(name): Path<String>) -> R<Json<Value>> {
    Ok(Json(super::super::pitr::ranges(&app, &name)?))
}

/// Upload the spooled logs now instead of at the next interval.
pub(super) async fn pitr_upload(State(app): St, u: User, Path(name): Path<String>) -> R<Json<Value>> {
    u.admin()?;
    let pending: i64 = app.db().query_row(
        "SELECT count(*) FROM jobs WHERE host=?1 AND kind='pitr' AND status IN ('queued','running')",
        [&name],
        |r| r.get(0),
    )?;
    if pending > 0 {
        return Err(err(StatusCode::CONFLICT, "a log upload is already queued or running"));
    }
    queue(&app, &u, &name, "pitr", json!({}))
}

#[derive(Deserialize)]
pub(super) struct PitrRestoreReq {
    host: String,
    container: String,
    /// unix seconds
    time: i64,
    target_host: String,
    /// postgres: an empty or new directory on the target host; mysql: a running container
    target: String,
    #[serde(default)]
    confirm: String,
}

pub(super) async fn pitr_restore(State(app): St, u: User, Json(r): Json<PitrRestoreReq>) -> R<Json<Value>> {
    u.admin()?;
    if !valid_name(&r.host) || !valid_name(&r.container) {
        return Err(err(StatusCode::BAD_REQUEST, "bad host or container name"));
    }
    let a = app.clone();
    let (host, ctr) = (r.host.clone(), r.container.clone());
    let plan = tokio::task::spawn_blocking(move || super::super::pitr::plan(&a, &host, &ctr, r.time))
        .await
        .map_err(|e| anyhow::anyhow!(e))?
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    if plan.engine == "postgres" {
        if !r.target.starts_with('/') || !crate::repo::safe_path_any_sep(&r.target) || r.target == "/" {
            return Err(err(StatusCode::BAD_REQUEST, "target: an absolute directory path (new or empty)"));
        }
    } else {
        if !valid_name(&r.target) {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "target: the name of a running MySQL/MariaDB container",
            ));
        }
        let want = format!("{}/{}", r.target_host, r.target);
        if r.confirm != want {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("type \"{want}\" to confirm overwriting that database"),
            ));
        }
    }
    queue(
        &app,
        &u,
        &r.target_host,
        "pitrrestore",
        json!({"src_host": r.host, "container": r.container, "engine": plan.engine, "time": r.time,
               "base": [plan.base.0, plan.base.1], "logs": plan.logs, "target": r.target}),
    )
}
