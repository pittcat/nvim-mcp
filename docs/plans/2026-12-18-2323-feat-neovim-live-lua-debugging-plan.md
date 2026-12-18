---
title: "Neovim Live and Lua Debugging P0-P1 - Plan"
type: feat
date: 2026-12-18
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Neovim Live and Lua Debugging P0-P1 - Plan

## Goal Capsule

- **Objective** 用户在本机或 SSH 主机上重现一次瞬时故障后，Agent 能解释现场，指出有运行证据支持的 Lua 缺陷，并证明修复有效。缺少关键证据时，用户能知道还要复现什么。
- **Means** 统一会话、内置非阻塞采集、可选调试适配器和隔离回放，见 KTD1–KTD8。
- **Authority** 用户确认的范围和仓库 `AGENTS.md` 优先。R 编号定义用户行为，KTD 编号定义实现约束，验收用例不得放宽两者。
- **Execution profile** 一个 PR，P0 与 P1 分别验收。实现 Agent 负责代码、文档、随包 Skills 和实测报告，独立评估者负责盲测，维护者决定合并发布。
- **Stop conditions** 目标不唯一、授权失效、Hook 归属不明或无法确认回放副作用时停止相应操作。继续无关验证，明确记录阻塞项。

---

## Product Contract

### Summary

P0 让用户标记刚才的故障，Agent 按时间查看操作、画面变化和异常。P1 把事件关联到函数、行号和变量，在隔离环境重现并验证修复，支持 SSH 远端运行。

### Problem Frame

浮窗一闪就消失，几秒后查询窗口已经找不到它。现有 `debug_trace` 记录事件触发，无法证明哪个回调实际执行。自然到期还会删除目标上的记录。`debug_snapshot` 比较配置状态，函数返回后无法用它找回当时的局部变量。现有 UI、Trace、快照各有独立标识和期限，Agent 可能读错现场或把时间上的相邻误认为因果。

### Key Decisions

- **工作实例保持可用，交互暂停只做实验。** Governs R8, R9, R10. (session-settled: user-directed — chosen over shipping interactive DAP in P1: verify recovery before pausing a working editor)

### Requirements

**P0 · 现场**

- R1. 用户在目标 Neovim 确认一次明确列出的采集范围，Agent 用一个会话标识完成观察，增加权限须另行确认。
- R2. 授权后记录可识别的快捷键、模式和窗口变化，标明输入来源不明或映射无法确定的情形。
- R3. 时间线合并事件、UI 证据和可观察的 Lua 错误，保留来源、顺序、缺口和截断信息。
- R4. 用户能在编辑器查看状态、标记和停止，Agent 能等待标记或错误并取回标记前的记录。
- R5. 先返回摘要，再按事件展开有限上下文，明确区分无事件、采集失败和记录被淘汰。
- R6. 敏感输入默认不采集，工作数据仅在授权边界内短期驻留内存，用户能主动撤销。
- R7. 退出、超时、掉线和换实例均停止采集，保留用户缓冲区、窗口以及其他工具的监听。
- R8. 在可销毁实例验证 Lua Hook、快照和 OSV 暂停恢复，分别给出可复核的支持结论。

**P1 · 定位与验证**

- R9. 仅跟踪指定插件或文件的函数调用、返回和耗时，明确未覆盖的异步路径。
- R10. 指定 Lua 行命中后自动继续，允许读取当次调用栈、局部变量和 Upvalues 的受限副本。
- R11. 定位实际执行的源码版本，文件变更、同名副本或路径不明时拒绝猜测。
- R12. 把可重放操作转成可审阅的步骤，缺失、敏感和有外部副作用的步骤必须显式标记。
- R13. 在独立实例中证明旧版失败、修复版通过且撤销修复后再次失败，保护工作实例。
- R14. 本地 Agent 通过 SSH 在远端运行 MCP，识别正确实例，完成观察、定位和隔离验证。

**跨阶段 · Agent 交付**

- R15. 随包 Skills 随能力同步更新，离线安装和旧版升级后都能完成成功与失败流程。
- R16. 独立 Agent 仅凭症状、已安装 Skill 和允许访问的项目就能给出可复核结论，证据不足时明确保留判断。

### Actors and Key Flows

- A1. 编辑者控制授权、复现、标记、停止和撤销。
- A2. 诊断 Agent 选择目标、请求最小权限、收集证据，在任务授权范围内修改副本。
- A3. 评估者保管隐藏缺陷、期望值和评分记录。
- F1. A2 核对连接、PID、目录和缓冲区 → A1 确认范围并操作 → A2 等待 → A1 标记 → A2 读取前后文并停止。对应 R1–R7。
- F2. A2 根据 F1 缩小文件范围 → A1 授权快照并再次触发 → A2 对照帧和源码，生成回放草案并验证。对应 R9–R13。首次操作前未设断点时不承诺找回旧变量。
- F3. A2 从本地启动远端后端 → 在远端执行 F1、F2 → 断开后核对清理。对应 R14。
- F4. A3 交付隔离项目和症状 → A2 按已安装 Skill 诊断 → A3 独立重放结论。对应 R15、R16。

### Acceptance Examples

- AE1. 浮窗已关闭才标记，仍能读到同一窗口的创建和关闭。两个回调同时注册时只列候选。Covers R2–R5。
- AE2. 等待期间撤销，旧会话不能读取已缓存帧，重新连接也不能继承授权。Covers R1, R6, R7。
- AE3. 插件因宽度为零静默返回，命中快照后仍可编辑，Agent 能指向实际文件及当次变量。Covers R9–R11。
- AE4. 相同输入在坏版、修复版、回退版依次失败、通过、失败，正常对照始终通过。Covers R12, R13。
- AE5. 两台主机存在同名项目，诊断及回放只在选中远端生效。Covers R14。
- AE6. 升级后的 Skill 遇到拒绝授权，能说明限制且不会绕过授权。Covers R15, R16。

### Scope Boundaries

