# Neovim 配置与插件诊断功能审查

**结论为不通过，建议暂缓合并。** U1–U13 均有实现，尚未满足全部验收条件。共记录 18 组问题，其中 P0 有 8 组，P1 有 9 组，P2 有 1 组。优先处理实验目录越界、可信输入确认、资源回收及错误归因。

- 审查日期为 2026-12-15。基线为 `8299f2e`，本次实现已提交为 `b1eaeb6`。下文行号对应该版本。
- 审查依据为[原始 Plan](2026-12-14-2306-feat-neovim-plugin-diagnostics-plan.md)和[实施验证记录](2026-12-14-2306-feat-neovim-plugin-diagnostics-verification.md)。
- P0 必须修复，P1 建议修复，P2 为可选优化。优先级按审查风险划分，与 Plan 的交付阶段独立。
- 本文记录审查时的状态，未修改实现。下文明确标注实测结果，其余风险来自代码审查。

## 七个维度的结论

| 维度 | 结论 | 主要依据 |
| --- | --- | --- |
| 任务完成度 | 不通过 · P0 | 只读约束、实验隔离、复验和资源回收不完整，见 F01–F08 |
| 回归风险 | 不通过 · P1 | 共享连接代次与公共 Rust 接口变化，见 F09 |
| Bug 隐患 | 不通过 · P0 | 同 ID 死锁、追踪残留、销毁取消时丢失子进程句柄，见 F04–F06 |
| 代码质量 | 不通过 · P2 | 工具入口承担多项职责，关闭逻辑重复，见 F15 |
| 测试覆盖 | 不通过 · P1 | 回收断言可能误通过，未证明无 Lua 排查流程，见 F16、F17 |
| 文档同步 | 不通过 · P1 | 响应限制、启动期限和可信执行范围与实现有差异，见 F18 |
| 安全合规 | 不通过 · P0 | 复制目标越界、可信确认绕过、载荷进入追踪字段，见 F01–F03 |

## 验证证据

| 检查 | 结论 | 结果 |
| --- | --- | --- |
| `./scripts/run-test.sh -- --test-threads=4` | 通过 | 125 项通过，0 项失败 |
| `git diff --check` | 通过 | 审查时未发现空白错误 |
| 真实 Neovim 追踪 | 不通过 · P0 | stop 后超过原期限仍保留数据，见 F05 |
| 真实 Neovim 只读探针 | 不通过 · P0 | 一次查询创建了一个解析器，见 F07 |
| 真实 Neovim 回调统计 | 不通过 · P1 | 两个事件的调用被计入同一事件，见 F11 |
| 真实 lazy.nvim 兼容性 | 需确认 · P1 | 仅有模拟样本，需用固定上游提交复验，见 F13 |
| 固定工具链及完整质量门禁 | 需确认 · P1 | 验证记录第 18–31 行说明缺少 Nix、pre-commit 和 Markdown lint，见 F18 |

静态路由注册、旧版 Lua 默认返回格式、JSON 转换、RPC 超时、HTTP 双会话记录隔离、断开后的快照比较和实验私有 XDG 目录均有通过的测试。审查范围内未发现硬编码真实密钥或 Token。

## Plan 逐项核对

| 单元 | 结论 | 已实现和剩余工作 |
| --- | --- | --- |
| U1 RPC | 不通过 · P0 | 兼容旧格式并支持 JSON、超时，仍采集代码和参数，见 F03 |
| U2 Context | 不通过 · P1 | 已支持实例、消息和名称冲突检查，完整响应预算缺失，见 F10 |
| U3 Origins | 不通过 · P1 | 已支持局部覆盖与来源查询，映射候选静默截断，见 F10 |
| U4 Plugins | 不通过 · P1 | 已支持管理器探测，状态判断和真实版本验证不足，见 F13 |
| U5 Ownership | 不通过 · P0 | 会话表已分离，断开及取消回收不完整，见 F05、F06、F09、F14 |
| U6 Trace | 不通过 · P0 | 可开始、读取、停止和清除，冻结记录缺少自动释放，见 F05 |
| U7 Diff | 不通过 · P1 | 已有离线差异和不可比较项，缺采集区间及完整预算，见 F12 |
| U8 Sandbox | 不通过 · P0 | 已有四种基础模式，目标路径和取消安全需修复，见 F01、F06 |
| U9 Replay | 不通过 · P0 | 步骤与健康检查已实现，比较及副本范围有缺陷，见 F04、F08 |
| U10 Language | 不通过 · P0 | 能检查 LSP 和语法状态，工作实例会创建解析器，见 F07 |
| U11 Display | 不通过 · P0 | 已支持高亮分层，解析器获取路径存在同样副作用，见 F07 |
| U12 Profile | 不通过 · P1 | 已有启动与回调样本，事件统计错误且缺插件耗时，见 F11 |
| U13 Bisect | 不通过 · P0 | 已支持组合缩减和复验，可信输入与故障一致性不足，见 F02、F08 |

