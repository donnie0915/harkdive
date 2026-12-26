#!/usr/bin/env bash
set -euo pipefail

# HarkDive 一键构建、签名、安装与常驻热服务配置脚本
# 用法:
#   bash scripts/install.sh                 # 构建签名 HarkDive.app + HarkDiveBar.app + HarkDiveOverlay.app、软链 CLI、安装 launchd 常驻服务
#   bash scripts/install.sh --notarize      # 额外提交 Apple 公证并装订票据（需设置 HARKDIVE_SIGN_IDENTITY 与 NOTARY_PROFILE）
#   bash scripts/install.sh --no-daemon     # 仅构建与链接 CLI，不安装 launchd 常驻服务
#   bash scripts/install.sh --no-menubar    # 跳过 HarkDiveBar.app 菜单栏伴侣构建
#   bash scripts/install.sh --no-overlay    # 跳过 HarkDiveOverlay.app Tauri 悬浮指令窗构建
#   bash scripts/install.sh --with-overlay  # 显式启用 HarkDiveOverlay.app 构建（默认已启用）

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOCAL_BIN_DIR="${HOME}/.local/bin"
LAUNCH_AGENTS_DIR="${HOME}/Library/LaunchAgents"
PLIST_PATH="${LAUNCH_AGENTS_DIR}/com.harkdive.daemon.plist"
APP_BIN="${ROOT_DIR}/dist/HarkDive.app/Contents/MacOS/harkdive"

WITH_MENUBAR=1
WITH_OVERLAY=1
WITH_DAEMON=1
DO_NOTARIZE="${NOTARIZE:-0}"

for arg in "$@"; do
  case "${arg}" in
    --notarize) DO_NOTARIZE=1 ;;
    --no-daemon) WITH_DAEMON=0 ;;
    --no-menubar) WITH_MENUBAR=0 ;;
    --no-overlay) WITH_OVERLAY=0 ;;
    --with-overlay) WITH_OVERLAY=1 ;;
    -h|--help)
      sed -n '3,11p' "$0"
      exit 0
      ;;
    *)
      echo "未知参数: ${arg}" >&2
      exit 1
      ;;
  esac
done

echo "[1/6] 构建并签名 HarkDive.app (NOTARIZE=${DO_NOTARIZE})..."
NOTARIZE="${DO_NOTARIZE}" bash "${ROOT_DIR}/scripts/build_app.sh"

if [[ "${WITH_MENUBAR}" == "1" ]]; then
  echo "[2/6] 构建并签名 HarkDiveBar.app 菜单栏急停伴侣..."
  bash "${ROOT_DIR}/scripts/build_menubar.sh"
else
  echo "[2/6] 跳过 HarkDiveBar.app（--no-menubar）"
fi

if [[ "${WITH_OVERLAY}" == "1" ]]; then
  echo "[3/6] 构建并签名 HarkDiveOverlay.app 悬浮指令窗..."
  NOTARIZE="${DO_NOTARIZE}" bash "${ROOT_DIR}/scripts/build_desktop.sh"
else
  echo "[3/6] 跳过 HarkDiveOverlay.app（--no-overlay）"
fi

echo "[4/6] 链接 CLI 入口到 ${LOCAL_BIN_DIR}/harkdive ..."
mkdir -p "${LOCAL_BIN_DIR}"
chmod +x "${ROOT_DIR}/scripts/harkdive-wrapper.sh"
ln -sfn "${ROOT_DIR}/scripts/harkdive-wrapper.sh" "${LOCAL_BIN_DIR}/harkdive"

echo "[5/6] 检查默认配置文件（不覆盖已有配置）..."
CFG_PATH="${HARKDIVE_CONFIG:-${HOME}/.config/harkdive/config.toml}"
if [[ ! -f "${CFG_PATH}" ]]; then
  HARKDIVE_NO_DAEMON=1 "${LOCAL_BIN_DIR}/harkdive" config init
else
  echo "已保留现有配置: ${CFG_PATH}"
fi

if [[ "${WITH_DAEMON}" == "1" ]]; then
  echo "[6/6] 安装并启动常驻热服务 launchd (${PLIST_PATH})..."
  mkdir -p "${LAUNCH_AGENTS_DIR}" "${HOME}/Library/Logs"
  cat > "${PLIST_PATH}" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.harkdive.daemon</string>
    <key>ProgramArguments</key>
    <array>
        <string>${APP_BIN}</string>
        <string>serve</string>
    </array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>${LOCAL_BIN_DIR}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
        <key>HOME</key>
        <string>${HOME}</string>
        <key>LANG</key>
        <string>en_US.UTF-8</string>
        <key>LC_ALL</key>
        <string>en_US.UTF-8</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ThrottleInterval</key>
    <integer>10</integer>
    <key>StandardOutPath</key>
    <string>${HOME}/Library/Logs/harkdive-daemon.stdout.log</string>
    <key>StandardErrorPath</key>
    <string>${HOME}/Library/Logs/harkdive-daemon.stderr.log</string>
</dict>
</plist>
PLIST
  UID_NUM="$(id -u)"
  /bin/launchctl bootout "gui/${UID_NUM}/com.harkdive.daemon" 2>/dev/null || true
  sleep 1
  /bin/launchctl bootstrap "gui/${UID_NUM}" "${PLIST_PATH}"
  sleep 2
else
  echo "[6/6] 跳过 launchd 安装（--no-daemon）"
fi

echo ""
echo "=== 安装完成 ==="
echo "1. 首次使用请在「系统设置 → 隐私与安全性」为以下应用授权辅助功能与屏幕录制："
echo "   ${ROOT_DIR}/dist/HarkDive.app"
echo "2. 诊断命令：harkdive doctor --json"
echo "3. 守护管理：harkdive daemon status|restart|stop|logs|cancel"
if [[ "${WITH_MENUBAR}" == "1" ]]; then
  echo "4. 可选启动菜单栏急停伴侣：open ${ROOT_DIR}/dist/HarkDiveBar.app"
fi
if [[ "${WITH_OVERLAY}" == "1" ]]; then
  echo "5. 可选启动悬浮指令窗（⌘⇧H 呼出）：open ${ROOT_DIR}/dist/HarkDiveOverlay.app"
fi
echo ""
echo "=== MCP 客户端接入片段（Claude Code / Codex / Cursor / Antigravity）==="
cat <<JSON
{
  "mcpServers": {
    "harkdive": {
      "command": "${LOCAL_BIN_DIR}/harkdive",
      "args": ["mcp"]
    }
  }
}
JSON
