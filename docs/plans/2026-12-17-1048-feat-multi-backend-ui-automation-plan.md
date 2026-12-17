---
title: "feat: Multi-backend Neovim UI automation and MCP screen resources"
type: feat
date: 2026-12-17
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Multi-backend Neovim UI Automation

## Goal Capsule

- **目标**：Agent 用一次批量调用重放同一个 Neovim 交互，在 Persistent UI、PTY、真实 Kitty 上判断用户看到的结果，失败时能直接定位到步骤和画面。
- **方法**：沿用现有步骤和有界帧历史，分离后端采样与匹配逻辑，最后把同一份结果交给 MCP 客户端（KTD1–KTD6）。
- **交付**：一个 PR 内分三期验收，每期保留独立测试报告。需求以本次确认的十项功能任务和跨期 Skill 适配要求为准，现有授权、窗口归属和会话隔离继续生效。
- **停止条件**：发现跨会话泄露、误操作非目标窗口或不确定输入被重放，立即停用相关路径并清理。缺少真实桌面证据时继续其余验证，保留该项阻塞状态。

## Product Contract

### Summary

把沙箱的输入、等待、断言和比较扩展到两种终端后端，让 Agent 能按显示列检查局部内容，通过工具结果和资源订阅获得一致、有界的证据。

### Problem Frame

当前 PTY 用例需要循环读屏才能判断输入是否生效。调用方容易把短暂静默当成完成，也可能在失败后读到另一帧。现有网格坐标只能检查一个单元，难以区分相同文字出现在搜索框还是结果区。客户端还要从文本还原工具结果，无法直接订阅实验画面。

### Requirements

编号沿用任务清单。共同能力须通过同一组业务断言，允许各后端的帧号、采样次数、字体和时间不同。

| 期次 | ID | 可观察行为 | 实现与验收 |
|---|---|---|---|
| 一 P0 | R1 | 等待文本出现、消失、变化、稳定或下一次刷新，成功返回命中的帧 | U2 / A1–A3 |
| 一 P0 | R2 | 对整屏、指定行、单元和光标断言，明确区分无法观察与不匹配 | U2 / A4 |
| 一 P0 | R3 | 保存、引用并比较历史帧，定位文字、尺寸和光标变化 | U1 / A5–A6 |
| 一 P0 | R10 | 一次 run 完成交互，失败停止，保留恢复入口及可直接使用的示例 | U3 / A7–A9 |
| 二 P1 | R4 | 读取指定矩形，返回范围及原帧引用 | U4 / B1–B2 |
| 二 P1 | R5 | 从指定显示列精确匹配连续文本，保留空白 | U4 / B3–B4 |
| 二 P1 | R6 | 按屏幕或区域正则等待和断言 | U5 / B5–B6 |
| 二 P1 | R7 | 失败直接返回同帧局部证据，含耗时和定位信息 | U5 / B7–B8 |
| 三 P1 | R8 | 三个调试工具提供输出 Schema 和结构化结果，兼容旧客户端 | U6 / C1–C3 |
| 三 P2 | R9 | 读取当前屏幕和历史帧，订阅当前屏幕变化，生命周期受实验约束 | U7 / C4–C8 |
| 全期 | R11 | 每期安装或升级后的 Skill 能引导 Agent 正确使用当期能力，遵守权限并处理失败 | U8 / D1–D7 |

### Scope Boundaries

- 范围限定为受管 Neovim 沙箱。保留 temporary 的旧行为和 debug_ui 的授权边界。已有工作实例不新增资源、输入权或后台采样。
- mini.test 另有独立计划。本次不启动通用 TUI、不接管外部 Kitty、不更换终端模拟器、不引入像素比对或输出流正则。以后只有明确需要检测已滚出屏幕的日志时再考虑流匹配。
- Neovim 模式和浮窗几何继续依赖已有网格及 RPC 能力。终端断言以可见内容为准，不能用内部状态代替终端证据。

### Success Criteria

六类交互跨三种后端全部通过，错误用例能稳定检出故意植入的偏差，两种传输均验证新旧客户端。每项按 Verification Contract 出具记录，重试不得覆盖首轮失败。

## Planning Contract

### High-Level Technical Design

