[English](./README.md) | 简体中文

# HarkDive

一个类似 **Skydive** 交互体验的轻量级 **AI 电脑操作助手**，同时支持 **macOS 与 Windows**。

随时呼出桌面悬浮输入框，用大白话告诉它要做什么（也支持命令行和 MCP 接入），HarkDive 就能看懂当前屏幕，帮你点击界面、批量填表，或在不同软件之间搬运文字、截图和文件。

## 核心特点

- **桌面悬浮输入框**：随时按 `⌘⇧H`（macOS）或 `Ctrl+Shift+H`（Windows）呼出悬浮窗，支持直接粘贴截图或拖入文件，执行时自动收窄不挡视线。
- **看得准、点得稳**：结合系统原生控件识别与屏幕视觉截图，准确识别按钮、输入框与弹窗。
- **极速 / 拟人随时切，动鼠标即停**：日常干活走极速模式；需要自然轨迹时一键切拟人模式。执行途中只要晃动物理鼠标或按 `Esc` 键就会立即安全停下。
- **零门槛复用现有模型**：自动识别本机已登录的 `codex`、`claude`、`agy` 命令行账号，也支持接入任意 OpenAI、Anthropic 或 Gemini API Key。
- **内置 MCP 服务**：通过 `harkdive mcp` 一行配置接入 Claude Code、Codex 或 Cursor，让编程助手也能帮你查看和操作桌面应用。

## 下载与安装

直接前往 [**GitHub Releases**](https://github.com/donnie0915/harkdive/releases/latest) 下载对应系统的预编译安装包（无需安装 Rust 编译环境）：

### macOS（Apple Silicon，macOS 14+）

1. 下载 **`HarkDive-v0.4.0-macos-arm64.dmg`**（或 `.zip`）。
2. 打开 `.dmg`（或解压 `.zip`），在终端运行内置的一键安装脚本：
   ```bash
   bash "Install HarkDive.command"
   ```
3. 首次使用前往 **系统设置 → 隐私与安全性**，为 `HarkDive.app` 开启 **辅助功能** 与 **屏幕录制** 权限。
4. 按 **`⌘⇧H`** 呼出悬浮输入框即可使用。

### Windows（x64，Windows 10 / 11）

1. 下载 **`HarkDive-v0.4.0-windows-x64.zip`** 并解压。
2. 在解压目录运行 PowerShell 一键安装脚本：
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\Install-HarkDive.ps1
   ```
3. 按 **`Ctrl+Shift+H`** 呼出悬浮输入框即可使用。

## 快速上手

### 1. 悬浮窗操作
按 **`⌘⇧H`**（macOS）或 **`Ctrl+Shift+H`**（Windows）呼出输入框，输入任务（例如：*“打开计算器算一下 123+456”* 或 *“把刚下载表格里的数据填进当前网页表单”*），回车即可执行。

### 2. 命令行操作
```bash
# 检查权限环境与可用模型
harkdive doctor

# 直接用一句话执行桌面任务
harkdive run --task "打开计算器计算 123 + 456"

# 查看后台常驻服务状态
harkdive daemon status
```

### 3. 自定义 API Key（可选）
如果本机已登录 `codex`、`claude` 或 `agy`，无需额外配置即可直接使用。如需配置自己的 API Key，编辑配置文件（macOS 为 `~/.config/harkdive/config.toml`，Windows 为 `%APPDATA%\harkdive\config.toml`）：

```toml
default_provider = "openai"

[providers.openai]
kind = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
model = "gpt-4o"
```

### 4. 接入 MCP（Claude Code / Codex / Cursor）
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

## 从源码编译

需要 Rust 1.80+：

```bash
# macOS
bash scripts/install.sh

# Windows (PowerShell)
cargo build --release
cargo build --release --manifest-path desktop/src-tauri/Cargo.toml
powershell -ExecutionPolicy Bypass -File .\scripts\install.ps1
```

## 开源协议

[MIT](./LICENSE)
