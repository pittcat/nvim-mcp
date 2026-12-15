---
title: "feat: 随 nvim-mcp 分发八个 Skill 并提供 CLI 安装和配置指导 - Plan"
type: feat
date: 2026-12-15
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# feat: 随 nvim-mcp 分发八个 Skill 并提供 CLI 安装和配置指导

## Goal Capsule

- **目标** 只拿到二进制的用户能从帮助出发，把 Skill 装到指定目录，配置客户端，并确认 Agent 读到了正确实例里尚未保存的内容。
- **交付** 一个 PR 同时发布 P0、P1 和两个 Lua Skill，包含离线安装、配置帮助、场景验证和文档。
- **依据** 用户确认的范围决定交付内容。工具行为以当前 Rust 路由和请求类型为准，客户端语法以对应官方文档为准。
- **停止条件** 如发现本地脚本分发权不明，先解决来源或用项目自有实现满足同一契约。不得静默少发 Skill、覆盖本地修改或借安装流程改写客户端配置。

---

## Product Contract

### Summary

提供八个可单独安装的 Skill。顶层帮助给出最短上手路径，安装帮助解释文件操作，配置帮助带用户从 Neovim 插件设置走到第一次只读查询。

### Problem Frame

当前二进制能启动 MCP 服务，但用户仍需从仓库文档拼出接入步骤。两个已有 Lua Skill 存在于开发机，单复制入口文件会丢失检查脚本和模板。客户端注册成功也无法证明当前项目已有可用的 Neovim 连接。

### Requirements

#### 工作流

- R1. 每个 Skill 可独立触发和安装。下表列出首期全部入口及其完成条件。
- R2. 同一任务按最具体意图选择主入口。共用连接和安全规则，缺少同伴 Skill 时仍能执行本入口的核心流程。资源或工具缺失时说明影响，禁止编造结果。
- R3. 任务默认只读。切换窗口、修改内容、执行配置或临时追踪前说明影响并尊重任务授权。区分直接观察、推断和未知，保留影响结论的警告，避免泄露无关 buffer、日志或路径。

| 类别 | 入口 | 用户意图 | 应返回的结果 |
| --- | --- | --- | --- |
| P0 | `nvim-mcp` | 连接项目或恢复失效连接 | 实例依据、连接标识及可用工具 |
| P0 | `nvim-context` | 解释当前光标、选区或未保存内容 | 来源 buffer、范围和针对内容的解释 |
| P0 | `nvim-debug` | 排查键位、选项、事件、插件或高亮 | 生效值、来源、证据缺口和复查方法 |
| P1 | `nvim-plugin-dev` | 加载开发中的插件并验证修复 | 可复现场景、断言、前后差异和清理结果 |
| P1 | `nvim-lsp-debug` | 排查未附着、跳转或格式化问题 | 当前 buffer 的客户端、根目录、能力和候选原因 |
| P1 | `nvim-performance` | 分析启动耗时或稳定插件冲突 | 可比样本、覆盖限制或有证据的冲突集合 |
| 保留 | `generate-safe-nvim-lua` | 从意图生成受限 Lua | 原有结构化生成结果及预检结论 |
| 保留 | `rewrite-unsafe-nvim-lua` | 修复已有的不安全 Lua | 原有结构化改写、探测或拒绝结果 |

#### 分发和接入

- R4. 发布二进制内含完整运行资源。列举、安装、预览和查看帮助不依赖源码、网络、Python 或 Neovim。脚本运行依赖单独说明。
- R5. `skills list` 输出八个名字和用途。`skills install [NAME...] --dir DIR` 将每个入口放在 `DIR/名称/SKILL.md`，省略名称表示全部。允许相对或绝对目录，明确要求指定目录。
- R6. `--dry-run` 显示目标、变化和冲突且零写入。相同内容跳过，内容不同默认阻止本批写入，显式 `--force` 只替换所选包内同名普通文件。保留额外文件，逐项报告结果和失败路径。
- R7. `--help` 直接展示安装与 MCP 注册示例并指向 `skills install --help` 和 `setup --help`。配置指导覆盖 Neovim、Codex、Claude Code、连接验证和排错，离线可读。程序不执行注册命令。
- R8. 无子命令时维持现有 stdio、HTTP、日志、版本和连接参数行为。管理命令执行后退出，错误返回非零，不能启动服务或污染 MCP 标准输出。

