# nvim-mcp 架构详解

## 1. 项目概述

nvim-mcp 是一个基于 Rust 的 MCP (Model Context Protocol) 服务器，作为 AI 助手与 Neovim 编辑器之间的桥梁。

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                              MCP Client (Claude)                            │
│                              claude "analyze @nvim-connections://"         │
└────────────────────────────────┬────────────────────────────────────────────┘
                                 │
                                 │ MCP Protocol (stdio / HTTP)
                                 │
┌────────────────────────────────▼────────────────────────────────────────────┐
│                           nvim-mcp Server (Rust)                            │
│  ┌─────────────────────┐  ┌─────────────────────┐  ┌─────────────────────┐  │
│  │   Static Tools      │  │   Hybrid Router     │  │  Dynamic Tools      │  │
│  │   (内置工具)         │  │   (tool routing)    │  │  (Lua-discovered)   │  │
│  └─────────────────────┘  └─────────────────────┘  └─────────────────────┘  │
│  ┌─────────────────────┐  ┌─────────────────────┐  ┌─────────────────────┐  │
│  │   Connection Mgr    │  │   Resources         │  │  Auto Discovery     │  │
│  │   (DashMap)         │  │   (connections)     │  │  (socket scanning)  │  │
│  └─────────────────────┘  └─────────────────────┘  └─────────────────────┘  │
└────────────────────────────────┬────────────────────────────────────────────┘
                                 │
                                 │ msgpack-rpc (nvim-rs)
                                 │
┌────────────────────────────────▼────────────────────────────────────────────┐
│                              Neovim Instances                               │
│  ┌──────────────────┐  ┌──────────────────┐  ┌──────────────────┐          │
│  │  Project A/tmux  │  │  Project B/tmux  │  │  Project C/tmux  │          │
│  │  /tmp/nvim-mcp.  │  │  /tmp/nvim-mcp.  │  │  /tmp/nvim-mcp.  │          │
│  │  project-a.*.sock│  │  project-b.*.sock│  │  project-c.*.sock│          │
│  └──────────────────┘  └──────────────────┘  └──────────────────┘          │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## 2. 核心架构流程

### 2.1 连接建立流程

```mermaid
sequenceDiagram
    participant User as 用户 / Agent
    participant Srv as nvim-mcp (CLI 或 MCP)
    participant Disc as Discovery
    participant Nvim as Neovim 实例

    Note over User,Disc: 发现与选择
    User->>Srv: instances list / resolve_instance
    Srv->>Disc: 插件 Socket + 原生 Socket + $NVIM + 显式地址
    Disc->>Nvim: 限时只读探测（存活 + 工作区归属）
    Nvim-->>Disc: PID / cwd / git root / Buffer 摘要（或超时）
    Disc-->>Srv: 候选列表（身份、代次、存活、归属）
    Srv-->>User: 候选；歧义时返回候选而不是猜测

    Note over User,Nvim: 连接
    User->>Srv: connect / connect_tcp（可带 expected 身份）
    Srv->>Nvim: 校验身份后建立 msgpack-rpc
    Nvim-->>Srv: connection_id + generation
    Srv-->>User: 绑定结果（会话内有效）

    Note over User,Nvim: 执行
    User->>Srv: navigate / read（expected buffer/path/changedtick）
    Srv->>Srv: 固定客户端与代次，锁外不按 ID 重查
    Srv->>Nvim: 同一次目标端调用内校验后执行
    Nvim-->>Srv: 结果 或 context_changed
    Srv-->>User: 结果 / 重新选择 / 重新读取提示
```

---

## 3. tmux 多 Session 识别机制详解

### 3.1 问题场景

