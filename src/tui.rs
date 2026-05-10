use std::collections::BTreeSet;
use std::io;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, ListState, Paragraph, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Wrap,
};
use ratatui::{Frame, Terminal};

use crate::cli::{format_timestamp, short_id};
use crate::delete::{build_delete_plans, delete_threads, format_plan, DeleteOptions, DeletionMode};
use crate::models::{DeletePlan, SessionRecord};
use crate::store::CodexStore;

pub fn run(store: &CodexStore, include_archived: bool, dry_run: bool) -> Result<()> {
    let sessions = store.list_sessions(include_archived)?;
    let (terminal, _guard) = TerminalGuard::enter()?;
    let result = App::new(store.clone(), sessions, include_archived, dry_run).run(terminal);
    result
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<(Terminal<CrosstermBackend<io::Stdout>>, Self)> {
        enable_raw_mode().context("Could not enable raw mode")?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen).context("Could not enter alternate screen")?;
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend).context("Could not initialize terminal")?;
        Ok((terminal, Self))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        disable_raw_mode().ok();
        execute!(io::stdout(), LeaveAlternateScreen).ok();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Search,
    ConfirmDelete,
    ConfirmPermanentDelete,
    Message,
}

struct App {
    store: CodexStore,
    sessions: Vec<SessionRecord>,
    filtered: Vec<usize>,
    selected: usize,
    list_state: ListState,
    checked: BTreeSet<String>,
    search: String,
    mode: Mode,
    include_archived: bool,
    deletion_mode: DeletionMode,
    dry_run: bool,
    pending_plans: Vec<DeletePlan>,
    message: Option<String>,
    message_started_at: Option<Instant>,
    should_quit: bool,
}

impl App {
    fn new(store: CodexStore, sessions: Vec<SessionRecord>, include_archived: bool, dry_run: bool) -> Self {
        let filtered = (0..sessions.len()).collect::<Vec<_>>();
        let mut list_state = ListState::default();
        if !filtered.is_empty() {
            list_state.select(Some(0));
        }
        Self {
            store,
            sessions,
            filtered,
            selected: 0,
            list_state,
            checked: BTreeSet::new(),
            search: String::new(),
            mode: Mode::Normal,
            include_archived,
            deletion_mode: DeletionMode::Recoverable,
            dry_run,
            pending_plans: Vec::new(),
            message: None,
            message_started_at: None,
            should_quit: false,
        }
    }

