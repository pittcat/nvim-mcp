---
title: "feat: 打通 Neovim 配置调试与插件端到端验证链路 - Plan"
type: feat
date: 2026-12-15
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# feat: 打通 Neovim 配置调试与插件端到端验证链路

## Goal Capsule

- **目标** 让 Agent 只靠 MCP 工具与 Skill，就能完成"复现用户配置里的问题 → 改配置或改插件 → 跑测试 → 用断言和可见结果证明修好了"这条闭环，且全程不碰用户正在用的实例。
- **交付** 一个 PR，扩展沙箱的环境保真、装载与重载、测试运行器、输入模拟与观察面；同步重写受影响的两个 Skill，新增一个配置修复验证 Skill；补齐文档与验收记录。
- **依据** 2026-12-15 的对抗性审查结论（见文末"缺口证据索引"）。工具行为以当前 `src/server/debug/` 的实现为准，不以 README 或旧 Skill 的描述为准。
- **停止条件** 若 U0 复检确认上一轮的 P0（安装器覆盖清单外文件）或 P0（两个 Lua Skill 的分发依据）仍未解决，本计划暂停实施，先处理发布阻塞项。若 U4 的 headless UI 可行性探针失败，屏幕快照降级为"不支持"并明确记录，不得用近似手段假装通过。

---

## Product Contract

### Summary

现有 27 个工具把"只读诊断正在运行的 Neovim"做得很好，但插件开发与端到端验证缺四块：沙箱加载不到真实插件、改代码必须重建沙箱、跑不了测试套件、看不到用户实际看到的结果。本计划补齐这四块，并把 Skill 的承诺收敛到工具真正具备的能力上。

### Problem Frame

- `user_config` 沙箱只复制配置目录，`XDG_DATA_HOME` 是空的私有目录（`src/server/debug/sandbox.rs:680-730`）。lazy.nvim 等管理器把插件装在宿主数据目录，因此沙箱里一个插件都没有；lazy 转而尝试 `git clone`，而等待监听与握手只有 10 秒窗口（`sandbox.rs:24`），启动阶段被克隆阻塞时会直接报"未在 10 秒内监听"，这是与用户问题无关的失败原因。
- 插件源码在创建时被复制进沙箱私有目录（`sandbox.rs:747`），改一行就得销毁重建、重新生成计划、重新按 digest 确认信任。`debug_reproduce_issue` 本身可对同一沙箱重复调用（`tools.rs:1439-1444` 执行后回到 ready），但改动不会生效。
- 没有任何测试框架对接：全仓无 plenary/busted、mini.test、vusted 的引用。`lua` 步骤只回报第一个返回值（`replay.rs:27`），单步上限 30 秒（`replay.rs:18`），响应体上限 64 KiB（`debug/mod.rs:40`），因此"跑一遍测试套件并读出失败用例名"无法完成。
- 没有输入模拟：全仓无 `nvim_feedkeys`、`nvim_input`、`nvim_ui_attach`。插件里"按 `<CR>` 后浮窗出现"这类验收路径走不通。
- `generate-safe-nvim-lua` 仅允许 10 个只读模板（`skills/generate-safe-nvim-lua/templates.json`），而插件开发必须 `require` 被测模块、调用其 API、清理 `package.loaded`。两个 Skill 同时启用时 Agent 会卡在互相矛盾的要求上。

### Requirements

#### 沙箱保真

- R1. `user_config` 与 `custom` 模式必须能加载宿主已安装的插件，使插件管理器在不联网的情况下完成加载。带入方式必须显式声明，并在计划（plan）与创建结果中标注来源目录。
- R2. 沙箱默认禁止网络访问，显式 `allow_network: true` 才放开；本轮是否允许网络必须出现在报告里，不能只写在请求参数里。
- R3. 启动阶段必须有独立上限（默认 60 秒、上限 180 秒），失败时报告失败阶段、子进程日志尾部、清理结果与残留 PID。
- R4. 沙箱存活期必须可观察且可续期：`list` 要给出剩余存活时间，成功的工具调用续期；不得在编辑过程中静默回收后仍报告 ready。
- R5. 单次创建必须在固定的时间预算内完成，且创建失败时不得留下子进程或私有目录。

#### 装载与重载

