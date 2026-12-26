English | [简体中文](./README.zh-CN.md)

# HarkDive

A lightweight, **Skydive-like** desktop AI assistant that **helps you operate your computer** on **macOS and Windows**.

Inspired by Skydive's floating command bar experience: type what you want in plain language — via the floating input bar, CLI, or MCP — and HarkDive reads the screen, clicks buttons, fills forms, and moves text, images, or files across apps for you.

## Features

- **Floating Input Bar**: Press `⌘⇧H` (macOS) or `Ctrl+Shift+H` (Windows) anytime to summon a compact input bar, paste screenshots or drag in files, and watch tasks run step by step.
- **Accurate Screen Understanding**: Combines native UI accessibility controls with visual screenshots so it clicks the right buttons and inputs reliably.
- **Fast or Human-Like**: Run at full speed for routine tasks, or switch to human-like mouse/typing motion. Move your physical mouse or press `Esc` anytime to stop immediately.
- **Use Your Existing AI**: Works out of the box with your local logged-in `codex`, `claude`, or `agy` CLI, or connect any OpenAI, Anthropic, or Gemini API key.
- **Ready for MCP**: Built-in MCP server (`harkdive mcp`) so Claude Code, Codex, or Cursor can inspect and operate desktop apps when needed.

## Download & Install

Grab the prebuilt package for your OS from [**GitHub Releases**](https://github.com/donnie0915/harkdive/releases/latest) (no Rust toolchain required):

### macOS (Apple Silicon, macOS 14+)

1. Download **`HarkDive-v0.4.0-macos-arm64.dmg`** (or `.zip`).
2. Mount or unzip it, then run the included installer in Terminal:
   ```bash
   bash "Install HarkDive.command"
   ```
3. On first launch, enable **Accessibility** and **Screen Recording** for `HarkDive.app` in **System Settings → Privacy & Security**.
4. Press **`⌘⇧H`** to open the floating bar.

### Windows (x64, Windows 10 / 11)

1. Download **`HarkDive-v0.4.0-windows-x64.zip`** and extract it.
2. Run the included installer in PowerShell:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\Install-HarkDive.ps1
   ```
3. Press **`Ctrl+Shift+H`** to open the floating bar.

## Quick Usage

### 1. Floating Bar
Press **`⌘⇧H`** (macOS) or **`Ctrl+Shift+H`** (Windows), type a task (e.g. *"Open Calculator and compute 123 + 456"* or *"Fill this spreadsheet row into the open browser form"*), and hit `Enter`.

### 2. Command Line
```bash
# Check environment & available AI models
harkdive doctor

# Run a desktop task
harkdive run --task "Open Calculator and compute 123 + 456"

# Manage the background service
harkdive daemon status
```

### 3. Configuration (Optional)
If you already have `codex`, `claude`, or `agy` logged in locally, HarkDive detects them automatically. To use custom API keys, edit the config file (`~/.config/harkdive/config.toml` on macOS, `%APPDATA%\harkdive\config.toml` on Windows):

```toml
default_provider = "openai"

[providers.openai]
kind = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
model = "gpt-4o"
```

### 4. MCP Integration (Claude Code / Codex / Cursor)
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
