# Neovim 配置调试与插件端到端验证实施记录

日期：2026-12-15。对应计划 `docs/plans/2026-12-15-1354-feat-agent-nvim-e2e-workflow-plan.md`。
本文件记录 U0–U7 的实测证据、未验项与 R1–R22 对应关系。

## U0 发布阻塞项复检

| 项 | 复检结论 | 证据 |
| --- | --- | --- |
| F01 暂存写入可能覆盖清单外文件 | 已解决 | `src/skills/install.rs` 使用 `tempfile_in` 独占创建随机暂存文件，`Create` 走 `persist_noclobber`，仅授权的 `Replace` 允许覆盖；`check_parents` 拒绝符号链接/非目录；`create_never_overwrites_a_target_that_appeared_after_plan`、`create_refuses_a_link_that_appeared_after_plan`、`authorized_replace_swaps_the_link_entry_without_following_it` 全部通过（`cargo test --offline --test skills_install`：8 passed）。 |
| F02 两个 Lua Skill 的分发依据 | 已有可核验记录，不阻塞本计划 | `docs/skills/scenarios.md` 记录了来源（维护者提交 `8624d92`）、作者与仓库 `LICENSE` 归属，并注明了 `Cargo.toml` 的 MIT 元数据与 LICENSE 文件的差异需要在 crate 发布前协调。该元数据差异不属于本计划实施范围，保留为发布前待办。 |

U0 结论：两个 P0 均未阻塞本计划，继续实施。当前工作树基线为 `3fb9992`，未发现未提交改动覆盖审查范围；计划文件本身为未跟踪文档。

## UI 可行性探针（U4 Tier 2）

在 headless Neovim 0.13.0-dev 上用原始 msgpack-rpc 调用 `nvim_ui_attach(80, 24, { ext_linegrid = true })` 并在 `nvim_command` 后读取 `redraw` 通知：收到 `grid_resize` 与 `grid_line`，能够从 cell 数据还原屏幕文本（例如 `PROBE-TEXT`）。结论：**通过**，因此实现 `screen` 步骤（`nvim_ui_attach` + `grid_line` 主网格拼接，浮窗为独立 grid 不合成）。对应自动化测试 `test_complete_extmarks_statusline_and_screen_probes` 断言 `SCREEN-TEXT` 出现在快照行中。

## 实现摘要

- U1 `src/server/debug/sandbox.rs`、`session.rs`、`tools.rs`：`seed_data_from`/`data_dirs` 数据带入与清单、`allow_network` 默认断网（best-effort 代理与 `GIT_*` 边界，如实标注非安全边界）、启动超时 60000/180000 ms 与结构化失败字段（stage/log_tail/cleanup/pid/residual_pid）、`ttl_ms` 默认 900000 ms 及 `list` 的 `remaining_ms`/`expired`/`reclaimed`。
- U2 `sandbox.rs`、`reload.lua`、`replay.rs`、`tools.rs`：`custom.config_path` 可选生成最小入口；`plugin_source: copy|link`（link 标注隔离不成立）；`Step::Reload` 与 `debug_sandbox action=reload`，输出 `reloaded`/`skipped`/`errors`，setup 仅显式调用。
- U3 `src/server/debug/tests.rs`、`replay.rs`、`tools.rs`：`debug_run_tests` 与 `Step::Tests`，独立 `nvim --headless` 子进程复用沙箱 XDG/runtimepath；plenary/mini/裸 Lua 解析、结构计数、失败用例与输出片段、退出码冲突保守判失败、runner_missing、120000/600000 ms 预算与超时保留已完成用例、64 KiB 分页与完整报告落盘。
- U4 `observe.lua`、`replay.rs`、`neovim/client.rs`：`Step::Keys`（input/normal/insert，键名校验与回显）与 `window`/`complete`/`extmarks`/`statusline` 探针；`Step::Screen` 文本网格快照。
- U5 Skills：重写 `nvim-plugin-dev`，新增 `nvim-config-fix`，两个 safe-lua Skill 增加作用域说明；目录由八个更新为九个，所有入口携带 `references/connection-safety.md`。
- U6 文档：`docs/tools.md`、`docs/tools/debug_run_tests.md`、`docs/tools/debug_sandbox.md`、`docs/usage.md`、`README.md`、工具描述同步；新增文档参数/上限与 schema、常量交叉核对测试。

## 自动化验证

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 格式与静态检查 | `cargo fmt --all -- --check`、`cargo clippy --offline --all-targets --all-features -- -D warnings` | 通过，无警告 |
| 全量测试 | 清空代理变量后 `cargo test --offline --no-fail-fast` | 通过：175 lib、23 bin、3 catalog、12 CLI、8 install，共 221 通过，0 失败 |
| 无 Neovim 集成降级 | `cargo test --offline -- --skip=integration_tests` | 通过：128 lib + 23 + 3 + 12 + 8 通过，47 filtered，0 失败 |
| Lua Skill 契约 | `python3 tests/skills_lua.py` | 通过：11 checks passed |
| 分发一致性 | `CARGO_NET_OFFLINE=true bash scripts/check-skills-package.sh` | 通过：cargo package 清单、cargo 二进制离线 list/install 9 入口检查通过；`nix` 不存在，Nix 二进制标记为未验 |

