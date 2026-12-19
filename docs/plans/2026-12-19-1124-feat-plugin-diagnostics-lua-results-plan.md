---
title: "Neovim Plugin Diagnostics, Lua Results and Repair - Plan"
type: feat
date: 2026-12-19
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Neovim Plugin Diagnostics, Lua Results and Repair - Plan

## Goal Capsule

- **Objective** 用户能查明插件命令为何失败，知道当前实例实际使用的配置，并在授权修复后确认原功能是否恢复。
- **Means** 通过按症状加载的诊断指引、统一的 Lua 结果转换和有界的异步验证实现，见 KTD1–KTD5。
- **Authority** 用户授权限定实际操作范围。仓库 `AGENTS.md` 约束开发和交付，现有连接、现场授权及沙箱规则继续生效。R4 明确替换旧文档的默认格式承诺。
- **Execution** 一个 PR 内分三轮交付。实施者完成代码、内置 Skill、迁移说明与验证，维护者决定合并和发布版本。
- **Stop conditions** 实例身份不明、授权不足或上次副作用未确定时停止相关写入。验收只能使用隔离环境。

---

## Product Contract

### Summary

让 Agent 从插件报错定位到生效配置，直接读取结构化结果，并在授权范围内验证修复。三轮分别交付诊断指引、接口迁移和修复验证流程。

### Problem Frame

S2T.nvim 的 `backend_not_go` 指向插件自己的后端要求。内置 option 探针无法证明运行时值，默认 Debug 包装又掩盖了嵌套配置。此次排查还需要自行判断安装回调何时结束。把命令返回当作安装完成会误报成功，超时后重发则可能重复安装。

### Key Decisions

- **默认自动转换**。Governs R4, R5. (session-settled: user-approved — chosen over strict JSON by default: preserve successful results when conversion fails)
- **保留诊断与修复的权限边界**。Governs R2, R6, R7. (session-settled: user-approved — chosen over granting write access to diagnostic skills: keep inspection and sandbox verification safe)

### Requirements

**诊断与分发**

- R1. 常见静态排查只加载基础规则与相关症状资料，高级路径在操作前必须能找到完整限制。
- R2. 对同一已确认实例，先取原始消息，再追踪源码和配置覆盖顺序，仅在确认读取无副作用后查询必要字段。
- R3. 所有受影响 Skill 在单独安装、全量安装及升级后均可离开源码树使用。

**结果协议**

- R4. 省略格式与显式 `auto` 等价，优先返回原生 JSON，无法转换时保留 Debug 文本并标明原因。
- R5. 显式 `debug`、`json` 保持原行为，普通与受监控执行对同一次返回值采用相同的转换规则。

**修复与验证**

- R6. `nvim-debug` 只诊断，`nvim-config-fix` 只在副本验证并交付 diff，真实操作交给已获相应授权的宿主任务。
- R7. 修复后分别报告持久配置、目标实例生效值与原功能结果，失败时说明已恢复的内容和残留影响。
- R8. 区分 Lua 返回、插件回调和最终业务状态，结果未知时禁止自动重发写操作。

### Acceptance Examples

- AE1. Covers R1, R2. 同目录存在两个实例时先消除歧义。只对报错实例报告默认值、覆盖来源、实际后端及缺少的依赖，证据缺失标为 unknown。
- AE2. Covers R4, R5. 嵌套表可直接读到 `health.backend`。同一不可转换值在自动模式下附回退说明，在严格模式下返回转换错误。
- AE3. Covers R6, R7. 只授权修改配置时，报告运行时仍为旧值，不切换后端、不安装。完整授权时，以插件成功回调和实际安装状态验证恢复。
- AE4. Covers R8. 插件已经启动但回调超时，后续只查原执行或业务状态。即使迟到的回调成功，启动计数仍为一次。

### Success Criteria

以 `f6eb4eb` 为基线。`nvim-debug` 主文档 308 行，与 266 行共享安全文档及症状表合计 36,423 字节。主文档目标 80–120 行。用同一静态案例统计改后所有必读文件的 UTF-8 字节数，包含新增的插件状态指引，每个文件只计一次，总量须低于 36,423 字节。任何授权规则遗漏均阻止交付，不能靠缩行满足目标。

### Scope Boundaries

- 不新增插件状态或通用命令等待工具。插件 getter 的副作用与完成信号各异，出现多个插件共用的稳定接口后再评估。
- 不修改宿主 deferred tool 机制。支持批量发现时只建议按任务发现基础工具，保留逐个发现路径。
- 不改 S2T.nvim、不操作真实用户配置或安装外部扩展。报告只提供验收情境。
- 保留独立安装所需的共享文件副本。现场录制、断点、UI 和 SSH 只验证原有入口及规则可达性，不扩展功能。

