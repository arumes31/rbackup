//! Database detection and consistent capture (native dumps, Redis BGSAVE).

use crate::proto::DbInfo;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::HashMap;
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct Ctr {
    pub name: String,
    pub image: String,
    pub env: HashMap<String, String>,
    /// (host source, container destination)
    pub mounts: Vec<(String, String)>,
    /// container command (e.g. redis-server --requirepass ...)
    pub cmd: Vec<String>,
}

#[derive(Deserialize)]
struct Inspect {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Config")]
    config: InspectConfig,
    #[serde(rename = "Mounts", default)]
    mounts: Vec<InspectMount>,
}
#[derive(Deserialize)]
struct InspectConfig {
    #[serde(rename = "Image")]
    image: String,
    #[serde(rename = "Env", default)]
    env: Option<Vec<String>>,
    #[serde(rename = "Cmd", default)]
    cmd: Option<Vec<String>>,
}
#[derive(Deserialize)]
struct InspectMount {
    #[serde(rename = "Source", default)]
    source: String,
    #[serde(rename = "Destination", default)]
    destination: String,
}

pub fn run(args: &[&str]) -> Result<String> {
    let out = command(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("run {}", args[0]))?;
    if !out.status.success() {
        bail!("{} failed: {}", shown(args), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Variables that carry secrets in `docker -e NAME=value`.
const SECRET_ENV: [&str; 4] = ["PGPASSWORD", "MYSQL_PWD", "REDISCLI_AUTH", "RB_MONGO_CFG"];

fn secret(prev: &str, a: &str) -> Option<(&'static str, String)> {
    let (k, v) = a.split_once('=')?;
    let k = SECRET_ENV.into_iter().find(|s| *s == k)?;
    (prev == "-e").then(|| (k, v.to_string()))
}

/// A Command for `args`, a secret `-e NAME=value` passed as `-e NAME` with the value in the
/// environment (docker takes it from there): never on a command line `ps` shows.
pub fn command<S: AsRef<str>>(args: &[S]) -> Command {
    let mut c = Command::new(args[0].as_ref());
    for (i, a) in args.iter().enumerate().skip(1) {
        match secret(args[i - 1].as_ref(), a.as_ref()) {
            Some((k, v)) => c.env(k, v).arg(k),
            None => c.arg(a.as_ref()),
        };
    }
    c
}

/// `args` for messages, secret values replaced.
pub fn shown<S: AsRef<str>>(args: &[S]) -> String {
    let a: Vec<&str> = args.iter().map(|a| a.as_ref()).collect();
    (0..a.len())
        .map(|i| match i.checked_sub(1).and_then(|p| secret(a[p], a[i])) {
            Some((k, _)) => format!("{k}=***"),
            None => a[i].to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Mongo tools read a password from a --config file (not visible in `ps`): written in the
/// container from RB_MONGO_CFG, removed afterwards. $1 is the tool.
const MONGO_SH: &str = r#"p="$1"; shift; [ -n "$RB_MONGO_CFG" ] || exec "$p" "$@"; f=$(mktemp) && printf '%s\n' "$RB_MONGO_CFG" > "$f" && "$p" --config "$f" "$@"; s=$?; rm -f "$f"; exit $s"#;

/// A YAML double-quoted scalar that reads back exactly: quotes, backslashes and every control
/// character (line breaks, DEL, C1) escaped.
fn yaml_quoted(s: &str) -> String {
    let mut q = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => q.push_str("\\\""),
            '\\' => q.push_str("\\\\"),
            c if c.is_control() => q.push_str(&format!("\\u{:04x}", c as u32)),
            c => q.push(c),
        }
    }
    q.push('"');
    q
}

/// `docker exec` arguments for a Mongo tool, logging in as the root user when one is set.
fn mongo_tool(a: &mut Vec<String>, c: &Ctr, tool: &[&str]) {
    let login = env_first(c, &["MONGO_INITDB_ROOT_USERNAME"]).zip(env_first(c, &["MONGO_INITDB_ROOT_PASSWORD"]));
    if let Some((_, p)) = &login {
        a.extend(["-e".into(), format!("RB_MONGO_CFG=password: {}", yaml_quoted(p))]);
    }
    a.extend([c.name.clone(), "sh".into(), "-c".into(), MONGO_SH.into(), "sh".into()]);
    a.extend(tool.iter().map(|t| t.to_string()));
    if let Some((u, _)) = login {
        a.extend(["--username".into(), u, "--authenticationDatabase".into(), "admin".into()]);
    }
}

pub fn have(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

pub fn containers() -> Vec<Ctr> {
    // Docker Desktop (Windows, macOS) runs its containers in a VM the agent does not back up
    if !cfg!(target_os = "linux") || !have("docker") {
        return vec![];
    }
    let Ok(ids) = run(&["docker", "ps", "-q"]) else { return vec![] };
    let ids: Vec<&str> = ids.split_whitespace().collect();
    if ids.is_empty() {
        return vec![];
    }
    let mut args = vec!["docker", "inspect"];
    args.extend(ids);
    let Ok(js) = run(&args) else { return vec![] };
    let list: Vec<Inspect> = serde_json::from_str(&js).unwrap_or_default();
    list.into_iter()
        .map(|i| Ctr {
            name: i.name.trim_start_matches('/').to_string(),
            image: i.config.image.to_lowercase(),
            env: i
                .config
                .env
                .unwrap_or_default()
                .into_iter()
                .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
                .collect(),
            mounts: i.mounts.into_iter().map(|m| (m.source, m.destination)).collect(),
            cmd: i.config.cmd.unwrap_or_default(),
        })
        // our log streamers share the database's network: not a database of their own
        .filter(|c| !c.name.starts_with("rbackup-pitr-"))
        .collect()
}

fn engine_by_image(image: &str) -> Option<&'static str> {
    let img = image.rsplit('/').next().unwrap_or(image);
    let img = img.split([':', '@']).next().unwrap_or(img);
    if image.contains("postgres") || image.contains("postgis") || image.contains("timescale") || img.contains("patroni") {
        Some("postgres")
    } else if img.contains("mariadb") || img.contains("mysql") {
        Some("mysql")
    } else if img.starts_with("mongo") {
        Some("mongo")
    } else if img.starts_with("redis") || img.starts_with("valkey") || img.starts_with("keydb") {
        Some("redis")
    } else {
        None
    }
}

/// Which database server is actually running inside the container. Client tools alone
/// (app or backup containers that ship pg_dumpall) do not count. Err when the container
/// cannot be inspected (no shell): then the image name decides.
fn running_server(name: &str) -> Result<Option<&'static str>> {
    let out = run(&[
        "timeout",
        "10",
        "docker",
        "exec",
        name,
        "sh",
        "-c",
        "for p in /proc/[0-9]*/comm; do read c < $p 2>/dev/null && echo $c; done | sort -u",
    ])?;
    Ok(server_from_comms(&out))
}

fn server_from_comms(out: &str) -> Option<&'static str> {
    let comms: Vec<&str> = out.split_whitespace().collect();
    let has = |n: &[&str]| comms.iter().any(|c| n.contains(c));
    if has(&["postgres"]) {
        Some("postgres")
    } else if has(&["mysqld", "mariadbd"]) {
        Some("mysql")
    } else if has(&["mongod"]) {
        Some("mongo")
    } else if has(&["redis-server", "valkey-server"]) {
        Some("redis")
    } else {
        None
    }
}

/// Connection settings of a Patroni-managed Postgres (no local socket, TLS to its own CA).
#[derive(Debug, PartialEq)]
pub struct Patroni {
    pub host: String,
    pub port: String,
    pub user: String,
    pub password: String,
    pub sslmode: String,
    pub sslrootcert: String,
}

pub fn parse_patroni(json: &str) -> Option<Patroni> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let pg = &v["postgresql"];
    let addr = pg["connect_address"].as_str().or_else(|| pg["listen"].as_str())?;
    let (host, port) = addr.rsplit_once(':')?;
    let su = &pg["authentication"]["superuser"];
    Some(Patroni {
        host: host.split(',').next()?.trim().to_string(),
        port: port.to_string(),
        user: su["username"].as_str().unwrap_or("postgres").to_string(),
        password: su["password"].as_str().unwrap_or("").to_string(),
        sslmode: su["sslmode"].as_str().unwrap_or("").to_string(),
        sslrootcert: su["sslrootcert"].as_str().unwrap_or("").to_string(),
    })
}

/// Read the Patroni config named on the container's PID 1 command line, if any.
fn patroni(name: &str) -> Option<Patroni> {
    let cmd = run(&["timeout", "10", "docker", "exec", name, "cat", "/proc/1/cmdline"]).ok()?;
    if !cmd.contains("patroni") {
        return None;
    }
    let cfg = cmd.split('\0').rev().find(|a| a.ends_with(".json"))?;
    parse_patroni(&run(&["timeout", "10", "docker", "exec", name, "cat", cfg]).ok()?)
}

/// Extra docker-exec env and pg arguments for a container's Postgres.
pub(super) fn pg_conn(c: &Ctr, tcp: bool) -> (Vec<String>, Vec<String>) {
    if let Some(p) = patroni(&c.name) {
        let mut env = vec![format!("PGPASSWORD={}", p.password)];
        if !p.sslmode.is_empty() {
            env.push(format!("PGSSLMODE={}", p.sslmode));
        }
        if !p.sslrootcert.is_empty() {
            env.push(format!("PGSSLROOTCERT={}", p.sslrootcert));
        }
        return (env, vec!["-h".into(), p.host, "-p".into(), p.port, "-U".into(), p.user]);
    }
    let user = env_first(c, &["POSTGRES_USER", "PATRONI_SUPERUSER_USERNAME", "PGUSER", "POSTGRESQL_USERNAME"])
        .unwrap_or_else(|| "postgres".into());
    let mut env = vec![];
    if let Some(pw) = env_first(
        c,
        &[
            "POSTGRES_PASSWORD",
            "PATRONI_SUPERUSER_PASSWORD",
            "PGPASSWORD",
            "POSTGRESQL_PASSWORD",
        ],
    ) {
        env.push(format!("PGPASSWORD={pw}"));
    }
    let mut args = vec!["-U".into(), user];
    if tcp {
        args.extend(["-h".into(), "127.0.0.1".into()]);
    }
    (env, args)
}

/// Value of `--flag value` or `--flag=value` in a command line.
fn cmd_arg(cmd: &[String], flag: &str) -> Option<String> {
    cmd.iter().enumerate().find_map(|(i, a)| {
        if a == flag {
            cmd.get(i + 1).cloned()
        } else {
            a.strip_prefix(flag).and_then(|r| r.strip_prefix('=')).map(str::to_string)
        }
    })
}

pub(super) fn env_first(c: &Ctr, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| c.env.get(*k).filter(|v| !v.is_empty()).cloned())
}