新增关键测试：

- U1：`test_sandbox_seeds_host_data_and_reports_network_boundary`、`test_sandbox_without_data_dir_warns_about_missing_plugins`、`test_sandbox_offline_blocks_git_clone_with_evidence`、`test_sandbox_startup_timeout_reports_structured_failure`、`test_sandbox_ttl_list_remaining_renew_and_expire`。
- U2：`test_custom_without_config_path_loads_only_declared_plugin`、`test_link_vs_copy_reload_reads_changed_plugin`、`test_reload_reports_errors_clears_modules_and_replays_setup`。
- U3：`test_debug_run_tests_plenary_mini_and_step_tests`、`test_debug_run_tests_lua_runner_conflict_missing_runner_and_env`；`tests.rs` 单元测试覆盖解析与失败片段。
- U4：`test_keys_open_float_and_assertions_report_actual_values`、`test_keys_insert_normal_and_invalid_key_sequence`、`test_complete_extmarks_statusline_and_screen_probes`；`replay.rs` 单元测试覆盖 step_kind 与未知类型错误。
- U5/U6：`skills::catalog::tests::*`、`skills_only_name_existing_tools_and_parameters`、`required_skill_sections_are_present`、`debug_docs_parameters_and_limits_match_schema`。
- U7：`test_plugin_fix_loop_with_failing_tests_and_repeatability`（三轮“失败基线 → 修改 link 源 → reload → 再跑通过 → 清理”，无常驻进程/残留目录）。

## U7 端到端验收记录

### F1 配置问题修复（本机真实 lazy 配置）

- 配置来源：`$HOME/.config/nvim`，宿主数据目录：`$HOME/.local/share/nvim`（`lazy/` 下 6 个插件目录，`lazy-lock.json` 声明 6 个）。
- 轨迹（临时 stdio MCP 客户端调用 `target/debug/nvim-mcp --connect manual`，代理变量清空）：
  - `debug_sandbox action=plan mode=user_config`：`network_allowed=false`，`data_sources=[{"kind":"seed_copy",...}]`，`plugins.detected=6`，`plugins.missing=[]`，`startup_timeout_ms=60000`，`ttl_ms=900000`。
  - `action=create confirm_trusted=true`：`status=ready`，启动耗时实测约 0.51 s；`list` 返回 `remaining_ms=899998`。
  - `action=run`：`environment`、`plugin`、`messages` 三步均 `ok`；沙箱 `stdpath("config")` 与 `cwd` 位于 `/tmp/nvim-mcp-dbg-*`；plugin 探针看到 6 个插件（其中 `dashboard-nvim`、`lazy.nvim`、`nui.nvim`、`plenary.nvim`、`telescope.nvim`、`vim-better-default`，已加载/未加载状态可区分）。
  - `action=destroy`：`process_reaped=true`、`directory_removed=true`；随后 `action=list` 为空。
- 修复前后对照（仅修改配置副本 `/tmp/nvim-config-fix-*/nvim`，真实配置未写入）：
  - 候选修复：在副本 `init.lua` 追加 `vim.opt.shiftwidth = 7`。
  - 基线 `debug_reproduce_issue` 断言 `option.shiftwidth eq 7`：`verdict=fail`，actual `4`。
  - 修复副本同一断言：`verdict=pass`。
  - `debug_sandbox action=compare`：`agree=false`，唯一差异步骤 `differs=true`。
  - 校验真实配置内容不包含该修复行（`real_config_has_fix=False`）；两个实验均销毁且 `list` 为空。
- 未验项：本机配置只有 6 个插件，未覆盖 AE1 举例的 40 插件规模；未对真实配置做真实故障修复（仅用可控副本对照验证链路）。

### F2 插件开发迭代（link 与 copy）

- 自动化测试 `test_link_vs_copy_reload_reads_changed_plugin`：link 模式计划含 `isolation_not_guaranteed=true` 与“隔离不成立”风险；修改插件源码后 `reload` + `require` 读到 `v2`；copy 模式同样操作仍读到 `v1`，计划 `isolation_not_guaranteed=false`。
- 记录要求（修订号/差异摘要）已写入 `skills/nvim-plugin-dev/SKILL.md`。

### F3 测试失败定位与修复闭环

