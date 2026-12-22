---
title: "Neovim Theme Development and Color Inspection - Plan"
type: feat
date: 2026-12-22
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Neovim Theme Development and Color Inspection - Plan

## Goal Capsule

- **Objective** 主题作者把光标放到一段代码上，就能查清颜色来自哪里、哪些位置可能一起变化，并验证改色后的可读性。
- **Means** 六个只读 MCP 工具和 `nvim-theme-dev` 工作流，按 KTD1–KTD6 分开处理高亮定义、位置证据与网格颜色。
- **Authority** 用户确认的范围及 `AGENTS.md` 优先。产品行为以 R 为准，技术机制以 KTD 为准，各单元引用二者。
- **Delivery** 一个 PR。实现者负责开发、验证和本机安装，维护者决定合并及发布。
- **Stop** 如果查询必须改动工作实例、绕过权限或读取其他会话的帧，停止受影响路径，说明缺失能力。未知颜色按 R7 处理。

---

## Product Contract

### Summary

优先交付一次调用即可使用的光标取色。主题作者可以沿高亮链接查找共用颜色的组，检查一段代码，再在隔离环境对照修改前后的屏幕颜色和对比度。

### Problem Frame

`cursor_position` 和 `debug_inspect_highlight` 分次取数时，窗口或光标可能已变。现有探针省略行号时会选中第一个展示该缓冲区的窗口。多个高亮层还可能分别提供前景和背景，单看优先级无法确定最终配色。当前网格保存属性编号，却跳过定义事件，旧帧无法独立解释这些编号。

### Key Decisions

- **日常编辑只读，渲染在沙箱验证。** Governs R1, R5, R8. (session-settled: user-directed — chosen over live theme editing and hot reload: keep the working editor undisturbed)

### Requirements

**工作实例**

- R1. `theme_inspect_cursor` 在一次调用中返回主题名、窗口、缓冲区、光标字符和词、缓冲区位置、可用的屏幕位置及该点的高亮来源。所有工作实例查询只读。
- R2. `theme_get_highlight` 按名称批查原始定义、链接链、解析后的前景、背景、特殊色及文本样式。缺失组逐项说明。
- R3. `theme_get_palette` 覆盖当前全局高亮表，按颜色去重并按用途分类，保留引用组及链接别名。明确区分同色与链接依赖。
- R4. `theme_inspect_region` 统计指定缓冲区片段内各颜色及未知位置的分布，允许定位到连续文本范围。

**屏幕和验证**

- R5. `theme_get_screen` 从当前会话的 persistent 沙箱完整帧读取文字、网格光标和逐格样式，支持指定区域及回读固定帧。
- R6. `theme_check_contrast` 对明确的前景背景对计算对比度，返回阈值与判断。用户能比较同一场景改色前后的定义和网格差异。
- R7. 每项颜色标注来源，明确区分观测、推断和未知。不能确定背景或合成结果时返回原因，禁止虚构 HEX 或给出通过结论。
- R8. 安装后的 `nvim-theme-dev` 能从定位项目到验证差异，遇到权限、能力或历史帧问题时给出恢复指引。保留现有工具和资源兼容性。

### Acceptance Examples

- AE1. Covers R1, R2. 同一行 `中abc` 在两个分屏有不同光标。当前窗口指向 `a` 时返回字节列 3、字符 `a` 和该窗口的映射，能追踪 `DemoWord` 到 `DemoColor`。
- AE2. Covers R3, R4, R7. 两组共用一个红色，只有一组链接到 `Function`。调色板能区分依赖，选区内不确定的前景单独计数。
- AE3. Covers R5, R6, R8. 沙箱中同一段文本由白底黑字改为白底白字。按帧读取能复现 21 和 1，旧帧淘汰后明确报错。

### Scope Boundaries

