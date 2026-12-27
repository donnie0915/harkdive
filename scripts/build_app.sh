#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_DIR="${ROOT_DIR}/dist/HarkDive.app"
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
BIN_SRC="${ROOT_DIR}/target/release/harkdive"
BUNDLE_ID="${HARKDIVE_BUNDLE_ID:-com.harkdive.app}"
SIGN_IDENTITY="${HARKDIVE_SIGN_IDENTITY:--}"
NOTARIZE="${NOTARIZE:-0}"
NOTARY_PROFILE="${NOTARY_PROFILE:-notary-profile}"
CARGO_HOME_DIR="${CARGO_HOME:-${HOME}/.cargo}"
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=${ROOT_DIR}=/src --remap-path-prefix=${CARGO_HOME_DIR}=/cargo --remap-path-prefix=${HOME}=/home"

# Apple 时间戳服务偶发超时时自动重试
codesign_retry() {
  local i
  for i in 1 2 3 4 5; do
    /usr/bin/codesign "$@" && return 0
    echo "[sign] codesign 失败（第 ${i} 次），5s 后重试..." >&2
    sleep 5
  done
  return 1
}

echo "[1/4] 编译 release 二进制..."
cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml"

echo "[2/4] 组装 HarkDive.app bundle (bundle_id=${BUNDLE_ID})..."
rm -rf "${APP_DIR}"
mkdir -p "${MACOS_DIR}"
cp "${BIN_SRC}" "${MACOS_DIR}/harkdive"
chmod +x "${MACOS_DIR}/harkdive"

cat > "${CONTENTS_DIR}/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>HarkDive</string>
  <key>CFBundleDisplayName</key>
  <string>HarkDive</string>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleVersion</key>
  <string>0.4.2</string>
  <key>CFBundleShortVersionString</key>
  <string>0.4.2</string>
  <key>CFBundleExecutable</key>
  <string>harkdive</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>LSMinimumSystemVersion</key>
  <string>14.0</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSAppleEventsUsageDescription</key>
  <string>HarkDive 需要控制授权的应用以执行桌面自动化任务。</string>
</dict>
</plist>
PLIST

echo "[3/4] 签名 HarkDive.app (identity=${SIGN_IDENTITY})..."
if [[ "${SIGN_IDENTITY}" == "-" ]]; then
  /usr/bin/codesign --force --deep --sign "-" "${APP_DIR}"
else
  codesign_retry --force --deep --timestamp --options runtime --sign "${SIGN_IDENTITY}" "${APP_DIR}"
fi

echo "[4/4] 校验签名..."
/usr/bin/codesign --verify --deep --strict --verbose=2 "${APP_DIR}"

if [[ "${NOTARIZE}" == "1" && "${SIGN_IDENTITY}" != "-" ]]; then
  echo "[5/5] 提交 Apple 公证并装订票据 (profile=${NOTARY_PROFILE})..."
  ZIP_TMP="$(mktemp "${TMPDIR:-/tmp}/harkdive-notary.XXXXXX.zip")"
  LOG_TMP="$(mktemp "${TMPDIR:-/tmp}/harkdive-notary.XXXXXX.log")"
  trap 'rm -f "${ZIP_TMP}" "${LOG_TMP}"' EXIT
  /usr/bin/ditto -c -k --keepParent "${APP_DIR}" "${ZIP_TMP}"
  xcrun notarytool submit "${ZIP_TMP}" --keychain-profile "${NOTARY_PROFILE}" --wait 2>&1 | tee "${LOG_TMP}"
  grep -q 'status: Accepted' "${LOG_TMP}" || { echo "[notarize] 公证未通过" >&2; exit 1; }
  xcrun stapler staple "${APP_DIR}"
fi

echo "完成: ${APP_DIR}"
