//! Web UI: embedded static assets plus a JSON API behind session login.

use super::{App, R, St, db, err, sched, select_entries};
use crate::repo::{Entry, valid_name};
use anyhow::Result;
use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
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

mod admin;
mod auth;
mod copies;
mod hosts;
mod pitr;
mod snapshots;
use admin::*;
pub use auth::*;
use copies::*;
pub(crate) use hosts::min_agent_version;
use hosts::*;
use pitr::*;
use snapshots::*;

const INDEX: &str = include_str!("../../../web/index.html");
/// UI modules (plain ES modules, no build step), served at /js/<name>.
const JS: &[(&str, &str)] = &[
    ("core.js", include_str!("../../../web/js/core.js")),
    ("ui.js", include_str!("../../../web/js/ui.js")),
    ("session.js", include_str!("../../../web/js/session.js")),
    ("jobs.js", include_str!("../../../web/js/jobs.js")),
    ("restore.js", include_str!("../../../web/js/restore.js")),
    ("admin.js", include_str!("../../../web/js/admin.js")),
    ("main.js", include_str!("../../../web/js/main.js")),
    ("util.js", include_str!("../../../web/js/util.js")),
    ("charts.js", include_str!("../../../web/js/charts.js")),
    ("calendar.js", include_str!("../../../web/js/calendar.js")),
];
const APP_CSS: &str = include_str!("../../../web/app.css");
/// Idle timeout of a session (renewed by each request) and its absolute lifetime.
const SESSION_TTL: i64 = 12 * 3600;
const SESSION_MAX_AGE: i64 = 7 * 24 * 3600;
static DUMMY_HASH: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| hash_password("rbackup-no-such-user").unwrap_or_default());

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
        .route("/api/snapshots/{host}/{id}/export", post(snap_export))
        .route("/api/snapshots/{host}/{id}/diff", get(snap_diff))
        .route("/api/snapshots/{host}/{id}/protect", put(snap_protect))
        .route("/api/restore", post(restore))
        .route("/api/dbrestore", post(dbrestore))
        .route("/api/jobs", get(jobs))
        .route("/api/jobs/{id}", get(job_get))
        .route("/api/jobs/{id}/cancel", post(job_cancel))
        .route("/api/jobs/{id}/resume", post(job_resume))
        .route("/api/hosts/{name}/pitr", get(pitr_ranges))
        .route("/api/hosts/{name}/pitr/upload", post(pitr_upload))
        .route("/api/pitr-restore", post(pitr_restore))
        .route("/api/health", get(health))
        .route("/api/health/verify", post(health_verify))
        .route("/api/health/migrate", post(health_migrate))
        .route("/api/copies", get(copies_list).post(copy_add))
        .route("/api/copies/{name}", put(copy_put).delete(copy_delete))
        .route("/api/copies/{name}/run", post(copy_run))
        .route("/api/copy-test", post(copy_test))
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

/// Browser hardening on every response; a handler's own stricter policy (previews) is kept.
pub async fn security_headers(mut res: Response) -> Response {
    let h = res.headers_mut();
    for (k, v) in [
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        // inline styles: the UI sets style attributes; scripts only from this server
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
        ),
    ] {
        h.entry(k).or_insert(header::HeaderValue::from_static(v));
    }
    res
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
    fn archive_entries_hold_what_their_header_announces() {
        let d = tempfile::tempdir().unwrap();
        let repo = Arc::new(crate::repo::Repo::open(&d.path().join("repo"), rand::random()).unwrap());
        let data = vec![7u8; 2000];
        let h = repo.chunk_ids().of(&data);
        repo.put_chunk(&h, &zstd::encode_all(&data[..], 1).unwrap()).unwrap();
        let entry = |path: &str, size, sqlite| Entry {
            path: path.into(),
            kind: 'f',
            mode: 0o644,
            uid: 0,
            gid: 0,
            mtime: 0,
            ctime: 0,
            ino: 0,
            size,
            target: None,
            chunks: vec![h.clone()],
            hash: None,
            sqlite,
            xattrs: vec![],
            sparse: false,
            wal: None,
        };
        let archive = |entries| {
            let mut out = vec![];
            let r = write_archive(repo.clone(), entries, "/".into(), false, &mut out);
            (r.is_ok(), out)
        };
        let (ok, out) = archive(vec![entry("/a.db", 512, true), entry("/b", 2000, false)]);
        assert!(ok);
        let mut t = tar::Archive::new(zstd::Decoder::new(&out[..]).unwrap());
        let found: Vec<_> = t
            .entries()
            .unwrap()
            .map(|e| e.map(|e| (e.path().unwrap().display().to_string(), e.size())).unwrap())
            .collect();
        assert_eq!(found, [("a.db".to_string(), 2000), ("b".to_string(), 2000)]);
        // a manifest that lies about a size could hide entries in the archive
        for size in [512, 4096] {
            let (ok, out) = archive(vec![entry("/a", 2000, false), entry("/x", size, false)]);
            assert!(!ok && zstd::decode_all(&out[..]).is_err(), "{size}: must not look complete");
        }
    }

    #[test]
    fn a_failed_download_does_not_end_like_a_complete_one() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            for fails in [false, true] {
                let (rd, mut wr) = tokio::io::duplex(2);
                let done = tokio::spawn(async move {
                    wr.write_all(b"data").await?;
                    if fails { Err(anyhow::anyhow!("chunk missing")) } else { Ok(()) }
                });
                let mut got = vec![];
                let r = Download { rd, done }.read_to_end(&mut got).await;
                assert_eq!((r.is_err(), &got[..]), (fails, &b"data"[..]));
            }
        });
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
        assert!(agent_supports("h", "0.4.0", "rotate", &json!({}), false).is_err());
        assert!(agent_supports("h", "", "rotate", &json!({}), false).is_err());
        assert!(agent_supports("h", "0.5.0", "rotate", &json!({}), false).is_ok());
        assert!(agent_supports("h", "0.4.0", "backup", &json!({}), false).is_ok());
        // an old agent ignores dry_run and would really restore
        assert!(agent_supports("h", "0.4.0", "restore", &json!({"dry_run": true}), false).is_err());
        assert!(agent_supports("h", "0.4.0", "restore", &json!({"dry_run": false}), false).is_ok());
        // keyed chunk ids need 0.6.0 for every job that touches chunks
        assert!(agent_supports("h", "0.5.2", "backup", &json!({}), true).is_err());
        assert!(agent_supports("h", "0.5.2", "dbrestore", &json!({}), true).is_err());
        assert!(agent_supports("h", "0.6.0", "backup", &json!({}), true).is_ok());
        assert!(agent_supports("h", "0.5.2", "detect", &json!({}), true).is_ok());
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
        assert_eq!(preview_type("/a/photo.JPG", b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
        assert_eq!(preview_type("/a/doc.pdf", b"%PDF-1.7"), Some("application/pdf"));
        // a type is only claimed when the content agrees
        assert_eq!(preview_type("/a/fake.pdf", b"<html>"), Some("text/plain; charset=utf-8"));
        assert_eq!(preview_type("/a/fake.png", b"\x7fELF\0"), None);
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