- 首版不提供写主题、热重载或实时预览命令，不给工作实例附加 UI。改色样例由测试夹具或作者准备。
- 调色板反映运行时有效的全局组，无法从中恢复主题源码中未使用的色值。屏幕证据限于 Neovim 网格，终端透明度、字体抗锯齿及桌面像素不在范围内。
- 不新增常驻采样器或跨请求调色板缓存。当前按需读取可用版本校验发现变化，若压力测试证明不足再评估缓存。

---

## Planning Contract

### High-Level Technical Design

| MCP 工具 | 主要输入 | 返回依据 | 单元 |
|---|---|---|---|
| `theme_inspect_cursor` | `connection_id` | 当前窗口一次采样 | U1 |
| `theme_get_highlight` | `connection_id`, `names` | 全局定义和链接 | U2 |
| `theme_get_palette` | `connection_id`, 可选续页 | 颜色及反向引用 | U2 |
| `theme_inspect_region` | `connection_id`, `window_id`, `start`, `end` | 逐段位置证据 | U3 |
| `theme_get_screen` | `experiment_id`, 可选 `frame_id`, `region` | 固定帧内的属性表与连续格 | U5 |
| `theme_check_contrast` | `pairs`, 可选 `threshold` | 显式 sRGB 色对及来源 | U6 |

**组件与数据流**

```mermaid
flowchart TB
  A[MCP static router] --> B[Pinned connection]
  B --> C[Lua position and group probes]
  C --> D[Color records]
  A --> E[Session frame lookup]
  E --> F[Grid runs and attributes]
  F --> D
  D --> G[Skill selects color pairs]
  G --> H[Contrast report]
```

**帧生命周期**

```mermaid
sequenceDiagram
  participant N as Neovim
  participant G as UiProcessor
  participant H as FrameHistory
  participant T as Theme reader
  N->>G: defaults, attributes, grid lines
  N->>G: flush
  G->>H: freeze cells and referenced attributes
  N->>G: redefine attribute
  T->>H: read original frame id
  H-->>T: original colors or history error
```

### Key Technical Decisions

