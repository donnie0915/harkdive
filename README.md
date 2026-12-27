English | [简体中文](./README.zh-CN.md)

# HarkDive

A lightweight, **Skydive-like** desktop automation tool for **macOS and Windows**.

Open the floating input bar (or use the CLI / MCP), describe the task you want to perform, and HarkDive reads the screen to click controls, fill forms, and copy text, images, or files across applications.

![HarkDive Calculator Demo](./docs/demo.gif)

> Calculator Demo (MP4): [Download / Watch](https://github.com/donnie0915/harkdive/releases/latest/download/harkdive-demo.mp4)

![HarkDive 2048 Gameplay Demo](./docs/demo-2048.gif)

> Playing 2048 to Win (MP4): [Download / Watch](https://github.com/donnie0915/harkdive/releases/latest/download/harkdive-2048-demo.mp4)

## Features

- **Floating Input Bar**: Press `⌘⇧H` (macOS) or `Ctrl+Shift+H` (Windows) to open the input bar, paste screenshots or drag in files, and view step-by-step progress.
- **UI + Vision Recognition**: Combines system accessibility controls with screenshots for reliable element targeting.
- **Fast, Human & Dual-Agent Modes**: Supports instant execution, simulated mouse/keyboard motion, and dual-model collaboration (one model plans and recovers, a fast model handles rapid actions). Moving the physical mouse or pressing `Esc` stops execution immediately.
- **Flexible Model Support**: Automatically detects local `codex`, `claude`, and `agy` CLI sessions, or connects to OpenAI, Anthropic, and Gemini APIs.
- **MCP Server**: Run `harkdive mcp` to expose desktop inspection and control tools to Claude Code, Codex, or Cursor.

## Installation

Download the prebuilt package for your system from [**GitHub Releases**](https://github.com/donnie0915/harkdive/releases/latest):

### macOS (Apple Silicon, macOS 14+)

1. Download **`HarkDive-v0.5.3-macos-arm64.dmg`** (or `.zip`).
2. Mount or extract the archive, then run the installer in Terminal:
   ```bash
   bash "Install HarkDive.command"
   ```
3. Grant **Accessibility** and **Screen Recording** permissions to `HarkDive.app` in **System Settings → Privacy & Security**.
4. Press **`⌘⇧H`** to toggle the floating input bar.

### Windows (x64, Windows 10 / 11)

1. Download **`HarkDive-v0.5.3-windows-x64.zip`** and extract it.
2. Run the installer in PowerShell:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\Install-HarkDive.ps1
   ```
3. Press **`Ctrl+Shift+H`** to toggle the floating input bar.

## Usage

### Floating Input Bar
Press **`⌘⇧H`** (macOS) or **`Ctrl+Shift+H`** (Windows), enter a task (for example: *"Open Calculator and compute 123 + 456"*), and press `Enter`.

### Command Line
```bash
# Check permissions and available models
harkdive doctor

# Run a task
harkdive run --task "Open Calculator and compute 123 + 456"

# Check background daemon status
harkdive daemon status
```

### API Key Configuration (Optional)
Local `codex`, `claude`, and `agy` sessions are detected automatically. To configure API keys manually, edit `~/.config/harkdive/config.toml` (macOS) or `%APPDATA%\harkdive\config.toml` (Windows):

```toml
default_provider = "openai"

[providers.openai]
kind = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
model = "gpt-4o"
```

### MCP Configuration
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

## Build from Source

Requires Rust 1.80+:

```bash
# macOS
bash scripts/install.sh

# Windows (PowerShell)
cargo build --release
cargo build --release --manifest-path desktop/src-tauri/Cargo.toml
powershell -ExecutionPolicy Bypass -File .\scripts\install.ps1
```

## License

[MIT](./LICENSE)