---

## Planning Contract

### Repository Baseline

以 `f6eb4eb` 的代码和随包文档为准。以下能力已实现，本计划只扩展结果格式与插件排查流程。

- `54d2168`、`91b2f8d` 已提供 `get_editor_state`、原调用跟踪及 `execution_status` 等待。编辑器采样不能证明业务完成。
- `a411525`、`623373a` 已提供真实 UI 夹具和受控提示恢复。保留现有授权和动作证据，不变更实验步骤的返回格式。
- `f316e70` 已分发 `skills/shared/interaction-state.md`，覆盖 `nvim-mcp`、`nvim-debug`、`nvim-plugin-dev`、`nvim-performance`。它负责同步命令捕获、提示预检、等待、失联与授权。U5 只补插件侧完成信号及修复交接。
- `src/server/tools.rs` 仍将省略的格式解析为 `debug`，普通路径仍自行转换。U3、U4 的接口改动尚需实施。

### Key Technical Decisions

- KTD1. **按触发条件分发资料**。沿用 `src/skills/catalog.rs` 的嵌入与展开机制。共享安全入口保留实例、权限、数据最小化、超时和禁止绕过拒绝等通用规则。专项说明只链接该 Skill 实际分发的文件。
- KTD2. **先读源码再选探针**。落实 R2, R6, R7。优先查看已加载模块，检查 getter 及其调用链。S2T 的 `get()` 会调用 `load_if_needed()`，模块已加载不足以证明 getter 安全。不能证明时只报告静态推断。(session-settled: user-approved — chosen over a generic plugin getter tool: plugins differ in initialization behavior)
- KTD3. **共享一次转换**。落实 R4, R5。沿用 `src/server/execution.rs` 的 `ResultFormat` 和 `format_result`，让普通路径也调用它。转换器保留原 RPC 值供回退，回退只处理转换失败。(session-settled: user-approved — chosen over independent serializers: keep immediate and monitored results consistent)
- KTD4. **结果与说明一起保存**。仅自动回退时在 `result` 同级增加 `result_format` 值 `debug` 和 `fallback_reason`，原因使用有限类别，不包含原值。受监控路径把结果与说明作为一个整体写入 `SnapshotInner`，经 `ExecutionSnapshot` 和 `response_payload` 同一 revision 返回。沿用 `MAX_RESULT_BYTES` 对序列化结果值的 1 MiB 上限，超限仍为 `succeeded` 加 `result_too_large`，不保留结果与说明。记录失效时一并清除，`list_entry` 不带结果或回退细节。普通路径不引入记录或新上限。
- KTD5. **以插件完成信号为准**。同步输出可用 `nvim_exec2` 捕获。异步示例以插件回调配合有界 `vim.wait`，内层等待短于外层执行期限。受监控调用按 `skills/shared/interaction-state.md` 先观察，再用原 `execution_id` 续等。单次等待结束不改变执行期限。Lua 提前返回后只能用插件提供的状态确认后台工作。

### High-Level Technical Design

**组件关系**　Skill 源文件 → 内嵌目录 → CLI 隔离安装 → 宿主按症状加载 → 已绑定的 MCP 工具。

**请求顺序**　先解析 `format`。省略 `interaction` 时沿用普通 RPC。受监控路径校验有限超时 → 绑定连接代际并预留记录 → 检查基线 → 交给原执行任务发送一次。格式选择不改变交互模式或授予输入权限。

**结果流向**　普通调用直接包装结果。受监控调用经大小检查 → 执行记录 → 同一代连接的快照 → 首次响应或后续状态查询。

**模式与接口**　下表定义迁移后的响应差异，外层仍使用现有 MCP 内容和各自的执行状态字段。

| 输入 | RPC 值 | 结果 | 附加说明 |
| --- | --- | --- | --- |
| 省略或 auto | 字符串、嵌套表、nil | JSON 字符串、对象、null | 无 |
| 省略或 auto | 转换器拒绝的值 | Debug 字符串 | KTD4 的两个字段 |
| json | 转换器拒绝的值 | 原有 conversion_error | 无自动回退 |
| debug | 任意已取得的 RPC 值 | 原 Debug 字符串 | 无 |
| 未知格式 | 尚未执行 | invalid_params | 列出三种允许值 |

