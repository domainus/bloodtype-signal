#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="${HOME}/.local/bin"
HELPER_BIN="${BIN_DIR}/bloodtype-signal-helper"

mkdir -p "${BIN_DIR}"

echo "Building bloodtype-signal-helper (release)..."
(cd "${ROOT_DIR}/helper" && cargo build --release)

install -m 0755 "${ROOT_DIR}/helper/target/release/bloodtype-signal-helper" "${HELPER_BIN}.tmp"
mv "${HELPER_BIN}.tmp" "${HELPER_BIN}"
echo "Installed helper to ${HELPER_BIN}"

PLUGIN_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/bloodtype/plugins/signal"

if command -v bloodtype >/dev/null 2>&1; then
  echo "Installing Blood Type plugin 'signal'..."
  bloodtype plugins save signal "${ROOT_DIR}/plugin"
  mkdir -p "${PLUGIN_DIR}/assets"
  cp -r "${ROOT_DIR}/plugin/assets/." "${PLUGIN_DIR}/assets/"
  bloodtype plugins reload >/dev/null 2>&1 || true
else
  mkdir -p "${PLUGIN_DIR}"
  cp -r "${ROOT_DIR}/plugin/." "${PLUGIN_DIR}/"
  echo "Copied plugin to ${PLUGIN_DIR} (run 'bloodtype plugins reload' once Blood Type is running)"
fi

echo "Done. Open Blood Type and run 'Link Signal' (if this computer isn't linked yet)."
