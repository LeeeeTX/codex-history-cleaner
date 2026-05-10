use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: String,
    pub title: String,
    pub created_at_ms: Option<i64>,
    pub updated_at_ms: Option<i64>,
    pub cwd: String,
    pub rollout_path: PathBuf,
    pub archived: bool,
    pub first_user_message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndexEntry {
    pub line: String,
    pub value: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeletePlan {
    pub thread_id: String,
    pub sqlite_tables: Vec<SqliteDeleteCount>,
    pub rollout_file: Option<PathBuf>,
    pub shell_snapshots: Vec<PathBuf>,
    pub index_entries: Vec<IndexEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SqliteDeleteCount {
    pub table: String,
    pub rows: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrashManifest {
    pub deleted_at: String,
    pub codex_home: PathBuf,
    pub trash_dir: PathBuf,
    pub thread: SessionRecord,
    pub delete_plan: DeletePlan,
    pub backed_up_files: Vec<BackedUpFile>,
    pub sqlite_snapshot: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackedUpFile {
    pub source: PathBuf,
    pub destination: PathBuf,
}
