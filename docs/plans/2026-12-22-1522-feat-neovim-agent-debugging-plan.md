---
title: Neovim Agent Discovery and Plugin Debugging - Plan
type: feat
date: 2026-12-22
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Neovim Agent Discovery and Plugin Debugging - Plan

## Goal Capsule

- **Objective** 让 Agent 找到并核验指定的 Neovim 实例，在连续调试中判断插件是否加载了新代码、异步变更是否生效，并在失败后知道下一步该查什么。
- **Means** 复用发现、路由、错误返回和沙箱能力，补齐调用指引与回归场景（KTD1–KTD4）。
- **Authority** 用户确认的范围约束产品行为，R 条目约束技术决策，仓库 AGENTS.md 约束验证与交付。
- **Execution profile** 一个 PR，先交付 P1 的 U1，再处理相互独立的 U2、U3，最后用 U4 验证完整工作流。实施者负责开发、验证与本机同步，维护者负责合并发布。
- **Stop conditions** 若实现需要放宽身份核验、沙箱隔离或改变既有成功响应，暂停该项并说明冲突。缺少真实 Neovim 验证时保留未验收标记。

---

## Product Contract

### Summary

让已知自定义 socket 进入实例列表，明确首次调用的连接要求，给出 Lua 加载失败、缓存和异步刷新问题的排查方法。

### Problem Frame

用户通过自定义路径启动实例后，跨项目列表为空，提示仍建议使用已经指定的 `--listen`。显式解析和身份绑定却能成功。延迟加载工具时，Agent 还可能漏传连接标识。在同一实例反复调试时，旧模块、前次加载失败和未完成的回调都可能被误判成新代码有问题。

### Key Decisions

- **按已知地址补充发现**。Governs R1, R2. (session-settled: user-directed — chosen over automatic socket scanning: avoid probing unrelated services)
- **覆盖五项反馈**。Governs R1, R2, R3, R4, R5, R6. (session-settled: user-directed — chosen over fixing only discovery, parameters and errors: include repeated plugin edits and callback verification)

### Requirements

**P1 · Discovery**

- R1. MCP 的 `list_instances` 接受可选字符串数组 `targets`，将地址加入默认候选集。省略或空数组沿用原有发现范围。`all` 只控制跨项目过滤。列举不绑定实例。
- R2. 工具描述明确自定义路径可能未被自动发现。无候选时说明如何显式指定地址，MCP 调用者能找到 `resolve_instance(target=...)`。区分无候选、无匹配与探测未完成。

**P2 · Connection and Lua**

- R3. 必须传入 `connection_id` 的工具在描述开头说明来源。漏传时错误指出缺失字段并指导获取已核验的连接 ID。保留显式选取连接和现有权限检查。
- R4. 当 Lua 报告 `loop or previous error loading module`，保留原始错误并提示排查首次失败、依赖初始化和循环引用。普通调用与受监控调用提供一致建议。

**P2 · Repeated debugging**

- R5. 插件开发指引区分源码可见、模块已加载和残留副作用，给出沙箱重载与干净重启的适用条件。
- R6. 指引说明如何限时观察预期变化并报告超时。覆盖 `vim.schedule` 和 `on_lines` 跨调用读取，保留用户所述 `TextChanged` 时序差异的未定性状态。

### Acceptance Examples

- AE1. Covers R1, R2. 在隔离环境启动仅监听 `/tmp/s2t-mcp.sock` 的实例。默认列表可以为空，带该地址和 `all=true` 的列表应返回可核验身份。重启后旧身份无法绑定，新身份可以绑定。
- AE2. Covers R3, R4. 首次调用缺 ID 得到连接指引。补齐后执行失败的模块，第二次出现前次加载错误时能追查第一次异常。
- AE3. Covers R5, R6. 插件从版本 A 改到 B 后，调试者能验证 B 的回调写入本轮标记。回调未触发时，观察在期限内结束并报告最后一次读值。

### Scope Boundaries

不扫描整个临时目录或进程表。未知路径的全自动发现需要单独评估。保留 CLI 和资源的默认入口，不增加 CLI 参数。使用已有沙箱重载能力，不新增通用重载工具。禁止自动清缓存、自动重试 Lua 或给所有请求加固定等待。若稳定复现 MCP 特有的事件丢失，再单独定位调度问题。

---

## Planning Contract

### Key Technical Decisions

