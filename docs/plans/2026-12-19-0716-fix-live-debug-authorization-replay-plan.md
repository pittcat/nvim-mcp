---
title: "Neovim Live Debug Authorization and Replay Fixes - Plan"
type: fix
date: 2026-12-19
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
origin: docs/plans/2026-12-18-2323-feat-neovim-live-lua-debugging-plan.md
execution: code
---

# Neovim Live Debug Authorization and Replay Fixes - Plan

## Goal Capsule

- **目标** 编辑者能控制调试数据的范围和保留时间，诊断者能分清采集失败、证据缺失和可信的复现结果。
- **手段** 在目标端过滤数据，统一关闭会话，在回放前复核授权和证据范围（KTD2–KTD6）。
- **依据** [原功能计划](2026-12-18-2323-feat-neovim-live-lua-debugging-plan.md)规定产品边界。[原验收报告](../reports/live-debug-acceptance.md)记录历史结果。本计划使用独立的 R、U、KTD 编号，沿用原计划场景编号。
- **交付** 一个修复 PR，按下列依赖拆分提交。实施者提供同版本测试、安装证据和清理回执，维护者决定合并与发布。
- **停止条件** 不能确认目标、授权、源码或数据范围时暂停相应操作。测试只能使用临时实例和合成数据，发现连接到工作实例时立即停止该测试。

---

## Product Contract

### Summary

先把复现步骤固化为真实 stdio MCP 回归测试，再逐项修复默认错误采集、快照、采集器激活、停止清理和草案回放。每项同时保留正常工作流的正向断言。

### Problem Frame

在本地 HEAD `8e77721` 重新构建后，Neovim 0.13.0、LuaJIT 2.1.1795877850 上的 8 组 Rust 测试共 41 项通过，安装与交互检查 5 项通过。额外探针仍能读到未授权内容，也能让已过期的草案进入实验实例。现有 PASS 只证明既有用例覆盖的条件。

| Review 编号 | 在隔离实例上的观察 | 修复单元 |
| --- | --- | --- |
| P0-01 | 仅开 events、errors，失败搜索的 E486 返回完整搜索词 | U1 |
| P0-02、03 | 仅允许目标文件的 config，debug_stack 仍返回嵌套 token 和调用方同名变量 | U3 |
| P0-04 | 授权目录下指向目录外的符号链接成功设置断点并命中外部文件 | U2 |
| P0-08 | 注入 recorder.start 抛错后，服务端报告 recording，目标队列为 absent | U4 |
| P0-07 | 杀掉 MCP 后立即在目标本地标记并停止，65 秒后仍能从 Lua 队列取到标记 | U5 |
| P0-06 | 采集 3 秒，等待 66 秒后 status 为 closed，read 被拒。带显式确认和有效配置摘要的旧草案仍 verified 且执行完成 | U6 |
| P0-09 | 单次产生 800 条标记，目标丢 288 条，Rust 淘汰 0 条，带 UI 断言的草案仍可执行 | U7 |
| P1-01 | 同一标记区间的断言随屏幕从 first 变成 second，停止后消失 | U7 |
| P1-02 | 设置断点后改写并加载源码，跳过 list 直接执行，旧断点返回新版变量 | U2 |
| P0-05 待确认 | monitor_tick 转为 Frozen 后有提前退出路径。尚未直接测量闲置时 Rust 各缓存的存活量 | U5 |

本机复查材料在 `target/review-8e77721/`，包括 `version.txt`、`tests.log`、`eval.log`、`probe.py`、`variables-errors.log`、`lost.log`、`expiry.log` 和 `ui.log`。这些文件随构建目录清理，后续验收必须能仅靠仓库测试复现。探针用脚本批准临时实例，A04 另用真实 PTY 检查交互。故障注入只证明异常分支，未证明其自然发生频率。

### Requirements

**授权与采集**

