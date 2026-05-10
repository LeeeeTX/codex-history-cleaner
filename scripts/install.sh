#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cargo_bin="${CARGO_HOME:-"$HOME/.cargo"}/bin"
zshrc="$HOME/.zshrc"
marker="# Added by codex-history-cleaner"

cd "$project_dir"
cargo install --path .

if [[ ":$PATH:" != *":$cargo_bin:"* ]]; then
  if [[ ! -f "$zshrc" ]] || ! grep -Fq "$marker" "$zshrc"; then
    {
      printf '\n%s\n' "$marker"
      printf 'export PATH="%s:$PATH"\n' "$cargo_bin"
    } >> "$zshrc"
    printf 'Added %s to PATH in %s.\n' "$cargo_bin" "$zshrc"
  else
    printf '%s already contains the codex-history-cleaner PATH block.\n' "$zshrc"
  fi
  printf 'Run this now or open a new terminal:\n'
  printf '  source %s\n' "$zshrc"
else
  printf '%s is already in PATH.\n' "$cargo_bin"
fi

printf 'Installed codex-history-cleaner.\n'
