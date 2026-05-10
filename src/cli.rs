use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::delete::{build_delete_plans, delete_threads, format_plan, DeleteOptions, DeletionMode};
use crate::store::CodexStore;

#[derive(Debug, Parser)]
#[command(author, version, about)]
pub struct Cli {
    #[arg(long, global = true, value_name = "PATH")]
    pub codex_home: Option<PathBuf>,

    #[arg(long, global = true)]
    pub dry_run: bool,

    #[arg(long, global = true)]
    pub include_archived: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    List {
        #[arg(long)]
        title: bool,
    },
    Delete {
        #[arg(required = true)]
        thread_ids: Vec<String>,

        #[arg(long)]
        yes: bool,

        #[arg(long)]
        no_backup: bool,
    },
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    let codex_home = match cli.codex_home.clone() {
        Some(path) => path,
        None => CodexStore::default_home()?,
    };
    let store = CodexStore::new(codex_home);
    let include_archived = cli.include_archived;
    let dry_run = cli.dry_run;

    match cli.command {
        Some(Command::List { title }) => list(&store, include_archived, title),
        Some(Command::Delete {
            thread_ids,
            yes,
            no_backup,
        }) => delete(&store, thread_ids, yes, dry_run, no_backup),
        None => crate::tui::run(&store, include_archived, dry_run),
    }
}

fn list(store: &CodexStore, include_archived: bool, title_only: bool) -> Result<()> {
    let sessions = store.list_sessions(include_archived)?;
    if title_only {
        for session in sessions {
            println!("{}", format_title_line(&session));
        }
        return Ok(());
    }

    for session in sessions {
        let updated = session
            .updated_at_ms
            .and_then(format_timestamp)
            .unwrap_or_else(|| "unknown".to_string());
        let archived = if session.archived { " archived" } else { "" };
        println!(
            "{}  {}{}  {}  {}",
            short_id(&session.id),
            updated,
            archived,
            session.title.replace('\n', " "),
            session.cwd
        );
    }
    Ok(())
}

fn delete(
    store: &CodexStore,
    thread_ids: Vec<String>,
    yes: bool,
    dry_run: bool,
    no_backup: bool,
) -> Result<()> {
    let deletion_mode = if no_backup {
        DeletionMode::Permanent
    } else {
        DeletionMode::Recoverable
    };
    let options = DeleteOptions {
        dry_run,
        deletion_mode,
        ..DeleteOptions::default()
    };

    let plans = build_delete_plans(store, &thread_ids)?;
    for plan in &plans {
        println!("{}", format_plan(plan));
        for table in &plan.sqlite_tables {
            println!("  sqlite {}: {} row(s)", table.table, table.rows);
        }
        for path in plan.rollout_file.iter().chain(plan.shell_snapshots.iter()) {
            println!("  file {}", path.display());
        }
        if !plan.index_entries.is_empty() {
            println!("  session_index.jsonl: {} line(s)", plan.index_entries.len());
        }
    }

    if dry_run {
        return Ok(());
    }
    validate_delete_confirmation(deletion_mode, yes)?;

    let report = delete_threads(store, &thread_ids, &options)?;
    println!("Deleted {} thread(s).", report.plans.len());
    for manifest in report.manifests {
        println!("  backup {}", manifest.trash_dir.join("manifest.json").display());
    }
    Ok(())
}

pub fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

pub fn format_timestamp(ms: i64) -> Option<String> {
    let dt = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)?;
    Some(
        dt.with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
    )
}

fn format_title_line(session: &crate::models::SessionRecord) -> String {
    format!("{}\t{}", session.id, session.title.replace('\n', " "))
}

fn validate_delete_confirmation(deletion_mode: DeletionMode, yes: bool) -> Result<()> {
    if deletion_mode == DeletionMode::Permanent && !yes {
        anyhow::bail!("Permanent deletion requires a second confirmation: add --yes.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_permanent_delete_requires_second_confirmation() {
        assert!(validate_delete_confirmation(DeletionMode::Recoverable, false).is_ok());
        assert!(validate_delete_confirmation(DeletionMode::Permanent, true).is_ok());
        assert!(validate_delete_confirmation(DeletionMode::Permanent, false).is_err());
    }

    #[test]
    fn title_line_contains_id_and_single_line_title() {
        let session = crate::models::SessionRecord {
            id: "thread-id".to_string(),
            title: "hello\nworld".to_string(),
            created_at_ms: None,
            updated_at_ms: None,
            cwd: "/tmp".to_string(),
            rollout_path: "/tmp/session.jsonl".into(),
            archived: false,
            first_user_message: String::new(),
        };

        assert_eq!(format_title_line(&session), "thread-id\thello world");
    }
}
