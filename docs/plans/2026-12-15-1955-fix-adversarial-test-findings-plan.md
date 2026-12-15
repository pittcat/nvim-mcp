---
title: "fix: 对抗测试暴露的沙箱确认、读取与诊断问题"
type: fix
date: 2026-12-15
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# 对抗测试修复计划

## 目标与依据

让调用方能确认即将运行的配置、读到指定行，并区分「操作成功」「证据不足」和「需要重新确认」。先修可能运行未经确认的输入或返回错误内容的问题，再修诊断和文档。每组先补能区分新旧行为的测试，按下表独立提交。

依据为相邻仓库的 `../nvim-mcp-test/adversarial-test-report.md`（2026-12-15，CLI 0.7.2，`b9d275d`）和本仓库同一 HEAD 上的工作区静态核对。工作区有未提交的多实例改动，报告中的已安装二进制不能代表这些改动。下文标为待复现的现象需用本地构建验证。本轮只交付计划。

| 顺序 | 报告项 | 判断与交付条件 |
| --- | --- | --- |
| P1 · U1 | F1、F12 | 确认与有效计划一致，拒绝时无新进程或后台任务 |
| P1 · U9 | F4 延伸 | 发现目标时不删除外部文件，独立于多实例功能交付 |
| P1 · U2 | F2、F13 | 插件声明、实际目录、启动错误可分别核实 |
| P1 · U3 | F3、F14 | 两个独立安装的 Lua skill 对相同输入给出一致结论 |
| P1 · U4 | F9 | 从边界问题上调，合法区间也可能读错内容 |
| P2 · U5 | F5、F15 | stdio 修复，HTTP 先做真实 CLI 回归 |
| P2 · U6 | F4、F6 | 与多实例工作合并验收，保留旧发现接口 |
| P2 · U7 | F8、F12 | 样本数、预算与归因有可核对的依据 |
| P3 · U8 | F7、F10、F11 | 区分重载动作和效果，统一过期状态，保留幂等删除 |

U1 与 U2 共用沙箱输入解析，先确定确认范围，再统一目录解析。U7 依赖 U1 的派生实验校验。U6 等多实例分支接口稳定后合并，其余工作可独立推进。

## U1　把确认绑定到实际执行计划

**证据**　`src/server/debug/tools.rs` 的 create 只检查布尔值，随后把新算的摘要记作已确认。bisect start 在计划失败时仍可能继续创建任务。checkhealth 已比较保存的摘要，profile 则直接把原始 spec 交给新实例。`src/server/debug/sandbox.rs` 只按模式计算 `executes_user_code`，而启动准备对所有模式处理 seed 和 `data_dirs`，后者会加入 runtimepath。具体插件是否自动执行尚未实测。

**决策**

- 在两个请求结构和工具 schema 中增加 `trust_digest`。plan 保持只读。需确认的 create 要求 `confirm_trusted=true` 且摘要与服务端重算值相同。缺失或不符返回 `error.data.error_type=confirmation_required` 和新计划，调用方重新展示差异并获得确认。计划本身无效则返回参数错误。所有拒绝都发生在分配实验、启动进程或登记任务之前。
- 共享一份解析后的有效输入供展示、摘要和启动使用。摘要覆盖模式、入口、按角色区分的文件与插件路径、顺序、依赖、数据源、复制或链接方式、网络和现有时间参数。仅有 clean/minimal 且没有外部启动来源时免确认；带 seed 或数据目录时保守要求确认。纠正「链接只读」的描述，当前只是把宿主目录加入运行路径。
- 摘要证明输入参数一致，不能证明人已阅读，也不冻结同一路径下的文件内容。保留 link 编辑后 reload 的工作流。复查路径解析结果变化，禁止静默切换来源。操作系统隔离、内容签名和强制断网不在本次范围。
- checkhealth、profile、bisect 复用相同摘要校验。派生配置不变时沿用所属实验的确认。profile 或 checkhealth 不一致时要求重新创建实验。bisect 的新插件集合先返回待确认的完整计划，再凭双字段启动，仅授权本次搜索及其子集。无效计划不能用布尔值放行。
- `tools.rs` 对 custom/user_config 明确标为不可过滤，报告未证明只有 bisect 模式可用。保留现有不可过滤的 inconclusive 结果并说明原因，推荐从 bisect 模式开始，单独验证 clean/minimal 加显式插件的路径。