### Key Decisions

- 首期保留独立 LSP 和性能入口，方便直接按症状触发。Governs R1, R2. (session-settled: user-directed — chosen over nesting both under general debugging: ship all eight together)
- 只展示可复制的客户端配置方法。Governs R7. (session-settled: user-directed — chosen over automatic configuration edits: users retain control of client settings)

### Key Flows

- F1. 新用户查看帮助，按客户端选择目录，预览并安装，启用 Neovim 插件，在同一项目注册并启动 MCP，读取当前 buffer 验证。
- F2. 已有用户只更新选定入口，预览后处理冲突，重新安装并核对结果，其他 Skill 保持原样。
- F3. Agent 识别任务和实例，通过专用探针获取证据，必要时进入受信实验，最后报告结论、限制和剩余资源。

### Acceptance Examples

- AE1. 目标已有用户修改的 Lua 检查脚本，全量安装应指出冲突，其他七个目录保持原状。
- AE2. 客户端注册成功但连接为空时，帮助能引导用户找到项目、插件或实例发现问题，避免把空列表解释为成功。
- AE3. 同一项目有两个实例，只有一个含未保存标记。无法唯一定位时先确认，选定后只返回该实例的标记。

### Scope Boundaries

- 不引入 P2 入口、远程下载器、后台更新或新的 MCP 写文件工具。当前需求由本地 CLI 和已有工具覆盖，若真实验收发现缺口再单列。
- 不自动卸载或清理历史文件。目标目录可能混有用户文件，待有明确文件归属规则和卸载需求时再考虑。
- 不承诺跨目录事务或防御并发恶意替换。安装面向用户控制的本地目录，若扩展到共享写入环境需重新评估。

---

## Planning Contract

### Key Technical Decisions

