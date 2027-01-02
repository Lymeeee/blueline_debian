#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -lt 4 ] || [ "$#" -gt 6 ]; then
  echo "Usage: $0 <version> <out_dir> <denial_src_dir> <blueline_apps_bin> [blueline_charger_bin] [bluelined_bin]" >&2
  exit 1
fi

VERSION="$1"
OUT_DIR="$2"
DENIAL_SRC_DIR="$3"
BLUELINE_APPS_BIN="$4"
BLUELINE_CHARGER_BIN="${5:-}"
BLUELINED_BIN="${6:-}"

DENIAL_APPS_DIR="${DENIAL_SRC_DIR}/denial-apps"
PHONEWAVE_DIR="${DENIAL_SRC_DIR}/phonewave"
BRAUN_PHONEWAVE_DIR="${DENIAL_SRC_DIR}/phonewave-braun"
if [ ! -d "${BRAUN_PHONEWAVE_DIR}/services/camera/braun" ]; then
  BRAUN_PHONEWAVE_DIR="${PHONEWAVE_DIR}"
fi
REL_DIR="${DENIAL_APPS_DIR}/target/release"

mkdir -p "${OUT_DIR}"
PKG_DIR="$(mktemp -d -t blueline-denial-apps-XXXXXX)"
trap 'rm -rf "${PKG_DIR}"' EXIT

mkdir -p "${PKG_DIR}/DEBIAN" \
  "${PKG_DIR}/usr/lib/denial-apps" \
  "${PKG_DIR}/usr/libexec" \
  "${PKG_DIR}/usr/local/bin" \
  "${PKG_DIR}/usr/bin" \
  "${PKG_DIR}/usr/share/applications" \
  "${PKG_DIR}/usr/share/icons/hicolor/512x512/apps" \
  "${PKG_DIR}/usr/lib/systemd/user/graphical-session.target.wants" \
  "${PKG_DIR}/usr/lib/systemd/user/default.target.wants"

# 1. Pixel Manager native GPUI binary, unified bluelined hardware daemon, and offline charger
install -m 0755 "${BLUELINE_APPS_BIN}" "${PKG_DIR}/usr/lib/denial-apps/blueline-apps"
ln -sf /usr/lib/denial-apps/blueline-apps "${PKG_DIR}/usr/local/bin/pixel-manager"
ln -sf /usr/lib/denial-apps/blueline-apps "${PKG_DIR}/usr/local/bin/blueline-power"
ln -sf /usr/lib/denial-apps/blueline-apps "${PKG_DIR}/usr/local/bin/blueline-ota"
if [ -n "${BLUELINE_CHARGER_BIN}" ] && [ -f "${BLUELINE_CHARGER_BIN}" ]; then
  install -m 0755 "${BLUELINE_CHARGER_BIN}" "${PKG_DIR}/usr/libexec/blueline-charger"
fi
if [ -n "${BLUELINED_BIN}" ] && [ -f "${BLUELINED_BIN}" ]; then
  install -m 0755 "${BLUELINED_BIN}" "${PKG_DIR}/usr/libexec/bluelined"
  ln -sf /usr/libexec/bluelined "${PKG_DIR}/usr/local/bin/bluelinectl"
fi

# 2. Upstream Denial phone apps (calls, camera, messages, messages-notifier, sensors)
for bin in calls camera messages messages-notifier sensors; do
  install -m 0755 "${REL_DIR}/${bin}" "${PKG_DIR}/usr/lib/denial-apps/${bin}"
done
for app in calls camera messages sensors; do
  ln -sf "/usr/lib/denial-apps/${app}" "${PKG_DIR}/usr/bin/${app}"
done

# 3. Desktop entries (rewrite upstream ~/.local/bin path)
for entry in Calls Camera Messages Sensors; do
  app_lower="$(echo "${entry}" | tr '[:upper:]' '[:lower:]')"
  src_desktop="${DENIAL_APPS_DIR}/apps/${app_lower}/org.denialwm.${entry}.desktop"
  if [ -f "${src_desktop}" ]; then
    sed "s|/home/logix/.local/bin/${app_lower}|/usr/lib/denial-apps/${app_lower}|g" \
      "${src_desktop}" > "${PKG_DIR}/usr/share/applications/org.denialwm.${entry}.desktop"
    chmod 0644 "${PKG_DIR}/usr/share/applications/org.denialwm.${entry}.desktop"
  fi
  src_icon="${DENIAL_APPS_DIR}/apps/${app_lower}/org.denialwm.${entry}.png"
  if [ -f "${src_icon}" ]; then
    install -m 0644 "${src_icon}" \
      "${PKG_DIR}/usr/share/icons/hicolor/512x512/apps/org.denialwm.${entry}.png"
  fi
done

