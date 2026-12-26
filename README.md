English | [简体中文](./README.zh-CN.md)

# HarkDive

A lightweight, fast, and human-like **native Rust full-desktop Computer Use Agent** for **macOS and Windows** — featuring a core CLI, a persistent dual warm-pool daemon, an 8-tool MCP stdio server, a zero-build Tauri v2 floating overlay (`HarkDiveOverlay`), and a native Swift menu bar companion (`HarkDiveBar` on macOS).

> **Prebuilt Downloads (no Rust toolchain required)**: Grab the latest release from [**GitHub Releases**](https://github.com/donnie0915/harkdive/releases/latest):
> - **macOS (Apple Silicon arm64)**: **`HarkDive-v0.4.0-macos-arm64.dmg`** (or `.zip`)
> - **Windows (x64)**: **`HarkDive-v0.4.0-windows-x64.zip`**

## Highlights

- **Hybrid Perception (Accessibility-First + SoM)**:
  - **macOS**: Queries native `AXUIElement` trees (with Chrome/Electron `AXEnhancedUserInterface` wake-up, BFS wrapper pruning, invisible-character stripping, and strict foreground window filtering) and captures screenshots via `screencapture` in parallel.
  - **Windows**: Initializes Per-Monitor DPI Awareness V2, extracts native UI Automation (`IUIAutomation` / `ControlViewWalker`) trees mapped to unified semantic roles, and captures windows/screens via Win32 GDI `BitBlt` in parallel.
  - Assigns compact `@e1, @e2...` element IDs (up to `320` elements per window / `260` in prompts), applies Set-of-Mark overlays, adapts JPEG resolution (`1280px / Q62` for rich trees, `1344px / Q72` for low-AX apps), and draws a subtle `100..900` coordinate grid when AX controls are sparse (`< 5`) or inside custom-drawn menus.
- **Cross-App Clipboard, Direct Actions & Session Memory**:
  - `focus_window` with bilingual Chinese/English app aliases (e.g., `WeChat`/`微信`, `Calculator`/`calc`/`计算器`, `Notepad`/`记事本`, `Explorer`/`文件资源管理器`, `Chrome`/`Google Chrome`, `Edge`/`msedge`).
  - `open_url` (validated `http://` / `https://` only), `read_clipboard` (`Files > Image > Text > Empty` with version-gated change detection to prevent stale pastes), `write_clipboard_image` (blocks internal observation paths), `write_clipboard_files` (native `NSURL` on macOS, `DROPFILES` UTF-16LE on Windows), `find_recent_files` (24h default, 7-day auto-widen when `query` is provided), and `remember` cross-step workbench notes.
- **Instant Mode & Human-Like Safety**:
  - Default instant mode types short ASCII single-line strings directly without touching the clipboard, and smartly caps redundant `wait` actions.
  - Human mode (`--human`) applies cubic Bézier mouse trajectories, ease-in-out timing, ±1.5px jitter, truncated Gaussian target sampling, natural typing/scroll cadence, and RAII clipboard backup/restore.
  - Every step checks for physical mouse takeover (>25px) or `Esc` press and safely aborts with exit code `5`.
- **Multi-Provider & Dual Warm Pools**:
  - Supports OpenAI-compatible APIs (Chat Completions & `wire_api = "responses"`), Anthropic Messages, Google Gemini, and local logged-in CLIs: persistent **`AgyAcpPool`** (`agy acp`), persistent **`CodexAppServerPool`** (`codex app-server`), and `claude` (`stream-json` with 60s cached auth probe).
  - Extracts official exact `TokenUsage` (`input`/`output`/`cached`/`reasoning`/`total`) across channels, supports `--effort <low|medium|high|xhigh>`, and automatically routes simple steps fast-first while escalating complex or stalled steps to the primary model.
- **Credential & IPC Security**:
  - Prefer `api_key_env`; secrets are automatically redacted (`[REDACTED]`) from logs, errors, JSON outputs, and traces.
  - Local daemon IPC uses a **`0600` Unix Domain Socket** on macOS and a **loopback-only `127.0.0.1:0` TCP port protected by a 32-byte random token** (stored in `%LOCALAPPDATA%\harkdive\daemon.json`) on Windows.

## Quick Install (Prebuilt Packages)

### macOS (Apple Silicon, macOS 14+)

1. Download **`HarkDive-v0.4.0-macos-arm64.dmg`** (or `.zip`) from GitHub Releases.
2. Mount or extract it and run:
   ```bash
   bash "Install HarkDive.command"
   ```
   This clears the quarantine attribute, installs `HarkDive.app`, `HarkDiveOverlay.app`, and `HarkDiveBar.app` into `/Applications`, starts the background daemon, and launches the overlay.
3. Grant **Accessibility** and **Screen Recording** permissions to `HarkDive.app` in **System Settings → Privacy & Security**.
4. Toggle the floating overlay anytime with **`⌘⇧H`**.

### Windows (x64, Windows 10/11)

1. Download **`HarkDive-v0.4.0-windows-x64.zip`** from GitHub Releases and extract it.
2. Run PowerShell inside the extracted folder:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\Install-HarkDive.ps1
   ```
   This installs `harkdive.exe` and `harkdive-overlay.exe` to `%LOCALAPPDATA%\Programs\HarkDive`, adds the directory to your user `PATH`, initializes `%APPDATA%\harkdive\config.toml`, starts the loopback daemon, and launches `HarkDiveOverlay`.
3. Toggle the floating overlay anytime with **`Ctrl+Shift+H`**.

> Verify your setup on either platform with:
> ```bash
> harkdive doctor --json
> ```

## Configuration

Initialize the default config file (auto-protected with `0600` on Unix):

```bash
harkdive config init
```

Default config locations:
- **macOS / Linux**: `~/.config/harkdive/config.toml`
- **Windows**: `%APPDATA%\harkdive\config.toml`
- Override anytime via `--config <path>` or `HARKDIVE_CONFIG`.

```toml
default_provider = "agy_helium"
# Optional dual-tier routing with Codex:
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

## Common CLI Commands

```bash
# 1. Diagnostics (permissions, lock state, idle time, providers, daemon)
harkdive doctor --json

# 2. List visible windows (read-only, skips desktop lock)
harkdive windows --json

# 3. List available multimodal models & supported reasoning efforts
harkdive models --json

# 4. Snapshot accessibility tree + optional raw/SoM JPEG
harkdive snapshot --app Chrome --save-image win.jpg --som som.jpg --json

# 5. Execute a deterministic action batch (use --dry-run to skip real input)
harkdive exec --dry-run --json '[{"type":"open_app","name":"Calculator"},{"type":"wait","ms":200}]'

# 6. Run a full closed-loop task with streaming NDJSON progress
harkdive run --task "Open Calculator and compute 123+456" --effort medium --max-steps 10 --stream --json

# 7. Manage the persistent warm daemon
harkdive daemon status --json
harkdive daemon start
harkdive daemon restart
harkdive daemon cancel --json
harkdive daemon logs -n 50
harkdive daemon stop

# 8. Start the native Rust MCP stdio server
harkdive mcp
```

## MCP Server (8 Standard Tools)

Add HarkDive to Codex, Claude Code, or Cursor:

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

Exposed tools:
- `desktop_doctor` — System permissions, session state, and provider readiness
- `desktop_windows` — Read-only list of visible windows and bounds
- `desktop_models` — Read-only dynamic catalog of multimodal models and efforts
- `desktop_status` — Live daemon status, active step, token usage, and warm pools
- `desktop_cancel` — Emergency stop for the currently running task
- `desktop_snapshot` — Accessibility/UIA tree + optional base64 SoM JPEG
- `desktop_exec` — Deterministic action batch execution (including `open_url`, `write_clipboard_files`)
- `desktop_run` — Full closed-loop automation with optional `model` / `effort` override and exact `total_usage`

## Floating Overlay (`HarkDiveOverlay`)

Built with **Rust + Tauri v2 + pure static HTML/CSS/JS** (zero Node.js / npm / Vite required):
- Global hotkey: **`⌘⇧H`** (macOS) / **`Ctrl+Shift+H`** (Windows).
- Automatically compacts into an unobtrusive bottom-right progress pill during execution, displaying step number, thought summary, live token count, elapsed time, and an instant **Stop** button.
- Supports **drag-and-drop local files**, clipboard image/file paste (`⌘V` / `Ctrl+V`), persistent window drag position, grouped model + reasoning effort dropdowns, instruction history, active window `<datalist>`, one-click trace folder access, and a built-in settings panel.

## Build from Source

Prerequisites: Rust 1.80+ (plus Xcode Command Line Tools on macOS, or MSVC Build Tools on Windows).

```bash
# Run tests
cargo test
cargo test --manifest-path desktop/src-tauri/Cargo.toml

# Build core CLI (release)
cargo build --release

# Build Tauri v2 overlay (release)
cargo build --release --manifest-path desktop/src-tauri/Cargo.toml

# macOS: build and ad-hoc sign all three .app bundles + install
bash scripts/install.sh
```

## Exit Codes

| Code | Meaning |
| --- | --- |
| `0` | Success (`Done` / diagnostics or dry-run completed) |
| `1` | General error / invalid arguments or provider error |
| `2` | Missing required system permissions (macOS Accessibility / Screen Recording) |
| `3` | Screen locked or not in an active console session |
| `4` | User is actively using mouse/keyboard (below `--idle` threshold) |
| `5` | Window assertion failed or safety abort (mouse takeover / `Esc`) |

## Project Structure

```text
src/
├── main.rs            # clap CLI (doctor/windows/models/snapshot/exec/run/serve/daemon/mcp)
├── lib.rs             # Core library exports
├── platform.rs        # Cross-platform backend facade (macOS / Windows)
├── config.rs          # TOML config, env overrides, 0600 permissions & secret redaction
├── daemon.rs          # Unix 0600 socket / Windows 127.0.0.1:0 TCP + random token daemon
├── mcp.rs             # Native Rust MCP stdio server (8 tools)
├── models_catalog.rs  # Dynamic model catalog aggregation
├── types.rs           # Shared types (Action, Observation, RunResult, TokenUsage, etc.)
├── macos/             # macOS AX/CoreGraphics/CGEvent/screencapture + shared pure algorithms
├── windows/           # Windows UIA/Win32 GDI/SendInput/Clipboard native backend
├── provider/          # OpenAI/Anthropic/Gemini/Codex app-server/AGY ACP/local CLI adapters
└── agent/             # Deterministic executor & closed-loop runner

desktop/
├── src-tauri/         # Standalone Tauri v2 crate (global shortcut, tray, cross-platform paths)
└── ui/                # Zero-build static HTML/CSS/JS frontend
menubar/
└── HarkDiveBar.swift  # Native Swift/AppKit menu bar companion (macOS)
scripts/
├── build_app.sh       # Build & sign HarkDive.app (macOS)
├── build_desktop.sh   # Build & sign HarkDiveOverlay.app (macOS)
├── build_menubar.sh   # Build & sign HarkDiveBar.app (macOS)
├── install.sh         # One-click macOS installer
├── install.ps1        # One-click Windows PowerShell installer
└── harkdive-wrapper.sh
.github/workflows/
└── release.yml        # Automated Windows x64 + macOS arm64 GitHub Releases workflow
```

## License

Licensed under the [MIT License](./LICENSE).