- R6. `custom` 模式的 `config_path` 变为可选：缺省时生成最小入口，允许"只装载插件、不装载用户配置"。
- R7. 插件源码必须支持两种装载方式：`copy`（默认，保持隔离语义）与 `link`（直接加入 `runtimepath` 指向原目录，改动即时可见）。`link` 必须在计划、创建结果和 Skill 里标注"隔离不成立"。
- R8. 必须提供受控重载：清空被测插件相关 `package.loaded`、重新执行 `plugin/` 与 `after/plugin/` 下的脚本、可选重新调用一次 `setup`，并报告实际重载的模块、跳过的模块与失败项。
- R9. 重载必须可用于步骤序列，使"改代码 → 重载 → 断言"成为一条可重复的验证路径。

#### 测试运行

- R10. 必须能运行测试套件，支持 plenary/busted、mini.test 与裸 Lua 脚本三种入口，返回结构化计数（pass/fail/error/skip）、失败用例名及每条失败的输出片段（截断但可辨认）。
- R11. 测试运行必须有独立预算（默认 120 秒、上限 600 秒），超时报告已完成的用例而不是整批丢弃。
- R12. 测试运行必须在独立子进程中进行，使用沙箱的 XDG 环境与 runtimepath；结果以退出码与进程输出为准，不得只依据进程内状态推断。
- R13. 大输出必须可分页读取：测试运行与步骤记录共用现有的 envelope 与分页约定（`page.cursor`、`page.returned`、`page.total`、`page.next_cursor`），64 KiB 上限下不得丢失失败用例名。

#### 输入与观察

- R14. 必须能模拟用户输入：按键序列（`nvim_input`）、`normal!` 命令、插入模式文本。步骤报告要回显实际送入的键序列，键名不合法时在步骤内失败而不是静默跳过。
- R15. 必须能断言插件产生的可见结果，至少覆盖：浮窗（`nvim_win_get_config` 的 relative/anchor/row/col/border）、补全或弹出菜单（`complete_info`）、extmark 与 virtual text、状态栏表达式求值、通知与消息。
- R16. 屏幕网格快照属于可选增强：仅在 U4 的可行性探针证明 headless 下 `nvim_ui_attach` 能稳定收到 `grid_line` 后实现；否则在工具描述、文档和 Skill 中明确记为不支持，不得用 API 状态近似冒充屏幕内容。

#### 兼容与一致性

- R17. 新增动作与步骤必须沿用现有信封、错误类型、分页与截断约定；新增请求字段必须是可选并有默认值，不得改变已有调用结果的含义。
- R18. 现有 27 个工具的行为、错误码与只读边界保持不变；`debug_trace`、`debug_snapshot`、`debug_profile`、`debug_bisect_plugins` 的既有测试全部保持通过。

#### Skill 与文档

- R19. `nvim-plugin-dev` 必须覆盖完整循环：装载 → 重载 → 跑测试 → 断言 → 对比 → 清理，并说明 `copy` 与 `link` 的取舍、测试运行器的前置依赖与缺失时的降级方式。
- R20. `generate-safe-nvim-lua` 与 `rewrite-unsafe-nvim-lua` 必须写明作用域：只约束发往工作实例的 Lua；沙箱内针对被测插件的 `require`、`setup`、`package.loaded` 操作属于允许范围，但须先通过 `confirm_trusted`。
- R21. 新增 `nvim-config-fix` 入口：从只读诊断走到沙箱复现、在副本上验证修复、输出可直接应用的配置 diff 建议，并明确不写入用户真实配置。
- R22. `docs/tools.md`、`docs/tools/*.md`、`README.md` 与内嵌帮助必须与实现同步；示例必须可直接复制执行。

### Key Decisions

- D1. 沙箱默认断网。插件管理器联网会引入不可控耗时与外部依赖，让"复现失败"混入"下载失败"。Governs R2. (session-settled: user-directed — 选择默认断网而非默认放行)
- D2. 链接模式默认关闭。它以破坏隔离语义为代价换取迭代速度，只在插件开发场景由用户显式选择。Governs R7. (session-settled: user-directed — 选择显式开启而非全局链接)
- D3. 测试在独立子进程运行。plenary 会重启 Neovim、mini.test 会污染全局状态，只有退出码与 stdout 才是可复核证据。Governs R12. (session-settled: user-directed — 选择子进程而非进程内执行)
- D4. 屏幕快照设为探针通过才实现的可选项。headless 下的 UI 附着行为未被验证，先承诺再实现会制造"看起来验过了"的假证据。Governs R16. (session-settled: user-directed — 选择先探针后承诺)
- D5. Skill 只描述已实现的能力。上一轮 Skill 描述了工具不具备的流程，导致 Agent 反复失败。Governs R19-R21. (session-settled: user-directed — 选择文档收敛到实现)