/// Map a path inside the container to the host path through its mounts.
pub fn host_path(c: &Ctr, inner: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for (src, dst) in &c.mounts {
        if src.is_empty() || dst.is_empty() {
            continue;
        }
        let d = dst.trim_end_matches('/');
        let cand = if inner == d || inner.starts_with(&format!("{d}/")) {
            Some(format!("{}{}", src.trim_end_matches('/'), &inner[d.len()..]))
        } else if d.starts_with(&format!("{inner}/")) {
            // The volume sits below the data dir (e.g. postgres:18 mounts /var/lib/postgresql).
            Some(src.trim_end_matches('/').to_string())
        } else {
            None
        };
        if let Some(p) = cand
            && best.as_ref().is_none_or(|(l, _)| d.len() > *l)
        {
            best = Some((d.len(), p));
        }
    }
    best.map(|(_, p)| p)
}

fn data_dir(c: &Ctr, engine: &str) -> String {
    let inner = match engine {
        "postgres" => env_first(c, &["PGDATA"]).unwrap_or_else(|| "/var/lib/postgresql/data".into()),
        "mysql" if c.image.contains("linuxserver") => "/config/databases".into(),
        "mysql" => "/var/lib/mysql".into(),
        "mongo" => "/data/db".into(),
        _ => return String::new(),
    };
    host_path(c, &inner).unwrap_or_default()
}

