[English](./README.md) | 简体中文

# HarkDive

轻量、高速、高准确率、行为拟人化的 **原生 Rust 全桌面 Computer Use Agent**（支持 **macOS 与 Windows** 双平台），包含核心 CLI、常驻双热池守护服务、8 工具标准 MCP stdio Server、零前端构建 Tauri v2 悬浮指令窗（`HarkDiveOverlay`）以及 macOS Swift 菜单栏伴侣（`HarkDiveBar`）。

> **开箱即用下载（无需安装 Rust 编译环境）**：直接前往 [**GitHub Releases**](https://github.com/donnie0915/harkdive/releases/latest) 下载预编译安装包：
> - **macOS（Apple Silicon arm64）**：**`HarkDive-v0.4.0-macos-arm64.dmg`**（或 `.zip`）
> - **Windows（x64）**：**`HarkDive-v0.4.0-windows-x64.zip`**

## 核心特性

- **混合感知（Accessibility-First + SoM）**：
  - **macOS**：优先提取目标窗口 `AXUIElement` 控件树（自动唤醒 Chrome/Electron `AXEnhancedUserInterface`、BFS 广度优先穿透空容器、清洗零宽隐形字符、屏蔽后台同尺寸幽灵窗），并与 `screencapture` 截屏并行执行。
  - **Windows**：启动即启用 Per-Monitor DPI Awareness V2，通过原生 UI Automation（`IUIAutomation` / `ControlViewWalker`）提取控件树并映射为统一语义角色，与 Win32 GDI `BitBlt` 极速截屏并行执行。
  - 统一分配 `@e1, @e2...` 短编号（单窗 `320` 控件 / Prompt `260` 控件），按需编码 JPEG（富控件 `1280px / Q62`，低 AX 应用 `1344px / Q72`），并对低 AX 应用（`< 5` 个控件）或自绘菜单自动叠加极淡 `100..900` 坐标参考网格。
- **跨应用剪贴板感知、直达动作与工作台记忆**：
  - `focus_window` 内置中英文双向应用别名（如 `微信`/`WeChat`、`计算器`/`calc`/`Calculator`、`记事本`/`Notepad`、`文件资源管理器`/`Explorer`、`Chrome`/`Google Chrome`、`Edge`/`msedge`）。
  - 支持 `open_url`（仅放行 `http://`/`https://`）、`read_clipboard`（`Files > Image > Text > Empty` 优先级 + 版本号校验防盲粘贴旧内容）、`write_clipboard_image`（拦截内部观测路径）、`write_clipboard_files`（macOS `NSURL` / Windows `DROPFILES` UTF-16LE）、`find_recent_files`（默认 24 小时，带 `query` 未命中自动回溯 7 天）与跨步 `remember` 工作台记忆。
- **极速模式与拟人化安全中止**：
  - 极速模式（默认）下短 ASCII 单行文本直接输入（零剪贴板、零子进程），并智能封顶冗余 `wait`。
  - 拟人模式（`--human`）提供三次贝塞尔曲线轨迹、ease-in-out 变速、±1.5px 微抖动、目标框内高斯随机落点、自然打字/滚动节奏及剪贴板 RAII 恢复。
  - 每步检测物理鼠标抢动（>25px）或 `Esc` 按键，触发即刻安全中止（退出码 `5`）。
- **多模型、双后台热池与精确 Token 统计**：
  - 支持 OpenAI 兼容端点（含可选 `wire_api = "responses"`）、Anthropic Messages、Google Gemini，以及本机已登录的 **`AgyAcpPool`**（`agy acp`）、**`CodexAppServerPool`**（`codex app-server`）与 `claude`（`stream-json`，60s 缓存探测登录态）。
  - 全通道提取官方精确 `TokenUsage`（`input`/`output`/`cached`/`reasoning`/`total`），支持 `--effort <low|medium|high|xhigh>` 档位覆盖，简单任务 Fast-First 快启动、复杂或停滞任务自动升级主模型。
- **凭据与本地通信安全**：
  - 强烈建议使用 `api_key_env` 引用环境变量；敏感密钥在日志、报错、JSON 与 trace 中自动替换为 `[REDACTED]`。
  - 本地守护服务在 macOS 使用 **`0600` Unix Domain Socket**，在 Windows 仅绑定 **`127.0.0.1:0` 回环 TCP 并使用 32 字节随机 Token 鉴权**（元数据存放在 `%LOCALAPPDATA%\harkdive\daemon.json`）。

## 快速安装（预编译包）

### macOS（Apple Silicon，macOS 14+）

1. 前往 GitHub Releases 下载 **`HarkDive-v0.4.0-macos-arm64.dmg`**（或 `.zip`）。
2. 挂载或解压后在终端运行：
   ```bash
   bash "Install HarkDive.command"
   ```
   自动清除下载隔离属性、将 `HarkDive.app`、`HarkDiveOverlay.app`、`HarkDiveBar.app` 安装至 `/Applications`，启动后台常驻热服务并呼出悬浮指令窗。
3. 在 **系统设置 → 隐私与安全性** 中为 `HarkDive.app` 开启 **辅助功能（Accessibility）** 与 **屏幕录制（Screen Recording）** 权限。
4. 随时按 **`⌘⇧H`** 呼出/收起悬浮指令窗。

### Windows（x64，Windows 10/11）

1. 前往 GitHub Releases 下载 **`HarkDive-v0.4.0-windows-x64.zip`** 并解压。
2. 在解压目录打开 PowerShell 运行：
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\Install-HarkDive.ps1
   ```
   自动将 `harkdive.exe` 与 `harkdive-overlay.exe` 安装至 `%LOCALAPPDATA%\Programs\HarkDive`、幂等加入用户 `PATH`、初始化 `%APPDATA%\harkdive\config.toml`、启动回环热服务并呼出悬浮指令窗。
3. 随时按 **`Ctrl+Shift+H`** 呼出/收起悬浮指令窗。

> 双平台安装完成后均可执行以下只读命令自检：
> ```bash
> harkdive doctor --json
> ```

## 配置说明

初始化默认配置文件（Unix 自动设为 `0600` 权限）：

```bash
harkdive config init
```

默认配置路径：
- **macOS / Linux**：`~/.config/harkdive/config.toml`
- **Windows**：`%APPDATA%\harkdive\config.toml`
- 支持通过 `--config <path>` 或环境变量 `HARKDIVE_CONFIG` 覆盖。

```toml
default_provider = "agy_helium"
# 如需启用 Codex 双档快慢路由，可取消下方注释：
# default_provider = "codex"
# fast_provider = "codex_fast"

human_mode = false
idle_threshold_secs = 0.0
max_steps = 20
frame_diff_threshold = 1.5
frame_settle_max_ms = 900
frame_settle_interval_ms = 100

[providers.agy_helium]
kind = "agy_cli"
model = "gemini-helium-medium"
timeout_secs = 90

[providers.codex]
kind = "codex_cli"
reasoning_effort = "medium"
service_tier = "fast"
timeout_secs = 120

[providers.openai_fast]
kind = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
model = "gpt-4o-mini"
# wire_api = "responses"
timeout_secs = 60

[providers.anthropic]
kind = "anthropic"
base_url = "https://api.anthropic.com"
api_key_env = "ANTHROPIC_API_KEY"
model = "claude-sonnet-4-20250514"
timeout_secs = 60

[providers.gemini]
kind = "gemini"
base_url = "https://generativelanguage.googleapis.com"
api_key_env = "GEMINI_API_KEY"
model = "gemini-2.5-flash"
timeout_secs = 60
```

## 常用命令

```bash
# 1. 环境与权限诊断
harkdive doctor --json

# 2. 只读列出当前可见窗口与坐标（不占桌面锁）
harkdive windows --json

# 3. 只读动态列出可用多模态模型分组及思考等级
harkdive models --json

# 4. 提取控件树并保存原始截图 / SoM 标注图
harkdive snapshot --app Chrome --save-image win.jpg --som som.jpg --json

# 5. 零模型确定性执行动作批（--dry-run 跳过真实鼠键）
harkdive exec --dry-run --json '[{"type":"open_app","name":"Calculator"},{"type":"wait","ms":200}]'

# 6. 运行完整闭环任务并流式输出 NDJSON 进度
harkdive run --task "打开计算器并计算 123+456" --effort medium --max-steps 10 --stream --json

# 7. 常驻热启动守护服务管理
harkdive daemon status --json
harkdive daemon start
harkdive daemon restart
harkdive daemon cancel --json
harkdive daemon logs -n 50
harkdive daemon stop

# 8. 启动纯 Rust 原生 MCP stdio Server
harkdive mcp
```

## MCP 接入示例（8 个标准工具）

可在 Codex / Claude Code / Cursor 中接入：

```json
{
  "mcpServers": {
    "harkdive": {
      "command": "harkdive",
      "args": ["mcp"]
    }
  }
}
```

暴露工具：
- `desktop_doctor`：诊断权限、锁屏、空闲时间与模型就绪状态
- `desktop_windows`：只读列出可见窗口与坐标（不占桌面锁）
- `desktop_models`：只读列出可用多模态模型分组与支持的思考等级
- `desktop_status`：查询守护服务、实时步数、累计 Token 与双热池状态
- `desktop_cancel`：急停当前运行中的任务
- `desktop_snapshot`：提取 AX/UIA 控件树与可选 base64 SoM 截图
- `desktop_exec`：确定性执行动作批（含 `open_url`、`write_clipboard_files`）
- `desktop_run`：运行闭环任务（支持覆盖 `model` / `effort`，返回精确 `total_usage`）

## 悬浮指令窗（HarkDiveOverlay）

基于 **Rust + Tauri v2 + 纯静态 HTML/CSS/JS**（零 Node.js / npm / Vite 依赖）：
- 全局快捷键：macOS **`⌘⇧H`** / Windows **`Ctrl+Shift+H`** 一键呼出或收起；
- 执行中自动收缩为右下角圆角胶囊条，实时显示步数、思考摘要、累计 Token 与耗时，支持一键「停止」；
- 原生支持**拖拽本地文件**与 **`⌘V` / `Ctrl+V` 粘贴截图或文件**、记住展开态拖拽位置、分组模型与思考等级智能联动、历史指令面板、活跃窗口 `<datalist>`、一键打开本次留痕目录及内置 `⚙` 设置面板。

## 从源码构建

前置依赖：Rust 1.80+（macOS 需 Xcode Command Line Tools，Windows 需 MSVC Build Tools）。

```bash
# 运行单元测试
cargo test
cargo test --manifest-path desktop/src-tauri/Cargo.toml

# 编译核心 CLI（release）
cargo build --release

# 编译 Tauri v2 悬浮窗（release）
cargo build --release --manifest-path desktop/src-tauri/Cargo.toml

# macOS：一键构建、匿名签名三包并安装
bash scripts/install.sh
```

## 统一退出码

| 退出码 | 含义 |
| --- | --- |
| `0` | 成功（`Done` / 诊断或 dry-run 完成） |
| `1` | 一般失败 / 参数或 Provider 错误 |
| `2` | 缺少必需系统权限（macOS 辅助功能 / 屏幕录制） |
| `3` | 当前锁屏或不在控制台会话 |
| `4` | 用户键鼠活跃（未达到 `--idle` 阈值） |
| `5` | 窗口断言失败或检测到物理接管 / `Esc` 安全中止 |

## 项目结构

```text
src/
├── main.rs            # clap CLI 入口（doctor/windows/models/snapshot/exec/run/serve/daemon/mcp）
├── lib.rs             # 核心库导出
├── platform.rs        # 跨平台原生后端统一出口（macOS / Windows）
├── config.rs          # TOML 配置、环境变量覆盖、0600 权限与密钥脱敏
├── daemon.rs          # Unix 0600 Socket / Windows 127.0.0.1:0 TCP + 随机 Token 守护服务
├── mcp.rs             # 纯 Rust 原生 MCP stdio Server（8 个标准工具）
├── models_catalog.rs  # 动态模型目录聚合
├── types.rs           # 公共数据结构（Action / Observation / RunResult / TokenUsage 等）
├── macos/             # macOS AX/CoreGraphics/CGEvent/screencapture 与跨平台纯算法
├── windows/           # Windows UIA/Win32 GDI/SendInput/剪贴板原生实现
├── provider/          # OpenAI/Anthropic/Gemini/Codex app-server/AGY ACP/本地 CLI 适配器
└── agent/             # 确定性执行器与混合感知闭环

desktop/
├── src-tauri/         # 独立 Tauri v2 子 crate（全局快捷键、系统托盘、跨平台路径）
└── ui/                # 纯静态零构建前端（index.html / style.css / app.js）
menubar/
└── HarkDiveBar.swift  # 原生 Swift/AppKit 菜单栏伴侣（macOS）
scripts/
├── build_app.sh       # 构建并签名 HarkDive.app（macOS）
├── build_desktop.sh   # 构建并签名 HarkDiveOverlay.app（macOS）
├── build_menubar.sh   # 构建并签名 HarkDiveBar.app（macOS）
├── install.sh         # macOS 一键安装脚本
├── install.ps1        # Windows PowerShell 一键安装脚本
└── harkdive-wrapper.sh
.github/workflows/
└── release.yml        # GitHub Actions 双平台（Windows x64 + macOS arm64）自动构建发版
```

## 开源协议

基于 [MIT License](./LICENSE) 开源发布。