### Key Flows

- F1 **配置问题修复**：在用户实例上只读定位（`debug_get_environment` → `debug_get_messages` → 专项探针）→ 用 `user_config` + 宿主数据目录创建沙箱 → 复现症状 → 在沙箱副本上改配置 → 重新创建并断言 → 输出 diff 建议与清理结果。
- F2 **插件开发迭代**：`custom` 只装载插件（`link`）→ `debug_run_tests` 建立基线 → 改代码 → 重载 → 重跑测试 → 断言可见结果 → 对比前后 → 销毁。
- F3 **测试失败定位**：测试运行返回失败用例名与输出片段 → 用失败用例的具体步骤构造 `replay` 步骤 → 加 `keys`/断言逐步收敛 → 报告首因。
- F4 **回归守卫**：把修好后的步骤序列固化成固定断言集，重复执行确认稳定通过。

### Acceptance Examples

- AE1. 用户 lazy.nvim 配置下有 40 个插件，`user_config` 沙箱在断网条件下启动成功，报告列出带入的数据目录与插件数；若某插件未安装，报告指明缺少哪个而不是笼统的"启动失败"。
- AE2. 插件源码改动后，`link` 模式下一次重载即可读到新行为；`copy` 模式下同样操作读到的仍是旧行为，且报告明确说明原因。
- AE3. 测试套件含 37 个用例、2 个失败，运行结果返回 35/2/0/0 计数、两个失败用例名与各自断言输出；即使总输出超过 64 KiB 也不丢失败用例名。
- AE4. 输入 `<CR>` 后浮窗出现，断言 `nvim_win_get_config` 的 `relative == "editor"` 且缓冲区首行等于期望文本；浮窗文本与期望不符时报告实际值。
- AE5. 沙箱空闲 15 分钟后 `list` 显示已过期并说明已回收；持续调用的沙箱不会在两次调用之间消失。

### Scope Boundaries

- 不做 LSP 操作类工具（跳转定义、引用、格式化、code action）。当前只读的 `debug_inspect_lsp` 足以诊断"未附着/根目录错误"，行为验证可通过 `command` 步骤完成；若真实验收发现缺口再单列。
- 不写入用户的真实配置或插件目录。`nvim-config-fix` 只输出 diff 建议。
- 不做 Windows 实机验证。代码保留既有 `cfg(windows)` 分支（`sandbox.rs:581-590` 的 IPC 路径），但不新增平台承诺，也不把 Linux 上的结论外推到 Windows。
- 不做图像级截图或渲染比对，屏幕能力上限为文本网格。
- 不引入后台常驻服务、远程沙箱或跨机调度。

---

## Planning Contract

### Key Technical Decisions

