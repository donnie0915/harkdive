#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC_FILE="${ROOT_DIR}/menubar/HarkDiveBar.swift"
APP_DIR="${ROOT_DIR}/dist/HarkDiveBar.app"
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
BIN_OUT="${MACOS_DIR}/HarkDiveBar"
BUNDLE_ID="${HARKDIVE_BAR_BUNDLE_ID:-com.harkdive.bar}"
SIGN_IDENTITY="${HARKDIVE_SIGN_IDENTITY:--}"
NOTARIZE="${NOTARIZE:-0}"
NOTARY_PROFILE="${HARKDIVE_NOTARY_PROFILE:-notary-profile}"

codesign_retry() {
  local i
  for i in 1 2 3 4 5; do
    /usr/bin/codesign "$@" && return 0
    echo "[sign] codesign 失败（第 ${i} 次），5s 后重试..." >&2
    sleep 5
  done
  return 1
}

echo "[1/4] 组装 HarkDiveBar.app 目录..."
rm -rf "${APP_DIR}"
mkdir -p "${MACOS_DIR}"

echo "[2/4] 编译 Swift 菜单栏伴侣..."
swiftc -O -file-prefix-map "${ROOT_DIR}=/src" -framework AppKit "${SRC_FILE}" -o "${BIN_OUT}"
chmod +x "${BIN_OUT}"

cat > "${CONTENTS_DIR}/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>HarkDiveBar</string>
  <key>CFBundleDisplayName</key>
  <string>HarkDiveBar</string>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleVersion</key>
  <string>0.5.2</string>
  <key>CFBundleShortVersionString</key>
  <string>0.5.2</string>
  <key>CFBundleExecutable</key>
  <string>HarkDiveBar</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>LSMinimumSystemVersion</key>
  <string>14.0</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST

echo "[3/4] 签名 HarkDiveBar.app (identity=${SIGN_IDENTITY})..."
if [[ "${SIGN_IDENTITY}" == "-" ]]; then
  /usr/bin/codesign --force --deep --sign "-" "${APP_DIR}"
else
  codesign_retry --force --deep --timestamp --options runtime --sign "${SIGN_IDENTITY}" "${APP_DIR}"
fi

echo "[4/4] 校验签名..."
/usr/bin/codesign --verify --deep --strict --verbose=2 "${APP_DIR}"

if [[ "${NOTARIZE}" == "1" && "${SIGN_IDENTITY}" != "-" ]]; then
  echo "[5/5] 提交 Apple 公证并装订票据 (profile=${NOTARY_PROFILE})..."
  ZIP_TMP="$(mktemp "${TMPDIR:-/tmp}/harkdivebar-notary.XXXXXX.zip")"
  LOG_TMP="$(mktemp "${TMPDIR:-/tmp}/harkdivebar-notary.XXXXXX.log")"
  trap 'rm -f "${ZIP_TMP}" "${LOG_TMP}"' EXIT
  /usr/bin/ditto -c -k --keepParent "${APP_DIR}" "${ZIP_TMP}"
  xcrun notarytool submit "${ZIP_TMP}" --keychain-profile "${NOTARY_PROFILE}" --wait 2>&1 | tee "${LOG_TMP}"
  grep -q 'status: Accepted' "${LOG_TMP}" || { echo "[notarize] 公证未通过" >&2; exit 1; }
  xcrun stapler staple "${APP_DIR}"
fi

echo "完成: ${APP_DIR}"
