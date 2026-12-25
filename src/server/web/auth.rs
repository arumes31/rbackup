use super::*;

pub struct User {
    pub name: String,
    pub role: String,
}

impl User {
    pub(super) fn admin(&self) -> R<()> {
        if self.role == "admin" {
            Ok(())
        } else {
            Err(err(StatusCode::FORBIDDEN, "admin role required"))
        }
    }
}

pub(super) fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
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
    type Rejection = super::super::ApiError;
    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Self::Rejection> {
        // Cross-site requests cannot set custom headers without CORS: cheap CSRF guard.
        if parts.method != Method::GET && parts.headers.get("x-rbackup").is_none() {
            return Err(err(StatusCode::FORBIDDEN, "missing x-rbackup header"));
        }
        let tok = cookie(&parts.headers, "rb_session").ok_or_else(|| err(StatusCode::UNAUTHORIZED, "login required"))?;
        // Sessions live in SQLite (token hashed) so they survive server restarts.
        let c = app.db();
        let now = db::now();
        c.execute(
            "DELETE FROM sessions WHERE expires < ?1 OR created < ?2",
            params![now, now - SESSION_MAX_AGE],
        )?;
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
    Ok(Argon2::default()
        .hash_password(p.as_bytes())
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .to_string())
}

pub(super) fn verify_password(p: &str, h: &str) -> bool {
    Argon2::default().verify_password(p.as_bytes(), h).is_ok()
}

/// First start: create `admin` with a random password, written to <data>/initial-admin-password.
pub fn ensure_admin(c: &Connection, data: &std::path::Path) -> Result<()> {
    let f = data.join("initial-admin-password");
    // files written by older versions were readable by other host users
    if f.exists() {
        crate::plat::set_mode(&f, 0o600)?;
    }
    let n: i64 = c.query_row("SELECT count(*) FROM users", [], |r| r.get(0))?;
    if n > 0 {
        return Ok(());
    }
    let pw = std::env::var("RBACKUP_ADMIN_PASSWORD").unwrap_or_else(|_| hex::encode(rand::random::<[u8; 12]>()));
    {
        use std::io::Write;
        // owner-only from the start: the data directory may be readable by other host users
        let mut w = crate::plat::create_mode(std::fs::OpenOptions::new().write(true).create(true).truncate(true), 0o600).open(&f)?;
        w.write_all(format!("{pw}\n").as_bytes())?;
    }
    // after the file: if writing it failed, the next start creates the account again
    c.execute(
        "INSERT INTO users(name, hash, role) VALUES ('admin', ?1, 'admin')",
        [hash_password(&pw)?],
    )?;
    eprintln!("created user 'admin'; password written to {}", f.display());
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct Login {
    user: String,
    pass: String,
}

pub(super) async fn login(State(app): St, headers: HeaderMap, Json(l): Json<Login>) -> R<Response> {
    let _gate = login_gate(&app, &l.user).await?;
    let ok = check_password(&app, &l.user, &l.pass).await?;
    if !ok.0 {
        let user: String = l.user.chars().take(64).collect();
        db::audit(&app.db(), &user, "login-failed", "");
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        return Err(err(StatusCode::UNAUTHORIZED, "wrong user or password"));
    }
    drop(_gate);
    let (hash, role) = ok.1.unwrap_or_default();
    let tok = hex::encode(rand::random::<[u8; 32]>());
    // Only while the checked password is still current: a password change in between has
    // already ended the user's sessions and must not miss this one.
    let now = db::now();
    let n = app.db().execute(
        "INSERT INTO sessions(token_hash, user, expires, created) SELECT ?1, ?2, ?3, ?5 WHERE EXISTS (SELECT 1 FROM users WHERE name=?2 AND hash=?4)",
        params![crate::repo::hash_hex(tok.as_bytes()), l.user, now + SESSION_TTL, hash, now],
    )?;
    if n == 0 {
        return Err(err(StatusCode::UNAUTHORIZED, "the password was changed, log in again"));
    }
    db::audit(&app.db(), &l.user, "login", "");
    let secure = if https(&headers) { "; Secure" } else { "" };
    Ok((
        [(
            header::SET_COOKIE,
            format!("rb_session={tok}; Path=/; HttpOnly; SameSite=Strict; Max-Age={SESSION_TTL}{secure}"),
        )],
        Json(json!({"user": l.user, "role": role})),
    )
        .into_response())
}

/// Password checks for one name run one at a time (with the delay after a failure). Bounded
/// wait: a flood of bad logins must not queue real users for minutes. Names share slots:
/// guessing one account's password does not lock out the others.
pub(super) async fn login_gate<'a>(app: &'a App, user: &str) -> R<tokio::sync::MutexGuard<'a, ()>> {
    let slot = blake3::hash(user.to_lowercase().as_bytes()).as_bytes()[0] as usize % app.gates.login.len();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.gates.login[slot].lock())
        .await
        .map_err(|_| err(StatusCode::TOO_MANY_REQUESTS, "too many login attempts, try again shortly"))
}

/// Served over HTTPS (a TLS reverse proxy says so in X-Forwarded-Proto): cookies get `Secure`.
fn https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').next().is_some_and(|p| p.trim().eq_ignore_ascii_case("https")))
}

