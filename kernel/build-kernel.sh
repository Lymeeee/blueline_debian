#!/usr/bin/env bash
set -euo pipefail

KERNEL_TAG="${KERNEL_TAG:-sdm845-7.1-rc1-r0}"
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

echo "==> Preparing .config from pmaports sdm845 baseline + Debian fragment..."
cp "${SCRIPT_DIR}/config-sdm845.aarch64" .config
./scripts/kconfig/merge_config.sh -m .config "${SCRIPT_DIR}/debian-blueline.fragment"

export ARCH=arm64
export LLVM=1
export CROSS_COMPILE=aarch64-linux-gnu-
export KBUILD_BUILD_USER=blueline-ci
export KBUILD_BUILD_HOST=github-actions
export KDEB_PKGVERSION="${KDEB_PKGVERSION:-1}"
export DEB_BUILD_OPTIONS="noddebs nocheck parallel=$(nproc)"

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
make -j"$(nproc)" Image.gz modules qcom/sdm845-google-blueline.dtb

echo "==> Packaging Debian kernel .deb packages..."
make -j"$(nproc)" DPKG_FLAGS="-d -j$(nproc)" bindeb-pkg

echo "==> Collecting build artifacts into ${OUT_DIR}..."
cp -v arch/arm64/boot/Image.gz "${OUT_DIR}/Image.gz"
cp -v arch/arm64/boot/dts/qcom/sdm845-google-blueline.dtb "${OUT_DIR}/sdm845-google-blueline.dtb"
cp -v include/config/kernel.release "${OUT_DIR}/kernel.release"

# Collect generated .deb files (exclude dbg packages if any)
find "${WORK_DIR}" -maxdepth 1 -type f -name 'linux-image-*.deb' ! -name '*-dbg_*.deb' -exec cp -v {} "${OUT_DIR}/" \;
find "${WORK_DIR}" -maxdepth 1 -type f -name 'linux-headers-*.deb' -exec cp -v {} "${OUT_DIR}/" \;

ls -lh "${OUT_DIR}"
