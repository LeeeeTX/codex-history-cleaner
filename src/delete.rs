use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection};

use crate::models::{BackedUpFile, DeletePlan, SessionRecord, TrashManifest};
use crate::store::CodexStore;

#[derive(Debug, Clone)]
pub struct DeleteOptions {
    pub dry_run: bool,
    pub deletion_mode: DeletionMode,
    pub current_thread_id: Option<String>,
    pub trash_root: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionMode {
    Recoverable,
    Permanent,
}

impl DeletionMode {
    pub fn is_recoverable(self) -> bool {
        matches!(self, Self::Recoverable)
    }
}

impl Default for DeleteOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            deletion_mode: DeletionMode::Recoverable,
            current_thread_id: std::env::var("CODEX_THREAD_ID").ok(),
            trash_root: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DeleteReport {
    pub plans: Vec<DeletePlan>,
    pub manifests: Vec<TrashManifest>,
}

pub fn build_delete_plan(store: &CodexStore, thread_id: &str) -> Result<DeletePlan> {
    let session = store
        .get_session(thread_id)?
        .with_context(|| format!("Thread not found: {thread_id}"))?;
    let conn = store.open()?;
    let mut rollout_file = None;
    if session.rollout_path.is_file() {
        rollout_file = Some(session.rollout_path.clone());
    }
    Ok(DeletePlan {
        thread_id: thread_id.to_string(),
        sqlite_tables: store.sqlite_delete_counts(&conn, thread_id)?,
        rollout_file,
        shell_snapshots: store.find_shell_snapshots(thread_id)?,
        index_entries: store.read_index_entries(thread_id)?,
    })
}

pub fn build_delete_plans(store: &CodexStore, thread_ids: &[String]) -> Result<Vec<DeletePlan>> {
    let mut seen = HashSet::new();
    let mut plans = Vec::new();
    for thread_id in thread_ids {
        if seen.insert(thread_id.clone()) {
            plans.push(build_delete_plan(store, thread_id)?);
        }
    }
    Ok(plans)
}

pub fn delete_threads(
    store: &CodexStore,
    thread_ids: &[String],
    options: &DeleteOptions,
) -> Result<DeleteReport> {
    if thread_ids.is_empty() {
        anyhow::bail!("No thread ids supplied");
    }
    if let Some(current) = &options.current_thread_id {
        if thread_ids.iter().any(|id| id == current) {
            anyhow::bail!("Refusing to delete the current running thread: {current}");
        }
    }

    let plans = build_delete_plans(store, thread_ids)?;
    if options.dry_run {
        return Ok(DeleteReport {
            plans,
            manifests: Vec::new(),
        });
    }

    store.ensure_writable()?;

    let mut conn = store.open_writable()?;
    let tx = conn.transaction()?;
    let mut manifests = Vec::new();
    let trash_root = match &options.trash_root {
        Some(path) => path.clone(),
        None => default_trash_root()?,
    };

    for plan in &plans {
        let session = load_session_from_tx(&tx, &plan.thread_id)?;
        let sqlite_snapshot = store.thread_snapshot(&tx, &plan.thread_id)?;
        let manifest = if options.deletion_mode.is_recoverable() {
            Some(prepare_trash(
                store,
                plan,
                &session,
                sqlite_snapshot,
                &trash_root,
            )?)
        } else {
            None
        };

        backup_files(manifest.as_ref())?;
        rewrite_session_index(store, &plan.thread_id, manifest.as_ref())?;
        delete_sqlite_rows(&tx, &plan.thread_id)?;

        if let Some(manifest) = manifest {
            write_manifest(&manifest)?;
            manifests.push(manifest);
        }
    }

    tx.commit()?;
    remove_original_files(&plans)?;
    Ok(DeleteReport { plans, manifests })
}

fn load_session_from_tx(conn: &Connection, id: &str) -> Result<SessionRecord> {
    conn.query_row(
        "SELECT id, title, created_at_ms, updated_at_ms, cwd, rollout_path, archived, first_user_message \
         FROM threads WHERE id = ?1",
        params![id],
        |row| {
            Ok(SessionRecord {
                id: row.get(0)?,
                title: row.get(1)?,
                created_at_ms: row.get(2)?,
                updated_at_ms: row.get(3)?,
                cwd: row.get(4)?,
                rollout_path: PathBuf::from(row.get::<_, String>(5)?),
                archived: row.get::<_, i64>(6)? != 0,
                first_user_message: row.get(7)?,
            })
        },
    )
    .with_context(|| format!("Thread not found: {id}"))
}

fn prepare_trash(
    store: &CodexStore,
    plan: &DeletePlan,
    session: &SessionRecord,
    sqlite_snapshot: serde_json::Value,
    trash_root: &Path,
) -> Result<TrashManifest> {
    let deleted_at = Utc::now();
    let thread_dir = trash_root
        .join(deleted_at.format("%Y%m%dT%H%M%SZ").to_string())
        .join(&plan.thread_id);
    fs::create_dir_all(&thread_dir)
        .with_context(|| format!("Could not create trash directory {}", thread_dir.display()))?;

    let mut backed_up_files = Vec::new();
    for path in plan
        .rollout_file
        .iter()
        .chain(plan.shell_snapshots.iter())
        .filter(|path| path.is_file())
    {
        backed_up_files.push(BackedUpFile {
            source: path.clone(),
            destination: thread_dir.join(safe_file_name(path)?),
        });
    }

    if !plan.index_entries.is_empty() {
        let index_backup = thread_dir.join("session_index.removed.jsonl");
        let mut file = fs::File::create(&index_backup)
            .with_context(|| format!("Could not create {}", index_backup.display()))?;
        for entry in &plan.index_entries {
            writeln!(file, "{}", entry.line)?;
        }
        backed_up_files.push(BackedUpFile {
            source: store.session_index_path(),
            destination: index_backup,
        });
    }

    Ok(TrashManifest {
        deleted_at: deleted_at.to_rfc3339(),
        codex_home: store.codex_home().to_path_buf(),
        trash_dir: thread_dir,
        thread: session.clone(),
        delete_plan: plan.clone(),
        backed_up_files,
        sqlite_snapshot,
    })
}

fn default_trash_root() -> Result<PathBuf> {
    let home = dirs::home_dir().context("Could not determine the current user's home directory")?;
    Ok(home.join(".codex-history-cleaner").join("trash"))
}

fn safe_file_name(path: &Path) -> Result<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(ToString::to_string)
        .with_context(|| format!("Could not derive a safe file name from {}", path.display()))
}

