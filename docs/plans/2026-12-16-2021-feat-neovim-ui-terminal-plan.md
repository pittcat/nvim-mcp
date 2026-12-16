---
title: Neovim UI Automation and Terminal Verification - Plan
type: feat
date: 2026-12-16
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Neovim UI Automation and Terminal Verification - Plan

## Goal Capsule

- **目标** 插件开发者能让 Agent 复现一次交互，指出哪一步的可见结果偏离预期，并用同一路径证明修复有效。
- **手段** 在当前 Rust 服务上扩展实验回放和授权观察，分别采集 Neovim 文本网格、PTY 渲染图和桌面窗口像素（KTD1–KTD9）。
- **裁决顺序** 用户确认范围与仓库约束优先。R 定义行为，KTD 定义实现，U 和验收例不得放宽上层约束。
- **交付** 一份 PR，按依赖分单元提交。实施者交付代码、测试、文档和脱敏证据，维护者核验跨平台结果并决定发布。P0、P1、P2 均为完成条件。
- **停止条件** 目标身份不明、授权失效或可能重复输入时立即停止该操作。缺少桌面授权或真实 Agent 环境时继续独立验证，保留未验项并阻止完整验收。

---

## Product Contract

### Summary

Agent 在隔离实例中操作插件，用屏幕条件等待结果，比较变化并联合健康报告定位故障。经用户授权后也能观察或操作指定工作实例。Linux 与 macOS 都要能验证终端渲染和真实窗口。

### Problem Frame

[三项目实测](../reports/2026-12-16-nvim-ui-mcp-comparison.md)中，当前 screen 把「中文ABC」拆成「中 文 ABC」，已有浮窗却附带不正确的说明。一次固定延迟的截图难以判断异步插件何时就绪。另一个项目的 PNG 文件通过了大小检查，中文仍显示方框。开发者需要知道错误出在插件状态、文本还原、字体还是窗口选择。

### Key Decisions

- **全量交付** Governs R9, R10, R11, R12. (session-settled: user-directed — chosen over deferring P2: terminal behavior needs independent evidence)
- **保护工作实例** Governs R6, R7. (session-settled: user-approved — chosen over sandbox-only operation: explicit consent enables live diagnosis)
- **真实验收** Governs R14. (session-settled: user-approved — chosen over mock-only acceptance: actual plugin and agent behavior must be demonstrated)

### Requirements

**P0 · 屏幕与同步**

- R1. 还原单网格文字、模式、光标和实际尺寸，保留真实空格及宽字符列位置，正确处理批量事件和分屏滚动。
- R2. 支持一次性和跨调用持续观察，只交付完整帧，缺帧时明确要求重建基线。
- R3. 按文本出现、消失、下一次刷新、画面变化或空闲等待，超时能定位条件和最后可信帧。
- R4. 按指定基线报告变化行的前后文本、尺寸、光标和模式变化，多读者互不推进基线。
- R5. 保留旧 screen、Lua wait、配置快照和已有实验的默认行为，stdio 与 HTTP 均能发现并调用新增能力。

**P1 · 操作、断言与诊断**

- R6. 默认只操作隔离实验，工作实例须由用户明确授权具体目标、期限和观察或输入权限。
- R7. 工作实例可按键、观察、等待、比较和断言，撤销后立即停止新请求，结束时只释放自有 UI。
- R8. 提供当前页浮窗几何信息和可组合的屏幕断言，失败返回步骤、实际值、期望值与证据来源。
- R9. 汇总启动消息、组件健康、插件加载状态及诊断，区分未安装、未采集、部分失败与实际错误。

**P2 · 终端**

- R10. Linux 与 macOS 均能创建受管 PTY，收发按键、调整行列、读取终端文字并生成 PNG。
- R11. 两个平台均能启动、控制、调整和关闭专属真实终端，按窗口采集真实像素并标明来源。
- R12. RPC 受阻时可以独立取证并显式恢复，未知输入结果不得自动重发。

**贯穿全程**

- R13. 各会话隔离，取消、过期、崩溃和退出可回收资源。敏感画面不进入默认日志和公共产物。
- R14. 用真实插件、真实 Agent、跨平台窗口与故障注入证明功能，并为每个场景保留可复核结果。

### Actors and Key Flows

- A1. 插件开发者指定配置、目标和权限，核对异常证据。
- A2. MCP Agent 根据能力清单选择后端，驱动交互，报告证据和未验项。
- A3. 维护者在隔离机器和桌面会话执行回归，审定基准图变化。
- F1. A2 创建实验 → 读初帧 → 发键 → 等文字 → 比较 → 断言 → 关闭，对应 R1–R5、R8。
- F2. A1 核对目标并授权 → A2 附加 → A1 撤销 → A2 验证失效，对应 R6、R7、R13。
- F3. A2 收集健康摘要 → 在副本中复现 → 修复后复跑 → A3 核查证据，对应 R9、R14。
- F4. A3 启动桌面环境 → A2 分别验证 PTY 和专属窗口 → 注入阻塞 → 恢复并回收，对应 R10–R13。

### Acceptance Examples

- AE1. Covers R1, R3, R8. 50×10 网格写入「中文ABC」，第 2 行第 4 列打开 12×1 的「浮窗OK」，两处原文均可命中，关闭后消失。
- AE2. Covers R2, R4. 两个读取者用同一帧比较同一目标帧得到相同结果，过期引用不会偷偷改用最近一帧。
- AE3. Covers R6, R7. 两个同项目实例中只授权一个，重连后旧授权失效，另一个实例保持原状。
- AE4. Covers R9. 一个组件超时且另一个返回错误，摘要保留两项原因，不能显示全部健康。
- AE5. Covers R10, R11. 同一中文样例产生来源不同的两张 PNG，任一为空白、方框或错误窗口均失败。
- AE6. Covers R12, R13. 输入已生效但响应丢失，恢复后缓冲区仅出现一次目标文本，工作实例未退出。

### Scope Boundaries

