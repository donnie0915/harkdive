#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TAURI_MANIFEST="${ROOT_DIR}/desktop/src-tauri/Cargo.toml"
BIN_SRC="${ROOT_DIR}/desktop/src-tauri/target/release/harkdive-overlay"
APP_DIR="${ROOT_DIR}/dist/HarkDiveOverlay.app"
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
RESOURCES_DIR="${CONTENTS_DIR}/Resources"
BUNDLE_ID="${HARKDIVE_DESKTOP_BUNDLE_ID:-com.harkdive.desktop}"
SIGN_IDENTITY="${HARKDIVE_SIGN_IDENTITY:--}"
NOTARIZE="${NOTARIZE:-0}"
NOTARY_PROFILE="${NOTARY_PROFILE:-notary-profile}"
CARGO_HOME_DIR="${CARGO_HOME:-${HOME}/.cargo}"
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=${ROOT_DIR}=/src --remap-path-prefix=${CARGO_HOME_DIR}=/cargo --remap-path-prefix=${HOME}=/home"

codesign_retry() {
  local i
  for i in 1 2 3 4 5; do
    /usr/bin/codesign "$@" && return 0
    echo "[sign] codesign 失败（第 ${i} 次），5s 后重试..." >&2
    sleep 5
  done
  return 1
}

echo "[1/4] 编译 Tauri v2 悬浮窗 release 二进制..."
cargo build --release --manifest-path "${TAURI_MANIFEST}"

echo "[2/4] 组装 HarkDiveOverlay.app bundle (bundle_id=${BUNDLE_ID})..."
rm -rf "${APP_DIR}"
mkdir -p "${MACOS_DIR}" "${RESOURCES_DIR}"
cp "${BIN_SRC}" "${MACOS_DIR}/harkdive-overlay"
chmod +x "${MACOS_DIR}/harkdive-overlay"
if [[ -f "${ROOT_DIR}/desktop/src-tauri/icons/icon.png" ]]; then
  cp "${ROOT_DIR}/desktop/src-tauri/icons/icon.png" "${RESOURCES_DIR}/icon.png"
fi

cat > "${CONTENTS_DIR}/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>HarkDiveOverlay</string>
  <key>CFBundleDisplayName</key>
  <string>HarkDiveOverlay</string>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleVersion</key>
  <string>0.5.2</string>
  <key>CFBundleShortVersionString</key>
  <string>0.5.2</string>
  <key>CFBundleExecutable</key>
  <string>harkdive-overlay</string>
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

echo "[3/4] 签名 HarkDiveOverlay.app (identity=${SIGN_IDENTITY})..."
if [[ "${SIGN_IDENTITY}" == "-" ]]; then
  /usr/bin/codesign --force --deep --sign "-" "${APP_DIR}"
else
  codesign_retry --force --deep --timestamp --options runtime --sign "${SIGN_IDENTITY}" "${APP_DIR}"
fi

echo "[4/4] 校验签名..."
/usr/bin/codesign --verify --deep --strict --verbose=2 "${APP_DIR}"

if [[ "${NOTARIZE}" == "1" && "${SIGN_IDENTITY}" != "-" ]]; then
  echo "[5/5] 提交 Apple 公证并装订票据 (profile=${NOTARY_PROFILE})..."
  ZIP_TMP="$(mktemp "${TMPDIR:-/tmp}/harkdive-overlay-notary.XXXXXX.zip")"
  LOG_TMP="$(mktemp "${TMPDIR:-/tmp}/harkdive-overlay-notary.XXXXXX.log")"
  trap 'rm -f "${ZIP_TMP}" "${LOG_TMP}"' EXIT
  /usr/bin/ditto -c -k --keepParent "${APP_DIR}" "${ZIP_TMP}"
  xcrun notarytool submit "${ZIP_TMP}" --keychain-profile "${NOTARY_PROFILE}" --wait 2>&1 | tee "${LOG_TMP}"
  grep -q 'status: Accepted' "${LOG_TMP}" || { echo "[notarize] 公证未通过" >&2; exit 1; }
  xcrun stapler staple "${APP_DIR}"
fi

echo "完成: ${APP_DIR}"
