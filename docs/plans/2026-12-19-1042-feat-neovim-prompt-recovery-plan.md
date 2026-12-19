---
title: Neovim Prompt Detection and Safe Recovery - Plan
type: feat
date: 2026-12-19
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Neovim Prompt Detection and Safe Recovery - Plan

## Goal Capsule

- **Objective** 调试第三方插件时，用户能及时知道命令在等什么，处理提示后能拿到同一次调用的结果，无需冒险再执行一次更新。
- **Means** 原生模式探测、可续等的执行记录和受限自动解除，见 KTD1–KTD5。
- **Authority** 用户授权与仓库安全约束优先。产品行为以 R 条款为准，技术选择以 KTD 为准。
- **Stop conditions** 无法证明提示归属或输入安全时停止自动动作。U1 未证明至少一个真实自动解除路径时，保留诊断工作并报告 R4 受阻，不得以仅捕获输出宣布完成。
- **Execution profile** 一个 PR，先验证 UI 下的可行性，再接入工具和 Skills。实施者提交验证证据，维护者决定合并与发布。

---

## Product Contract

### Summary

首版让 MCP 在 Lua 调用未返回时识别交互等待，并让 Agent 续等同一次调用。用户可显式开启普通 Enter 提示的安全自动解除。

### Problem Frame

第三方插件可能先完成安装，再通过多行消息触发 Neovim 的回车提示。此前在带 UI 的 Neovim 0.13.0 中复现了原 RPC 未返回、另一条请求仍可响应、模式为 `r` 且 `blocking=false` 的组合。只看连接或等待超时会让 Agent 误判任务进度。截图不能确定外层客户端另有多少调度延迟。

### Key Decisions

- **首版交付受限自动解除**。Governs R4, R5 (session-settled: user-directed — chosen over observation-only v1: resolve routine message pauses during plugin debugging).
- **用户显式开启，默认观察**。Governs R3, R4, R5 (session-settled: user-approved — chosen over automatic input by default: preserve control of the shared editor).

### Requirements

**观察与执行**

- R1. 分开报告连接、探测响应、编辑器交互和原请求结果。附证据来源和采样时间，区分观察、推断与未知。
- R2. 受监控调用在等待期间主动探测。即使客户端无法同时发第二次调用或显示进度，也能及时看到等待原因和下一步。
- R3. 保留旧调用的参数、结果、错误与超时语义。新流程默认只观察，按同一执行标识重复查询不重复提交代码。

**恢复与授权**

- R4. 显式开启且确认当前请求拥有普通回车提示时，首版能自动解除已出现的提示并取回结果。报告实际动作和拒绝原因。
- R5. 已存在、归属不明、变化中或失去授权的提示交给用户。分页、密码、输入框、覆盖、授权和选择确认永不自动作答。不得改变用户的全局消息设置。
- R6. 原请求超时、取消等待、连接替换和执行失败各自有明确结果。无法确定副作用时提示先核实，禁止自动重试。执行记录不能跨会话或连接代次泄露。

**工作流**

- R7. 随包 Skills 指导 Agent 预检、捕获非交互输出、识别等待、解释不确定性及续等。自定义浮窗和输入框可作诊断线索，不能据此授权输入。

### Acceptance Examples

- AE1. Covers R1–R3. 模拟更新先将计数加一再打印多行。客户端收到等待提示，用户按一次 Enter 后，续等取得原值，计数仍为一。
- AE2. Covers R4, R5. 同一夹具在合格环境开启自动解除，先观察到真实 `r`，随后无人按键也能完成。紧接的确认框保持未选择。
- AE3. Covers R5–R7. 用户先行解除、切到另一个提示或连接被替换，旧操作不得向新界面输入。Agent 说明最后一次有效证据。

### Scope Boundaries

首版覆盖 `exec_lua` 和独立状态查询。无需改第三方插件。排除全局关闭提示、通用发键工具和自动重放。持久化执行日志会留存插件返回的敏感数据，只有出现跨进程恢复需求才重新评估。

#### Deferred to Follow-Up Work

其他 MCP 工具复用监控、针对具体选择器的适配和客户端进度增强留待后续。首版不依赖它们。

---

## Planning Contract

### Key Technical Decisions

