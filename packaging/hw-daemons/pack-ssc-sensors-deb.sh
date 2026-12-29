#!/usr/bin/env bash
# Package libssc + SSC-enabled iio-sensor-proxy into a drop-in Debian .deb
# (Package: iio-sensor-proxy, epoch 1:) so dpkg -i upgrades cleanly over stock
# Debian iio-sensor-proxy and apt upgrade never clobbers Qualcomm SSC support.
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "Usage: $0 <upstream_ver> <out_dir> <stage_dir>" >&2
  exit 1
fi

UPSTREAM_VER="$1"
OUT_DIR="$2"
STAGE_DIR="$3"
DEB_VERSION="1:${UPSTREAM_VER}"

mkdir -p "${OUT_DIR}"
PKG_DIR="$(mktemp -d -t iio-sensor-proxy-ssc-XXXXXX)"
trap 'rm -rf "${PKG_DIR}"' EXIT

mkdir -p "${PKG_DIR}/DEBIAN"
cp -a "${STAGE_DIR}/." "${PKG_DIR}/"

# Remove development headers/pkgconfig/static libs not needed at runtime
rm -rf "${PKG_DIR}/usr/include" \
       "${PKG_DIR}/usr/lib/aarch64-linux-gnu/pkgconfig" \
       "${PKG_DIR}/usr/lib/pkgconfig" \
       "${PKG_DIR}/usr/share/gtk-doc"

INSTALLED_KB="$(du -s --apparent-size --block-size=1024 "${PKG_DIR}" | awk '{print $1}')"

cat > "${PKG_DIR}/DEBIAN/control" <<EOF
Package: iio-sensor-proxy
Version: ${DEB_VERSION}
Architecture: arm64
Maintainer: blueline-ci <blueline-ci@github-actions>
Installed-Size: ${INSTALLED_KB}
Section: utils
Priority: optional
Depends: libc6, libglib2.0-0t64 | libglib2.0-0, libgudev-1.0-0, libqmi-glib5, libqrtr-glib0, libprotobuf-c1, libpolkit-gobject-1-0, udev
Description: IIO sensors to D-Bus proxy with Qualcomm SSC (libssc) support for Pixel 3
 Bundles libssc and iio-sensor-proxy built with -Dssc-support=enabled so
 Qualcomm SLPI sensors (accel/proximity/light/compass) work over FastRPC.
EOF

cat > "${PKG_DIR}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e

ldconfig || true
if [ -d /run/systemd/system ]; then
  udevadm control --reload-rules 2>/dev/null || true
  systemctl daemon-reload || true
  systemctl enable iio-sensor-proxy.service || true
  systemctl try-restart iio-sensor-proxy.service || true
else
  systemctl enable iio-sensor-proxy.service || true
fi

exit 0
EOF
chmod 0755 "${PKG_DIR}/DEBIAN/postinst"

OUT_DEB="${OUT_DIR}/iio-sensor-proxy_${UPSTREAM_VER}_arm64.deb"
dpkg-deb --root-owner-group -Zzstd -z9 --build "${PKG_DIR}" "${OUT_DEB}"
ls -lh "${OUT_DEB}"
