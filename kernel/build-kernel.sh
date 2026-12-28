#!/usr/bin/env bash
set -euo pipefail

KERNEL_TAG="${KERNEL_TAG:-sdm845-7.3.7-r0}"
KERNEL_REPO_ARCHIVE="${KERNEL_REPO_ARCHIVE:-https://gitlab.com/sdm845-mainline/linux/-/archive/${KERNEL_TAG}/linux-${KERNEL_TAG}.tar.gz}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
WORK_DIR="${WORK_DIR:-${ROOT_DIR}/work/kernel}"
OUT_DIR="${OUT_DIR:-${ROOT_DIR}/out/kernel}"

mkdir -p "${WORK_DIR}" "${OUT_DIR}"

echo "==> Downloading sdm845-mainline kernel (${KERNEL_TAG})..."
TARBALL="${WORK_DIR}/linux-${KERNEL_TAG}.tar.gz"
if [ ! -f "${TARBALL}" ]; then
  curl -fL --retry 3 "${KERNEL_REPO_ARCHIVE}" -o "${TARBALL}"
fi

SRC_DIR="${WORK_DIR}/linux-${KERNEL_TAG}"
if [ ! -d "${SRC_DIR}" ]; then
  tar -xzf "${TARBALL}" -C "${WORK_DIR}"
fi

cd "${SRC_DIR}"

if [ -d "${SCRIPT_DIR}/patches" ]; then
  shopt -s nullglob
  for p in "${SCRIPT_DIR}/patches/"*.patch; do
    echo "==> Applying patch: $(basename "${p}")"
    if ! patch -p1 --forward < "${p}"; then
      echo "ERROR: Patch failed: $(basename "${p}")" >&2
      find . -name '*.rej' -exec sh -c 'echo "=== $1 ==="; cat "$1"' _ {} \;
      exit 1
    fi
  done
  shopt -u nullglob
fi

echo "==> Preparing .config from pmaports sdm845 baseline + Debian fragment..."
cp "${SCRIPT_DIR}/config-sdm845.aarch64" .config
./scripts/kconfig/merge_config.sh -m .config "${SCRIPT_DIR}/debian-blueline.fragment"

export ARCH=arm64
export LLVM=1
if [ "$(uname -m)" != "aarch64" ]; then
  export CROSS_COMPILE=aarch64-linux-gnu-
fi
export KBUILD_BUILD_USER=blueline-ci
export KBUILD_BUILD_HOST=github-actions

make olddefconfig
# Ensure localversion is clean and debug/BTF stays disabled for fast CI builds
./scripts/config --set-str LOCALVERSION "-blueline"
./scripts/config --disable LOCALVERSION_AUTO
./scripts/config --enable DEBUG_INFO_NONE
./scripts/config --disable DEBUG_INFO
./scripts/config --disable DEBUG_INFO_DWARF5
./scripts/config --disable DEBUG_INFO_BTF
./scripts/config --disable DEBUG_INFO_BTF_MODULES
make olddefconfig
grep -E 'CONFIG_DEBUG_INFO' .config || true

echo "==> Building Image.gz, modules, and blueline DTB in parallel..."
MAKE_CC_ARGS=()
if command -v ccache >/dev/null 2>&1; then
  MAKE_CC_ARGS=(CC="ccache clang")
  export CCACHE_COMPRESS=1
  export CCACHE_MAXSIZE="${CCACHE_MAXSIZE:-2G}"
  export CCACHE_SLOPPINESS="file_macro,locale,time_macros"
  export CCACHE_BASEDIR="${ROOT_DIR}"
  ccache -z || true
fi
make -j"$(nproc)" "${MAKE_CC_ARGS[@]}" Image.gz modules qcom/sdm845-google-blueline.dtb
if [ -d "${ROOT_DIR}/fingerprint/qcom-qseecom-mobile" ]; then
  echo "==> Building qcom_qseecom_mobile.ko against kernel tree..."
  make -j"$(nproc)" "${MAKE_CC_ARGS[@]}" M="${ROOT_DIR}/fingerprint/qcom-qseecom-mobile" modules
fi
if [ -d "${ROOT_DIR}/drivers/p9221-blueline" ]; then
  echo "==> Building p9221_blueline.ko against kernel tree..."
  make -j"$(nproc)" "${MAKE_CC_ARGS[@]}" M="${ROOT_DIR}/drivers/p9221-blueline" modules
fi
if [ -d "${ROOT_DIR}/drivers/cs40l20-blueline" ]; then
  echo "==> Building cs40l20_blueline.ko against kernel tree..."
  make -j"$(nproc)" "${MAKE_CC_ARGS[@]}" M="${ROOT_DIR}/drivers/cs40l20-blueline" modules