- KTD1. 沙箱参数向 `SandboxSpec` 与 `SandboxRequest` 同时扩展，新增字段一律 `Option` 加 `#[serde(default)]`。`SandboxRequest` 在 `src/server/debug/tools.rs` 与集成测试中有结构体字面量构造点（当前各 2 处），新增字段需同步这些调用点，并保持 `Default` 可推导。
- KTD2. 宿主数据目录的带入分两级：`seed_data_from: PathBuf`（复制进私有 XDG，改动不回写）与 `data_dirs: Vec<PathBuf>`（以只读方式加入 `XDG_DATA_HOME` 搜索路径）。复制沿用现有 `copy_to_private`（`sandbox.rs:606`），链接沿用 `runtimepath` 注入的既有模式（`sandbox.rs:824-833`），不新增文件系统原语。
- KTD3. 网络边界用子进程环境实现，不依赖运行时钩子：沙箱默认不注入任何代理变量，并对 `git`/`curl`/`wget` 设置不可执行的 `GIT_*`/`http_proxy` 指向无效地址；`allow_network: true` 时透传宿主环境。这是"尽力而为"的边界，报告里必须如实说明，不能宣称安全隔离。
- KTD4. 测试运行器作为新模块 `src/server/debug/tests.rs`，用 `tokio::process::Command` 启动 `nvim --headless -u <沙箱入口>`，复用沙箱的 `envs` 与 `runtimepath`。输出解析按 runner 分派：busted 风格匹配 `Success:`/`Failed :`/`Errors :` 汇总行与 `Fail |||` 条目；mini.test 读取其汇总行；裸 Lua 以退出码加首行 JSON 为契约。解析失败时保留原始尾部输出并标注 `parsed: false`。
- KTD5. 重载以 Lua 实现（`src/server/lua/debug/reload.lua`），输入为插件目录列表与可选模块前缀：遍历 `package.loaded` 删除命中的模块，重新 `dofile` 各 `plugin/**/*.lua` 与 `after/plugin/**/*.lua`，捕获 `pcall` 错误并逐项报告。刻意不重放 `setup` 调用，除非请求显式给出调用参数——重放 `setup` 会让副作用叠加，产生"重载后正常、重启后异常"的假象。
- KTD6. 输入模拟用 `nvim_input` 而不是 `nvim_feedkeys`：前者按真实键码排队、可被 `vim.wait` 之后的状态观察到，与用户输入路径一致；后者受 `mode` 参数语义影响，难以在断言中区分"已排队"与"已处理"。步骤实现后统一插入一次 `vim.wait(0)` 的刷新点。
- KTD7. 新增步骤类型（`reload`、`keys`、`tests`）加入 `Step` 枚举（`replay.rs:24`）。枚举带 `#[serde(tag = "type")]`，新增变体对旧客户端向后兼容；`step_kind`（`replay.rs:188`）与 `probe_source`（`replay.rs:279`）必须同步扩展，否则会静默落到默认分支。
- KTD8. 输出预算沿用 `debug/mod.rs` 的 `fit_envelope` 与 `paginate`，测试运行结果额外保存完整报告到私有目录，并在响应里给出路径与分页游标。这样 64 KiB 上限只影响单次响应，不影响可复核性。

### High-Level Technical Design

| 输入或状态 | 处理 | 可观察结果 |
| --- | --- | --- |
| `user_config` + `seed_data_from` | 复制数据目录进私有 XDG 后启动 | 计划列出带入来源、插件数、是否允许网络 |
| `custom` 无 `config_path` | 生成最小入口 | 只装载声明插件的实例 |
| `plugin_source: link` | 插件目录直接加入 rtp，不复制 | 计划标注"隔离不成立"，改动即时可见 |
| `reload` 步骤 | 清模块缓存并重放 plugin 脚本 | 逐项模块结果与失败原因 |
| `tests` 步骤 | 子进程跑 runner，解析输出 | 计数、失败用例名、报告路径、是否分页 |
| `keys` 步骤 | `nvim_input` 后刷新 | 回显键序列，后续断言读到新状态 |
| 超时或崩溃 | 保留已完成步骤与日志尾部 | `timeout`/`error` 状态、清理结果 |
| 沙箱空闲超期 | 回收并清理 | `list` 中 `expired` 与剩余时间 |

### Output Structure

```text
src/server/debug/
  tests.rs              # 新增：测试运行器启动、输出解析、报告落盘
  sandbox.rs            # 扩展：数据目录带入、网络边界、link 装载、启动超时
  replay.rs             # 扩展：Step::Reload/Keys/Tests、step_kind、probe_source
  tools.rs              # 扩展：debug_run_tests、debug_sandbox reload、新请求字段
  session.rs            # 扩展：存活期展示与续期
  mod.rs                # 扩展：fit_envelope/paginate 复用给 step 输出
  experiment_tests.rs   # 扩展：新模式的集成覆盖
src/server/lua/debug/
  reload.lua            # 新增：模块缓存清理与 plugin 脚本重放
  observe.lua           # 新增：浮窗、complete_info、extmark、状态栏读数
skills/
  nvim-plugin-dev/SKILL.md          # 重写为完整开发循环
  nvim-config-fix/SKILL.md          # 新增
  generate-safe-nvim-lua/SKILL.md   # 补作用域说明
  rewrite-unsafe-nvim-lua/SKILL.md  # 补作用域说明
docs/
  tools.md, tools/*.md, usage.md
```

### System-Wide Impact and Risks