```
┌────────────────────────────────────────────────────────────────┐
│                        tmux Session                             │
│  ┌─────────────┐  ┌─────────────┐  ┌─────────────┐              │
│  │   Window 1  │  │   Window 2  │  │   Window 3  │              │
│  │   (project-a)│  │   (project-b)│  │   (project-a)│              │
│  │             │  │             │  │             │              │
│  │  Neovim #1  │  │  Neovim #2  │  │  Neovim #3  │              │
│  │  ~/proj-a   │  │  ~/proj-b   │  │  ~/proj-a   │              │
│  │             │  │             │  │             │              │
│  │ Socket:     │  │ Socket:     │  │ Socket:     │              │
│  │ nvm-mcp.p-a │  │ nvm-mcp.p-b │  │ nvm-mcp.p-a │              │
│  │ .1234.sock  │  │ .5678.sock  │  │ .9999.sock  │              │
│  └─────────────┘  └─────────────┘  └─────────────┘              │
└────────────────────────────────────────────────────────────────┘
                          │
                          │ MCP Server 启动目录决定识别范围
                          ▼
```

### 3.2 Socket 文件命名规则

```rust
// 插件入口: lua/nvim-mcp/init.lua
// {temp_dir}/nvim-mcp.{escaped_project_path}.{pid}.sock

// 实际示例:
// /tmp/nvim-mcp.%home%user%projects%myapp.12345.sock
// /tmp/nvim-mcp.%home%user%projects%myapp.12346.sock  ← 同项目多实例
// /tmp/nvim-mcp.%home%user%work%other.23456.sock      ← 不同项目
```

解析时按末尾数字段拆出 PID，并把转义根作为整体比较，不把项目路径拼进
glob。百分号转义存在碰撞，命中后用实时 cwd 与 git root 复核归属。

### 3.3 项目识别流程

```mermaid
flowchart TD
    A[nvim-mcp 启动或 instances 查询] --> B{来源}
    B -->|插件 Socket| C[按 PID 与转义根筛选]
    B -->|原生 Socket| D[扫描受信任的运行目录]
    B -->|$NVIM / 显式地址| E[直接作为候选]
    B -->|sandbox / NVIM_MCP_DISABLE| X[排除]

    C --> F[限时最小探测]
    D --> F
    E --> F
    F --> G{探测结果}
    G -->|可确认归属| H[候选：PID/cwd/git root]
    G -->|超时| I[保留并标记 unresponsive]
    G -->|确认死亡| J[从列表剔除，不删除文件]
    H --> K[resolve / inspect 后 connect]
    I --> K
    K --> L[发现并注册 Lua 工具]
```

---

## 4. 组件架构图

