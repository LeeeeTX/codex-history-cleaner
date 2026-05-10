# Codex History Cleaner

一个 macOS 本地终端工具，用来查看 Codex 历史会话，并选择会话进行删除。

默认删除方式是可恢复删除：工具会先把会话文件备份到 `~/.codex-history-cleaner/trash/`，再清理 Codex 自己的索引和 SQLite 记录。你也可以选择永久删除，但需要额外确认。

## 当前支持范围

v0.1.0 只适配 macOS 本地 Codex Desktop/CLI 的数据结构：

- `~/.codex/state_5.sqlite`
- `~/.codex/session_index.jsonl`
- `~/.codex/sessions/**/*.jsonl`
- `~/.codex/shell_snapshots/*.sh`

暂不支持云端历史、远程删除、Windows/Linux 或更老版本的 Codex 存储结构。

## 安装

### M 系列 Mac 快速安装

如果你用的是 M 芯片 Mac，可以选择快速安装，直接下载 GitHub Release 里的 `macos-arm64` 预编译二进制，不需要本地 build：

```bash
curl -L -o codex-history-cleaner-v0.1.0-macos-arm64.tar.gz \
  https://github.com/LeeeeTX/codex-history-cleaner/releases/download/v0.1.0/codex-history-cleaner-v0.1.0-macos-arm64.tar.gz
tar -xzf codex-history-cleaner-v0.1.0-macos-arm64.tar.gz
./chc
```

如果想在任何目录都能使用 `chc` 和 `codex-history-cleaner`：

```bash
mkdir -p ~/.local/bin
mv chc codex-history-cleaner ~/.local/bin/
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc
source ~/.zshrc
```

### 从源码完整安装

先安装 Rust：

```bash
brew install rust
```

在项目目录安装：

```bash
cargo install --path .
```

如果安装后提示 `~/.cargo/bin` 不在 `PATH`，可以使用项目里的安装脚本：

```bash
./scripts/install.sh
source ~/.zshrc
```

也可以手动添加：

```bash
echo 'export PATH="$HOME/.cargo/bin:$PATH"' >> ~/.zshrc
source ~/.zshrc
```

也可以直接运行：

```bash
cargo run --release
```

## TUI 使用

启动交互界面：

```bash
codex-history-cleaner
```

也可以使用短命令：

```bash
chc
```

常用按键：

- `j` / `k`：上下移动
- `Space`：选择或取消选择当前会话
- `/`：搜索标题、会话 ID、工作目录或第一条用户消息
- `x`：删除选中的会话
- `r`：刷新列表
- `q`：退出

删除时有两个选项：

- `Enter` 或 `b`：可恢复删除，默认选项，会写入备份
- `p`：进入永久删除二次确认
- `Shift+P`：在第二个确认界面执行永久删除
- `n` 或 `Esc`：取消

## CLI 使用

列出会话：

```bash
codex-history-cleaner list
chc list
```

只输出 thread id 和标题：

```bash
codex-history-cleaner list --title
chc list --title
```

预览删除计划，不做任何修改：

```bash
codex-history-cleaner delete <thread-id> --dry-run
chc delete <thread-id> --dry-run
```

执行默认的可恢复删除：

```bash
codex-history-cleaner delete <thread-id>
chc delete <thread-id>
```

执行永久删除：

```bash
codex-history-cleaner delete <thread-id> --no-backup --yes
chc delete <thread-id> --no-backup --yes
```

读取自定义 Codex 数据目录：

```bash
codex-history-cleaner --codex-home /path/to/.codex list
```

显示 archived 会话：

```bash
codex-history-cleaner --include-archived
```

## 删除机制

工具以 `state_5.sqlite` 的 `threads` 表作为完整会话列表来源。`session_index.jsonl` 只是辅助索引，删除时会一并清理。

可恢复删除会执行：

1. 从 SQLite 和文件系统构建删除计划。
2. 将 rollout JSONL 和 shell snapshot 复制到 `~/.codex-history-cleaner/trash/<timestamp>/<thread-id>/`。
3. 在备份目录写入 `session_index.removed.jsonl` 和 `manifest.json`。
4. 重写 `~/.codex/session_index.jsonl`，移除目标 thread id。
5. 开启 SQLite foreign keys，删除 `threads` 行，让相关外键表级联清理。
6. 显式删除 `thread_spawn_edges` 中 parent/child 等于目标 id 的行。
7. SQLite 和索引更新成功后，删除原始 rollout JSONL 和 shell snapshot。

永久删除会跳过备份目录和 manifest，直接在确认后清理文件、索引和 SQLite 记录。

## 安全说明

- 默认是可恢复删除。
- `--dry-run` 只打印删除计划，不修改任何文件或数据库。
- 如果环境变量 `CODEX_THREAD_ID` 存在，工具会拒绝删除当前正在运行的会话。
- 非交互永久删除必须同时提供 `--no-backup --yes`。
- 测试只会创建临时 `.codex` 目录，不会触碰真实历史记录。

## 开发

格式检查：

```bash
cargo fmt --check
```

运行测试：

```bash
cargo test
```

当前测试覆盖：

- 会话列表排序和 archived 过滤
- 搜索过滤
- dry-run 不修改数据
- 可恢复删除会写入备份并清理索引/SQLite
- 永久删除不会写备份
- rollout 文件或 index 行缺失时仍可正确删除
- CLI 永久删除需要第二确认
