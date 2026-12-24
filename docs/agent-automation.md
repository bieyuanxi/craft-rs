# craft-rs-agent GitHub 自动化

本仓库通过 GitHub App **`craft-rs-agent`**（bot 登录名 `craft-rs-agent[bot]`）和 GitHub Actions 自托管 Runner，实现：

- 在 PR 评论中 `@craft-rs-agent` 触发指定物理机器上的检查、性能基准或本地 OpenCode agent 任务；
- 多平台任务由对应机器的 self-hosted runner 执行，结果由 bot 评论回 PR 并上传构建/基准产物；
- bot 使用 GitHub App installation token（每次任务自动签发），不使用个人账号或长期 PAT。

## GitHub App 配置

| 项 | 值 |
| --- | --- |
| App slug / bot | `craft-rs-agent` / `craft-rs-agent[bot]` |
| App ID | `6374933` |
| 安装范围 | 仅 `bieyuanxi/craft-rs` |
| 权限 | `contents: read`、`issues: write`、`pull_requests: write`、`checks: write`、`metadata: read` |
| Webhook | 暂未启用（当前由 Actions `issue_comment` 事件驱动） |

仓库 Secrets：

- `CRAFT_AGENT_APP_ID`：`6374933`
- `CRAFT_AGENT_PRIVATE_KEY`：GitHub App 私钥 PEM

本地凭据默认在 `~/.config/craft-rs-agent/github-app/`（权限 `600`）；不要提交到仓库或放进任务日志。

## 评论区命令

仅仓库 `OWNER` / `MEMBER` / `COLLABORATOR` 可触发，且仅支持 **同仓库分支** 的 PR（避免 fork PR 代码在自托管机器执行）。

```text
@craft-rs-agent help
@craft-rs-agent check <macos|windows|all>
@craft-rs-agent perf <macos|windows|all>
@craft-rs-agent agent <macos|windows|linux> <提示词>
@craft-rs-agent reset <macos|windows|all>
```

| 命令 | 行为 |
| --- | --- |
| `help` | bot 回复命令帮助 |
| `check` | 在目标机器检出 PR head，运行 `cargo test --offline --workspace`、`python3 scripts/perf_records.py check`（Windows 自动回退 `python`）与 `git diff --check`，回评状态与日志末尾 |
| `perf` | 在目标机器运行无头性能基准（200 tick，10k/100k/300k/500k，`--expect-hash` 校验），上传 `target/perf-bench` artifact，回评关键指标表与阈值结果 |
| `agent` | 在目标机器 PR 检出目录运行 `opencode run --format json --session <PR+机器会话ID> --auto "<提示词>"`；只把最终文本回答作为 bot 评论回复（不贴工具日志/执行日志/思维链），不自动 commit/push |
| `reset` | 删除对应机器上本 PR 的 OpenCode 持久会话，清空后续 agent 上下文 |

`all` 当前展开为 `macos` + `windows`。有效命令被受理时，bot 会给触发评论添加一个 👀（eyes）表情作为受理反馈，不再发送额外的受理文字评论；任务处理完成并回复后，该受理表情会被自动移除。`check` / `perf` 完成后回复摘要评论与 Actions 运行链接，`agent` 只回复最终回答正文，`reset` 回复简短确认。

### Bot 身份

`agent` 命令执行 `opencode` 时会注入 `craft-rs-agent[bot]` 的 GitHub App installation token：

- 设置 `GH_TOKEN` / `GITHUB_TOKEN` 为本次任务的 App token，并隔离 `GH_CONFIG_DIR`，因此 `gh pr create`、`gh issue comment`、`gh api` 等命令均以 `craft-rs-agent[bot]` 身份执行，不再使用 runner 机器上登录的个人 `gh` 账号；
- 设置 `GIT_AUTHOR_*` / `GIT_COMMITTER_*` 为 `craft-rs-agent[bot]`（`373056693+craft-rs-agent[bot]@users.noreply.github.com`），agent 创建的提交也归属 bot；
- 当前 GitHub App 的 `contents` 权限为只读，agent 推送分支仍沿用 runner 已有的 git 凭据；通过 `gh` 创建的 PR、发布的评论均为 `craft-rs-agent[bot]` 身份。若需要 bot 也能通过 HTTPS 推送分支或直接合并 PR，请将 GitHub App 的 `Contents` 权限调整为 `Read and write`。

### Agent 会话上下文

`agent` 命令使用确定性会话 ID：`ses-craft-rs-pr-<PR号>-<机器>`（`workflow_dispatch` 为 `ses-craft-rs-manual-<机器>`），并持久化在对应 runner 所在机器的 OpenCode 数据库（`~/.local/share/opencode/opencode.db`）。因此：

- 同一个 PR、同一台机器上的后续 `@craft-rs-agent agent ...` 评论会延续之前的对话上下文，可引用前一问的结论与修改；
- `agent` 评论只包含最终回答文本（从 `opencode --format json` 的 assistant `text` 事件提取最后一个回答消息），不会把工具调用日志、执行日志或思维链贴到评论区；
- 不同 PR 的会话相互隔离；不同机器（`macos` / `windows`）使用各自独立会话，不会自动同步上下文；
- 会话上下文不会与你在本机 TUI 或其他 OpenCode 客户端的会话共享；
- 评论 `@craft-rs-agent reset <机器>` 可清空该 PR 在该机器上的会话，重新开始；
- 重装 runner、清理 OpenCode 数据目录或更换机器后会话会丢失；需要跨机器/跨客户端的长期记忆应写入仓库文档或使用中央 OpenCode 服务方案。

也可以手动触发（无需评论）：