### 4.1 静态 vs 动态工具对比

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                         Hybrid Tool Router                                  │
├───────────────────────────────┬─────────────────────────────────────────────┤
│      Static Tools (Rust)      │         Dynamic Tools (Lua)                 │
├───────────────────────────────┼─────────────────────────────────────────────┤
│                               │                                             │
│  ┌─────────────────────┐      │    ┌─────────────────────────────────────┐  │
│  │ Connection Mgmt     │      │    │ Connection 1 Tools                  │  │
│  │ ─────────────────── │      │    │ ┌──────────┐ ┌──────────┐          │  │
│  │ • get_targets       │      │    │ │ format() │ │ lint()   │          │  │
│  │ • connect           │      │    │ └──────────┘ └──────────┘          │  │
│  │ • connect_tcp       │      │    └─────────────────────────────────────┘  │
│  │ • disconnect        │      │                                             │
│  └─────────────────────┘      │    ┌─────────────────────────────────────┐  │
│                               │    │ Connection 2 Tools                  │  │
│  ┌─────────────────────┐      │    │ ┌──────────┐ ┌──────────┐          │  │
│  │ Navigation          │      │    │ │ test()   │ │ build()  │          │  │
│  │ ─────────────────── │      │    │ └──────────┘ └──────────┘          │  │
│  │ • navigate          │      │    └─────────────────────────────────────┘  │
│  │ • cursor_position   │      │                                             │
│  │ • list_buffers      │      │    ┌─────────────────────────────────────┐  │
│  └─────────────────────┘      │    │ Connection 3 Tools                  │  │
│                               │    │ ┌──────────┐ ┌──────────┐          │  │
│  ┌─────────────────────┐      │    │ │ deploy() │ │ debug()  │          │  │
│  │ Buffer/Document     │      │  {                                          │
│  │ ─────────────────── │      │    "connection_id": "conn_abc123",          │
│  │ • read              │      │    "other_params": ...                      │
│  └─────────────────────┘      │                                             │
│                               │                                             │
│  编译时确定，所有连接共享      │  运行时从 Neovim Lua 发现                    │
│                               │                                             │
└───────────────────────────────┴─────────────────────────────────────────────┘
```

### 4.2 连接管理数据结构

```mermaid
classDiagram
    class NeovimMcpServer {
        +DashMap~String, ConnectionRecord~ nvim_clients
        +HybridToolRouter hybrid_router
        +Arc~DebugSession~ debug_session
        +Option~ConnectMode~ connect_mode
        +Option~SessionStartup~ startup
        +install_client_with_identity(id, client, identity)
        +connection_snapshot(id) Option
        +get_connection_pinned(id) PinnedConnection
        +remove_connection_if(id, generation)
    }

    class ConnectionRecord {
        +String target
        +SharedNeovimClient client
        +InstanceIdentity identity
        +u64 generation
        +ProbeState liveness
    }

    class ConnectionSnapshot {
        +String connection_id
        +String target
        +SharedNeovimClient client
        +InstanceIdentity identity
        +u64 generation
    }

    class PinnedConnection {
        +String connection_id
        +SharedNeovimClient client
        +u64 generation
    }

    class InstanceIdentity {
        +u32 pid
        +PathBuf cwd
        +Option~PathBuf~ project_root
        +String address
    }

    class InstanceCandidate {
        +String target
        +InstanceIdentity identity
        +Liveness liveness
        +Source source
    }

    class SessionStartup {
        +Vec~StartupTarget~ targets
        +Mutex gate
        +AtomicBool attempted
    }

    class HybridToolRouter {
        +ToolRouter static_router
        +DynamicToolsStorage dynamic_tools
        +call_tool(name, params)
        +list_tools()
    }

    class DynamicToolsStorage {
        +DashMap~String, ConnectionToolMap~ tools
        +String tool_name
        +String connection_id
    }

    NeovimMcpServer --> ConnectionRecord : owns
    ConnectionRecord --> InstanceIdentity : carries
    NeovimMcpServer ..> ConnectionSnapshot : produces
    NeovimMcpServer ..> PinnedConnection : pins per call
    NeovimMcpServer --> HybridToolRouter : uses
    NeovimMcpServer --> SessionStartup : per HTTP session
    HybridToolRouter --> DynamicToolsStorage : owns
```

代次（`generation`）与客户端、身份作为一条记录原子替换；读取方拿到
`PinnedConnection` 后在调用前复核代次，避免“查找与调用之间被重连替换”。

---

## 5. 错误处理层级

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                            Error Hierarchy                                  │
├─────────────────────────────────────────────────────────────────────────────┤
│                                                                             │
│  ┌─────────────────────────────────────────────────────────────────────┐   │
│  │                    ServerError (Top Level)                           │   │
│  │  ┌─────────────────────────────────────────────────────────────┐    │   │
│  │  │  MCP Protocol Error (rmcp::ErrorData)                        │    │   │
│  │  │  • invalid_request()  ← NeovimError::Connection              │    │   │
│  │  │  • internal_error()   ← NeovimError::Api                     │    │   │
│  │  └─────────────────────────────────────────────────────────────┘    │   │
│  └─────────────────────────────────────────────────────────────────────┘   │
│                                     ▲                                       │
│                                     │ From trait impl                        │
│  ┌─────────────────────────────────────────────────────────────────────┐   │
│  │                    NeovimError (Domain Specific)                     │   │
│  │  ┌─────────────┐  ┌─────────────────────────────┐                 │   │
│  │  │ Connection  │  │            Api               │                 │   │
│  │  │ ─────────── │  │ ─────────────────────────── │                 │   │
│  │  │ • Connect   │  │ • Nvim API call failed      │                 │   │
│  │  │ • Timeout   │  │ • Unexpected response       │                 │   │
│  │  │ • NotFound  │  │ • Serialization error       │                 │   │
│  │  └─────────────┘  └─────────────────────────────┘                 │   │
│  └─────────────────────────────────────────────────────────────────────┘   │
│                                     ▲                                       │
│                                     │ Conversion                            │
│  ┌─────────────────────────────────────────────────────────────────────┐   │
│  │                    External Errors                                   │   │
│  │  ┌─────────────┐  ┌─────────────┐  ┌─────────────┐  ┌─────────────┐ │   │
│  │  │   std::io   │  │  nvim-rs    │  │   serde     │  │    rmpv     │ │   │
│  │  │   Error     │  │   Error     │  │   Error     │  │   Error     │ │   │
│  │  └─────────────┘  └─────────────┘  └─────────────┘  └─────────────┘ │   │
│  └─────────────────────────────────────────────────────────────────────┘   │
│                                                                             │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## 6. 资源 URI 系统

### 6.1 全局资源

| URI | 内容 | 作用域 |
| --- | --- | --- |
| `nvim-instances://` | 发现的实例候选：PID、cwd、项目根、地址、存活与来源 | 会话 |
| `nvim-connections://` | 已建立的连接：`connection_id`、目标、身份、代次与状态 | 会话 |
| `nvim-tools://` | 已连接实例的动态工具定义 | 会话 |
| `nvim-tools://{connection_id}` | 单个连接的工具定义 | 会话 |

资源按会话隔离：HTTP 会话各自持有连接表、资源和工具视图；一个会话的
手动绑定不会被另一个会话继承。列表资源只读，不隐式建立连接。

### 6.2 URI 格式

```
nvim-instances://             → 候选实例列表
nvim-connections://           → 当前会话的连接列表
nvim-tools://                 → 所有已连接实例的工具
nvim-tools://{connection_id}  → 指定连接的工具
```

旧文档中的 `nvim:{connection_id}://buffer/{id}` 形式不再作为资源入口；
Buffer 内容通过 `read` 工具按 `connection_id` 与 `buffer_id` 读取。

---

## 7. 启动模式对比

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                        Connection Modes                                     │
├───────────────────┬───────────────────┬─────────────────────────────────────┤
│      auto         │      manual       │           specific                  │
├───────────────────┼───────────────────┼─────────────────────────────────────┤
│                   │                   │                                     │
│ ┌─────────────┐   │ ┌─────────────┐   │  ┌─────────────────────────────┐   │
│ │ 扫描项目    │   │ │ 不自动连接  │   │  │ cargo run --                │   │
│ │ 所有 Neovim │   │ │             │   │  │   --connect 127.0.0.1:6666  │   │
│ │ socket      │   │ │ 用户手动    │   │  │                             │   │
│ └─────────────┘   │ │ 调用工具    │   │  │ 或:                         │   │
│                   │ │ 建立连接    │   │  │ --connect /tmp/nvim.sock    │   │
│ ┌─────────────┐   │ │             │   │  │                             │   │
│ │ 自动连接    │   │ │ get_targets │   │  │ 直接连接到                  │   │
│ │ 所有匹配    │   │ │ → connect   │   │  │ 指定地址                    │   │
│ │ 实例        │   │ │             │   │  │                             │   │
│ └─────────────┘   │ └─────────────┘   │  └─────────────────────────────┘   │
│                   │                   │                                     │
│ 适用场景:         │ 适用场景:         │  适用场景:                          │
│ • 单一项目        │ • 需要精确控制    │  • 远程 Neovim                      │
│ • 开发工作流      │ • 跨项目操作      │  • 特定实例                         │
│                   │                   │                                     │
└───────────────────┴───────────────────┴─────────────────────────────────────┘
```

---

## 8. 依赖关系图

```mermaid
graph TB
    subgraph "Transport Layer"
        T1[stdio]
        T2[HTTP Server]
    end

    subgraph "MCP Protocol (rmcp)"
        MCP1[RoleServer]
        MCP2[Tool Router]
        MCP3[Resource Handler]
    end

    subgraph "nvim-mcp Core"
        CORE1[NeovimMcpServer]
        CORE2[HybridToolRouter]
        CORE3[Connection Manager]
    end

    subgraph "Neovim Integration"
        NEO1[nvim-rs]
        NEO2[NeovimClient]
    end

    subgraph "External Services"
        EXT1[Neovim Instance 1]
        EXT2[Neovim Instance 2]
    end

    T1 --> MCP1
    T2 --> MCP1
    MCP1 --> MCP2
    MCP1 --> MCP3
    MCP2 --> CORE1
    MCP3 --> CORE1
    CORE1 --> CORE2
    CORE1 --> CORE3
    CORE2 --> NEO2
    CORE3 --> NEO2
    NEO2 --> NEO1
    NEO1 --> EXT1
    NEO1 --> EXT2
```

---

## 9. 关键设计决策

### 9.1 为什么选择 BLAKE3 生成 connection_id?

```rust
// src/server/core.rs
pub fn generate_shorter_connection_id(&self, target: &str) -> String {
    let full_hash = b3sum(target);  // BLAKE3 hash
    let id_length = 7;               // 取前 7 字符

    // 碰撞检测: 如果冲突，尝试 hash 的其他位置
    for start in 0..=(full_hash.len().saturating_sub(id_length)) {
        let candidate = &full_hash[start..start + id_length];
        // 检查是否已存在且目标不同
        if let Some(existing) = self.nvim_clients.get(candidate) {
            if existing.target() == target {
                return candidate.to_string();  // 同一目标，复用 ID
            }
            continue;  // 不同目标，继续查找
        }
        return candidate.to_string();
    }
    full_hash  // 回退到完整 hash
}
```

**优点**:
- 确定性: 同一目标总是生成相同 ID，支持连接复用
- 简短: 7 字符便于用户输入和显示
- 安全: BLAKE3 抗碰撞，确保不同目标不会冲突

### 9.2 为什么使用 DashMap?

```rust
pub nvim_clients: Arc<DashMap<String, Box<dyn NeovimClientTrait + Send>>>
```

| 特性 | HashMap + Mutex | DashMap |
|------|----------------|---------|
| 并发读取 | 串行 | 并行分片 |
| 锁粒度 | 整个 map | 单个 bucket |
| 适合场景 | 低并发 | 高并发、多连接 |

### 9.3 为什么分离 Static 和 Dynamic 工具?

```
┌────────────────────────────────────────────────────────────────┐
│                    Tool Separation                             │
├──────────────────────────┬─────────────────────────────────────┤
│      Static Tools        │         Dynamic Tools               │
├──────────────────────────┼─────────────────────────────────────┤
│ 编译期确定               │ 运行期发现                          │
│ 类型安全 (Rust)          │ 灵活性 (Lua)                        │
│ 跨连接共享               │ 连接隔离                            │
│ 性能最优                 │ 用户可扩展                          │
│                          │                                     │
│ 核心功能:                │ 项目特定:                           │
│ - Buffer 操作            │ - 自定义 format                     │
│ - 连接管理               │ - 项目 build 命令                   │
│                          │ - 测试运行                          │
└──────────────────────────┴─────────────────────────────────────┘
```

---

## 10. 使用示例: tmux 多项目工作流

```bash
# ============ Terminal 1: Project A ============
cd ~/projects/web-app
nvim src/main.ts
# 自动生成 socket: /tmp/nvim-mcp.%home%user%projects%web-app.12345.sock

# ============ Terminal 2: Project B ============
cd ~/projects/api-server
nvim src/server.rs
# 自动生成 socket: /tmp/nvim-mcp.%home%user%projects%api-server.67890.sock

# ============ Terminal 3: MCP Server ============
# 场景 1: 在 Project A 目录启动 → 只连接 web-app 的 Neovim
cd ~/projects/web-app
cargo run -- --connect auto
# 输出: INFO Auto-connected to 1 project instances

# 场景 2: 在 Project B 目录启动 → 只连接 api-server 的 Neovim
cd ~/projects/api-server
cargo run -- --connect auto

# 场景 3: 手动跨项目操作
cargo run -- --connect manual
# 然后通过 get_targets 查看所有可用连接
# 再调用 connect 连接特定目标
```

---

## 11. 诊断子系统（`src/server/debug/`）

`debug_*` 入口用于查明哪条配置生效、插件为何异常，并在独立实例中复现故障。
所有入口共用同一证据信封：`target`、`collected_at`、`data`、`warnings`、
`page`。记录带 `source`（`observed` / `inferred` / `unknown`）和依据
`basis`；Lua 探针先投影字段，Rust 按每页 50 条、上限 200 条分页，并对
完整编码后的信封（含外层字段、警告与快照差异）统一限制为 64 KiB，超出
时整条删除或截断字段并附带截断标记与警告。

### KTD3 连接可共享，记录归会话

- 连接表 `nvim_clients` 按会话隔离；每条记录是一个 `ConnectionRecord`，把
  客户端、目标、身份与代次作为整体原子替换；删除前核对代次，避免误删新
  连接。只读探测在锁外执行并限时，超时保留记录并标记，确认死亡才剔除。
- 追踪、快照、实验实例和 bisect 任务保存在每个会话私有的 `DebugSession`
  中；连接断开或替换时清除该会话的追踪。
- `server_for_http_session()` 为新 HTTP 会话新建记录表；模板只携带启动
  目标的描述（地址与捕获身份），会话首次访问时复核身份后重连，绝不把
  模板或其它会话的实时句柄直接继承给新会话。同一会话的克隆和恢复沿用
  原表。会话关闭（含 HTTP `DELETE`）时取消并回收后台任务与实验子进程。
- 句柄记录创建时的代次，同址重连后旧句柄失效。
- 调试工具跨 await 只持有可克隆的客户端句柄（`Arc<dyn NeovimClientTrait>`）。

### KTD4 追踪留在 Neovim，快照留在 Rust

- 追踪是 Neovim 内的限时观察组和定时器；只接受有效事件名，单条事件载荷
  截断。`stop` 冻结记录并启动独立的保留定时器（默认 60 秒），到期后释放；
  活动追踪到期会移除监听器与数据。断开或替换连接时清理关联追踪。
- 快照保存规范化后的数据于会话内存，并记录采集起止时间；源连接断开后
  仍可比较。空闲 15 分钟过期，每会话合计 16 MiB（预算包含标签等全部保留
  数据），超额拒绝。过期追踪与已关闭实验记录有最终删除期限。
- 配对键为规范文件路径、作用域和定义标识；重复项按多重集处理；未命名
  缓冲区与被截断的分区归入 `uncomparable`，不报告虚假删除。

### KTD5 实验由 Rust 持有子进程

- 每个实验实例使用私有目录（工作目录、XDG 目录、RPC 套接字），不进入
  普通连接发现。实现使用私有 Unix 套接字监听而非嵌入式 RPC 通道，以便
  直接复用现有 nvim-rs 连接与超时逻辑；隔离仍由私有目录和随机套接字保证。
- 可执行文件固定为 `nvim`；清除继承的 `NVIM`、`NVIM_LISTEN_ADDRESS`、
  `NVIM_APPNAME`；设置 `NVIM_MCP_DISABLE=1`，本项目插件不会在实验中启动
  自己的 RPC 服务。
- 只清理本服务创建的子进程和私有目录，不使用调用方传入的 PID 或路径；
  销毁期间子进程句柄保持所有权，取消销毁不会遗留进程。
- `user_config`、`custom`、`bisect` 模式执行调用方提供的配置，需显式
  `confirm_trusted`，且确认绑定到计划摘要（入口、插件与依赖清单）；Bisect
  或健康检查改变配置时需重新确认。复制目标使用服务端生成的目录 ID 并校验
  位于私有根目录内；运行时路径通过结构化环境变量传递，不拼接 Ex 命令。
- 回放步骤允许任意 Lua 与 Ex 命令，权限与副作用在工具说明中明确；`open`
  步骤只接受实验私有目录内的文件。

### KTD6 只在实验进程插桩

- 回调计时与 LuaJIT 采样通过 `--cmd luafile instrument.lua` 在配置加载前
  安装，只存在于复现进程；生产实例只看现有信息。
- 已有钩子冲突时跳过并报告。

### 可信环境限制

- 临时实例执行受信任配置，仍有当前用户的系统权限。复制的配置可能自行
  下载、写绝对路径或注册自己的 MCP 服务，复制目录无法阻止这些副作用。
- 既有任意 Lua 执行能力要求所有客户端可信；新增调试入口不改变这一点。
- 不自动修改用户配置，不联网安装插件，不保留常驻全量日志；消息与 LSP
  日志只在请求时返回。

---

## 12. 多实例管理与会话隔离

### 12.1 发现来源

候选来自四条路径，统一进入同一轮限时探测：

| 来源 | 说明 |
| --- | --- |
| `explicit` | 调用方给出的地址（`--connect`、`--listen`） |
| `environment` | `$NVIM` 指向的原生地址 |
| `plugin` | 插件在项目目录生成的 `nvim-mcp.{escaped}.{pid}.sock` |
| `native` | 当前用户运行目录中的原生 Socket（优先 `XDG_RUNTIME_DIR`，其次 `TMPDIR`/`/tmp`） |

探测规则：并发上限 8，单目标 2 秒，整轮 5 秒；超预算时返回已确认结果并
附不完整警告。探测只读，不加载插件、不切换窗口、不删除文件。无法确认
属主的 Socket、链接和普通文件被跳过。`NVIM_MCP_DISABLE` 与沙箱私有路径
一律排除。

### 12.2 身份与工作区

每个实例由 `InstanceIdentity` 描述：PID、实时 cwd、地址与可用的项目根。
项目根取自实例的全局 cwd 的 git 根，不是仓库时回退到规范化目录。窗口
局部目录、当前文件与项目根分列，不互相冒充。用户给出子目录时按路径组件
筛选，避免前缀误匹配。

### 12.3 绑定与恢复

- 连接以 `connection_id` 为键；每条记录携带代次。替换时先验证新通道，
  再原子提交，失败保留旧通道。
- 旧 ID 或旧代次返回 `stale_connection`，附恢复提示；调用方需重新选择，
  不能从历史对话恢复裸 ID。
- 自动模式只为原绑定做有限退避恢复；手动模式要求显式 `reconnect`。
  主动断开、会话结束或证据不足时停止恢复。
- HTTP 会话首次访问时按模板中的启动目标重连并复核身份，同地址的新进程
  不会被当作原实例继承。

### 12.4 执行边界

`navigate`、`read`、任意 Lua、动态工具与跟踪都走会话绑定检查：

- 一次调用内取出 `PinnedConnection`（客户端 + 代次），调用前复核代次；
  禁止“按 ID 再查另一条通道”。
- 依赖当前文件的调用可带 `expected`（`buffer_id`、`path`、可选
  `changedtick`），在目标端同一次 Lua 调用中校验后执行。
- 失败语义分离：歧义返回候选，身份变化返回重新选择，上下文漂移返回
  `context_changed` 与 `suggested_action: re-read`。
- 动态工具调用先从参数中剥离服务端保留字段，再按插件原 schema 校验。

### 12.5 CLI 与 MCP 一致性

`nvim-mcp instances list|inspect|status|watch|resolve` 与 MCP 的
`list_instances`、`inspect_instance`、`connection_status`、
`resolve_instance` 使用同一发现与选择实现，输出相同的进程集合。CLI
不启动 stdio 服务，也不隐式注册连接。`watch` 先输出快照，随后每行一个
事件（新增、离开、上下文变化、恢复）。