- `src/server/debug/sandbox.rs` 的 `Drop` 实现负责杀子进程与删私有目录（`sandbox.rs:570-579`）。扩展启动路径时任何提前返回都不得绕过该实现，否则会留下孤儿进程——这是"沙箱失败"类问题最常见的残留形态。
- `link` 模式让沙箱可以读到工作树里未提交的改动，因此"沙箱里通过"不再等价于"已提交版本通过"。Skill 与报告必须要求记录插件修订（commit 或 diff 摘要）。
- 数据目录带入可能把用户的 `lazy-lock.json`、插件缓存一并复制，复制体积可能达到数百 MB。必须限定复制范围并提供"仅链接不复制"的路径，且复制耗时计入 R5 的创建预算。
- 新增 `nvim-config-fix` 会改变"八个 Skill"的分发契约（`src/skills/catalog.rs`、`tests/skills_catalog.rs`、`tests/skills_cli.rs`、`docs/skills/setup.md` 均按八个入口断言）。这是有意的契约变更，需同步更新计数断言与文档。
- 测试运行器依赖沙箱内的插件已加载；若 runner 本身未安装，必须返回明确的 `runner_missing` 而不是"0 个用例通过"。

---

## Implementation Units

### U0. 复检发布阻塞项与工具面现状

**Requirements** R18、R22。**Dependencies** 无。

**Files** `docs/reports/2026-12-15-nvim-skills-cli-setup-review.md`、`src/skills/install.rs`、`scripts/check-skills-package.sh`。

**Approach** 对上一轮审查的 P0 结论逐条复检：F01（暂存写入可能覆盖清单外文件）是否已改为独占创建加禁止覆盖提交；F02（两个 Lua Skill 的分发依据）是否已有可核验记录。同时核对当前工作树未提交改动是否已覆盖审查范围，避免在错误基线上扩展。复检结论写入本计划的实施记录，不复用旧报告的结论。

**Test scenarios**

1. 预置目标目录中存在同名普通文件与指向目录外的符号链接，执行安装，断言哨兵文件内容不变、错误码非零、无残留暂存文件。
2. 预检为新增的文件在提交前被外部创建，断言不覆盖且报告冲突。
3. 单独运行 `scripts/check-skills-package.sh`，确认其断言与实际发布清单一致。

**Verification** 若任一 P0 未解决，停止实施并在报告中标注阻塞；不得以"与本计划无关"为由跳过。

### U1. 沙箱环境保真与网络边界

**Requirements** R1–R5。**Dependencies** U0。

**Files** `src/server/debug/sandbox.rs`、`src/server/debug/tools.rs`、`src/server/debug/session.rs`、`src/server/debug/experiment_tests.rs`。

**Approach** 按 KTD1–KTD3 扩展 `SandboxSpec`：`seed_data_from`、`data_dirs`、`allow_network`、`startup_timeout_ms`、`ttl_ms`。`user_config` 与 `custom` 在准备阶段把数据目录按声明带入私有 XDG 或以只读方式挂入。启动超时替换固定的 `HANDSHAKE_TIMEOUT`（`sandbox.rs:24`），并把超时后的日志尾部、阶段、清理结果写入错误详情。`list` 增加 `remaining_ms`，所有沙箱动作续期。

**Test scenarios**

1. Covers AE1. 用预置了假插件目录（含 `lazy/` 与 `lazy-lock.json`）的 fixture 创建 `user_config` 沙箱，断言插件数、来源路径与断网标记出现在计划与结果里。
2. 不提供数据目录时，断言报告明确指出插件可能缺失，而不是笼统的启动失败。
3. `allow_network: false` 下运行一个会触发 `git clone` 的最小配置，断言在启动预算内失败并给出网络被禁的证据行。
4. 构造启动卡死的入口（`vim.wait` 阻塞），断言在超时上限内返回 `timeout`，子进程被杀，私有目录被删。
5. 创建后连续两次有效调用，断言 `list` 的 `remaining_ms` 增长；模拟超期后断言状态为 `expired` 且资源已回收。
6. 断言 `Sandbox::drop` 路径覆盖所有新增的提前返回分支（用不可复制的目录触发准备阶段失败）。

**Verification** 用真实 lazy 配置做一次人工创建，记录插件数、启动耗时与失败插件清单；这是"沙箱能加载我的配置"的唯一有效证据，单元测试不能替代。

### U2. 插件装载与受控重载

**Requirements** R6–R9。**Dependencies** U1。

**Files** `src/server/debug/sandbox.rs`、`src/server/lua/debug/reload.lua`（新增）、`src/server/debug/replay.rs`、`src/server/debug/tools.rs`、`src/server/debug/experiment_tests.rs`。