**验收**　在 `src/server/debug/sandbox.rs`、`src/server/debug/experiment_tests.rs` 和 `src/server/integration_tests.rs` 覆盖正确确认、仅布尔值、仅摘要、网络翻转、插件增删或换序、copy/link 切换、数据源变化、无效计划、派生复用和拒绝后列表不变。迁移现有布尔确认的成功用例，保留旧客户端负例。同步 `docs/tools/debug_sandbox.md`、`skills/shared/connection-safety.md`、引用确认流程的各 SKILL.md 及 `src/skills/catalog.rs` 中的契约检查。该变更会拒绝旧调用，服务端和内置 skill 同版发布，提示用户更新已安装副本。

## U9　目标发现不得删除候选路径

**新增发现**　Unix 下 `src/server/core.rs` 的 `is_live_socket_target` 遇到 ConnectionRefused 或 NotFound 会调用 remove_file。全局发现和当前项目发现都使用这段逻辑。连接失败不能证明路径属于当前服务，检查和删除之间路径也可能被替换。代码能确认存在删除动作，报告没有记录实际误删。

让发现只负责列举、探测和过滤。Unix 下先检查文件类型，跳过普通文件和符号链接，探测失败仅跳过并记录原因，清理由创建者负责。保留显式连接入口。代价是残留 socket 可能继续留在临时目录，下次发现仍需过滤。

**验收**　修改 `src/server/core.rs` 中 `test_find_targets_for_current_project_filters_stale_sockets` 和 `test_auto_connect_current_project_targets_skips_stale_sockets` 现有的删除断言，夹具自行清理。在隔离目录覆盖普通文件、符号链接、已关闭监听的 socket 和其他项目的有效 socket，验证全局枚举与 auto 均不删除路径，且 auto 只连接本项目有效目标。

## U2　以实际可用目录核对插件声明

`sandbox.rs` 的 `inspect_plugin_inventory` 只在 seed 有 lazy 目录时读取对应锁文件。`linked_data_plugin_dirs` 会把仅含锁文件或空 lazy 的目录本身当作一个插件。现有 `src/testdata/debug/data-seed/lazy-lock.json` 已有 missing-plugin，可扩展这套夹具。

- 分别收集配置目录、配置入口所在目录、seed 和 data 各支持布局的锁文件声明，即便 lazy 子目录不存在也读取。跨来源汇总后再求差集。只按计划实际挂载或复制的目录匹配，保留显式插件名和直接插件目录。目录按规范路径去重，同名异源报告冲突。锁文件损坏或不可读时给来源和警告，不能把未知当作零缺失。
- 计划与启动共用目录清单，区分直接插件、数据容器和仅含锁文件的目录。配置没有提供对应数据时将缺项限定为「本次沙箱未找到」，不推断宿主未安装。新增目录解析结果纳入 U1 的确认。
- `ready` 只表示可通信。`skills/nvim-config-fix/SKILL.md` 要求在修改前后分别检查启动 messages、v:errmsg 和行为断言。启动异常保留实验供排查，不能仅凭 ready 判修复成功。

**验收**　在 `src/server/debug/sandbox.rs` 和 `src/server/debug/experiment_tests.rs` 覆盖 config-only、data-only 的 ghost-plugin 均为 0 个实际插件且缺失一次，跨源补齐、空 lazy、直接插件、坏锁文件和现有 seed 两个已安装一个缺失。用报错 init 和正常 init 对照，验证都能清理且错误证据可见。

## U3　统一两个 Lua 预检器