pub fn detect(ctrs: &[Ctr]) -> Vec<DbInfo> {
    let mut v = vec![];
    // Only containers whose name starts with this prefix count as databases (several projects
    // sharing one Docker host, e.g. the integration test). Stop-services still see them all.
    let only = std::env::var("RBACKUP_CONTAINER_PREFIX").unwrap_or_default();
    for c in ctrs.iter().filter(|c| c.name.starts_with(&only)) {
        let engine = match running_server(&c.name) {
            Ok(found) => found,
            Err(_) => engine_by_image(&c.image),
        };
        let Some(engine) = engine else {
            continue;
        };
        v.push(DbInfo {
            engine: engine.into(),
            container: c.name.clone(),
            method: if engine == "redis" { "bgsave" } else { "dump" }.into(),
            data_dir: data_dir(c, engine),
        });
    }
    let active = |u: &str| {
        Command::new("systemctl")
            .args(["is-active", "--quiet", u])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    if have("systemctl") {
        if have("pg_dumpall") && active("postgresql") {
            v.push(DbInfo {
                engine: "postgres".into(),
                container: String::new(),
                method: "dump".into(),
                data_dir: "/var/lib/postgresql".into(),
            });
        }
        if (have("mysqldump") || have("mariadb-dump")) && (active("mysql") || active("mariadb")) {
            v.push(DbInfo {
                engine: "mysql".into(),
                container: String::new(),
                method: "dump".into(),
                data_dir: "/var/lib/mysql".into(),
            });
        }
    }
    v
}

const MYSQL_SH: &str = r#"exec "$(command -v mariadb-dump || command -v mysqldump)" "$@""#;
/// Loads SQL from stdin. --binary-mode: the client runs `\! command` and `system command` lines
/// in a shell otherwise, and a dump comes from another machine. Some mariadb-dump versions (e.g.
/// 10.11.8) start with a client command that their own client rejects in that mode: dropped.
const MYSQL_CLI_SH: &str = r#"C="$(command -v mariadb || command -v mysql)"; { IFS= read -r l; case "$l" in '/*!999999\-'*|'/*M!999999\-'*) ;; *) printf '%s\n' "$l" ;; esac; cat; } | "$C" --binary-mode "$@""#;
/// Dump that records the binlog position (a comment), where point-in-time replay starts.
const MYSQL_PITR_SH: &str = r#"D="$(command -v mariadb-dump || command -v mysqldump)"; case "$D" in *mariadb*) P=--master-data=2 ;; *) P=--source-data=2 ;; esac; exec "$D" "$P" "$@""#;

/// Login for MySQL/MariaDB client tools in a container: root if its password is known, else
/// the application user.
pub(super) fn mysql_login(c: &Ctr) -> (String, Option<String>) {
    match env_first(c, &["MYSQL_ROOT_PASSWORD", "MARIADB_ROOT_PASSWORD"]) {
        Some(pw) => ("root".into(), Some(pw)),
        None => (
            env_first(c, &["MYSQL_USER", "MARIADB_USER"]).unwrap_or_else(|| "root".into()),
            env_first(c, &["MYSQL_PASSWORD", "MARIADB_PASSWORD"]),
        ),
    }
}

/// Physical base backup of a Postgres container as one tar on stdout (WAL comes from the log
/// streamer: point-in-time recovery).
pub fn pg_basebackup_cmd(db: &DbInfo, ctrs: &[Ctr]) -> Result<Vec<String>> {
    let (mut a, conn) = pg_tool(db, ctrs, false, "pg_basebackup", false)?;
    a.extend(conn);
    a.extend(["-D", "-", "-Ft", "-X", "none", "-c", "fast"].map(String::from));
    Ok(a)
}

/// Argument vector that writes a full logical dump of the database to stdout.
/// `tcp` retries Postgres over 127.0.0.1 when the socket is not usable.
pub fn dump_cmd(db: &DbInfo, ctrs: &[Ctr], tcp: bool, pitr: bool) -> Result<Vec<String>> {
    let mysql_sh = if pitr { MYSQL_PITR_SH } else { MYSQL_SH };
    let s = |x: &str| x.to_string();
    if db.container.is_empty() {
        return Ok(match db.engine.as_str() {
            "postgres" => ["runuser", "-u", "postgres", "--", "pg_dumpall", "--clean", "--if-exists"]
                .map(s)
                .to_vec(),
            "mysql" => [
                "sh",
                "-c",
                mysql_sh,
                "sh",
                "--all-databases",
                "--single-transaction",
                "--routines",
                "--events",
                "--triggers",
                "--hex-blob",
            ]
            .map(s)
            .to_vec(),
            e => bail!("no native dump for {e}"),
        });
    }
    let c = ctrs.iter().find(|c| c.name == db.container).context("container vanished")?;
    let mut a = vec![s("docker"), s("exec")];
    match db.engine.as_str() {
        "postgres" => {
            let (env, conn) = pg_conn(c, tcp);
            for e in env {
                a.extend([s("-e"), e]);
            }
            a.extend([c.name.clone(), s("pg_dumpall")]);
            a.extend(conn);
            a.extend([s("--clean"), s("--if-exists")]);
        }
        "mysql" => {
            let root_pw = env_first(c, &["MYSQL_ROOT_PASSWORD", "MARIADB_ROOT_PASSWORD"]);
            let (user, pw, scope) = match root_pw {
                Some(pw) => (s("root"), Some(pw), vec![s("--all-databases")]),
                None => match (
                    env_first(c, &["MYSQL_USER", "MARIADB_USER"]),
                    env_first(c, &["MYSQL_DATABASE", "MARIADB_DATABASE"]),
                ) {
                    (Some(u), Some(d)) => (u, env_first(c, &["MYSQL_PASSWORD", "MARIADB_PASSWORD"]), vec![s("--databases"), d]),
                    _ => (s("root"), None, vec![s("--all-databases")]),
                },
            };
            if let Some(pw) = pw {
                a.extend([s("-e"), format!("MYSQL_PWD={pw}")]);
            }
            // Aria/MyISAM tables are not covered by --single-transaction.
            let consistency = if c.image.contains("aria") {
                "--lock-all-tables"
            } else {
                "--single-transaction"
            };
            a.extend([c.name.clone(), s("sh"), s("-c"), s(mysql_sh), s("sh"), format!("-u{user}")]);
            a.extend(scope);
            a.extend([s(consistency), s("--routines"), s("--events"), s("--triggers"), s("--hex-blob")]);
        }
        "mongo" => mongo_tool(&mut a, c, &["mongodump", "--archive"]),
        e => bail!("no dump for {e}"),
    }
    Ok(a)
}

/// Database and table names that may be used as path components and arguments.
pub fn valid_db_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63 * 2 + 1
        // each part becomes its own argument (`schema.table` -> -n schema -t table)
        && s.split('.').all(|p| !p.is_empty() && !p.starts_with('-'))
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

/// Prefix for running a Postgres client tool (psql, pg_dump, pg_restore) against `db`:
/// returns (argv up to the tool name, connection arguments).
fn pg_tool(db: &DbInfo, ctrs: &[Ctr], tcp: bool, tool: &str, stdin: bool) -> Result<(Vec<String>, Vec<String>)> {
    let s = |x: &str| x.to_string();
    if db.container.is_empty() {
        return Ok((["runuser", "-u", "postgres", "--", tool].map(s).to_vec(), vec![]));
    }
    let c = ctrs.iter().find(|c| c.name == db.container).context("container is not running")?;
    let mut a = vec![s("docker"), s("exec")];
    if stdin {
        a.push(s("-i"));
    }
    let (env, conn) = pg_conn(c, tcp);
    for e in env {
        a.extend([s("-e"), e]);
    }
    a.extend([c.name.clone(), s(tool)]);
    Ok((a, conn))
}

/// Lists the databases worth dumping one by one.
pub fn pg_list_cmd(db: &DbInfo, ctrs: &[Ctr], tcp: bool) -> Result<Vec<String>> {
    let (mut a, conn) = pg_tool(db, ctrs, tcp, "psql", false)?;
    a.extend(conn);
    a.extend(
        [
            "-d",
            "postgres",
            "-At",
            "-c",
            "SELECT datname FROM pg_database WHERE datallowconn AND NOT datistemplate ORDER BY 1",
        ]
        .map(String::from),
    );
    Ok(a)
}

/// One database in pg_dump custom format, uncompressed: the chunk store compresses and
/// deduplicates it (built-in compression would defeat deduplication).
pub fn pg_dump_db_cmd(db: &DbInfo, ctrs: &[Ctr], tcp: bool, name: &str) -> Result<Vec<String>> {
    if !valid_db_name(name) {
        bail!("unsupported database name {name:?}");
    }
    let (mut a, conn) = pg_tool(db, ctrs, tcp, "pg_dump", false)?;
    a.extend(conn);
    a.extend(["-Fc", "-Z0", "-d", name].map(String::from));
    Ok(a)
}

/// Argument vector that loads a dump from stdin.
pub fn load_cmd(engine: &str, container: &str, ctrs: &[Ctr], database: &str, table: &str) -> Result<Vec<String>> {
    let s = |x: &str| x.to_string();
    if engine == "pgrestore" {
        // One database (or one table of it) from a pg_dump -Fc file; replaces what it restores.
        if !valid_db_name(database) || !(table.is_empty() || valid_db_name(table)) {
            bail!("invalid database or table name");
        }
        let info = DbInfo {
            engine: "postgres".into(),
            container: container.into(),
            method: "dump".into(),
            data_dir: String::new(),
        };
        let (mut a, conn) = pg_tool(&info, ctrs, false, "pg_restore", true)?;
        a.extend(conn);
        a.extend(["-d", database, "--clean", "--if-exists", "--exit-on-error"].map(s));
        // pg_restore -t takes a bare table name; a schema goes to -n.
        match table.split_once('.') {
            Some((schema, t)) => a.extend([s("-n"), s(schema), s("-t"), s(t)]),
            None if !table.is_empty() => a.extend([s("-t"), s(table)]),
            None => {}
        }
        return Ok(a);
    }
    if container.is_empty() {
        return Ok(match engine {
            "postgres" => ["runuser", "-u", "postgres", "--", "psql", "-d", "postgres", "-q"].map(s).to_vec(),
            "mysql" => ["sh", "-c", MYSQL_CLI_SH, "sh"].map(s).to_vec(),
            e => bail!("cannot load {e} natively"),
        });
    }
    let c = ctrs
        .iter()
        .find(|c| c.name == container)
        .context("target container is not running")?;
    let mut a = vec![s("docker"), s("exec"), s("-i")];
    match engine {
        "postgres" => {
            let (env, conn) = pg_conn(c, false);
            for e in env {
                a.extend([s("-e"), e]);
            }
            a.extend([c.name.clone(), s("psql")]);
            a.extend(conn);
            a.extend([s("-d"), s("postgres"), s("-q")]);
        }
        "mysql" => {
            let (user, pw) = mysql_login(c);
            if let Some(pw) = pw {
                a.extend([s("-e"), format!("MYSQL_PWD={pw}")]);
            }
            a.extend([c.name.clone(), s("sh"), s("-c"), s(MYSQL_CLI_SH), s("sh"), format!("-u{user}")]);
        }
        "mongo" => mongo_tool(&mut a, c, &["mongorestore", "--archive", "--drop"]),
        e => bail!("cannot load {e}"),
    }
    Ok(a)
}

/// Ask Redis to write a fresh RDB file and wait until it is done; the file is then
/// picked up by the normal file walk.
pub fn redis_bgsave(db: &DbInfo, ctrs: &[Ctr]) -> Result<()> {
    let c = ctrs.iter().find(|c| c.name == db.container).context("container vanished")?;
    let mut base = vec!["timeout".to_string(), "30".into(), "docker".into(), "exec".into()];
    if let Some(pw) = env_first(c, &["REDIS_PASSWORD", "VALKEY_PASSWORD"]).or_else(|| cmd_arg(&c.cmd, "--requirepass")) {
        base.extend(["-e".into(), format!("REDISCLI_AUTH={pw}")]);
    }
    base.extend([c.name.clone(), "sh".into(), "-c".into()]);
    let cli = r#"exec "$(command -v redis-cli || command -v valkey-cli)" "$@""#;
    let call = |cmd: &str| -> Result<String> {
        let mut a: Vec<&str> = base.iter().map(|s| s.as_str()).collect();
        a.extend([cli, "sh", cmd]);
        run(&a)
    };
    let before = call("LASTSAVE")?;
    let r = call("BGSAVE")?;
    if r.contains("ERR") && !r.contains("in progress") {
        bail!("BGSAVE: {}", r.trim());
    }
    for _ in 0..120 {
        std::thread::sleep(std::time::Duration::from_secs(1));
        if call("LASTSAVE")? != before {
            return Ok(());
        }
    }
    bail!("BGSAVE did not finish within 120s")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctr(image: &str, env: &[(&str, &str)], mounts: &[(&str, &str)]) -> Ctr {
        Ctr {
            name: "c1".into(),
            image: image.into(),
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            mounts: mounts.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
            cmd: vec![],
        }
    }

    #[test]
    fn engines() {
        assert_eq!(engine_by_image("postgres:16-alpine"), Some("postgres"));
        assert_eq!(engine_by_image("ghcr.io/immich-app/postgres:14-vectorchord"), Some("postgres"));
        assert_eq!(engine_by_image("jc21/mariadb-aria:latest"), Some("mysql"));
        assert_eq!(engine_by_image("lscr.io/linuxserver/mariadb:11"), Some("mysql"));
        assert_eq!(engine_by_image("redis:alpine"), Some("redis"));
        assert_eq!(engine_by_image("valkey/valkey:9"), Some("redis"));
        assert_eq!(engine_by_image("bitping/bitpingd:latest"), None);
        assert_eq!(engine_by_image("nginx:latest"), None);
    }

    #[test]
    fn cmd_args() {
        let c: Vec<String> = ["redis-server", "--requirepass", "s3cret"].iter().map(|s| s.to_string()).collect();
        assert_eq!(cmd_arg(&c, "--requirepass").as_deref(), Some("s3cret"));
        let c: Vec<String> = vec!["--requirepass=x".into()];
        assert_eq!(cmd_arg(&c, "--requirepass").as_deref(), Some("x"));
        assert_eq!(cmd_arg(&[], "--requirepass"), None);
    }

    #[test]
    fn servers_by_process() {
        assert_eq!(
            server_from_comms(
                "node
postgres
sh"
            ),
            Some("postgres")
        );
        assert_eq!(server_from_comms("mariadbd"), Some("mysql"));
        assert_eq!(server_from_comms("redis-server"), Some("redis"));
        // app/backup containers with client tools only
        assert_eq!(
            server_from_comms(
                "node
sh
crond"
            ),
            None
        );
        assert_eq!(server_from_comms(""), None);
    }

    #[test]
    fn patroni_config() {
        let j = r#"{"postgresql":{"listen":"0.0.0.0:5432","connect_address":"100.1.2.3:5433",
            "authentication":{"superuser":{"username":"postgres","password":"pw","sslmode":"verify-full","sslrootcert":"/ca.crt"}}}}"#;
        let p = parse_patroni(j).unwrap();
        assert_eq!(
            (p.host.as_str(), p.port.as_str(), p.user.as_str(), p.password.as_str()),
            ("100.1.2.3", "5433", "postgres", "pw")
        );
        assert_eq!(p.sslmode, "verify-full");
        assert!(parse_patroni("{}").is_none());
    }

    #[test]
    fn data_dirs() {
        let pg = ctr("postgres:16", &[], &[("/srv/pg", "/var/lib/postgresql/data")]);
        assert_eq!(data_dir(&pg, "postgres"), "/srv/pg");
        let pg18 = ctr(
            "postgres:18",
            &[("PGDATA", "/var/lib/postgresql/18/docker")],
            &[("/v/pg", "/var/lib/postgresql")],
        );
        assert_eq!(data_dir(&pg18, "postgres"), "/v/pg/18/docker");
        let deep = ctr(
            "postgres:16",
            &[("PGDATA", "/var/lib/postgresql")],
            &[("/v/x", "/var/lib/postgresql/data")],
        );
        assert_eq!(data_dir(&deep, "postgres"), "/v/x");
        let ls = ctr("lscr.io/linuxserver/mariadb:11", &[], &[("/opt/mdb", "/config")]);
        assert_eq!(data_dir(&ls, "mysql"), "/opt/mdb/databases");
        let none = ctr("postgres:16", &[], &[]);
        assert_eq!(data_dir(&none, "postgres"), "");
    }

    #[test]
    fn a_loaded_dump_runs_no_shell_commands() {
        let l = load_cmd("mysql", "", &[], "", "").unwrap();
        assert!(l.iter().any(|a| a.contains(" --binary-mode ")), "{l:?}");
    }

    #[test]
    #[cfg(unix)]
    fn the_sandbox_line_of_a_dump_is_dropped() {
        use std::io::Write;
        let d = tempfile::tempdir().unwrap();
        let client = d.path().join("mariadb");
        std::fs::write(&client, "#!/bin/sh\ncat\n").unwrap();
        crate::plat::set_mode(&client, 0o755).unwrap();
        let path = format!("{}:{}", d.path().display(), std::env::var("PATH").unwrap());
        for (dump, loaded) in [
            ("/*!999999\\- enable the sandbox mode */ \n-- x\nSELECT 1;\n", "-- x\nSELECT 1;\n"),
            ("/*M!999999\\- enable the sandbox mode */ \nSELECT 1;\n", "SELECT 1;\n"),
            ("-- MySQL dump\n  a\\b\n", "-- MySQL dump\n  a\\b\n"),
        ] {
            let mut c = std::process::Command::new("sh")
                .args(["-c", MYSQL_CLI_SH, "sh"])
                .env("PATH", &path)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            c.stdin.take().unwrap().write_all(dump.as_bytes()).unwrap();
            assert_eq!(String::from_utf8(c.wait_with_output().unwrap().stdout).unwrap(), loaded);
        }
    }

    #[test]
    fn per_database_args() {
        assert!(valid_db_name("immich") && valid_db_name("public.assets") && valid_db_name("app_2"));
        assert!(!valid_db_name("-c") && !valid_db_name("a b") && !valid_db_name("") && !valid_db_name("x;y"));
        assert!(!valid_db_name("public.-t") && !valid_db_name(".a") && !valid_db_name("a."));
        let p = Ctr {
            name: "pg".into(),
            ..ctr("postgres:16", &[("POSTGRES_USER", "app"), ("POSTGRES_PASSWORD", "pw")], &[])
        };
        let db = DbInfo {
            engine: "postgres".into(),
            container: "pg".into(),
            method: "dump".into(),
            data_dir: String::new(),
        };
        let a = pg_dump_db_cmd(&db, std::slice::from_ref(&p), false, "app").unwrap();
        assert_eq!(&a[a.len() - 4..], ["-Fc", "-Z0", "-d", "app"]);
        assert!(pg_dump_db_cmd(&db, std::slice::from_ref(&p), false, "--help").is_err());
        let l = load_cmd("pgrestore", "pg", std::slice::from_ref(&p), "app", "public.t").unwrap();
        assert_eq!(&l[..3], ["docker", "exec", "-i"]);
        assert!(l.contains(&"PGPASSWORD=pw".to_string()));
        assert_eq!(
            &l[l.len() - 9..],
            ["-d", "app", "--clean", "--if-exists", "--exit-on-error", "-n", "public", "-t", "t"]
        );
        assert!(load_cmd("pgrestore", "pg", &[p], "app", "x;drop").is_err());
    }

    #[test]
    fn dump_args() {
        let c = Ctr {
            name: "npm-db-1".into(),
            ..ctr("jc21/mariadb-aria:latest", &[("MYSQL_ROOT_PASSWORD", "pw")], &[])
        };
        let db = DbInfo {
            engine: "mysql".into(),
            container: "npm-db-1".into(),
            method: "dump".into(),
            data_dir: String::new(),
        };
        let a = dump_cmd(&db, &[c], false, false).unwrap();
        assert!(a.contains(&"MYSQL_PWD=pw".to_string()));
        assert!(a.contains(&"--lock-all-tables".to_string()));
        assert!(a.contains(&"--all-databases".to_string()));
        let p = Ctr {
            name: "pg".into(),
            ..ctr("postgres:16", &[("POSTGRES_USER", "app")], &[])
        };
        let db = DbInfo {
            engine: "postgres".into(),
            container: "pg".into(),
            method: "dump".into(),
            data_dir: String::new(),
        };
        let a = dump_cmd(&db, &[p], true, false).unwrap();
        assert_eq!(
            &a[2..],
            ["pg", "pg_dumpall", "-U", "app", "-h", "127.0.0.1", "--clean", "--if-exists"]
        );
    }

    #[test]
    fn secrets_stay_off_command_lines_and_messages() {
        let a = [
            "docker",
            "exec",
            "-e",
            "MYSQL_PWD=s3cret",
            "-e",
            "TZ=UTC",
            "db",
            "x",
            "PGPASSWORD=literal",
        ];
        let c = command(&a);
        let args: Vec<String> = c.get_args().map(|x| x.to_string_lossy().into_owned()).collect();
        assert_eq!(args, ["exec", "-e", "MYSQL_PWD", "-e", "TZ=UTC", "db", "x", "PGPASSWORD=literal"]);
        assert!(c.get_envs().any(|(k, v)| k == "MYSQL_PWD" && v.is_some_and(|v| v == "s3cret")));
        let m = shown(&a);
        assert!(!m.contains("s3cret") && m.contains("MYSQL_PWD=***") && m.contains("TZ=UTC"));
        // the Mongo password reaches the container only as a config-file line
        let mut v = vec![];
        let m = ctr(
            "mongo:7",
            &[
                ("MONGO_INITDB_ROOT_USERNAME", "root"),
                ("MONGO_INITDB_ROOT_PASSWORD", "it's\n\"x\""),
            ],
            &[],
        );
        mongo_tool(&mut v, &m, &["mongodump"]);
        // a YAML double-quoted scalar that keeps line breaks and quotes exactly
        assert!(v.contains(&r#"RB_MONGO_CFG=password: "it's\u000a\"x\"""#.to_string()), "{v:?}");
        assert_eq!(yaml_quoted("a\\b\u{7f}c\u{85}"), r#""a\\b\u007fc\u0085""#);
        assert!(!v.iter().any(|x| x == "--password" || x.contains("it's\n")));
    }
}