**生命周期**　预检拒绝会返回 `not_started`，不发送 Lua。已发送的任务可处于 `running` 或 `waiting_for_input`，缺少自动恢复授权时仍可能等待人工处理。区分 `succeeded`、`lua_error`、`conversion_failed` 和 `result_unknown`。插件状态独立判断，执行超时不能证明插件已停止。

**修复分支**　未授权则停在诊断或 diff。已授权则核对实例与变更前状态，执行获准动作后逐项验证。明确失败时仅恢复本次可逆且未被他人修改的内容。结果未知时先核实副作用。

### System-Wide Impact and Rollout

当前 `Cargo.toml` 为 0.7.2。建议在下一次明确标记不兼容变更的次版本发布时切换默认值，合并前同步迁移说明。依赖字符串的调用者应在升级前显式传 `debug`，需要稳定 JSON 类型的调用者传 `json`。旧服务不认识 `auto`，内置查询示例继续显式使用 `json`。

同步修订 `docs/tools.md`、`docs/usage.md` 与 `skills/shared/interaction-state.md` 中的旧路径说明。省略 `interaction` 只决定执行方式，省略 `format` 才决定默认格式。保持旧服务可用的示例，明确自动转换模式 `auto` 与提示恢复请求 `auto_dismiss` 相互独立。

---

## Implementation Units

### U1. Shorten the static diagnostic path

- **Goal** 第一轮先让常见排查避开高级协议全文。
- **Requirements** R1, R3。**Dependencies** 无。
- **Files** `skills/nvim-debug/SKILL.md`、`skills/nvim-debug/references/symptoms.md`、`skills/shared/connection-safety.md`、`skills/shared/live-debug.md`、`skills/shared/lua-runtime-debug.md`、`skills/shared/ui-automation.md`、`skills/shared/interaction-state.md`、新增 `skills/shared/connection-operations.md`、`src/skills/catalog.rs`、`src/skills/install.rs`、`tests/skills_catalog.rs`、`tests/skills_install.rs`、`tests/live_debug_eval.py`。
- **Approach** 按 KTD1 建立旧规则到触发入口的对照。把 SSH、Quickfix 与标记等缺少独立落点的规则移入新增 `skills/shared/connection-operations.md`，随基础文件分发。保留四个角色入口对 `references/interaction-state.md` 的直接链接。修正 `tests/skills_catalog.rs` 对该共享文件的路径解析，并在 `tests/skills_install.rs` 的 `expected_installed` 补上四个角色的预期，避免现有模块内测试和外部 CLI 测试使用不同清单。
- **Test scenarios** 目录测试验证可达性，实际加载量由安装后的演练验证。
  1. 普通静态报错不加载提示恢复、录制、UI、断点或远程正文。出现等待提示或需受监控执行时转到交互指引。
  2. 切到远程、临时观察、列表写入或现场捕获时，能在操作前读到原限制与拒绝分支。
  3. 单独安装任一 Skill 后递归检查引用，删除一个必需资源的负例必须被检测到。
- **Verification** 提交前后必读体积对比及规则迁移对照，保留原安全断言的含义。

### U2. Diagnose effective plugin state

- **Goal** 第一轮补上插件命令已存在但执行失败的路径。
- **Requirements** R1–R3。**Dependencies** U1。
- **Files** `skills/nvim-debug/SKILL.md`、`skills/nvim-debug/references/symptoms.md`、新增 `skills/nvim-debug/references/plugin-state.md`、`src/skills/catalog.rs`、`tests/skills_catalog.rs`、`tests/skills_install.rs`、新增 `tests/plugin_diagnostics_eval.py`。
- **Approach** 按 KTD2 编写显式 JSON、有限超时和字段白名单示例。用隔离 Lua 夹具模拟默认配置、用户覆盖、运行时缓存及依赖存在性。参考 `tests/live_debug_eval.py` 记录调用与证据，区分示例运行和 Agent 自主选路。
- **Test scenarios** 夹具验证查询效果，人工复核证据归因。
  1. Covers AE1. 两实例返回不同后端，报告只采用确认实例的消息和状态。
  2. 模块未加载或 getter 可能触发初始化时，加载及初始化计数保持不变。
  3. 已审查的查询只返回后端等必要字段，模拟凭据不出现在输出中。覆盖值和缓存冲突必须单独说明。
- **Verification** 安装版示例在切换默认格式前即可运行，能明确区分 observed、inferred、unknown。

### U3. Unify Lua result formatting