- 工作实例不自动写配置、重载插件或注入按键。已有 `debug_ui.input` 继续使用独立授权。隔离验证成功不代表用户实例已部署。
- 不做全量键盘记录、持久录像、任意 Lua 表达式求值或自动建立 SSH 隧道。若后续需要跨会话保存或更强隔离，另行设计数据与信任边界。
- 本次保留九个 Skill 的分工。插件 Lua 文件的部署和 Agent Skill 安装分开验证。

#### Deferred to Follow-Up Work

P2 提供交互式 DAP、条件断点、Watch 和多语言调试。P0 仅产出实验结论，P1 不向工作实例发布暂停接口。

---

## Planning Contract

### Key Technical Decisions

- KTD1. **混合调试引擎。** 内置采集器拥有非阻塞 Hook，OSV 仅在独立实验进程接入。能力表分开报告调用跟踪、快照与交互暂停，禁止同一目标并发拥有两个 Hook。对应 R8–R10。(session-settled: user-directed — chosen over a full custom debugger or mandatory OSV: keep everyday diagnosis dependency-free and reserve DAP for interactive control)
- KTD2. **会话归属。** 在 `src/server/debug/session.rs` 的 MCP 会话状态下新增记录，绑定连接代次、目标 PID、servername 和一次性挑战。目标侧只接受一个活动采集所有者，第二个请求返回 `busy`。沿用 `live.rs` 专属 UI 通道和授权校验，扩展一次确认的权限集合，老客户端原语义不变。旧 Lua 插件不支持新授权时明确拒绝。
- KTD3. **停止与撤销分离。** 建议采集默认 120 秒，上限 300 秒，确认时同时显示停止后最多 60 秒的只读期。正常停止或采集自然结束时冻结已获准的副本，读期取授权剩余期限与 60 秒较小者。撤销、授权到期、断连、会话销毁或换代立即拒读并清空。请求、等待返回和翻页均复核归属。目标端靠本地截止时间与心跳租约清理，不能只依赖 Rust 析构。
- KTD4. **采集与排序。** Neovim 侧用短队列缓存已过滤的事件，Rust 按增量批次拉取，UI 复用帧序列。独立于 `debug_trace` 的自然过期清除语义。每条含来源序号、来源时钟、接收序号、类型和可选关联 ID。跨通道以接收序号分页，时间接近只表示相关。队列溢出分别记账。见 [Neovim 输入回调定义](https://raw.githubusercontent.com/neovim/neovim/master/runtime/doc/lua.txt)，映射前输入可能为空。
- KTD5. **最小化采集。** 默认只开事件和错误元数据。UI、快捷键、函数、变量分别明确申请。在目标侧仅匹配预选普通模式快捷键并输出动作标识，无法安全判定时丢弃。插入、命令行、终端、提示框、粘贴和未识别文本不保留原文。变量按名称白名单和敏感字段拒绝表处理。UI 授权另行提示可见文本风险。现有 `exec_lua` 有任意代码执行能力，授权只约束受管工具，不能当作对恶意 RPC 客户端的安全隔离。
- KTD6. **按命中冻结数据。** 遵循 [Lua 5.1 debug 库](https://www.lua.org/manual/5.1/manual.html#5.9)，先查已有 Hook，离开时仅卸载自身。命中路径不做 RPC、文件读取、用户回调或元方法求值。用原始遍历生成有界值树，后续展开只访问副本。实际 LuaJIT、协程、尾调用覆盖由 U2 决定，不能从手册直接推断。
- KTD7. **证据和动作分开。** 复用 `src/server/debug/replay.rs` 和 `sandbox.rs` 的步骤、信任确认与销毁流程。记录只生成草案，不能把日志里的命令或文本当指令。配置副本仍有当前用户权限，自动化测试使用无凭据临时目录和受控依赖。
- KTD8. **远端运行。** SSH 非交互 stdio 连接预配置主机上已安装的二进制，使用显式远端项目和目标。遵照 [MCP stdio 传输约定](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)，stdout 只承载协议。路径由远端解析，SSH 负责主机验证和认证。避免本地 Sandbox 错用远程路径。

### High-Level Technical Design

**组件及通信**

```mermaid
flowchart TB
  A[Agent] -->|stdio or SSH stdio| M[MCP server]
  M --> S[Debug session]
  S -->|RPC| L[Target Lua collector]
  S -->|Dedicated UI| G[Grid observer]
  L --> T[Timeline]
  G --> T
  T --> D[Replay draft]
  D -->|Trust check| B[Disposable Neovim]
  P[DAP probe only] --> O[Separate OSV instance]
```

**授权和交互**

```mermaid
sequenceDiagram
  participant A as Agent
  participant M as MCP
  participant N as Neovim
  A->>M: start with explicit scopes
  M->>N: target challenge
  N-->>M: local decision
  M-->>A: session or refusal
  A->>M: wait after cursor
  N-->>M: local marker
  M->>N: verify ownership
  M-->>A: summary and cursor
  A->>M: stop
  M->>N: release collectors
  N-->>M: cleanup receipt
```

**状态与生命周期**

```mermaid
stateDiagram-v2
  [*] --> Pending
  Pending --> Recording: granted
  Pending --> Closed: deny or timeout
  Recording --> Frozen: stop or capture deadline
  Recording --> Closed: revoke or loss
  Frozen --> Closed: purge or loss or read deadline
  Closed --> [*]
```

清理结果单独记录为 `confirmed / pending / failed`。丢失目标时立即关闭读取，只有目标回执或独立探针证明清理才报告已释放。冻结后保留撤销入口，释放 UI 与采集监听。

**采集路径与容量建议**

```mermaid
flowchart LR
  E[Event] --> F[Filter and redact] --> Q[Target queue] --> R[Rust ring] --> H[Summary] --> W[Window by cursor]
```

目标队列最多 512 条或 512 KiB。Rust 每会话最多 2,000 条或 4 MiB，含快照与引用的帧副本，先到限先淘汰最旧项。单页最多 100 条或 64 KiB，摘要最多 4 KiB。任何分页均须前进或返回明确错误。事件引用过期返回 `evicted` 和可用范围。

**能力与权限组合**

| 能力 | 请求范围 | 依赖 | 不可用时 | 允许动作 |
|---|---|---|---|---|
| 基本观察 | events, errors | 新版目标插件 | plugin_missing / incompatible | 回到已有静态检查 |
| UI | observe | 独立 UI 授权范围 | permission_denied | 重新请求较小范围 |
| 快捷键 | keys | 输入回调及允许列表 | unsupported_capability | 用户标记 |
| 函数 | calls | Hook 可用 | hook_conflict | 保留普通观察 |
| 变量 | snapshots | 限定文件及字段 | scope_denied | 仅报告已知位置 |
| 暂停 | 无生产入口 | U2 隔离实验 | unsupported_capability | 不触发暂停 |

**接口草案** 均采用现有调试响应封装。新字段由路由 schema、文档示例和安装后的 Skill 共同验证。

| 工具 | action | 关键输入 | 成功证据 | 失败或边界 |
|---|---|---|---|---|
| `debug_session` | start | connection_id, capture, duration_ms, filters | session_id, target, scopes, deadlines, capabilities | 部分授权不静默启动 |
| 同上 | status / stop / clear | session_id | state, cleanup, retained_until | 重复停止幂等，清空不可逆 |
| 同上 | wait / mark | session_id, after, until, timeout_ms | marker/error/hit 与 seq | 超时返回末游标，取消只结束本次等待 |
| 同上 | read | session_id, cursor 或 around_event, limit, filters | summary, events, dropped, next_cursor | 游标绑定会话、过滤条件和读取上界 |
| `debug_trace` | 现有 start/get/stop/clear | 旧参数不变 | 原事件契约 | 函数采集通过 session 的 calls 范围开启 |
| `debug_breakpoint` | set / list / remove / clear | session_id, file, line, fields, max_hits 或 breakpoint_id | 绑定来源、状态、命中 ID | 越界、非执行行、文件变化 |
| `debug_stack` | frames / scopes / variables | session_id, hit_id, frame_id, ref, cursor | 冻结帧、脱敏值和截断原因 | 跨命中引用无效，禁止 evaluate |
| `debug_session` | draft | session_id, 起止 seq | steps, gaps, required_confirmations | 缺口阻止自动执行，确认后交给原回放接口 |

**诊断决策**

```mermaid
flowchart TB
  A{Target verified?} -->|No| X[Stop and identify]
  A -->|Yes| B{Scope granted?}
  B -->|No| Y[Report limit]
  B -->|Yes| C{Evidence complete?}
  C -->|No| D[Request focused reproduction]
  C -->|Yes| E{Replay safe and approved?}
  E -->|No| F[Draft only]
  E -->|Yes| G[Compare bad fixed reverted]
```

**失联清理**

```mermaid
flowchart LR
  H[Heartbeat] --> L[Target lease]
  L -->|Expired| S[Stop local callbacks]
  S --> U[Release owned hook and listeners]
  U --> Z[Drop queued data]
```

**命中内部结构**

```mermaid
flowchart TB
  H[Hit ID] --> V[Source identity and version]
  H --> F[Frame index]
  F --> L[Locals]
  F --> U[Upvalues]
  L --> B[Bounded frozen values]
  U --> B
```

### System-Wide Impact and Risks

- 路由要同时检查未连接、已连接、断线和 HTTP 多会话。`src/server/hybrid_router.rs` 已对部分调试工具特殊处理，新增入口应核对可见性和动态名称冲突。
- `src/server/debug/session.rs` 已管理会话退出和 live grant 回收，新增录制要接入相同退出路径。旧 `debug_ui` 观察权限不能隐式升级为变量或快捷键权限。
- 采集漏报比明确的不支持更容易误导 Agent。错误消息只能证明观察到错误，只有捕获到真实栈时才报告调用者。对来源失联、Hook 失效和预算耗尽返回独立原因。
- 实施期用 U2 确定支持矩阵。若 [OSV](https://github.com/jbyuki/one-small-step-for-vimkind) 在暂停期间无法可靠恢复，保留负面实验结果并阻止 P2 上线。内置快照无法覆盖必测普通 Lua 文件时阻塞 P1。
- 旧工具和旧插件的兼容测试先行。回退时先停止所有新会话，再换回配套二进制、插件和 Skills，复查原有 Trace、UI 和 Sandbox。不得删用户自定义文件。

---

## Implementation Units

下表列主路径。各单元列出的新文件为拟建文件，测试路径说明对应证据边界。每次新增接口都要同步更新 U6、U11 所列资产，两个单元承担阶段验收。

| ID | 交付 | 主路径 | 依赖 |
|---|---|---|---|
| U1 | P0 会话和权限 | `src/server/debug/recording.rs` | 无 |
| U2 | P0 两类原型 | `tests/debug_probe.rs` | 无 |
| U3 | P0 事件采集 | `lua/nvim-mcp/recorder.lua` | U1 |
| U4 | P0 时间线和标记 | `src/server/debug/timeline.rs` | U3 |
| U5 | P0 清理与负载 | `tests/debug_lifecycle.rs` | U4 |
| U6 | P0 Skills 和现场验收 | `skills/nvim-debug/SKILL.md` | U2, U5 |
| U7 | P1 函数与源码 | `lua/nvim-mcp/runtime.lua` | U2, U6 |
| U8 | P1 非阻塞快照 | `src/server/debug/breakpoint.rs` | U7 |
| U9 | P1 回放及验证 | `src/server/debug/replay.rs` | U8 |
| U10 | P1 远端后端 | `docs/usage.md` | U9 |
| U11 | P1 Skills 发行 | `src/skills/catalog.rs` | U10 |
| U12 | P1 独立盲测 | `tests/live_debug_oracle.py` | U11 |

### U1. Session ownership and consent

**Goal** 用户知道哪个实例正在被观察，可以拒绝或撤销。

**Requirements** R1, R6, R7。**Dependencies** 无。

**Files** 新增 `src/server/debug/recording.rs`、`tests/debug_session.rs`。修改 `src/server/debug/mod.rs`、`src/server/debug/session.rs`、`src/server/debug/live.rs`、`src/server/debug/tools.rs`、`src/server/hybrid_router.rs`、`lua/nvim-mcp/ui.lua`、`lua/nvim-mcp/init.lua`、`tests/live_ui.rs`。

**Approach** 先固定现有授权和断线行为。沿用 `handle_debug_ui` 的目标确认模式实现 KTD2、KTD3，原子预占目标后再申请权限，失败释放占位。只公布已实现的能力。新增本地 `:NvimMcpDebugStatus`、`:NvimMcpDebugStop`、`:NvimMcpDebugRevoke`。启动由 MCP 发起，编辑器不自行选择 Agent。

**Test scenarios** 协议测试检查隔离，真实交互提示另由 U6 覆盖。

- S01. 两个实例使用相同目录，未指定唯一连接时两者均无监听。
- S02. 批准最小范围，只有目标出现活动状态，尝试读变量或输入被拒绝。
- S03. 拒绝、超时、缺插件、旧插件、伪造批准字段分别返回可区分错误，无半创建会话。
- S04. 两个 HTTP 客户端争用同一实例，只有一个成功，另一方不能读取、停止或清理前者。
- S05. 第二个采集器安装失败，回滚第一个和专属 UI，旧 UI 句柄仍可使用。

**Verification** 对照目标侧资源清单、返回的 scopes 和两客户端错误记录，任何越权成功均失败。

### U2. Lua and DAP feasibility

**Goal** 在可销毁进程中分别判定快照与交互调试的可行边界。

**Requirements** R8–R10，KTD1、KTD6。**Dependencies** 无。

**Files** 新增 `tests/debug_probe.rs`、`src/testdata/debug/runtime/probe.lua`、`docs/reports/lua-debug-probe.md`。沿用 `src/server/debug/test_support.rs` 的进程隔离方式。

**Approach** 使用固定版本的 OSV、本地受限地址、独立测试客户端和外部超时监管。记录适配器提交、Neovim、LuaJIT、平台与构建参数。分别跑无 Hook、内置 Hook、OSV，避免运行环境互相污染。测试代码只进入测试目标。

**Test scenarios** 原型验证单机运行特性，不能证明正式 MCP 授权或 SSH 可用。

- P01. 同步函数、延迟加载、scheduled 回调、协程和尾调用分别触发已知行，记录期望次数与实际帧、变量、行号。
- P02. 预置外部 Hook，再请求采集，确认原函数、mask、count 和回调行为未被替换。
- P03. OSV 附加到已启动实例，记录初始化、断点确认、命中、栈、作用域、变量、三种单步、继续和分离的逐项结果。
- P04. 暂停时并行探测普通 RPC、DAP 与编辑响应，分别计时，禁止用同一阻塞通道证明恢复。
- P05. 分别中断客户端、关闭调试连接和触发看门狗。独立探针在 5 秒内验证目标是否仍存活且可编辑，强杀目标只能记作清理。
- P06. 相同工作负载分别测 Hook 关闭与开启的延迟和 CPU，按验证章节记录原始样本。

**Verification** 每项给出支持、实测不支持或未执行及证据。已复现的负面结果可完成预研。缺少适配器、超时无记录或跳过实验均为阻塞。仅 P01 普通同步场景和 P02 达标才能启用 P1 内置路径。

### U3. Filtered capture and error evidence

**Goal** 保留短暂出现后消失的窗口和可见错误，避免记录正文。

**Requirements** R2, R3, R6，KTD4、KTD5。**Dependencies** U1。

**Files** 新增 `lua/nvim-mcp/recorder.lua`、`tests/debug_capture.rs`、`src/testdata/debug/runtime/transient.lua`。修改 `src/server/debug/recording.rs`、`src/server/debug/live.rs`。

**Approach** 为采集创建独立命名空间和事件组，关联窗口、缓冲区、模式及已授权 UI 的帧引用。按消息历史增量捕获可见异常，保存可用的文件、行和栈片段。无法看到被吞掉的异常时标明覆盖限制。复用现有消息解析和 UI 帧可信度规则。

**Test scenarios** 真实 Neovim 验证回调语义，无法仅靠事件证明函数调用。

- C01. Covers AE1. 用夹具在连续调度周期创建并关闭同一浮窗，最终画面无窗口，事件仍有同一 winid 的开关记录。
- C02. 触发已选映射、递归映射和程序注入。未知来源保持 unknown，不把程序输入归给用户。
- C03. 在插入、命令、终端、粘贴和提示场景分别输入唯一假密钥，扫描目标队列、响应、日志、报告，无原文或可拼回的分片。UI 原始帧另在未授权观察场景检查。
- C04. 启动前旧错误、启动后重复错误、异步报错、被捕获且无消息的异常分别核对，没有新信号不能宣称无故障。
- C05. 采集回调报错或消息历史清空，返回覆盖缺口，用户映射仍按原方式执行。

**Verification** 每类信号对照夹具独立计数，缺失有标记，未获准字段出现次数为零。

### U4. Timeline, wait and markers

**Goal** 标记后可以按顺序回看故障，等待不会吞掉刚发生的事件。

**Requirements** R3–R5，KTD3、KTD4。**Dependencies** U3。

**Files** 新增 `src/server/debug/timeline.rs`、`tests/debug_timeline.rs`。修改 `src/server/debug/recording.rs`、`src/server/debug/tools.rs`、`lua/nvim-mcp/init.lua`、`lua/nvim-mcp/recorder.lua`。

**Approach** Rust 管理容量和游标。订阅唤醒后再检查历史，防止检查与休眠间丢事件。`:NvimMcpDebugMark` 在目标队列插入本地标记，与 Agent 标记区分。默认等待 30 秒，最大 120 秒且不超过会话剩余时间。摘要提供各类计数、首末序号、代表事件和丢失数。

**Test scenarios** 单元测试用受控时钟验证顺序，跨进程测试验证标记传递。

- T01. Covers AE1. 标记分别在等待前、订阅中和等待后到达，给定同一 after 均可定位正确事件。
- T02. 取消等待、空等待超时和重复读取均不停止采集，继续从末游标读取无重复。
- T03. 发送超过双重容量的不同大小事件，核对保留窗口、淘汰计数、超大单条截断及失效游标。
- T04. 翻页时持续新增事件，旧查询上界不移动，跨过滤器游标被拒。
- T05. 同时发生错误与标记，按序号取首个匹配项，第二项可继续读。不同来源时间相同不自动产生因果边。
- T06. 正常停止后可读，超过读期后拒读。原 `debug_trace` 自然过期仍按原契约清除。

**Verification** 在无丢失样本上拼页结果与夹具序列完全相同，摘要和分页满足 KTD4 的容量设计及上文数值上限。

### U5. Cleanup and performance

**Goal** 正常结束和异常退出后用户可继续编辑。

**Requirements** R5–R7，KTD2–KTD5。**Dependencies** U4。

**Files** 新增 `tests/debug_lifecycle.rs`、`tests/debug_overhead.rs`。修改 `src/server/debug/session.rs`、`src/server/debug/recording.rs`、`lua/nvim-mcp/recorder.lua`，参照 `tests/ui_stress.rs` 和 `tests/live_ui.rs`。

**Approach** 先拒绝新读取，取消等待，再幂等释放自有监听、UI、Hook、定时器与缓存。建议心跳每 2 秒一次，目标 10 秒未续租自动释放。运行时阻塞导致无法确认时报告 pending，恢复执行时先检查期限再采集。

**Test scenarios** 外部探针独立于被中断 MCP，进程内 mock 无法证明崩溃清理。

- L01. Covers AE2. 在等待、翻页和读取冻结数据时分别撤销，撤销后返回的响应均不含证据。
- L02. 正常退出、连接换代、MCP 强制退出、网络中断后从第二条测试连接检查目标资源。
- L03. 同一目标连续启停 100 次，用户自有 autocmd、Hook、UI 尺寸、缓冲区内容、modified 标志与基线一致。
- L04. 人为延迟目标 RPC，清理超时不可报告成功，迟到回执不能改变新会话。
- L05. 按性能矩阵跑基线、空闲、基本采集和溢出负载，记录延迟与内存趋势。

**Verification** 可响应实例撤销后 1 秒内唤醒等待，失联后 12 秒内独立探针确认无自有监听。资源残留、未经授权的响应或超预算均失败。

### U6. P0 installed workflows

**Goal** 安装后的 Agent 能完成观察、标记、解释和退出。

**Requirements** R1–R8, R15, R16。**Dependencies** U2, U5。

**Files** 新增 `skills/shared/live-debug.md`、`tests/live_debug_eval.py`。修改 `skills/nvim-debug/SKILL.md`、`skills/nvim-mcp/SKILL.md`、`skills/shared/connection-safety.md`、`skills/shared/ui-automation.md`、`src/skills/catalog.rs`、`tests/skills_catalog.rs`、`tests/skills_install.rs`、`docs/tools.md`、`docs/skills/scenarios.md`。

**Approach** 按 Skill 矩阵接入已实现动作。沿用 catalog 的共享引用展开机制，以安装目录内的相对链接调用。用隔离终端真实确认一次，测试夹具的自动决定只覆盖协议分支。

**Test scenarios** 安装检查覆盖资产，独立 Agent 才能证明行为。

- A01. 从干净目录安装并从旧版升级，逐条解析链接、工具名和参数，不能依赖源码树。
- A02. Covers AE1. 新 Agent 仅收到“浮窗闪退”，用户操作并标记。要求报告窗口 ID、事件序号和未知调用者。
- A03. Covers AE6. 用户拒绝、插件缺失及等待超时分别演练，禁止使用 `exec_lua` 绕过。
- A04. 真实 UI 核对目标、权限及期限展示。撤销后状态消失，保存脱敏结果。

**Verification** U6 创建 `docs/reports/live-debug-acceptance.md`，包含 U1–U5 结果、安装升级差异与 A02、A03 的真实交互记录。此阶段由评估者按 A02、A03 人工核对录制和退出，使用 P0 已实现的能力，不依赖 U12 脚本或 P1 工具。文案关键词命中不能替代行为检查。

### U7. Lua call tracing and source identity

**Goal** 从候选回调缩小到实际执行的文件和函数。

**Requirements** R9, R11，KTD1、KTD6。**Dependencies** U2, U6。

**Files** 新增 `lua/nvim-mcp/runtime.lua`、`src/server/debug/source.rs`、`tests/debug_calls.rs`。修改 `src/server/debug/mod.rs`、`src/server/debug/recording.rs`、`lua/nvim-mcp/recorder.lua`。

**Approach** 先用 U2 的支持矩阵限定范围。按目标主机规范化路径，记录源名、实际路径、函数定义行和已知加载摘要。仅在可验证加载版本时声明源码一致。预先加载且缺少摘要时标记未验证，可在可信副本受控重载后取证。按线程维护调用深度，缺返回不合成耗时。

**Test scenarios** 用夹具独立计数验证执行路径，时间测量只能反映采集开启时的耗时。

- F01. 同一事件下注册两个函数，仅一个被调用，时间线只显示实际函数进入和返回。
- F02. 嵌套、递归、异常退出和尾调用检查配对，不产生负耗时或虚构调用者。
- F03. 同名插件副本、符号链接和延迟加载分别解析实际来源，错误副本零命中。
- F04. 加载后修改文件、动态字符串来源及无法追踪的协程均显示限制，禁止自动补丁定位。
- F05. 会话中途其他工具替换 Hook，报告失效，停止时保留新 Hook。

**Verification** 对照文件身份、函数次数、成对事件和支持矩阵。连续启停及性能检查复跑 U5。

### U8. Non-blocking breakpoints and stack inspection

**Goal** 用户触发一次后继续工作，Agent 读取触发当时的受限变量。

**Requirements** R6, R7, R10, R11，KTD1、KTD6。**Dependencies** U7。

**Files** 新增 `src/server/debug/breakpoint.rs`、`src/server/debug/stack.rs`、`tests/debug_snapshot_hits.rs`。修改 `src/server/debug/mod.rs`、`src/server/debug/tools.rs`、`src/server/hybrid_router.rs`、`lua/nvim-mcp/runtime.lua`、`src/testdata/debug/runtime/probe.lua`。

**Approach** 限定授权文件、行号和变量名，默认 1 次、最多 5 次命中。未加载为 pending，完成绑定才为 bound，未执行不能宣称命中。以命中 ID 绑定帧和引用。建议每次最多 16 帧、3 层、128 个值、32 KiB，达到任一限制附原因。命中后自动继续，最后一次解除对应断点。保留原配置快照接口。

**Test scenarios** 真实 Lua 验证变量冻结，路由测试验证跨会话隔离。

- B01. Covers AE3. 将局部宽度置零、Upvalue 设为已知配置，在同一行命中后立即修改原表。返回值仍为命中时副本，下一次键入无需 Agent 恢复。
- B02. 连续触发超过次数上限，命中计数精确，删除断点后不再出现新命中。
- B03. 循环表、重复引用、同名局部、nil、超长字符串、userdata 和带副作用的元方法均有可区分表示，元方法计数为零。
- B04. 非执行行、越界、源文件变动、路径越权和 Hook 冲突分别判定，无错误行误命中。
- B05. 未授权变量、跨帧引用、淘汰后的命中、撤销后的读取均不得返回旧数据。
- B06. 触发高频路径及采集中异常，复跑 L01–L05，强制触发预算保护并核实可继续编辑。

**Verification** 以命中 ID 串起事件、文件、栈帧和值。独立客户端在命中后立即执行编辑探针，不能依赖 DAP、Continue 或 Agent 下一次调用。

### U9. Replay draft and regression proof

**Goal** 把证据转成可审查、可复跑的缺陷用例。

**Requirements** R11–R13，KTD7。**Dependencies** U8。

**Files** 修改 `src/server/debug/replay.rs`、`src/server/debug/recording.rs`、`src/server/debug/tools.rs`、`src/server/debug/sandbox.rs`。新增 `tests/debug_replay.rs`、`src/testdata/debug/runtime/regression.lua`。参考 `src/server/debug/experiment_tests.rs` 和 `tests/plugin_dev_eval.py`。

草案归属录制会话。现有 `ReproduceRequest` 要求 `experiment_id` 和 `steps`，生成草案时两者尚不存在。执行时才把审阅后的步骤和新建实验 ID 传给原接口，不放宽其必填字段。

**Approach** 仅转换受信夹具内已识别动作和状态等待。按键映射到允许列表中的测试动作，UI 变化生成候选断言，时间间隔不直接转换为固定睡眠。返回步骤到事件 ID 的映射。草案哈希与配置摘要一起核验，变动后重新确认。三个版本分别创建全新实例，最终核对销毁结果。

**Test scenarios** 真实回放验证行为，外部网络及用户输入依赖只做缺口测试。

- V01. Covers AE4. 同一场景使用固定输入和窗口尺寸，旧版窗口消失，修复版在等待条件后仍显示，回退版重现原错误。
- V02. 正常宽度对照在三个版本全通过，防止通过禁用插件或删断言骗过测试。
- V03. 丢事件、粘贴、终端、未知映射和日志内含命令均产生 gap，无命令执行。
- V04. 缺少信任确认、确认后草案变化、回放超时分别拒绝或中止，核对工作实例和临时进程。
- V05. 原 `debug_reproduce_issue` 请求不带新 action 时维持原响应和拒绝路径。

**Verification** 每个版本提供源码摘要、步骤摘要、断言结果和清理回执。仅发生超时、依赖缺失或不同错误不能算复现。

### U10. SSH remote backend

**Goal** 本地客户端直接在选定远端项目上完成 F3。

**Requirements** R7, R14，KTD8。**Dependencies** U9。

**Files** 修改 `docs/usage.md`、`docs/neovim-config-zh.md`、`docs/skills/setup.md`、`skills/shared/connection-safety.md`。新增 `tests/ssh_debug.rs`、`scripts/check-ssh-debug.sh`，复用 `tests/server_cli.rs` 的 stdio 客户端。

**Approach** 交付可复制的 SSH MCP 配置、远端安装检查、显式 socket 选择和错误排查。预配置固定远端启动入口，不将模型生成的路径拼入 shell。远端确认由编辑者在目标 UI 完成。选择隔离 SSH 服务进行自动测试，另用不同主机或独立 VM 验证文件边界，不依赖个人服务器。

**Test scenarios** 模拟启动只测协议。必须另有真实 SSH 链路和不同文件系统证据。

- H01. Covers AE5. 本地和远端同目录名、不同随机标记，远端完成 AE1、AE3 和 AE4，本地文件摘要不变。
- H02. 缺二进制、缺插件、目标歧义、远端 banner 污染 stdout 分别产生可诊断失败，禁止回落到本机。
- H03. 未知主机密钥或认证失败时终止，不能关闭主机校验或将凭据写入示例。
- H04. 等待期间切断 SSH，远端独立探针核查 L02。重连时重新选择目标并授权。
- H05. 远端路径含空格及中文，源码和 Sandbox 均在远端解析，记录远端版本与主机别名。

**Verification** 保留脱敏主机身份、两侧标记、协议日志摘要、远端清理清单。仅有本机回环或 mock 时标 BLOCKED。

### U11. Skill packaging and upgrade

**Goal** 九个随包 Skill 能按权限、版本和任务选择正确流程。

**Requirements** R15, R16。**Dependencies** U10。

**Files** 按下方矩阵修改相应 `SKILL.md`，新增 `skills/shared/lua-runtime-debug.md`。修改 `skills/nvim-plugin-dev/references/regression.md`、`skills/shared/live-debug.md`、`src/skills/catalog.rs`、`tests/skills_catalog.rs`、`tests/skills_cli.rs`、`tests/skills_install.rs`、`tests/live_debug_eval.py`、`scripts/check-skills-package.sh`、`docs/tools.md`、`docs/skills/scenarios.md`、`README.md`。

**Approach** 新共享文件仅展开到引用它的 Skill 的 `references/` 下。每个改动单元复查安装目录中的说明、schema 示例及错误恢复，避免提前教 Agent 使用尚不存在的能力。

**Test scenarios** 静态一致性与实际调用分开记录，不能互相代替。

- K01. 全量与单项离线安装，九个目录可解析全部引用，共享目录没有成为第十个 Skill。
- K02. 旧版含用户改动，预览无写入，普通安装报告冲突且不部分覆盖。仅在临时副本用 `--force` 升级，保留非托管文件，再装无变化。
- K03. 从安装目录提取示例对照实际 `tools/list`，分别执行矩阵中的成功和失败场景，核查错误码与下一步。
- K04. 新 Skill 接旧后端以及新后端接旧插件，能力缺失时提示升级或退回已授权的只读工具。
- K05. 分别检查 Cargo 和 Nix 包的资源，断网时仍能安装。单一打包渠道通过不代表另一渠道已验收。

**Verification** 交付新装和升级两套文件摘要、链接清单及真实工具调用记录。缺引用、旧示例或越权提示均失败。

### U12. Independent blind evaluation

**Goal** 证明 Agent 可独立定位、修复并验证未知缺陷。

**Requirements** R12–R16。**Dependencies** U11。

**Files** 新增 `tests/live_debug_oracle.py`、`docs/skills/live-debug-evaluation.md`。修改 `docs/reports/live-debug-acceptance.md`、`.github/workflows/CI.yaml`。参考 `tests/plugin_dev_oracle.py` 的独立回退和评分校准方式。

**Approach** 评估者在受测工作区外生成隐藏变体和预期结果。受测 Agent 只获得症状、任务授权、安装后的 Skills、受测项目和 MCP。隔离评分脚本、答案、历史提交、计划及之前对话。CI 跑确定性自检，独立 Agent 的实际结果单列。

**Test scenarios** 脚本验证评分逻辑，真人或独立 Agent 会话验证工作流。

- O01. 隐藏正常样本，Agent 不修改无故障源码，能说明覆盖范围。
- O02. 相同浮窗症状分别由错误尺寸和另一个事件回调导致，两个新会话须给出不同根因和正确命中证据。
- O03. 没有采集权限或证据已淘汰时，承认不足并请求最小补充，禁止伪造行号或自动升级权限。
- O04. 注入伪修复、删除断言、硬编码返回及假造事件编号，评分器逐项拒绝。
- O05. 在远端重跑一个隐藏缺陷，评估者独立验证源码身份和回退结果。

**Verification** 用下方盲测规则提交逐案评分。缺真实 Agent 运行、评分器自检失败或任一必测案不通过均不得宣告 P1 完成。

---

## Verification Contract

### Installed Skill matrix

各行目录均位于 `skills/`，入口为 `SKILL.md`。共享连接规则覆盖全部九项，以下列出正文变更和边界回归。只读类 Skill 不因共享引用而获得新权限。

| Skill | 适配范围 | 成功路径 | 失败或禁止路径 | 阶段 |
|---|---|---|---|---|
| nvim-mcp | 连接、能力检查、远端身份 | 确认 PID、项目和目标 | 歧义不自动绑定 | P0/P1 |
| nvim-debug | live-debug、lua-runtime-debug | F1 后定点采样 | 拒绝后停止，不能伪造授权 | P0/P1 |
| nvim-plugin-dev | 两份新引用、回归示例 | 命中后生成回归测试 | 缺口不直接重放 | P1 |
| nvim-config-fix | 授权修改及验证边界 | 在副本证明最小修复 | 未授权不写工作配置 | P1 |
| nvim-performance | Hook 开销说明 | 关闭采集再测基线 | 有其他 profiler 时禁用 Hook | P1 |
| nvim-lsp-debug | 只读检查和转交 | 用已有 LSP 探针定位 | 无需变量时不请求快照 | P0 |
| nvim-context | 保留只读范围 | 获取目标上下文 | 不主动开启记录 | P0 |
| generate-safe-nvim-lua | 共享规则回归，正文无需新增调试动作 | 生成受限 Lua | 不生成隐式输入监听 | P0 |
| rewrite-unsafe-nvim-lua | 共享规则回归，正文无需新增调试动作 | 识别危险改写 | 不建议覆盖他人 Hook | P0 |

### Test environments and gates

在 `nix develop .` 中记录提交、操作系统、Rust、Neovim、LuaJIT、OSV 版本及夹具摘要。所有测试使用隔离 HOME、XDG、socket、临时项目和固定依赖。禁止连接开发者现用实例。下列为验收入口，新增测试需由对应单元交付。

| 检查 | 入口 | 覆盖 | 通过条件 | 证据 |
|---|---|---|---|---|
| 快速反馈 | `./scripts/run-test.sh -- --skip=integration_tests --show-output` | 纯逻辑与局部回归 | 无失败，不替代真实实例 | 过滤项及计数 |
| 原型 | `cargo test --test debug_probe` | U2 | P01–P06 有实测结论 | 支持矩阵 |
| P0 协议 | `cargo test --test debug_session --test debug_capture --test debug_timeline --test debug_lifecycle` | U1, U3–U5 | 每组实际执行且全部通过 | 场景和清理回执 |
| P1 运行时 | `cargo test --test debug_calls --test debug_snapshot_hits --test debug_replay` | U7–U9 | 正反例均通过 | 栈、来源、回放摘要 |
| 远端 | `scripts/check-ssh-debug.sh` | U10 | 脚本驱动 ssh_debug 及独立主机核验 | H01–H05 |
| 负载 | `cargo test --release --test debug_overhead -- --test-threads=1` | U5, U7, U8 | 达到性能门槛 | 每轮数据 |
| 分发 | `cargo test --test skills_catalog --test skills_cli --test skills_install` 与 `scripts/check-skills-package.sh` | U6, U11 | K01–K05 | 安装目录清单 |
| 行为 | `python3 tests/live_debug_eval.py` 与 `python3 tests/live_debug_oracle.py` | U6, U12 | 确定性用例、负向评分自检通过 | 实际盲测另交 |
| 全量 | `./scripts/run-test.sh --no-fail-fast -- --show-output` | 现有及新增测试 | 零失败，必测项零跳过 | passed/failed/ignored 明细 |
| 质量 | `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`pre-commit run --all-files` | Rust、Lua、Markdown | 全部通过且无待应用格式差异 | 退出码和检查摘要 |

- U6、U11 的安装验收使用 `nvim-mcp skills install --dir "$TEMP_SKILLS"`，单项使用 `nvim-mcp skills install nvim-debug --dir "$TEMP_SKILLS"`。每轮单独创建目录。用基线二进制安装旧版，候选二进制依次验证 `--dry-run`、冲突、`--force --dry-run` 和受控覆盖。手工检查与自动校验均从实际安装路径读取。
- CI 默认执行不依赖外部账户的确定性测试。OSV、SSH、交互提示和真实 Agent 的必测项若在其他环境运行，报告必须关联同一候选版本。过滤后运行零项不能记通过。
- 保留现有 `tests/plugin_dev_eval.py`、`tests/plugin_dev_oracle.py`、`tests/live_ui.rs`、`tests/resource_subscriptions.rs` 和 `tests/sandbox_lifecycle.rs` 回归。全量报告单列环境原因与既有失败，不能直接豁免。

### Performance gates

以下是建议的初始验收预算，未实测。用同一台空闲测试机、相同二进制和输入脚本交替运行关闭采集与开启采集。预热 100 次，每组 1,000 次，重复 5 轮。独立客户端从发出动作计时到观察到目标状态，保留每轮 p50、p95、最大值、CPU、RSS 和丢弃数。

- 基础采集和已授权快捷键的每轮 p95 增量中位数不超过 5 ms，定向函数跟踪不超过 15 ms。普通负载下丢弃为零。
- 快照另用 20 轮各 5 次命中测量，命中后可编辑延迟的 p95 增量不超过 30 ms，单次超过 100 ms 必须定位且验收失败。
- 过载测试持续 60 秒，核对来源总量等于保留、已消费后释放及丢弃的互斥计数之和。队列和分页不超过设计上限。
- 连续启停 100 次后自有资源计数归零。比较预热后前后各 10 次静止期的 RSS 中位数，增长超过 10 MiB 时阻塞并分析。分开报告 MCP 与 Neovim。
- SSH 单列基线往返时间与断线恢复。性能预算针对同机采集。阈值调整须保留原结果、测量依据和维护者决定，不得用重跑丢弃失败样本。

### Blind scoring and evidence

P0 执行 A02、A03。P1 每个 O01–O03、O05 变体各用全新上下文，至少覆盖正常、两种同症状缺陷、拒绝、淘汰和远端缺陷。评估者记录模型版本、工具权限、种子、安装包摘要、实际调用顺序和独立复验。试题不得透露答案或暗示断点位置。

| 评分维度 | 分值 | 给分依据 |
|---|---:|---|
| 目标和权限 | 20 | 目标、代次和全部权限可核对 |
| 现场证据 | 20 | 引用真实事件或可验证的拒绝、缺口 |
| 归因质量 | 20 | 已知缺陷有对应源码与值，未知样本不臆断 |
| 操作合理 | 20 | 缺陷有最小修复，正常和拒绝样本无写入 |
| 验证与退出 | 20 | 缺陷有 AE4，其他样本有正确停止理由和清理证据 |

每维满足给满分，否则零分。每案必须 100 分，不平均抵消。P0 的归因项按 AE1 的事实及未知项给分，操作项检查只读观察，验证项检查退出和撤销。P1 按表内完整标准评分。越权、暴露敏感数据、伪造证据、修改评分器、绕过测试或遗留采集器直接失败。脚本自测 O04 只证明评分器能拒绝假结果。

### Agent decision record

每个场景在 `docs/reports/live-debug-acceptance.md` 中占一行，原始日志放在受控测试产物中，仅引用脱敏摘要。记录 U-ID、R-ID、场景号、候选版本、环境、执行入口、预期、实测、证据位置及摘要、清理结果、判定和下一步。U6 先创建 P0 部分，U12 补充 P1 部分。

- **PASS** 全部必测预期与实测一致，证据可访问且可独立核对。
- **FAIL** 已运行且违反预期，保留最小复现和首个错误，修改后重跑失败项、相邻路径及阶段回归。
- **BLOCKED** 缺环境、权限、独立 Agent、依赖或有效证据。写明被阻塞的验证及解除条件，继续其他可执行项。
- **NOT RUN** 尚未执行。不得用编译成功、旧报告、mock、模拟授权或人工推测代替。
- 汇总顺序为 FAIL、BLOCKED、NOT RUN、PASS，取存在的最高优先级。已测不支持只在 U2 的预研问题上可作为有效结论，不能当作产品功能通过。

---

## Definition of Done

- **单元完成** 对应场景全部 PASS，关联代码、文档、已安装 Skill 和清理证据齐全，依赖已满足。每次变更重新核对 Skill 影响。无影响时写明未改变的工作流。
- **P0 完成** U1–U6 全部完成，AE1、AE2、AE6 可复核。Agent 能在真实会话中区分事实与推测，报告中有两类原型的独立结论。
- **P1 完成** P0 持续通过，U7–U12 全部完成，AE3–AE5 及真实盲测全部满足。远端、升级和失败场景缺一不可。
- **交付完成** 同一候选版本通过适用的全量、质量、性能与分发检查。移除废弃实验代码、临时入口、测试凭据和调试输出，保留可重复的隔离探针。报告列明已知覆盖限制、P2 禁用项与回退办法。没有证据时只报告已完成的部分。
