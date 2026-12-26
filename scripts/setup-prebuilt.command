#!/usr/bin/env bash
set -euo pipefail

# HarkDive 预编译包免编译一键安装器（适用于从 GitHub Releases 下载的 DMG / ZIP）
# 将 HarkDive.app / HarkDiveOverlay.app / HarkDiveBar.app 安装至 /Applications，
# 配置 ~/.local/bin/harkdive CLI，并启用开机常驻后台热服务。

SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ ! -d "${SRC_DIR}/HarkDive.app" && -d "${SRC_DIR}/../dist/HarkDive.app" ]]; then
  SRC_DIR="$(cd "${SRC_DIR}/../dist" && pwd)"
fi

if [[ ! -d "${SRC_DIR}/HarkDive.app" ]]; then
  echo "错误：未在 ${SRC_DIR} 找到预编译的 HarkDive.app" >&2
  exit 1
fi

INSTALL_DIR="/Applications"
LOCAL_BIN_DIR="${HOME}/.local/bin"
LAUNCH_AGENTS_DIR="${HOME}/Library/LaunchAgents"
PLIST_PATH="${LAUNCH_AGENTS_DIR}/com.harkdive.daemon.plist"
APP_BIN="${INSTALL_DIR}/HarkDive.app/Contents/MacOS/harkdive"

echo "[1/5] 复制应用至 ${INSTALL_DIR} ..."
for app in HarkDive.app HarkDiveOverlay.app HarkDiveBar.app; do
  if [[ -d "${SRC_DIR}/${app}" ]]; then
    rm -rf "${INSTALL_DIR}/${app}"
    /usr/bin/ditto "${SRC_DIR}/${app}" "${INSTALL_DIR}/${app}"
    /usr/bin/xattr -dr com.apple.quarantine "${INSTALL_DIR}/${app}" 2>/dev/null || true
    echo "  ✓ 已安装 ${INSTALL_DIR}/${app}"
  fi
done

echo "[2/5] 安装命令行入口 ${LOCAL_BIN_DIR}/harkdive ..."
mkdir -p "${LOCAL_BIN_DIR}"
cat > "${LOCAL_BIN_DIR}/harkdive" <<'WRAPPER'
#!/usr/bin/env bash
set -euo pipefail
APP_BIN="/Applications/HarkDive.app/Contents/MacOS/harkdive"
if [[ ! -x "${APP_BIN}" ]]; then
  echo "未找到 ${APP_BIN}，请先运行安装器。" >&2
  exit 1
fi
exec "${APP_BIN}" "$@"
WRAPPER
chmod +x "${LOCAL_BIN_DIR}/harkdive"

echo "[3/5] 初始化默认配置（不覆盖已有配置）..."
CFG_PATH="${HARKDIVE_CONFIG:-${HOME}/.config/harkdive/config.toml}"
if [[ ! -f "${CFG_PATH}" ]]; then
  HARKDIVE_NO_DAEMON=1 "${LOCAL_BIN_DIR}/harkdive" config init
else
  echo "  已保留现有配置: ${CFG_PATH}"
fi

echo "[4/5] 启动常驻后台热服务 (${PLIST_PATH})..."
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
sleep 1

echo "[5/5] 启动悬浮指令窗与菜单栏伴侣..."
[[ -d "${INSTALL_DIR}/HarkDiveBar.app" ]] && open -g "${INSTALL_DIR}/HarkDiveBar.app" || true
[[ -d "${INSTALL_DIR}/HarkDiveOverlay.app" ]] && open "${INSTALL_DIR}/HarkDiveOverlay.app" || true

echo ""
echo "=== HarkDive 安装完成 ==="
echo "1. 首次使用请在「系统设置 → 隐私与安全性」为 /Applications/HarkDive.app 开启「辅助功能」与「屏幕录制」权限。"
echo "2. 按 ⌘⇧H 随时呼出或隐藏悬浮指令窗。"
echo "3. 命令行诊断：~/.local/bin/harkdive doctor --json"