- R1. 用户能在目标端看清请求的文件、根目录、字段、快捷键、屏幕文本风险及期限。缺少必要采集器时启动失败且能重试。对应原 R1、R5。
- R2. 默认错误证据保留分类、可验证的位置与发生次数，禁止把输入和异常正文带入采集副本及日志。对应原 R3、R6。
- R3. 变量采集逐帧限制在已授权真实文件和字段内，敏感字段拒绝规则作用于每层对象。对应原 R6、R10。
- R4. 断点关联的文件身份发生变化时，停止交付该绑定的新命中。无法证明加载版本时明确标明限制。对应原 R9–R11。

**保留和回放**

- R5. 正常停止后允许在原授权读期内查看已批准的副本。撤销、到期、断连、换代或清空后，任何受管接口均不能继续读取或新启动旧草案。对应原 R4、R6、R7、R12。
- R6. 诊断者只能从请求区间取得有出处的 UI 断言。缺失、无法归属或覆盖不完整的证据必须阻止自动执行。对应原 R2–R5、R12。
- R7. 保留独立沙箱信任确认、原有无草案回放和非阻塞编辑能力。对应原 R8、R10、R13。
- R8. 安装和升级后的 Skill 能引导用户处理脱敏、授权拒绝、来源变化与草案缺口。对应原 R14–R16。

### Scope Boundaries

沿用原 A1 编辑者、A2 诊断 Agent、A3 独立评估者的分工。F1 采集、F2 定位与隔离复现是本次修复范围。F3 远端和 F4 盲测沿用原验收条件。保留原计划对任意 RPC 客户端的信任边界，禁止以 `exec_lua` 绕过受管工具拒绝。

不新增持久录像、全量输入、表达式求值或工作实例暂停能力。只保留授权范围内有限的帧证据。没有跨会话留存需求，不引入磁盘缓存。原 P2 功能及无关风格清理另行处理。

---

## Planning Contract

### Key Technical Decisions