# 4. messages-notifier user service
MSG_UNIT="${DENIAL_APPS_DIR}/apps/messages/packaging/messages-notifier.service"
if [ -f "${MSG_UNIT}" ]; then
  sed "s|%h/.local/bin/messages-notifier|/usr/lib/denial-apps/messages-notifier|g" \
    "${MSG_UNIT}" > "${PKG_DIR}/usr/lib/systemd/user/messages-notifier.service"
  chmod 0644 "${PKG_DIR}/usr/lib/systemd/user/messages-notifier.service"
  ln -sf ../messages-notifier.service \
    "${PKG_DIR}/usr/lib/systemd/user/graphical-session.target.wants/messages-notifier.service"
fi

# 5. Phonewave backend daemons (dmail, braun, steinerd, callaudio)
for svc in services/modem/dmail services/sensors/steinerd services/audio/callaudio; do
  echo "==> Installing Phonewave ${svc}..."
  make -C "${PHONEWAVE_DIR}/${svc}" DESTDIR="${PKG_DIR}" PREFIX=/usr install
done
echo "==> Installing Phonewave services/camera/braun..."
make -C "${BRAUN_PHONEWAVE_DIR}/services/camera/braun" DESTDIR="${PKG_DIR}" PREFIX=/usr install

# Override upstream modem-setup (checks only remoteproc name == "modem") with
# blueline's version that also accepts 4080000.remoteproc (qcom,sdm845-mss-pil).
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BLUELINE_MODEM_SETUP="${SCRIPT_DIR}/../../rootfs/overlay/usr/lib/dmail/modem-setup"
if [ -f "${BLUELINE_MODEM_SETUP}" ]; then
  install -m 0755 "${BLUELINE_MODEM_SETUP}" "${PKG_DIR}/usr/lib/dmail/modem-setup"
fi

if [ -f "${PKG_DIR}/usr/lib/systemd/user/callaudio.service" ]; then
  ln -sf ../callaudio.service \
    "${PKG_DIR}/usr/lib/systemd/user/default.target.wants/callaudio.service"
fi

INSTALLED_KB="$(du -s --apparent-size --block-size=1024 "${PKG_DIR}" | awk '{print $1}')"

cat > "${PKG_DIR}/DEBIAN/control" <<EOF
Package: blueline-denial-apps
Version: ${VERSION}
Architecture: arm64
Maintainer: blueline-ci <blueline-ci@github-actions>
Installed-Size: ${INSTALLED_KB}
Section: x11
Priority: optional
Replaces: blueline-overlay
Depends: libc6, libgcc-s1, libxkbcommon0, libwayland-client0, libvulkan1, libfontconfig1, libasound2t64 | libasound2, libpipewire-0.3-0t64 | libpipewire-0.3-0
Recommends: fonts-noto-color-emoji, mesa-vulkan-drivers, wireplumber
Description: Native Denial GPUI apps (power, ota, calls, messages, camera, sensors) and Phonewave services for Pixel 3 (blueline)
EOF

cat > "${PKG_DIR}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e

if command -v systemd-sysusers >/dev/null 2>&1; then
  systemd-sysusers || true
fi

getent group dmail >/dev/null 2>&1 || groupadd -r dmail || true
getent passwd dmail >/dev/null 2>&1 || useradd -r -g dmail -s /usr/sbin/nologin dmail || true
getent group braun >/dev/null 2>&1 || groupadd -r braun || true
getent passwd braun >/dev/null 2>&1 || useradd -r -g braun -G video,render -s /usr/sbin/nologin braun || true

if id debian >/dev/null 2>&1; then
  usermod -aG dmail,video,render debian || true
fi

if [ -d /run/systemd/system ]; then
  systemctl daemon-reload || true
  # Avoid QRTR QMI / rmnet_ipa0 contention between ModemManager and Phonewave dmail
  systemctl disable --now ModemManager.service 2>/dev/null || true
  systemctl mask ModemManager.service 2>/dev/null || true
  for unit in dmail.service braun.service steinerd.service; do
    systemctl enable "${unit}" || true
    systemctl try-restart "${unit}" || systemctl start "${unit}" || true
  done
  # Replace legacy split daemons with unified bluelined.service
  for legacy in blueline-charge-guard.service blueline-autobrightness.service blueline-gnss.path blueline-gnss.service blueline-nfc.path blueline-nfc.service; do
    systemctl disable --now "${legacy}" 2>/dev/null || true
  done
  if [ -f /etc/systemd/system/bluelined.service ]; then
    systemctl enable bluelined.service || true
    systemctl try-restart bluelined.service || systemctl start bluelined.service || true
  fi
else
  systemctl disable ModemManager.service 2>/dev/null || true
  systemctl mask ModemManager.service 2>/dev/null || true
  for unit in dmail.service braun.service steinerd.service; do
    systemctl enable "${unit}" || true
  done
fi

exit 0
EOF
chmod 0755 "${PKG_DIR}/DEBIAN/postinst"

OUT_DEB="${OUT_DIR}/blueline-denial-apps_${VERSION}_arm64.deb"
dpkg-deb --root-owner-group -Zzstd -z9 --build "${PKG_DIR}" "${OUT_DEB}"
ls -lh "${OUT_DEB}"