```bash
gh workflow run craft-rs-agent.yml -f command=check -f machine=macos
gh workflow run craft-rs-agent.yml -f command=perf -f machine=windows
gh workflow run craft-rs-agent.yml -f command=agent -f machine=macos -f prompt="检查 tests 失败原因"
```

## 自托管 Runner 约定

每台参与机器需要安装一个 GitHub Actions self-hosted runner，并带上统一定制标签：

| 平台 | Runner 标签（`--labels`） | 工作流匹配标签 |
| --- | --- | --- |
| macOS | `craft-rs,mac`（可再加 `m4`） | `self-hosted` + `craft-rs` + `mac` |
| Windows | `craft-rs,win` | `self-hosted` + `craft-rs` + `win` |
| Linux | `craft-rs,linux` | `self-hosted` + `craft-rs` + `linux` |

runner 需保证以下命令在非交互 PATH 中可用：

- `cargo` / `rustc`（项目依赖可离线构建：`cargo test --offline`）
- `git`
- `python3`（Linux/macOS；Windows 可为 `python`）
- `opencode`（仅 `agent` 命令需要；已登录配置好模型）
- `pwsh` / `powershell`（仅 Windows `check`/`perf` 需要）

### macOS 安装示例

```bash
# 1. 获取最新 runner 并解压到独立目录
mkdir -p ~/actions-runner-craft-rs && cd ~/actions-runner-craft-rs
# 从 https://github.com/actions/runner/releases 下载 actions-runner-osx-arm64-<version>.tar.gz 后：
tar xzf ../actions-runner-osx-arm64-*.tar.gz

# 2. 生成一次性注册 token（仓库管理员）
TOKEN=$(gh api -X POST repos/bieyuanxi/craft-rs/actions/runners/registration-token --jq .token)

# 3. 配置 runner（自带 self-hosted/macOS/ARM64 标签，另加自定义标签）
./config.sh --unattended \
  --url https://github.com/bieyuanxi/craft-rs \
  --token "$TOKEN" \
  --name mac-m4 \
  --labels craft-rs,mac,m4 \
  --work _work

# 4. 注册为当前用户后台服务并启动
./svc.sh install
./svc.sh start
./svc.sh status
```

若通过 launchd/后台服务启动后找不到 Homebrew/Cargo 路径，可在 runner 根目录创建 `.env`（启动时加载），例如：

```dotenv
PATH=/Users/<you>/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin
```

修改 `.env` 后重启服务：`./svc.sh stop && ./svc.sh start`。

### 可选：缓存 action 加速

runner 默认会在每个 job 开始时清空 `_work/_actions` 并重新下载 workflow 引用的 action。可以在 runner 机器上预填充本地缓存，并在 runner 根目录 `.env` 中启用（macOS / Linux）：

```bash
scripts/prepare_runner_action_cache.sh "$HOME/actions-runner-craft-rs/_action-cache"
```

```dotenv
ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE=/Users/<you>/actions-runner-craft-rs/_action-cache
ACTIONS_RUNNER_SYMLINK_CACHED_ACTIONS=true
```

重启 runner 服务后，后续 job 会直接软链已解包的 action。workflow 中 action 的固定版本变更后，重新执行一次 `prepare_runner_action_cache.sh` 即可。

### Windows 安装示例（PowerShell）

```powershell
# 1. 解压 actions-runner-win-x64-<version>.zip 到例如 C:\actions-runner-craft-rs
cd C:\actions-runner-craft-rs

# 2. 管理员/仓库管理员生成注册 token（GitHub CLI 已登录）
$token = gh api -X POST repos/bieyuanxi/craft-rs/actions/runners/registration-token --jq .token

# 3. 配置 runner（自带 self-hosted/Windows/X64 标签，另加自定义标签）
.\config.cmd --unattended `
  --url https://github.com/bieyuanxi/craft-rs `
  --token $token `
  --name win-rtx3060 `
  --labels craft-rs,win `
  --work _work

# 4. 安装并启动后台服务（Windows 下需管理员 PowerShell）
.\svc.cmd install
.\svc.cmd start
.\svc.cmd status
```

Windows 机器需将 `cargo`、`python`（或 `python3`）、`opencode`（若使用 agent 命令）加入系统/服务账号 PATH。若 GUI 性能采样无法在服务会话中运行，`perf` 命令当前固定使用 `-SkipGui` 的无头口径。

### 其他机器

在对应机器上做同样的 runner 注册，仅需替换 `--name` 与 `--labels`（Linux 使用 `craft-rs,linux`）。runner 运行后可在仓库 Settings → Actions → Runners 查看在线状态。

## 安全与限制

- `issue_comment` 触发时，`parse` 与 `cleanup` job 运行在带 `self-hosted, craft-rs` 标签的 runner（任意在线 runner 均可）；`parse` 的 job 级 `if` 只允许受信作者（`OWNER` / `MEMBER` / `COLLABORATOR`）的 PR 评论触发，且解析阶段不 checkout PR 代码，通过作者权限与同仓库 PR 检查后才会在目标机器执行任务。
- 自托管 runner 会执行 PR 代码和 `opencode run --auto`；不要把它开放给不受信任的用户或 fork PR 的自动触发。
- `agent` 命令可执行本地命令与修改工作区，但工作流不会自动 `git push`/创建提交；结果和 `git status` 只作为评论返回。
- `perf` 目前不会自动写入 `docs/perf/records/`，需要人工按 `docs/perf/README.md` 规范归档。
- GitHub App 私钥只保存在仓库 Secrets 与本机受保护配置目录；更换密钥后同步更新 `CRAFT_AGENT_PRIVATE_KEY`。
