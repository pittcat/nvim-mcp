---
title: "feat: 无插件 Neovim 多实例发现、连接管理与 Skills 适配"
type: feat
date: 2026-12-15
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# feat: 无插件 Neovim 多实例发现、连接管理与 Skills 适配

## Goal Capsule

- **目标** 用户同时打开多个项目或同一项目的多个 Neovim 时，CLI 和 Agent 能找到目标、说明选择依据，并只操作已核实的实例。
- **方法** Rust 共享发现与身份判断逻辑。CLI 按次探测，MCP 按会话持有连接，Skills 按服务端实际能力选择流程。
- **依据** 以本计划的用户行为约定为验收依据。现有兼容行为以仓库源码和测试为准，新增接口均为拟议设计。
- **停止条件** 无法证明目标唯一、实例已替换或操作结果未知时停止写入。任何跨实例误写、跨会话断连或沙箱误接入都阻止发布。

## Product Contract

### Summary

P0 修复错误路由和失效连接，隔离 HTTP 会话。P1 让无插件用户通过 CLI 和 MCP 查询同一批实例。P2 持续观察实例变化，安全恢复连接。每一阶段同步交付对应的 Skill 规则和回归用例。

### Problem Frame

同一个文件可以同时出现在两个编辑器里，且只有一份含未保存的修改。现有插件按启动时的 Git 根或工作目录和 PID 命名，目录切换后名字不会更新。地址可以被复用，一个进程也可以监听多个地址。仅凭目录、地址或旧连接 ID 操作，都可能选错编辑器。

前次 Linux 实测确认无插件 Socket 直连和 MCP TCP 可用。同目录两个实例能分别返回正确 PID，但 CLI TCP 走了路径连接，目录 `a` 会匹配 `a.other`，进程退出后连接资源仍显示旧记录。HTTP 并发问题来自源码分析，实施前需用真实双会话验证。

### Requirements

- R1. **P0** CLI 与 MCP 正确区分本地路径和显式 TCP，项目匹配精确到目录边界。
- R2. **P0** 列表区分已退出、暂时无响应和身份变化，旧操作不能清理新连接或跨进程继续写入。
- R3. **P0** HTTP 客户端只能管理自己会话的连接、工具与跟踪。恢复同一有效会话保留其绑定。
- R4. **P1** 插件可选。发现本机可枚举的原生端点、插件端点和显式目标，按进程去重，排除调试沙箱。
- R5. **P1** 独立 CLI 和 MCP 共享查询、筛选、校验及错误语义。支持同目录、跨项目、嵌套工作区和运行中切换目录。
- R6. **P2** 观察新开、退出、卡顿和恢复。仅在能验证原身份时自动恢复，绝不自动重放可能有副作用的请求。
- R7. **P2** 按 PID、地址、工作区或文件消歧。目标不唯一时 Agent 提请用户选择，服务端拒绝隐式写入。
- R8. **贯穿** 所有相关 Skills 支持有无插件、新旧服务端、资源不可用及单独安装，保留旧直连方式与插件自定义工具。

### Key Flows

- **同仓库** 两个进程打开同一文件时展示 PID、当前目录、文件和修改状态。用户选择后重新核验，仅对所选连接执行。修改状态只作提示。
- **跨项目** 从 A 启动服务，只自动绑定 A。用户显式选择 B 后可以同时操作 A 和 B。B 切换到 C 时刷新归属并撤销旧的项目选择。
- **退出重启** 同地址出现新进程时旧选择失效。告知用户身份变化，重新选择并建立新绑定。旧操作即使超时也不补发。

### Scope Boundaries

- 不增加常驻 Daemon、跨进程全局连接库、远程端口扫描或编辑器窗口焦点推断。独立 CLI 的管理范围是本次调用的连接和观察任务。
- 不保证枚举任意自定义路径、其他用户或其他主机的进程。保留显式地址入口。HTTP 隔离针对会话资源，连接同一编辑器的两个用户仍能看到同一份编辑内容。
- 不新增插件必装步骤，不改 Lua 自定义工具定义格式，不扩展沙箱执行功能。

