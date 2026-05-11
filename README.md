# Codex History Cleaner

A local macOS TUI for listing Codex history sessions and safely deleting selected sessions.

This project is intentionally small: it reads the local Codex data directory, shows sessions in a terminal UI, and backs up deleted session artifacts into a recoverable trash folder before removing Codex's own references.

## Status

Version `0.1.0` targets the local macOS Codex Desktop/CLI storage layout:

- `~/.codex/state_5.sqlite`
- `~/.codex/session_index.jsonl`
- `~/.codex/sessions/**/*.jsonl`
- `~/.codex/shell_snapshots/*.sh`

It does not support cloud history, remote deletion, Windows, Linux, or older Codex storage layouts yet.

## Install

### Quick install for M-series Macs

On M-series Macs, you can choose the quick install and use the prebuilt `macos-arm64` binary from the GitHub release page without building locally:

```bash
curl -L -o codex-history-cleaner-v0.1.0-macos-arm64.tar.gz \
  https://github.com/LeeeeTX/codex-history-cleaner/releases/download/v0.1.0/codex-history-cleaner-v0.1.0-macos-arm64.tar.gz
tar -xzf codex-history-cleaner-v0.1.0-macos-arm64.tar.gz
cd codex-history-cleaner-v0.1.0-macos-arm64/
./chc
```

To make both commands available from any directory:

```bash
mkdir -p ~/.local/bin
mv chc codex-history-cleaner ~/.local/bin/
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc
source ~/.zshrc
```

### Build from source

Prerequisite: install the Rust toolchain first.

```bash
brew install rust
```

From a local checkout:

```bash
cargo install --path .
```

If `~/.cargo/bin` is not in your shell `PATH`, either run the installer script:

```bash
./scripts/install.sh
source ~/.zshrc
```

Or add it manually:

```bash
echo 'export PATH="$HOME/.cargo/bin:$PATH"' >> ~/.zshrc
source ~/.zshrc
```

Or run directly:

```bash
cargo run --release
```

When publishing releases, build a macOS binary and attach it to the GitHub release page:

```bash
cargo build --release
```

## Usage

Open the TUI:

```bash
codex-history-cleaner
```

Short alias:

```bash
chc
```

Useful keys:

- `j` / `k`: move
- `Space`: select or unselect a session
- `/`: search title, id, cwd, or first user message
- `x`: delete selected sessions
- `r`: reload
- `q`: quit

When deleting in the TUI, recoverable deletion is the default. Press `Enter` or `b` to delete with backups. Press `p` to choose permanent deletion, then press `Shift+P` on the second confirmation screen.

List sessions:

```bash
codex-history-cleaner list
chc list
```

List only thread ids and titles:

```bash
codex-history-cleaner list --title
chc list --title
```

Preview a delete without mutating anything:

```bash
codex-history-cleaner delete <thread-id> --dry-run
chc delete <thread-id> --dry-run
```

Delete non-interactively:

```bash
codex-history-cleaner delete <thread-id>
chc delete <thread-id>
```

Permanently delete non-interactively:

```bash
codex-history-cleaner delete <thread-id> --no-backup --yes
chc delete <thread-id> --no-backup --yes
```

Use a custom Codex data directory:

```bash
codex-history-cleaner --codex-home /path/to/.codex list
```

Include archived sessions:

```bash
codex-history-cleaner --include-archived
```

## Deletion Model

By default, deletion is recoverable.

For each selected thread, the tool:

1. Builds a delete plan from `state_5.sqlite`.
2. Copies the rollout JSONL and shell snapshots to `~/.codex-history-cleaner/trash/<timestamp>/<thread-id>/`.
3. Writes `session_index.removed.jsonl` and `manifest.json` into the trash directory.
4. Rewrites `~/.codex/session_index.jsonl` without the selected thread id.
5. Deletes the row from `threads` with SQLite foreign keys enabled.
6. Explicitly removes related `thread_spawn_edges` rows, because that table currently has no foreign key constraint.
7. Removes the original rollout JSONL and shell snapshots after SQLite/index updates succeed.

Use `--no-backup` only when you are comfortable with permanent file removal. Non-interactive permanent deletion also requires `--yes`.

## Development

Run checks:

```bash
cargo fmt --check
cargo test
```

The tests build a temporary `.codex` directory and do not touch your real Codex history.

## Safety Notes

- `--dry-run` prints the planned changes and does not modify files or SQLite.
- The tool refuses to delete the currently running thread when `CODEX_THREAD_ID` is available.
- The project treats `state_5.sqlite.threads` as the source of truth. `session_index.jsonl` is cleaned as an auxiliary index.
