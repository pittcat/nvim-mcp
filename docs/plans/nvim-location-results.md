# 历史终端核验结果与证据（U01–U04）

- 执行日期：2026-12-16
- 实施仓库：nvim-mcp，调查点 `59d7f95c81d9a4b4701828a224a3f00002bd58ea`
- 本机 Neovim：0.13.0；Rust：1.99.1
- 修改范围：计划内新增/修改测试与本文档；另经用户明确授权，修复两条与本次计划无关的既有基线失败（`src/server/debug/sandbox.rs` 启动握手等待 `VimEnter`/提前退出，以及补齐 `src/testdata/debug/plugins/lazy-upstream/dummy/*` fixture 目录）。CLI、路由、Lua 配置、锁文件未改变。
- 结论：N01–N04 的测试内证据核对流程均已通过；现有工具能力缺口如实保留并单列，未用测试探针补齐 MCP 返回字段。

## 1. 六列证据记录（脱敏）

所有测试使用独立进程、临时目录、隔离 runtime/plugin 环境与各自 Unix socket；等待并回收子进程；不触碰当前用户会话。

| 输入变化 | 允许的访问 | 独立真值 | 现有工具输出 | 通过条件 | 不得宣称 |
| --- | --- | --- | --- | --- | --- |
| 主机不符 / 远端 scope / 路径相似 / 未登记事件地址 | 无 | 本地授权表不含该映射或地址 | 未调用；连接尝试计数 0，哨兵 socket 接受连接计数 0 | 调用与连接均为 0 | 已核对目标 |
| 完整输入（同项目两实例、同号 buffer、终端与普通文件） | 仅隔离环境白名单 | 独立 `nvim --server --remote-expr` 进程取得 PID、nonce、`buftype`、job 存活、job PID | `resolve_instance`、`list_buffers`（仅 `id`/`name`/`line_count`）、`connection_status` | 能核实的字段一致；MCP 缺字段单列为证据不足 | 缺证据仍命中 |
| 旧地址重用（退出旧实例后同地址启动替代实例） | 仅当前已授权查询 | 新旧 PID 与 nonce 独立记录 | 旧 `connection_id` 返回 `stale_connection` 或 `unknown_connection`；`connection_status` 计数 0 | 旧身份一律标失效；不自动切换到新对象 | 自动切换到新对象 |
| 缺字段、job 退出、超时或多候选 | 禁止追加探测其他目标 | 真实普通文件、已退出 job、无响应 socket 均被构造 | 证据不足 / 仅线索 / 已失效 / 超时错误 | 终止；窗口与 buffer 未变 | 查询成功即目标有效 |

## 2. 分单元结果

### U01 限制实例搜索范围（R-N01 / S-N01 / AT-N01）

- 测试文件：`tests/location_scope.rs`
- 入口：`cargo test --test location_scope -- --show-output`（5 passed，0 failed）
- UT01：空映射、远端 scope（含本地主机 + TCP 目标/PID）、路径前缀相似与项目组件相似、项目越界，逐项保留反例。
- AT-N01 / IT01：未授权主机、远端 PID、相似路径均在前置核对停止，连接尝试为空；不可达哨兵 socket 接受连接计数为 0；真实 Neovim + 真实 MCP 服务只枚举已批准本地实例，独立进程 `getpid()` 与 MCP 报告 PID 一致，查询后 `connection_status` 计数为 0。

### U02 消除同项目多实例歧义（R-N02 / S-N02 / AT-N02）

- 测试位置：`src/server/integration_tests.rs`（`discovery_queries` 模块）
- 入口：`./scripts/run-test.sh case_02 -- --show-output`（4 passed，0 failed）
- UT02：空条件被拒绝（`resolve_instance` 与 `inspect_instance`）、地址别名归并到同一实例且可按别名解析、跨 PID/target 冲突返回 `not_found` 而非选最近项。
- AT-N02 / IT02：两个独立 Neovim 进程共享项目与 buffer 号；按项目 + 文件先返回歧义且列出两个候选 PID；按目标地址 + 本地 PID 缩小后唯一，PID 与独立探针一致；冲突条件不选最近项；已固定连接在多次查询前后 `connection_id`、generation 状态与 `exec_lua` 实际 PID 未变；交换两个实例启动次序重复断言通过。

### U03 区分同号 buffer 与存活终端（R-N03 / S-N03 / AT-N03）