    fn run(mut self, mut terminal: Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
        loop {
            terminal.draw(|frame| self.draw(frame))?;
            if self.should_quit {
                return Ok(());
            }
            self.dismiss_expired_message();
            if event::poll(Duration::from_millis(200))? {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        self.handle_key(key.code, key.modifiers)?;
                    }
                }
            }
        }
    }

    fn handle_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Result<()> {
        match self.mode {
            Mode::Normal => self.handle_normal_key(code, modifiers),
            Mode::Search => {
                self.handle_search_key(code);
                Ok(())
            }
            Mode::ConfirmDelete => self.handle_confirm_key(code),
            Mode::ConfirmPermanentDelete => self.handle_permanent_confirm_key(code),
            Mode::Message => {
                self.clear_message();
                Ok(())
            }
        }
    }

    fn handle_normal_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Result<()> {
        match code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => self.should_quit = true,
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::PageDown => self.move_selection(10),
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::Home => self.select(0),
            KeyCode::End => {
                if !self.filtered.is_empty() {
                    self.select(self.filtered.len() - 1);
                }
            }
            KeyCode::Char(' ') => self.toggle_current(),
            KeyCode::Char('/') => self.mode = Mode::Search,
            KeyCode::Char('x') | KeyCode::Delete => self.prepare_delete()?,
            KeyCode::Char('r') => self.reload()?,
            _ => {}
        }
        Ok(())
    }

    fn handle_search_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => self.mode = Mode::Normal,
            KeyCode::Enter => self.mode = Mode::Normal,
            KeyCode::Backspace => {
                self.search.pop();
                self.apply_filter();
            }
            KeyCode::Char(c) => {
                self.search.push(c);
                self.apply_filter();
            }
            _ => {}
        }
    }

    fn handle_confirm_key(&mut self, code: KeyCode) -> Result<()> {
        match code {
            KeyCode::Char('b') | KeyCode::Enter => {
                self.deletion_mode = DeletionMode::Recoverable;
                self.execute_delete()?;
            }
            KeyCode::Char('p') => {
                self.deletion_mode = DeletionMode::Permanent;
                self.mode = Mode::ConfirmPermanentDelete;
            }
            KeyCode::Char('n') | KeyCode::Esc => {
                self.pending_plans.clear();
                self.mode = Mode::Normal;
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_permanent_confirm_key(&mut self, code: KeyCode) -> Result<()> {
        match code {
            KeyCode::Char('P') => self.execute_delete()?,
            KeyCode::Char('n') | KeyCode::Esc => {
                self.deletion_mode = DeletionMode::Recoverable;
                self.mode = Mode::ConfirmDelete;
            }
            _ => {}
        }
        Ok(())
    }

    fn execute_delete(&mut self) -> Result<()> {
        let ids = self.checked.iter().cloned().collect::<Vec<_>>();
        let options = DeleteOptions {
            dry_run: self.dry_run,
            deletion_mode: self.deletion_mode,
            current_thread_id: std::env::var("CODEX_THREAD_ID").ok(),
            ..DeleteOptions::default()
        };
        match delete_threads(&self.store, &ids, &options) {
            Ok(report) => {
                if self.dry_run {
                    self.message = Some(format!("Dry run complete for {} session(s).", report.plans.len()));
                } else {
                    let mode = match self.deletion_mode {
                        DeletionMode::Recoverable => "Deleted with backups",
                        DeletionMode::Permanent => "Permanently deleted",
                    };
                    self.checked.clear();
                    self.reload()?;
                    self.message = Some(format!("{mode}: {} session(s).", report.plans.len()));
                }
            }
            Err(err) => {
                self.message = Some(format!("Delete failed: {err:#}"));
            }
        }
        self.deletion_mode = DeletionMode::Recoverable;
        self.pending_plans.clear();
        self.show_message();
        Ok(())
    }

    fn move_selection(&mut self, delta: isize) {
        if self.filtered.is_empty() {
            self.selected = 0;
            self.list_state.select(None);
            return;
        }
        let max = self.filtered.len() - 1;
        let next = if delta < 0 {
            self.selected.saturating_sub(delta.unsigned_abs())
        } else {
            self.selected.saturating_add(delta as usize).min(max)
        };
        self.select(next);
    }

    fn select(&mut self, index: usize) {
        if self.filtered.is_empty() {
            self.selected = 0;
            self.list_state.select(None);
            return;
        }
        self.selected = index.min(self.filtered.len() - 1);
        self.list_state.select(Some(self.selected));
    }

    fn toggle_current(&mut self) {
        let Some(session_id) = self.current_session().map(|session| session.id.clone()) else {
            return;
        };
        if self.checked.contains(&session_id) {
            self.checked.remove(&session_id);
        } else {
            self.checked.insert(session_id);
        }
    }

    fn prepare_delete(&mut self) -> Result<()> {
        if self.checked.is_empty() {
            if let Some(session_id) = self.current_session().map(|session| session.id.clone()) {
                self.checked.insert(session_id);
            }
        }
        if self.checked.is_empty() {
            self.message = Some("No session selected.".to_string());
            self.show_message();
            return Ok(());
        }
        let ids = self.checked.iter().cloned().collect::<Vec<_>>();
        match build_delete_plans(&self.store, &ids) {
            Ok(plans) => {
                self.pending_plans = plans;
                self.mode = Mode::ConfirmDelete;
            }
            Err(err) => {
                self.message = Some(format!("Could not build delete plan: {err:#}"));
                self.show_message();
            }
        }
        Ok(())
    }

    fn show_message(&mut self) {
        self.message_started_at = Some(Instant::now());
        self.mode = Mode::Message;
    }

    fn clear_message(&mut self) {
        self.message = None;
        self.message_started_at = None;
        self.mode = Mode::Normal;
    }

    fn dismiss_expired_message(&mut self) {
        if self.mode == Mode::Message
            && self
                .message_started_at
                .is_some_and(|started_at| started_at.elapsed() >= Duration::from_secs(3))
        {
            self.clear_message();
        }
    }

    fn reload(&mut self) -> Result<()> {
        self.sessions = self.store.list_sessions(self.include_archived)?;
        self.checked
            .retain(|id| self.sessions.iter().any(|session| session.id == *id));
        self.apply_filter();
        Ok(())
    }

    fn apply_filter(&mut self) {
        let needle = self.search.to_lowercase();
        self.filtered = self
            .sessions
            .iter()
            .enumerate()
            .filter_map(|(index, session)| {
                if needle.is_empty()
                    || session.id.to_lowercase().contains(&needle)
                    || session.title.to_lowercase().contains(&needle)
                    || session.cwd.to_lowercase().contains(&needle)
                    || session.first_user_message.to_lowercase().contains(&needle)
                {
                    Some(index)
                } else {
                    None
                }
            })
            .collect();
        self.select(self.selected.min(self.filtered.len().saturating_sub(1)));
    }

    fn current_session(&self) -> Option<&SessionRecord> {
        self.filtered
            .get(self.selected)
            .and_then(|index| self.sessions.get(*index))
    }

    fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let vertical = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(5), Constraint::Length(2)])
            .split(area);

        self.draw_header(frame, vertical[0]);

        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(56), Constraint::Percentage(44)])
            .split(vertical[1]);
        self.draw_list(frame, body[0]);
        self.draw_preview(frame, body[1]);
        self.draw_footer(frame, vertical[2]);

        match self.mode {
            Mode::ConfirmDelete => self.draw_confirm(frame, area),
            Mode::ConfirmPermanentDelete => self.draw_permanent_confirm(frame, area),
            Mode::Message => self.draw_message(frame, area),
            Mode::Normal | Mode::Search => {}
        }
    }

    fn draw_header(&self, frame: &mut Frame, area: Rect) {
        let title = if self.mode == Mode::Search {
            format!("Search: {}", self.search)
        } else if self.search.is_empty() {
            "Codex History Cleaner".to_string()
        } else {
            format!("Codex History Cleaner  filter: {}", self.search)
        };
        let paragraph = Paragraph::new(title)
            .style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))
            .block(Block::default().borders(Borders::ALL));
        frame.render_widget(paragraph, area);
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect) {
        let items = self
            .filtered
            .iter()
            .filter_map(|index| self.sessions.get(*index))
            .map(|session| {
                let checked = if self.checked.contains(&session.id) {
                    "[x]"
                } else {
                    "[ ]"
                };
                let updated = session
                    .updated_at_ms
                    .and_then(format_timestamp)
                    .unwrap_or_else(|| "unknown".to_string());
                let archived = if session.archived { " archived" } else { "" };
                let title = session.title.replace('\n', " ");
                ListItem::new(Line::from(vec![
                    Span::styled(checked, Style::default().fg(Color::Yellow)),
                    Span::raw(" "),
                    Span::styled(short_id(&session.id), Style::default().fg(Color::Blue)),
                    Span::raw(" "),
                    Span::raw(updated),
                    Span::styled(archived, Style::default().fg(Color::DarkGray)),
                    Span::raw(" "),
                    Span::raw(title),
                ]))
            })
            .collect::<Vec<_>>();
        let list = List::new(items)
            .block(Block::default().title("Sessions").borders(Borders::ALL))
            .highlight_style(Style::default().bg(Color::DarkGray).add_modifier(Modifier::BOLD))
            .highlight_symbol("> ");
        frame.render_stateful_widget(list, area, &mut self.list_state);

        let mut scrollbar = ScrollbarState::new(self.filtered.len()).position(self.selected);
        frame.render_stateful_widget(
            Scrollbar::default().orientation(ScrollbarOrientation::VerticalRight),
            area,
            &mut scrollbar,
        );
    }

    fn draw_preview(&self, frame: &mut Frame, area: Rect) {
        let text = if let Some(session) = self.current_session() {
            vec![
                Line::from(vec![
                    Span::styled("Title: ", Style::default().add_modifier(Modifier::BOLD)),
                    Span::raw(&session.title),
                ]),
                Line::from(vec![
                    Span::styled("ID: ", Style::default().add_modifier(Modifier::BOLD)),
                    Span::raw(&session.id),
                ]),
                Line::from(vec![
                    Span::styled("CWD: ", Style::default().add_modifier(Modifier::BOLD)),
                    Span::raw(&session.cwd),
                ]),
                Line::from(vec![
                    Span::styled("Rollout: ", Style::default().add_modifier(Modifier::BOLD)),
                    Span::raw(session.rollout_path.display().to_string()),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "First user message",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from(session.first_user_message.clone()),
            ]
        } else {
            vec![Line::from("No matching sessions.")]
        };
        let paragraph = Paragraph::new(text)
            .block(Block::default().title("Preview").borders(Borders::ALL))
            .wrap(Wrap { trim: false });
        frame.render_widget(paragraph, area);
    }

    fn draw_footer(&self, frame: &mut Frame, area: Rect) {
        let text = match self.mode {
            Mode::Search => "type to search, Enter/Esc finish",
            Mode::ConfirmDelete => "Enter/b backup delete, p permanent delete, n/Esc cancel",
            Mode::ConfirmPermanentDelete => "Shift+P permanently delete, n/Esc go back",
            Mode::Message => "press any key or wait 3s",
            Mode::Normal => {
                if self.dry_run {
                    "DRY RUN  j/k move  Space select  / search  x preview  r refresh  q quit"
                } else {
                    "j/k move  Space select  / search  x delete  r refresh  q quit"
                }
            }
        };
        let selected = format!("{} shown, {} selected", self.filtered.len(), self.checked.len());
        let line = Line::from(vec![Span::raw(text), Span::raw("  |  "), Span::raw(selected)]);
        frame.render_widget(Paragraph::new(line), area);
    }

    fn draw_confirm(&self, frame: &mut Frame, area: Rect) {
        let popup = centered_rect(70, 60, area);
        frame.render_widget(Clear, popup);
        let mut lines = vec![
            Line::from(Span::styled(
                "Confirm delete",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )),
            Line::from(if self.dry_run {
                "Mode: dry run; no files or SQLite rows will be changed"
            } else {
                "Mode: move files to ~/.codex-history-cleaner/trash before removing SQLite/index records"
            }),
            Line::from(""),
        ];
        for plan in &self.pending_plans {
            lines.push(Line::from(format_plan(plan)));
            for table in &plan.sqlite_tables {
                lines.push(Line::from(format!(
                    "  sqlite {}: {} row(s)",
                    table.table, table.rows
                )));
            }
        }
        lines.push(Line::from(""));
        lines.push(Line::from("Press Enter/b for recoverable delete with backups."));
        lines.push(Line::from("Press p to choose permanent delete, n/Esc to cancel."));
        let paragraph = Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL))
            .wrap(Wrap { trim: false });
        frame.render_widget(paragraph, popup);
    }

    fn draw_permanent_confirm(&self, frame: &mut Frame, area: Rect) {
        let popup = centered_rect(70, 45, area);
        frame.render_widget(Clear, popup);
        let lines = vec![
            Line::from(Span::styled(
                "Permanent delete",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )),
            Line::from("This will remove rollout JSONL and shell snapshots without a backup."),
            Line::from("SQLite rows and session_index.jsonl entries will also be removed."),
            Line::from(""),
            Line::from(format!("Selected sessions: {}", self.checked.len())),
            Line::from(""),
            Line::from("Press Shift+P to permanently delete, n/Esc to go back."),
        ];
        let paragraph = Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL))
            .wrap(Wrap { trim: false });
        frame.render_widget(paragraph, popup);
    }

    fn draw_message(&self, frame: &mut Frame, area: Rect) {
        let popup = centered_rect(60, 30, area);
        frame.render_widget(Clear, popup);
        let paragraph = Paragraph::new(self.message.clone().unwrap_or_default())
            .block(Block::default().title("Message").borders(Borders::ALL))
            .wrap(Wrap { trim: false });
        frame.render_widget(paragraph, popup);
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1]);
    horizontal[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_matches_title_cwd_id_and_message() {
        let store = CodexStore::new("/tmp/unused");
        let sessions = vec![SessionRecord {
            id: "abc-123".to_string(),
            title: "整理演示文稿".to_string(),
            created_at_ms: Some(1),
            updated_at_ms: Some(2),
            cwd: "/tmp/deck".to_string(),
            rollout_path: "/tmp/session.jsonl".into(),
            archived: false,
            first_user_message: "main.pdf".to_string(),
        }];
        let mut app = App::new(store, sessions, false, false);
        app.search = "pdf".to_string();
        app.apply_filter();
        assert_eq!(app.filtered, vec![0]);
        app.search = "missing".to_string();
        app.apply_filter();
        assert!(app.filtered.is_empty());
    }
}