/// (password right, the user's (hash, role)). Argon2 checks run a few at a time (CPU); unknown
/// users cost a hash check too, so response times do not reveal which names exist.
pub(super) async fn check_password(app: &Arc<App>, user: &str, pass: &str) -> R<(bool, Option<(String, String)>)> {
    let Ok(Ok(cpu)) = tokio::time::timeout(std::time::Duration::from_secs(5), app.gates.argon.clone().acquire_owned()).await else {
        return Err(err(StatusCode::TOO_MANY_REQUESTS, "too many login attempts, try again shortly"));
    };
    let row: Option<(String, String)> = app
        .db()
        .query_row("SELECT hash, role FROM users WHERE name=?1", [user], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let (pass, hash) = (pass.to_string(), row.as_ref().map(|r| r.0.clone()));
    // the permit lives as long as the hash check, also when the client disconnects
    let ok = tokio::task::spawn_blocking(move || {
        let _cpu = cpu;
        match hash {
            Some(h) => verify_password(&pass, &h),
            None => {
                verify_password(&pass, &DUMMY_HASH);
                false
            }
        }
    })
    .await
    .map_err(anyhow::Error::from)?;
    Ok((ok, row))
}

/// Asks for the caller's password again: a stolen session alone must not be enough for `action`.
pub(super) async fn confirm_password(app: &Arc<App>, u: &User, pass: &str, action: &str) -> R<()> {
    // same throttling as a login: a stolen session must not guess the password quickly
    let _gate = login_gate(app, &u.name).await?;
    let (ok, row) = check_password(app, &u.name, pass).await?;
    // and the password was not changed while it was being checked
    let current: Option<String> = app
        .db()
        .query_row("SELECT hash FROM users WHERE name=?1", [&u.name], |r| r.get(0))
        .optional()?;
    if !ok || current != row.map(|r| r.0) {
        // before the delay: a client that hangs up must not skip the entry
        db::audit(&app.db(), &u.name, &format!("{action}-failed"), "");
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        return Err(err(StatusCode::FORBIDDEN, "wrong password"));
    }
    Ok(())
}

pub(super) async fn logout(State(app): St, headers: HeaderMap) -> R<impl IntoResponse> {
    // same CSRF guard as the API: another site must not log users out
    if headers.get("x-rbackup").is_none() {
        return Err(err(StatusCode::FORBIDDEN, "missing x-rbackup header"));
    }
    if let Some(t) = cookie(&headers, "rb_session") {
        let _ = app
            .db()
            .execute("DELETE FROM sessions WHERE token_hash=?1", [crate::repo::hash_hex(t.as_bytes())]);
    }
    Ok([(
        header::SET_COOKIE,
        "rb_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0".to_string(),
    )])
}

pub(super) async fn me(u: User) -> Json<Value> {
    Json(json!({"user": u.name, "role": u.role, "version": env!("CARGO_PKG_VERSION"), "agent_url": agent_url()}))
}

pub(super) async fn users(State(app): St, u: User) -> R<Json<Vec<Value>>> {
    u.admin()?;
    Ok(Json(rows(&app.db(), "SELECT name, role FROM users ORDER BY name", [])?))
}

#[derive(Deserialize)]
pub(super) struct NewUser {
    #[serde(default)]
    name: String,
    #[serde(default)]
    role: String,
    password: String,
    /// The caller's own password.
    #[serde(default)]
    current_password: String,
}

#[derive(Deserialize)]
pub(super) struct Confirm {
    current_password: String,
}

pub(super) async fn user_add(State(app): St, u: User, Json(n): Json<NewUser>) -> R<StatusCode> {
    u.admin()?;
    if !valid_name(&n.name) || n.password.len() < 10 || !["admin", "viewer"].contains(&n.role.as_str()) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "name (letters/digits), password >= 10 chars, role admin|viewer",
        ));
    }
    confirm_password(&app, &u, &n.current_password, "user-add").await?;
    let c = app.db();
    c.execute(
        "INSERT INTO users(name, hash, role) VALUES (?1, ?2, ?3)",
        params![n.name, hash_password(&n.password)?, n.role],
    )
    .map_err(|e| err(StatusCode::CONFLICT, e.to_string()))?;
    db::audit(&c, &u.name, "user-add", &n.name);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn user_put(
    State(app): St,
    u: User,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(n): Json<NewUser>,
) -> R<StatusCode> {
    if u.name != name {
        u.admin()?;
    }
    if n.password.len() < 10 {
        return Err(err(StatusCode::BAD_REQUEST, "password >= 10 chars"));
    }
    confirm_password(&app, &u, &n.current_password, "password").await?;
    let hash = hash_password(&n.password)?;
    let c = app.db();
    c.execute("UPDATE users SET hash=?1 WHERE name=?2", params![hash, name])?;
    // A new password ends the user's other sessions (the caller's own stays logged in).
    let own = cookie(&headers, "rb_session")
        .map(|t| crate::repo::hash_hex(t.as_bytes()))
        .unwrap_or_default();
    c.execute("DELETE FROM sessions WHERE user=?1 AND token_hash != ?2", params![name, own])?;
    db::audit(&c, &u.name, "password", &name);
    if name == "admin" {
        // the generated first password is no longer valid: do not leave it lying around
        let _ = std::fs::remove_file(app.data.join("initial-admin-password"));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn user_delete(State(app): St, u: User, Path(name): Path<String>, Json(k): Json<Confirm>) -> R<StatusCode> {
    u.admin()?;
    if u.name == name {
        return Err(err(StatusCode::BAD_REQUEST, "cannot delete yourself"));
    }
    confirm_password(&app, &u, &k.current_password, "user-delete").await?;
    let c = app.db();
    c.execute("DELETE FROM users WHERE name=?1", [&name])?;
    c.execute("DELETE FROM sessions WHERE user=?1", [&name])?;
    db::audit(&c, &u.name, "user-delete", &name);
    Ok(StatusCode::NO_CONTENT)
}
