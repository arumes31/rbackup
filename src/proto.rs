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
    },
    /// Restore entries (fetched from /api/agent/job/<job>/entries) below `target`
    /// ("" = original location). overwrite: skip | overwrite | rename
    Restore {
        job: i64,
        target: String,
        overwrite: String,
    },
    /// Load a database dump (entries endpoint returns exactly one file) into a container
    /// ("" = native service on the host).
    DbRestore {
        job: i64,
        engine: String,
        container: String,
    },
    Detect {
        job: i64,
    },
    Update {
        job: i64,
    },
}

impl Command {
    pub fn job(&self) -> i64 {
        match self {
            Command::Backup { job, .. }
            | Command::Restore { job, .. }
            | Command::DbRestore { job, .. }
            | Command::Detect { job }
            | Command::Update { job } => *job,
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
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Progress {
    #[serde(default)]
    pub log: Vec<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub bytes_new: u64,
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
