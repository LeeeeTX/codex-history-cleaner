use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::models::{IndexEntry, SessionRecord, SqliteDeleteCount};

#[derive(Debug, Clone)]
pub struct CodexStore {
    codex_home: PathBuf,
}

impl CodexStore {
    pub fn new(codex_home: impl Into<PathBuf>) -> Self {
        Self {
            codex_home: codex_home.into(),
        }
    }

    pub fn default_home() -> Result<PathBuf> {
        let home = dirs::home_dir().context("Could not determine the current user's home directory")?;
        Ok(home.join(".codex"))
    }

    pub fn codex_home(&self) -> &Path {
        &self.codex_home
    }

    pub fn state_db_path(&self) -> PathBuf {
        self.codex_home.join("state_5.sqlite")
    }

    pub fn session_index_path(&self) -> PathBuf {
        self.codex_home.join("session_index.jsonl")
    }

    pub fn shell_snapshots_dir(&self) -> PathBuf {
        self.codex_home.join("shell_snapshots")
    }

    pub fn ensure_readable(&self) -> Result<()> {
        let db_path = self.state_db_path();
        if !db_path.is_file() {
            anyhow::bail!("Codex state database not found: {}", db_path.display());
        }
        Ok(())
    }

    pub fn ensure_writable(&self) -> Result<()> {
        self.ensure_readable()?;
        let metadata = fs::metadata(&self.codex_home)
            .with_context(|| format!("Could not inspect {}", self.codex_home.display()))?;
        if metadata.permissions().readonly() {
            anyhow::bail!("Codex home is read-only: {}", self.codex_home.display());
        }
        let probe = self.codex_home.join(".codex-history-cleaner-write-test");
        fs::write(&probe, b"ok")
            .with_context(|| format!("Codex home is not writable: {}", self.codex_home.display()))?;
        fs::remove_file(&probe).ok();
        Ok(())
    }

    pub fn open(&self) -> Result<Connection> {
        Connection::open(self.state_db_path())
            .with_context(|| format!("Could not open {}", self.state_db_path().display()))
    }

    pub fn open_writable(&self) -> Result<Connection> {
        let conn = self.open()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Ok(conn)
    }

    pub fn list_sessions(&self, include_archived: bool) -> Result<Vec<SessionRecord>> {
        self.ensure_readable()?;
        let conn = self.open()?;
        let where_clause = if include_archived {
            ""
        } else {
            "WHERE archived = 0"
        };
        let sql = format!(
            "SELECT id, title, created_at_ms, updated_at_ms, cwd, rollout_path, archived, first_user_message \
             FROM threads {where_clause} ORDER BY COALESCE(updated_at_ms, updated_at * 1000, 0) DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| {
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
        })?;