fi
if command -v ccache >/dev/null 2>&1; then
  ccache -s || true
fi

KREL="$(cat include/config/kernel.release)"
PKG_NAME="linux-image-${KREL}"
PKG_DIR="${WORK_DIR}/pkg-${PKG_NAME}"
rm -rf "${PKG_DIR}"
mkdir -p "${PKG_DIR}/DEBIAN" "${PKG_DIR}/boot/dtbs/${KREL}/qcom"

echo "==> Installing kernel, DTB, and stripped modules into ${PKG_DIR}..."
install -Dm644 arch/arm64/boot/Image.gz "${PKG_DIR}/boot/vmlinuz-${KREL}"
install -Dm644 System.map "${PKG_DIR}/boot/System.map-${KREL}"
install -Dm644 .config "${PKG_DIR}/boot/config-${KREL}"
install -Dm644 arch/arm64/boot/dts/qcom/sdm845-google-blueline.dtb \
  "${PKG_DIR}/boot/dtbs/${KREL}/qcom/sdm845-google-blueline.dtb"

make -j"$(nproc)" modules_install \
  INSTALL_MOD_PATH="${PKG_DIR}/usr" \
  INSTALL_MOD_STRIP=1
if [ -d "${ROOT_DIR}/fingerprint/qcom-qseecom-mobile" ]; then
  make M="${ROOT_DIR}/fingerprint/qcom-qseecom-mobile" \
    INSTALL_MOD_PATH="${PKG_DIR}/usr" \
    INSTALL_MOD_STRIP=1 modules_install
fi
if [ -d "${ROOT_DIR}/drivers/p9221-blueline" ]; then
  make M="${ROOT_DIR}/drivers/p9221-blueline" \
    INSTALL_MOD_PATH="${PKG_DIR}/usr" \
    INSTALL_MOD_STRIP=1 modules_install
fi
if [ -d "${ROOT_DIR}/drivers/cs40l20-blueline" ]; then
  make M="${ROOT_DIR}/drivers/cs40l20-blueline" \
    INSTALL_MOD_PATH="${PKG_DIR}/usr" \
    INSTALL_MOD_STRIP=1 modules_install
fi

# Remove dangling build/source symlinks pointing to CI build tree
rm -f "${PKG_DIR}/usr/lib/modules/${KREL}/build" "${PKG_DIR}/usr/lib/modules/${KREL}/source"

cat > "${PKG_DIR}/DEBIAN/control" <<EOF
Package: ${PKG_NAME}
Version: 1
Section: kernel
Priority: optional
Architecture: arm64
Maintainer: blueline-ci <blueline-ci@github-actions>
Provides: linux-image
Description: Mainline sdm845 Linux kernel (${KREL}) for Google Pixel 3 (blueline)
 Built from sdm845-mainline/linux (${KERNEL_TAG}) for Debian arm64.
EOF

cat > "${PKG_DIR}/DEBIAN/postinst" <<EOF
#!/bin/sh
set -e
for m in p9221_blueline cs40l20_blueline qcom_qseecom_mobile; do
  if [ -f "/lib/modules/${KREL}/updates/\${m}.ko.zst" ] && [ -f "/lib/modules/${KREL}/updates/\${m}.ko" ]; then
    rm -f "/lib/modules/${KREL}/updates/\${m}.ko"
  fi
done
depmod -a "${KREL}" || true
if command -v update-initramfs >/dev/null 2>&1; then
  update-initramfs -c -k "${KREL}" || update-initramfs -u -k "${KREL}"
fi
exit 0
EOF
chmod 0755 "${PKG_DIR}/DEBIAN/postinst"

cat > "${PKG_DIR}/DEBIAN/postrm" <<EOF
#!/bin/sh
set -e
if [ "\$1" = "purge" ] || [ "\$1" = "remove" ]; then
  if command -v update-initramfs >/dev/null 2>&1; then
    update-initramfs -d -k "${KREL}" || true
  fi
fi
exit 0
EOF
chmod 0755 "${PKG_DIR}/DEBIAN/postrm"

echo "==> Building ${PKG_NAME}_1_arm64.deb with dpkg-deb..."
dpkg-deb --root-owner-group --build "${PKG_DIR}" "${OUT_DIR}/${PKG_NAME}_1_arm64.deb"

echo "==> Collecting kernel artifacts into ${OUT_DIR}..."
cp -v arch/arm64/boot/Image.gz "${OUT_DIR}/Image.gz"
cp -v arch/arm64/boot/dts/qcom/sdm845-google-blueline.dtb "${OUT_DIR}/sdm845-google-blueline.dtb"
cp -v include/config/kernel.release "${OUT_DIR}/kernel.release"

ls -lh "${OUT_DIR}"
