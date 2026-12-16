---
title: "feat: Neovim 与 AI Agent 实时编辑协作 - Plan"
type: feat
date: 2026-12-16
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Neovim 与 AI Agent 实时编辑协作

## Goal Capsule

- **Objective** 用户在 Neovim 终端与 Agent 对话时，可以继续输入，在代码窗口查看定位、审查结果和外部修改，并保留未保存的工作。
- **Means** 扩展现有 MCP 工具与资源，提供独立 CLI 联动，随二进制分发适配后的 Skills（KTD1–KTD6）。
- **Authority** 用户指定的实例和操作范围优先，其次遵循 R1–R8 及现有接口契约。外部 Hook 输入只提供候选文件。
- **Stop conditions** 无法证明目标身份、版本或操作授权时停止对应写操作。若必须破坏旧接口或放宽实例隔离才能交付，暂停相关单元并提交决策。
- **Execution profile** 一个 PR，先验收 P0，再验收 P1。每个功能随对应 Skill 和测试交付，U7 验收打包后的整体行为。实现者负责提供验证证据，由维护者决定合并和发布。

---

## Product Contract

### Summary

P0 让 Agent 从当前编辑状态解释代码、定位问题并把发现交回 Quickfix。P1 让用户选择同步外部改动、查看修改标记，并让支持订阅的客户端及时刷新上下文。

### Problem Frame

当前导航会先打开文件再检查预期版本，失败时用户的终端窗口可能已经被替换。解释选区需要多次查询，跨调用时用户可能切换了文件。Agent 直接写磁盘时又绕开了 MCP，用户难以判断哪些缓冲区已刷新、哪些还保留着本地编辑。

### Requirements

#### P0

- R1. 导航可复用代码窗口或分屏，保留输入焦点。预期不符、目标坐标无效时不得切换可见文件或移动光标。
- R2. 读取 Quickfix 和指定窗口的位置列表，允许用户要求 Agent 发布独立的审查列表，保留原列表以便返回。
- R3. 一次目标端调用获取当前文件、光标、活动选区、修改状态、版本、语义作用域和诊断摘要。反映未保存内容，标明缺失或截断的数据。

#### P1

- R4. 支持手动展示文件及 Claude Code、Codex 编辑后的可选同步。未保存文件保留原文并提示冲突，不能唯一定位实例时跳过自动操作。
- R5. 用户可独立开启修改高亮，查看新增、修改、删除和审查标记，逐处跳转并清除指定批次。不得把不确定的磁盘变化归为 Agent 的修改。
- R6. 客户端可按连接读取和订阅编辑器状态、缓冲区、诊断、Quickfix 和活动选区，断开后不再收到旧连接的事件。

#### Cross-cutting

- R7. 既有调用参数、成功结果、坐标约定和资源保持兼容，保留多实例身份校验及 HTTP 会话隔离。
- R8. 随包 Skills 根据实际能力选择新工具，说明副作用，并为旧服务端、缺少订阅及单独安装提供可验证的回退。

### Key Decisions

- 自动同步和高亮分别显式启用，安装 Skill 不修改客户端配置。Governs R4, R5, R8. (session-settled: user-approved — chosen over automatic activation: preserve editor preferences)
- 实例有歧义时停止自动操作，未保存内容优先。Governs R1, R4, R7. (session-settled: user-approved — chosen over selecting the most active instance: avoid acting on a different workspace)

### Actors and Key Flows

- F1. 用户在终端要求定位错误。Agent 核验实例，读取列表和目标版本，展示代码，返回实际位置。用户仍可在原终端输入。Covers R1–R3, R7.
- F2. 用户要求审查。Agent 先报告发现，经用户要求后发布列表。用户用 `:cnext` 浏览，用 `:colder` 返回。Covers R2, R5, R8.
- F3. 外部客户端完成编辑。Hook 按文件验证归属，刷新安全目标，报告冲突。已订阅的客户端收到变化通知后重新读取。Covers R4–R8.

### Acceptance Examples