- KTD1. **另存修复和复验记录。** 保留原计划与历史报告，按提交关联修复前后结果。(session-settled: user-directed — chosen over editing the original plan: preserve the original scope and acceptance history)
- KTD2. **数据进入队列前裁剪。** 错误和栈只复制允许字段。Rust 拒绝不符合约定的载荷，避免事后遮蔽留下原始副本。日志排除策略参考 [OWASP Logging Cheat Sheet](https://cheatsheetseries.owasp.org/cheatsheets/Logging_Cheat_Sheet.html#data-to-exclude)。
- KTD3. **授权固定在批准时的真实路径。** 相对路径以目标 cwd 解析，保留原路径供复核。按 [Rust canonicalize](https://doc.rust-lang.org/std/fs/fn.canonicalize.html) 解析符号链接后逐组件比较。禁止解析失败回退到词法前缀。路径身份与磁盘摘要分别检查，磁盘摘要不能证明已加载字节码版本。
- KTD4. **关闭与释放分开记录。** 先阻止新读取和提交，再释放自有资源。沿用 confirmed、pending、failed 回执，所有异步返回都要复核会话代次，迟到结果不得写回已清空的缓存。
- KTD5. **回放在实际启动前再次授权。** 草案哈希校验内容，原会话校验读取资格，沙箱摘要校验配置。三项独立判断，任何一项失败都不得执行第一步。
- KTD6. **以接收序号固定证据。** 授权期间只把完整帧的有界副本及出处关联到时间线。目标丢失使用 source_seq，Rust 淘汰使用 receive_seq。缺少映射时保守记录缺口，禁止直接比较两种序号。

### High-Level Technical Design

**所有权与数据流**

```mermaid
flowchart TB
  N[Neovim local consent] --> L[Lua recorder and runtime]
  L --> Q[Filtered queue and hits]
  Q --> S[Rust recording session]
  N --> U[Authorized UI channel]
  U --> S
  S --> T[Timeline and frames]
  S --> H[Stack reads]
  T --> D[Reviewed draft]
  D --> E[Isolated experiment]
```

**状态与保留**

```mermaid
stateDiagram-v2
  [*] --> Pending
  Pending --> Recording: confirmed installation
  Pending --> Closed: refusal or rollback
  Recording --> Frozen: stop or capture deadline
  Frozen --> Closed: read deadline
  Recording --> Closed: invalidate or clear
  Frozen --> Closed: invalidate or clear
  Closed --> [*]: release evidence
```

**启动与回收协议**

```mermaid
sequenceDiagram
  participant A as Agent
  participant S as MCP
  participant N as Neovim
  A->>S: start
  S->>N: reserve and display exact scope
  N-->>S: local decision
  alt denied or timed out
    S->>N: release reservation
    S-->>A: refusal
  else approved
    S->>N: activate approved collectors
    alt valid receipt
    S-->>A: recording
    S->>N: final pull and acknowledgement on stop
    S->>N: release owned collectors
    N-->>S: release receipt
    else failure
    S->>N: rollback owned resources
    S-->>A: refusal and cleanup evidence
    end
  end
```

**草案决策**

```mermaid
flowchart TB
  A{Session readable?} -->|No| X[Reject]
  A -->|Yes| B{Range complete?}
  B -->|No| G[Report gaps and block replay]
  B -->|Yes| C{Draft and sandbox confirmed?}
  C -->|No| X
  C -->|Yes| D{Still authorized at dispatch?}
  D -->|No| X
  D -->|Yes| E[Run in experiment]
```

### System-Wide Impact

保留工具名和原有必填参数。旧插件若无法保证过滤、回执或授权展示，应在启动受影响能力前报告不兼容。升级 MCP 与目标 Lua 插件后再启用这些能力。回退时停用受影响采集，保留静态检查和原有独立 UI 授权。

Hook 内禁止文件读取、RPC、用户回调及元方法求值。来源复核置于 Hook 外。原计划 KTD4–KTD6 的预算适用于新增副本，测试须覆盖 UI、快照和事件同时启用。

---

## Implementation Units

### U1. Minimize error evidence

**目标与依赖** P0，R2，无前置。先用原 C03 未执行的失败搜索建立负例。

**文件** `lua/nvim-mcp/recorder.lua`、`tests/debug_capture.rs`、`tests/debug_timeline.rs`。C03 检查数据边界，C04、C05 和 T05 保证错误仍能被观察。

**方案** 按 KTD2 改造 poll_messages。增量比较仅保留有界的行指纹与计数，禁止长期缓存原始 messages。保留 message 字段的安全摘要，解析失败时返回类别和覆盖限制。同步调整依赖错误正文的断言，改用独立事件序号、错误码与位置核对。

**测试与验收**

1. 仅开 events、errors，提交不存在的搜索词、含假密钥的非法命令和异步报错。队列、基线、read、wait、status、草案和服务端日志均无原文或可重组片段。
2. 相同错误连续发生两次仍计两次。启动前旧错误不重报，清空历史出现 gap，清空后的新错误能唤醒等待者。
3. 无消息的异常保留不可观测说明。关闭 UI 权限时不返回屏幕文本，保留用户在 Neovim 自己的消息历史。

### U2. Bind breakpoints to approved sources

**目标与依赖** P0 路径越界、P1 来源变化，R3、R4，无前置。

**文件** `src/server/debug/source.rs`、`src/server/debug/breakpoint.rs`、`src/server/debug/recording.rs`、`lua/nvim-mcp/runtime.lua`、`tests/debug_calls.rs`、`tests/debug_snapshot_hits.rs`。F03 验证正常别名，B04 增加未调用 list 的命中路径。

**方案** 按 KTD3 统一 calls 与 variables 的路径判断。准备授权时解析文件和根，绑定时保存真实路径及内容基线。处理命中、冻结和首次交付前核对绑定，变化时移除对应断点、丢弃未验证值并报告 source_changed。只对明确授权的文件预计算别名，禁止 Hook 依赖目录字符串前缀扩大权限。

**测试与验收**

1. 根内链接指向外部、目录链接跳出、链接改指和无法解析分别拒绝。根内合法别名仍可命中，同名前缀目录不可命中。
2. 绑定后修改并重新加载文件，直接触发再调用 wait、read、stack。不能把新版值当成旧绑定下的有效快照，其他断点保持可用。
3. Covers AE3. 未变化的文件保留准确行号和变量。预加载版本未知时显式标注，禁止从当前磁盘猜测加载版本。

### U3. Filter every frame and nested value

**目标与依赖** P0，R3、R7，依赖 U2。

**文件** `lua/nvim-mcp/runtime.lua`、`src/server/debug/stack.rs`、`src/server/debug/recording.rs`、`tests/debug_snapshot_hits.rs`。同时检查目标 hit 副本和 MCP 返回，避免只遮蔽输出。

**方案** 在 process_line 中先确定每帧来源，再读取授权局部变量及 Upvalue。来源不明或越界的帧只留安全位置与受限原因，禁止返回动态 chunk 正文和变量引用。safe_value 在递归前检查规范化字段名，敏感键对应值不进入引用表或副本。沿用原值数、深度、字节及命中次数上限。

**测试与验收**

1. 只授权目标文件 config。其 width 可读，嵌套 token、apiKey、private_key 和外部调用方的同名局部及 Upvalue 均不可读。
2. 检查活跃、冻结及跨帧引用。循环表和共享引用不产生额外读取，带副作用的元方法调用数为零。
3. Covers AE3. 命中后立刻修改原表，已授权值仍为命中时副本。独立客户端可立即编辑，超限返回明确截断原因。

### U4. Verify consent and collector receipts

**目标与依赖** P0 激活回滚、P1 确认窗口，R1、R7，依赖 U1–U3 的过滤契约。

**文件** `lua/nvim-mcp/ui.lua`、`lua/nvim-mcp/recorder.lua`、`src/server/debug/recording.rs`、`tests/debug_session.rs`、`tests/live_debug_eval.py`。S05 注入真实异常，A04 用 PTY 核对可见内容。

**方案** 将规范化后的范围与一次性确认绑定。展示实际目录、变量名、快捷键、期限和可见文本风险，长列表允许完整查看。区分模块缺失、调用抛错、空结果和明确失败。Lua 与 Rust 均核验所有者及所请求能力的安装结果，UI 单独检查首帧。失败只回滚当前所有者，清理失败保留回执。

**测试与验收**

1. 让 start 抛错、返回 nil、返回缺项回执或在安装部分监听后失败。启动明确拒绝且下一次正常启动成功，原 UI 授权和第三方 Hook 不受影响。
2. Covers AE6. 真实 PTY 同意、拒绝、关闭、超时分别验证。旧插件、篡改过滤条件或身份换代均不能获得新增范围。
3. 仅请求 UI 与默认采集分别成功。运行中拉取失败或队列意外缺失返回覆盖缺口，不能显示成普通空时间线。
4. 使用原 protocol 2 插件与新版服务端配对。仅凭原有 scopes 无法证明新过滤规则生效，须核对新增能力声明或协议版本。缺少保证时在安装前拒绝，原有独立 debug_ui 仍可用。

### U5. Close and purge both sides

**目标与依赖** P0，R5、R7，依赖 U4。先验证 P0-05 的空闲路径，再根据实测调整监控退出条件与注册表保留策略。

**文件** `src/server/debug/recording.rs`、`src/server/debug/session.rs`、`lua/nvim-mcp/ui.lua`、`lua/nvim-mcp/recorder.lua`、`lua/nvim-mcp/runtime.lua`、`tests/debug_lifecycle.rs`、`tests/debug_timeline.rs`。进程测试证明外部行为，Rust 模块内测试观察无请求时的缓存和所有者计数。

**方案** 集中处理 refresh_session、monitor_tick 和主动停止的状态转移。冻结后保留到期唤醒和撤销检查，读期取剩余授权与 60 秒的较小值。目标本地停止后独立计时销毁临时队列，收到释放回执可提前清理。关闭时按 KTD4 清空事件、UI、栈、草案及关联缓存。需要幂等回执时只保留有界的最小状态。

**测试与验收**

1. 分别经本地停止、自然截止、MCP 停止进入冻结。读期内有效，截止后无需请求触发清理。先检查内部缓存计数再调用 status，避免刷新掩盖结果。
2. 复现先杀 MCP 再立即本地停止，以及相反顺序。独立 Neovim 客户端在截止后查询原 handle，队列、命中副本和计时器均已释放。另验活动期间单纯失联的原租约行为。
3. Covers AE2. 等待中撤销、换代与最后一次拉取并发，迟到回执不能复活数据或清掉新会话。重复 stop、clear 保持幂等，用户窗口、缓冲区、监听器不变。

### U6. Recheck draft authorization

**目标与依赖** P0，R5、R7，依赖 U5。

**文件** `src/server/debug/tools.rs`、`src/server/debug/recording.rs`、`src/server/debug/replay.rs`、`tests/debug_replay.rs`。V04 覆盖实际实验启动边界，V05 固定旧请求契约。

**方案** 草案生成、缓存写入、回放取用和执行前共用有效期及代次检查。按 KTD5 在最后一次异步准备后核对授权，关闭与执行准入必须有确定先后。不得持有会话锁等待整个回放。已启动的实验沿用原超时与销毁语义。

**测试与验收**

1. 3 秒采集生成有效草案，等待 66 秒，携带正确步骤、确认和配置摘要请求回放。分别先读与完全不读，两组均拒绝，沙箱第一步执行次数为零。
2. 生成后撤销、断连、换代、清空，或在准备阶段关闭会话。验证拒绝原因、零副作用与沙箱销毁回执。
3. 正常冻结读期内仍能确认回放。修改步骤、配置或缺确认继续拒绝，无 draft 的旧请求维持 V05 行为。

### U7. Preserve range and loss evidence

**目标与依赖** P0 丢失事件、P1 历史帧，R6、R7，依赖 U5、U6。

**文件** `src/server/debug/recording.rs`、`src/server/debug/timeline.rs`、`src/server/debug/replay.rs`、`tests/debug_timeline.rs`、`tests/debug_replay.rs`。T03 核对两端计数，V03 检查缺口确实阻止执行。

**方案** 按 KTD6 记录目标端丢失区间、独立 gaps 和帧出处。按完整帧序号去重，在事件或标记处固定当时已接收的帧引用。无事件但存在可信帧的场景也要有可定位的接收序号。草案只引用区间内的证据，哈希覆盖证据标识和缺口。停止后释放 UI 通道并在授权读期内保留有界副本。

**测试与验收**

1. 同一批 800 条标记触发目标溢出，Rust 无淘汰。核对来源数、保留数和丢失数，断言有 gap、auto_executable 为 false，提交回放仍被拒。另测仅 Rust 淘汰和两端同时丢失。
2. 固定同一标记区间，画面从 first 变为 second 后再次生成草案，停止后再读。三次只能引用 first。缺帧、帧淘汰或来源不可信时返回明确缺口，禁止借用后续画面。
3. 未授权 UI 的纯快捷键流程不要求帧。可证明与所选区间无关的丢失不阻塞完整区间，来源无法判断时明确报告。
4. Covers AE1 / AE4. 原短暂浮窗事件可定位。固定输入下坏版失败、修复版通过、回退版同因失败，正常宽度对照全部通过。

### U8. Verify installed workflows and publish evidence

**目标与依赖** P1，R1–R8，依赖 U1–U7。报告按 KTD1 独立保存。

**文件** `docs/tools.md`、`docs/usage.md`、`docs/neovim-config-zh.md`、`skills/shared/live-debug.md`、`skills/shared/lua-runtime-debug.md`、`skills/shared/connection-safety.md`、`skills/nvim-debug/SKILL.md`、`skills/nvim-plugin-dev/references/regression.md`、`tests/live_debug_eval.py`、`tests/skills_install.rs`、`tests/skills_catalog.rs`。新增 `docs/reports/live-debug-fix-verification.md`。

**方案** 每个行为改动同步更新关联说明，最终从安装目录核对工具 schema、示例及失败分支。复用 `src/skills/catalog.rs` 既有资产映射，若增加资产则同步登记并验证安装。安装测试不能代替目标 Lua 插件版本检查。

**测试与验收**

1. 在不同临时目录用 `03a436a` 二进制执行真实旧版安装，再用候选版验证预览、冲突、强制预览和受控覆盖。检查用户文件保留、新引用可打开、预览无写入。另验全新安装与单装 nvim-debug。
2. Covers AE6. nvim-mcp、nvim-debug、nvim-plugin-dev 分别验证连接确认、受限变量、完整草案与过期拒绝。拒绝后不能建议绕过。
3. nvim-config-fix、nvim-performance、nvim-lsp-debug 验证按需申请、来源变化及安全降级。nvim-context 保持只读。generate-safe-nvim-lua、rewrite-unsafe-nvim-lua 复核共享安全说明及原脚本检查。
4. 每个复验条目记录候选提交、场景、期望、观察和清理结果。标明原 C03、B04、B05、S05、T06、V03、V04、A01、K02 的新增条件，避免沿用旧结论。

---

## Verification Contract

所有测试使用隔离 HOME、XDG、工作目录、socket 和无凭据临时配置。新用例先在 `8e77721` 记录失败，再在同一个修复候选版本复测。合成标记通过夹具注入，失败日志只记录是否匹配、位置和计数。真实时间用例保留一次，竞态和边界补充可控时钟测试。

| 检查 | 仓库入口 | 通过条件 |
| --- | --- | --- |
| 基础协议 | `cargo test` 的 debug_session、debug_capture、debug_timeline、debug_lifecycle | 原有及新增负例均执行，分别核对 Lua 和 Rust 清理 |
| 运行时 | debug_probe、debug_calls、debug_snapshot_hits、debug_replay | 保留非阻塞编辑、Hook 所有权、原 V01–V05 及新增场景 |
| 性能 | release 模式 debug_overhead | 沿用原计划 Performance gates，额外记录快照、帧与事件合计容量，100 轮后无资源残留 |
| 容量 | T03、T04、B06、V03 | 目标队列 512 条或 512 KiB，Rust 会话 2,000 条或 4 MiB 含帧和快照，页 100 条或 64 KiB，摘要 4 KiB |
| 分发与行为 | skills_catalog、skills_cli、skills_install、`scripts/check-skills-package.sh`、`tests/live_debug_eval.py`、`tests/live_debug_oracle.py` | 新装和真实升级均有正反例，PTY 撤销可复核，脚本与独立评估分列 |
| 公共回归 | `scripts/run-test.sh` 快速及全量、live_ui、resource_subscriptions、sandbox_lifecycle | 同环境留存首次失败和基线对照，记录全部 ignored，禁止只取重跑成功值 |
| 质量 | `nix develop .`、`cargo fmt --check`、全目标全特性 Clippy 拒绝警告、StyLua、`pre-commit run --all-files` | 无警告、无待应用格式差异，缺工具记录 BLOCKED |
| 外部验收 | `scripts/check-ssh-debug.sh`、原 H01–H05、K05、A02/A03、O01–O03/O05 | Covers AE5. 独立主机、Nix 包、独立 Agent 证据分别按原计划核验，缺环境保留 BLOCKED |

原 `tests/common/ui_scenarios.rs` 的 statusline 断言在 `03a436a` 与 `e9936f4` 均失败。对新候选重新对比。其他并发失败需独立复核，不能据此归为历史故障。

---

## Definition of Done

- **单元完成** 每个已复现缺陷有可重复的修复前失败及修复后通过证据，正向对照持续通过。P0-05 以无请求时的内部资源证据判定，未复现则记录原因和保留测试。
- **修复完成** U1–U8 的验收记录能在干净检出中复核。无未解释的权限扩大、敏感内容返回、过期执行或新增回归。清理临时探针、废弃代码、调试输出、实验目录及进程。
- **发布判断** 只有同一候选通过原计划适用门禁，才能声明原功能 P0–P1 完成交付。报告分别列出 FAIL 和 BLOCKED，既有失败、外部环境缺失均不得自动豁免。