**Approach** `custom` 的 `config_path` 改为可选，缺省生成最小入口。`PluginSpec` 增加 `source: copy | link`，默认 `copy`；`link` 直接把原目录加入 `runtimepath` 并跳过复制。新增 `Step::Reload { plugin_dirs, module_prefixes, setup }` 与 `debug_sandbox` 的 `reload` 动作，共用 `reload.lua`。重载结果包含 `reloaded`、`skipped`、`errors` 三段。

**Test scenarios**

1. Covers AE2. `link` 模式下改动插件文件，执行 `reload` 后断言读到新值；`copy` 模式下同样操作断言读到旧值，且报告解释差异来源。
2. `custom` 不传 `config_path` 时创建成功，断言只装载声明插件、`init.lua` 为生成版本。
3. 插件含语法错误的 `plugin/*.lua`，重载返回 `errors` 条目并保留其余模块结果，不整体失败。
4. 重载后 `package.loaded` 中不再残留被清理模块；未被 `module_prefixes` 命中的模块保持不变。
5. `Step::Reload` 出现在 `step_kind` 中，未知步骤类型仍走原有错误路径。

**Verification** 用测试夹具插件走一遍"改文件 → reload → 断言"并比对工作实例未受影响；同时确认 `link` 模式在计划里带"隔离不成立"标注。

### U3. 测试运行器与输出预算

**Requirements** R10–R13。**Dependencies** U1。

**Files** `src/server/debug/tests.rs`（新增）、`src/server/debug/replay.rs`、`src/server/debug/tools.rs`、`src/server/debug/mod.rs`、`src/server/debug/experiment_tests.rs`。

**Approach** 按 KTD4、KTD7、KTD8 实现 `debug_run_tests` 与 `Step::Tests`。runner 分派与解析分离，解析器对未知格式保留原始输出并标 `parsed: false`。完整报告写入沙箱私有目录，响应返回摘要、报告路径与分页游标。默认预算 120 秒，上限 600 秒，超时保留已完成用例。

**Test scenarios**

1. Covers AE3. 夹具插件含 1 个通过、1 个失败用例，断言计数为 1/1/0/0，失败用例名与断言输出片段可见。
2. 输出超过 64 KiB 时断言失败用例名仍在首页，完整报告可经分页游标取回。
3. runner 未安装时返回 `runner_missing`，不得报告为"0 通过"。
4. 用例中 `vim.wait` 超时，断言返回 `timeout` 且已完成用例仍被计入。
5. 子进程非零退出但输出可解析时，以解析结果为准并标注退出码；两者冲突时保守取失败。
6. 断言测试子进程使用沙箱的 XDG 与 rtp，不会读写宿主配置。

**Verification** 在真实夹具插件上比较"沙箱跑一次"与"本地手工跑一次"的用例计数一致；不一致时以子进程输出为准并记录差异原因。

### U4. 输入模拟与可观察性

**Requirements** R14–R16。**Dependencies** U2。

**Files** `src/server/lua/debug/observe.lua`（新增）、`src/server/debug/replay.rs`、`src/server/debug/tools.rs`、`src/server/debug/experiment_tests.rs`。

**Approach** 先做可行性探针：在 headless 沙箱上调用 `nvim_ui_attach` 并检查是否收到 `grid_line` 事件，结果写入实施记录。Tier 1 不依赖探针结果，立即实现：`Step::Keys { keys, mode }`（`nvim_input` + `vim.wait(0)` 刷新点）与四个观察探针 `window`、`complete`、`extmarks`、`statusline`。Tier 2 仅在探针通过后实现 `screen` 快照步骤。

**Test scenarios**

1. Covers AE4. 插件触发浮窗后，断言 `relative`、`anchor`、缓冲区首行；不符时报告实际值。
2. 插入模式输入文本后断言缓冲区内容与光标列；`normal!` 与 `keys` 两种路径结果一致。
3. 非法键名（如 `"<Nope>"`）在步骤内失败，错误信息包含原始键序列且不进入后续步骤。
4. 补全菜单打开时断言 `complete_info` 的 `items` 数量与首个候选；关闭后断言 `mode` 不含 `ic`。
5. virtual text 的 extmark 断言包含 `virt_text` 与优先级；被覆盖时不误报为存在。
6. 记录 UI 探针结论：通过则覆盖 `screen` 步骤，失败则断言工具描述与文档含"不支持"表述。

**Verification** 用真实插件（浮窗 + 补全）跑通一条端到端场景，并把该场景留作 U7 的回归用例。

### U5. 重写与新增 Skill

**Requirements** R19–R21。**Dependencies** U2、U3、U4。