- KTD1. **原生快请求**。在 `src/neovim/client.rs` 的连接快照上直接调用 `nvim_get_mode`，与执行并发。每条连接最多一个未决探测，单次预算 200 ms，超时后合并后续请求，直到迟到回复或连接销毁。避免堆积已经放弃的 RPC。普通 Lua 环境检查只补充可用线索，不占用此路径。依据 [Neovim API](https://neovim.io/doc/user/api/#nvim_get_mode()) 和 [mode()](https://neovim.io/doc/user/vimfn/#mode())。
- KTD2. **保留原调用所有权**。沿用 `src/server/core.rs` 的会话私有状态和 pinned generation。受监控调用由会话任务持有原 RPC，订阅者只等待状态变化。发送前原子预留位置，按目标同一会话最多一个活动任务。其他会话存在时不能据此推断独占。完成路径复用 `src/server/tools.rs` 的格式转换和 `drain_for_exec_lua`，只执行一次。先停止自动动作，再做有界收尾。
- KTD3. **分离两种期限**。监控模式要求提供有限正数 `timeout_ms`，从接收开始计时，最长 600 秒。首次返回预算 2 秒，首次探测在 500 ms，随后每 500 ms 采样，疑似提示间隔 100 ms 复核。状态改变立即唤醒订阅者。续等最长 30 秒，不延长原期限。原期限届满后放弃等待并标记结果未知，Neovim 可能仍在执行。
- KTD4. **自动解除必须绑定提示**。落实 R4, R5。用户在本地为目标显式授权，工具还须逐次请求，两者缺一按观察处理。优先在受控、独占输入的实验 UI 证明实际解除。工作实例要求目标侧能够在消费时校验同一提示并拒绝过期动作。普通原生连接缺少该证明时返回 `manual_required`。依据 [nvim_input](https://neovim.io/doc/user/api/#nvim_input())，按键会排队，远端复查后直接发回车存在误投窗口。(session-settled: user-directed — chosen over deferring safe dismissal: v1 must demonstrate recovery of an active prompt).
- KTD5. **最少留存**。每个会话最多 16 条记录，终态保留 5 分钟，每条序列化结果上限 1 MiB。容量满先清过期记录，再拒绝新提交。超限返回 `result_too_large` 和已知执行状态。只在内存保留原结果，探测日志不写按键、代码、消息正文或结果。断开、换代和会话结束撤销动作并清理记录，旧标识统一返回不可用。

### High-Level Technical Design

**组件与数据流**

```mermaid
flowchart TB
  A[Agent] --> T[MCP tools]
  T --> S[Session execution registry]
  S --> E[Original Lua RPC]
  S --> P[Fast mode probe]
  P --> G[Prompt ownership check]
  G --> D[Guarded dismissal or manual handoff]
  E --> R[Result conversion and capture drain]
  R --> S
  S --> T
```

**工具协议草案**

- `get_editor_state(connection_id)` 返回 KTD1 快照。没有执行标识时不声称某次调用造成提示。
- `exec_lua` 省略 `interaction` 保持旧路径。新增 `observe` 和 `auto_dismiss` 两个显式值。受监控响应统一带 `execution_id`、`revision`、`status`、`elapsed_ms`、`editor`、`action` 和可用时的原结果或错误。工具参数本身不能授予本地权限。
- `execution_status(connection_id, execution_id, action, after_revision, wait_ms)` 支持立即读取或等待更新。比给定版本新或已终结则立即返回。等待到期返回当前快照。检查版本与订阅不能丢失同时到来的通知。
- 初始调用尚未收到标识就被客户端中断时，独立查询只向同一会话同一代次列出活动或近期记录的标识、时间和状态。无法唯一对应时禁止猜测或重发。

**调用顺序**

```mermaid
sequenceDiagram
  participant A as Agent
  participant M as MCP
  participant N as Neovim
  A->>M: monitored exec_lua
  M->>N: preflight then submit once
  M->>N: fast probe during pending RPC
  N-->>M: r, blocking false
  M-->>A: waiting_for_input and revision
  A->>M: wait after revision
  N-->>M: original reply after prompt clears
  M-->>A: original result
```

**执行生命周期**

```mermaid
stateDiagram-v2
  [*] --> preflight
  preflight --> not_started: existing prompt or unavailable baseline
  preflight --> running: admitted
  running --> waiting_for_input: confirmed prompt
  waiting_for_input --> running: prompt cleared
  running --> terminal: reply or deadline
  waiting_for_input --> terminal: reply or deadline
  terminal --> expired: retention ends
```

终态区分成功、Lua 错误、结果转换失败和结果未知。已收到原回复时以回复为准，保留最后 UI 样本及其时间。换代和关闭从任意状态使记录失效。取消单次等待只移除订阅，取消初始 MCP 请求同时撤销自动权限，已发出的 Lua 不保证停止。

**模式与决策**

| 证据 | 解释 | 自动动作 |
| --- | --- | --- |
| `r`，包括 blocking 为假 | 普通回车候选 | 进入 KTD4 检查 |
| `rm` | 分页 | 用户处理 |
| `r?` | 确认 | 用户处理 |
| `c`、自定义浮窗 | 可能交互，结合已有窗口信息 | 只提示可能性 |
| `n` 等其他模式 | 未见原生提示，执行状态独立 | 继续等待原回复 |
| 探测超时 | 响应未知 | 停止自动动作 |
| 通道关闭 | 连接丢失 | 按 R6 处理 |

**自动解除判定**

```mermaid
flowchart TB
  A{Local grant and opt-in?} -->|No| M[Manual]
  A -->|Yes| B{Fresh owned hit-enter?}
  B -->|No| M
  B -->|Yes| C{Same generation and exclusive consumption?}
  C -->|No| M
  C -->|Yes| D[Consume once]
  D --> E{Original reply received?}
  E -->|No| F[Observe only]
  E -->|Yes| G[Complete]
```

### System-Wide Impact

工作实例使用连接代次。实验实例沿用 `src/server/debug/tools.rs` 的 `debug_reproduce_issue` 和 `src/server/debug/replay.rs` 的 Lua、Command 步骤。仅直接提交的步骤可显式请求自动解除，录制草稿不能携带授权。实验执行沿用原步骤期限和结果格式，附加动作证据，按实验句柄失效撤销权限。不得将实验 ID 用作连接 ID。

本地授权由用户在执行前设置，服务端固定该授权上限。不能把同一段待执行 Lua 可写的全局变量当成用户许可。此机制约束 MCP 自身的自动动作，不能隔离任意 Lua 已有的编辑器权限。

### Risks and Alternatives

仅靠 Skill 追加查询会被同步调用挡住。只用 [nvim_exec2](https://neovim.io/doc/user/api/#nvim_exec2()) 捕获输出能预防部分停顿，无法解除已出现的提示。时间接近、连续采样、屏幕文字匹配、只有一个已知 MCP 会话都不能证明提示归属。原生 API 的能力边界是 U1 的首个验证点。

---

## Implementation Units

### U1. Prove safe recovery with a real UI

- **目标与依赖** R1, R4, R5。无前置依赖。先验证安全动作能否成立。
- **文件** `src/neovim/integration_tests.rs`、`src/server/debug/experiment_tests.rs`，新增 `src/testdata/debug/prompt_fixture.lua`。复用 `src/server/debug/sandbox.rs` 的独立 UI 生命周期。夹具验证真实输入消费，不能替代共享实例验证。
- **方法** 以受控命令计数、原回复、模式变化及下一次输入接收者为证据。验证独占 UI 的输入来源、同步命令边界、无其他写入者及无排队输入。引入同一执行内的提示序号。若无法排除异步来源或确认消费归属，禁用该路径。工作实例另测目标侧条件消费，不能用实验实例结果推定支持。
- **验收场景**
  1. Covers AE1. 明确区分输出被捕获、真实等待和原 RPC 返回三个时间点。
  2. Covers AE2. 至少一条受支持路径先进入真实提示再自动解除，后续输入保持空白。
  3. Covers AE3. 在检查与消费之间插入人工回车、定时器切换确认或第二个同类提示，观察不到额外按键。
- **完成证据** 记录版本、UI 后端、可用原语、拒绝条件和事件顺序。没有正例时执行 Goal Capsule 的停止条件。

### U2. Expose fast editor state

- **目标与依赖** R1, R2, R7。依赖 U1 的夹具。
- **文件** `src/neovim/client.rs`、`src/server/tools.rs`、`src/server/core.rs`、`src/server/hybrid_router.rs`，测试放在上述模块及 `src/neovim/integration_tests.rs`。模拟客户端覆盖错误映射，真实连接验证并发。
- **方法** 按 KTD1 扩展客户端 trait 和测试替身，沿用静态工具注册与连接固定模式。窗口线索仅使用已有授权范围的元数据，缺失时标记未知。
- **验收场景**
  1. 原调用等待时仍能读取模式表中的各类状态，未知模式原样保留。
  2. 连续超时不累积探测，迟到回复不覆盖新状态，断连独立报告。
  3. 自定义浮窗和普通命令行均不触发输入，无法获取窗口信息时快请求仍可用。
- **完成证据** 独立工具在 stdio 和 HTTP 可发现，探测全程没有发送按键或调用普通 Lua 作为必要条件。

### U3. Preserve execution and wake waiters

- **目标与依赖** R2, R3, R6。依赖 U2。
- **文件** 新增 `src/server/execution.rs` 及模块内测试，修改 `src/server/mod.rs`、`src/server/core.rs`、`src/server/tools.rs`、`src/server/debug/recording.rs`、`src/server/integration_tests.rs`。时钟测试验证期限，集成测试验证会话隔离和原始结果。
- **方法** 实现 KTD2、KTD3、KTD5，参考 recording 的等待模式。预检失败返回未发送原因。活动记录只允许一次终态写入。禁止持有注册表锁等待网络。先接通观察路径。
- **验收场景**
  1. Covers AE1. 无进度支持的客户端收到中间状态，解除后等待者立即醒来，重复读取计数不变。
  2. 快速 JSON、debug、Lua 异常和不可转换值与旧工具对照，录制收尾只执行一次。
  3. 等待取消、原期限届满、结果先于订阅、回复与探测同时到达均符合生命周期图。
  4. HTTP 会话串用、连接换代、容量用尽、结果过大和过期均不泄露结果或重发代码。
- **完成证据** 原始 RPC 只发送一次，结束或清理后无孤立监控任务。

### U4. Enable guarded dismissal

- **目标与依赖** R4–R6。依赖 U1 和 U3。
- **文件** `src/server/execution.rs`、`src/server/tools.rs`、`src/server/debug/sandbox.rs`、`src/server/debug/tools.rs`、`src/server/debug/replay.rs`、`lua/nvim-mcp/init.lua`、`src/server/debug/experiment_tests.rs`、`src/server/integration_tests.rs`。实验测试验证成功消费，工作实例测试验证拒绝边界。
- **方法** 按 KTD4 将 U1 证明的能力接到同一监控器。实验实例由已有实验所有者经实验执行入口选用，禁止将沙箱暴露为普通连接。工作实例通过本地插件配置授权，缺少插件或能力时说明原因。每次执行最多一次自动动作，消费前复核授权、有效期和提示身份。结果不确定时不再发送。
- **验收场景**
  1. Covers AE2. 在真实工具链验证自动解除与原结果交付，记录动作来源。
  2. Covers AE3. 预先存在提示、人工输入抢先、撤权、取消、超时和重连全都拒绝旧动作。
  3. 密码、覆盖、分页、授权、选择器、伪造提示文字及第二个提示都没有收到自动输入。
  4. 回放草稿尝试继承授权或执行中修改本地许可时，服务端拒绝提升权限。实验销毁后旧回调无效。
- **完成证据** 默认路径零输入，显式路径有正例和拒绝原因，工作实例权限与实验隔离不变。

### U5. Ship and verify agent workflows

- **目标与依赖** R1–R7。依赖 U2–U4。
- **文件** `docs/tools.md`、`docs/usage.md`、新增 `skills/shared/interaction-state.md`、`src/skills/catalog.rs`、`src/skills/install.rs` 和 `src/server/integration_tests.rs`。安装测试覆盖资产，实际 MCP 调用验证示例语义。
- **方法** 参照 `skills/shared/connection-safety.md` 分发独立副本。每次工具、默认值和错误变化同步检查以下工作流。
  - `skills/nvim-mcp/SKILL.md` 负责识别能力、绑定代次和续等。
  - `skills/nvim-debug/SKILL.md` 解释原生模式和自定义 UI 的证据限制。
  - `skills/nvim-plugin-dev/SKILL.md` 演示经授权命令的输出捕获与自动解除条件。
  - `skills/nvim-performance/SKILL.md` 分开报告观测到的交互区间和总耗时，禁止把剩余时间直接归为插件 CPU 时间。
- **验收场景**
  1. 隔离目录分别全新安装和升级四个 Skill，单独安装时引用齐全，示例符合实际工具 schema。
  2. 逐个执行成功和失败流程，覆盖 AE1–AE3、旧服务器缺能力、超时后核实副作用和禁止绕过授权。
- **完成证据** 交付安装清单、示例返回和拒绝证据，注明受阻的环境与检查项。

---

## Verification Contract

- 在 `nix develop .` 环境执行 `./scripts/run-test.sh -- --show-output`。U1、U2、U4 的带 UI 用例必须实际执行，记录版本及跳过原因。仅 headless 结果不满足验收。
- U3 使用可控时钟核对 KTD3。响应正常、期限充足的隔离 UI 中，稳定提示出现后 2 秒内返回交互状态。原 RPC 返回后已挂起的等待者应在 500 ms 内收到结果，外层 Agent 调度延迟单列。
- U4 对每个负例记录实际按键数与后续选择结果。使用临时目录和无副作用夹具，禁止运行真实安装或向日常窗口发键。
- U5 按仓库 CLI 隔离安装和升级，逐项对照发布接口。运行 `pre-commit run --all-files` 与 `cargo clippy --all-targets --all-features -- -D warnings`，检查 Rust、Lua 和 Markdown。

---

## Definition of Done

- U1–U5 各自完成证据齐全，AE1–AE3 均有真实 UI 记录。列明工作实例和实验实例各自支持范围。
- 旧客户端兼容、会话隔离、授权撤销和误输入防护通过。自动解除正例必须证明提示确实出现过。
- 删除试验性旁路、遗留探测任务和临时数据。交付文档、安装验证及所有未通过检查的说明。
