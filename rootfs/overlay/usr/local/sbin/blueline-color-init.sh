#!/usr/bin/env bash
set -euo pipefail

# Idempotently configure the Pixel 3 (LG SW43408) factory calibration ICC
# profile in Denial's user settings.json without overwriting user overrides.

ROOT_PREFIX="${1:-/}"
ROOT_PREFIX="${ROOT_PREFIX%/}"
ICC_KEY="GOO/Pixel 3 OLED/1"
ICC_PATH="/usr/share/color/icc/pixel3-blueline.icc"
DENIAL_CFG_DIR="${ROOT_PREFIX}/home/debian/.config/denial"
SETTINGS_JSON="${DENIAL_CFG_DIR}/settings.json"

mkdir -p "${DENIAL_CFG_DIR}"

python3 - "${SETTINGS_JSON}" "${ICC_KEY}" "${ICC_PATH}" <<'PYEOF'
import json
import os
import sys
import tempfile

settings_path, icc_key, icc_path = sys.argv[1:4]

if os.path.exists(settings_path):
    with open(settings_path, "r", encoding="utf-8") as f:
        data = json.load(f)
else:
    data = {}

color = data.setdefault("color", {})
icc = color.setdefault("icc", {})

if icc.get(icc_key):
    sys.exit(0)

icc[icc_key] = icc_path

cfg_dir = os.path.dirname(settings_path)
fd, tmp_path = tempfile.mkstemp(prefix=".settings.json.", dir=cfg_dir)
try:
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        json.dump(data, f, indent=2, ensure_ascii=False)
        f.write("\n")
    os.chmod(tmp_path, 0o600)
    os.replace(tmp_path, settings_path)
finally:
    if os.path.exists(tmp_path):
        os.unlink(tmp_path)
PYEOF

if [ -z "${ROOT_PREFIX}" ] && id -u debian >/dev/null 2>&1; then
  chown -R debian:debian "${DENIAL_CFG_DIR}"
fi
