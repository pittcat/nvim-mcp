# Neovim 与 Agent 协作计划：真实客户端验收报告

日期：2026-12-16
计划：`docs/plans/2026-12-16-1802-feat-neovim-agent-collaboration-plan.md`
产物：`nvim-mcp 0.7.2`，源码修订 `d520f83`（实机安装后 `--version` 报告该 commit）。

## 验证环境

| 组件 | 版本 / 配置 |
| --- | --- |
| nvim-mcp | `0.7.2`, `sha:"d520f8349fde12ef76c43f9d9266f526a8e3aca4"`，由 `cargo install --path . --force --locked` 安装到 `~/.cargo/bin/nvim-mcp` |
| Neovim | `NVIM v0.13.0-dev-ac8459a`，`-u NONE` 加载仓库插件，tmux TUI，120x35 |
| Claude Code | `2.1.348`，当前 `opencode.ai/zen/go` 配置，实测模型 `deepseek-v4.1-flash[1m]` |
| Codex | `codex-cli 0.177.4`，隔离 `CODEX_HOME`，模型 `gpt-6.3-astra` |
| Skills | 最新二进制通过 `nvim-mcp skills install` 安装到项目 `.claude/skills` 与 `.agents/skills`（各 22 个文件，9 个入口） |
| 项目 | 临时 git 项目 `/tmp/nvim-mcp-acceptance/project`；另有 `/tmp/nvim-mcp-acceptance/decoy` 实例作为跨实例哨兵 |
| 实例 | 项目实例 PID `1749827`（连接 ID `ca10f79`，socket `/tmp/nvim-mcp.%tmp%nvim-mcp-acceptance%project.1749827.sock`）；decoy 实例 PID `1749841` |

Claude Code 原始配置在验证过程中更新为新 API；最终 F1、F2、F3 全部使用更新后的配置重跑成功。客户端 stdout 的原始会话只保存在临时目录，本报告只保留脱敏后的工具序列、Neovim 状态、Hook 报告与 UI 截图。

## 结果总览

| 流程 | Claude Code | Codex |
| --- | --- | --- |
| F1 保焦点定位 Quickfix | 通过 | 通过 |
| F2 审查发现发布到 Quickfix + review marks | 通过（先只读报告，再授权发布） | 通过（先只读报告，再授权发布） |
| F3 外部编辑 Hook 同步 / 冲突保护 | 通过 | 通过 |
| 手动回退 `nvim-mcp open` | 唯一实例成功；同项目双实例返回 `ambiguous_instance` 且状态未变 | 同左 |

### F1：保焦点展示 Quickfix 位置

两个客户端都在自然语言提示下自动选择 `nvim-mcp` / `nvim-context` 技能，核验项目实例 PID、connection ID、generation，读取 Quickfix 第一条错误（`service.lua:7:3`，`compiler errors`，`list_id=1`），用带 `changedtick` 的 `expected` 调用 `navigate(mode="show", center=true)`，随后读回第 7 行。

- 调用前后活动窗口都保持终端窗口 `1001`，`focus_preserved=true`。
- 代码窗口复用窗口 `1000`，光标从 `[1,0]` 变为 `[7,2]`（零基），未修改缓冲区，未保存文件。
- decoy 实例 PID `1749841` 的光标、窗口和缓冲区保持不变。
- 关键工具序列：`list_instances` → `connection_status` → `get_quickfix` → `get_context` / `read` → `navigate` → `read`（Claude 另用 `Skill`/`ToolSearch`；Codex 另用 `resolve_instance`、`inspect_instance`，并读取 `nvim-tools://`、`nvim-buffers://` 资源）。

### F2：审查发现发布到 Quickfix 与 review_marks

两个客户端都执行两轮：第一轮只读审查并报告发现，确认 Quickfix 仍为原 `compiler errors`（`list_id=1`）；第二轮在用户明确要求发布后调用 `publish_findings` 并传 `review_marks: true`。

- Claude 发布列表 `service.lua 审查发现`（`list_id=2`，2 条）；Codex 发布列表 `service.lua 代码审查`（`list_id=3`，2 条）。
- 发布后 Quickfix 条目均有效，光标/焦点仍在终端窗口 `1001`，没有打开 Quickfix 窗口，`service.lua` 源文件哈希未变、buffer `modified=false`。
- review marks：Claude 创建批次 `1` 两个 mark；Codex 创建批次 `2` 两个 mark（工具回读 `review_marks action=list` 返回 2 条），显示在 `service.lua` 第 8、14 行。
- 执行 `:colder` 可回到原 `compiler errors` 列表；`:cnewer` 回到审查列表。窗口与焦点保持不变。