`skills/generate-safe-nvim-lua/lint_rules.py` 与 `skills/rewrite-unsafe-nvim-lua/lint_rules.py` 在原文上匹配正则。改用轻量 Lua 词法扫描，区分注释、短串、长括号串、标识符和运算符。字符串参数保留给调用规则分析。两份脚本保持可单独安装，用同一测试矩阵约束行为，避免新增跨 skill 运行依赖。

- 保留原禁止项，覆盖带空白的成员访问、无括号字符串调用、命令、系统调用、文本修改和模拟按键。stdpath 只接受允许列表中的单个静态字符串，动态表达式需人工复核。保留已允许的标注模板。区分负一字面量和减法。
- 空输入和未闭合词法结构拒绝。模板填充阶段检查未知或缺失参数；通用 lint 不把所有形如 `{name}` 的合法 Lua 表当成占位符。字符串里的危险字样不触发调用规则。
- 保留 JSON 字段、rewrite 的 issues 和退出码 0/1/2，同步两份 SKILL.md 示例与实际 probe 字段。明确静态预检无法证明动态代码安全，不能代替用户确认。

**验收**　扩展 `tests/skills_lua.py` 覆盖报告 F3/F14 的正反例、转义后模板、长注释及 CLI，核对源目录和安装副本。用 `tests/skills_install.rs` 验证单独安装后仍能运行脚本。

## U4　统一三种文档标识的行区间

`src/server/tools.rs` 和 `docs/tools/read.md` 约定从 0 开始、左闭右开。`src/neovim/client.rs` 原样传参，`src/neovim/lua/read_document.lua` 却从 start 直接遍历 1 基数组到 end。例如三行 A、B、C，读取 [1,2) 时文件分支会取 A、B，缓冲区只取 B。这比报告中的越界空结果更容易误导调用方。

统一按行数解析 end=-1，文件遍历从 start+1 到 end。合法空区间保留空文本。负 start、end 小于 -1、逆序和越界返回带范围与行数的参数错误，无效或未加载缓冲区给明确原因。保留 buffer 0 和未保存内容语义。同步工具说明及 `skills/nvim-context/SKILL.md`，注明依赖宽松截断的调用需调整。

**验收**　在 `src/neovim/integration_tests.rs` 与 `src/server/integration_tests.rs` 对同一已保存文件用 buffer、相对路径、绝对路径断言 [0,1)、[1,2)、[2,-1)、[1,1)、全文及错误边界。另测空文件、中文、无效 ID 和未保存修改只影响 buffer。

## U5　用真实 CLI 验证日志与 HTTP

`src/main.rs` 只在 HTTP 模式调用 `src/logging.rs` 的初始化函数。stdio 指定文件时也应初始化并持有 guard 到退出，不指定时保持安静。文件打开失败明确写 stderr 并非零退出，默认诊断显式指定 stderr，stdout 只承载协议。不要为排障新增完整 Lua、文件内容或请求体日志。

新增 `tests/server_cli.rs`，用本次构建的二进制、临时目录和受控日志级别分别测试相对路径、绝对路径、非法父目录、正常退出刷新。stdio 逐帧解析 stdout。HTTP 已有文件 writer，先记录实际版本、参数、工作目录、过滤环境和退出方式，验证启动日志可读。若失败再定位初始化、路径或刷新，若通过则保留回归并记录报告环境差异。

F15 是报告覆盖缺口。`src/server/integration_tests.rs` 已有 SSE 初始探测、会话恢复和多客户端测试。复用其协议流程，在真实 CLI 上限时完成 initialize、initialized、tools/list 和只读调用，并关闭会话、回收进程。长连接 GET 未主动结束不作为失败条件。

## U6　保留全局发现，补齐失效连接恢复

遵循 [多实例计划](2026-12-15-1912-feat-neovim-multi-instance-management-plan.md) 的兼容约定。`src/server/core.rs` 的 `find_get_all_targets` 全局枚举并过滤存活 socket，`get_targets` 返回路径数组，auto 另有项目筛选。保留旧接口和空集行为。在 `docs/tools/get_targets.md`、`skills/nvim-mcp/SKILL.md` 明示候选范围、核验项目与身份的步骤及多候选时停止自动选择的条件。

