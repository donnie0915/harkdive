#!/usr/bin/env bash
set -euo pipefail

SOURCE="${BASH_SOURCE[0]}"
while [[ -L "${SOURCE}" ]]; do
  DIR="$(cd -P "$(dirname "${SOURCE}")" && pwd)"
  SOURCE="$(readlink "${SOURCE}")"
  [[ "${SOURCE}" != /* ]] && SOURCE="${DIR}/${SOURCE}"
done
SCRIPT_DIR="$(cd -P "$(dirname "${SOURCE}")" && pwd)"
ROOT_DIR="$(cd -P "${SCRIPT_DIR}/.." && pwd)"
APP_PATH="${HARKDIVE_APP_PATH:-${ROOT_DIR}/dist/HarkDive.app}"

if [[ ! -d "${APP_PATH}" ]]; then
  echo "错误: 未找到 ${APP_PATH}，请先运行 bash scripts/build_app.sh" >&2
  exit 1
fi

# serve / mcp / daemon 直接 exec，绝不走 open -W，保障 stdio 管道与实时运维响应
FIRST_ARG="${1:-}"
if [[ "${FIRST_ARG}" == "serve" || "${FIRST_ARG}" == "mcp" || "${FIRST_ARG}" == "daemon" ]]; then
  exec "${APP_PATH}/Contents/MacOS/harkdive" "$@"
fi

# 热 Socket 优先：未显式禁用时，毫秒级直连本地 daemon；退出码 125 无感回退冷启动
SOCKET_PATH="${HARKDIVE_SOCKET:-${HOME}/.cache/harkdive/daemon.sock}"
if [[ "${HARKDIVE_NO_DAEMON:-0}" != "1" && -S "${SOCKET_PATH}" ]]; then
  CLIENT_RC=0
  "${APP_PATH}/Contents/MacOS/harkdive" --client-only "$@" || CLIENT_RC=$?
  if [[ "${CLIENT_RC}" -ne 125 ]]; then
    exit "${CLIENT_RC}"
  fi
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/harkdive-wrap.XXXXXX")"
OUT_FILE="${TMP_DIR}/stdout.txt"
EXIT_FILE="${TMP_DIR}/exit.txt"
ERR_FILE="${TMP_DIR}/open-stderr.txt"
cleanup() {
  rm -rf "${TMP_DIR}"
}
trap cleanup EXIT

OPEN_RC=0
/usr/bin/open -W -n -a "${APP_PATH}" --args --out "${OUT_FILE}" --exit-file "${EXIT_FILE}" "$@" 2>"${ERR_FILE}" || OPEN_RC=$?

if [[ -f "${OUT_FILE}" ]]; then
  cat "${OUT_FILE}"
fi

if [[ -f "${EXIT_FILE}" ]]; then
  CODE="$(tr -d '[:space:]' < "${EXIT_FILE}")"
  if [[ "${CODE}" =~ ^[0-9]+$ ]]; then
    if [[ -s "${ERR_FILE}" ]]; then
      grep -v 'Unable to block on application (GetProcessPID(' "${ERR_FILE}" | grep -v '^[[:space:]]*$' >&2 || true
    fi
    exit "${CODE}"
  fi
fi

if [[ -s "${ERR_FILE}" ]]; then
  cat "${ERR_FILE}" >&2
fi

if [[ "${OPEN_RC}" -ne 0 ]]; then
  exit "${OPEN_RC}"
fi
exit 1