- KTD1. **静态路由与只读边界。** 依照 `src/server/tools.rs` 的路由合并模式注册独立工具，沿用现有工具可见性和调用检查。工作查询固定连接代次，屏幕查询仅查已有沙箱，纯计算无需连接。Governs R1, R5, R8. (session-settled: user-directed — chosen over live modification: avoid editor state changes)
- KTD2. **同一窗口取样。** 在一次 Lua RPC 内先固定当前窗口，再显式传入位置。缓冲区行和 UTF-8 字节列从 0 开始，屏幕坐标转换为从 0 开始的 Neovim 显示格，注明坐标系，不可见时为 null。探针保留 syntax、Tree-sitter、语义 token、extmark 和窗口映射证据。按属性分别给出候选和依据，无法判定覆盖、命名空间或混合时按 R7 降级。
- KTD3. **定义和显示值分栏。** 按 [Neovim API](https://neovim.io/doc/user/api/#nvim_get_hl()) 禁止查询时创建组。旧版不支持 `create=false` 时，从已有表索引。RGB 用大写 `#RRGGBB`，终端索引独立保存。保留缺省字段，只有已知默认色时才填充显示值并标注来源，最后应用反色。`hl_group_set` 仅作关联线索。
- KTD4. **可恢复的大结果。** 复用历史模块的 256 KiB 文本预算，按完整记录分页。调色板按颜色、用途、组名排序，续页绑定查询参数、连接代次与规范化定义摘要。区域另绑定窗口、缓冲区和 `changedtick`，逐页标明采样时间。变化时拒绝拼接，要求重读。异步语义层可能独立变化，跨页结果只表示分段采样。续页校验与当前调用使用相同权限，单条记录超限时拆分引用列表，仍无法容纳则显式报错，禁止返回无进展续页。屏幕续页固定帧号。
- KTD5. **随帧冻结属性。** 依据 [Neovim UI 事件](https://neovim.io/doc/user/api-ui-events/#ui-event-hl_attr_define) 在处理器维护默认色及属性表，`flush` 时仅保存本帧引用的定义和默认色。拒绝用最新表解释历史帧。沿用 `src/neovim/ui/history.rs` 的 32 帧及 16 MiB 双限制，颜色占用纳入 `approx_bytes`。独立限制处理器表大小，超限停用本代颜色解析并告警，防止旧值残留。
- KTD6. **独立对比度计算。** 采用 [WCAG 2.2 相对亮度](https://www.w3.org/TR/WCAG22/#dfn-relative-luminance)及[对比度](https://www.w3.org/TR/WCAG22/#dfn-contrast-ratio)定义。默认参考阈值 4.5，允许指定 1 至 21。比较使用未舍入值。输出只评价给定色对，不声称主题整体符合无障碍标准。

### System-Wide Impact

`Frame` 也由终端后端和测试夹具构造。新增可选颜色数据只供显式主题读取，保持原有文本资源、订阅、等待和差异判断的序列化及语义。保留 `debug_snapshot` 的定义差异功能。给客户端同时提供结构化结果和等价 JSON 文本，避免只有新客户端能用。

---

## Implementation Units

### U1. Inspect the active cursor

- **目标与依赖** R1、R7、R8，无前置。先交付 AE1 所需的光标路径。
- **文件** 新建 `src/server/theme.rs`、`src/server/lua/theme.lua`，修改 `src/server/mod.rs`、`src/server/tools.rs`、`src/server/lua/debug/highlights.lua`、`docs/tools.md`。测试在 `src/server/debug/integration_tests.rs`、`tests/surface_cli.rs`。
- **做法** 依 KTD1–KTD3 复用 `src/server/debug/tools.rs` 的请求校验与结构化响应。提取可共享的 Lua 位置和链接查询，保留旧探针入口。词和字符从当前行读取，行尾无字符时返回空值。避免移动光标、加载解析器、执行用户表达式或回传整行。
- **测试场景**
  1. Covers AE1. 用真实分屏、行号列及宽字符验证两套坐标，与 Neovim 当前窗口读数对照。
  2. 空行、制表符、组合字符、无 UI 或未附加解析器时仍返回可用字段和缺失原因。
  3. 两个来源同优先级且前景冲突时保留两者，禁止认定唯一赢家。
  4. 连接被替换或工具组受限时拒绝直接调用，旧探针回归通过。
- **验收** 集成测试验证当前窗口与查询前后状态，CLI 测试验证工具发现和过滤，不以模拟 RPC 证明坐标准确。

### U2. Resolve groups and enumerate the palette

- **目标与依赖** R2、R3、R7，依赖 U1。
- **文件** `src/server/theme.rs`、`src/server/lua/theme.lua`、`src/server/tools.rs`、`docs/tools.md`，测试在 `src/server/theme.rs` 和 `src/server/integration_tests.rs`。
- **做法** 参照 `src/server/debug/snapshot.rs` 的全局高亮采集。每次基于同一份定义表构建链接、反向依赖和颜色索引，沿用探针的 16 层上限。按 KTD3、KTD4 返回可分页引用明细。
- **测试场景**
  1. Covers AE1. 批查别名、目标与缺失组，确认原始链、`#000000` 和粗体正确，前后全局组集合相同。
  2. Covers AE2. 同一 RGB 同时作为前景、背景和下划线色，只有真实链接出现在依赖列表。
  3. 自环、超深链接、透明背景和仅有 cterm 索引分别给出可解释结果。
  4. 构造跨页大组集，稳定状态下遍历无重漏，改色后旧续页失效。
- **验收** 纯逻辑测试覆盖异常链和排序，真实实例核对所有页与全局表的一致性。

### U3. Inspect buffer ranges

- **目标与依赖** R4、R7，依赖 U1、U2。
- **文件** `src/server/theme.rs`、`src/server/lua/theme.lua`、`src/server/lua/debug/highlights.lua`、`src/server/tools.rs`、`docs/tools.md`，测试在 `src/server/integration_tests.rs`。
- **做法** 按 KTD2、KTD4 读取左闭右开的 UTF-8 范围。按 Unicode 码点计数，排除换行，分别统计前景和背景。每页最多检查 512 个码点以限制同步探针占用，按行批取证据、复用定义，合并同行相邻同属性同来源区间。返回本页计数和下一位置，不把局部统计标作全量。
- **测试场景**
  1. Covers AE2. 中文、组合符和多行空行的各类计数加未知数等于实际采样码点数。
  2. 字节落在字符中间、倒序或已关闭窗口时拒绝，空范围返回零。
  3. 页间编辑或窗口换缓冲区时拒绝续页。大选区的 RPC 数随页数增长。
- **验收** 真机小选区逐点与 U1 对照，单独记录大选区调用次数与耗时。

### U4. Preserve grid attributes across redraws

- **目标与依赖** R5、R7、R8，无前置。
- **文件** `src/neovim/ui/grid.rs`、`src/neovim/ui/history.rs`、`src/neovim/ui/stream.rs`、`src/server/debug/terminal/mod.rs`、`src/server/debug/terminal/kitty.rs`。测试在同模块和 `tests/ui_protocol.rs`、`tests/ui_stress.rs`。
- **做法** 先用事件序列固定现有文字和光标行为。按 KTD5 解析 `default_colors_set`、`hl_attr_define`、`hl_group_set`。处理属性 0、缺省值、反色和继承编号。更新所有帧构造点，终端帧显式缺少该表。禁止只因文字相同而丢失改色后的可读帧。
- **测试场景**
  1. Covers AE3. 两次刷新之间重定义同一编号和默认背景，第一次的颜色不变，刷新前读不到半帧。
  2. 滚动、清空、缩放、重复格和宽字符续格后样式仍跟随正确单元格。
  3. 未知编号、无效定义和属性表超限不复用旧颜色，重连后清空上一代状态。
  4. 大量不同属性触发历史淘汰，内存预算包含颜色，原文本及终端测试通过。
- **验收** 协议夹具覆盖异常事件，压力测试覆盖历史预算，真实 UI 验证交给 U5。

### U5. Read a fixed sandbox screen

- **目标与依赖** R5、R7、R8，依赖 U1、U4。
- **文件** `src/server/theme.rs`、`src/server/tools.rs`、`src/server/resources.rs`、`src/server/debug/sandbox.rs`、`docs/tools.md`、`skills/shared/ui-automation.md`。测试在 `src/server/debug/experiment_tests.rs`、`tests/ui_regions.rs`、`tests/resource_subscriptions.rs`。
- **做法** 参照 `read_sandbox_resource`，通过 `managed_sandbox` 限定会话，先验证 persistent 后端，再用 `handle.ui.latest()` 或 `handle.ui.get()` 读取，不触发终端同步或续期。按 KTD4、KTD5 使用 `FrameRegion` 的显示格矩形，返回帧号、尺寸、光标、按行压缩的文字与属性编号及本页字典。单独声明网格底色和光标位置，不推断光标覆盖的像素。
- **测试场景**
  1. Covers AE3. 真实 persistent 沙箱显示浮窗和正文，读取同位置两帧，校验颜色、前景和默认背景。
  2. 区域从宽字符续格开始时列号不漂移，翻页时新帧不得混入。
  3. 跨会话与未知实验返回相同的不可用错误，避免泄露实验存在性。已授权实验内验证跨实验帧、过期代次、关闭和淘汰错误，读取不续期。
  4. PTY、Kitty 或无颜色数据时报告能力缺失，原有资源不增加颜色载荷。
- **验收** 实验测试证明帧来源和隔离，资源测试证明旧客户端兼容。

### U6. Check color contrast

- **目标与依赖** R6、R7，依赖 U2，集成验收依赖 U5。
- **文件** `src/server/theme.rs`、`src/server/tools.rs`、`docs/tools.md`。测试在 `src/server/theme.rs` 和 `src/server/integration_tests.rs`。
- **做法** 按 KTD6 批量处理带来源标签的色对，透传组名或帧号以供对照。非法 HEX 返回逐项输入错误，证据不足返回未知。限制单批 128 对并公开上限。
- **测试场景**
  1. Covers AE3. 接入 U5 色对，交换前背景仍得到相同比值。
  2. `#777777` 与白色在 4.5 下失败，等于指定阈值时通过。
  3. 非法阈值拒绝整批，透明或不可解析项不影响同批已知色对。
- **验收** 公式单测之外，MCP 响应逐项保留输入标识和判断依据。

### U7. Ship the theme workflow

- **目标与依赖** R1–R8，依赖 U1–U6。
- **文件** 新增 `skills/nvim-theme-dev/SKILL.md`。更新 `skills/shared/connection-safety.md`、`skills/shared/ui-automation.md`、`skills/nvim-debug/SKILL.md`、`skills/nvim-plugin-dev/SKILL.md`、`skills/nvim-mcp/SKILL.md`、`src/skills/catalog.rs`、`README.md` 和 `docs/tools.md`。测试在 `tests/skills_catalog.rs`、`tests/skills_install.rs`、`tests/skills_cli.rs`、`src/server/tools.rs`。
- **做法** 沿用内嵌目录和共享引用。随各工具更新示例与静态描述。连接 Skill 负责身份，诊断和插件 Skill 引导主题问题，保留已有通用探针。记录两种比较路径，定义变化用 `debug_snapshot` 的 `highlights` 分区，视觉变化按固定场景对齐两帧的显示格并比较解析后颜色，不能直接比较编号。文本或布局不同先报告不可直接比较。
- **测试场景**
  1. Covers AE1, AE2. 隔离安装后按示例从当前光标追到共享组，列出可能联动的引用，并检查区域。
  2. Covers AE3. 用两份预制配置完成定义和视觉对照，记录配色变化与对比度变化。
  3. 覆盖升级旧目录后检查共享引用、示例参数和工具发现。旧服务缺工具时说明限制，拒权时停止，不用任意 Lua 绕过。
  4. 沙箱能力不足或帧已淘汰时明确提示重新采样，不声称视觉验证通过。
- **验收** 目录测试保证打包，安装后用实际 MCP 会话分别保留成功和失败记录。

---

## Verification Contract

- 在 `nix develop .` 环境执行 `./scripts/run-test.sh -- --show-output`，覆盖真实 RPC、UI 协议、安装升级及已有工具。记录 Neovim 版本与跳过项。
- 运行 `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings` 和 `pre-commit run --all-files`。新 Lua 遵守仓库 StyLua 规则。
- 在独立目录验证 CLI 初装和强制升级。逐一比对六个工具的发现结果、参数、结构化响应、JSON 文本和已安装示例。用固定测试文件记录 AE1–AE3 的输入、预期和实际结果。
- 功能完成后依 `AGENTS.md` 用 `cargo install --path . --force --locked` 重装，向 `$HOME/.agents/skills` 及其他已安装目录分别执行 `nvim-mcp skills install --dir DIR --force`。核对正式安装与隔离安装内容。

---

## Definition of Done

- U1–U7 各自的验收结果可复核，AE1–AE3 可从安装后的 Skill 复现。
- 工作实例查询前后窗口、光标、缓冲区内容、高亮集合和 UI 附加列表一致。旧工具、资源与受限模式无回归。
- 交付说明列出实测后端、无法验证的项目和已知限制。删除实验性代码、临时夹具及遗留沙箱，保留可重复的回归样例。
