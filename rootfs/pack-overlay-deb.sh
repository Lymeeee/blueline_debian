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

# Avoid dpkg file ownership conflicts with upstream/sibling packages:
# - /etc/plymouth/plymouthd.conf is owned by plymouth
# - /etc/default/zramswap is owned by zram-tools
# - /usr/lib/dmail/modem-setup is owned by blueline-denial-apps
mkdir -p "${PKG_DIR}/usr/share/blueline/defaults"
if [ -f "${PKG_DIR}/etc/plymouth/plymouthd.conf" ]; then
  mv "${PKG_DIR}/etc/plymouth/plymouthd.conf" "${PKG_DIR}/usr/share/blueline/defaults/plymouthd.conf"
  rmdir "${PKG_DIR}/etc/plymouth" 2>/dev/null || true
fi
if [ -f "${PKG_DIR}/etc/default/zramswap" ]; then
  mv "${PKG_DIR}/etc/default/zramswap" "${PKG_DIR}/usr/share/blueline/defaults/zramswap"
  rmdir "${PKG_DIR}/etc/default" 2>/dev/null || true
fi
rm -f "${PKG_DIR}/usr/lib/dmail/modem-setup"
rmdir "${PKG_DIR}/usr/lib/dmail" 2>/dev/null || true

chmod 755 \
  "${PKG_DIR}/usr/local/bin/blueline-haptic" \
  "${PKG_DIR}/usr/local/bin/blueline-spectral" \
  "${PKG_DIR}/usr/local/bin/blueline-titanm" \
  "${PKG_DIR}/usr/local/sbin/blueline-active-edge" \
  "${PKG_DIR}/usr/local/sbin/blueline-autobrightness.py" \
  "${PKG_DIR}/usr/local/sbin/blueline-color-init.sh" \
  "${PKG_DIR}/usr/local/sbin/blueline-gnss.py" \
  "${PKG_DIR}/usr/local/sbin/blueline-nfc.py" \
  "${PKG_DIR}/usr/local/sbin/blueline-ota-apply" \
  "${PKG_DIR}/usr/local/sbin/blueline-sched-tune.sh" \
  "${PKG_DIR}/usr/local/sbin/blueline-usb-gadget.sh" \
  "${PKG_DIR}/usr/local/sbin/blueline-wifi-fix.sh" \
  "${PKG_DIR}/usr/lib/systemd/system-sleep/blueline-resume.sh" \
  "${PKG_DIR}/usr/lib/systemd/system-sleep/blueline-usb-sleep.sh" \
  "${PKG_DIR}/usr/lib/systemd/system-generators/blueline-lpcharge-generator"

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
Depends: plymouth, plymouth-themes
Maintainer: blueline-ci <blueline-ci@github-actions>
Description: Pixel 3 (blueline) Debian overlay configs, services, UCM2, and OTA helper
 Systemd bringup services, ALSA UCM2 profiles, modprobe rules, and the
 Blueline OTA apply helper.
EOF

cat > "${PKG_DIR}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ -f /usr/share/blueline/defaults/zramswap ]; then
  install -Dm644 /usr/share/blueline/defaults/zramswap /etc/default/zramswap
fi
if command -v plymouth-set-default-theme >/dev/null 2>&1; then
  plymouth-set-default-theme blueline 2>/dev/null || true
fi
if [ -f /usr/share/blueline/defaults/plymouthd.conf ]; then
  install -Dm644 /usr/share/blueline/defaults/plymouthd.conf /etc/plymouth/plymouthd.conf
fi
# Clean up broken --retain-splash override if upgraded from a5d4143
rm -f /etc/systemd/system/plymouth-quit.service.d/retain-splash.conf
rmdir /etc/systemd/system/plymouth-quit.service.d 2>/dev/null || true
# Clean up temporary braun --cpu override (Adreno 630 headless Vulkan compute runs ~28 fps)
rm -f /etc/systemd/system/braun.service.d/blueline.conf
rmdir /etc/systemd/system/braun.service.d 2>/dev/null || true
if [ -d /run/systemd/system ]; then
  systemd-tmpfiles --create /usr/lib/tmpfiles.d/blueline-power.conf 2>/dev/null || \
    install -d -m 2775 -o root -g plugdev /var/lib/blueline || true
  systemctl daemon-reload || true
  udevadm control --reload-rules 2>/dev/null || true
  udevadm trigger --subsystem-match=leds 2>/dev/null || true
  udevadm trigger --subsystem-match=citadel 2>/dev/null || true
  systemctl try-restart braun.service || true
  systemctl enable blueline-usb-gadget.service || true
  systemctl enable blueline-camera-fix.service || true
  systemctl enable blueline-wifi-fix.service || true
  systemctl enable blueline-sched-tune.service || true
  systemctl enable blueline-charge-guard.service || true
  systemctl enable --now blueline-autobrightness.service || true
  systemctl enable --now blueline-gnss.path || true
  systemctl enable --now blueline-nfc.path || true
  sysctl -p /etc/sysctl.d/90-blueline-sched.conf 2>/dev/null || true
  systemctl restart blueline-sched-tune.service || true
  if [ -x /usr/libexec/blueline-charger ]; then
    systemctl try-restart blueline-charge-guard.service || systemctl start blueline-charge-guard.service || true
  fi
fi
/usr/local/sbin/blueline-color-init.sh || true
EOF
chmod 755 "${PKG_DIR}/DEBIAN/postinst"

OUT_DEB="${OUT_DIR}/blueline-overlay_${VERSION}_arm64.deb"
dpkg-deb --build --root-owner-group "${PKG_DIR}" "${OUT_DEB}"
ls -lh "${OUT_DEB}"
