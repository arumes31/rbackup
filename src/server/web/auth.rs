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

pub(super) fn verify_password(p: &str, h: &str) -> bool {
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

pub(super) async fn login(State(app): St, Json(l): Json<Login>) -> R<Response> {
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
    let (hash, role) = row.unwrap_or_default();
    let tok = hex::encode(rand::random::<[u8; 32]>());
    // Only while the checked password is still current: a password change in between has
    // already ended the user's sessions and must not miss this one.
    let n = app.db().execute(
        "INSERT INTO sessions(token_hash, user, expires) SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM users WHERE name=?2 AND hash=?4)",
        params![crate::repo::hash_hex(tok.as_bytes()), l.user, db::now() + SESSION_TTL, hash],
    )?;
    if n == 0 {
        return Err(err(StatusCode::UNAUTHORIZED, "the password was changed, log in again"));
    }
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

pub(super) async fn logout(State(app): St, headers: HeaderMap) -> impl IntoResponse {
    if let Some(t) = cookie(&headers, "rb_session") {
        let _ = app
            .db()
            .execute("DELETE FROM sessions WHERE token_hash=?1", [crate::repo::hash_hex(t.as_bytes())]);
    }
    [(header::SET_COOKIE, "rb_session=; Path=/; Max-Age=0".to_string())]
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
}

pub(super) async fn user_add(State(app): St, u: User, Json(n): Json<NewUser>) -> R<StatusCode> {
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

pub(super) async fn user_delete(State(app): St, u: User, Path(name): Path<String>) -> R<StatusCode> {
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