- **Goal** 第二轮先统一转换并开放显式 auto，暂保留旧默认以隔离行为变化。
- **Requirements** R4, R5。**Dependencies** U2 的显式格式示例。
- **Files** `src/server/tools.rs`、`src/server/execution.rs`、`src/server/lua_tools.rs`、`src/server/integration_tests.rs`、`docs/tools.md`。
- **Approach** 先固定现有显式格式和错误映射，再落实 KTD3、KTD4。扩展 `test_u3_monitored_results_match_legacy_and_errors_are_distinct`。普通路径保留 MCP 转换错误，受监控严格 JSON 保留 `conversion_failed` 和 `error_type: conversion_error`。自动回退仍发布成功终态。
- **Test scenarios** Rust 单测构造 RPC 边界值，真实 Neovim 集成验证跨调用可见性。
  1. Covers AE2. 字符串、多行文本、布尔、数组、嵌套对象和 nil 在两条路径等价，null 与结果缺失可区分。
  2. 二进制、非法 UTF-8、非字符串键、非有限浮点和扩展值分别检查严格错误、自动回退与显式 Debug。
  3. 原调用超过首次 2 秒返回预算后，多个订阅者用 `after_revision` 续等，取消其中一个不影响其余订阅者获得相同终态与回退说明。列表、跨会话、跨代及失效后均不泄露内容。
  4. 受监控结果恰好 1 MiB 时保留，超出一个字节按 KTD4 处理，含 Debug 回退值。未知格式在发送前拒绝，Lua 错误和超时不触发格式回退。
- **Verification** 用计数器证明转换错误、回退和状态查询均不重新执行 Lua。无法经 Neovim 构造的值通过 Rust 执行记录测试覆盖。

### U4. Switch the default and migrate consumers

- **Goal** 第二轮完成 R4 的默认切换。
- **Requirements** R3–R5。**Dependencies** U3。
- **Files** `src/server/tools.rs`、`src/server/integration_tests.rs`、`tests/debug_capture.rs`、`src/server/debug/experiment_tests.rs`、`src/testdata/debug/prompt_fixture.lua`（复用）、`docs/tools.md`、`docs/usage.md`、`skills/shared/interaction-state.md`、`CHANGELOG.md`、`skills/nvim-mcp/SKILL.md`、`skills/nvim-debug/references/plugin-state.md`、`tests/skills_catalog.rs`。
- **Approach** 同步参数说明、工具发现描述、默认解析和迁移示例。修正共享指引中的字段归属，`interaction` 属于 `exec_lua`，`after_revision` 和 `wait_ms` 属于 `execution_status`。扩展 `test_interaction_state_examples_match_tool_schemas` 和 `test_u5_documented_monitored_examples_work_through_mcp`，核对实际文档示例与 MCP 请求字段。搜索仓库内省略格式的调用及解析 Debug 文本的辅助函数，按消费意图迁移，保留专门验证省略格式的用例。
- **Test scenarios** schema 测试检查发现体验，集成测试检查实际返回。
  1. 省略格式与显式 auto 在普通、observe 和已有授权的 auto_dismiss 路径一致。
  2. 旧客户端显式 debug 仍可读原文本，严格 JSON 仍能识别转换错误。
  3. 预先存在提示或基线不可用时分别断言 `existing_prompt` 和 `baseline_unavailable`，均为 `not_started` 且发送次数为零。
  4. 基线正常但缺少自动恢复授权时，Lua 可执行一次，提示出现后不自动按键。验证 `action.performed` 为假，人工处理后取回原结果。
  5. 在隔离 UI 中复用原有受控按键测试，确认授权成立时只处理一次目标提示，后续选择框不被回答。实验步骤沿用原返回结构。
- **Verification** 发布说明列出受影响调用、前后示例与显式兼容参数。若切换必须撤回，仅恢复旧默认及相应文档，保留显式 auto。

### U5. Guide authorized repair and asynchronous verification