- KTD1. 在 `src/neovim/selection.rs` 保留原列表入口供 CLI 和资源使用。新增接受候选地址的内部入口，交给 `DiscoveryOptions.explicit`。列表继续应用项目过滤，单目标解析维持现有独立范围。沿用探测预算、沙箱排除与身份去重（R1, R2）。(session-settled: user-directed — chosen over global enumeration: keep probes scoped to known candidates)
- KTD2. 在 `HybridToolRouter` 根据静态工具 schema 的顶层 required 识别必填 ID，注册时提取一次。统一调整对外描述，在静态反序列化前处理字段缺失。动态工具沿用已有参数检查并同步提示。这样无需匹配 rmcp 的报错文本，也不会把条件必填误判为全局必填（R3）。
- KTD3. 仅在执行 Lua 的 API 错误分支提取提示。共用纯函数识别完整特征，给出稳定类型 `lua_module_load_failed`、建议及可可靠提取的模块名。普通错误在原 MCP data 对象中追加 hint，监控路径在终态 error 对象中追加 hint。保留已有 code、message、error_type 和截断预算，解析不确定时省略模块名（R4）。
- KTD4. 用每轮唯一标记和受限只读轮询判断完成。屏幕变化使用已有 `screen_wait`，受监控执行用 `execution_status` 取原结果。执行结束后仍独立检查插件状态，避免将 RPC 返回当作事件队列已清空（R5, R6）。

### High-Level Technical Design

**MCP 输入与范围**

| 调用 | 候选 | 项目范围 | 结果约束 |
| --- | --- | --- | --- |
| 默认列表 | 默认来源 | 当前 | 兼容旧调用 |
| 仅 all=true | 默认来源 | 全部 | 不扩大扫描目录 |
| 仅 targets | 默认及显式 | 当前 | 其他项目可被过滤 |
| targets 与 all=true | 默认及显式 | 全部 | 同一实例合并别名 |
| resolve_instance 指定 target | 单目标匹配 | 未指定项目时跨项目 | 仍须独立绑定 |

**发现与绑定**

```mermaid
flowchart TD
    A[list_instances] --> B[selection]
    B --> C[discovery]
    C --> D{Candidates}
    D -->|none| E[Address guidance]
    D -->|present| F[Probe and filter]
    F --> G[Merge identities and report completeness]
    G --> H[Agent verifies target]
    E --> H
    H --> I[resolve_instance]
    I --> J[connect with expected identity]
```

**路由与错误归属**

```mermaid
flowchart TD
    A[Allowed tool] --> B{Required ID absent}
    B -->|yes| C[Invalid params]
    B -->|no| D[Normal validation and dispatch]
    D --> E{Lua execution mode}
    E -->|direct| F[MCP error data]
    E -->|monitored| G[Terminal execution error]
    F -->|matching failure| H[Include hint]
    G -->|matching failure| H
```

**回调观察周期**

```mermaid
sequenceDiagram
    participant A as Agent
    participant N as Neovim
    A->>N: Trigger one edit with a fresh marker
    N-->>A: Return RPC result
    loop Until marker matches or deadline expires
        A->>N: Read callback state
        N-->>A: Last observed marker
    end
    A->>A: Report match or timeout
```

### System-Wide Impact

`src/main.rs` 与 `src/server/resources.rs` 共享列表结果，因此底层警告使用各入口都适用的措辞，MCP 专属示例放在工具描述中。客户端若自行拦截缺参，服务端无法改写那次错误，需单独验证公开 schema 和描述。动态工具保留插件原描述及按连接分发的方式。

---

## Implementation Units

### U1. List explicit socket candidates

- **Goal** 解决列表遗漏已知自定义地址和误导性提示。**Requirements** R1, R2。**Dependencies** 无。
- **Files** `src/server/tools.rs`、`src/neovim/selection.rs`、`src/neovim/discovery.rs`、`src/server/integration_tests.rs`、`docs/tools.md`、`skills/shared/connection-safety.md`、`skills/nvim-mcp/SKILL.md`。
- **Approach** 按 KTD1 接入请求。拒绝空白地址及错误类型。有效格式但不可达的地址按现有探测规则跳过，保留其他结果。无候选时替换旧警告。候选全部被过滤或探测失败时避免断言没有实例。保留 `complete=false` 的预算警告。
- **Patterns** 扩展 `list_instances_matches_cli_and_does_not_bind`。发现层单测检查排序与预算，MCP 集成测试证明真实身份和会话行为。
- **Test scenarios**
  1. Covers AE1. 隔离默认目录和 NVIM 环境变量，使用临时唯一 socket 复现，检查列表前后绑定不变和重启后的 expected 校验。
  2. 省略、空数组和重复地址分别验证默认结果、CLI 一致性和去重。两个地址指向同一进程时保留别名。
  3. 跨项目实例仅在 all 开启时列出。显式提供沙箱地址仍被排除。
  4. 混合有效与过期地址仍返回有效实例。预算耗尽保留已完成项。空白元素和非字符串触发参数错误。
- **Verification** 工具清单、实际调用与文档对照设计表一致，空列表能引导用户继续解析目标。

### U2. Guide connection selection

