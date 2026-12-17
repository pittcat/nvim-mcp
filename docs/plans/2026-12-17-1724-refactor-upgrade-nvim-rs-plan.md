---
title: "nvim-rs 0.10.0 Upgrade - Plan"
type: refactor
date: 2026-12-17
deepened: 2026-12-17
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# nvim-rs 0.10.0 Upgrade - Plan

## Goal Capsule

- **Objective** 维护者能使用最新稳定版 RPC 客户端构建并发布 nvim-mcp，现有 Agent 仍能可靠连接、执行操作和观察界面。
- **Means** 按 KTD1 升级依赖，在 KTD2 的客户端边界内适配。
- **Authority** 外部行为以 R1–R4 为准，工程约束遵循 `AGENTS.md`。上游接口变化不能放宽兼容性。
- **Delivery** 独立单 PR，实施者完成 U1–U3 和验证，维护者决定合并与发布。与 Memory 无先后依赖。
- **Stop** 若必须提高 Rust 下限、改变 MCP 合约或失去通知顺序保证，暂停合并并列出证据和可选方案。

---

## Product Contract

### Summary

升级 Neovim RPC 依赖，保留现有连接方式、工具调用和 UI 观察行为。

### Problem Frame

`Cargo.toml` 的 0.9.2 兼容范围不会自动跨到 0.10，`Cargo.lock` 也锁在 0.9.2。新版本改动了 Handler 和待响应请求的管理方式。仅验证编译无法发现掉线后调用悬挂或界面事件乱序。

### Requirements

**构建**

- R1. 升级至规划时最新稳定版 `nvim-rs 0.10.0`，保留 Tokio 和 Rust 1.88.0 支持。

**运行**

- R2. 保留本地 socket、TCP、多连接、断开和重连行为，错误继续使用现有机器可读分类。
- R3. 同连接通知按接收顺序交付，UI 在 flush 后发布完整帧。
- R4. 现有 CLI、MCP 工具与资源、权限、超时语义和 Skills 使用方式保持兼容。

### Scope Boundaries

不升级无关依赖，不改传输架构，不引入 SQLite。没有证据表明需要额外的应用层请求队列，只有顺序或取消回归才能触发重新评估。

---

## Planning Contract

### Key Technical Decisions