**Files** `skills/nvim-plugin-dev/SKILL.md`、`skills/nvim-config-fix/SKILL.md`（新增）、`skills/generate-safe-nvim-lua/SKILL.md`、`skills/rewrite-unsafe-nvim-lua/SKILL.md`、`src/skills/catalog.rs`、`tests/skills_catalog.rs`、`tests/skills_cli.rs`、`docs/skills/setup.md`。

**Approach** `nvim-plugin-dev` 改写为 F2 的循环，按顺序给出工具调用、参数、失败分支；明确 `copy` 与 `link` 的取舍与修订记录要求；给出 runner 缺失时的降级路径（用 `command` 步骤跑最小断言并声明覆盖不足）。两个 safe-lua Skill 增加"作用域"一节，说明沙箱内被测插件代码不受 10 个模板限制，但必须先通过 `confirm_trusted` 且不得把沙箱权限等同于权限隔离。新增 `nvim-config-fix` 覆盖 F1，强制"不写用户真实配置"。目录数由八变九，同步 `catalog.rs` 与计数断言。

**Test scenarios**

1. `catalog` 测试通过，九个入口唯一，`shared/` 不作为入口，每个入口都带 `references/connection-safety.md`。
2. 安装器在空目录全量安装后目录数为九，单装 `nvim-config-fix` 只产生一个目录且相对引用可解析。
3. 逐条核对 Skill 中出现的工具名与参数，断言均存在于当前 schema；不存在的名字视为测试失败。
4. 断言 `nvim-config-fix` 含"不写入用户真实配置"与"输出 diff 建议"两段。
5. 断言两个 safe-lua Skill 都含作用域一节，且不再无条件禁止 `require`。

**Verification** 用一个与 Skill 描述不完全匹配的场景（插件无浮窗、只有 extmark）验证 Skill 不会诱导 Agent 编造浮窗断言。

### U6. 文档与 schema 同步

**Requirements** R22、R17。**Dependencies** U3、U4、U5。

**Files** `docs/tools.md`、`docs/tools/*.md`、`docs/usage.md`、`README.md`、`src/server/debug/tools.rs`（工具描述）。

**Approach** 为 `debug_run_tests` 与新增步骤补文档，风格对齐现有 `docs/tools/*.md`。工具描述必须写清默认值、上限、失败语义与"不支持"的项（例如屏幕快照按 U4 结论书写）。README 的能力清单不得出现未实现的能力。

**Test scenarios**

1. 文档中出现的每个工具名与参数都能在 schema 中找到。
2. 文档中的上限数字（60/180、120/600、64 KiB、200 页大小）与代码常量一致。
3. 若 UI 探针失败，断言 README 与 `docs/tools.md` 均不声称支持屏幕断言。

**Verification** 用脚本抽取文档中的参数名与工具名，与 `docs/tools.md` 及 schema 交叉核对；纯人工检查不作为通过依据。

### U7. 端到端验收与回归

**Requirements** R1–R22。**Dependencies** U1–U6。

**Files** `docs/reports/2026-12-15-nvim-agent-e2e-verification.md`（新增）、`src/server/debug/integration_tests.rs`、`src/server/debug/experiment_tests.rs`。

**Approach** 在本机真实配置上跑 F1；用夹具插件跑 F2 与 F4；用含失败用例的夹具跑 F3。记录配置来源、插件数、工具轨迹、实测耗时、失败项与未验项。所有未执行的检查标为"未验"，不得留空或默认通过。

**Test scenarios**

1. F1 全流程在真实 lazy 配置上完成，沙箱断网启动成功，修复前后断言结果相反且证据可复核。
2. F2 在 `link` 与 `copy` 两种模式下各跑一遍，迭代耗时与重载结果被记录。
3. F3 用故意失败的测试用例走完"跑测试 → 定位 → 修 → 再跑"。
4. F4 固化场景连续执行三次结果一致，无常驻进程与残留目录。
5. 全量回归：现有 27 个工具的测试全部通过，错误码与分页行为未变。
6. 结尾执行 `debug_sandbox action: list` 断言为空。

**Verification** 逐项对照本计划的 R1–R22 给出"证据位置 + 结论"，未覆盖项显式列出。

---

## Verification Contract

