# HarkDive

轻量、高速、高准确率、行为拟人化的 **原生 Rust 全桌面 Computer Use Agent**（核心 CLI + 常驻双热池守护服务 + 8 工具标准 MCP Server + Tauri v2 悬浮指令窗 `HarkDiveOverlay.app` + Swift 菜单栏伴侣 `HarkDiveBar.app`）。

> **开箱即用下载（无需安装 Rust 编译环境）**：直接前往 [**GitHub Releases**](https://github.com/donnie0915/harkdive/releases/latest) 下载预编译的 **`HarkDive-v0.3.0-macos-arm64.dmg`**（或 `.zip`），挂载/解压后在终端运行 `bash "Install HarkDive.command"`（或右键 → 打开）即可自动清除下载隔离属性、安装至 `/Applications`、启用后台常驻热服务并呼出 `⌘⇧H` 悬浮指令窗。

- **混合感知（AX-First + SoM）**：优先提取目标窗口的 Accessibility 控件树（自动唤醒 Chrome/Electron `AXEnhancedUserInterface`、仅抓取主窗口及严格位于其前方的浮层/弹窗/Sheet 彻底屏蔽后台同尺寸 Chrome 窗口等幽灵控件、过滤无标签巨型空框、BFS 广度优先穿透空容器、清洗零宽隐形字符，对 `AXStaticText` / `AXTextArea` 放宽至 240 字符保留长文本，单窗配额 `320` 控件 / Prompt `260` 控件）并分配 `@e1, @e2...` 短编号；存在同进程弹窗/右键菜单/Sheet 时自动用 `screencapture -R` 联合截屏；**截屏与 AX 树提取并行执行**，闭环推理按需单次编码 JPEG（AX 控件 ≥ 5 个时 `1280px / JPEG 62`，低 AX 应用 `1344px / JPEG 72`），并对低 AX 应用（`< 5` 个控件）或自绘右键菜单自动叠加极淡的 `100..900` 坐标参考网格。指定 `--app` 且窗口尚未打开/不在前台时，会在首轮调用模型前自动零模型预激活。
- **跨应用剪贴板感知、直达动作与工作台记忆**：支持按标题精准切窗（`focus_window`，按最大主窗面积置顶并含 `iterm2 <-> iTerm` / `chrome <-> Google Chrome` / `微信 <-> WeChat` 等中英文别名；未命中目标时自动中止同批后续动作防误发）、网页直达（`open_url`，仅放行 `http://`/`https://`）、只读剪贴板快照与防盲粘贴校验（`read_clipboard`，按 `Files > Image > Text > Empty` 优先级自动无损落盘 `.png` 至 `~/.cache/harkdive/clips` 并核对 `changeCount`）、原生写图/写文件贴入（`write_clipboard_image` 拦截内部 `.user_uploaded/` 观测图路径，`write_clipboard_files` 通过 JXA 写入 `NSURL` 文件对象配合 `Cmd+V` 一键回发）、近期文件发现（`find_recent_files`，默认 24 小时 / `1440` 分钟窗口，最高支持 7 天；带非空 `query` 关键词未命中时自动放宽至 7 天补扫，并自动忽略数据库/日志与 `.app`）以及跨步工作台记忆（`remember` + `SessionMemory`），`StepRecord.action_results` 同步留痕每步动作真实反馈。
- **极速模式与拟人化操作安全中止**：极速模式（默认）支持纯 ASCII 短单行直打（零剪贴板、零子进程）、冗余 `wait` 智能封顶（贴图 650ms 保留，下载/原地等加载 `<=1200ms`，普通过渡 `<=250ms` / 末尾 `<=150ms`）；拟人模式保留三次贝塞尔曲线轨迹 + ease-in-out + ±1.5px 微抖动 + 目标框内高斯随机落点 + 中文剪贴板 RAII 备份/粘贴/恢复；每步检测用户物理鼠标抢动（>25px）或 `Esc` 键按下，命中立刻安全中止（退出码 `5`）。
- **多模型、双后台热引擎与全通道精确 Token 统计**：支持任意 OpenAI 兼容端点（含可选 `wire_api = "responses"` 走 `/v1/responses`）、Anthropic Messages、Google Gemini，以及本机已登录的 **`AgyAcpPool` 常驻 `agy acp` 热连接池** + **`CodexAppServerPool` 常驻 `codex app-server` 热连接池** + `claude`（单轮 `stream-json`，60s TTL 精确探测登录态）账号；全通道提取官方精确 `TokenUsage`（`input`/`output`/`cached`/`reasoning`/`total`），支持 `--effort <low|medium|high|xhigh>` 档位覆盖与运行中实时累计。简单单步任务走 Fast-First 乐观快启动，跨应用/多素材采集/深度回溯复杂任务自动直达高智商主模型（`complex_task_primary`），解析失败或连续两轮画面停滞自动升级回主模型。
- **凭据安全**：优先使用 `api_key_env` 引用环境变量；所有日志、错误消息、JSON 输出与 trace 文件自动将敏感密钥替换为 `[REDACTED]`。

## 环境要求

- macOS 14+（Apple Silicon arm64，已在 macOS 26.1 验证）
- Rust 1.80+（本机已验证 `rustc 1.100.1`）

## 构建与一键安装

```bash
# 编译与单元测试
cargo test

# 一键构建签名 HarkDive.app + HarkDiveBar.app、软链 ~/.local/bin/harkdive 并安装开机常驻热服务
bash scripts/install.sh

# 需要使用自有 Apple 证书跨机器分发时，可指定证书与公证 profile
HARKDIVE_SIGN_IDENTITY="Developer ID Application: ..." NOTARY_PROFILE="your-profile" bash scripts/install.sh --notarize

# 仅单独打包并签名 dist/HarkDive.app
bash scripts/build_app.sh
```

默认使用本地匿名 ad-hoc 签名（`-`），无需 Apple 开发者证书即可直接构建运行。如拥有自有 Apple Developer ID 证书，可通过环境变量启用正式签名与公证：

```bash
# 使用自有证书签名并提交 Apple 公证
HARKDIVE_SIGN_IDENTITY="Developer ID Application: ..." NOTARIZE=1 NOTARY_PROFILE="your-notary-profile" bash scripts/build_app.sh

# 默认本地匿名 ad-hoc 签名（-）
bash scripts/build_app.sh
```

## 系统授权（首次使用）

将 `dist/HarkDive.app` 加入以下两项系统权限（**系统设置 → 隐私与安全性**）：

1. **辅助功能（Accessibility）**：勾选 `HarkDive.app`
2. **屏幕录制（Screen Recording）**：勾选 `HarkDive.app`

完成后通过 wrapper 运行诊断，确认 `ready: true`：

```bash
bash scripts/harkdive-wrapper.sh doctor --json
```

## 配置说明

初始化配置文件（默认路径 `~/.config/harkdive/config.toml`，权限自动设为 `0600`）：

```bash
./target/release/harkdive config init
```

也支持通过 `--config <path>` 或环境变量 `HARKDIVE_CONFIG` 指定独立配置文件。

### 配置示例

```toml
default_provider = "agy_helium"
# 默认使用双后台常驻热池中的 Antigravity Gemini Helium（~2.4s 极速直出，无需额外 fast_provider）
# 如需切换至 Codex 常驻热池双档路由，可取消下方注释并将 default_provider 设为 "codex"
# fast_provider = "codex_fast"

human_mode = true
# 默认 0.0 便于终端手动运行开箱即用；无人值守后台守护/定时任务建议显式传 --idle 20
idle_threshold_secs = 0.0
max_steps = 20
frame_diff_threshold = 1.5
frame_settle_max_ms = 900
frame_settle_interval_ms = 100

# 本机已登录 Codex CLI 账号（默认启用 --json 流式早停与极速无干扰参数）
[providers.codex]
kind = "codex_cli"
reasoning_effort = "medium"
service_tier = "fast"
timeout_secs = 120

[providers.codex_fast]
kind = "codex_cli"
reasoning_effort = "none"
service_tier = "fast"
timeout_secs = 90

# 本机已登录 Claude CLI 账号（单轮 stream-json 内联图片，零工具初始化与磁盘写图）
[providers.claude]
kind = "claude_cli"
model = "sonnet"
reasoning_effort = "low"
timeout_secs = 120

[providers.claude_fast]
kind = "claude_cli"
model = "haiku"
reasoning_effort = "low"
timeout_secs = 60

# 本机 Antigravity CLI 账号（gemini-helium-medium 已含档位，勿再传冲突 reasoning_effort）
[providers.agy_helium]
kind = "agy_cli"
model = "gemini-helium-medium"
timeout_secs = 90

[providers.agy_neon]
kind = "agy_cli"
model = "gemini-4-neon-low"
timeout_secs = 120

# 任意 OpenAI 兼容端点（官方 / 中转站 / Ollama / vLLM；设为 wire_api = "responses" 可走 /v1/responses）
[providers.openai_fast]
kind = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
model = "gpt-4o-mini"
# wire_api = "responses"
timeout_secs = 60

# Anthropic Messages API
[providers.anthropic]
kind = "anthropic"
base_url = "https://api.anthropic.com"
api_key_env = "ANTHROPIC_API_KEY"
model = "claude-sonnet-4-20250514"
timeout_secs = 60

# Google Gemini API
[providers.gemini]
kind = "gemini"
base_url = "https://generativelanguage.googleapis.com"
api_key_env = "GEMINI_API_KEY"
model = "gemini-2.5-flash"
timeout_secs = 60
```

> **安全提示**：不要将真实 API Key 提交到版本库或日志中，强烈建议只填写 `api_key_env`。

## 常用命令

```bash
# 1. 环境与权限诊断
bash scripts/harkdive-wrapper.sh doctor --json

# 2. 提取目标窗口 AX 控件树并保存截图 / SoM 标注图
bash scripts/harkdive-wrapper.sh snapshot --app Finder --save-image /tmp/win.jpg --som /tmp/som.jpg --json

# 3. 零模型确定性执行动作批（--dry-run 不发送真实鼠键）
./target/release/harkdive exec --dry-run --json '[{"type":"open_app","name":"Calculator"},{"type":"wait","ms":200}]'

# 4. 执行完整闭环任务（推荐先加 --dry-run 验证规划；支持 --effort 覆盖思考等级，加 --stream 输出 NDJSON 实时进度）
bash scripts/harkdive-wrapper.sh run \
  --task "打开计算器并计算 123+456" \
  --provider agy_helium \
  --effort medium \
  --max-steps 10 \
  --save-trace /tmp/harkdive-trace \
  --stream \
  --json

# 5. 常驻热启动守护服务运维（start / stop / restart / status / logs / cancel）
harkdive daemon status --json
harkdive daemon start
harkdive daemon cancel --json
harkdive daemon restart
harkdive daemon logs -n 50

# 6. 启动纯 Rust 原生 MCP stdio Server（直连已授权 daemon）
harkdive mcp

# 7. 只读列出当前桌面可见应用与窗口标题（不占桌面锁，毫秒级返回）
harkdive windows --json

# 8. 只读动态列出本机可用多模态模型分组及支持的思考等级（不占桌面锁，毫秒级返回）
harkdive models --json
```

## MCP 接入示例（Codex / Claude Code / Cursor）

```json
{
  "mcpServers": {
    "harkdive": {
      "command": "/Users/<your-username>/.local/bin/harkdive",
      "args": ["mcp"]
    }
  }
}
```

暴露 **8 个**标准工具：`desktop_doctor`、`desktop_windows`（只读列出活跃应用与窗口坐标，不占桌面锁）、`desktop_models`（只读动态列出可用多模态模型分组、就绪状态与支持思考等级，不占桌面锁）、`desktop_status`（查询守护服务、运行中实时累计 Token 与双后台热引擎状态）、`desktop_cancel`（紧急中止当前任务）、`desktop_snapshot`（支持 `include_image: true` 返回带 SoM 标注框的 JPEG base64）、`desktop_exec`（含 `open_url` / `write_clipboard_files`）、`desktop_run`（支持 `model` / `effort` 覆盖并返回精确 `total_usage`）。

## 菜单栏伴侣（HarkDiveBar）

轻量原生 Swift / AppKit 菜单栏状态与一键急停伴侣（每 1.5s 轮询 `harkdive daemon status --json`，展示 Gemini/Codex 双后台引擎就绪状态、运行中步数与实时 Token、一键停止、显示悬浮指令窗、打开执行记录/配置文件/日志；支持 `NOTARIZE=1` 可选公证）：

```bash
# 构建并签名 dist/HarkDiveBar.app（本地调试可加 HARKDIVE_SIGN_IDENTITY="-"）
bash scripts/build_menubar.sh
open dist/HarkDiveBar.app
```

## 悬浮指令窗（HarkDiveOverlay，跨 macOS + Windows）

基于 **Rust + Tauri v2 + 纯静态零前端构建**（无 Node.js / npm / Vite 依赖）的跨平台无边框毛玻璃悬浮指令窗：
- 全局快捷键 `CmdOrCtrl+Shift+H` 一键呼出/收起并自动聚焦输入框；
- 系统托盘左键显隐，右键支持停止当前任务、重启后台服务、打开执行记录、打开配置文件、查看运行日志与退出；
- **执行中自动防遮挡收窄**：任务运行时收缩为屏幕右下角干净无灰边圆角胶囊条，避开顶部菜单栏与浏览器标签页，实时展示 `第 N 步 · 当前思考摘要 · 实时累计 Token · 计时` 与红色「停止」按钮；完成后自动展开结果（含实际执行模型名、精确 Token 与缓存命中汇总及悬停明细、可折叠「步骤」时间线）与「重填」、「留痕」（一键打开本次 `run-*` 截图与 JSON 目录）及一键复制按钮；
- **顺手体验、执行留痕与设置面板**：自动持久化执行模式、所选模型、思考等级（`localStorage`）与**展开态窗口拖拽位置**（任务结束自动恢复用户位置并防止底边越界）；输入框原生支持**拖拽任意本地文件**与 **`Cmd+V` 粘贴截图/Finder 文件**（优先提取真实本地路径，芯片条区分 `🖼`/`📄` 预览与移除，自动防止 WebView 被拖入文件导航）；工具栏提供**分组模型下拉 + 思考等级（低/中/高/超高）智能联动下拉**（动态汇总 Antigravity 账号、Codex 账号缓存与 `config.toml` 自定义 API，自动按模型支持档位裁剪/平滑对齐，未就绪模型发送前秒级友好拦截）；标题栏新增「历史」快捷指令面板（支持回填、单条删除与清空）；目标应用输入框关联 `<datalist>` 下拉快选当前活跃桌面应用；非 `dry-run` 任务默认自动保存 Trace 至 `~/.cache/harkdive/traces`（Windows 为 `%LOCALAPPDATA%/harkdive/traces`）并轮转保留最近 10 次；标题栏内置极简 `⚙` 设置面板，集中展示辅助功能/屏幕录制权限状态、Gemini Helium/Codex 后台双热引擎就绪状态、登录自动启动开关（跨 macOS LaunchAgent / Windows 注册表，附带 `--autostart` 静默驻留托盘）、打开配置文件（`config.toml`）、一键打开「执行记录」与重启后台服务；
- 完整中文 IME 选词保护（`isComposing || keyCode === 229`）、`Enter` 发送 / `Shift+Enter` 换行 / `Esc` 空闲隐藏或运行中急停、`↑`/`↓` 历史指令、极速/拟人模式切换与动态模型下拉。

```bash
# 构建并签名 dist/HarkDiveOverlay.app（本地调试可加 HARKDIVE_SIGN_IDENTITY="-"）
bash scripts/build_desktop.sh
open dist/HarkDiveOverlay.app
```

## 统一退出码

| 退出码 | 含义 |
| --- | --- |
| `0` | 成功（`Done` / 诊断或 dry-run 完成） |
| `1` | 一般失败 / 模型或参数错误 |
| `2` | 缺少必需系统权限（Accessibility / Screen Recording） |
| `3` | 当前锁屏或不在控制台会话 |
| `4` | 用户键鼠正在活跃（未达到 `--idle` 阈值） |
| `5` | 窗口断言失败（`assert_window` 不匹配）或检测到用户物理接管（动鼠标 / 按 `Esc`）安全中止 |

## 项目结构

```text
src/
├── main.rs            # clap CLI 入口，支持 serve / mcp / daemon / --client-only / --out / --exit-file
├── lib.rs             # 核心库导出
├── config.rs          # TOML 配置加载、环境变量覆盖、0600 初始化与脱敏
├── daemon.rs          # 本地 0600 Unix Socket 守护服务与极速客户端（125 不可用回退）
├── mcp.rs             # 纯 Rust 原生 MCP stdio Server（JSON-RPC 2.0 NDJSON）
├── models_catalog.rs  # 动态模型目录聚合（AGY 缓存 + Codex models_cache.json + config.toml）
├── types.rs           # Action / Observation / RunResult / ExitCode / DoctorReport / DaemonStatusReport
├── macos/
│   ├── sys.rs         # CoreFoundation / CoreGraphics / ApplicationServices 最小 FFI
│   ├── state.rs       # 权限、锁屏、空闲时间、窗口列表与主窗口识别（跳过无标题窄右键菜单）
│   ├── ax.rs          # AXUIElement 提取、@eN 编号、长文本分级截断、精准切窗与窗口标题断言
│   ├── clipboard.rs   # JXA 只读剪贴板快照（Files/Image/Text 落盘）与近期文件发现
│   ├── screen.rs      # screencapture、缩放压缩、纯像素 SoM 标注与 MAD 帧差
│   ├── human.rs       # 贝塞尔曲线、ease-in-out、高斯落点、打字/滚动节奏
│   └── input.rs       # CGEvent 鼠键、中文剪贴板备份粘贴恢复、物理中断检测
├── provider/
│   ├── mod.rs              # ModelProvider trait、Prompt 构建、JSON 提取与 Fast-First 路由
│   ├── codex_app_server.rs # 常驻 codex app-server 热连接池与 WarmCodexProvider
│   ├── agy_acp.rs          # 常驻 agy acp 热连接池与 WarmAgyAcpProvider（内联 JPEG base64、每 5 轮自动会话轮换、精确 Token 解析）
│   ├── openai.rs           # OpenAI 兼容 Chat Completions & Responses API
│   ├── anthropic.rs        # Anthropic Messages API
│   ├── gemini.rs           # Google Gemini generateContent API
│   └── local_cli.rs        # 本机 codex (--json 早停) / claude (stream-json) / agy 适配器
└── agent/
    ├── executor.rs    # 确定性动作批执行器
    └── loop_runner.rs # 混合感知闭环（支持 dry-run、熔断、取消与 trace 落盘）

desktop/
├── src-tauri/         # 独立隔离的 Tauri v2 子 crate（含全局快捷键、系统托盘与跨平台定位）
└── ui/                # 纯静态零构建前端（index.html / style.css / app.js）
menubar/
└── HarkDiveBar.swift  # 原生 Swift / AppKit 菜单栏状态与一键急停伴侣
scripts/
├── build_app.sh       # 构建并签名 dist/HarkDive.app
├── build_desktop.sh   # 编译并签名 dist/HarkDiveOverlay.app
├── build_menubar.sh   # 编译并签名 dist/HarkDiveBar.app
├── install.sh         # 一键构建、签名、安装 CLI 与 launchd（支持 --no-overlay / --no-menubar / --no-daemon）
└── harkdive-wrapper.sh # 热 Socket 优先 + serve/mcp/daemon 直通 + 125 回退
```
