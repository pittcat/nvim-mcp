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
    participant User as 用户 (tmux)
    participant MCP as nvim-mcp Server
    participant Nvim as Neovim (Project X)

    Note over User,Nvim: 启动阶段
    User->>MCP: cargo run -- --connect auto
    MCP->>MCP: 获取当前项目路径 (git root)
    MCP->>MCP: 扫描 /tmp/nvim-mcp.{project}.*.sock
    MCP->>Nvim: 通过 socket 建立 msgpack-rpc 连接
    Nvim-->>MCP: 返回 connection_id (BLAKE3 hash)

    Note over User,Nvim: 工具发现阶段
    MCP->>Nvim: 执行 Lua: discover_tools()
    Nvim-->>MCP: 返回动态工具定义
    MCP->>MCP: 注册到 HybridToolRouter

    Note over User,Nvim: 交互阶段
    User->>MCP: 调用工具 (如 read)
    MCP->>MCP: HybridRouter 路由到对应处理
    MCP->>Nvim: 发送 nvim 命令
    Nvim-->>MCP: 返回响应
    MCP-->>User: 返回格式化结果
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
// 核心代码: src/server/core.rs
format!("{temp_dir}/nvim-mcp.{escaped_project_path}.{pid}.sock")

// 实际示例:
// /tmp/nvim-mcp.%home%user%projects%myapp.12345.sock
// /tmp/nvim-mcp.%home%user%projects%myapp.12346.sock  ← 同项目多实例
// /tmp/nvim-mcp.%home%user%work%other.23456.sock      ← 不同项目
```

### 3.3 项目识别流程

```mermaid
flowchart TD
    A[MCP Server 启动] --> B{--connect 参数}
    B -->|auto| C[获取当前工作目录]
    B -->|manual| D[等待手动连接]
    B -->|socket路径| E[直接连接指定目标]

    C --> F[查找 git root]
    F -->|成功| G[使用 git root 作为项目标识]
    F -->|失败| H[使用当前目录作为标识]

    G --> I["扫描 /tmp/nvim-mcp.{project}.*.sock"]
    H --> I

    I --> J{找到匹配?}
    J -->|是| K[建立连接并返回 connection_id]
    J -->|否| L[继续运行，等待手动连接]
    K --> M[发现并注册 Lua 工具]

    style A fill:#e1f5ff
    style K fill:#d4edda
    style L fill:#fff3cd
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
        +Arc~DashMap~ nvim_clients
        +HybridToolRouter hybrid_router
        +Option~String~ connect_mode
        +generate_shorter_connection_id(target)
        +get_connection(id)
        +register_dynamic_tool(conn_id, tool)
    }

    class DashMap~K,V~ {
        +String connection_id
        +Box~dyn NeovimClientTrait~ client
    }

    class NeovimClient {
        +Arc~Mutex~Neovim~ nvim
        +Option~String~ target
        +connect_path(path)
        +execute_lua(code)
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

    NeovimMcpServer --> DashMap : manages
    DashMap --> NeovimClient : contains
    NeovimMcpServer --> HybridToolRouter : uses
    HybridToolRouter --> DynamicToolsStorage : owns
```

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

### 6.1 连接作用域资源

```mermaid
graph TD
    root["nvim://"]
    conn1["nvim:connection_id_a/"]
    conn2["nvim:connection_id_b/"]
    res1["buffer://42"]
    res4["buffer://15"]

    root --> conn1
    root --> conn2
    conn1 --> res1
    conn2 --> res4
```

### 6.2 URI 格式

```
┌────────────────────────────────────────────────────────────────────────────┐
│                          Resource URI Patterns                              │
├────────────────────────────────────────────────────────────────────────────┤
│                                                                            │
│  基础格式:  nvim:{connection_id}://{resource_type}/{identifier}            │
│                                                                            │
│  ┌─────────────────────────────────────────────────────────────────────┐  │
│  │ Connection 1 (abc123):                                              │  │
│  │   nvim:abc123://buffer/42        → Buffer 42 的内容                  │  │
│  └─────────────────────────────────────────────────────────────────────┘  │
│                                                                            │
│  ┌─────────────────────────────────────────────────────────────────────┐  │
│  │ Connection 2 (xyz789):                                              │  │
│  │   nvim:xyz789://buffer/15        → Buffer 15 的内容                  │  │
│  └─────────────────────────────────────────────────────────────────────┘  │
│                                                                            │
└────────────────────────────────────────────────────────────────────────────┘
```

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

- 连接表 `nvim_clients` 在所有服务会话间共享；每条记录是一个
  `ConnectionRecord`，把客户端、目标与代次作为整体原子替换；删除前核对
  代次，避免误删新连接。
- 追踪、快照、实验实例和 bisect 任务保存在每个会话私有的 `DebugSession`
  中；服务端登记各会话的弱引用，共享连接断开或替换时清除所有会话的追踪。
- `server_for_http_session()` 为新 HTTP 会话新建记录表；同一会话的克隆和
  恢复沿用原表。会话关闭（含 HTTP `DELETE`）时取消并回收后台任务与实验
  子进程。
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