## Planning Contract

### Key Technical Decisions

- KTD1. **共享 Rust 核心，分开持有状态**。独立 CLI 复用 Neovim 客户端，无需 MCP 客户端。常驻进程会引入第二套生命周期和持久化问题，本期无需它。(session-settled: user-approved — chosen over a separate daemon: keep standalone use simple)
- KTD2. **候选地址只提供线索**。按 [Neovim 官方 serverlist 文档](https://neovim.io/doc/user/vimfn/#serverlist())，跨进程枚举有选项和平台限制。已有可信连接可按能力尝试 peer 信息，首次启动从当前用户的运行目录和插件目录获取候选，禁止依赖已连接实例才能发现第一个目标。对旧版本、Windows 或自定义运行目录给出覆盖范围和显式连接提示。
- KTD3. **分离地址、进程和连接**。保留地址哈希作为会话内连接 ID 的兼容起点。进程身份由本机作用域、PID 和可信启动标记组成，连接代次只在成功安装客户端时递增。优先使用可核验的本机进程启动时间及对端凭据。证据不足时只认可当前连续 RPC 通道，禁止跨通道自动合并或重连。远程 TCP 的 PID 不与本机 PID 合并。
- KTD4. **每个 HTTP 会话独立持有 RPC 客户端**。复用启动目标描述，按会话建立连接。这样主动断开、重连和动态工具注销只影响所有者。代价是同一 Neovim 可有多条连接，需覆盖会话结束清理。共享连接加引用计数仍需协调跟踪和工具注销，当前没有共享物理通道的硬约束。
- KTD5. **显式选择与写入保护**。已绑定且未发生替换的明确 ID 继续可用。基于选择器的调用必须先解析成唯一绑定。发生身份替换后为新实例分配新 ID，旧 ID 在会话内保留失效标记，兼容客户端也不能误写。自动恢复和重新执行是两个独立动作。(session-settled: user-approved — chosen over picking the first match: avoid editing the wrong instance)

### High-Level Technical Design

**组件关系**

```mermaid
flowchart TB
  CLI[独立 CLI] --> Core[发现与选择]
  Skills[Skills] --> MCP[MCP 工具与资源]
  MCP --> Core
  MCP --> Session[会话连接表与动态工具]
  Core --> Probe[只读 RPC 探测]
  Session --> Client[绑定代次的 RPC 客户端]
  Probe --> Nvim[Neovim]
  Client --> Nvim
```

**发现数据流** 原生运行目录、插件命名、可信父进程地址和显式目标 → 校验文件类型、属主与来源 → 限时 RPC 握手 → 排除沙箱 → 核验身份并合并别名 → 按当前项目过滤 → 输出脱敏摘要。探测期间禁止加载插件、注册工具、切换窗口或返回正文。显式 TCP 以外的网络地址只作提示。

**选择决策** 先按显式地址或 PID 缩小候选，再与用户指定的工作区、文件条件求交。没有显式项目时默认使用调用方项目，显式跨项目目标可覆盖默认值。零匹配返回原因，多匹配返回候选，证据冲突或结果不完整时要求明确目标。仅唯一且已核验的匹配能建立绑定。

**调用协议**

```mermaid
sequenceDiagram
  participant A as Agent
  participant S as 会话
  participant N as Neovim
  A->>S: 列举并解析选择条件
  S->>N: 读取身份和当前上下文
  S-->>A: 候选或唯一实例
  A->>S: 显式连接并取得 ID 与代次
  A->>S: 提交目标和操作
  S->>N: 在固定客户端上复核并执行
  S-->>A: 结果或拒绝原因
```

**连接生命周期**

```mermaid
stateDiagram-v2
  [*] --> Available: 探测通过
  Available --> Connected: 会话绑定
  Connected --> Unresponsive: 超时
  Unresponsive --> Connected: 原通道恢复
  Connected --> Stale: 通道结束
  Unresponsive --> Stale: 确认断开
  Stale --> Connected: 原身份验证成功且允许恢复
  Stale --> Replaced: 身份改变或无法证明
  Replaced --> Available: 用户重新确认
  Connected --> [*]: 主动断开
```

**所有权生命周期** 会话创建时复制启动目标，首次访问时建立独立绑定，连接替换时撤销旧代次关联的工具与跟踪，会话终止时取消观察和重试并关闭所属通道。传输短暂中断保留仍有效的会话。

**入口与模式**

| 入口 | 默认范围 | 状态归属 |
|---|---|---|
| `--connect manual` | 无预绑定，按需发现 | 当前 MCP 会话 |
| `--connect auto` | 启动时绑定当前项目全部已核验实例 | 新发现仅提示，不改变既有选择 |
| `--connect <target>` | 指定 Socket、管道或数字 IP 和端口 | 失败沿用启动报错 |
| `instances list/inspect/status/watch` | 当前项目，显式 `--all` 可跨项目 | 临时探测，退出释放 |

**拟议接口** 以下为设计草图，字段名在实现时按现有请求类型统一。

| CLI | MCP | 行为 |
|---|---|---|
| `instances list [--all] [--json]` | `list_instances` | 返回实例、别名来源、覆盖范围与警告 |
| `instances inspect --pid N` | `inspect_instance` | 返回核实后的身份、目录、Buffer 摘要和能力 |
| `instances inspect --project P --file F` | `resolve_instance` | 唯一匹配或明确的歧义结果 |
| `instances status` | `connection_status` | CLI 报可达性，MCP 另报本会话绑定、代次与最后探测时间 |
| `instances watch` | 重复查询 `list_instances` 和 `connection_status` | CLI 输出变化事件，MCP 提供可比较快照 |
| 当次调用重新指定目标 | `reconnect` | 仅 MCP 能恢复本会话持有的连接 |

保留 `get_targets` 的插件路径数组和旧空集错误，保留 `nvim-connections://` 数组及 `id`、`target` 字段。新列表空集返回成功和空数组，部分失败携带警告。CLI JSON 输出只写 stdout，诊断写 stderr，查询成功含空列表退出 0，参数错误 2，无法解析唯一实例或探测失败 1。

## Implementation Units

### U1. P0 修正连接分派和目录匹配

- **覆盖** R1。无前置依赖。
- **文件** `src/main.rs`、`src/server/core.rs`、`src/server/tools.rs`、`src/neovim/client.rs`、`lua/nvim-mcp/init.lua`。
- **做法** 先固定两项已复现故障。统一解析目标并分派到现有路径或 TCP 客户端。按末尾数字 PID 拆分插件文件名，全量比较转义根，取消将项目路径拼入 glob。对百分号碰撞再用实时目录验证。仅在显式连接后发现自定义工具。
- **测试与验收** `src/server/core.rs`、`src/server/integration_tests.rs`、新增 `tests/instances_cli.rs`。覆盖 IPv4、括号 IPv6、路径、拒绝连接、同根双 PID、`a` 与 `a.other`、含点号和方括号的项目。按返回 PID 验证无串连。

### U2. P0 统一连接快照、身份与存活探测

- **覆盖** R2。依赖 U1。
- **文件** `src/server/core.rs`、`src/server/resources.rs`、`src/server/tools.rs`、`src/neovim/client.rs`、新增 `src/neovim/identity.rs`。
- **做法** 复用现有 generation 条件删除，一次取出客户端、身份与代次，锁外执行限时只读探测。列表剔除确认死亡的记录，超时保留并标记，旧 ID 查询仍返回有恢复提示的 `stale_connection`。替换时先验证新通道，再原子提交，失败保留健康旧通道。对同一目标串行化安装，过期结果不得更新新代次。
- **测试与验收** `src/server/core.rs`、`src/neovim/integration_tests.rs`、`src/server/integration_tests.rs`。退出后首次读取资源即剔除，忙碌恢复不换 ID，同路径换 PID 拒绝旧请求，延迟探测与断开交错时新连接仍可用。

- **身份边界** 把已用 ID 纳入会话内冲突检测，覆盖主动断开和被动清理后复用地址的情况。新会话必须重新选择，Skills 不从历史对话恢复裸 ID。新增客户端携带服务端签发的会话绑定标识和代次，跨会话或过期即拒绝。旧客户端不得把地址哈希当成跨会话身份证明。

### U3. P0 隔离 HTTP 会话及关联资源

- **覆盖** R3。依赖 U2。
- **文件** `src/main.rs`、`src/http_transport.rs`、`src/server/core.rs`、`src/server/hybrid_router.rs`、`src/server/lua_tools.rs`、`src/server/debug/session.rs`。
- **做法** 替换 `server_for_http_session` 对可变注册表的共享。保留启动目标可用这一行为，避免模板持有多余长连接。所有查找、资源、路由、通知与清理均以会话为界。失效会话要求重新初始化，禁止从其他会话继承手动绑定。
- **测试与验收** 调整 `src/server/core.rs` 的启动继承测试，扩展 `src/server/integration_tests.rs` 的 HTTP resume 场景和 `src/server/debug/session.rs`。A、B 连同一进程后 A 断开或重新连接，B 的工具、跟踪及请求继续工作。新会话看不到 A 的手动连接。会话销毁后无遗留任务。

- **启动与恢复** HTTP 首次访问复核模板中的目标身份与项目，拒绝将同地址的新进程直接继承给新会话。测试在服务启动后、客户端首次初始化前替换目标。若收到失效会话 ID，沿用现有重新初始化流程。

### U4. P1 无插件发现与工作区归属

- **覆盖** R4、R5。依赖 U1、U2。
- **文件** 新增 `src/neovim/discovery.rs`，接入 `src/neovim/mod.rs`、`src/server/core.rs`、`src/server/debug/sandbox.rs`、`src/server/lua_tools.rs`。
- **做法** 按 KTD2 获取候选，显式支持 `$NVIM` 和 `--listen` 地址。Unix 只探测可确认属主的本地 Socket，跳过链接、普通文件和不可验证来源，扫描不删除文件。替换旧扫描的自动删除行为。只读检查 `NVIM_MCP_DISABLE` 并排除本服务沙箱，探测失败不自动接入。限制并发、单目标超时及整轮预算，超限报告不完整。
- **工作区** 根据实时全局 CWD 求 Git 根，无仓库回退到规范化目录。窗口局部目录和当前文件单列。显式子目录按路径组件筛选，兼顾符号链接、嵌套仓库和 worktree。文件筛选只查已加载文件名，不打开文件。
- **测试与验收** `src/neovim/discovery.rs`、`src/neovim/integration_tests.rs`、`src/server/core.rs`。覆盖冷启动无插件原生地址、插件与原生双地址、旧版本、不支持枚举的平台、非 Neovim Socket、失效文件保留、沙箱、目录切换与部分超时。更新旧的删除断言，验证候选仍被过滤。

- **冷启动验收** 在无插件、无父地址、无任何已有连接时，从受信任的本机 Neovim 运行目录枚举候选。按平台和版本核对目录来源，禁止遍历整个临时目录树。原生地址不含项目名，必须先用最小探测确认归属，再获取所选范围的 Buffer 摘要。插件入口、原生入口和显式地址采用相同的沙箱排除规则。隔离实验内部专用连接保持原路径。

### U5. P1 交付 CLI 和 MCP 查询接口

- **覆盖** R4、R5、R7。依赖 U3、U4。
- **文件** `src/main.rs`、`src/lib.rs`、`src/server/tools.rs`、`src/server/resources.rs`、`src/server/hybrid_router.rs`、新增 `src/neovim/selection.rs`、`docs/tools/`。
- **做法** 按接口表接入 list、inspect、status 和解析工具，观察与恢复由 U6 提供。沿用管理子命令分流，独立 CLI 不启动 stdio 服务。未连接时仍可发现与解析。查询不隐式注册连接，`connect` 可接受预期身份并在绑定时核验。维护稳定的机器输出和脱敏错误。
- **测试与验收** 新增 `tests/instances_cli.rs`，扩展 `src/server/integration_tests.rs`、`tests/skills_cli.rs`。同一组实例在 CLI JSON 和 MCP 返回一致的进程集合。覆盖零结果、重复文件、显式跨目录、条件冲突、资源不可用、目标在解析后退出，以及旧命令帮助和参数冲突。

### U6. P2 观察变化与恢复原连接

- **覆盖** R2、R6。依赖 U5。
- **文件** 新增 `src/neovim/monitor.rs`，接入 `src/main.rs`、`src/server/core.rs`、`src/server/tools.rs`、`src/server/resources.rs`。
- **做法** 前台 watch 首次输出快照，后续按变化输出新增、离开、上下文变化和响应恢复，JSON 模式每行一个事件。MCP 查询按需刷新，自动模式在会话存续期低频刷新。合并重复探测，禁止重叠轮次。自动模式只对原绑定尝试有限退避恢复，手动模式使用显式 `reconnect`。主动断开、会话结束或证据不足立即停止恢复。
- **测试与验收** `src/neovim/monitor.rs` 用可控时钟覆盖退避上限、重复事件、取消和晚到结果。`tests/instances_cli.rs` 与 `src/server/integration_tests.rs` 验证新开进程可见、忙碌不误删、原进程换地址、地址复用、主动断开后不反弹、退出无后台残留。

### U7. P2 在执行边界保护选择结果

- **覆盖** R6、R7。依赖 U2、U3、U5，联验 U6。
- **文件** `src/server/tools.rs`、`src/server/hybrid_router.rs`、`src/server/lua_tools.rs`、`src/server/debug/tools.rs`、`src/neovim/client.rs`。
- **做法** 所有可改变状态的入口包括导航、任意 Lua、动态工具和跟踪，都走会话绑定检查。固定同一客户端，禁止验证后再按 ID 查另一条通道。为依赖当前文件的调用传递预期 Buffer、路径和可选 changedtick，在同一次目标端调用中检查后执行。旧客户端显式 ID 仅保证进程绑定，不承诺其未提供的文件条件。
- **失败语义** 歧义、身份变化和上下文漂移分别返回候选、重新选择或重新读取提示。写入超时报告结果未知，恢复链路不得重发。保留沙箱信任确认。
- **测试与验收** `src/server/integration_tests.rs`、`src/server/hybrid_router.rs`、`src/server/debug/experiment_tests.rs`。两个编辑器打开同文件，用临时缓冲区标记验证只改目标。验证选中后切换 Buffer、重新连接、同名自定义工具冲突、超时后计数最多增加一次。

- **动态调用** 当前 `src/server/hybrid_router.rs` 会把参数交给自定义工具校验。先提取并验证服务端保留的绑定元数据，再按原 schema 校验业务参数。用拒绝额外字段的插件工具验证兼容性，并在工具查找和调用之间触发重连，证明旧工具不会传给新客户端。

### U8. 全阶段适配 Skills、安装包与使用文档

- **覆盖** R1–R8。U1 起同步维护，U3、U5、U7 分阶段验收，不提前宣称后续能力。
- **文件** `skills/shared/connection-safety.md`、下表对应的 `skills/<名称>/SKILL.md`、`src/skills/catalog.rs`、`docs/skills/setup.md`、`docs/skills/scenarios.md`、`README.md`、`ARCHITECTURE.md`。
- **做法** 先检查实际工具与参数能力。新服务端走发现、消歧、连接、环境复核、执行。旧服务端先读连接资源，再按需查插件目标或请求原生地址，使用 `connect` 或 `connect_tcp` 和 `debug_get_environment`。资源不可用时走工具，列表非空也要查找尚未连接的目标。无法验证时停止写入。旧版 CLI TCP 给出 MCP 回退办法。
- **测试与验收** `tests/skills_catalog.rs`、`tests/skills_install.rs`、`tests/skills_cli.rs`、`tests/skills_lua.py`、`src/server/tools.rs`。核对工具名、参数、共享引用和独立安装内容，覆盖升级、用户修改保护与旧服务端缺工具。用实际对话记录验证选择及拒绝行为，不能只检查关键词。

| Skill | 具体适配与验收 |
|---|---|
| `nvim-mcp` | 无插件优先说明原生地址，列出覆盖限制，按身份恢复，遇歧义只询问必要信息 |
| `nvim-context` | 区分同名 Buffer、未保存内容和当前窗口，切换后重新取证 |
| `nvim-debug`、`nvim-lsp-debug` | 诊断绑定 PID、Buffer 和工作区，防止合并不同实例的日志或 LSP 状态 |
| `nvim-performance` | 跟踪只归创建会话，断线报告中断，禁止跨代次继续采样 |
| `nvim-plugin-dev`、`nvim-config-fix` | 区分用户实例和沙箱，保留可信配置确认与清理规则 |
| `generate-safe-nvim-lua`、`rewrite-unsafe-nvim-lua` | 保持离线可用，只有转入实际执行才要求目标核验，不增加 MCP 或插件安装前提 |

## Verification Contract

| 检查 | 范围与通过条件 |
|---|---|
| `nix develop .` 后运行 `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings` | 全部单元，格式和 lint 无错误 |
| `./scripts/run-test.sh -- --skip=integration_tests --show-output` | 纯逻辑、命令契约与安装回归，不能替代真实编辑器验证 |
| `./scripts/run-test.sh -- --show-output` | 全套 Rust 测试，额外确认真实 stdio 和双 HTTP 会话用例均实际执行 |
| `./scripts/check-skills-package.sh`、`pre-commit run --all-files` | Skill 包与 Markdown 检查，核对单独安装后的共享文件 |
| 隔离环境端到端 | 两个工作区各开两个编辑器，混用插件与原生地址，再开一个禁用发现的沙箱。记录实际 PID、别名、代次、选择依据、操作前后标记与退出后的列表 |

Linux 覆盖完整矩阵。macOS 验证运行目录与路径规范化，Windows 验证命名管道、显式 TCP 和不支持枚举时的提示。按平台记录版本、执行结果和未覆盖项。测试使用临时目录和自建进程，不读取或清理开发者的真实实例。测试根隔离须覆盖全局插件扫描和原生运行目录。

## Definition of Done

- **P0** 两个已复现缺陷均有失败基线和修复证据。退出记录及时移除，忙碌实例可恢复，双会话互不撤销绑定。
- **P1** 无插件冷启动可发现受支持的原生实例，无法枚举时显式连接可用。CLI 和 MCP 在同条件下得出相同选择，旧插件工具可调用。
- **P2** 新开、目录变化、退出、重启均可观察，重复探测不产生重复执行。错误实例和沙箱的标记始终不变。
- **Skills** 九个入口逐项核对。至少保留无插件成功、歧义等待、旧版本降级、超时不重放四类对话验收记录，去除真实路径与内容。

### Rollout and Recovery

按 U1–U8 的依赖在同一 PR 内验收。发布说明标明 HTTP 新会话不再继承其他会话的手动连接，以及发现扫描不再删除陈旧文件。若原生发现或自动恢复出现误判，提供关闭这两项能力的独立开关，保留显式连接、身份保护和会话隔离。回退验证须证明插件直连和无插件直连均可用。
