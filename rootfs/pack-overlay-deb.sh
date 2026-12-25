#!/usr/bin/env bash
# Package rootfs/overlay (services, UCM2, OTA app, scripts) into a standard
# blueline-overlay_<version>_arm64.deb so OTA can update userland configs cleanly.
set -euo pipefail

VERSION="${1:-0.1.0}"
OUT_DIR="${2:-out/ota}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT

PKG_DIR="${WORK_DIR}/blueline-overlay_${VERSION}_arm64"
mkdir -p "${PKG_DIR}/DEBIAN" "${OUT_DIR}"

cp -a "${SCRIPT_DIR}/overlay/." "${PKG_DIR}/"
chmod 755 \
  "${PKG_DIR}/usr/local/sbin/blueline-color-init.sh" \
  "${PKG_DIR}/usr/local/sbin/blueline-ota-apply" \
  "${PKG_DIR}/usr/local/sbin/blueline-sched-tune.sh" \
  "${PKG_DIR}/usr/local/sbin/blueline-usb-gadget.sh" \
  "${PKG_DIR}/usr/local/sbin/blueline-wifi-fix.sh" \
  "${PKG_DIR}/usr/lib/systemd/system-sleep/blueline-resume.sh" \
  "${PKG_DIR}/usr/lib/systemd/system-sleep/blueline-usb-sleep.sh"

mkdir -p "${PKG_DIR}/usr/share/alsa/ucm2/conf.d/sdm845"
ln -sf "../../Google/blueline/Pixel 3.conf" "${PKG_DIR}/usr/share/alsa/ucm2/conf.d/sdm845/Pixel 3.conf"
ln -sf "../../Google/blueline/Pixel 3.conf" "${PKG_DIR}/usr/share/alsa/ucm2/conf.d/sdm845/P3.conf"
ln -sf "../../Google/blueline/Pixel 3.conf" "${PKG_DIR}/usr/share/alsa/ucm2/conf.d/sdm845/Google Pixel 3.conf"
ln -sf "../../Google/blueline/Pixel 3.conf" "${PKG_DIR}/usr/share/alsa/ucm2/conf.d/sdm845/G3.conf"

cat > "${PKG_DIR}/DEBIAN/control" <<EOF
Package: blueline-overlay
Version: ${VERSION}
Section: admin
Priority: optional
Architecture: arm64
Maintainer: blueline-ci <blueline-ci@github-actions>
Description: Pixel 3 (blueline) Debian overlay configs, services, UCM2, and OTA helper
 Systemd bringup services, ALSA UCM2 profiles, modprobe rules, and the
 Blueline OTA apply helper.
EOF

cat > "${PKG_DIR}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ -d /run/systemd/system ]; then
  systemctl daemon-reload || true
  systemctl enable blueline-usb-gadget.service || true
  systemctl enable blueline-camera-fix.service || true
  systemctl enable blueline-wifi-fix.service || true
  systemctl enable blueline-sched-tune.service || true
  sysctl -p /etc/sysctl.d/90-blueline-sched.conf 2>/dev/null || true
  systemctl restart blueline-sched-tune.service || true
fi
/usr/local/sbin/blueline-color-init.sh || true
EOF
chmod 755 "${PKG_DIR}/DEBIAN/postinst"

OUT_DEB="${OUT_DIR}/blueline-overlay_${VERSION}_arm64.deb"
dpkg-deb --build --root-owner-group "${PKG_DIR}" "${OUT_DEB}"
ls -lh "${OUT_DEB}"