首次发现失效并成功移除记录时已有 stale_connection 和 reconnect，查无记录时 data 为空。核对主动清理、资源枚举先清理和二次查询。在多实例连接注册表复用已有失效记录机制，若尚无则按注册表作用域保留短期、有数量上限的失效 ID，重连成功清除，按 generation 防止旧回调覆盖新连接。区分未知 ID、曾失效 ID 和初次拨号失败。恢复提示不得自动重放执行类请求。

**验收**　在 `src/server/core.rs`、`src/server/integration_tests.rs` 验证双项目、无关普通文件、失效 socket、首次和重复访问、过期记录回收、同 ID 重连竞态及 HTTP 共享视图。通过原始 JSON-RPC 检查 error.data，区分客户端只显示文本的情况。若多实例改动已满足，复用其测试，不再建第二套状态。

## U7　让性能数据可以复核

`src/server/debug/profile.rs` 已接收复制目标与链接源的映射。当前直接对整条事件名做字符串前缀匹配，且固定取第二列作为 self_ms。先保存脱敏的真实启动日志样本，核实事件前缀和两列、三列计时含义。提取可识别的来源路径，按路径分量最长匹配，避免 plugin-1 命中 plugin-10。无法归属的内联回调或内部事件保留 unknown，解析不明的耗时不计入自耗时合计。

在 `src/server/debug/tools.rs` 启动前拒绝 samples 超出 1–10、budget 超出 4–512 的显式值，省略时沿用默认值。更新 `skills/nvim-performance/SKILL.md`，说明报告中四次试验只完成基线，单插件示例预算 16、实际 7 次，不能据此承诺通用最小预算。

**验收**　在 `src/server/debug/profile.rs`、`src/server/debug/experiment_tests.rs`、`src/server/debug/bisect.rs` 验证复制和链接脚本均归属预期插件、相似路径不串名、未知项保留、计时合计与样本一致。覆盖参数上下界及越界零启动、预算耗尽、取消与完成竞态和进程回收。

## U8　修正诊断状态的解释

- **F7**　在 `src/server/lua/debug/reload.lua` 和 `skills/nvim-plugin-dev/SKILL.md` 区分脚本已执行与 setup 已生效。提示全局加载守卫可能仍在，不批量删除用户全局变量。用 `src/server/debug/experiment_tests.rs` 验证带守卫的 link 插件、显式 setup、重建实例和无关全局变量不变。
- **F10**　`src/server/debug/tools.rs` 在 Lua stop 返回后无条件写 Stopped。对照 `src/server/lua/debug/trace.lua` 与 `src/server/debug/session.rs`，目标返回 known=false 时标为已过期或目标记录丢失并给出原因，不宣称停止成功。保留已有返回字段，在 `src/server/debug/integration_tests.rs` 覆盖主动停止、重复停止、自然过期、保留期结束和 clear。
- **F11**　保留快照删除的幂等语义，在 `skills/nvim-debug/SKILL.md` 说明检查 deleted，在同一集成测试中验证首次 true、再次 false，其他快照不受影响。

## 发布验收与回退

1. 在 `nix develop .` 中运行各组定向测试，再用 `./scripts/run-test.sh -- --show-output` 跑全套，执行 `python3 tests/skills_lua.py`、`scripts/check-skills-package.sh` 及 `pre-commit run --all-files`。确认新增 CLI 测试确实被执行。
2. 用隔离的临时配置、测试 socket 和新安装的 skill 重跑报告矩阵，记录版本、输入、原始响应、退出码、残留 PID 和目录。真实配置零写入。补测报告未覆盖的超时不重放、字符选区多字节边界，记录结果，不预设为缺陷。
3. 发布说明列出摘要必填条件、越界错误与迁移示例。任一未确认启动、读取错行、跨项目误选、协议输出污染或实验清理失败均阻止发布。可独立撤回诊断改动；确认流程出现兼容问题时暂停受影响的启动入口，禁止降级为只校验布尔值。
