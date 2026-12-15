---
title: Neovim Configuration and Plugin Diagnostics - Plan
type: feat
date: 2026-12-14
deepened: 2026-12-14
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Neovim Configuration and Plugin Diagnostics - Plan

## Goal Capsule

- **Objective** 用户能查明当前 Neovim 中哪条配置生效、插件为何异常，并在独立实例里复现故障、验证修复。
- **Means** 结合按来源标注的只读检查、限时追踪和可重复的对照实验（KTD1–KTD6）。
- **Authority** 用户确认的范围决定交付内容，R 编号定义行为，KTD 定义实现。仓库 AGENTS.md 约束代码与验证。
- **Execution profile** 一个功能 PR，按 P0、P1、P2 分段验收。实现者负责代码、文档和验证记录，维护者负责合并发布。
- **Stop conditions** 目标实例不明确时停止该次操作。无法确认临时目录或进程归属时停止清理并报告。没有稳定复现时停止归因。

---

## Product Contract

### Summary

P0 让 AI 直接检查当前配置和插件状态。P1 记录问题发生前后的变化，并在临时环境重放。P2 解释语言服务、语法、高亮及性能问题，自动缩小冲突插件集合。

### Problem Frame

用户能通过 MCP 执行 Lua，但一次快捷键失效往往需要手写多段查询才能分清映射覆盖、插件未加载及 LSP 未附加。事后的当前值无法还原保存时的执行过程。在工作实例反复加载插件还会改变待查状态。

### Key Decisions

- **覆盖完整调试流程** (session-settled: user-directed — chosen over a P0-only implementation plan: make P1 and P2 equally actionable). Governs R1–R12.

### Requirements

**P0 / 当前实例**

- R1. 现有调用者保留默认 Lua 返回格式，新调用者能选择 JSON 并识别超时、失联和转换错误。
- R2. 用户能确认目标进程、版本、配置根、工作目录、窗口、缓冲区和最近可见消息。
- R3. 查询给定上下文的映射、选项、自动命令和用户命令，区分有效值、可见候选和来源未知。
- R4. 解析运行路径、脚本和模块候选，说明 lazy.nvim 插件的安装、加载、依赖、触发原因及可得错误。
- R5. 新检查工具默认只读，明确数据缺失、截断与推断。两个传输端应提供相同的内置能力。

**P1 / 复现证据**

- R6. 用户能按事件和缓冲区限时跟踪，读取有序记录并停止、清除。
- R7. 用户能对比同实例或不同实例的配置快照，识别新增、移除、修改及无法比较项。
- R8. 用户能在独立临时实例重放操作、执行指定健康检查并比较修复前后的结果，工作实例保持原状。
- R9. 调试资源按创建会话管理，断开、过期、取消和失败都有可验证的回收路径。

**P2 / 专项定位**

- R10. 用户能区分语言服务未附加、格式化候选重复、解析器缺失、语法捕获与高亮覆盖。
- R11. 用户能比较启动和插件耗时，识别高频事件、慢回调、Lua 热点和内存变化，并看到测量范围。
- R12. 对稳定故障，用户能获得经复验的冲突候选、依赖和试验记录，或明确的无法判定原因。

### Acceptance Examples

- AE1. Covers R3, R10. Go 缓冲区局部 gd 覆盖全局映射且无客户端时，分别报告这两个事实，保留全局定义。
- AE2. Covers R6, R11. 一次保存存在两个注册项时，只有实测到两次调用才能报告重复执行。
- AE3. Covers R7, R8, R12. A 与 B 同启失败、单启均正常时，报告组合、对照结果和复验步骤。

### Scope Boundaries

暂不做自动修改用户配置、联网安装插件或常驻全量日志。前两者会改变复现输入，后者可能保留私密内容。若需要自动修复或跨重启调查，再单独设计授权和留存。首个管理器适配 lazy.nvim，其他环境保留原生检查。临时实例执行受信任配置，仍有当前用户的系统权限。

---

## Planning Contract

### Key Technical Decisions