fn backup_files(manifest: Option<&TrashManifest>) -> Result<()> {
    if let Some(manifest) = manifest {
        for moved in manifest
            .backed_up_files
            .iter()
            .filter(|moved| moved.source.is_file())
        {
            if moved.source.ends_with("session_index.jsonl") {
                continue;
            }
            if let Some(parent) = moved.destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&moved.source, &moved.destination).with_context(|| {
                format!(
                    "Could not back up {} to {}",
                    moved.source.display(),
                    moved.destination.display()
                )
            })?;
        }
    }
    Ok(())
}

fn remove_original_files(plans: &[DeletePlan]) -> Result<()> {
    for plan in plans {
        for path in plan.rollout_file.iter().chain(plan.shell_snapshots.iter()) {
            if path.is_file() {
                fs::remove_file(path).with_context(|| format!("Could not remove {}", path.display()))?;
            }
        }
    }
    Ok(())
}

fn rewrite_session_index(
    store: &CodexStore,
    thread_id: &str,
    manifest: Option<&TrashManifest>,
) -> Result<()> {
    let Some(index_path) = store.index_path_if_exists() else {
        return Ok(());
    };

    let original_permissions = fs::metadata(&index_path)?.permissions();
    let reader = BufReader::new(
        fs::File::open(&index_path).with_context(|| format!("Could not open {}", index_path.display()))?,
    );
    let tmp_path = index_path.with_extension("jsonl.tmp");
    let mut writer = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&tmp_path)
        .with_context(|| format!("Could not create {}", tmp_path.display()))?;

    let mut removed_lines = 0usize;
    for line in reader.lines() {
        let line = line?;
        let remove = serde_json::from_str::<serde_json::Value>(&line)
            .ok()
            .and_then(|value| {
                value
                    .get("id")
                    .and_then(|id| id.as_str())
                    .map(|id| id == thread_id)
            })
            .unwrap_or(false);
        if !remove {
            writeln!(writer, "{line}")?;
        } else {
            removed_lines += 1;
        }
    }
    writer.flush()?;
    fs::set_permissions(&tmp_path, original_permissions)?;

    if let Some(manifest) = manifest.filter(|_| removed_lines > 0) {
        let backup_exists = manifest
            .backed_up_files
            .iter()
            .any(|moved| moved.source == index_path && moved.destination.is_file());
        if !backup_exists {
            anyhow::bail!("Index backup missing for {}", index_path.display());
        }
    }

    fs::rename(&tmp_path, &index_path)
        .with_context(|| format!("Could not replace {}", index_path.display()))?;
    Ok(())
}