- **Goal** 第三轮提供从只读结论到获准操作的交接指引。
- **Requirements** R2, R3, R6–R8。**Dependencies** U2, U4。
- **Files** `skills/nvim-debug/SKILL.md`、`skills/nvim-config-fix/SKILL.md`、`skills/nvim-mcp/SKILL.md`、新增 `skills/shared/authorized-repair.md` 与 `skills/shared/async-execution.md`、`src/skills/catalog.rs`、`docs/tools.md`、`tests/skills_catalog.rs`、`tests/plugin_diagnostics_eval.py`。
- **Approach** 三个入口均分发 `authorized-repair.md`，只描述向宿主交接的范围和证据。`async-execution.md` 仅随 `nvim-debug`、`nvim-mcp` 分发，由这两个入口直接引用，依照 KTD5 补插件回调与后台状态示例，并链接同目录的 `interaction-state.md`。`nvim-config-fix` 不引用未安装的执行资料。明确配置编辑、热切换、构建与安装各自的授权范围，复用明确授权。记录变更前状态并在每次写入前核对目标。
- **Test scenarios** 安装版演练检查动作顺序及副作用，不能凭文档关键词判定通过。
  1. Covers AE3. 拒绝、部分授权、完整授权分别验证零写入、仅配置变化、三层验证通过。
  2. Covers AE4. 模拟回调迟到、未到和外层期限先到，均保留未知状态直至有独立证据。
  3. 回调明确失败时恢复可逆改动。模拟并发修改或已产生外部副作用时保留他人变更并报告残留。
  4. Lua 成功返回但后台仍运行时禁止宣称完成，现场授权拒绝不得通过 Lua 绕过。
  5. 首次响应中断时仅在同会话、同代际用 `execution_status` 的 `list` 找回唯一匹配。多个候选或 `execution_unavailable` 时报告未知，先查业务状态，不重发。
- **Verification** 报告中区分磁盘值、当前值、重启后是否实测及插件功能，含未验证项和下一步只读检查。

### U6. Verify installed and upgraded workflows

- **Goal** 第三轮在源码树外复验三轮交付。
- **Requirements** R1–R8。**Dependencies** U1–U5。
- **Files** `src/skills/catalog.rs`、`src/skills/install.rs`、`tests/skills_cli.rs`、`tests/skills_install.rs`、`tests/skills_catalog.rs`、`tests/plugin_diagnostics_eval.py`、新增 `docs/reports/plugin-diagnostics-acceptance.md`。
- **Approach** 扩展 `role_skills_install_and_upgrade_interaction_reference` 和现有目录一致性测试。沿用隔离 HOME 与临时目录，从 `f6eb4eb` 安装产物验证升级，覆盖已有交互资料被更新和新增文件首次落盘。对每轮新增资源同步更新源文件映射、共享内容一致性和单独安装预期。
- **Test scenarios** CLI 测试验证分发，Agent 演练验证实际选择和报告质量。
  1. 新装全套和逐个安装后，所有引用可解析，未选择的 Skill 不出现。
  2. 旧版冲突时默认不部分写入，预览不改文件。在隔离副本强制更新后保留非托管文件，再次安装无差异。
  3. Covers AE1–AE4. 新装和升级后分别用安装目录复跑成功与失败，记录读取资料、调用参数、执行次数及三层结果。
- **Verification** 报告按场景标明通过、失败或受阻，区分脚本模拟与真实 Agent 轨迹。不得将前者当作后者。

---

## Verification Contract

每轮复核实际改动影响的 Skill，随变更完成对应隔离安装、升级、引用和示例检查。U6 汇总跨轮证据。

| 检查 | 适用 | 通过条件 |
| --- | --- | --- |
| `nix develop .` 中的 `cargo build` | 每轮 | 可用当前二进制执行 CLI 安装 |
| `cargo test --bin nvim-mcp skills::` | U1、U2、U4–U6 | 内嵌清单、四角色共享内容与升级冲突测试通过 |
| `cargo test --lib test_interaction_state_examples_match_tool_schemas` | U4、U5 | 指引参数与实际工具 schema 一致 |
| `cargo test --test skills_catalog --test skills_cli --test skills_install` | U1、U2、U4–U6 | 分发、冲突及升级场景通过 |
| `./scripts/run-test.sh -- --show-output` | U3、U4、最终 | 含真实 Neovim 的结果与连接回归通过 |
| `tests/plugin_diagnostics_eval.py` 与安装版 Agent 演练 | U2、U5、U6 | 对应 AE 证据完整，无真实配置改动 |
| `pre-commit run --all-files` | 最终 | Rust、Lua、Markdown 及 lint 检查通过 |

缺少 Neovim 时可运行仓库快速检查，但需单列未执行的集成项。验收材料只保留脱敏后的必要字段。

---

## Definition of Done

- 第一轮满足 U1、U2 的体积、规则可达性和插件证据要求。
- 第二轮满足 U3、U4 的兼容性与单次执行要求，默认切换和迁移说明同时交付。
- 第三轮满足 U5、U6 的权限、失败恢复和安装升级要求，AE1–AE4 可从验收记录复核。
- 合并前移除废弃尝试及临时夹具残留，保留可复用的回归用例。未完成的验证注明阻塞原因，不记作通过。