- KTD1. **内置工具复用静态路由**。沿用 `src/server/tools.rs` 的 cursor_position 和内嵌 Lua 模式，扩展客户端以独立传递 RPC 参数。动态工具需插件注册，配置加载失败时可能缺席，继续作为用户扩展。新增入口统一添加 `debug_` 前缀，下表和单元中省略此前缀。沿用 `src/server/hybrid_router.rs` 的静态名称冲突拒绝规则，文档提示已有同名扩展改名。
- KTD2. **保留证据边界**。新响应含目标、采集时间、数据、警告和分页信息。来源按 observed、inferred、unknown 标注，附 API 或脚本依据。默认每页 50 条，上限 200 条、64 KiB，按完整记录截断并提供下一位置，超大单条截短并前进。Lua 先投影字段，Rust 再检查编码大小。只按需返回消息或日志，不采集全量环境变量，日志不写载荷。
- KTD3. **连接可共享，记录归会话**。沿用 `src/main.rs` 的 HTTP 服务工厂和 `src/server/core.rs` 的共享连接表，为每个服务会话新建私有记录表，克隆和恢复同一会话沿用原表。stdio 每次启动一个会话。用连接代次区分同址重连。此约束只管新增工具，既有任意 Lua 执行要求所有客户端可信。
- KTD4. **追踪留在 Neovim，快照留在 Rust**。限时事件采集减少逐条 RPC。快照保存已规范化的数据，跨连接比较无需再次访问原实例。只保存在内存，默认 15 分钟空闲过期，每会话合计 16 MiB，超额明确拒绝。
- KTD5. **实验由 Rust 持有子进程**。使用私有工作目录、独立 XDG 目录和私有 RPC 通道，避免进入普通连接发现。按 [Neovim 启动说明](https://neovim.io/doc/user/starting/#--clean) 区分纯净启动和指定配置。禁止依靠用户传入的 PID 或路径清理。用户配置可能自行启动下载、写绝对路径或注册 MCP，复制目录无法阻止这些副作用。运行前列明配置入口和风险，仅接受明确选择的可信输入。实验启动前禁用本项目插件的自动 serverstart，防止发现流程接入实验实例。
- KTD6. **只在实验进程插桩**。按 [lazy.nvim 启动顺序与事件](https://lazy.folke.io/usage) 区分声明条件与实际加载记录。生产实例只看现有信息，回调计时与采样在复现进程启用，给出未覆盖项。

### High-Level Technical Design

**调用与数据流**

```mermaid
flowchart TB
  Client[stdio / HTTP] --> Router[HybridToolRouter]
  Router --> Check[Validate target and scope]
  Check --> Live[Shared Neovim client]
  Check --> Lab[Session child manager]
  Live --> Probe[Embedded Lua]
  Lab --> Probe
  Probe --> Project[Project and label evidence]
  Project --> Limit[Bound JSON output]
  Project --> Store[Session snapshots]
  Store --> Diff[Compare stable keys]
```

**工具族与输入**

| 入口 | 必要上下文 | 输出 |
| --- | --- | --- |
| get_environment / get_messages | connection_id | 身份或消息页 |
| inspect_keymap / inspect_option | 模式与按键或选项名，可选窗口及缓冲区 | 生效项与候选 |
| inspect_autocmd / inspect_command | 事件或命令名 | 注册项 |
| inspect_runtime / inspect_plugin | 模块、插件名或列表过滤器 | 搜索顺序或依赖图 |
| trace / snapshot | action 与创建目标或资源 ID | 事件页、快照或差异 |
| sandbox / reproduce_issue | 启动模式或实验 ID 与步骤 | 实例、断言与证据 |
| inspect_lsp / inspect_treesitter / inspect_highlight | 缓冲区及可选零基行、字节列 | 专项证据 |
| profile / bisect_plugins / check_health | 实验 ID 与测量项、判据或组件 | 对照报告 |

**追踪协议**

```mermaid
sequenceDiagram
  participant A as Agent
  participant S as Session
  participant N as Neovim
  A->>S: start with filters
  S->>N: install group and expiry timer
  N-->>S: trace id
  A->>S: get after sequence
  S->>N: fetch bounded page
  N-->>S: events and dropped count
  A->>S: stop
  S->>N: remove observers and retain final page
```

**实验生命周期**

```mermaid
stateDiagram-v2
  [*] --> Starting
  Starting --> Ready: RPC handshake
  Starting --> Closing: failure or timeout
  Ready --> Running: replay
  Running --> Ready: result
  Running --> Closing: cancel or timeout
  Ready --> Closing: destroy or expiry
  Closing --> Closed: reap and clean
  Closing --> CleanupFailed: ownership uncertain
```

**模式选择**

| 模式 | 配置来源 | 适用问题 |
| --- | --- | --- |
| clean | 纯净启动 | 基线 |
| minimal | 内置最小配置 | 单个行为 |
| user_config | 用户明确指定的配置副本 | 日常环境 |
| custom | 指定入口和本地依赖副本 | 上游复现 |
| bisect | 基于上一模式生成的候选清单 | 组合冲突 |

**归因决策**

```mermaid
flowchart TB
 A{Baseline stable?} -->|No| I[Inconclusive]
 A -->|Yes| B{Subset valid?}
 B -->|No| C[Repair dependency closure]
 C --> D{Failure reproduced?}
 B -->|Yes| D
 D -->|Yes| E[Reduce subset]
 D -->|No| F[Check complement and combinations]
 E --> G[Fresh verification]
 F --> G
 G --> H{Controls agree?}
 H -->|Yes| J[Report candidate]
 H -->|No| I
```

### System-Wide Impact

共享连接与会话资源的生命周期不同。断开目标时停止关联追踪，但已冻结的快照仍可比较。工具列表必须说明只读、临时观测和执行配置的区别。诊断脚本不调用待查模块的 require，不主动触发加载、格式化或 LSP 启动。

### Output Structure

新增模块按职责分布，现有入口和测试文件见各单元。

```text
src/server/debug/
  mod.rs
  session.rs
  snapshot.rs
  sandbox.rs
  replay.rs
  profile.rs
  bisect.rs
src/server/lua/debug/
  environment.lua
  config.lua
  runtime.lua
  lazy.lua
  trace.lua
  language.lua
  highlights.lua
  profile.lua
src/testdata/debug/
  config/
  plugins/
  replay/
```

---

## Implementation Units

| ID | 单元 | 主要文件 | 前置 |
| --- | --- | --- | --- |
| U1 | P0 RPC | `src/neovim/client.rs` | 无 |
| U2 | P0 Context | `src/server/lua/debug/environment.lua` | U1 |
| U3 | P0 Origins | `src/server/lua/debug/config.lua` | U2 |
| U4 | P0 Plugins | `src/server/lua/debug/runtime.lua` | U2 |
| U5 | P1 Ownership | `src/server/debug/session.rs` | U1 |
| U6 | P1 Trace | `src/server/lua/debug/trace.lua` | U3, U5 |
| U7 | P1 Diff | `src/server/debug/snapshot.rs` | U3, U4, U5 |
| U8 | P1 Sandbox | `src/server/debug/sandbox.rs` | U5 |
| U9 | P1 Replay | `src/server/debug/replay.rs` | U6, U7, U8 |
| U10 | P2 Language | `src/server/lua/debug/language.lua` | U7, U9 |
| U11 | P2 Display | `src/server/lua/debug/highlights.lua` | U10 |
| U12 | P2 Profile | `src/server/debug/profile.rs` | U6, U9 |
| U13 | P2 Bisect | `src/server/debug/bisect.rs` | U4, U9 |

各单元沿用 U1 的静态工具注册方式。Files 包含共同入口和集成测试。集成测试验证 MCP 到真实 Neovim 的行为，无法稳定制造的调度与计时边界由对应 Rust 模块内替身覆盖。

### U1. P0 RPC

- **Goal** 兼容旧客户端并给新工具提供有界 RPC。
- **Requirements** R1, R5
- **Dependencies** 无
- **Files** `src/neovim/client.rs`、`src/server/core.rs`、`src/server/tools.rs`、`src/server/lua_tools.rs`、`src/server/mod.rs`、`src/server/debug/mod.rs`、`src/neovim/integration_tests.rs`、`src/server/integration_tests.rs`
- **Approach** 先固定旧 exec_lua 的 Debug 字符串，再增加显式 JSON 选项。复用 convert_nvim_value_to_json，无法无损表示的键或二进制给出类型错误。KTD1 的参数通道同步更新全部 trait 替身。新检查默认 3 秒，旧调用仅显式指定时超时。等待超时不表示 Lua 已停止，禁止自动重试。移除代码预览及参数追踪。
- **Test scenarios**
  - 同一嵌套表分别走旧格式与 JSON，值和类型符合约定。
  - 带引号和换行的参数作为原值抵达，空返回与转换失败可区分。
  - 阻塞替身超时后另一连接可用，迟到结果不串给下次调用。
- **Verification** 两种传输的旧调用均无需迁移。

### U2. P0 Context

- **Goal** 确认所查实例和最近消息。
- **Requirements** R2, R5
- **Dependencies** U1
- **Files** `src/server/lua/debug/environment.lua`、`src/server/hybrid_router.rs`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** 按 cursor_position 模式一次解析当前上下文，返回版本、PID、配置根、实际入口、cwd、文件类型和可用能力。独立读取消息历史，最新优先，保留多行错误原文，不猜测级别。落实 KTD1 的冲突处理和 KTD2。
- **Test scenarios**
  - 两个同项目进程返回不同身份。
  - 空历史返回空页，超长中文消息分页无乱码。
  - 原有无前缀同名扩展与新工具均可调用，完整名称相同时明确拒绝注册冲突项。
- **Verification** 可从 MCP 判断目标并找到预置启动错误。

### U3. P0 Origins

- **Goal** 解释局部覆盖和注册来源。
- **Requirements** R3, R5
- **Dependencies** U2
- **Files** `src/server/lua/debug/config.lua`、`src/testdata/debug/config/init.lua`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** 按 [Neovim API](https://neovim.io/doc/user/api/) 分别取全局和目标局部定义。选项结合有效值、作用域和 last_set 信息。映射按模式及规范化 lhs 匹配。自动命令返回组、模式、缓冲区和回调描述，用户命令区分全局与局部。函数定义位置与注册位置分列。
- **Test scenarios**
  - Covers AE1. 局部 gd 删除后重新查询恢复全局项，不切换当前窗口。
  - 两个窗口同一缓冲区选项不同，按窗口得到正确值，矛盾目标报错。
  - 同组两个保存回调均列出，缺失行号保持未知。
  - 同名局部命令和全局命令均可见，查询不执行。
- **Verification** 可读出影响当前上下文的定义，不伪造覆盖历史。

### U4. P0 Plugins

- **Goal** 定位模块候选和 lazy.nvim 加载状态。
- **Requirements** R4, R5
- **Dependencies** U2
- **Files** `src/server/lua/debug/runtime.lua`、`src/server/lua/debug/lazy.lua`、`src/testdata/debug/plugins/init.lua`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** 按 KTD6 查询 runtimepath 顺序、已加载脚本和 package.loaded。只读已存在的管理器表，按字段探测能力。列出目录、加载证据、声明触发器、正反依赖和可关联错误。用固定版本的本地 lazy.nvim 样本交叉验证，记录版本和来源。
- **Test scenarios**
  - 两个路径含同名模块，缓存无文件证据时仅给候选。
  - 未加载插件查询前后仍未加载，循环依赖遍历终止。
  - 管理器缺席或字段改变时原生信息可用，未知状态不报未安装。
- **Verification** 无需额外用户 Lua 即可区分未安装、未加载与证据不足。

### U5. P1 Ownership

- **Goal** 管理会话资源和连接代次。
- **Requirements** R9
- **Dependencies** U1
- **Files** `src/server/debug/session.rs`、`src/server/core.rs`、`src/main.rs`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** 按 KTD3 在服务工厂创建所有者。新建、替换、失联和断开统一更新代次，跨 await 只持可克隆句柄。清理任务由会话生命周期和到期计时驱动，重复清理幂等。
- **Test scenarios**
  - 两个 HTTP 会话共享目标，B 无法通过新接口获取或删除 A 的记录。
  - 恢复原会话仍可读，重连同一地址后旧句柄失效。
  - 清理和断开并发只释放一次，普通连接仍可用。
- **Verification** 保留已有 HTTP 共享连接与恢复测试的语义。

### U6. P1 Trace

- **Goal** 记录可回读的事件时间线。
- **Requirements** R6, R9
- **Dependencies** U3, U5
- **Files** `src/server/lua/debug/trace.lua`、`src/server/debug/session.rs`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** 为 start/get/stop/clear 创建专属组与定时器。默认 30 秒、500 项，最高 120 秒、2000 项。按白名单过滤事件、buffer、User pattern，记录序号、单调时间和丢弃数。stop 冻结，clear 移除。RPC 中断由 Lua 到期自行清理监听和残留数据。
- **Test scenarios**
  - Covers AE2. 一次保存记录事件顺序，不由注册数推出执行次数。
  - 容量为二写入三条，旧游标可见丢失一条。
  - 两个追踪并行，停止一个不删另一个或用户组，断线到期无残留。
- **Verification** 结束后无新记录，无常驻监听。

### U7. P1 Diff

- **Goal** 区分真实变化和数据缺失。
- **Requirements** R7, R9
- **Dependencies** U3, U4, U5
- **Files** `src/server/debug/snapshot.rs`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** 实现 create/list/diff/delete。按 KTD4 复用检查器，覆盖选项、映射、命令、自动命令、插件、模块、路径，U10/U11 扩入 LSP 与高亮。以规范文件路径、作用域和定义标识配对，重复项按多重集处理。记录采集区间和未完成分区。
- **Test scenarios**
  - 同一配置重启仅内部 ID 变化，差异为空。
  - 新增一条重复映射候选或移除回调，仅报告对应变化。
  - 跨实例未命名缓冲区无法配对、分区截断或超预算时不报告虚假删除。
- **Verification** 断开源连接后仍能对比两份有效快照。

### U8. P1 Sandbox

- **Goal** 创建可回收的独立 Neovim。
- **Requirements** R8, R9
- **Dependencies** U5
- **Files** `src/server/debug/sandbox.rs`、`lua/nvim-mcp/init.lua`、`Cargo.toml`、`Cargo.lock`、`src/test_utils.rs`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** 参照测试实例启动逻辑，将 tempfile 从开发依赖提升。实现 create/list/destroy，按 KTD5 使用 headless embedded RPC，固定可执行文件，清除继承的 NVIM 地址，复制受信任输入时拒绝越界符号链接。握手限时 10 秒。关闭先请求退出，超时终止并等待自有子进程，再删除私有目录。
- **Test scenarios**
  - 四种基础模式分别验证入口与 XDG 位置，普通目标列表无实验实例。
  - 启动报错、挂起、取消、重复销毁均无遗留自有进程。
  - 越界链接拒绝复制，工作目录哨兵文件不变。
- **Verification** 可重复创建和回收，失败也返回清理结果。

### U9. P1 Replay

- **Goal** 复现并比较修复前后的断言。
- **Requirements** R7, R8
- **Dependencies** U6, U7, U8
- **Files** `src/server/debug/replay.rs`、`src/testdata/debug/replay/init.lua`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** sandbox run/compare 复用会话内实验句柄。reproduce_issue 接收固定输入、打开副本、触发事件、等待条件、查询和断言。每步设截止时间，输出步骤号、消息、快照差异和失败原因。check_health 在独立子进程运行指定组件并捕获报告。
- **Test scenarios**
  - 预置重复注册，修改配置副本后重新启动，断言由失败变通过。
  - 等待未满足返回超时及最后证据，后续步骤不执行。
  - 健康检查组件缺失与检查报告含错误分开表示。
- **Verification** 同一输入可重放且不会保存工作实例中的文件。

### U10. P2 Language

- **Goal** 解释 LSP 和解析器状态。
- **Requirements** R10, R7
- **Dependencies** U7, U9
- **Files** `src/server/lua/debug/language.lua`、`src/server/debug/snapshot.rs`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** 按 [LSP](https://neovim.io/doc/user/lsp/) 检查缓冲区附加、配置根、命令可用性、能力、诊断及按需日志尾部。分列 LSP 格式化能力和可取得的外部格式化器状态。按 [Treesitter](https://neovim.io/doc/user/treesitter/) 查询语言、节点、捕获及查询文件候选。需要创建解析器的操作仅在实验中运行。
- **Test scenarios**
  - Covers AE1. 无附加客户端与客户端不支持 definition 返回不同依据。
  - 两个格式化提供者不触发格式化，日志不可读仍有能力列表。
  - 缺解析器及注入语言分别返回缺失与实际语言，快照可见 attach 变化。
- **Verification** 同一文件可定位到客户端、能力或语法层。

### U11. P2 Display

- **Goal** 解释光标位置的高亮来源。
- **Requirements** R10, R7
- **Dependencies** U10
- **Files** `src/server/lua/debug/highlights.lua`、`src/server/debug/snapshot.rs`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** 参照 [vim.inspect_pos](https://neovim.io/doc/user/lua/#vim.inspect_pos()) 汇总语法、捕获、语义标记和 extmark，补充命名空间、优先级、sign、窗口和高亮链接。快照按组名记录定义。
- **Test scenarios**
  - 中文字符使用字节列，越界明确拒绝。
  - 同一行叠加标记时列出各层，无法确定最终像素时标未知。
  - 更换高亮链接后仅相应定义变化，循环链接有界退出。
- **Verification** 能解释来源及窗口差异，不依赖截图。

### U12. P2 Profile

- **Goal** 量化启动、回调和 Lua 开销。
- **Requirements** R11
- **Dependencies** U6, U9
- **Files** `src/server/debug/profile.rs`、`src/server/lua/debug/profile.lua`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** 启动前启用 startuptime，分别报告冷暖条件、样本及中位数。按 KTD6 在配置加载前包装可识别的 Lua 自动命令注册，保留返回值和异常。可用时开启 LuaJIT 采样，记录 Lua 堆前后值，按事件聚合。已有钩子冲突则跳过并报告。
- **Test scenarios**
  - Covers AE2. 两个带计数器的慢回调各记录一次，返回值及错误语义不变。
  - 启动日志不完整时保留原始样本，未知插件不分摊耗时。
  - 无采样器时仍有事件频率和内存差，取消后进程回收。
- **Verification** 每项耗时都能追溯到样本、单位和测量条件。

### U13. P2 Bisect

- **Goal** 缩小稳定失败的插件组合。
- **Requirements** R12
- **Dependencies** U4, U9
- **Files** `src/server/debug/bisect.rs`、`src/testdata/debug/plugins/conflict.lua`、`src/server/tools.rs`、`src/server/integration_tests.rs`
- **Approach** 基于本地固定版本插件清单和重放断言，在配置副本加载前过滤 spec。合并循环依赖并补齐依赖闭包。先各跑两次全量失败和空集成功对照。按子集及补集缩减，缓存相同有效集合，最后逐个剔除复验。默认最多 32 次，支持取消和读取进度。每次使用全新实例，预留复验预算。若缓存命中或依赖补全后集合未变，跳过该候选并推进分组，遍历完即停止。
- **Test scenarios**
  - Covers AE3. A+B 才失败时保留组合并报告各自单启结果。
  - 单插件故障保留必需依赖，启动异常未命中原断言时记无效试验。
  - 基线波动、预算耗尽或配置不能过滤时返回未决及已测集合。
- **Verification** 输出可复验的局部最小集合或未决原因，不承诺全局最小。

---

## Verification Contract

在 `nix develop .` 的工具链中验证。测试配置全部使用本地副本，记录 Neovim 版本、lazy.nvim 提交和可用采样器，避免依赖个人配置。

| 范围 | 验证入口 | 通过条件 |
| --- | --- | --- |
| U1–U4 | `src/neovim/integration_tests.rs` 和 MCP 实例 | 旧调用兼容，查询前后当前窗口、加载模块及目标配置一致 |
| U5–U9 | HTTP 双会话与 stdio，含失联、取消和恢复 | 私有资源不串用，进程、目录和监听均可回收 |
| U10–U13 | 固定故障配置与修复副本 | AE1–AE3 有可重复的证据，证据不足时不下确定结论 |
| 全量 | `./scripts/run-test.sh -- --show-output` | Rust、真实 RPC、HTTP 和动态工具回归通过 |
| 质量 | `pre-commit run --all-files` | Rustfmt、Clippy 全目标全特性零警告、StyLua、Markdown 通过 |

### Documentation

各单元同步更新 `docs/tools.md` 和 `docs/usage.md` 的参数、示例与副作用。删除 `README.md` 和工具文档中互相矛盾的固定数量，用静态路由的工具列表校验文档覆盖，动态工具单独说明。在 `ARCHITECTURE.md` 记录 KTD3–KTD6 及可信环境限制。

---

## Definition of Done

- 每个单元的 Verification 和关联场景通过，阶段验收附上输入、预期、实际结果与环境版本。
- 使用新工具完成快捷键失效、保存重复执行和插件组合冲突三条排查路径，无需调用者临时编写 Lua。
- 全量验证通过，文档与实际工具发现结果一致，清除废弃尝试、临时日志与实验产物。