fn delete_sqlite_rows(conn: &Connection, thread_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM thread_spawn_edges WHERE parent_thread_id = ?1 OR child_thread_id = ?1",
        params![thread_id],
    )?;
    conn.execute("DELETE FROM threads WHERE id = ?1", params![thread_id])?;
    Ok(())
}

fn write_manifest(manifest: &TrashManifest) -> Result<()> {
    let parent = manifest.trash_dir.clone();
    fs::create_dir_all(&parent)?;
    let manifest_path = parent.join("manifest.json");
    let json = serde_json::to_string_pretty(manifest)?;
    fs::write(&manifest_path, json)
        .with_context(|| format!("Could not write {}", manifest_path.display()))?;
    Ok(())
}

pub fn format_plan(plan: &DeletePlan) -> String {
    let sqlite_rows: usize = plan.sqlite_tables.iter().map(|entry| entry.rows).sum();
    format!(
        "{}: sqlite_rows={}, rollout_file={}, shell_snapshots={}, index_entries={}",
        plan.thread_id,
        sqlite_rows,
        plan.rollout_file
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "missing".to_string()),
        plan.shell_snapshots.len(),
        plan.index_entries.len(),
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rusqlite::{params, Connection};
    use tempfile::TempDir;

    use super::*;
    use crate::store::{create_test_schema, CodexStore};

    fn fixture() -> Result<(TempDir, CodexStore)> {
        let dir = tempfile::tempdir()?;
        let codex_home = dir.path().join(".codex");
        fs::create_dir_all(codex_home.join("sessions"))?;
        fs::create_dir_all(codex_home.join("shell_snapshots"))?;
        let db = codex_home.join("state_5.sqlite");
        let conn = Connection::open(&db)?;
        create_test_schema(&conn)?;
        let rollout = codex_home.join("sessions").join("rollout-thread-a.jsonl");
        fs::write(&rollout, "{\"type\":\"session_meta\"}\n")?;
        fs::write(
            codex_home.join("shell_snapshots").join("thread-a.1.sh"),
            "echo a\n",
        )?;
        fs::write(
            codex_home.join("session_index.jsonl"),
            "{\"id\":\"thread-a\",\"thread_name\":\"A\"}\n{\"id\":\"other\",\"thread_name\":\"B\"}\n",
        )?;
        conn.execute(
            "INSERT INTO threads (id, rollout_path, created_at, updated_at, source, model_provider, cwd, title, sandbox_policy, approval_mode, archived, first_user_message, created_at_ms, updated_at_ms) \
             VALUES (?1, ?2, 1, 2, 'cli', 'openai', '/tmp', 'A', 'workspace-write', 'on-request', 0, 'hello', 1000, 2000)",
            params!["thread-a", rollout.to_string_lossy().to_string()],
        )?;
        conn.execute(
            "INSERT INTO thread_dynamic_tools (thread_id, position, name, description, input_schema) VALUES ('thread-a', 0, 'x', 'x', '{}')",
            [],
        )?;
        conn.execute(
            "INSERT INTO thread_spawn_edges (parent_thread_id, child_thread_id, status) VALUES ('thread-a', 'child-a', 'done')",
            [],
        )?;
        Ok((dir, CodexStore::new(codex_home)))
    }

    fn insert_thread(
        conn: &Connection,
        id: &str,
        rollout: &str,
        archived: i64,
        updated_ms: i64,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO threads (id, rollout_path, created_at, updated_at, source, model_provider, cwd, title, sandbox_policy, approval_mode, archived, first_user_message, created_at_ms, updated_at_ms) \
             VALUES (?1, ?2, 1, 2, 'cli', 'openai', '/tmp', ?3, 'workspace-write', 'on-request', ?4, 'hello', 1000, ?5)",
            params![id, rollout, id, archived, updated_ms],
        )?;
        Ok(())
    }

    #[test]
    fn dry_run_does_not_mutate() -> Result<()> {
        let (_dir, store) = fixture()?;
        let options = DeleteOptions {
            dry_run: true,
            ..DeleteOptions::default()
        };
        let report = delete_threads(&store, &["thread-a".to_string()], &options)?;
        assert_eq!(report.plans.len(), 1);
        assert!(store.is_thread_known("thread-a")?);
        assert!(matches!(&report.plans[0].rollout_file, Some(path) if path.is_file()));
        assert_eq!(store.read_index_entries("thread-a")?.len(), 1);
        Ok(())
    }

    #[test]
    fn delete_moves_files_and_cleans_sqlite_and_index() -> Result<()> {
        let (_dir, store) = fixture()?;
        let options = DeleteOptions {
            current_thread_id: None,
            trash_root: Some(_dir.path().join("trash")),
            ..DeleteOptions::default()
        };
        let report = delete_threads(&store, &["thread-a".to_string()], &options)?;
        assert_eq!(report.manifests.len(), 1);
        assert!(!store.is_thread_known("thread-a")?);
        assert_eq!(store.read_index_entries("thread-a")?.len(), 0);
        let index = fs::read_to_string(store.session_index_path())?;
        assert!(index.contains("\"other\""));
        for moved in &report.manifests[0].backed_up_files {
            if moved.source.ends_with("session_index.jsonl") {
                continue;
            }
            assert!(moved.destination.is_file());
        }
        Ok(())
    }

    #[test]
    fn permanent_delete_removes_without_manifest() -> Result<()> {
        let (_dir, store) = fixture()?;
        let plan = build_delete_plan(&store, "thread-a")?;
        let rollout = plan.rollout_file.clone().expect("fixture rollout");
        let snapshot = plan.shell_snapshots[0].clone();
        let options = DeleteOptions {
            current_thread_id: None,
            deletion_mode: DeletionMode::Permanent,
            trash_root: Some(_dir.path().join("trash")),
            ..DeleteOptions::default()
        };
        let report = delete_threads(&store, &["thread-a".to_string()], &options)?;
        assert!(report.manifests.is_empty());
        assert!(!store.is_thread_known("thread-a")?);
        assert!(!rollout.exists());
        assert!(!snapshot.exists());
        assert!(!_dir.path().join("trash").exists());
        assert_eq!(store.read_index_entries("thread-a")?.len(), 0);
        Ok(())
    }

    #[test]
    fn missing_rollout_and_index_are_allowed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let codex_home = dir.path().join(".codex");
        fs::create_dir_all(codex_home.join("shell_snapshots"))?;
        let conn = Connection::open(codex_home.join("state_5.sqlite"))?;
        create_test_schema(&conn)?;
        insert_thread(
            &conn,
            "thread-missing",
            &codex_home
                .join("sessions")
                .join("missing.jsonl")
                .to_string_lossy(),
            0,
            3000,
        )?;
        fs::write(codex_home.join("session_index.jsonl"), "{\"id\":\"other\"}\n")?;
        let store = CodexStore::new(codex_home);
        let options = DeleteOptions {
            current_thread_id: None,
            trash_root: Some(dir.path().join("trash")),
            ..DeleteOptions::default()
        };
        let report = delete_threads(&store, &["thread-missing".to_string()], &options)?;
        assert_eq!(report.manifests.len(), 1);
        assert!(!store.is_thread_known("thread-missing")?);
        assert!(report.manifests[0].trash_dir.join("manifest.json").is_file());
        Ok(())
    }
}