        rows.collect::<std::result::Result<Vec<_>, _>>()
            .context("Could not read Codex threads")
    }

    pub fn get_session(&self, id: &str) -> Result<Option<SessionRecord>> {
        let conn = self.open()?;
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
        .optional()
        .context("Could not read Codex thread")
    }

    pub fn find_shell_snapshots(&self, thread_id: &str) -> Result<Vec<PathBuf>> {
        let dir = self.shell_snapshots_dir();
        if !dir.is_dir() {
            return Ok(Vec::new());
        }

        let mut matches = Vec::new();
        for entry in fs::read_dir(&dir).with_context(|| format!("Could not read {}", dir.display()))? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if file_name.starts_with(thread_id) {
                matches.push(path);
            }
        }
        matches.sort();
        Ok(matches)
    }

    pub fn read_index_entries(&self, thread_id: &str) -> Result<Vec<IndexEntry>> {
        let path = self.session_index_path();
        if !path.is_file() {
            return Ok(Vec::new());
        }

        let file = File::open(&path).with_context(|| format!("Could not open {}", path.display()))?;
        let reader = BufReader::new(file);
        let mut entries = Vec::new();
        for line in reader.lines() {
            let line = line?;
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("id").and_then(Value::as_str) == Some(thread_id) {
                entries.push(IndexEntry { line, value });
            }
        }
        Ok(entries)
    }

    pub fn sqlite_delete_counts(&self, conn: &Connection, thread_id: &str) -> Result<Vec<SqliteDeleteCount>> {
        let tables = [
            ("threads", "id"),
            ("thread_dynamic_tools", "thread_id"),
            ("stage1_outputs", "thread_id"),
            ("thread_goals", "thread_id"),
            ("thread_spawn_edges", "parent_thread_id"),
            ("thread_spawn_edges", "child_thread_id"),
        ];

        let mut counts = Vec::new();
        for (table, column) in tables {
            let sql = format!("SELECT COUNT(*) FROM {table} WHERE {column} = ?1");
            let rows: i64 = conn.query_row(&sql, params![thread_id], |row| row.get(0))?;
            if rows > 0 {
                counts.push(SqliteDeleteCount {
                    table: if table == "thread_spawn_edges" {
                        format!("{table}.{column}")
                    } else {
                        table.to_string()
                    },
                    rows: rows as usize,
                });
            }
        }
        Ok(counts)
    }

    pub fn thread_snapshot(&self, conn: &Connection, thread_id: &str) -> Result<Value> {
        conn.query_row(
            "SELECT id, rollout_path, created_at, updated_at, source, model_provider, cwd, title, \
                    sandbox_policy, approval_mode, tokens_used, has_user_event, archived, archived_at, \
                    git_sha, git_branch, git_origin_url, cli_version, first_user_message, agent_nickname, \
                    agent_role, memory_mode, model, reasoning_effort, agent_path, created_at_ms, \
                    updated_at_ms, thread_source \
             FROM threads WHERE id = ?1",
            params![thread_id],
            |row| {
                Ok(json!({
                    "id": row.get::<_, String>(0)?,
                    "rollout_path": row.get::<_, String>(1)?,
                    "created_at": row.get::<_, i64>(2)?,
                    "updated_at": row.get::<_, i64>(3)?,
                    "source": row.get::<_, String>(4)?,
                    "model_provider": row.get::<_, String>(5)?,
                    "cwd": row.get::<_, String>(6)?,
                    "title": row.get::<_, String>(7)?,
                    "sandbox_policy": row.get::<_, String>(8)?,
                    "approval_mode": row.get::<_, String>(9)?,
                    "tokens_used": row.get::<_, i64>(10)?,
                    "has_user_event": row.get::<_, i64>(11)?,
                    "archived": row.get::<_, i64>(12)?,
                    "archived_at": row.get::<_, Option<i64>>(13)?,
                    "git_sha": row.get::<_, Option<String>>(14)?,
                    "git_branch": row.get::<_, Option<String>>(15)?,
                    "git_origin_url": row.get::<_, Option<String>>(16)?,
                    "cli_version": row.get::<_, String>(17)?,
                    "first_user_message": row.get::<_, String>(18)?,
                    "agent_nickname": row.get::<_, Option<String>>(19)?,
                    "agent_role": row.get::<_, Option<String>>(20)?,
                    "memory_mode": row.get::<_, String>(21)?,
                    "model": row.get::<_, Option<String>>(22)?,
                    "reasoning_effort": row.get::<_, Option<String>>(23)?,
                    "agent_path": row.get::<_, Option<String>>(24)?,
                    "created_at_ms": row.get::<_, Option<i64>>(25)?,
                    "updated_at_ms": row.get::<_, Option<i64>>(26)?,
                    "thread_source": row.get::<_, Option<String>>(27)?,
                }))
            },
        )
        .optional()?
        .with_context(|| format!("Thread not found in SQLite: {thread_id}"))
    }

    pub fn is_thread_known(&self, id: &str) -> Result<bool> {
        let conn = self.open()?;
        let count: i64 =
            conn.query_row("SELECT COUNT(*) FROM threads WHERE id = ?1", params![id], |row| {
                row.get(0)
            })?;
        Ok(count > 0)
    }

    pub fn index_path_if_exists(&self) -> Option<PathBuf> {
        let path = self.session_index_path();
        path.is_file().then_some(path)
    }
}