- AE1. 在终端中使用过期 changedtick 导航，收到 `context_changed`，窗口、焦点和光标均与调用前一致。
- AE2. 同一补丁修改两个文件，其中一个有未保存修改。仅干净文件刷新，冲突文件内容和 modified 标志不变，返回逐文件结果。
- AE3. 两个 HTTP 会话订阅同一实例。一个退订后另一个仍可刷新。原地址被新进程复用时，两者均不能自动继承新进程的事件。
- AE4. 只安装 nvim-context 且服务端较旧，仍能解释活动选区。退出可视模式后不会引用历史选区。

### Scope Boundaries

- 本轮支持用户手动配置 Hook。P2 的客户端自动安装、权限配置、最近活跃实例排序留到后续。
- 不监听整个文件系统，不从任意 Shell 命令猜测写入路径，不新增通用编辑器命令集、自动保存或自动合并。审查标记不修改源文件。
- 不保证所有 MCP 宿主都提供订阅接口。普通查询始终可用。

---

## Planning Contract

### Key Technical Decisions

- KTD1. **沿用静态工具路由。** 在 `src/server/tools.rs` 的 `build_tool_router` 合并协作工具，复用现有连接解析和错误映射。对旧客户端保留原导航默认行为，Skill 发现新参数才请求保焦点模式。新结果注明零基行、UTF-8 字节列、半开区间，Quickfix 原生列含义另行保留。
- KTD2. **在 Neovim 内核验并操作。** 参考 `src/neovim/lua/read_document.lua` 的预期校验，把身份、缓冲区版本与位置绑定到一次请求。加载可能触发 autocmd，提交显示前重新校验。若外部回调改变状态，只清理本次创建且仍受控的窗口，报告实际状态，禁止盲目回滚用户操作。
- KTD3. **客户端分别解析，共用同步逻辑。** [Claude Code Hooks](https://code.claude.com/docs/en/hooks) 的 Edit/Write 读取目标路径。[Codex Hooks](https://developers.openai.com/codex/hooks/) 的 apply_patch 从 `tool_input.command` 解析补丁头及移动目标。仅处理能确认成功的写入。未知格式、删除、失败或无法判断结果时返回跳过原因，保留手动入口。
- KTD4. **区分变化和归因。** 干净的已加载 buffer 可提供刷新前文本，刷新后计算差异。只有具备可信编辑范围或可核对前后内容的操作才标为 Agent 修改。仅有路径时展示为外部变化。没有旧文本时仅报告同步状态，不把整份文件标成新增。
- KTD5. **会话拥有订阅，Neovim 拥有可见标记。** 使用锁定的 rmcp 0.14.0 的订阅处理器与 `notify_resource_updated`，按 [MCP Resources](https://modelcontextprotocol.io/specification/2025-11-25/server/resources) 发送 URI，内容通过读取获得。短命 Hook 退出后标记仍要存在，故标记由实例按来源批次维护，不能依赖 CLI 进程存活。
- KTD6. **保留九个 Skill 入口。** 当前目录和离线安装清单已有连接、上下文、语言诊断和调试入口。按用户意图扩展这些入口，公共规则通过 `skills/shared/connection-safety.md` 随每个 Skill 分发，避免多个入口争抢同一请求。

### High-Level Technical Design

| 触发 | 所有者和边界 | 成功 | 失败或结束 |
|---|---|---|---|
| MCP 工具调用 | 当前会话解析连接，Lua 校验目标 | 返回实际位置或有版本的快照 | 明确报告过期、歧义或无效位置 |
| CLI 或 Hook | 独立进程按可信项目范围发现实例 | 逐文件同步，按需创建标记 | 单个冲突不阻塞其他文件 |
| 首次订阅 | 会话按连接代次注册独立 RPC 通道回调 | 订阅成功后客户端读取初始快照 | 注册失败不留下订阅 |
| 编辑器事件 | 通知处理器只投递变化信号 | 合并同一资源事件，客户端重读 | 队列满时保留待刷新状态 |
| 最后退订或断开 | 该会话取消任务和自身 autocmd | 其他会话继续工作 | 旧代次事件丢弃，重连后重新订阅 |

### System-Wide Impact and Risks

- `src/server/core.rs` 的连接 ID 可随地址复用。订阅键须包含会话与连接代次，事件发送前复核，避免旧通知送到新进程。
- 同一 Neovim 的窗口、Quickfix 和标记对编辑器用户共享。会话隔离约束服务端路由和清理权限，无法让同一实例的可见界面私有化。发布前明确告知用户。
- Hook 输入不可信。以用户配置的项目根或显式目标限制探测，规范化路径并检查符号链接，拒绝越界、非普通文件及临时会话产物。不得用事件指定的地址扩大搜索范围。日志不记录补丁、选区原文或完整诊断。
- 大文件、慢解析器和高频事件可能阻塞编辑器。限制返回大小和差异计算预算，超限退化为摘要，保留可观察的降级原因。具体阈值由实现阶段的大文件与突发事件测量确定。

### Sequencing

先完成 U1–U3 的 P0 验收。U4 为 U5 提供刷新前后数据，U6 复用 U2、U3 的只读快照。U7 汇总两阶段安装和真实对话证据。每个单元均须在同一变更中更新对应 Skill。

---

## Implementation Units

### U1. P0 安全导航和窗口选择

- **目标与依赖** R1, R7, R8。无前置。先用 AE1 固定现有回归。
- **文件** `src/server/tools.rs`、`src/neovim/client.rs`、`src/neovim/lua/navigate.lua`、`skills/nvim-context/SKILL.md`。
- **方案** 按 KTD1–KTD2 增加可选窗口策略、保焦点和居中。规范化路径，先定位并验证目标 buffer 和坐标。当前标签页优先复用目标窗口，其次普通文件窗口，最后创建分屏。跳过浮窗、终端、帮助、Quickfix、插件面板及不宜替换的已修改窗口。移动后回读真实位置。Skill 区分“展示给我”和“切换过去”。
- **测试** `src/neovim/integration_tests.rs`、`src/server/integration_tests.rs`。
  1. AE1 及错误路径、错误 buffer、越界行、非法多字节列均无可见跳转。
  2. 仅有终端时新建分屏，已有目标窗口和符号链接别名时复用，输入焦点不变。
  3. 加载回调改变目标时停止，旧参数成功响应保持兼容。
- **验收** 对照调用前后窗口、buffer、光标和焦点断言 F1，保留真实终端演示截图。

### U2. P0 Quickfix 与审查发布

- **目标与依赖** R2, R7, R8。复用 U1 的位置约定。
- **文件** 新增 `src/server/collaboration.rs`、`src/neovim/lua/quickfix.lua`，更新 `src/server/mod.rs`、`src/server/tools.rs`、`skills/nvim-debug/SKILL.md`、`skills/nvim-lsp-debug/SKILL.md`。
- **方案** 提供 `get_quickfix`、`get_location_list` 和 `publish_findings`。读操作返回列表 ID、版本、标题、当前索引、分页及无效条目。虚拟列无法准确转换时保留原值并禁止自动跳转。发布前整批校验路径、版本及范围，用原生列表 API 新建带来源的列表，不自动打开窗口。提示新列表会改变当前列表并受原生历史容量限制。Skill 只在用户要求发布时执行。
- **测试** `src/server/integration_tests.rs`、`src/neovim/integration_tests.rs`。
  1. 空列表、窗口失效、分页中途列表被替换时分别返回可辨识结果。
  2. 中文、制表符、文件名带空格和无位置消息保持原意。
  3. 批内单项无效时原列表不变，成功时验证 F2 和位置列表独立性。
- **验收** 用户能从编译错误进入审查列表再返回，源码和输入焦点不变。

### U3. P0 紧凑上下文

- **目标与依赖** R3, R7, R8。依赖 U1、U2 的校验与工具路由。
- **文件** `src/server/collaboration.rs`、新增 `src/neovim/lua/context.lua`、`skills/nvim-context/SKILL.md`、`skills/nvim-lsp-debug/SKILL.md`。
- **方案** `get_context` 一次调用生成有版本的快照，默认仅返回选区范围、诊断计数和作用域链。按需返回受限文本。沿用 `src/server/lua/debug/language.lua` 的已附着解析器策略，按祖先节点提取名称与范围。缺少解析器时仍返回基础字段。保留现有 Skill 的活动选区 Lua 回退和按 ID 的 guarded read。
- **测试** `src/neovim/integration_tests.rs`、`src/server/integration_tests.rs`、`tests/skills_lua.py`。
  1. 未保存文本与磁盘不同，结果对应 live buffer，版本可直接用于后续 read。
  2. 正反向、行选、块选及退出选区后均正确，块选不伪造连续文本。
  3. 嵌套作用域、无 parser、超长文本和跨请求版本变化均明确区分。
- **验收** 记录目标端调用次数和响应大小。常规上下文只需一次快照调用，完整诊断仍由原调试工具承担。

### U4. P1 外部编辑同步

- **目标与依赖** R4, R7, R8。依赖 U1，采用 KTD3。
- **文件** `src/main.rs`、`src/lib.rs`、新增 `src/surface.rs`、`src/neovim/lua/surface.lua`、`skills/nvim-mcp/SKILL.md`、`docs/skills/setup.md`。
- **方案** 增加 `open` 和 `hook` 子命令，分别支持显式文件列表与标准输入事件。用户手动注册 Hook 才启动自动同步。复用 `src/neovim/selection.rs` 的项目选择，先确认唯一实例，再判断文件是否已加载。未打开文件仅加入列表，已加载且干净时仅刷新目标，保持用户全局选项。按文件返回状态，手动命令明确失败，Hook 限时并避免阻断宿主。Skill 给出两套接入、验证、停用与手动回退示例。
- **测试** 新增 `tests/surface_cli.rs`，扩展 `src/neovim/integration_tests.rs`，沿用 `tests/location_scope.rs` 的未授权地址哨兵。
  1. Claude Edit/Write、Codex 多文件新增更新和移动、重复事件、未知输入及失败事件。
  2. AE2、文件在刷新前变脏、无实例、同项目多实例及目标重启。
  3. 越界符号链接、临时目录、恶意路径、超时均不触及其他实例或改变全局选项。
- **验收** 两种客户端各保留一份脱敏事件及逐文件结果，停用 Hook 后仍能手动同步。

**接口边界** `src/main.rs` 只解析命令与输出结果。由 `src/lib.rs` 导出同步入口，在库内复用私有 Neovim 模块。显式 `open` 按 U1 展示，Hook 仅后台添加或刷新。若编辑器已自行重载，按 KTD4 的无基线分支处理。

### U5. P1 可审查的修改标记

- **目标与依赖** R5, R7, R8。依赖 U2、U4。
- **文件** `src/surface.rs`、`src/server/collaboration.rs`、新增 `src/neovim/lua/review.lua`、`skills/nvim-context/SKILL.md`、`skills/nvim-debug/SKILL.md`。
- **方案** 由用户在 Hook 参数或显式发布请求中开启标记。按 KTD4 计算有界差异，以独立 namespace 和批次 ID 管理 Extmark，删除显示在有效锚点。提供 `review_marks` 的列出、前后跳转、按批清除，跳转复用 U1。保存成功清除该 buffer 的修改标记，审查发现按批清除。卸载时回收索引，限制批次数，关闭时提供清理入口。
- **测试** `src/neovim/integration_tests.rs`、`src/server/integration_tests.rs`、`tests/surface_cli.rs`。
  1. 新增、替换、删除到空文件、后续插入导致行号移动，均可定位。
  2. 无基线、并发改动、重复事件及超预算时不错误归因，不重复标记。
  3. 保存失败保留标记，保存成功和跨会话清理只影响预期范围，关闭功能不创建标记。
- **验收** 展示启用、跳转和清理前后截图，确认无额外文件写入或 buffer 文本修改。

### U6. P1 MCP 资源订阅

- **目标与依赖** R6–R8。依赖 U2、U3，遵循 KTD5。
- **文件** `src/server/resources.rs`、`src/server/core.rs`、`src/server/mod.rs`、新增 `src/server/subscriptions.rs`、`src/neovim/client.rs`、新增 `src/neovim/lua/events.lua`、`skills/nvim-mcp/SKILL.md`、`skills/nvim-lsp-debug/SKILL.md`。
- **方案** 每连接列出 `nvim-session://{connection_id}`、`nvim-buffers://{connection_id}`、`nvim-diagnostics://{connection_id}`、`nvim-quickfix://{connection_id}`、`nvim-selection://{connection_id}`。实现读取、订阅和退订。按通道隔离 augroup，处理窗口模式、光标、buffer 生命周期、诊断和 Quickfix 命令事件。发布列表时主动失效，其他插件直接改列表时用订阅期间的低频版本检查补足。通知在 `handle_notify` 分流，避免消耗调试通知队列。慢客户端合并刷新，断开清理任务和 autocmd，异常掉线由目标端检查通道失效后清理。
- **测试** `src/server/integration_tests.rs`、`src/neovim/integration_tests.rs`、新增 `tests/resource_subscriptions.rs`。
  1. stdio 与有会话的 HTTP 实际收取通知并重新读取五类资源，未订阅客户端收不到通知。
  2. AE3、重复订阅、重复退订、连接替换及旧事件延迟到达。
  3. 快速输入和诊断突发后最终快照一致，慢客户端不阻塞 RPC，停止后不遗留定时器或任务。
- **验收** 客户端不支持订阅时直接读取结果等价，Skill 不声称自己能常驻监听。

**生命周期验收** 区分单次 HTTP 请求结束和 MCP 会话结束。前者保留订阅，后者释放全部资源。先订阅再读取初始快照，若读取期间收到更新则再次读取。验证两条连接并发和断线后的监听器数量，不能用仅检查订阅返回成功替代实际收件。

### U7. Skills 分发与行为验收

- **目标与依赖** R1–R8。P0 完成后先验收 U1–U3，P1 完成后覆盖 U4–U6。
- **文件** `skills/shared/connection-safety.md`、`src/skills/catalog.rs`、`docs/skills/scenarios.md`、`docs/skills/setup.md`、`docs/tools.md`、`docs/resources.md`、`README.md`、`scripts/check-skills-package.sh`。
- **方案** 以实际工具 schema、资源列表和宿主能力分支。旧服务端缺少安全窗口参数时返回位置并说明限制，禁止静默调用会抢焦点的导航。缺少发布能力时输出可复制结果，禁止自动回退到写入 Lua。检查其余 Skills 的交叉引用和权限描述。新增引用文件必须登记到编译期目录和包清单。
- **测试** `tests/skills_catalog.rs`、`tests/skills_cli.rs`、`tests/skills_install.rs`、`tests/skills_lua.py`。
  1. 单独安装与全量安装后，在源码树外解析全部引用，升级时保留用户修改保护。
  2. 新 Skill 配旧服务端验证 AE4 和只读回退，旧 Skill 配新服务端验证既有读、导航与调试契约。
  3. Claude Code、Codex 各用自然语言触发 F1–F3，记录选择的 Skill、工具序列、真实编辑器状态及拒绝误操作的证据。
- **验收** 干净安装即可完成任务，不依赖仓库路径、其他 Skill 或预先授权任意 Lua。

---

## Verification Contract

在 `nix develop .` 中执行。通过条件以行为断言为准，不能只核对工具名和文档文本。

| 范围 | 验证方式 | 通过条件 |
|---|---|---|
| U1–U7 | `./scripts/run-test.sh -- --show-output` | 完整 Rust 测试通过，包含真实 Neovim、CLI 与传输场景 |
| U3、U7 | `python3 tests/skills_lua.py` | 选区旧路径和 Lua 示例可运行 |
| U7 | `./scripts/check-skills-package.sh` | Cargo、Nix 产物均能离线列出及安装 Skills，脚本因缺少 Nix 跳过时单列为未验证 |
| 全部 | `pre-commit run --all-files` 和 `cargo clippy --all-targets --all-features -- -D warnings` | 格式、Markdown、静态检查无新增失败 |
| F1–F3 | 临时项目、隔离配置、两个 Neovim 实例、两种客户端 | 记录版本、脱敏工具轨迹、前后状态和 UI 截图，标明实际使用的回退路径 |

### Rollout and Recovery

先验证默认关闭状态，再分别启用同步、高亮和订阅。停用时移除手动 Hook 配置、清理指定标记、退订并断开连接。恢复旧二进制前先停用新增 CLI 调用，旧版 Skills 可继续使用原工具。

---

## Definition of Done

- 每个单元的行为验收和相应 Skill 测试通过，P0 可在 P1 全部关闭时独立使用。
- AE1–AE4 有可复查证据，跨实例误操作、未保存内容丢失、错误成功响应和会话串扰均为发布阻断项。
- 安装包、工具描述、用户文档和两种客户端的实际行为一致。缺少真实客户端验证时明确标注未验证，不能用模拟事件替代全部验收。