### F3：外部编辑 Hook 与冲突保护

在两个客户端中分别通过真实编辑工具修改两个已加载缓冲区：

- `sync.lua`：干净缓冲区，磁盘从 `return 1` 改为 `return 2`。
- `conflict.lua`：缓冲区含未保存内容 `-- UNSAVED-LOCAL-WORK`，磁盘追加 `-- AGENT-EDIT`。

Hook 配置来自 `nvim-mcp setup` 的文档片段（Claude `PostToolUse: Edit|Write`，Codex `PostToolUse: apply_patch`），均带 `--marks` 选项：

- Claude 使用 `Edit` 工具触发两次 `PostToolUse`：`sync.lua` 返回 `status: refreshed`，`conflict.lua` 返回 `status: conflict`，原因 `buffer has unsaved changes; text and modified flag were preserved`。
- Codex 使用 `apply_patch` 触发一次 `PostToolUse`，逐文件结果与 Claude 相同：`sync` refreshed，`conflict` conflict。
- 同步后 `sync.lua` 的 buffer 文本为 `return 2`（`modified=false`）；`conflict.lua` 的 buffer 文本仍为原内容 + `-- UNSAVED-LOCAL-WORK`，`modified=true`，未被磁盘内容覆盖。
- Hook 为 `sync.lua` 创建了 attribution 为 `agent` 的 reviewed mark（Claude 批次 3、Codex 批次 4，各 1 个）。
- 输入焦点全程保持在终端窗口。

### 手动回退与实例歧义

- 唯一实例下执行 `nvim-mcp open --project /tmp/nvim-mcp-acceptance/project sync.lua` 返回 `status: shown`、`focus_preserved: true`，退出码 0。
- 在同一项目启动第二个 Neovim 后再执行相同命令，返回 `status: ambiguous_instance`，退出码 1，未修改任一实例的窗口、光标或缓冲区。

### 订阅能力与回退路径

真实客户端会话中未观察到 `resources/subscribe` 调用；Codex 实际使用了 `list_mcp_resources` 与 `read_mcp_resource`（`nvim-tools://`、`nvim-buffers://`）读取资源。按 Skill 的契约，无订阅宿主直接按需读取资源/工具，不声称会持续收到通知；U6 订阅通知、HTTP 双会话隔离与进程替换由 `tests/resource_subscriptions.rs` 自动化覆盖。

## 证据文件

截图来自真实 Neovim tmux TUI 的 `capture-pane`，PNG 由该终端输出渲染；同目录保留原始文本：

![Claude F1](assets/2026-12-16-nvim-agent-collaboration/ui-claude-f1.png)
![Codex F1](assets/2026-12-16-nvim-agent-collaboration/ui-codex-f1.png)

![Claude F2](assets/2026-12-16-nvim-agent-collaboration/ui-claude-f2.png)
![Codex F2](assets/2026-12-16-nvim-agent-collaboration/ui-codex-f2.png)

![Claude F3](assets/2026-12-16-nvim-agent-collaboration/ui-claude-f3.png)
![Codex F3](assets/2026-12-16-nvim-agent-collaboration/ui-codex-f3.png)

- 脱敏工具轨迹：`assets/2026-12-16-nvim-agent-collaboration/traces/`
- Hook 逐文件结果：`assets/2026-12-16-nvim-agent-collaboration/hooks/`
- 调用前后 Neovim 状态：`assets/2026-12-16-nvim-agent-collaboration/state/`
- 原始终端文本：`assets/2026-12-16-nvim-agent-collaboration/ui-*.txt`

## 环境限制

- 本环境没有 `nix`，`scripts/check-skills-package.sh` 只能验证 Cargo 产物，Nix 产物仍按脚本输出标为未验证。
- `uvx pre-commit run --all-files` 已执行：yaml/toml 检查、cargo fmt、clippy、cargo check 通过；trailing-whitespace、end-of-file-fixer、StyLua 和 markdownlint-cli2 在本次变更之外的历史文件上报出既有问题（含既有文档的 MD013 行长），其自动修复已全部回退，未纳入本次提交。新增/修改文档按仓库既有约定在禁用 MD013 后单独运行 markdownlint-cli2。
