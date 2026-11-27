//! Messages between server and agent. Commands are a closed set: the agent never runs
//! arbitrary shell strings coming from the server.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Backup {
        job: i64,
        snapshot_id: String,
        full: bool,
        includes: Vec<String>,
        excludes: Vec<String>,
        stop_services: Vec<String>,
        /// upload limit in kbit/s, 0 = unlimited
        #[serde(default)]
        bwlimit_kbit: u64,
        /// do not descend into other mounted filesystems below an include
        #[serde(default)]
        one_fs: bool,
        /// read from a btrfs/ZFS/LVM snapshot of each filesystem where possible
        #[serde(default)]
        fs_snapshot: bool,
        /// also dump each Postgres database on its own (pg_dump -Fc) for selective restores
        #[serde(default)]
        per_db_dumps: bool,
    },
    /// Restore entries (fetched from /api/agent/job/<job>/entries) below `target`
    /// ("" = original location). overwrite: skip | overwrite | rename
    Restore {
        job: i64,
        target: String,
        overwrite: String,
        /// download limit in kbit/s, 0 = unlimited
        #[serde(default)]
        bwlimit_kbit: u64,
        /// only report what would be restored (agents before 0.5.0 would restore for real:
        /// the server refuses dry runs for them)
        #[serde(default)]
        dry_run: bool,
        /// do not restore owner, permissions and extended attributes
        #[serde(default)]
        no_meta: bool,
        /// the backup recorded ACLs: remove ACLs a restored file inherits that it did not have
        #[serde(default)]
        strip_acls: bool,
    },
    /// Load a database dump (entries endpoint returns exactly one file) into a container
    /// ("" = native service on the host).
    DbRestore {
        job: i64,
        engine: String,
        container: String,
        /// pgrestore: target database (must exist) and optionally one table ([schema.]table)
        #[serde(default)]
        database: String,
        #[serde(default)]
        table: String,
    },
    Detect {
        job: i64,
    },
    Update {
        job: i64,
    },
    /// Replace the agent key. The server accepts the old key until the agent uses the new one.
    RotateKey {
        job: i64,
        key: String,
    },
}

impl Command {
    pub fn job(&self) -> i64 {
        match self {
            Command::Backup { job, .. }
            | Command::Restore { job, .. }
            | Command::DbRestore { job, .. }
            | Command::Detect { job }
            | Command::Update { job }
            | Command::RotateKey { job, .. } => *job,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Enroll {
    pub token: String,
    pub hostname: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EnrollReply {
    pub host: String,
    pub key: String,
    /// Public key (hex) the server signs agent binaries with; pinned by the agent.
    #[serde(default)]
    pub sign_key: String,
}

/// Agent host facts sent with every poll (shown in the UI).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Health {
    /// agent clock (unix seconds), compared with the server clock
    pub t: i64,
    pub load: [f64; 3],
    pub uptime: u64,
    pub disk_free: u64,
    pub disk_total: u64,
    pub mem_total: u64,
    pub mem_avail: u64,
    pub os: String,
    pub kernel: String,
    pub arch: String,
}

/// Parse "a.b.c" (anything after a "-" or "+" ignored) for version comparisons.
pub fn version(v: &str) -> (u32, u32, u32) {
    let core = v.split(['-', '+']).next().unwrap_or("");
    let mut p = core.split('.').map(|x| x.trim().parse::<u32>().unwrap_or(0));
    (p.next().unwrap_or(0), p.next().unwrap_or(0), p.next().unwrap_or(0))
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Progress {
    #[serde(default)]
    pub log: Vec<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub bytes_new: u64,
    /// bytes read from disk (or dumped) so far
    #[serde(default)]
    pub bytes_read: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ProgressReply {
    pub cancel: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Finish {
    pub ok: bool,
    #[serde(default)]
    pub error: String,
    /// Free-form result (detected databases, restore counts, ...).
    #[serde(default)]
    pub result: serde_json::Value,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DbInfo {
    /// postgres | mysql | mongo | redis | sqlite
    pub engine: String,
    /// container name, "" for a native service
    pub container: String,
    /// how it is captured: dump | bgsave | sqlite-backup
    pub method: String,
    /// host path of the raw data directory excluded after a successful dump
    #[serde(default)]
    pub data_dir: String,
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        use super::version;
        assert_eq!(version("0.5.0"), (0, 5, 0));
        assert!(version("0.4.0") < version("0.5.0"));
        assert!(version("0.10.1") > version("0.9.9"));
        assert_eq!(version(""), (0, 0, 0));
        assert_eq!(version("1.2.3-dev"), (1, 2, 3));
    }
}