- KTD1. **定向更新锁文件**。[上游依赖声明](https://docs.rs/crate/nvim-rs/0.10.0)要求 Tokio ≥1.52.3、tokio-util ≥0.7.18、rmp ≥0.8.15，当前分别锁定 1.49.0、0.7.16、0.8.14。rmpv 1.3.1 已满足。保留 `use_tokio`，已有直接依赖范围能满足时只调整解析结果。`flake.nix` 读取同一锁文件。
- KTD2. **只适配上游 Handler 实现**。[Handler 源码](https://docs.rs/crate/nvim-rs/0.10.0/source/src/rpc/handler.rs)改为返回可发送的 Future。优先移除 `NeovimHandler<T>` 实现上的 `async_trait` 宏并保留原生异步方法。项目自身 `NeovimClientTrait` 继续使用宏以支持动态分派。
- KTD3. **保持通知接收路径串行**。[上游消息循环](https://docs.rs/crate/nvim-rs/0.10.0/source/src/neovim.rs)仍逐条等待通知。沿用 `src/neovim/client.rs` 的分流和 `src/neovim/ui/stream.rs` 的消费方式。禁止在通知回调内等待新的 RPC。
- KTD4. **按行为校验错误**。对照 `src/neovim/error.rs` 的 `is_channel_closed` 和 `src/neovim/connection.rs` 的循环退出处理。上游错误文案不作断言依据。超时后远端可能仍在执行，禁止自动重放有副作用的操作。

### High-Level Technical Design

通知路径与失败路径分别验证，避免把任务调度顺序当成协议顺序。

```mermaid
flowchart TB
  RPC[nvim-rs] --> H[NeovimHandler]
  H --> E[EventTracker]
  H --> N[NotificationTracker]
  N --> R[RedrawTracker]
  R --> G[Grid]
  G -->|flush| F[Frame]
```

```mermaid
sequenceDiagram
  participant C as Client
  participant N as Neovim
  C->>N: RPC A
  C->>N: RPC B
  N--xC: EOF
  Note over C: Both pending calls finish with errors
  C->>N: New connection
  N-->>C: Fresh response
```

### Risks and Dependencies

新锁文件可能引入高于最低 Rust 版本的间接依赖。执行时分别核对基线与升级后的依赖树，优先选择兼容版本。回退时一起恢复清单、锁文件和适配层，保留能在旧版通过的行为测试。

---

## Implementation Units

### U1. Characterize RPC behavior

**目标与依赖** 覆盖 R2–R4，无前置。先在旧版记录基线，区分已有问题和升级回归。

**文件** `src/neovim/integration_tests.rs`、`src/neovim/ui/stream.rs`、`src/neovim/ui/grid.rs`。真实进程覆盖掉线，网格单测覆盖事件合并，后者无法证明传输顺序。

**做法** 复用 `test_tcp_connection_lifecycle` 和现有 redraw 夹具。用同步信号确认调用已发出，设置有限等待，避免依赖固定睡眠。

1. 并发发送带不同标记的请求，每个调用只获得自己的结果。
2. 两个请求待响应时关闭对端，两个等待者均结束，另一连接仍能完成请求。
3. 同一通道先后推送两组局部更新和 flush，断言帧内最终字符与顺序一致。
4. 延迟有副作用的 Lua 调用直到本地超时，观察远端计数至多增加一次。

**验收** 保存旧版各场景结果和已有失败，升级后能原样复跑。

### U2. Upgrade the client adapter

**目标与依赖** 覆盖 R1–R3，依赖 U1。

**文件** `Cargo.toml`、`Cargo.lock`、`src/neovim/client.rs`、`src/neovim/connection.rs`、`src/neovim/error.rs`、`src/neovim/integration_tests.rs`。错误分类单测不能替代真实 EOF 验证。

**做法** 按 KTD1–KTD4 依次核查依赖解析、Handler、UI attach 和关闭路径。只在签名或行为确实变化的位置修改适配。

1. 用最低 Rust 版本和项目固定工具链分别构建，确认使用单一目标版 nvim-rs。
2. 无效 Lua 返回 `api_error`，断开的通道返回 `connection_lost`，限时调用返回 `timeout`。
3. 重跑 U1，循环关闭后重新连接，新请求不接收旧响应。
4. 通过已连接通道从 Neovim 发起反向 RPC，确认 `handle_request` 对 `ping` 返回 `pong`，对未知方法仍返回 Nil。该场景与通知分别覆盖 KTD2 的两个方法。

**验收** 锁文件每项变化可追溯至本次升级，所有目标编译通过，U1 无新增失败。

### U3. Verify the shipped MCP surface

**目标与依赖** 覆盖 R2–R4，依赖 U2。

**文件** `src/server/integration_tests.rs`、`src/server/tools.rs`、`src/server/debug/integration_tests.rs`、`src/server/debug/experiment_tests.rs`。MCP 测试观察客户端结果，底层队列由 U1 覆盖。

**做法** 复用服务器集成夹具和静态工具文档检查，补齐缺失的端到端断言。对照 `skills/shared/connection-safety.md` 和 `skills/shared/ui-automation.md`。

1. 经 socket 和 TCP 连接真实 Neovim，读取已知缓冲区，分别断开并重连。
2. 在两个目标间切换，使其中一个失效，确认请求不会落到另一个目标上。
3. 执行 UI attach、局部重绘、flush、detach，确认订阅结束且无残留消费者。
4. 比较升级前后的工具名、输入 schema、资源和出错分类，检查动态工具注册仍可使用。

**验收** 面向 Agent 的差异为零。若出现差异，按停止条件处理。

---

## Verification Contract

在 `nix develop .` 环境执行 `cargo build --locked`、`./scripts/run-test.sh -- --show-output`、`cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings` 和 `pre-commit run --all-files`。另用 Rust 1.88.0 核验锁定构建。跳过集成测试的结果只作定位。

Skills 不直接依赖 Rust crate。每轮复核 R4，若对外行为一致，无需改动或重新打包 Skill。若需调整工作流，先解决兼容性偏差，再核对受影响的 Skill、共享引用及隔离安装和升级后的成功与失败路径。

---

## Definition of Done

U1 有前后可比的记录，U2 通过两套构建，U3 证明外部行为兼容。提交验证环境、依赖变化说明和受阻检查，移除临时探针及无关锁文件变化。缺少真实 Neovim 回归证据时不宣称兼容性已验证。