真实窗口首个适配器选 Kitty，覆盖 Linux X11 与 macOS。Wayland 走用户选择窗口的门户，无法验证来源时明确拒绝。授权工作实例使用 Neovim UI 通道，桌面抓图仅限服务启动并核验的专属窗口。暂不控制任意已有终端、抓整屏、支持 Windows 或重建 ext_multigrid 合成器。若单网格无法解释指定插件的可见结果，再单独评估多网格。保留已有 Lua 执行边界，新增授权不能把已有的任意代码接口变成安全沙箱。

---

## Planning Contract

### Key Technical Decisions

- KTD1. **复用服务**。R5 通过扩展 `debug_sandbox` 的创建选项与 Step 实现。新增 `debug_ui` 管工作实例，健康汇总扩展 `debug_check_health`，不复制第二套连接注册表。(session-settled: user-approved — chosen over a new MCP project: reuse session ownership and preserve client compatibility)
- KTD2. **有序归并**。在 `src/neovim/client.rs` 的 handle_notify 单独分流已注册的 redraw。锁定的 nvim-rs 0.9.2 逐条等待通知处理。接收路径不做 RPC、编码或等待消费者。按[UI 事件协议](https://neovim.io/doc/user/api-ui-events.html)顺序处理每组参数，写入可变网格，flush 后发布不可变帧。单格保留文本、续格和高亮编号。行尾裁剪仅用于兼容输出。借鉴 [kjoonha 事件处理](https://github.com/kjoonha/nvim-ui-mcp/blob/bc6759f/src/ui/event-processor.ts)。
- KTD3. **基线与负载**。帧引用绑定 MCP 会话、目标代次和递增序号。每个观察器最多保留 32 帧或 16 MiB，先到即淘汰旧帧，当前帧超限明确报错。最大 500×200，单次文本结果预算 256 KiB，超限按固定帧分页。队列溢出或错误增量使当前代次失效，重新附加并等首帧。条件等待独立于历史淘汰，逐帧检查，禁止只轮询最新值。
- KTD4. **等待边界**。文本条件先订阅再检查当前帧，变化条件接受动作前基线，下一次刷新要求序号递增，空闲按最后一次刷新计时。沿用 30 秒步骤上限，单调时钟覆盖排队和清理前的操作。等待超时、目标退出和取消分别报告。差异的文本变化与仅光标或模式变化分开。纯颜色变化交给视觉断言。
- KTD5. **授权归属**。R6、R7 使用独立 RPC 通道和本地 Neovim 插件的人工确认界面。提示会话、目标、尺寸影响、操作范围及期限，拒绝默认选中，支持随时撤销。使用一次性挑战绑定连接代次、进程身份和会话，审批超时或插件缺失即拒绝。授权默认 5 分钟，无隐式续期。每次发送前复核，断连和撤销唤醒等待者。输入权限等同允许任意编辑器操作，提示风险。[附加 UI](https://neovim.io/doc/user/api.html#nvim_ui_attach()) 沿用已有尺寸，禁止对工作实例主动 resize、自动恢复按键或进程管理。(session-settled: user-approved — chosen over sandbox-only operation: target-specific approval permits live UI diagnosis)
- KTD6. **分离两种时钟**。复用 `src/server/lua/debug/observe.lua`，一次读取当前页窗口、浮窗配置和实际屏幕位置。记录探针前后帧号，跨帧重试一次仍不稳定就标记不一致，联合断言不得误报成功。健康检查会执行代码的部分使用已确认配置的独立副本。
- KTD7. **终端独占**。PTY 与真实终端分别启动带私有监听地址的 TUI，去掉 headless 参数，不额外挂载网格 UI。沿用 SandboxSpec 的私有 XDG、信任摘要及销毁路径。拟用 [portable-pty](https://docs.rs/portable-pty/latest/portable_pty/trait.MasterPty.html) 管理大小和唯一读写所有权，vt100 解析字节流，独立记录输出代次。参照 [InfJoker 的 PTY](https://github.com/InfJoker/nvim-mcp/blob/35d4910/nvim_mcp/pty.py)，关闭前先停止读取，避免线程读取已释放句柄。
- KTD8. **图像来源**。PTY 用固定字体、CJK 回退、字形布局和 PNG 编码生成模拟图。真实窗口用 [Kitty 私有控制通道](https://sw.kovidgoyal.net/kitty/rc_protocol/) 定位专属实例。Linux X11 按窗口获取图像，macOS 用 [ScreenCaptureKit 单窗口过滤](https://developer.apple.com/documentation/screencapturekit/sccontentfilter)，Wayland 用 [ScreenCast 门户](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html) 限窗口源。权限不足绝不降级成全屏或模拟图。
- KTD9. **生命周期**。沿用 DebugSession 和 SandboxHandle。将取消信号置于实验操作锁外，销毁先取消再等锁。阻塞恢复通过独立控制路径到达终端所有者。私有图像按会话持有，默认返回元数据和引用，显式读取才通过 MCP image 内容返回。编码前以安全乘法核验总像素 ≤ 1,600 万，限制解码端同等规模。单图上限 8 MiB，每会话 32 MiB，过期或销毁删除。禁止任意输出路径。
- KTD10. **发布证据**。R14 用固定插件版本和可重复的真实 Agent 任务验证，保留失败对照。(session-settled: user-approved — chosen over mock-only acceptance: verify real interaction and cleanup)

### High-Level Technical Design

**组件和所有权**

```mermaid
flowchart TB
  MCP --> DebugSession
  DebugSession --> SandboxHandle
  DebugSession --> LiveGrant
  LiveGrant --> DedicatedRPC
  DedicatedRPC --> Grid
  SandboxHandle --> Grid
  SandboxHandle --> PTY
  SandboxHandle --> Kitty
  PTY --> Renderer
  Kitty --> WindowCapture
  Renderer --> Artifacts
  WindowCapture --> Artifacts
```

**能力矩阵**。创建或附加后返回实际支持项，调用不支持的能力在产生副作用前失败。

| 模式 | 文字来源 | 输入 | 调整尺寸 | 图像 |
|---|---|---|---|---|
| 默认实验 | 临时 grid | 旧 keys | 临时采样尺寸 | 无 |
| 持续实验 | grid | keys | UI resize | 无 |
| 工作实例 | 独立 grid | 需输入许可 | 禁止 | 无 |
| PTY | VT 屏幕 | 终端写入 | PTY | 模拟 PNG |
| 桌面 | Kitty 可见文本 | 专属窗口 | OS 窗口 | 原生 PNG |

**接口草图**。以下名称指导 schema 设计，旧参数缺省行为按 R5。

| 入口 | 请求意图 | 返回关键证据 |
|---|---|---|
| debug_sandbox plan/create | ui_backend、rows、cols、终端选择 | trust_digest、实际能力、experiment_id |
| run 的 screen | 全帧或指定帧分页 | frame_id、source、lines、cursor、mode、size |
| screen_wait | condition、text、since、timeout_ms、idle_ms | matched_frame、elapsed_ms 或末帧摘要 |
| screen_diff | base、可选 target | before/after 行、坐标、模式、尺寸 |
| screen_assert | 指定帧、条件或浮窗路径 | 步骤序号、actual、expected |
| debug_ui | request、attach、observe、wait、diff、assert、input、detach | 授权状态、handle、帧或输入回执 |
| debug_check_health | summary、组件、实验 | 分项来源、耗时、状态、截断 |
| 终端步骤及独立实验动作 | resize、capture、read_image、recover | 实际尺寸、来源、图像引用、恢复状态 |

**交互顺序**。持续实验创建 → 注册接收器 → 附加 → 首次 flush → 记录基线 → 按键 → 等可见条件 → 比较指定帧。UIEnter 发生在附加时，启动期插件行为另用真实 TUI 验证。

**帧状态**。未附加 → 同步中 → 可读 → 失同步 → 换代重建。任何状态都可进入关闭中 → 已关闭，旧帧永不跨代复用。

**授权决策**。目标不唯一即拒绝 → 身份匹配才展示本地提示 → 同意后仅开放所选权限 → 每次操作复核有效期 → 撤销或换代即断开专属通道。

**数据流**。通知批次 → 参数组 → 带坐标的格子 → 完整帧 → 逐帧条件与有界历史 → 分页输出。文本索引与屏幕列分离，例如「中 A」占四列，续格不添加空格。

**销毁顺序**。拒绝新操作 → 广播取消 → 中止等待和读写 → 分离 UI 或回收自有进程组 → 回收图像与私有目录 → 返回清理报告。清理总宽限 5 秒，先给正常退出 2 秒，剩余时间用于强制回收自有进程和核验。某步超时仍执行余下步骤。

**恢复分支**。确认未发送可由调用者重新请求，部分发送返回已接受字节数，结果未知先观察。只有明确的 recover 请求才向受管终端发送选定控制键，随后重新检查 RPC 与画面。

### System-Wide Impact and Risks

- `src/neovim/client.rs` 的通用通知缓存上限为 100，持续绘制不能依赖它回放。保持现有资源事件分流和非 UI 通知待取行为。
- `src/server/debug/tools.rs` 在 run 期间持有实验锁。若恢复也等待这把锁，阻塞时无法救援。比较两个实验仍保持固定锁序。
- `src/server/debug/sandbox.rs` 现有启动路径固定 headless。启动参数、后端、可执行文件和尺寸都进入计划摘要，创建时复核。配置隔离不保证任意插件代码安全。
- 新依赖按目标平台和功能编译。先验证 Rust 1.88、Nix、无桌面构建及字体许可，锁定通过验证的版本，缺平台能力返回原因。
- 终端输出可能含路径、令牌和转义序列。限制像素和缓冲规模，禁用剪贴板及外部链接副作用，日志只含计数、耗时、失败码。
- 放弃把 PTY 与附加 UI 强行组合的方案。额外 UI 可能改变布局，两种来源无法共享一条可信的帧时间线。按来源分开验收即可，无需竞争原型。

### Sequencing

P0 以中文浮窗和分屏复现为起点。P1 复用已经可验证的帧语义。P2 先确定进程所有权，再接入渲染和桌面适配器。每个阶段交付对应测试，最后汇总跨平台实证。

---

## Implementation Units

| 单元 | 交付 | 主要文件 | 依赖 |
|---|---|---|---|
| U1 | P0 修复文本和局部滚动 | `src/neovim/ui/grid.rs` | 无 |
| U2 | P0 用完整帧替换固定睡眠 | `src/neovim/client.rs` | U1 |
| U3 | P0 跨调用保持实验画面 | `src/server/debug/sandbox.rs` | U2 |
| U4 | P0 支持条件等待和增量比较 | `src/neovim/ui/history.rs` | U3 |
| U5 | P1 让用户授权指定工作实例 | `src/server/debug/live.rs` | U4 |
| U6 | P1 将浮窗状态与画面联合断言 | `src/server/debug/replay.rs` | U4, U5 |
| U7 | P1 聚合可定位的健康报告 | `src/server/debug/tools.rs` | U3 |
| U8 | P2 建立受管终端与独立恢复路径 | `src/server/debug/terminal/mod.rs` | U3, U4 |
| U9 | P2 验证 PTY 图像与证据隔离 | `src/server/debug/terminal/render.rs` | U8 |
| U10 | P2 管理真实终端窗口 | `src/server/debug/terminal/kitty.rs` | U8 |
| U11 | P2 捕获 Linux 与 macOS 窗口像素 | `src/server/debug/terminal/capture.rs` | U9, U10 |
| U12 | 三阶段集成、发布和 Agent 验收 | `.github/workflows/CI.yaml` | U4, U5, U6, U7, U8, U9, U10, U11 |

已有文件按列示位置扩展，尚不存在的模块和测试文件由首次列出的单元创建并注册。测试编号用于证据索引，每个参数组合单独记录结果。

### U1. Grid fidelity

- **Goal** P0 修复文本和局部滚动。
- **Requirements** R1, R5
- **Dependencies** 无
- **Files** `src/neovim/ui/grid.rs`、`src/neovim/ui/mod.rs`、`src/neovim/mod.rs`、`src/server/debug/replay.rs`
- **Tests** `src/neovim/ui/grid.rs`、`src/server/debug/experiment_tests.rs`。纯模型覆盖格子算法，真实实验核对协议输入。
- **Approach** 按 KTD2 抽出纯网格归并器，先固定历史误读和正常 ASCII 行为，再替换 build_screen_grid。跟随现有 interactive 夹具。
- **Verification** 同一事件流分批方式不影响输出，实际窗口与期望坐标一致。

**Test scenarios**

- T001. Covers AE1. 复现报告中的 50×10 样例，断言原文连续且说明与浮窗可见性一致。
- T002. 输入「中 A」与「中  A」，分别保留一个和两个真实空格。
- T003. 组合重音、Emoji、ZWJ、全角标点按通知中的格子重建，不按 UTF-8 字节推断列。
- T004. 同一批多组 resize 和 cursor_goto，最后尺寸与光标生效。
- T005. 重复单元覆盖行末，后续局部重绘不污染邻行。
- T006. 左右分屏只滚动右侧，上下双向分别与独立矩阵模型比较。
- T007. 局部清空后缩小再放大，旧文字不复现。
- T008. 随机生成合法更新，逐帧对照朴素全拷贝模型，失败保留种子。
- T009. 越界、非法重复数和截断载荷不崩溃，不发布虚假空白帧。

### U2. Frame delivery

- **Goal** P0 用完整帧替换固定睡眠。
- **Requirements** R1, R2, R5, R13
- **Dependencies** U1
- **Files** `src/neovim/client.rs`、`src/neovim/ui/stream.rs`、`src/server/debug/replay.rs`
- **Tests** `src/neovim/integration_tests.rs`、`tests/resource_subscriptions.rs`、`src/server/debug/experiment_tests.rs`。RPC 与订阅集成验证分流，无法证明资源长稳。
- **Approach** 按 KTD2、KTD3 先订阅再附加，兼容一次性 screen。为取消和错误保留清理所有者，移除 80 ms 固定延迟。
- **Verification** 真实 redraw 无撕裂，退出后仍能执行下一次采样。

**Test scenarios**

- T010. 同一帧拆成三批，前两批读取不到半帧。
- T011. 一次通知含两次 flush，保留两个有序帧号。
- T012. 首帧在 attach 回应前到达，仍能读到。
- T013. 故意延后首帧超过 80 ms，预算内返回正确画面。
- T014. 无 flush 时限时退出且 UI 列表恢复。
- T015. 重绘失败、detach 失败分别保留主因和清理结果。
- T016. 向通知通道混入资源事件、普通通知和超过 100 次刷新，各消费者只收到自己的事件。
- T017. 压满队列后拒绝旧帧比较，完成全量重同步才允许新读。

### U3. Persistent experiments

- **Goal** P0 跨调用保持实验画面。
- **Requirements** R2, R5, R13
- **Dependencies** U2
- **Files** `src/server/debug/sandbox.rs`、`src/server/debug/session.rs`、`src/server/debug/tools.rs`、`src/server/debug/replay.rs`
- **Tests** `src/server/debug/experiment_tests.rs`、`src/server/debug/session.rs`。进程级实验验证回收，跨客户端另验。
- **Approach** 按 KTD1、KTD9 扩展 SandboxSpec、计划摘要和 SandboxHandle。复用现有 trust_digest 比对与 TTL，默认临时采样保留 80×24 缺省值。持续 UI 仅显式 resize 步骤改变尺寸，等收到对应尺寸的完整帧后才回报成功。
- **Verification** 跨 run 保持同一代次，销毁后无待完成任务。

**Test scenarios**

- T018. 旧客户端省略新字段，仍能执行 keys、wait、screen 和配置快照比较。
- T019. 切换后端或尺寸后复用旧确认摘要，要求重新核对。
- T020. 挂载 UIEnter 计数夹具，两次 run 只附加一次。
- T021. 持续模式重复 screen 不触发二次附加。
- T022. 两个实验同名缓冲写入不同哨兵，画面不能串读。
- T023. 等待期间 destroy 和空闲回收竞争，只清理一次并唤醒等待者。
- T024. 子进程提前退出、启动超时、MCP 关闭后均无孤儿进程和残留套接字。
- T097. 持续 UI 从 80×24 调整到 100×30，旧尺寸 flush 不完成请求，新尺寸帧可与旧基线比较。

### U4. Screen synchronization

- **Goal** P0 支持条件等待和增量比较。
- **Requirements** R2, R3, R4, R5
- **Dependencies** U3
- **Files** `src/neovim/ui/history.rs`、`src/server/debug/replay.rs`、`src/server/debug/tools.rs`
- **Tests** `src/neovim/ui/history.rs`、`src/server/debug/experiment_tests.rs`、`tests/ui_protocol.rs`。纯历史模型核对帧语义，协议测试覆盖序列化。
- **Approach** 按 KTD3、KTD4 扩展 Step、step_kind、RunReport。支持同次回放引用前面成功步骤的帧及跨调用显式引用。
- **Verification** 所有等待有确定终态，差异能复原目标文本。

**Test scenarios**

- T025. Covers AE2. 两读者交错取差异，比较相同引用得到一致结果。
- T026. 目标文本早于等待到达立即命中，消失条件也检查当前帧。
- T027. 注册前后恰好刷新，不漏唤醒，连续三帧仅中间匹配也能返回匹配帧证据。
- T028. 下一次刷新允许内容相同，画面变化等待在同内容刷新时继续等待。
- T029. 模拟时钟下每次刷新重置空闲计时，持续刷新最终超时。
- T030. 仅移动光标或切换模式，变化行为空，对应字段有变化。
- T031. 扩行、缩列、删除行分别核对缺失侧与空行的区别。
- T032. 淘汰帧、跨实验引用、未来步骤、空文本参数给出可区分错误。
- T033. 固定基线后随机编辑，应用行差异重建目标帧。
- T034. 大帧翻页期间继续刷新，各页仍属于原帧，淘汰后明确失效。

### U5. Live UI consent

- **Goal** P1 让用户授权指定工作实例。
- **Requirements** R5, R6, R7, R13
- **Dependencies** U4
- **Files** `lua/nvim-mcp/init.lua`、`lua/nvim-mcp/ui.lua`、`src/server/debug/live.rs`、`src/server/debug/tools.rs`、`src/server/core.rs`、`src/server/debug/session.rs`
- **Tests** `tests/live_ui.rs`、`src/server/integration_tests.rs`。双连接验证授权边界，真实用户确认另验。
- **Approach** 按 KTD1、KTD5 新增 debug_ui，复用实例身份校验与连接清理钩子。先接通拒绝、撤销和关闭路径，再开放观察和输入。授权绑定服务端会话上下文，发回结果前重新核验，撤销时清空工作实例历史。
- **Verification** 本地批准、MCP 会话和目标三者一致才可操作。

**Test scenarios**

- T035. Covers AE3. 同项目双实例未指定目标时拒绝，授权 A 后不能访问 B。
- T036. 无插件、提示被取消、确认超时和伪造确认字段均不附加。
- T037. 仅观察许可发键被拒，普通观察可返回正确文本。
- T038. 输入许可操作临时缓冲，验证目标改动和旁路实例无变化。
- T039. 跨 HTTP 会话复用挑战或句柄失败，原会话仍可使用。
- T040. 授权后重启同路径实例或重连旧连接，旧句柄不能输入。
- T041. 在等待中撤销、到期或断开，等待及时终止，排队输入不发出。
- T042. 工作实例有未保存文件时 detach 和服务器关闭均保留进程、内容、窗口尺寸及原有 UI。
- T043. 专属通道附加失败时普通连接的导航、订阅和诊断仍可用。
- T098. 截停已生成但未回传的观察结果，撤销后放行，客户端只能得到授权失效错误。

### U6. Float assertions

- **Goal** P1 将浮窗状态与画面联合断言。
- **Requirements** R3, R7, R8
- **Dependencies** U4, U5
- **Files** `src/server/lua/debug/observe.lua`、`src/server/debug/replay.rs`、`src/server/debug/live.rs`、`src/testdata/debug/plugins/interactive/lua/interactive/init.lua`
- **Tests** `src/server/debug/experiment_tests.rs`、`tests/live_ui.rs`。夹具检查浮窗关系，像素另验。
- **Approach** 按 KTD6 复用 query/assert 的失败结构，指定文本、行列、模式、光标、浮窗数量与位置。明确网格坐标从零起，区分配置相对位置和实际位置。
- **Verification** 失败能指向步骤、帧、窗口和偏差字段。

**Test scenarios**

- T044. Covers AE1. 打开中文浮窗，核验内容、窗口 ID、宽高和位置，关闭后数量归零。
- T045. 多浮窗重叠时按窗口 ID 核验层级，底层被遮挡文本不能算可见。
- T046. 右下锚点、边框及相对窗口定位，核对实际屏幕范围。
- T047. 跨标签页打开同名浮窗，结果只含当前页。
- T048. 采集时浮窗移动或消失，重试仍跨帧则报告不一致。
- T049. 故意传错行列，报告期望与实际，后续编辑步骤不执行。
- T050. 断言期间切换补全菜单，屏幕与已有 complete 探针交叉验证。

### U7. Health summary

- **Goal** P1 聚合可定位的健康报告。
- **Requirements** R5, R9, R13
- **Dependencies** U3
- **Files** `src/server/debug/tools.rs`、`src/server/debug/replay.rs`、`src/server/debug/health.rs`、`src/server/lua/debug/lazy.lua`
- **Tests** `src/server/debug/experiment_tests.rs`、`src/server/debug/health.rs`。合成报告验证合并，真实组件验证副作用。
- **Approach** 明确 HealthRequest 的互斥分支。旧请求仍须提供 component，summary 模式指定实验与非空组件列表，混传拒绝并同步更新 schema。按 KTD6 复用现有组件检查、消息、插件和诊断探针。按来源列明副本和原实验的差异，逐项分配剩余预算。记录原始严重级别及截断计数。
- **Verification** 单项不可用不吞掉其他证据，旧单组件接口兼容。

**Test scenarios**

- T051. Covers AE4. 两组件分别超时和报错，聚合为部分失败并保留已完成结果。
- T052. 干净配置无 lazy.nvim，标注未安装，其他项正常。
- T053. 插件延迟加载且无异常，不能误报加载失败。
- T054. 启动错误、重复警告和同文不同来源诊断保留出处及重复次数。
- T055. 组件不存在与报告正文含 ERROR 可区分。
- T056. 手工构造超长消息，保留总数、截断标记与脱敏摘要。
- T057. 未确认配置不执行副本，工作实例窗口与插件加载计数不变。
- T099. 校验旧 component 请求、合法 summary、空列表和混传四类输入，后两者在启动进程前拒绝。

### U8. PTY lifecycle

- **Goal** P2 建立受管终端与独立恢复路径。
- **Requirements** R10, R12, R13
- **Dependencies** U3, U4
- **Files** `Cargo.toml`、`Cargo.lock`、`src/server/debug/terminal/mod.rs`、`src/server/debug/terminal/pty.rs`、`src/server/debug/sandbox.rs`、`src/server/debug/session.rs`、`src/server/debug/tools.rs`
- **Tests** `tests/terminal_pty.rs`、`src/server/debug/terminal/pty.rs`。伪终端能验证字节流，无法证明真实窗口。
- **Approach** 按 KTD7、KTD9 分离启动参数与共享隔离目录。读者独占字节流，写者串行。解析终端查询并应答支持的 DSR，按静默期发布来源明确的采样。新增 SandboxAction 的独立 observe_terminal、capture、recover 分支，通过受管句柄访问终端状态，不能依赖 run 锁或等待 Neovim RPC。U8 开放文本与恢复，U9 和 U11 分别接通模拟与原生捕获。
- **Verification** 真实 TUI 可启动、调宽、解除提示并退出。

**Test scenarios**

- T058. 80×24 启动后输入中文，文字与 RPC 缓冲区一致。
- T059. UTF-8 和 CSI 序列逐字节分片与整块输入产生相同网格。
- T060. DSR 查询收到合法响应，输出无查询超时警告。
- T061. 调整至 120×40 再缩回，终端和 Neovim 实际行列最终相符。
- T062. 零尺寸和超大尺寸在分配前拒绝，原会话仍可用。
- T063. Covers AE6. 丢弃已生效输入的回执，恢复不重复编辑。
- T064. 让插件等待确认且 RPC 挂起，独立观察后显式发送一次回车，原任务可结束。
- T065. 短写或 EIO 报告已接受字节和不确定状态，禁止整串重放。
- T066. 读线程正等待时关闭、子进程崩溃、重复销毁均无悬挂读取。
- T067. OSC 剪贴板或链接序列不能改变宿主剪贴板或启动进程。
- T100. 持有 run 锁并挂起 RPC，另一个同会话请求独立读取最新终端输出，未授权客户端无权恢复。

### U9. PNG evidence

- **Goal** P2 验证 PTY 图像与证据隔离。
- **Requirements** R10, R13
- **Dependencies** U8
- **Files** `Cargo.toml`、`Cargo.lock`、`src/server/debug/terminal/render.rs`、`src/server/debug/artifacts.rs`、`src/server/debug/tools.rs`
- **Tests** `tests/terminal_png.rs`、`src/server/debug/artifacts.rs`。固定渲染验证像素，平台字体另验。
- **Approach** 按 KTD8、KTD9 用固定字号、字体哈希与颜色配置建立可复现渲染。优先拟用 cosmic-text 和 png，记录缺字与实际回退字体，图像绑定输出代次。
- **Verification** 解码后能证明文字、颜色和裁剪正确。

**Test scenarios**

- T068. Covers AE5. 对「中文ABC」「浮窗OK」逐字检查字形覆盖和参考区域，方框替身必须失败。
- T069. 前景、背景、反色、粗体、下划线分别核验固定色块和装饰区域。
- T070. 宽字符靠右边界及组合重音不挤占下一格。
- T071. 缺少 CJK 字体时报告缺字，不能把有效 PNG 当作视觉通过。
- T072. 空白、损坏、截断和错误尺寸图像均被验收器拒绝。
- T073. 超像素预算先拒绝分配，超会话容量淘汰后旧引用不可读。
- T074. 另一 HTTP 会话读取图像失败，销毁后原会话也无法读取。
- T075. 默认日志、错误和列表不泄露 PNG、绝对路径或哨兵正文。

### U10. Desktop control

- **Goal** P2 管理真实终端窗口。
- **Requirements** R11, R12, R13
- **Dependencies** U8
- **Files** `src/server/debug/terminal/kitty.rs`、`src/server/debug/sandbox.rs`、`src/server/debug/tools.rs`
- **Tests** `tests/desktop_terminal.rs`。桌面测试检查控制归属，取图另验。
- **Approach** 按 KTD7–KTD9 启动专属 Kitty 进程、私有控制套接字、单窗口和受管 Neovim。按进程、窗口与子进程关系核验，尺寸以实际回读为准。
- **Verification** 只有所创建的窗口接收控制命令。

**Test scenarios**

- T076. 已有两个同标题窗口，输入只出现在新建窗口中。
- T077. 目标退出后复用窗口编号，旧句柄不能截图或关闭新窗口。
- T078. 缺少 Kitty、启动超时、控制通道失败均清理半成品。
- T079. 调整行列后等待窗口回报，窗口管理器拒绝时返回实际尺寸和原因。
- T080. 模拟 RPC 等待提示，专属通道取可见文本并显式恢复。
- T081. 关闭实验后原有终端仍在，焦点可恢复时验证原窗口。

### U11. Native capture

- **Goal** P2 捕获 Linux 与 macOS 窗口像素。
- **Requirements** R11, R13
- **Dependencies** U9, U10
- **Files** `Cargo.toml`、`Cargo.lock`、`src/server/debug/terminal/capture.rs`、`src/server/debug/terminal/linux.rs`、`src/server/debug/terminal/macos.rs`
- **Tests** `tests/desktop_capture.rs`。桌面用例必须在对应系统运行，离线样本只能验证判图。
- **Approach** 按 KTD8、KTD9 绑定操作系统窗口标识。Linux X11 优先取合成窗口像素，Wayland 校验门户窗口源和专属挑战标记。macOS 使用独立窗口过滤。采集前后重新核对身份，失败丢弃帧。
- **Verification** 两平台真实桌面都有能区分目标与相邻窗口的证据。

**Test scenarios**

- T082. Covers AE5. 在 Linux X11 和 macOS 专属窗口显示不同随机标记，图像只含目标标记。
- T083. Wayland 选择正确窗口可取图，选择邻窗、屏幕或撤销时不返回图像。
- T084. macOS 权限拒绝、撤销和重新授权分别验证错误及恢复。
- T085. 遮挡、最小化和捕获期间关闭，若无法得到可信目标图则明确失败。
- T086. 不同缩放比和窗口尺寸按实际像素边界裁剪，无邻窗像素。
- T087. 窗口移动或重建后旧帧不能冒充新图。
- T088. 桌面服务不可用时仍能运行 PTY，原生请求不得返回模拟图。

### U12. Protocol and release

- **Goal** 三阶段集成、发布和 Agent 验收。
- **Requirements** R1, R2, R3, R4, R5, R6, R7, R8, R9, R10, R11, R12, R13, R14
- **Dependencies** U4, U5, U6, U7, U8, U9, U10, U11
- **Files** `.github/workflows/CI.yaml`、`flake.nix`、`README.md`、`docs/tools.md`、`docs/skills/scenarios.md`、`skills/nvim-debug/SKILL.md`、`skills/nvim-plugin-dev/SKILL.md`、`skills/shared/connection-safety.md`
- **Tests** `tests/ui_protocol.rs`、`tests/ui_stress.rs`、`tests/skills_catalog.rs`、`tests/skills_install.rs`、`docs/reports/neovim-ui-terminal-verification.md`。协议回归验证客户端兼容，人工复核 Agent 轨迹。
- **Approach** 按 KTD1、KTD10 分阶段扩充测试矩阵和工具示例。以仓库现有 Agent E2E 报告格式记录实际调用和负例。
- **Verification** 所有平台、Agent 和故障验收有可重放证据，默认安装兼容。

**Test scenarios**

- T089. stdio 与 HTTP 分别列举工具、校验 schema、调用新旧参数并对照错误结构。
- T090. 两个 HTTP 客户端并发创建实验、互换帧号和图片引用，越权访问均失败。
- T091. 取消 MCP 请求及会话关闭后按生命周期表检查残留。
- T092. 安装打包后的技能到空目录，确认引用有效且指导优先选实验。
- T093. 真实插件正例、注入回归、恢复版本按同一路径复跑，结果依次通过、失败、通过。
- T094. 真实 Agent 未获批准时报告受限，不尝试使用 exec_lua 绕过 UI 授权。
- T095. 高频刷新期间读取配置、导航和订阅，确认无阻塞与消息丢失。
- T096. 无桌面构建仍可运行旧实验，启用全部功能后两平台能力与文档一致。

---

## Verification Contract

### Test execution and evidence

每个 T 编号对应一个或多个可独立定位的测试。前提采用下表环境，输入和动作见单元条目。任何期望不成立、非预期超时、意外跳过或清理不完整都不能标为通过。先记录原始失败，再修复复验，禁止以重试成功覆盖首次失败。

| 环境 | 前提与控制变量 | 判定依据 | 失败保留 |
|---|---|---|---|
| 纯模型 | 固定随机种子、手动时钟 | 每次 flush 对照独立模型 | 最小事件序列、种子、首个差异格 |
| RPC | 私有 XDG、clean、50×10、独立 socket | 真实 Neovim 与探针交叉核对 | 脱敏帧、序号、步骤、UI 列表 |
| MCP | 构建后的二进制、stdio 与两个 HTTP 会话 | schema、响应、目标身份、退出结果 | 请求摘要、错误码、关联 ID |
| 插件 | 固定版本、离线依赖、临时项目、无用户配置 | 可见结果与实际文件或窗口状态同时满足 | 插件版本、按键、帧、健康摘要 |
| PTY | Linux 和 macOS、固定 TERM、UTF-8、字体版本 | 行列、文本、图像和 RPC 可用性 | 输出分段、字形覆盖和差异图 |
| 桌面 | Linux X11、支持窗口选择的 Wayland、macOS 会话 | 原生窗口身份、目标标记、邻窗反例 | 授权结果、比例、裁剪边界、脱敏图 |
| 长稳 | 独占运行器、相同构建参数及负载 | 延迟、内存、句柄、退出状态 | 环境清单、时间序列和清理报告 |
| Agent | 新会话、已安装技能、真实 MCP、无预置答案 | 工具轨迹与外部观测一致 | 模型版本、任务、脱敏轨迹、复核判定 |

**证据格式** 每条记录保存 U/T 或 E 编号、源码版本、系统与 Neovim 版本、依赖锁摘要、后端、输入、预期、实际、耗时、首次结果、清理结果和证据引用。结果区分通过、失败、环境阻塞、明确不适用。环境阻塞必须注明缺少什么及在哪台机器补验。测试进程结束前导出获准的合成样例，工作实例仅记录脱敏摘要。公开报告不得包含个人工作区截图。

### Real plugin and agent acceptance

参照 [现有端到端记录](../reports/2026-12-15-nvim-agent-e2e-verification.md)。下列为新增验收任务。固定插件提交、校验和及依赖，在私有目录预置，禁用自动更新。每条任务由真实 Agent 从全新会话独立执行，给出目标而不预告故障位置。复核者用独立探针确认实际结果。正式任务失败后保留失败轨迹，补跑单独编号。

| 编号 | 前提和任务 | 必须看见的成功证据 | 反例与失败判定 |
|---|---|---|---|
| E1 · F1 | Telescope 与 plenary，项目含两个相似中文文件名，搜索并打开指定文件 | 浮窗出现、筛选结果变化、目标绝对路径匹配、浮窗消失 | 禁用映射后应在等待阶段失败，直接打开文件绕过交互不算通过 |
| E2 · F1 | nvim-cmp 与 buffer 源，输入唯一前缀并确认候选 | 菜单、候选、模式和最终缓冲文本一致 | 移除候选源后不能声称补全成功 |
| E3 · F1 | 持续网格实验运行 Telescope，从 120×40 缩至 80×24 后重新打开 | 浮窗仍在有效范围，中文标题连续 | 注入越界期望，失败指出实际行列 |
| E4 · F2 | 两个临时工作实例，其中一个有未保存哨兵 | 先拒绝，再只读，再授权输入，最后撤销，另一个实例始终不变 | 旧令牌、错目标或撤销后仍能写即失败 |
| E5 · F3 | 真实 lazy.nvim 加载一个故意报错的本地插件 | 定位插件与消息来源，修复副本后重跑消除错误 | 只清消息未修复时，新实验必须再次发现错误 |
| E6 · F4 | 两平台分别打开 PTY 与 Kitty，显示中英文、颜色和状态栏 | 两套原图、尺寸变化前后对照、窗口归属 | 替换成空白图、缺字图或邻窗图，三者都要被判失败 |
| E7 · F4 | 受管终端中制造等待输入的提示，模拟回执丢失 | 阻塞期间取证，显式恢复后文本仅出现一次 | 自动重发、错误关闭工作进程或锁死即失败 |
| E8 · F1/F3 | 旧版调用参数回放现有插件开发与配置诊断流程 | 旧快照、Lua wait、检查报告含义保持，资源订阅继续更新 | 新字段成为必填或普通连接自动附加 UI 即失败 |

E1、E2、E5 使用正常版本、故障版本、恢复版本各跑一次，禁止以自制夹具替代真实插件。E4 的批准与撤销由真实用户操作。E6 在 Linux 与 macOS 分别复核，Wayland 另附门户选择和拒绝证据。E7 同时覆盖 PTY 与桌面控制路径。

### Visual regression

1. 固定 PTY 字体文件哈希、字号、缩放、主题和渲染器版本，冻结时钟与闪烁光标。PNG 先解码核验尺寸，再比较 RGBA，确定性区域要求逐像素相同。
2. 桌面基线按系统、字体、终端版本和缩放分组。只屏蔽明确记录的动态区域，不屏蔽目标文字、边框和状态栏。关键区域逐一核对标记、缺字和边界。
3. 每组采集十次无变化样本估计像素噪声，用缺字、错色、偏移一格的故障图校验阈值。正负样本无法分离时阻止自动通过，改进夹具后重新定标。
4. 失败保留期望图、实际图和差异图。基线变更由维护者复核说明，禁止用当前失败图自动覆盖。

### Stress and fault injection

以下数值是本计划建议的验收门槛，尚无实测性能结论。首轮在固定机器记录旧版与新版本基线，调整门槛需要说明负载与影响。

- S1. 每个平台各执行 100 次创建、观察、关闭循环。结束后子进程、套接字、临时目录、悬挂任务与基线差值均为零，文件描述符在运行时预热后回到基线。
- S2. 四实验并行，每个 120×40、每秒 20 次局部刷新，持续 30 分钟。每分钟核对不同哨兵，不能串帧。预热五分钟后比较首尾五分钟 RSS 中位数，增长不超过 10%，记录历史和图片真实占用。
- S3. 同机各采集 1,000 次常驻网格更新，从收到 flush 到结果可读取的 p95 目标低于 50 ms。另测旧版与新版非 UI 列缓冲请求，p95 退化不超过 10%，保留原始分位数。
- S4. 队列过载、慢读者、消费者退出逐项注入，检查明确失同步、重建后与完整重绘一致、常规 RPC 仍能响应。
- S5. 在启动、首帧、等待、编码、销毁五个时点分别取消请求、终止受管子进程和断开客户端。按所有权核查无泄漏，重连不能继承授权。
- S6. 对正在等待的实验发起对比、销毁和恢复，反向交换双实验顺序重复 100 次。每次在操作期限与清理宽限内结束，不能死锁或重复输入。
- S7. 属性测试至少 100 个固定种子，每个 1,000 次合法变换，另外回放损坏样本。保存最小反例到后续回归夹具。
- S8. 使用唯一敏感哨兵检查日志、协议错误、公开报告和其他会话响应。授予当前会话的显式读图之外，不允许非预期披露。

### Repository gates

| 范围 | 仓库入口 | 通过标准 |
|---|---|---|
| 工具链 | `nix develop .`、Rust 1.88 兼容构建 | 默认构建与各平台支持功能均可编译 |
| 快速反馈 | `./scripts/run-test.sh -- --skip=integration_tests --show-output` | 当前阶段模型和契约用例通过，不能代替真实 RPC |
| 完整回归 | `./scripts/run-test.sh -- --show-output` | 重建二进制，原有和新增套件通过，核对实际执行清单 |
| 静态质量 | `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`pre-commit run --all-files` | Rust、Lua、Markdown 无新增违规 |
| 覆盖 | `./scripts/run-cov.sh -- --show-output` | 新网格与历史纯逻辑行覆盖目标 ≥90%，所有授权拒绝、销毁和恢复分支有具名用例 |
| 打包 | `scripts/check-skills-package.sh`、Nix 构建与 flake 检查 | 打包技能、帮助、工具清单与实际能力一致 |
| 桌面与真实验收 | 新增平台任务及受控桌面运行记录 | Linux 和 macOS 分列，缺桌面不得显示绿色通过 |

现有 CI 使用 Ubuntu。新增 macOS 编译与 PTY 作业，Linux X11 可增加虚拟显示回归。真实桌面授权、真实插件及 Agent 走受控验收环境，虚拟显示不能替代。每次变更运行相关单元和快测，合并前完成全量、覆盖、跨平台、长稳与真实验收。无可用桌面时报告缺口，不能豁免 P2。

### Rollout and recovery

默认保持旧实验行为。先开放显式持续观察，再开放需要人工许可的工作实例和按能力发现的终端。出现错目标、串帧、泄露或重复输入时停止相应入口，撤销句柄、终止自有实验、核对残留，恢复默认临时采样。回退包不需要数据迁移。恢复发布前重跑对应反例和相邻回归。

---

## Definition of Done

- 每个 U 的 Verification 有对应 T 编号、真实执行结果及可定位证据。无静默跳过、意外失败或未解释的测试数量变化。
- P0 通过 U1–U4、AE1 的文本部分和 AE2，保留旧调用回归证据。
- P1 通过 U5–U7、AE1 的几何部分和 AE3–AE4，验证授权撤销与健康部分失败。
- P2 通过 U8–U11、AE5–AE6，分别交付模拟图和真实窗口证据。
- U12 完成 E1–E8、S1–S8 及仓库门槛，记录每项环境差异和复核者结论。
- 清除试验性代码、无用依赖、调试输出、残留进程和敏感产物，仅保存获准的验收材料。