| 检查 | 方法 | 通过标准 |
| --- | --- | --- |
| 格式与静态检查 | `nix develop .` 内执行 `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings` | 无警告，clippy 视为失败 |
| 单元与集成测试 | `./scripts/run-test.sh -- --show-output` | 新增用例与既有 27 个工具的测试全部通过 |
| 无 Neovim 环境降级 | `./scripts/run-test.sh -- --skip=integration_tests --show-output` | 纯逻辑用例仍通过，集成用例 skipped 而非 failed |
| Skill 附件 | `python3 tests/skills_lua.py` | 两套规则与模板在安装后可用 |
| 分发一致性 | `cargo package --list`、`scripts/check-skills-package.sh`、Nix 构建 | 九个入口、附件与内嵌帮助全部存在 |
| 沙箱保真 | 真实 lazy 配置创建沙箱，见 U1 验证 | 插件数、断网标记、启动耗时、失败插件清单可复核 |
| 迭代闭环 | U2 的 `link`/`copy` 对照 | 改文件后重载结果与预期一致，修订被记录 |
| 测试运行 | U3 夹具，1 通过 1 失败 | 计数、失败用例名、退出码三者一致 |
| 输入与观察 | U4 浮窗 + 补全场景 | 断言基于实测状态，UI 探针结论被记录 |
| 文档同步 | 抽取工具名与常量交叉核对 | 无文档承诺未实现能力，无数字漂移 |
| 端到端 | `docs/reports/2026-12-15-nvim-agent-e2e-verification.md` | F1–F4 均有轨迹、结论与未验项 |

## Definition of Done

- U0 结论明确：P0 已解决或本计划被阻塞并如实停止。
- R1–R13 有实现与测试；沙箱能加载真实 lazy 配置，测试能给出结构化失败信息。
- R14–R16 中 Tier 1 完成并有用例；Tier 2 有明确的通过或"不支持"结论，二者都有文档记录。
- R17–R18 由全量回归证明，既有工具行为未变。
- R19–R21 的 Skill 与实现一致，九入口分发契约同步更新并通过安装测试。
- R22 文档无漂移，README 不承诺未实现能力。
- 端到端报告列出实测证据与未验项，不以文本快照代替真实运行。

---

## 缺口证据索引

审查结论与代码位置的对应关系，供实施与复核时逐条核对。

| 缺口 | 位置 | 对应需求 |
| --- | --- | --- |
| `user_config` 沙箱 XDG 数据目录为空，插件管理器无插件可用 | `src/server/debug/sandbox.rs:680-730` | R1 |
| 启动参数与环境变量中没有任何网络限制项，lazy 会尝试 `git clone` | `sandbox.rs:693-701`、`sandbox.rs:24` | R2、R3 |
| `seed_xdg` 存在于 `LaunchOptions` 但未从请求暴露 | `sandbox.rs:177`、`tools.rs:263-288` | R1 |
| `custom` 强制要求入口文件与至少一个插件目录，无法"只装载插件" | `sandbox.rs:337-340`、`sandbox.rs:351-353` | R6 |
| 插件源码在创建时复制，改动需重建 | `sandbox.rs:741-756` | R7、R8 |
| 沙箱不暴露为连接，只能通过步骤批量执行 | `tools.rs:1209-1229` | R9 |
| 单步上限 30 秒 | `src/server/debug/replay.rs:18` | R11 |
| `lua` 步骤只回报首个返回值，`probe_data` 只取 `data` 字段 | `replay.rs:27`、`replay.rs:472-477`、`replay.rs:598-608` | R10、R13 |
| 响应上限 64 KiB | `src/server/debug/mod.rs:40` | R13 |
| 无测试框架对接 | 全仓无 plenary/busted/mini.test 引用 | R10 |
| 无输入模拟与屏幕观察 | 全仓无 `nvim_input`/`nvim_feedkeys`/`nvim_ui_attach` | R14–R16 |
| safe-lua 模板限制与插件开发冲突 | `skills/generate-safe-nvim-lua/templates.json` | R20 |
| `nvim-plugin-dev` 未覆盖开发循环与测试 | `skills/nvim-plugin-dev/SKILL.md:15-52` | R19 |
| 缺少配置修复验证入口 | `skills/` 现有八入口 | R21 |
| 沙箱空闲 15 分钟静默回收 | `src/server/debug/session.rs:25` | R4 |
| 上一轮 P0：暂存写入可能覆盖清单外文件 | `docs/reports/2026-12-15-nvim-skills-cli-setup-review.md` F01 | U0 |
| 上一轮 P0：两个 Lua Skill 分发依据未核实 | 同上 F02 | U0 |
