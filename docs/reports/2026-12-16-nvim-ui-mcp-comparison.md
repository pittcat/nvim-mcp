# 三个 Neovim MCP 项目的交互能力对比

建议继续在当前 Rust 项目的 `debug_sandbox` 内做 UI 自动化。第一步修复中文文本和帧同步，第二步支持按屏幕内容等待、比较前后两帧。只有需要验证终端字体、颜色或 RPC 阻塞时的行为，才引入 PTY。现有工作实例的连接、审查和编辑流程保持不变。

## 比较范围

| 本地目录 | 版本 | 核心任务 |
| --- | --- | --- |
| 当前 nvim-mcp | 5695c30，Apache-2.0 | 在工作实例协作，在隔离进程中复现、诊断和测试插件 |
| [../nvim-ui-mcp](https://github.com/kjoonha/nvim-ui-mcp/tree/bc6759f) | bc6759f，TypeScript，MIT | 通过 8 个工具连续操作 Neovim 并观察渲染结果 |
| [../infjoker-nvim-mcp](https://github.com/InfJoker/nvim-mcp/tree/35d4910) | 35d4910，Python，MIT | 通过 13 个工具启动和检查配置，支持 PTY 和终端截图 |

当前仓库有并行开发中的未提交变更。比较以已提交功能为基准，当前项目实测使用工作区已有的 debug 二进制。未将开发中的资源订阅计入结论。

## 任务对照

| 任务 | 当前 Rust 项目 | kjoonha | InfJoker |
| --- | --- | --- | --- |
| 连接与生命周期 | 项目发现、多连接、重连，另有可复用的隔离实验 | 多会话，启动或附加，拒绝用 close 结束外部实例 | 单活动会话，自己启动，支持 headless、PTY、外部终端 |
| 驱动插件 | 实验步骤支持 keys、Lua、Ex、事件与断言 | 按键、Ex，逐次调用并观察 | 按键、Ex、Lua，RPC 受阻时可尝试 PTY 写入 |
| 看见界面 | screen 临时附加 UI，另有窗口、补全、extmark、状态栏等探针 | 持续接收 redraw，返回文本、模式、光标和浮窗几何信息 | PTY 输出经 pyte 和 Pillow 生成 PNG，另有 macOS 真实窗口截图 |
| 等待与比较 | wait 求值 Lua 条件，debug_snapshot 比较配置，screen 采样等待固定 80 ms | 文本出现或消失、重绘、屏幕变化、空闲，支持行差异 | 等待插件加载、排空终端输出，未提供屏幕文本差异工具 |
| 定位原因 | 追踪、组件健康检查、性能分析、插件二分、测试运行器 | 侧重验证可见结果 | 汇总启动消息、健康检查、lazy.nvim 状态和诊断 |
| 编辑协作 | 安全导航、上下文、Quickfix、审查标记、外部编辑同步 | 可操作工作 UI，缺少对应的专用协作工具 | 面向自己启动的实例 |

## 同一用例的实测

Linux，Neovim v0.13.0-dev-ac8459a，干净配置，50 列 10 行。把以下 Lua 放入当前项目的 clean 实验 lua 步骤，随后运行 screen 步骤。kjoonha 在 launch 后先 observe 建立基线，再用 command 执行相同代码，等待包含「浮窗OK」并读取差异。InfJoker 在 PTY 模式用 nvim_lua 执行后截图。

```lua
local a = vim.api
a.nvim_buf_set_lines(0, 0, -1, false, { "中文ABC" })
local b = a.nvim_create_buf(false, true)
a.nvim_buf_set_lines(b, 0, -1, false, { "浮窗OK" })
a.nvim_open_win(b, false, { relative = "editor", row = 2, col = 4, width = 12, height = 1, style = "minimal" })
return true
```

- 当前项目通过 stdio MCP 返回 `中 文 ABC` 和 `~   浮 窗 OK`。浮窗内容可见，返回的 notes 却称浮窗没有合成。直接按原文搜索会漏报。
- kjoonha 通过 stdio MCP 返回连续的中文，contains 命中。差异只有第 0、2、8 行，分别是正文、浮窗和状态栏。完整观察还返回浮窗位置和大小。
- InfJoker 直接调用 Python 工具函数生成了 PNG。本机中文显示为方框，底部出现 DSR 响应警告。停止时还观察到一次读取线程向 os.read 传入 None 的异常。该次结果与字体和运行环境有关，不能推断所有终端表现相同。

配套验证在两个外部仓库分别执行。kjoonha 的 `npm test` 通过 151/151，`npm run build` 成功。InfJoker 的 `uv run python tests/test_smoke.py --clean --headless` 等效虚拟环境命令通过 17/17，去掉 headless 的 PTY 测试通过 21/21。截图检查仅验证文件存在和大小。未测试 macOS 窗口捕获，未跑当前项目全量 Rust 测试。

## 建议的实现顺序

### 1. 让已有 screen 步骤可靠

- [replay.rs](../../src/server/debug/replay.rs) 的 build_screen_grid 把宽字符的空续格转换成空格。保留格子坐标，拼接文本时让续格贡献空字符串。修正浮窗说明，补上中英文混排、真实空格、浮窗和光标列的回归测试。
- 当前 grid_scroll 按整行搬移，忽略左右边界。逐个处理批量事件的所有参数组，增加垂直分屏滚动测试，确认另一侧内容不动。可参考 [事件处理器](https://github.com/kjoonha/nvim-ui-mcp/blob/bc6759f/src/ui/event-processor.ts) 和 [文本序列化](https://github.com/kjoonha/nvim-ui-mcp/blob/bc6759f/src/screen/serializer.ts)。
- 将固定睡眠换成有超时的 flush 等待。flush 表示一帧完成，异步插件是否就绪仍由目标文本或已有状态探针判断。即使超时也要释放临时 UI。

### 2. 让 Agent 能连续验证交互

先扩展实验步骤，保留已有 screen、wait 和配置快照语义。仅对主动开启 UI 的实验持续附加，首次按键前完成附加，以便覆盖依赖 UIEnter 的插件。避免自动附加工作实例，额外 UI 可能改变用户的窗口尺寸。

- 在 [Neovim 客户端](../../src/neovim/client.rs) 收到 redraw 时依序更新网格，在 flush 发布带帧号的完整结果。通用通知缓存有数量上限，长期依赖事后回放可能丢失增量。检测到缺帧就重建基线。
- 建议新增实验步骤 `screen_wait` 和 `screen_diff`。等待先检查当前帧，超时返回末帧摘要。差异接受显式基准帧号，返回变化行、模式、光标及尺寸。基准过期时要求重新观察。参考 [等待条件](https://github.com/kjoonha/nvim-ui-mcp/blob/bc6759f/src/session/wait.ts) 和 [差异算法](https://github.com/kjoonha/nvim-ui-mcp/blob/bc6759f/src/screen/diff.ts)。
- 用 [现有交互测试](../../src/server/debug/experiment_tests.rs) 验收。按键打开浮窗，等待中文出现，核验窗口位置，关闭后等待文本消失，再核验变化行。增加超时、重复销毁和两个实验互不干扰的场景。

### 3. 按需补充终端能力

优先复用现有健康检查、消息和插件探针生成一份排查摘要。会触发插件加载的操作仅放在已授权的实验中。确实需要终端截图时可先并用 InfJoker，评估后再决定是否引入可选后端。参考 [PTY 读写和回收](https://github.com/InfJoker/nvim-mcp/blob/35d4910/nvim_mcp/pty.py) 与 [截图实现](https://github.com/InfJoker/nvim-mcp/blob/35d4910/nvim_mcp/rendering.py)。RPC 超时后请求仍可能已生效，避免自动重复发送编辑按键。

如果未来需要给其他项目独立使用的通用终端测试框架，且要独立发布和维护多个终端适配器，再拆出独立项目。近期新增一个 MCP 服务会重复维护实验生命周期、配置授权和测试设施。