- **Goal** 减少首次工具调用时的缺参错误。**Requirements** R3。**Dependencies** 无。
- **Files** `src/server/hybrid_router.rs`、`src/server/tools.rs`、`src/server/integration_tests.rs`、`docs/tools.md`、`skills/shared/connection-operations.md`。
- **Approach** 按 KTD2 在工具组准入后提示使用已有绑定或经核验后从 connect 取得 ID。保留动态工具分发时剥离路由字段的逻辑。
- **Patterns** 对照动态工具 schema 注入和 `dispatch_dynamic_tool`。路由单测覆盖字段分类，真实 MCP 测试覆盖框架反序列化次序。
- **Test scenarios**
  1. Covers AE2. 通过 tools/list 检查 exec_lua 的描述和 required。只传 code 返回 invalid_params 和修正方法，无 Lua 副作用。
  2. 已有两个连接时显式 ID 只操作对应实例。未知 ID、错误类型和缺少 code 保持各自错误。
  3. 动态工具漏传 ID 收到同类提示。无此必填项的工具仍可调用，受限工具仍优先返回准入拒绝。
- **Verification** 从公开描述即可构造有效请求，重复列举不重复追加提示。

### U3. Explain Lua module load errors

- **Goal** 帮助定位前次加载失败。**Requirements** R4。**Dependencies** 无。
- **Files** `src/server/tools.rs`、`src/server/execution.rs`、`src/server/integration_tests.rs`、`docs/tools.md`、`skills/nvim-debug/SKILL.md`。
- **Approach** 按 KTD3 覆盖直接、带 timeout 的直接执行及受监控执行。优先建议找首次异常。不要把循环依赖判成已经确认的缓存错误。
- **Patterns** 对照 `NeovimError::Api` 和 `set_terminal`。单测固定错误样本，集成测试验证线上返回结构。
- **Test scenarios**
  1. Covers AE2. 隔离实例中用临时模块模拟初始化失败，保留首次异常。再次加载若触发特征错误则附提示。另用确定性错误样本断言两条返回路径。
  2. 监控调用直接完成或稍后查询同一 execution_id 均能读取相同提示，副作用计数证明没有重放。
  3. 普通语法错误、模块不存在、超时、转换失败及成功返回含相同文本的字符串均不带提示。截断和多字节文本不触发崩溃。
- **Verification** 原有成功 JSON、错误分类和执行生命周期保持兼容。

### U4. Verify reload and callback workflows

- **Goal** 验证已安装指引能支持连续调试。**Requirements** R1–R6。**Dependencies** U1、U2、U3。
- **Files** `skills/nvim-plugin-dev/SKILL.md`、`skills/nvim-debug/references/plugin-state.md`、`skills/shared/connection-safety.md`、`docs/tools.md`、`src/server/integration_tests.rs`、`src/skills/install.rs`。
- **Approach** 以已有 sandbox reload 和 KTD4 为基础。link 模式定向重载被测插件，copy 模式重建副本。解释 package.loaded、旧闭包、自动命令与定时器的区别。工作实例遵守原有授权和安全限制，重启示例仅面向可丢弃的专用实例。
- **Patterns** 参考 `skills/nvim-plugin-dev/templates/test_ui.lua` 的条件等待。安装测试验证文件与引用，真实实例验证执行效果。
- **Test scenarios**
  1. Covers AE3. 同一隔离实例先读 A，再改为 B，验证旧 require 的缓存及 reload 后的新结果。初始化依赖缺失时先修复依赖再干净重试。
  2. 在临时 buffer 注册 on_lines，调度写入本轮标记，跨调用观察成功。允许第一次读取已匹配，不要求复现竞态。
  3. 保留上一轮标记且禁用本轮回调，断言限时失败并输出最后观测值。清理监听器、窗口和 buffer。
  4. 全新安装与强制升级后分别按受影响 Skill 演练成功和失败路径，检查共享引用可用。
- **Verification** 无须额外 feedkeys 或固定睡眠来证明完成。记录实际事件、运行环境及仍无法复现的差异。

---

## Verification Contract

- 在 `nix develop .` 环境使用 `./scripts/run-test.sh -- --show-output` 覆盖真实 Neovim、路由、安装和既有回归测试。快速测试不能替代集成验收。
- 运行 `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings` 和 `pre-commit run --all-files`。
- 通过 CLI 在隔离目录安装并强制升级，核对 `src/skills/catalog.rs` 打包结果。若新增资产，同步目录清单与安装测试。复查所有引用共享连接说明的 Skills，特别是 nvim-context、nvim-config-fix 和 nvim-lsp-debug。
- 功能更新完成后按 AGENTS.md 使用 `cargo install --path . --force --locked` 重装，再以 `nvim-mcp skills install --dir "$HOME/.agents/skills" --force` 同步，覆盖用户实际安装的其他 Skills 目录。记录验证证据及阻塞项。

---

## Definition of Done

U1 通过 AE1，U2 与 U3 联合通过 AE2，U4 通过 AE3 和安装升级演练。旧客户端无需改参，原有绑定与权限边界保持不变。交付说明列出验证结果、未复现的时序差异及受影响的 Skills。清理临时实例、测试文件和废弃实现。