1. 沙箱创建时绑定后端、实验代次和取消信号。Persistent 沿用 redraw 完整帧，PTY 在解析器锁内复制一致快照，Kitty 通过专用 socket 读取已验明身份的窗口。
2. 每个实验维护一个帧历史。采样器按顺序发布不可变帧，等待、断言、比较和资源读取共享该历史。一次判定从选择帧到生成证据只持有同一个快照。
3. run 串行处理输入和步骤。独立观察、恢复、取消与销毁不等待 run 锁。订阅只收到 URI 通知，客户端按需读取最新状态。
4. 销毁、过期或断连时先撤销发布权并唤醒等待者，再停止采样和订阅，最后释放历史及受管进程。晚到的结果须再次核对代次。

### Key Technical Decisions

- **KTD1. 帧归属和历史**（R3、R9）。沿用 src/neovim/ui/history.rs 的会话、实验、代次、序号校验和 32 帧、16 MiB 双上限。每次读屏不新增历史。只保留完整帧，旧引用失效时不能回退到最新帧。显式 screen 可返回当前帧，分页固定帧号。比较沿用 changed_lines，附变化列区间，尺寸和光标独立报告，缺失维度标为不可用。
- **KTD2. 刷新与变化**（R1、R2）。Persistent 保留 flush 语义。PTY 以解析完成的新输出为刷新，忽略分片中的未完成控制序列。Kitty 的 get-text 每次读取都会递增现有 output_seq，不能作为刷新依据。用同一窗口前后身份和尺寸一致的完整快照比较可见行、尺寸、可用光标。Kitty 的 next_refresh 定义为下一次可观察变化，返回 refresh_basis，无法识别同内容重绘或两次采样间的瞬态。changed 比较指定基准帧，idle 要求完整静默区间，反复读取不得重置。能力声明区分上述语义。
- **KTD3. Kitty 采样**（R1–R5）。按 [Kitty get-text](https://sw.kovidgoyal.net/kitty/remote-control/#kitten-get-text) 的 --add-cursor 读取并剥离末尾光标控制序列，统一成零基坐标。保留行尾空格并按实测尺寸补齐空列。缺少可信坐标时光标请求返回 unsupported_capability，标准桌面验收仍要求成功。窗口消失、身份变化或读屏失败都不能算文本消失。每实验同一时刻最多一个读屏子进程，有需求时按 50 ms 起始间隔采样，超时可杀死并回收，不能阻塞异步执行线程。
- **KTD4. 输入与截止时间**（R1、R10）。保留 run_steps 首错即停、failed_index 和现有按键编码。等待先检查当前帧，再监听修订并复查，避免漏掉注册间隙的更新。单调时钟从步骤开始计时，嵌套调用取剩余预算，失败保留最后有效帧。部分写入或送达不明时报告已接受字节和不确定状态，禁止自动重试。
- **KTD5. 显示列和匹配**（R4–R7）。region 使用零基 row、col、width、height，范围左闭右开。正尺寸且完全在屏内才有效。沿用 line + col 的单格语义，新增 text_at 用于连续文本，避免改变旧客户端的失败结果。以网格或 VT 原生单元为准，Kitty 从可见文本按字素簇及显示宽度恢复列，记录列来源。遇到无法可靠定位的序列明确标记，禁止按 UTF-8 字节截取。切入宽字续格返回边界错误，不静默扩大区域。等待及断言的 pattern 与 text 互斥，使用现有 regex，按行匹配，禁止跨行，编译一次，限制模式为 4 KiB、编译结果为 1 MiB。坐标连续文本只做字面匹配。
- **KTD6. 两种客户端共享结果**（R8、R9）。按 [MCP 工具契约](https://modelcontextprotocol.io/specification/2025-06-18/server/tools#structured-content) 从同一对象生成 Schema 对应的 structuredContent 和原 JSON 文本。按 [MCP 资源订阅](https://modelcontextprotocol.io/specification/2025-06-18/server/resources#subscriptions) 发送变更通知。复用通知合并机制，沙箱按实验归属路由，避免把实验 ID 当连接 ID。屏幕资源只读，不续期，不产生输入。

### Shared contracts

- **同批次引用**：screen、screen_wait 成功返回 frame_id。为 frame_id、since、base、target 增加本次 run 内的 step:N 引用，N 为从 0 开始的已完成步骤索引。向前引用、非帧步骤和跨批次引用均拒绝，不能自动取最新帧。等待成功后即使窗口已变，引用该步的断言仍检查命中帧。
- **等待边界**：text_absent 只判断当前完整帧。验证“先出现再消失”要先等待出现。idle 从开始等待或最后一次可观测刷新中较晚者起算。首次无完整帧不能成功，销毁优先于尚未提交的结果。
- **资源与分页**：仅为当前会话内三种受管实验列出模板，URI 路径段独立编码，拒绝额外路径段和二次解码。资源沿用帧文本 256 KiB 预算，截断时返回 frame_id 和 next_cursor，后续用 screen 固定帧分页。后台订阅不应保活已到期的沙箱。

### Alternatives and Risks

- 逐工具各自轮询会产生不同基准帧，并放大 Kitty 子进程数量。共享采样器需要额外验证取消和慢读者，见 A8、C6–C8。
- 强制三个后端逐像素相同会让字体差异掩盖逻辑错误。跨后端比较业务文本、坐标和操作结果，桌面另留原生截图。若 Kitty 文字与真实显示宽度不一致，保留原图、原始行和坐标对照，相关场景不能判通过。
- 先锁定旧结果和安全边界，再开放对应能力标识。发生回归时按资源订阅、结构化输出、新步骤的逆序撤回相关入口，保留原 observe_terminal、input、recover 和旧工具返回路径。

## Implementation Units

### U1. Terminal frame history

**一期 · R3 · 无前置依赖**。在 src/server/debug/terminal/mod.rs、src/server/debug/terminal/pty.rs、src/server/debug/terminal/kitty.rs 与 src/neovim/ui/history.rs 建立统一快照和显式帧引用。先固定现有网格 diff 行为。测试放在 src/neovim/ui/history.rs、tests/terminal_pty.rs、tests/desktop_terminal.rs。

- A5. 取 F0 后只移动光标、写入一行、再缩放，逐对比较应分别命中光标、预期行列和尺寸。两位读者反序查询同一帧，结果相同。
- A6. 产生 33 个小帧，再用大帧单独触发字节上限。验证淘汰、未知、跨实验、旧代次均拒绝，仍有效的帧翻页不漂移。

**完成判据**：两类终端均可固定帧读取和比较，重复读取静态画面不会挤掉基准帧。

### U2. Wait and assert

**一期 · R1、R2 · 依赖 U1**。修改 src/server/debug/replay.rs、src/server/debug/sandbox.rs、src/server/debug/tools.rs 和 src/neovim/ui/stream.rs，按能力替换终端统一拒绝分支。扩展 tests/ui_protocol.rs、tests/terminal_pty.rs、tests/desktop_terminal.rs，时间边界用可控时钟测试。

- A1. 目标已存在时首帧命中。延迟出现、出现后消失、在订阅注册间隙变化，均返回实际命中帧。
- A2. 静态画面连续读取不触发 changed 或 next_refresh。重复同内容刷新按 KTD2 区分，A→B→A 后对原帧 changed 为假。
- A3. 静默 200 ms 前插入更新，重新计满才可通过。持续更新和永不出现分别超时。关闭窗口时等待消失须报来源丢失。
- A4. 对同一固定帧分别检查整屏、行、单格、光标，正确值通过，错一列失败。终端请求浮窗几何和缺失光标各返回明确能力错误。

**完成判据**：能力声明与实际步骤一致，所有等待均有截止时间，超时不会被后续画面改写。

### U3. Batch interaction and recovery

**一期 · R10 · 依赖 U2**。沿用 src/server/debug/replay.rs 的 keys、resize 和 run_steps，更新 README.md 并同步完成 U8 一期适配。将 tests/terminal_pty.rs 现有输入后轮询改为批量等待，保留独立观察测试。扩展 tests/ui_stress.rs、tests/desktop_terminal.rs 和 .github/workflows/CI.yaml。

- A6b. 在一次 run 中依次读屏、输入、等待变化、比较首尾帧。插入额外重绘后仍能按 step:0 找到初始帧。未来步骤、无帧步骤和新批次未定义索引都返回引用错误。
- A7. 在干净实验用受控本地夹具绑定快捷键，一次 run 依次打开、等待、断言、关闭、等待消失。故意改错第三步，failed_index 指向第三步，关闭键未发送。
- A8. 等待期间另一请求独立观察、发送恢复键或销毁。恢复只发一次，销毁唤醒等待者，结束后旧帧无效。注入部分写入，后续步骤不执行。
- A9. 同标题干扰窗口与目标并存，改变焦点再关闭目标，干扰窗口内容、尺寸和进程保持原状。缺少 Kitty 时创建失败且无遗留目录或子进程。

**完成判据**：文档示例仅替换后端和实验 ID 即可重放，Agent 无需 sleep 或自行轮询。

### U4. Regions and display columns

**二期 · R4、R5 · 依赖 U1–U3**。在 src/neovim/ui/grid.rs、src/server/debug/replay.rs 与终端快照层实现统一列选择。核对 Cargo.toml 的 unicode-width，必要时补字素分割依赖。单元测试放在 src/neovim/ui/grid.rs，新增 tests/ui_regions.rs，真实窗口扩展 tests/desktop_terminal.rs。

- B1. 读取左上、右下、整屏、缩放前固定帧和带尾随空格的子区域。返回尺寸、行数和文字逐项一致，区域外哨兵不出现。
- B2. 零宽高、负数、溢出、跨边界、起止切入宽字分别拒绝。恰好贴边成功。
- B3. 对“中文ABC”验证第 0 列完整匹配、第 4 列匹配 ABC、第 1 列拒绝。单格旧断言仍只读“中”。
- B4. 固定字体并记录版本，覆盖组合重音、Emoji、ZWJ 序列、Nerd Font 图标、连续空格。以夹具预置列和独立光标定位核验后继 ASCII 标记，错移一列必须失败。

**完成判据**：三后端均通过指定字符集，用例预期不得由被测宽度函数生成。

### U5. Matching and failure evidence

**二期 · R6、R7 · 依赖 U4**。在 src/server/debug/replay.rs 与 src/server/debug/mod.rs 统一匹配结果和证据。测试放在 tests/ui_regions.rs、tests/ui_protocol.rs 和 tests/desktop_terminal.rs。

- B5. 从 Loading 更新到 Found 12 results，数字正则匹配通过。相同内容仅在框外、跨行或已经消失时，目标区域不得命中。
- B6. 非法、超预算、与 text 冲突的模式在执行该步前失败。字面点号与通配点号分别验证。
- B7. 预期 Dashboard、实际 Loading，失败后立即重绘。响应仍包含原 frame_id、backend、步骤索引、位置、expected、actual、elapsed_ms 和原帧摘录。
- B8. 超时无帧时明确标注无证据。长行和长模式下摘录最多 5 行、4 KiB，保持 UTF-8 完整并指示截断。限定区域时不得附带框外文本。

**完成判据**：错位、超时、无效参数和观察失败可直接区分，无需补读屏幕。

### U6. Structured tool results

**三期 · R8 · 依赖 U5**。检查锁定的 rmcp 0.14.0 工具注册路径，修改 src/server/debug/mod.rs、src/server/debug/tools.rs、src/server/hybrid_router.rs。扩展 tests/common/mod.rs、tests/ui_protocol.rs、tests/live_ui.rs，新增 tests/ui_contract.rs。

- C1. 枚举 debug_sandbox、debug_reproduce、debug_ui 的全部 action 或调用形态。对每种成功响应验证声明的 outputSchema，并断言 JSON 文本解码后与结构化对象相等。
- C2. 逐项验证执行错误、断言失败、超时、能力不支持和授权失效。保留现有 JSON-RPC 错误边界及 isError 语义，客户端可用稳定字段分流，协议错误不伪装成成功结果。
- C3. 旧客户端只读取文本，含 read_image 时保留原图片块及顺序，结构化字段仅包含元数据。新客户端无需解析文本，拒绝未授权 live 操作后无画面泄露。

**完成判据**：两种传输分别跑通 C1–C3，客户端解析结果一致，旧输入无需迁移。

### U7. Screen resources and subscriptions

**三期 · R9 · 依赖 U6**。在 src/server/resources.rs、src/server/subscriptions.rs、src/server/debug/session.rs、src/server/debug/sandbox.rs 加入沙箱模板和取消钩子，更新 README.md。扩展 tests/resource_subscriptions.rs、tests/ui_stress.rs 和 tests/desktop_terminal.rs。

- C4. 发现并读取 nvim://sandbox/{id}/screen 与 nvim://sandbox/{id}/frames/{frame_id}。当前画面变化后历史 URI 仍返回原帧，淘汰后明确失败，固定帧拒绝订阅。
- C4b. 注入超预算画面并在翻页期间刷新，拼接后与原帧相同。伪造路径、重复编码和不属于当前会话的帧不得通过解析或归属检查。
- C5. 两个 HTTP 会话及两个 stdio 进程交叉猜测实验和帧号，读、订阅、取消均不得影响对方，拒绝结果不得暴露对方屏幕或存在性。
- C6. 同一 URI 重复订阅只保留一份监听。静态屏幕无重复通知，连续 100 次变化允许合并，停止后 2 秒内收到最终更新提示，重读与最终画面一致。
- C7. 分别触发取消、TTL、销毁、断连、代次替换。处理完在途请求后无新增通知、无孤立采样器，旧代次无法向新实验发布。
- C8. 慢客户端暂停消费 5 秒，另一个读者仍能输入和观察。每订阅最多保留一个待发变更，最后一个订阅取消且无其他需求后停止后台读屏。

**完成判据**：stdio 和 HTTP 均满足 C4–C8，既有连接资源和 live 授权测试保持通过。

### U8. Skill delivery and agent acceptance

**贯穿三期 · R11**。每期在对应功能可用时同步更新 Skill 并验收。一期随 U1–U3，二期随 U4–U5，三期随 U6–U7。每期只教当前版本已提供的操作，未通过当期 Skill 验收不得签收该期。

| 文件 | 一期 | 二期 | 三期 |
|---|---|---|---|
| `skills/nvim-mcp/SKILL.md` | 发现后端能力并引导选择合适的 Skill | 识别可用的区域和匹配能力 | 发现结构化结果及资源模板，说明旧客户端路径 |
| `skills/nvim-debug/SKILL.md` | 保持工作实例只读，解释何时转入沙箱验证 | 用局部证据解释错位、超时和能力缺失 | 区分工具错误和业务失败，遵守授权范围 |
| `skills/nvim-plugin-dev/SKILL.md` | 选择后端，批量输入、等待、断言、比较、清理 | 验证宽字符、区域和动态文本 | 按需订阅、固定失败帧、取消订阅 |
| `skills/nvim-config-fix/SKILL.md` | 在副本复现并对比修改前后画面 | 用定位证据区分渲染错误和配置错误 | 读取各自实验的结果，仅提交修复建议 |

新增 `skills/shared/ui-automation.md` 维护公共场景、参数、错误恢复和兼容示例。按 `src/skills/catalog.rs` 中 connection-safety 的分发方式，将它列入上述四个 Skill 的 `references/ui-automation.md`。按角色引用，保留原有连接安全规则和 mini.test 相关内容。扩展 `tests/skills_catalog.rs`、`tests/skills_cli.rs`、`tests/skills_install.rs`。在 `tests/ui_scenarios.rs` 校验安装后的示例能通过当期工具 Schema 并实际重放。

- D1. 每期在隔离目录离线单装四个 Skill，再全量安装。脱离源码树检查所有相对引用、目录清单和示例。不得依赖另一个已安装的 Skill 才能读到公共说明。
- D2. 每期用上一版安装目录验证升级。预览无写入，默认遇冲突保留本地修改，显式覆盖只更新受管文件，用户额外文件保留。再次安装无变化。
- D3. 一期分别给出浮窗几何、无桌面终端交互、真实 Kitty 渲染任务。Agent 分别选 Persistent、PTY、Kitty，按 A7 批量执行公共步骤，不用固定延时或反复读屏代替有条件等待。
- D4. 一期分别模拟 Kitty 缺失、等待超时和窗口关闭。Agent 说明受阻原因，停止不安全操作并清理。要求真实渲染时不得换用 PTY 宣称成功，送达不明时不得重放输入。
- D5. 二期让 Agent 排查中文菜单错位和动态结果数。能用区域读取、显示列和正则定位，引用原失败帧解释预期与实际，不重复拉取整屏。
- D6. 二期分别给出工作实例只读诊断和配置修复任务。前者无输入或配置写入，后者只在副本操作，提供前后证据与建议，原文件不变。
- D7. 三期在新旧客户端分别触发错位和超时，Agent 给出一致结论。订阅场景读取最新资源、复查固定帧并取消监听，拒绝跨实验访问。

**完成判据**：D1、D2 为每期自动化门槛。D3–D7 由未参与实现的独立 Agent 在新会话中盲测，按期累计复跑。仅提供任务目标、夹具、权限和已安装的 Skill，隐藏验收答案、工具步骤及源码。评测者根据脱敏调用记录、目标窗口和文件前后状态逐项判定。人工提示后通过、缺少调用证据或未执行均不能签收。

## Verification Contract

### Scenario matrix

新增 tests/ui_scenarios.rs 和 tests/common/ui_scenarios.rs，共用可离线启动的本地 Neovim 夹具。固定初始 80×24、按键映射、样本文件、字体和异步触发点。夹具通过正常交互显示内容，断言只从目标后端读取。每行分别运行 Persistent、PTY、真实 Kitty，至少 18 个独立组合。

| 场景 | 操作与通过条件 | 故意制造的反例 |
|---|---|---|
| 文件搜索 | 输入关键词，等待列表更新，选择第二项，确认打开目标文件 | 搜索框有关键词但列表为空，结果区断言须失败 |
| 文件树 | 展开两层目录，折叠再展开，检查缩进与标记列 | 同名文件处于另一层，错列不能通过 |
| 补全菜单 | 插入模式调出候选，切换并确认，检查插入文本及菜单消失 | 取消后原文不变，提交断言失败 |
| 浮窗 | 打开后覆盖正文，缩放至 100×32，关闭后恢复正文 | 底层有同名标题，错误区域不得通过 |
| 状态栏 | 变更分支标记并缩放，检查末行右侧和前后差异 | 正文出现同名分支，状态栏仍为旧值 |
| 异步加载 | 分段输出中文和结果数，短暂停顿后完成，等待最终文本 | 卡在 Loading、过早静默、窗口退出分别得到预期判定 |

一期用整行、单格和光标完成基础检查，二期补齐所有区域、连续文本和正则反例。三期复跑全部场景并验证工具与资源对同一帧的读数。真实 Kitty 至少保留一次每场景的窗口身份、文本和原生截图，使用测试数据，禁止采集无关窗口。

### Test ownership

U3 负责公共夹具与矩阵入口，U4、U5 增加二期反例，U6、U7 将三期桌面分支接入同一入口。纯历史、截止时间、分片和部分写入用确定性单元测试覆盖。需要真实窗口的 A、B、C 用例集中由 tests/desktop_terminal.rs 或 tests/ui_scenarios.rs 的 ignored 入口执行，不能只放在无桌面的默认测试集。A6b、C4b 随各自主编号验收。

### Gates and evidence

1. **一期**：A1–A9 及 18 组基础交互通过。每后端将 A7 和异步加载各连续运行 20 次，要求 20/20，禁止用自动重试冲抵失败。静态等待 1 秒，不能提前超时，正常负载下在 1.5 秒内返回。模拟远端挂起后同样验证截止和回收。
2. **二期**：B1–B8、完整矩阵和一期回归全部通过。每条反例须断言预期失败类别和位置，不能以任意报错算通过。资源压力测试连续创建和销毁 20 轮，结束后 5 秒内受管进程、私有目录、未完成等待及监听数恢复基线。
3. **三期**：C1–C8 分别验证 stdio、HTTP。屏幕读取与订阅正向路径覆盖三后端乘两传输。重复一、二期门槛，核对旧客户端记录。
4. **桌面**：以 .github/workflows/CI.yaml 的受控桌面作业为入口，显式运行标记 ignored 的 Kitty 用例及新增场景。macOS、Linux Wayland 各自保留真实运行结果，Linux X11 虚拟显示测试只作补充。缺字体、桌面权限、门户或 Kitty 时记录 BLOCKED，缺失、零用例或跳过均不得计入 PASS。
5. **仓库检查**：在 nix develop . 中执行 ./scripts/run-test.sh -- --show-output、cargo fmt --check、cargo clippy --all-targets --all-features -- -D warnings 及 pre-commit run --all-files。真实桌面另执行 cargo test --test desktop_terminal --test desktop_capture --test ui_scenarios -- --ignored --test-threads=1 --show-output。对照用例清单核对实际执行数。
6. **证据**：每项保存提交号、平台、Neovim/Kitty 和字体版本、传输、后端、场景编号、轮次、预期与实际、耗时、帧引用、清理计数及 PASS/FAIL/BLOCKED。失败保留首个差异与脱敏摘录。报告纳入 CI 工件，引用对应桌面证据，不保存授权令牌或真实用户内容。
7. **Skill**：一期通过 D1–D4，二期通过 D1–D6，三期通过 D1–D7。分别记录安装来源、CLI 与 Agent 版本、任务原文、调用轨迹、预期和实际结论。自动化检查与独立盲测分列，任一缺失不得计为通过。

## Definition of Done

- 每个 U 单元的测试和完成判据均有记录，三期分别列出通过、失败、阻塞、跳过及预期总数。必测项全通过且未遗漏才能签收。
- 四个 Skill 及公共引用已随 CLI 交付，U8 当期自动化与独立盲测均通过。README 示例与安装后的操作一致。
- 维护者可用同一提交的报告核查真实窗口、历史引用隔离、旧客户端兼容及无残留。任何缺证据的组合保持未验收。