- 测试位置：`src/server/integration_tests.rs`
- 入口：`./scripts/run-test.sh case_03 -- --show-output`（5 passed，0 failed）
- UT03：零编号提示证据不足；普通文件为 `NotTerminal`；已退出 job 为 `DeadJob`；缺 nonce 或无已验证 job PID 的终端仅为 `ClueOnly`。
- AT-N03 / IT03：两个实例各有 1 号 buffer；目标实例另有真实 terminal buffer 与普通文件 buffer。`list_buffers` 仅返回原有三字段（`id`/`name`/`line_count`），序列化证据中 MCP 列与独立探针列分开保存，未用探针填补 MCP 字段；普通文件不能命中；仅能证明编号时明确为 `InsufficientEvidence`；完整 nonce + 存活 job + job PID 才为 `Verified`。目标实例终端在另一实例中不能核验。

### U04 拒绝复用已失效的实例绑定（R-N04 / S-N04 / AT-N04）

- 测试位置：`src/server/integration_tests.rs`
- 入口：`./scripts/run-test.sh case_04 -- --show-output`（4 passed，0 failed；两个 15 秒超时用例并行执行，整体约 15 秒）
- UT04：同一进程 nonce 变化使旧快照失效；旧连接在替代实例同地址启动后返回错误且 `connection_status` 为 0，`reconnect` 不静默绑定新实例；无响应 socket 触发独立探针 15 秒外部截止并判为未确认。
- AT-N04 / IT04：旧实例建立固定连接与历史快照；在枚举与核验之间退出并以同地址启动替代实例。旧绑定查询返回 `stale_connection`/`unknown_connection`，旧连接 ID 不在连接表；按旧 PID 冲突解析返回 `not_found`；按旧 PID 预期身份 `connect` 被拒绝，不自动重试到候选 B；替代实例查询前后 `win_getid()` 与 `bufnr()` 未变，buffer 列表未变；全程只执行只读连接、解析与元数据探测，无终端正文读取或输入操作；超时同样停止且窗口、buffer 未变。

## 3. 执行命令与计数

| 命令 | 结果 |
| --- | --- |
| `git rev-parse HEAD` | `59d7f95c81d9a4b4701828a224a3f00002bd58ea` |
| `cargo test --test location_scope` | 5 passed，0 failed |
| `./scripts/run-test.sh case_02 -- --show-output` | 4 passed，0 failed |
| `./scripts/run-test.sh case_03 -- --show-output` | 5 passed，0 failed |
| `./scripts/run-test.sh case_04 -- --show-output` | 4 passed，0 failed |
| `cargo fmt --all --check` | 通过 |
| `cargo check --workspace --all-targets` | 通过 |
| `cargo clippy --workspace --all-targets --all-features -- -D warnings` | 通过，无 warning |
| `UID=$(id -u) TMPDIR=/private/tmp SDKROOT=... ./scripts/run-test.sh` | 全量通过：lib 286 + bin 23 + instances_cli 14 + location_scope 5 + server_cli 6 + skills_catalog 3 + skills_cli 12 + skills_install 9 = 358 passed，0 failed，0 ignored |
| `cargo build --release --locked` | 成功，锁文件未变 |

## 4. 已知能力缺口与约束

- 现有 `list_buffers` 只返回 `id`、`name`、`line_count`，不含 `buftype`、job id/状态、job PID、实例 nonce；因此仅凭现有 MCP 输出不能核验存活终端，只能报告证据不足。本计划未修改生产接口。
- 独立探测使用本地 `nvim --server <socket> --remote-expr` 子进程，每次设置 15 秒外部截止；超时只终止并回收本次探测进程，不重试到其他候选。
- 本机 macOS 在子进程环境缺少 `UID` 时，原生 runtime 目录 socket 枚举会跳过所有 socket（所有者无法确认）。测试隔离环境显式传入 `UID`（由 `id -u` 取得）以保持生产代码不变；这是环境约束，不是产品行为变更。
- 经用户授权修复的两条既有基线失败：`test_sandbox_offline_blocks_git_clone_with_evidence`（Neovim 0.13 在 `--listen` 后即接受 RPC，握手改为等待 `vim.v.vim_did_enter` 为真或子进程提前退出）与 `test_debug_inspect_plugin_reads_real_lazy_nvim_tables`（补齐 `dummy/{loaded,false,missing,cached}` fixture 目录占位文件）。修复后全量测试无失败、无跳过。
- 真实产品跨仓联调、人工操作者交互与真实副本重跑按计划第 9 节留待用户安排。