- `test_plugin_fix_loop_with_failing_tests_and_repeatability` 每轮：`debug_run_tests runner=plenary` 返回 1 失败、失败用例名 `reports the fixed version`、输出含 `v1`；修改 link 源为 `v2` → `reload` → 重跑返回 `counts.pass=1, fail=0, status=passed`。
- 测试运行器另覆盖：mini 解析、裸 Lua JSON 契约、非零退出冲突保守判失败、`runner_missing`、超时保留已完成用例、大输出分页与完整报告。

### F4 回归守卫

- 上述闭环连续执行三轮（link 模式），每轮后销毁；结束 `action=list` 为空、`private_dirs()` 不大于基线，无常驻沙箱进程或残留目录。
- 既有 27 个工具测试包含在全量 175 lib + 23 bin 测试中全部通过，未修改既有请求字段语义与错误码。

### 结尾清理检查

- 所有自动化测试与手动 F1 会话结束时 `debug_sandbox action=list` 均为空。

## R1–R22 对照

| 需求 | 结论 | 证据位置 |
| --- | --- | --- |
| R1 宿主插件带入与来源标注 | 完成 | `sandbox.rs` plan/launch；`test_sandbox_seeds_host_data_and_reports_network_boundary`；F1 真实配置 6 插件离线加载 |
| R2 默认断网与报告 | 完成 | `apply_network_boundary`；`test_sandbox_offline_blocks_git_clone_with_evidence`；plan/create `network_allowed`/`network_boundary` |
| R3 启动超时与失败详情 | 完成 | `SandboxError` stage/log_tail/cleanup/pid/residual_pid；`test_sandbox_startup_timeout_reports_structured_failure` |
| R4 存活可观察与续期 | 完成 | `session.rs` remaining_ms/expired/renew；`test_sandbox_ttl_list_remaining_renew_and_expire` |
| R5 创建预算与失败清理 | 完成 | Pending abort/Drop；超时/失败测试断言无目录与进程残留 |
| R6 custom 缺省入口 | 完成 | `GENERATED_CUSTOM_INIT`；`test_custom_without_config_path_loads_only_declared_plugin` |
| R7 copy/link 与隔离标注 | 完成 | `PluginSource`、`isolation_not_guaranteed`、计划风险“隔离不成立”；link/copy 对照测试 |
| R8 受控重载 | 完成 | `reload.lua`；`test_reload_reports_errors_clears_modules_and_replays_setup` |
| R9 重载可作步骤 | 完成 | `Step::Reload`；link 对照与 F3 闭环测试 |
| R10 测试入口与结构化结果 | 完成 | `debug/tests.rs`、`debug_run_tests`；`test_debug_run_tests_plenary_mini_and_step_tests` |
| R11 测试预算与超时保留 | 完成 | 120000/600000 ms；`test_debug_run_tests_lua_runner_conflict_missing_runner_and_env` 超时分支 |
| R12 独立子进程与环境 | 完成 | `run_tests` 复用 `test_args`/`envs`；env_check 断言 XDG 与 runtimepath |
| R13 分页与 64 KiB | 完成 | `paged_envelope`/`bound_records`；大输出测试断言首页失败名与报告文件 |
| R14 输入模拟 | 完成 | `Step::Keys` 三模式 + 校验 + 回显；`test_keys_*` |
| R15 可见结果断言 | 完成 | `observe.lua` window/complete/extmarks/statusline；探针测试 |
| R16 屏幕快照（探针后实现） | 完成（探针通过） | 上方探针记录；`Step::Screen` 与 `test_complete_extmarks_statusline_and_screen_probes`；文档声明仅主网格 |
| R17 兼容信封/默认值 | 完成 | 新增字段均 Option/#[serde(default)]；全量既有测试通过 |
| R18 既有 27 工具回归 | 完成 | 全量测试 175 lib + 23 bin 等全部通过 |
| R19 nvim-plugin-dev 重写 | 完成 | `skills/nvim-plugin-dev/SKILL.md`；目录测试 |
| R20 safe-lua 作用域说明 | 完成 | 两个 SKILL.md 的 `# Scope`；`required_skill_sections_are_present` |
| R21 nvim-config-fix | 完成 | `skills/nvim-config-fix/SKILL.md`；九入口安装/清单测试 |
| R22 文档同步 | 完成 | `docs/tools.md`、`docs/tools/debug_*.md`、`docs/usage.md`、`README.md`；`debug_docs_parameters_and_limits_match_schema` |

## 未验项

- Nix 构建与 Nix 二进制分发检查未执行（环境无 `nix`）。
- `pre-commit`/`markdownlint-cli2` 未安装，未运行仓库 pre-commit 钩子集；代码格式已由 `cargo fmt` 覆盖，文档按现有风格人工核对。
- 不做 Windows 实机验证；不改图像级截图。
- 真实 40 插件规模 lazy 配置未在本机出现（本机为 6 插件）；40 插件场景仅由数据带入逻辑与夹具测试覆盖。
