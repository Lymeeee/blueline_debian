#!/usr/bin/env bash
# Package tz-qsee-fingerprintd (daemon + blueline_fpc plugin + systemd/dbus/modules-load)
# into tz-qsee-fingerprintd_<version>_arm64.deb without colliding with Debian's fprintd files.
set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "Usage: $0 <version> <out_dir> <tzfp_src_dir> <stage_dir>" >&2
  exit 1
fi

VERSION="$1"
OUT_DIR="$2"
SRC_DIR="$3"
STAGE_DIR="$4"

mkdir -p "${OUT_DIR}"
PKG_DIR="$(mktemp -d -t tz-qsee-fingerprintd-XXXXXX)"
trap 'rm -rf "${PKG_DIR}"' EXIT

mkdir -p "${PKG_DIR}/DEBIAN" \
  "${PKG_DIR}/usr/lib/systemd/system" \
  "${PKG_DIR}/usr/share/dbus-1/system.d" \
  "${PKG_DIR}/etc/tz-qsee-fingerprintd" \
  "${PKG_DIR}/etc/modules-load.d"

cp -a "${STAGE_DIR}/." "${PKG_DIR}/"

# Strip Alias=fprintd.service so systemctl enable never collides with Debian's fprintd unit
grep -v '^Alias=fprintd\.service' "${SRC_DIR}/data/tz-qsee-fingerprintd.service" \
  > "${PKG_DIR}/usr/lib/systemd/system/tz-qsee-fingerprintd.service"
chmod 0644 "${PKG_DIR}/usr/lib/systemd/system/tz-qsee-fingerprintd.service"

# Use a distinct filename in system.d/ to avoid overwriting Debian fprintd's net.reactivated.Fprint.conf
install -Dm644 "${SRC_DIR}/data/dbus-1/net.reactivated.Fprint.conf" \
  "${PKG_DIR}/usr/share/dbus-1/system.d/tz-qsee-fingerprintd.conf"

install -Dm644 "${SRC_DIR}/data/tz-qsee-fingerprintd.conf" \
  "${PKG_DIR}/etc/tz-qsee-fingerprintd/tz-qsee-fingerprintd.conf"

printf 'qcom_qseecom_mobile\n' > "${PKG_DIR}/etc/modules-load.d/qcom-qseecom-mobile.conf"
chmod 0644 "${PKG_DIR}/etc/modules-load.d/qcom-qseecom-mobile.conf"

INSTALLED_KB="$(du -s --apparent-size --block-size=1024 "${PKG_DIR}" | awk '{print $1}')"

cat > "${PKG_DIR}/DEBIAN/control" <<EOF
Package: tz-qsee-fingerprintd
Version: ${VERSION}
Architecture: arm64
Maintainer: blueline-ci <blueline-ci@github-actions>
Installed-Size: ${INSTALLED_KB}
Section: utils
Priority: optional
Depends: libc6, libglib2.0-0t64 | libglib2.0-0, dbus
Description: Qualcomm TrustZone QSEE fingerprint daemon and Pixel 3 FPC1270 plugin
 Exports net.reactivated.Fprint over D-Bus backed by /dev/qseecom_mobile and
 TrustZone split-ELF TAs (fpctzappfingerprint + keymaster64) on Pixel 3 (blueline).
EOF

cat > "${PKG_DIR}/DEBIAN/conffiles" <<'EOF'
/etc/tz-qsee-fingerprintd/tz-qsee-fingerprintd.conf
/etc/modules-load.d/qcom-qseecom-mobile.conf
EOF

cat > "${PKG_DIR}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e

mkdir -p /var/lib/tz-qsee-fingerprintd/templates
chmod 0700 /var/lib/tz-qsee-fingerprintd /var/lib/tz-qsee-fingerprintd/templates

if [ -d /run/systemd/system ]; then
  modprobe qcom_qseecom_mobile 2>/dev/null || true
  systemctl daemon-reload || true
  systemctl disable --now fprintd.service 2>/dev/null || true
  systemctl mask fprintd.service 2>/dev/null || true
  systemctl enable tz-qsee-fingerprintd.service || true
  systemctl try-restart tz-qsee-fingerprintd.service || systemctl start tz-qsee-fingerprintd.service || true
else
  systemctl disable fprintd.service 2>/dev/null || true
  systemctl mask fprintd.service 2>/dev/null || true
  systemctl enable tz-qsee-fingerprintd.service || true
fi

exit 0
EOF
chmod 0755 "${PKG_DIR}/DEBIAN/postinst"

OUT_DEB="${OUT_DIR}/tz-qsee-fingerprintd_${VERSION}_arm64.deb"
dpkg-deb --root-owner-group -Zzstd -z9 --build "${PKG_DIR}" "${OUT_DEB}"
ls -lh "${OUT_DEB}"