#[cfg(test)]
pub fn create_test_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "
        PRAGMA foreign_keys=ON;
        CREATE TABLE threads (
            id TEXT PRIMARY KEY,
            rollout_path TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            source TEXT NOT NULL,
            model_provider TEXT NOT NULL,
            cwd TEXT NOT NULL,
            title TEXT NOT NULL,
            sandbox_policy TEXT NOT NULL,
            approval_mode TEXT NOT NULL,
            tokens_used INTEGER NOT NULL DEFAULT 0,
            has_user_event INTEGER NOT NULL DEFAULT 0,
            archived INTEGER NOT NULL DEFAULT 0,
            archived_at INTEGER,
            git_sha TEXT,
            git_branch TEXT,
            git_origin_url TEXT,
            cli_version TEXT NOT NULL DEFAULT '',
            first_user_message TEXT NOT NULL DEFAULT '',
            agent_nickname TEXT,
            agent_role TEXT,
            memory_mode TEXT NOT NULL DEFAULT 'enabled',
            model TEXT,
            reasoning_effort TEXT,
            agent_path TEXT,
            created_at_ms INTEGER,
            updated_at_ms INTEGER,
            thread_source TEXT
        );
        CREATE TABLE stage1_outputs (
            thread_id TEXT PRIMARY KEY,
            source_updated_at INTEGER NOT NULL,
            raw_memory TEXT NOT NULL,
            rollout_summary TEXT NOT NULL,
            generated_at INTEGER NOT NULL,
            FOREIGN KEY(thread_id) REFERENCES threads(id) ON DELETE CASCADE
        );
        CREATE TABLE thread_dynamic_tools (
            thread_id TEXT NOT NULL,
            position INTEGER NOT NULL,
            name TEXT NOT NULL,
            description TEXT NOT NULL,
            input_schema TEXT NOT NULL,
            defer_loading INTEGER NOT NULL DEFAULT 0,
            namespace TEXT,
            PRIMARY KEY(thread_id, position),
            FOREIGN KEY(thread_id) REFERENCES threads(id) ON DELETE CASCADE
        );
        CREATE TABLE thread_goals (
            thread_id TEXT PRIMARY KEY NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
            goal_id TEXT NOT NULL,
            objective TEXT NOT NULL,
            status TEXT NOT NULL,
            token_budget INTEGER,
            tokens_used INTEGER NOT NULL DEFAULT 0,
            time_used_seconds INTEGER NOT NULL DEFAULT 0,
            created_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL
        );
        CREATE TABLE thread_spawn_edges (
            parent_thread_id TEXT NOT NULL,
            child_thread_id TEXT NOT NULL PRIMARY KEY,
            status TEXT NOT NULL
        );
        ",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rusqlite::{params, Connection};

    use super::*;

    fn setup_store() -> Result<(tempfile::TempDir, CodexStore)> {
        let dir = tempfile::tempdir()?;
        let codex_home = dir.path().join(".codex");
        fs::create_dir_all(&codex_home)?;
        let conn = Connection::open(codex_home.join("state_5.sqlite"))?;
        create_test_schema(&conn)?;
        for (id, archived, updated_ms) in [("old", 0, 1000), ("new", 0, 3000), ("archived", 1, 4000)] {
            let rollout = codex_home.join(format!("{id}.jsonl"));
            conn.execute(
                "INSERT INTO threads (id, rollout_path, created_at, updated_at, source, model_provider, cwd, title, sandbox_policy, approval_mode, archived, first_user_message, created_at_ms, updated_at_ms) \
                 VALUES (?1, ?2, 1, 2, 'cli', 'openai', '/tmp', ?3, 'workspace-write', 'on-request', ?4, 'message', 1000, ?5)",
                params![id, rollout.to_string_lossy().to_string(), id, archived, updated_ms],
            )?;
        }
        Ok((dir, CodexStore::new(codex_home)))
    }

    #[test]
    fn list_sessions_sorts_and_filters_archived() -> Result<()> {
        let (_dir, store) = setup_store()?;
        let visible = store.list_sessions(false)?;
        assert_eq!(
            visible.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["new", "old"]
        );

        let all = store.list_sessions(true)?;
        assert_eq!(
            all.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["archived", "new", "old"]
        );
        Ok(())
    }
}
