[English](./README.md) | 简体中文

# HarkDive

类似 **Skydive** 的轻量级桌面操作工具，支持 **macOS 与 Windows**。

通过桌面悬浮输入框、命令行或 MCP 输入指令，HarkDive 可以读取当前屏幕内容，辅助完成界面点击、表单填写，以及跨应用复制文字、图片和文件。

![HarkDive 计算器演示](./docs/demo.gif)

> 计算器快速操作（MP4）：[下载观看](https://github.com/donnie0915/harkdive/releases/latest/download/harkdive-demo.mp4)

![HarkDive 2048 游戏演示](./docs/demo-2048.gif)

> 自动连续玩通关 2048（MP4）：[下载观看](https://github.com/donnie0915/harkdive/releases/latest/download/harkdive-2048-demo.mp4)

## 功能特点

- **桌面悬浮输入框**：按 `⌘⇧H`（macOS）或 `Ctrl+Shift+H`（Windows）呼出或隐藏输入框，支持粘贴截图、拖入文件，执行时自动收窄窗口。
- **控件与视觉结合识别**：结合系统无障碍控件信息与屏幕截图定位界面元素。
- **极速、拟人与双核协同**：支持极速执行、模拟人工键鼠轨迹，以及“思考模型 + 快速执行模型”双核分工；执行过程中移动物理鼠标或按 `Esc` 键会立即停止。
- **多模型支持**：自动识别本机已登录的 `codex`、`claude`、`agy` 命令行工具，也支持配置 OpenAI、Anthropic 或 Gemini API Key。
- **MCP 服务**：内置 `harkdive mcp`，可接入 Claude Code、Codex 或 Cursor 调用桌面查看与操作能力。

## 下载与安装

前往 [**GitHub Releases**](https://github.com/donnie0915/harkdive/releases/latest) 下载对应系统的安装包：

### macOS（Apple Silicon，macOS 14+）

1. 下载 **`HarkDive-v0.5.3-macos-arm64.dmg`**（或 `.zip`）。
2. 打开 `.dmg`（或解压 `.zip`），在终端执行安装脚本：
   ```bash
   bash "Install HarkDive.command"
   ```
3. 首次使用在 **系统设置 → 隐私与安全性** 中，为 `HarkDive.app` 开启 **辅助功能** 与 **屏幕录制** 权限。
4. 按 **`⌘⇧H`** 呼出悬浮输入框。

### Windows（x64，Windows 10 / 11）

1. 下载 **`HarkDive-v0.5.3-windows-x64.zip`** 并解压。
2. 在解压目录运行 PowerShell 安装脚本：
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\Install-HarkDive.ps1
   ```
3. 按 **`Ctrl+Shift+H`** 呼出悬浮输入框。

## 使用说明

### 悬浮输入框
按 **`⌘⇧H`**（macOS）或 **`Ctrl+Shift+H`**（Windows）打开输入框，输入要执行的操作（例如：*“打开计算器计算 123+456”*），回车开始执行。

### 命令行
```bash
# 检查权限状态与可用模型
harkdive doctor

# 执行桌面任务
harkdive run --task "打开计算器计算 123 + 456"

# 查看后台服务状态
harkdive daemon status
```

### 配置 API Key（可选）
本机已登录 `codex`、`claude` 或 `agy` 时可直接调用。如需手动配置 API Key，编辑 `~/.config/harkdive/config.toml`（macOS）或 `%APPDATA%\harkdive\config.toml`（Windows）：

```toml
default_provider = "openai"

[providers.openai]
kind = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
model = "gpt-4o"
```

### 接入 MCP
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