实现另有两处范围调整。[src/server/debug/sandbox.rs:688–715](../../src/server/debug/sandbox.rs#L688-L715) 使用私有监听 Socket，偏离 U8 的 embedded RPC 方案。当前隔离测试通过，建议在架构文档中记录取舍。[src/server/debug/replay.rs:455–465](../../src/server/debug/replay.rs#L455-L465) 允许任意 Lua 和 Ex 步骤，扩大了可信执行范围，需在工具说明里明确权限及副作用。

## P0 阻塞问题

### F01 复制目标可能越过实验目录，路径直接拼入 Ex 命令

**不通过 · P0**。[src/server/debug/sandbox.rs:252–266](../../src/server/debug/sandbox.rs#L252-L266)、[src/server/debug/sandbox.rs:299–315](../../src/server/debug/sandbox.rs#L299-L315)、[src/server/debug/sandbox.rs:352–374](../../src/server/debug/sandbox.rs#L352-L374)、[src/server/debug/sandbox.rs:592](../../src/server/debug/sandbox.rs#L592)、[src/server/debug/sandbox.rs:602–605](../../src/server/debug/sandbox.rs#L602-L605)。

源路径有根目录校验，目标路径却直接使用调用者提供的插件名拼接。绝对路径或父目录组件可能使复制落到实验目录外，覆盖已有文件。自定义插件目录还被直接拼入 Ex 命令，特殊字符可能改变解析结果。

**建议** 使用服务端生成的目录 ID，拒绝非法或重复名称，独立验证复制目标位于私有根目录内。通过结构化 API 设置运行路径。新增目录外哨兵文件和含特殊字符路径的测试。

### F02 Bisect 可以绕过可信输入确认

**不通过 · P0**。[src/server/debug/tools.rs:1099–1114](../../src/server/debug/tools.rs#L1099-L1114)、[src/server/debug/tools.rs:1503–1519](../../src/server/debug/tools.rs#L1503-L1519)、[src/server/debug/bisect.rs:618–639](../../src/server/debug/bisect.rs#L618-L639)。

创建实验时检查了 `confirm_trusted`，启动 Bisect 却可以改变模式并覆盖插件清单。原先只选择 clean 的实验也能执行未经确认的新插件。

**建议** 将确认绑定到具体入口、插件和依赖清单。输入改变时重新展示计划并确认。测试 clean、minimal 实验及已确认实验替换清单的情况。

### F03 原始 Lua 和参数进入 tracing 字段

**不通过 · P0**。[src/neovim/client.rs:897–919](../../src/neovim/client.rs#L897-L919)、[src/server/tools.rs:370–379](../../src/server/tools.rs#L370-L379)、[src/server/debug/tools.rs:1059](../../src/server/debug/tools.rs#L1059)、[src/server/debug/tools.rs:1293](../../src/server/debug/tools.rs#L1293)、[src/server/debug/tools.rs:1484](../../src/server/debug/tools.rs#L1484)。

`#[instrument(skip(self))]` 没有排除代码、RPC 参数及重放步骤。启用相应日志输出时可能暴露配置、令牌及文件内容。已确认字段采集风险，尚未验证具体日志配置下是否落盘。

**建议** 使用 `skip_all`，显式保留必要的操作名称、耗时等字段。用无敏感性的哨兵字符串验证成功、异常和超时日志均不包含请求载荷。

### F04 同一实验与自身比较会死锁

**不通过 · P0**。[src/server/debug/tools.rs:1217–1243](../../src/server/debug/tools.rs#L1217-L1243)。

排序加锁只能处理两个不同句柄。两个 ID 相同时，第二次获取同一把非重入互斥锁会持续等待，并阻塞该实验的执行、销毁和过期回收。

**建议** 在加锁前拒绝相同 ID。增加带超时保护的同 ID、反向并发比较和比较期间销毁测试。

### F05 停止追踪后数据失去自动回收路径

**不通过 · P0**。[src/server/lua/debug/trace.lua:35–47](../../src/server/lua/debug/trace.lua#L35-L47)、[src/server/lua/debug/trace.lua:189–197](../../src/server/lua/debug/trace.lua#L189-L197)、[src/server/debug/session.rs:425–432](../../src/server/debug/session.rs#L425-L432)、[src/server/tools.rs:295–309](../../src/server/tools.rs#L295-L309)、[src/server/debug/tools.rs:817–835](../../src/server/debug/tools.rs#L817-L835)。

stop 释放监听器时一并关闭唯一的清理计时器，冻结记录仍留在 Neovim 全局表。Rust 过期逻辑只处理 Active。断开使用 stop，重连后旧句柄可能再也无法清除。clear 忽略 RPC 失败并报告成功。

**实测** 在真实 Neovim 中创建 1000 ms 的追踪，立即停止，等待 1500 ms 后读取仍为 `retained=true`。冻结允许短期回读，代码中缺失的是最终释放期限。

[src/server/lua/debug/trace.lua:54–57](../../src/server/lua/debug/trace.lua#L54-L57) 仅提供默认事件，没有执行白名单校验。[src/server/lua/debug/trace.lua:105–107](../../src/server/lua/debug/trace.lua#L105-L107) 还会完整保存事件 data 的文本。

**建议** 分开管理监听期限和冻结保留期限，断开时清除关联记录，回收失败返回真实状态。限制事件范围和单条字节数。测试停止后可读、最终过期、断线和清理 RPC 失败。

### F06 销毁期间取消可能遗留子进程

**不通过 · P0**。[src/server/debug/sandbox.rs:440–448](../../src/server/debug/sandbox.rs#L440-L448)、[src/server/debug/sandbox.rs:846–887](../../src/server/debug/sandbox.rs#L846-L887)、[src/server/debug/tools.rs:1152–1160](../../src/server/debug/tools.rs#L1152-L1160)。

销毁先通过 `self.child.take()` 移出子进程，再等待退出 RPC。此时取消 Future 会释放局部 Child，Sandbox 的 Drop 已无法终止和等待该进程。目录仍可能被移除。

**建议** 持有子进程直到确认退出，或使用具备取消清理能力的守卫。保留失败报告。专门在 destroy 等待退出时取消，并核实实际 PID 和目录都已释放。

### F07 只读探针在工作实例创建解析器

**不通过 · P0**。[src/server/lua/debug/language.lua:335–350](../../src/server/lua/debug/language.lua#L335-L350)、[src/server/lua/debug/highlights.lua:218–220](../../src/server/lua/debug/highlights.lua#L218-L220)、[src/server/debug/tools.rs:660–688](../../src/server/debug/tools.rs#L660-L688)。

Treesitter 和高亮查询都调用 `vim.treesitter.get_parser`。当语言可用而缓存为空时，该调用会创建解析器，`error=false` 无法禁止创建。

**实测** 在无个人配置的 Neovim 中将文件类型设为 Lua，对解析器创建入口计数。一次 Treesitter 查询得到 `parser creations 1`。高亮工具经源码确认使用同一入口。

**建议** 工作实例只读取已有解析器或高亮器，无法取得时返回 unknown 和依据。只在实验实例主动创建并解析。比较两类查询前后的解析器缓存及模块状态。

### F08 冲突归因和重放比较可能给出错误结论

**不通过 · P0**。以下四条路径均影响诊断结果。

| 位置 | 风险 | 修改及复验建议 |
| --- | --- | --- |
| [src/server/debug/sandbox.rs:44–60](../../src/server/debug/sandbox.rs#L44-L60)、[src/server/debug/bisect.rs:618–648](../../src/server/debug/bisect.rs#L618-L648) | 加载错误写入全局变量，试验未读取。生成入口直接 require，可能遗漏 setup、触发器和加载顺序 | 加载失败判为无效。保留原始加载条件，无法过滤时返回 inconclusive |
| [src/server/debug/replay.rs:154–167](../../src/server/debug/replay.rs#L154-L167) | Fail 丢失断言身份，不同断言失败可能被视为同一故障 | 保存基线失败标识和步骤号，用两个不同失败断言测试复验一致性 |
| [src/server/debug/tools.rs:1255–1279](../../src/server/debug/tools.rs#L1255-L1279) | agree 只比较 completed，数据不同或失败步骤不同也可能报告一致 | 从逐步状态、结果和失败原因计算一致性，覆盖两个都完成及两个都失败的情况 |
| [src/server/debug/replay.rs:190–198](../../src/server/debug/replay.rs#L190-L198) | open 只检查文件可读性，没有验证实验副本归属 | 对规范路径检查已复制文件集合，拒绝实验目录外文件 |

## P1 重要问题

### F09 共享连接更新存在竞态和接口兼容风险

**不通过 · P1**。[src/server/core.rs:39–46](../../src/server/core.rs#L39-L46)、[src/server/core.rs:78–85](../../src/server/core.rs#L78-L85)、[src/server/core.rs:122–140](../../src/server/core.rs#L122-L140)、[src/server/tools.rs:206–209](../../src/server/tools.rs#L206-L209)、[src/server/debug/tools.rs:735–740](../../src/server/debug/tools.rs#L735-L740)。

客户端和代次分别存放在两个 DashMap，重连时可能读到不匹配的组合。失联检查释放读锁后按 ID 删除，可能误删新连接。connect 仍持有表守卫跨越 await。共享连接断开时，其他会话的追踪未同步停止。

[src/lib.rs:9–12](../../src/lib.rs#L9-L12) 导出的服务器公共字段和 get_connection 返回类型发生变化，Rust 调用方存在源码兼容风险。旧 MCP 返回格式测试通过。

**建议** 将客户端、目标和代次作为一个记录原子替换，删除前核对身份，异步调用前释放表守卫。增加双会话并发重连和断开测试，检查公共接口迁移需求。

### F10 响应上限和截断提示不完整

**不通过 · P1**。[src/server/debug/mod.rs:126–164](../../src/server/debug/mod.rs#L126-L164)、[src/server/debug/mod.rs:185–212](../../src/server/debug/mod.rs#L185-L212)、[src/server/debug/mod.rs:277–280](../../src/server/debug/mod.rs#L277-L280)、[src/server/debug/tools.rs:1028–1038](../../src/server/debug/tools.rs#L1028-L1038)、[src/server/lua/debug/language.lua:203–216](../../src/server/lua/debug/language.lua#L203-L216)、[src/server/lua/debug/config.lua:232–243](../../src/server/lua/debug/config.lua#L232-L243)。

分页只累计记录字节数，遗漏外层字段、警告和分隔符。快照差异等响应可直接返回完整数据。读取 LSP 尾部时先读取整个文件。映射候选达到 20 条后静默停止。

**建议** Lua 侧限制采集量，按需读取日志尾部，Rust 侧校验完整编码大小。所有截断提供说明及继续位置。覆盖大日志、长中文记录、大差异及超长警告，验证总响应不超过 64 KiB。

### F11 回调事件统计错误，插件耗时缺失

**不通过 · P1**。[src/server/lua/debug/instrument.lua:40–59](../../src/server/lua/debug/instrument.lua#L40-L59)、[src/server/debug/profile.rs:124–131](../../src/server/debug/profile.rs#L124-L131)、[src/server/debug/profile.rs:215–220](../../src/server/debug/profile.rs#L215-L220)、[src/server/debug/profile.rs:340–344](../../src/server/debug/profile.rs#L340-L344)。

**实测** 将同一函数分别注册给 BufWritePre 和 BufWritePost，各触发一次。结果只出现 BufWritePre，次数为 2。统计以函数对象为键，后续注册沿用了首次事件名称。

当前报告明确未按插件归属启动耗时，R11 尚未满足。保存热启动样本失败时，后续运行仍可能标为 warm。

**建议** 按注册 ID、实际事件和定义位置分别统计。补充有来源的插件耗时，无法归属时保留未知。准备热启动失败时调整样本标签并告警。

### F12 快照预算和采集时间信息不完整

**不通过 · P1**。[src/server/debug/snapshot.rs:92–100](../../src/server/debug/snapshot.rs#L92-L100)、[src/server/debug/snapshot.rs:491–501](../../src/server/debug/snapshot.rs#L491-L501)、[src/server/debug/session.rs:421–481](../../src/server/debug/session.rs#L421-L481)。

快照仅有单一时间戳，无法判断跨分区采集区间。预算仅计算 sections，未包含 label 等保留数据。过期追踪及已关闭实验的记录缺少最终删除期限。

**建议** 记录采集起止时间，按完整保留数据计算预算。为关闭及过期记录设定删除期限，补测大标签和多轮创建、过期后的内存回收。

### F13 插件加载状态可能误报，真实版本兼容性需确认

**不通过 · P1**。[src/server/lua/debug/lazy.lua:106–123](../../src/server/lua/debug/lazy.lua#L106-L123)、[src/server/debug/integration_tests.rs:607](../../src/server/debug/integration_tests.rs#L607)。

用非 nil 判断 loaded 和模块缓存会将 false 当作加载证据。同名模块缓存也无法独立证明插件完成初始化。

**需确认 · P1**。[验证记录第 14 行](2026-12-14-2306-feat-neovim-plugin-diagnostics-verification.md#L14) 使用本地模拟样本 sample-1，缺少固定上游提交的交叉验证。

**建议** 分开报告管理器状态和模块缓存，区分缺失、false 和实际加载记录。用真实固定版本本地副本验证字段变化、同名模块和未加载插件，记录提交及来源。

### F14 后台 Bisect 未绑定完整会话生命周期

**不通过 · P1**。[src/server/debug/tools.rs:1525–1529](../../src/server/debug/tools.rs#L1525-L1529)、[src/server/debug/bisect.rs:236–247](../../src/server/debug/bisect.rs#L236-L247)、[src/server/debug/session.rs:473–481](../../src/server/debug/session.rs#L473-L481)、[src/server/debug/session.rs:491–523](../../src/server/debug/session.rs#L491-L523)。

后台任务没有保存 JoinHandle，取消标记主要在试验之间检查。过期清理只筛选已结束任务，生产路径未发现明确调用 DebugSession::shutdown 的位置。长试验可能在会话终止后继续运行。

**建议** 保存任务句柄和取消令牌，在启动、重放步骤及试验切换时响应取消。将会话终止与任务回收关联，验证 HTTP 会话关闭后没有运行中的试验或遗留子进程。

## 代码质量与验收缺口

### F15 工具入口职责过重，清理逻辑重复

**不通过 · P2**。[src/server/debug/tools.rs:716](../../src/server/debug/tools.rs#L716)、[src/server/debug/tools.rs:1060](../../src/server/debug/tools.rs#L1060)、[src/server/debug/tools.rs:1155](../../src/server/debug/tools.rs#L1155)、[src/server/debug/session.rs:455](../../src/server/debug/session.rs#L455)、[src/server/debug/session.rs:513](../../src/server/debug/session.rs#L513)、[src/server/debug/snapshot.rs:404](../../src/server/debug/snapshot.rs#L404)。

Trace 和 Sandbox 入口同时承担参数处理、状态转换、资源管理与结果拼装。手动销毁、过期回收和会话关闭重复实现了清理逻辑。

**建议** 按 action 拆分处理函数，统一幂等关闭和清理报告，复用快照采集及错误归一化逻辑。工作区另有未跟踪的空文件 `task.md`，建议保持在功能提交之外。

### F16 回收测试可能误通过

**不通过 · P1**。[src/server/debug/test_support.rs:113–138](../../src/server/debug/test_support.rs#L113-L138)、[src/server/debug/test_support.rs:153–157](../../src/server/debug/test_support.rs#L153-L157)、[src/server/debug/experiment_tests.rs:298–301](../../src/server/debug/experiment_tests.rs#L298-L301)、[src/server/debug/experiment_tests.rs:898–902](../../src/server/debug/experiment_tests.rs#L898-L902)、[src/server/debug/sandbox.rs:487–489](../../src/server/debug/sandbox.rs#L487-L489)。

测试用配置源目录名称查找进程，子进程实际使用另一随机目录中的配置副本。pgrep 执行失败也被当成零匹配。系统临时目录总数还会受其他进程影响。

**建议** 记录每个实验的实际 PID 和专属目录，确认检测手段能识别运行中的子进程，再验证取消后的退出和目录删除。检测命令失败应显式报告。

### F17 尚未证明三条路径均无需调用者编写 Lua

**不通过 · P1**。[src/server/debug/experiment_tests.rs:377–382](../../src/server/debug/experiment_tests.rs#L377-L382)、[src/server/debug/experiment_tests.rs:699–705](../../src/server/debug/experiment_tests.rs#L699-L705)、[src/server/debug/experiment_tests.rs:918–920](../../src/server/debug/experiment_tests.rs#L918-L920)、[验证记录第 54–65 行](2026-12-14-2306-feat-neovim-plugin-diagnostics-verification.md#L54-L65)。

组合冲突测试使用调用者提供的 Lua 表达式 `vim.g.conflict`，保存重复执行的相关测试也使用 Lua 表达式或临时注册脚本。现有证据不足以支持全部验收路径无需调用者编写 Lua 的结论。

**建议** 将预置行为放入测试夹具，使用纯结构化 MCP 请求完成 AE1–AE3。记录每条路径的输入、预期和实际结果，确保请求步骤不包含代码字符串。

### F18 文档承诺与实现、验证证据有差异

**不通过 · P1**。README、CHANGELOG、ARCHITECTURE、工具参考和使用指南均已更新。[src/server/tools.rs:469–476](../../src/server/tools.rs#L469-L476) 仅检查工具名称是否出现，无法验证参数、默认值与副作用。

| 文档位置 | 修改建议 |
| --- | --- |
| [工具参考第 124 行](../tools.md#L124) | 按 F10 实现并验证完整响应上限 |
| [工具参考第 186–194 行](../tools.md#L186-L194) | 按 F07 明确无现成解析器时的返回状态 |
| [工具参考第 238–242 行](../tools.md#L238-L242) | 按 F02 修复授权。[src/server/debug/sandbox.rs:725–768](../../src/server/debug/sandbox.rs#L725-L768) 分别等待 Socket 和 RPC，应使用统一的 10 秒启动截止时间 |
| [工具参考第 270–278 行](../tools.md#L270-L278) | 按 F08 明确故障一致性、无效试验、配置限制和副本边界 |
| [验证记录第 54–65 行](2026-12-14-2306-feat-neovim-plugin-diagnostics-verification.md#L54-L65) | 完成 F17 的结构化验收后更新结论 |

**需确认 · P1**。[验证记录第 18–31 行](2026-12-14-2306-feat-neovim-plugin-diagnostics-verification.md#L18-L31) 说明本地缺少 Nix、pre-commit 和 Markdown lint，且全仓 rustfmt 存在既有差异。建议在固定工具链执行完整测试及 `pre-commit run --all-files`，分别记录新增和既有问题。

## 总体评估与复审顺序

**暂缓合并。** 现有 125 项测试通过，但额外实测确认了三项行为缺陷，且部分回收测试无法可靠检测残留进程。当前证据不足以认定 Plan 已全部完成。

1. 先处理 F01–F03，验证实验文件边界、可信确认和日志脱敏。
2. 修复 F04–F06、F09、F14，覆盖并发、断开、过期及取消清理。
3. 修复 F07、F08、F11、F13，复验只读性、故障一致性和测量准确性。
4. 完成 F10、F12、F16–F18，补齐预算、真实依赖验证、文档和质量门禁。
5. 按需处理 F15。所有 P0 修复并通过对应回归测试后再复审。