- KTD1. 沿用 `src/main.rs` 的 clap derive，增加可选子命令，在日志初始化和 `run_server` 前分流。管理命令拒绝混用显式服务参数，避免用户以为两种动作都已执行。
- KTD2. 按 `src/server/tools.rs` 内嵌文档的模式，用显式清单和编译期嵌入保存名称、摘要、相对路径和字节。八个目录规模固定，清单可审查，测试核对文件遗漏。运行时扫描源码无法满足 R4，递归打包整个工作区又会夹带临时文件。
- KTD3. 六个新入口共享一份连接与安全说明源文件，构建清单将它映射到各自的 `references/`。各入口用自身相对路径引用，允许单独安装。两个 Lua 入口保持各自的 JSON 输出协议，不能把生成成功当成执行授权。
- KTD4. 先按清单生成整批操作，再由预览与写入共用。名称只做精确查找，拒绝未知名称、空目录参数、路径型名称和异常清单路径。以用户指定目录为边界，检查既有路径的链接和文件类型，逐个文件在同目录暂存后提交，默认禁止覆盖。失败清理临时文件并列出已完成项，便于重试。
- KTD5. 客户端帮助以 stdio 为主，安装目录和注册命令分别核对 [Codex Skills](https://developers.openai.com/codex/skills/)、[Codex MCP](https://developers.openai.com/codex/mcp/)、[Claude Code Skills](https://code.claude.com/docs/en/skills) 和 [Claude Code MCP](https://code.claude.com/docs/en/mcp)。帮助文本随二进制嵌入，文档复用同一组例子，避免示例漂移。

### High-Level Technical Design

| 输入或状态 | 处理 | 可观察结果 |
| --- | --- | --- |
| 无子命令 | 保持原有服务路径 | MCP 协议或 HTTP 服务 |
| 帮助、setup、list | 只读内嵌资源 | 输出说明后退出 |
| 名称错误、类型冲突或目标子路径含链接 | 整批拒绝，即使指定 force | 非零，指出阻塞路径或名称 |
| 内容不同且未授权覆盖 | 预览和安装均展示整批计划，停止提交 | 非零，原文件不变 |
| 合法预览 | 输出计划 | 零写入，成功退出 |
| 合法安装 | 只提交新增或获准替换的文件 | 报告新增、覆盖、跳过和失败 |

### Output Structure

```text
skills/
  shared/connection-safety.md
  nvim-mcp/SKILL.md
  nvim-context/SKILL.md
  nvim-debug/SKILL.md
  nvim-plugin-dev/SKILL.md
  nvim-lsp-debug/SKILL.md
  nvim-performance/SKILL.md
  generate-safe-nvim-lua/{SKILL.md,templates.json,lint_rules.py}
  rewrite-unsafe-nvim-lua/{SKILL.md,lint_rules.py}
src/skills/{mod.rs,catalog.rs,install.rs}
tests/{skills_catalog.rs,skills_cli.rs,skills_install.rs}
docs/skills/{scenarios.md,setup.md}
```

### System-Wide Impact and Risks

- `Cargo.toml` 使用发布白名单，必须包含 Skill、共用资源和内嵌帮助。核对 `flake.nix` 的源码输入和发布二进制，避免仅本地构建成功。
- `src/server/core.rs` 允许自动连接零个或多个实例。资源接口不可用时降级到 `get_targets`、`connect` 和环境核对，不能默认取第一项。
- 当前诊断代码有未提交修改。实施时重新核对 `src/server/debug/tools.rs`、`docs/tools.md` 和实际暴露的 schema，保留已有修改。旧服务缺失探针时说明限制。
- 实验实例仍以用户权限运行。仅在确认配置可信后使用要求 `confirm_trusted` 的模式，不能把进程隔离描述为权限隔离。

---

## Implementation Units

### U1. 收录两个 Lua Skill 并保留原有契约

**Requirements** R1–R4。**Dependencies** 无。

**Files** `skills/generate-safe-nvim-lua/`、`skills/rewrite-unsafe-nvim-lua/`、`docs/skills/scenarios.md`、`tests/skills_lua.py`。

**Approach** 从已安装的同名目录核对来源、分发条件、模板和两份检查脚本。保留必要的相对引用及说明，排除机器路径和缓存。分别记录原有 JSON 字段和状态，注明 Python 依赖及无法完成预检时的处理。

**Test scenarios**

1. 以读取当前 buffer 名称为输入，检查生成结果符合模板和原始 JSON 契约。
2. 输入旧 API 和任意命令执行片段，分别验证受限改写和拒绝。
3. 缺少能力信息时只返回探测建议，缺少检查依赖时不得声称检查通过。

**Verification** Python 用例核验规则和模板，场景文档另验 Agent 输出。保留原安装目录不变。

### U2. 建立连接入口和上下文读取

**Requirements** R1–R3。**Dependencies** U1。

**Files** `skills/shared/connection-safety.md`、`skills/nvim-mcp/SKILL.md`、`skills/nvim-context/SKILL.md`、`docs/skills/scenarios.md`。

**Approach** 依据 `docs/resources.md` 复用连接，用 `debug_get_environment` 核对工作目录、配置和 buffer，按连接发现动态工具。读取时按 `cursor_position`、`list_buffers` 和 `read` 定位，优先使用 buffer ID 与零基、右开区间。选区仅在有安全方法时读取，否则明确范围限制。

**Test scenarios**

1. Covers AE3. 在两个实例中编辑同名文件，确认选择依据和未保存内容。
2. 连接失效后重新发现并复核目标，禁止自动重放超时的 `exec_lua`。
3. 对含中文的首行、末行和大文件做局部读取，核对范围且光标不动。
4. 单装上下文入口且资源接口不可用时，仍可通过工具完成只读查询。

**Verification** 对照真实工具轨迹和编辑器前后状态，文本检查不能证明未保存内容读取正确。

### U3. 区分通用故障和 LSP 专项诊断

**Requirements** R1–R3。**Dependencies** U2。

**Files** `skills/nvim-debug/SKILL.md`、`skills/nvim-debug/references/symptoms.md`、`skills/nvim-lsp-debug/SKILL.md`、`docs/skills/scenarios.md`。

**Approach** 依 `docs/tools.md` 建立症状到探针的映射，覆盖键位、选项、命令、autocmd、runtime、插件、Tree-sitter 和高亮。按需翻页并保留证据来源。静态信息不足时按需启用限时 `debug_trace`，记录追踪标识并在结束时停止。LSP 入口先查 `debug_inspect_lsp`，默认不取日志，不启动服务或格式化文件。

**Test scenarios**

1. 给出局部映射覆盖全局映射的场景，返回当前生效项及来源。
2. 请求排查跳转失败，区分未附着、命令缺失和能力不足，禁止盲目重启。
3. 当插件状态未知或记录截断时，继续查相关页或报告证据不足。
4. 临时追踪结束或中断后核对清理结果，不留下本次创建的观察任务。

**Verification** 用场景记录检查入口选择、实际探针和结论，单独记录无法复现的客户端行为。

### U4. 实现插件验证和性能诊断工作流

**Requirements** R1–R3。**Dependencies** U2。

**Files** `skills/nvim-plugin-dev/SKILL.md`、`skills/nvim-performance/SKILL.md`、`docs/skills/scenarios.md`。

**Approach** 参照 `src/server/debug/experiment_tests.rs`，先用 `debug_sandbox` 查看计划，创建实例后用 `experiment_id` 运行复现与断言。记录创建者和清理结果。性能入口使用 `debug_profile`，仅对带稳定断言的冲突使用 `debug_bisect_plugins`。

**Test scenarios**

1. 插件修复前后重放相同步骤，报告失败断言和通过证据，工作实例保持不变。
2. 配置未经信任时停在计划阶段，超时后清理本次实例并报告残留。
3. 对相同配置和样本数比较冷暖启动中位数，分开列出回调和 Lua 覆盖范围。
4. 二分任务验证轮询、取消和预算耗尽，未决结果不得归因到单一插件。

**Verification** 对照实验和任务标识核验结果，人工检查性能结论是否超出样本支持范围。

### U5. 内嵌资源并实现列表和命令分流

**Requirements** R4、R5、R8。**Dependencies** U1–U4。

**Files** `Cargo.toml`、`src/main.rs`、`src/skills/mod.rs`、`src/skills/catalog.rs`、`tests/skills_catalog.rs`、`tests/skills_cli.rs`。

**Approach** 落实 KTD1–KTD3。清单只登记八个入口，共享文件按目标相对路径展开。目录名、frontmatter 名称和列表一致。保留现有 `long_version` 逻辑。私有清单校验放在 `src/skills/catalog.rs` 的单元测试中，集成测试通过二进制对照源码目录和列表，无需向库公开内部模块。

**Test scenarios**

1. 在无源码工作目录运行列表，验证八个唯一名称和用途，共用目录不作为第九个入口。
2. 缺失依赖文件、重复目标路径或目录名不一致时，清单测试失败。
3. 验证无参数、显式连接、HTTP、版本和非法混用参数的解析与分流。

**Verification** 清单检查覆盖源文件映射，进程测试覆盖输出和退出行为，发布包由 U8 验证。

### U6. 安装、预览和保护用户文件

**Requirements** R4–R6、R8。**Dependencies** U5。

**Files** `src/main.rs`、`src/skills/install.rs`、`src/skills/mod.rs`、`tests/skills_install.rs`。

**Approach** 按 KTD4 实现选择、批量预检和写入。重复名称去重。目标目录不存在时只在实际提交阶段创建。报告最终路径、动作和处理建议，冲突预览仍显示全批计划。

**Test scenarios**

1. 在带空格和中文的目录分别全量、单项、多项安装，逐字节检查附件和相对引用。
2. Covers AE1. 一个文件冲突时预览和实际安装都不得写入，授权覆盖后保留用户额外文件。
3. 重装相同版本不改文件，缺失文件可补齐。
4. 未提供目录、名称含路径、目标为文件或子路径链接指向目录外时安全失败。
5. 模拟中途写入失败，原文件完整，临时文件清理，已提交项可识别并可重试。
6. 同时指定 `--force --dry-run` 时列出将替换的文件，原目录内容和时间戳保持不变。

**Verification** 临时目录测试核对文件树、错误码和边界外哨兵文件，客户端发现另由 U8 检查。

### U7. 让帮助独立完成配置指导

**Requirements** R5–R8。**Dependencies** U6。

**Files** `src/main.rs`、`docs/skills/setup.md`、`Cargo.toml`、`README.md`、`docs/usage.md`、`tests/skills_cli.rs`。

**Approach** 顶层长帮助直接给出以下用户示例，短帮助指向完整路径。`setup` 与 `setup --help` 均展示离线说明。明确以下为拟交付的 POSIX shell 用法，路径由 shell 展开，可替换为任意目录。

| 场景 | 帮助中的示例 |
| --- | --- |
| 列出入口 | `nvim-mcp skills list` |
| Codex 全量安装 | `nvim-mcp skills install --dir "$HOME/.agents/skills"` |
| Claude Code 单项预览 | `nvim-mcp skills install nvim-debug --dir "$HOME/.claude/skills" --dry-run` |
| Codex 注册 | `codex mcp add nvim -- nvim-mcp --connect auto` |
| Claude Code 注册 | `claude mcp add --transport stdio --scope local nvim -- nvim-mcp --connect auto` |

1. 说明移除预览标志才会写入，解释覆盖范围、自定义位置与客户端发现目录的区别。安装帮助给出 `nvim-mcp skills install nvim-debug --dir "./my skills"`，并说明客户端需要能发现该位置。
2. 复用 README 的 lazy.nvim 配置说明和 `lua/nvim-mcp/init.lua` 的 setup 入口。说明已有二进制时如何避免重复构建，确保客户端可找到程序。
3. 说明默认 manual、auto 和显式目标的区别，展示检查注册、查看连接、发现目标、手动连接和读取当前 buffer 的步骤。区别客户端与 MCP 间的 stdio/HTTP 和 MCP 与 Neovim 间的 socket/TCP。

**Test scenarios**

1. 在没有客户端和 Neovim 的环境查看各级帮助，检查示例完整、可复制且进程退出。
2. Covers AE2. 从空连接排查到手动连接，核对说明中的工具名和参数。
3. 从帮助提取本程序命令并验证解析，确认帮助和安装均未生成或修改客户端配置。

**Verification** CLI 文本测试防止示例丢失，外部命令有效性由 U8 的真实接入验证。

### U8. 验证发布包与两种客户端的完整流程

**Requirements** R1–R8。**Dependencies** U7。

**Files** `docs/skills/scenarios.md`、`scripts/check-skills-package.sh`、`tests/skills_cli.rs`。核对 `flake.nix`，仅在遗漏资源时调整。

**Approach** 从打包产物构建，在干净目录只保留二进制并断网安装。另在隔离的测试配置下按帮助接入两种客户端，记录版本、场景、选中入口、工具轨迹和清理结果。使用测试配置，避免触碰日常客户端设置。

**Test scenarios**

1. Cargo 发布包和 Nix 构建均能离线列举和安装八个完整入口，执行已安装的 Lua 规则检查。
2. Covers F1 / AE2. 分别从两种客户端的帮助示例走到同项目的只读查询，并验证空连接恢复。
3. Covers F2 / AE1. 已安装旧版且含本地修改时验证预览、指定更新和重复安装。
4. Covers F3 / AE3. 每个入口至少一条正例和一条不应触发的邻近意图，验证多实例选择和实验清理。

**Verification** 将自动测试和真实客户端证据分开记录。缺少客户端或凭据时标记未验项，不能用文本快照代替。

---

## Verification Contract

| 检查 | 方法 | 通过标准 |
| --- | --- | --- |
| Rust 与文档 | 在 `nix develop .` 中使用 `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`pre-commit run --all-files` | 变更符合仓库检查 |
| CLI 与回归 | `./scripts/run-test.sh -- --show-output` | 新 CLI 测试和原有 stdio、HTTP、Neovim 测试通过 |
| Lua 附件 | `python3 tests/skills_lua.py` | 两套规则和模板在安装后可用 |
| 分发 | `cargo package --list`、`scripts/check-skills-package.sh`、Nix 构建 | 清单、实际发布包与离线安装结果一致 |
| 实际接入 | `docs/skills/scenarios.md` | 两种客户端的发现、连接和八个入口的行为有可复核记录 |

---

## Definition of Done

- U1–U4 的八个入口可独立使用，输出和实际工具证据一致。
- U5–U7 从二进制即可完成安装与配置指导，覆盖保护和原有服务兼容性已验证。
- U8 完成两种客户端和发布产物验收，记录未解决的接口限制，不将未执行的检查标成通过。
