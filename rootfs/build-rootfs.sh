#!/usr/bin/env bash
set -euo pipefail

SUITE="${SUITE:-trixie}"
PROFILE="${PROFILE:-denial}"
HOSTNAME_VAL="${HOSTNAME_VAL:-blueline}"
DEFAULT_USER="${DEFAULT_USER:-debian}"
DEFAULT_PASS="${DEFAULT_PASS:-debian}"
DEBIAN_MIRROR="${DEBIAN_MIRROR:-http://deb.debian.org/debian}"
IMAGE_SIZE_MB="${IMAGE_SIZE_MB:-}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
KERNEL_OUT_DIR="${KERNEL_OUT_DIR:-${ROOT_DIR}/out/kernel}"
APPS_OUT_DIR="${APPS_OUT_DIR:-${ROOT_DIR}/out/denial-apps}"
DROIDLOOM_OUT_DIR="${DROIDLOOM_OUT_DIR:-${ROOT_DIR}/out/droidloom}"
HW_DAEMONS_OUT_DIR="${HW_DAEMONS_OUT_DIR:-${ROOT_DIR}/out/hw-daemons}"
WORK_DIR="${WORK_DIR:-${ROOT_DIR}/work/rootfs-${PROFILE}}"
OUT_DIR="${OUT_DIR:-${ROOT_DIR}/out/images}"

ROOTFS_DIR="${WORK_DIR}/rootfs"
mkdir -p "${WORK_DIR}" "${OUT_DIR}"
rm -rf "${ROOTFS_DIR}"

# Base packages from pure Debian mainline (trixie)
BASE_PKGS=(
  systemd-sysv
  systemd-timesyncd
  systemd-resolved
  initramfs-tools
  plymouth
  plymouth-themes
  udev
  dbus
  sudo
  kbd
  locales
  openssh-server
  network-manager
  wpasupplicant
  wireless-regdb
  iw
  modemmanager
  libqmi-utils
  usbutils
  bluez
  iio-sensor-proxy
  libprotobuf-c1
  hexagonrpcd
  upower
  geoclue-2.0
  fprintd
  libpam-fprintd
  python3-gi
  gir1.2-gtk-3.0
  gir1.2-gtk-4.0
  gir1.2-adw-1
  pkexec
  libcamera-tools
  libcamera-ipa
  libspa-0.2-libcamera
  v4l-utils
  callaudiod
  ca-certificates
  curl
  vim
  nano
  less
  htop
  iproute2
  iputils-ping
  parted
  e2fsprogs
  erofs-utils
  dosfstools
  zram-tools
  zstd
  nftables
  iptables
  adb
  fonts-noto-color-emoji
  alsa-utils
  alsa-ucm-conf
  qrtr-tools
  rmtfs
  protection-domain-mapper
  tqftpserv
  qbootctl
  droid-juicer
  firmware-qcom-soc
)

PROFILE_PKGS=()
case "${PROFILE}" in
  cli)
    IMAGE_SIZE_MB="${IMAGE_SIZE_MB:-2048}"
    ;;
  denial)
    IMAGE_SIZE_MB="${IMAGE_SIZE_MB:-8192}"
    PROFILE_PKGS=(
      kitty
      thunar
      gvfs
      firefox-esr
      pipewire
      pipewire-audio
      wireplumber
      mesa-vulkan-drivers
      xdg-desktop-portal
      xdg-desktop-portal-gtk
      polkitd
      pkexec
      python3-gi
      gir1.2-gtk-4.0
      gir1.2-adw-1
      fonts-noto-cjk
      fonts-dejavu
    )
    ;;
  phosh)
    PROFILE_PKGS=(
      phosh-core
      phosh-plugins
      phosh-mobile-settings
      squeekboard
      gnome-terminal
      firefox-esr
      gnome-snapshot
      pipewire-audio
      pkexec
      python3-gi
      gir1.2-gtk-4.0
      gir1.2-adw-1
      fonts-noto-cjk
      fonts-dejavu
    )
    ;;
  sway)
    PROFILE_PKGS=(
      sway
      foot
      waybar
      wmenu
      seatd
      pipewire-audio
      polkitd
      pkexec
      python3-gi
      gir1.2-gtk-4.0
      gir1.2-adw-1
      fonts-noto-cjk
      fonts-dejavu
    )
    ;;
  gnome)
    IMAGE_SIZE_MB="${IMAGE_SIZE_MB:-6144}"
    PROFILE_PKGS=(
      gnome-core
      gdm3
      pipewire-audio
      pkexec
      python3-gi
      gir1.2-gtk-4.0
      gir1.2-adw-1
      fonts-noto-cjk
      fonts-dejavu
    )
    ;;
  *)
    echo "Unsupported PROFILE: ${PROFILE} (expected: cli | denial | phosh | sway | gnome)" >&2
    exit 1
    ;;
esac

IMAGE_SIZE_MB="${IMAGE_SIZE_MB:-4096}"

INCLUDE_LIST="$(IFS=,; echo "${BASE_PKGS[*]}${PROFILE_PKGS:+,${PROFILE_PKGS[*]}}")"

echo "==> Bootstrapping pure Debian ${SUITE} (arm64, profile=${PROFILE})..."
mmdebstrap \
  --arch=arm64 \
  --variant=minbase \
  --components="main,contrib,non-free,non-free-firmware" \
  --include="${INCLUDE_LIST}" \
  "${SUITE}" \
  "${ROOTFS_DIR}" \
  "${DEBIAN_MIRROR}"

echo "==> Applying overlay configuration..."
cp -a "${SCRIPT_DIR}/overlay/." "${ROOTFS_DIR}/"
chmod +x "${ROOTFS_DIR}/usr/local/bin/blueline-haptic"
chmod +x "${ROOTFS_DIR}/usr/local/bin/blueline-spectral"
chmod +x "${ROOTFS_DIR}/usr/local/bin/blueline-titanm"
chmod +x "${ROOTFS_DIR}/usr/local/sbin/blueline-active-edge"
chmod +x "${ROOTFS_DIR}/usr/local/sbin/blueline-autobrightness.py"
chmod +x "${ROOTFS_DIR}/usr/local/sbin/blueline-color-init.sh"
chmod +x "${ROOTFS_DIR}/usr/local/sbin/blueline-gnss.py"
chmod +x "${ROOTFS_DIR}/usr/local/sbin/blueline-nfc.py"
chmod +x "${ROOTFS_DIR}/usr/local/sbin/blueline-ota-apply"
chmod +x "${ROOTFS_DIR}/usr/local/sbin/blueline-sched-tune.sh"
chmod +x "${ROOTFS_DIR}/usr/local/sbin/blueline-usb-gadget.sh"
chmod +x "${ROOTFS_DIR}/usr/local/sbin/blueline-wifi-fix.sh"
chmod +x "${ROOTFS_DIR}/usr/lib/systemd/system-sleep/blueline-resume.sh"
chmod +x "${ROOTFS_DIR}/usr/lib/systemd/system-sleep/blueline-usb-sleep.sh"
chmod +x "${ROOTFS_DIR}/usr/lib/systemd/system-generators/blueline-lpcharge-generator"
cat > "${ROOTFS_DIR}/etc/blueline-ota-version" <<EOF
{
  "version": "${OTA_VERSION:-dev}",
  "commit": "${OTA_COMMIT:-}",
  "kernel_tag": "${KERNEL_TAG:-}",
  "profile": "${PROFILE}",
  "published_at": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}
EOF
mkdir -p "${ROOTFS_DIR}/usr/share/alsa/ucm2/conf.d/sdm845"
ln -sf "../../Google/blueline/Pixel 3.conf" "${ROOTFS_DIR}/usr/share/alsa/ucm2/conf.d/sdm845/Pixel 3.conf"
ln -sf "../../Google/blueline/Pixel 3.conf" "${ROOTFS_DIR}/usr/share/alsa/ucm2/conf.d/sdm845/P3.conf"
ln -sf "../../Google/blueline/Pixel 3.conf" "${ROOTFS_DIR}/usr/share/alsa/ucm2/conf.d/sdm845/Google Pixel 3.conf"
ln -sf "../../Google/blueline/Pixel 3.conf" "${ROOTFS_DIR}/usr/share/alsa/ucm2/conf.d/sdm845/G3.conf"

echo "==> Installing Pixel 3 (blueline) firmware blobs into /lib/firmware..."
FW_CACHE="${WORK_DIR}/fw-cache"
mkdir -p "${FW_CACHE}" \
  "${ROOTFS_DIR}/lib/firmware/qcom/sdm845/Google/blueline" \
  "${ROOTFS_DIR}/lib/firmware/qca/Google/blueline" \
  "${ROOTFS_DIR}/lib/firmware/ath10k/WCN3990/hw1.0"

curl -fL --retry 3 "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/qcom/a630_sqe.fw" \
  -o "${ROOTFS_DIR}/lib/firmware/qcom/a630_sqe.fw"
curl -fL --retry 3 "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/qcom/a630_gmu.bin" \
  -o "${ROOTFS_DIR}/lib/firmware/qcom/a630_gmu.bin"
curl -fL --retry 3 "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/ath10k/WCN3990/hw1.0/firmware-5.bin" \
  -o "${ROOTFS_DIR}/lib/firmware/ath10k/WCN3990/hw1.0/firmware-5.bin"

FW_COMMIT="2a15e29129a607ee066b3950c578aab64e9bd82a"
curl -fL --retry 3 "https://gitlab.com/sdm845-mainline/firmware-google-pixel3/-/archive/${FW_COMMIT}/firmware-google-pixel3-${FW_COMMIT}.tar.gz" \
  -o "${FW_CACHE}/fw.tar.gz"
tar -xzf "${FW_CACHE}/fw.tar.gz" -C "${FW_CACHE}"
FW_SRC="${FW_CACHE}/firmware-google-pixel3-${FW_COMMIT}/lib/firmware"

cp -a "${FW_SRC}/qcom/sdm845/Google/blueline/." "${ROOTFS_DIR}/lib/firmware/qcom/sdm845/Google/blueline/"
cp -a "${FW_SRC}/qca/Google/blueline/crnv21.bin" "${ROOTFS_DIR}/lib/firmware/qca/Google/blueline/"
cp -a "${FW_SRC}/postmarketos/qca/crbtfw21.tlv" "${ROOTFS_DIR}/lib/firmware/qca/"
cp -a "${FW_SRC}/ftm5_fw.ftb" "${ROOTFS_DIR}/lib/firmware/"

# Fix variant case mismatch: mainline DTS uses Google_blueline, board-2.bin has google_blueline
python3 - "${FW_SRC}/postmarketos/ath10k/WCN3990/hw1.0/board-2.bin" \
  "${ROOTFS_DIR}/lib/firmware/ath10k/WCN3990/hw1.0/board-2.bin" <<'PYEOF'
import sys
src, dst = sys.argv[1], sys.argv[2]
data = open(src, "rb").read().replace(b"google_blueline", b"Google_blueline")
open(dst, "wb").write(data)
PYEOF
rm -rf "${FW_CACHE}"

echo "${HOSTNAME_VAL}" > "${ROOTFS_DIR}/etc/hostname"
cat > "${ROOTFS_DIR}/etc/hosts" <<EOF
127.0.0.1 localhost
127.0.1.1 ${HOSTNAME_VAL}
::1 localhost ip6-localhost ip6-loopback
EOF

cat > "${ROOTFS_DIR}/etc/fstab" <<'EOF'
LABEL=DEBIAN_ROOT / ext4 errors=remount-ro 0 1
EOF

# Ensure initramfs includes UFS/QCOM storage modules if built as modules
cat >> "${ROOTFS_DIR}/etc/initramfs-tools/modules" <<'EOF'
ufs_qcom
phy_qcom_qmp_ufs
sd_mod
ext4
EOF

echo "==> Installing custom sdm845-mainline kernel .deb into rootfs..."
KERNEL_DEB="$(find "${KERNEL_OUT_DIR}" -maxdepth 1 -type f -name 'linux-image-*.deb' ! -name '*-dbg_*.deb' | head -n1)"
if [ -z "${KERNEL_DEB}" ]; then
  echo "ERROR: No linux-image-*.deb found in ${KERNEL_OUT_DIR}" >&2
  exit 1
fi
cp -v "${KERNEL_DEB}" "${ROOTFS_DIR}/tmp/kernel.deb"

echo "==> Configuring users, services, and initramfs inside arm64 chroot..."
cleanup_mounts() {
  umount -lf "${ROOTFS_DIR}/dev/pts" 2>/dev/null || true
  umount -lf "${ROOTFS_DIR}/dev" 2>/dev/null || true
  umount -lf "${ROOTFS_DIR}/sys" 2>/dev/null || true
  umount -lf "${ROOTFS_DIR}/proc" 2>/dev/null || true
}
trap cleanup_mounts EXIT

mount --bind /proc "${ROOTFS_DIR}/proc"
mount --bind /sys "${ROOTFS_DIR}/sys"
mount --bind /dev "${ROOTFS_DIR}/dev"
mount --bind /dev/pts "${ROOTFS_DIR}/dev/pts"

# systemd-resolved creates a dangling /etc/resolv.conf symlink inside chroot;
# temporarily use host resolv.conf so curl/apt inside chroot can resolve DNS.
rm -f "${ROOTFS_DIR}/etc/resolv.conf"
cp -L /etc/resolv.conf "${ROOTFS_DIR}/etc/resolv.conf"

chroot "${ROOTFS_DIR}" /usr/bin/env DEBIAN_FRONTEND=noninteractive bash -euxo pipefail <<EOF
echo "en_US.UTF-8 UTF-8" > /etc/locale.gen
locale-gen
update-locale LANG=en_US.UTF-8

if ! id -u "${DEFAULT_USER}" >/dev/null 2>&1; then
  useradd -m -s /bin/bash -G sudo,video,audio,render,netdev,plugdev "${DEFAULT_USER}"
fi
echo "${DEFAULT_USER}:${DEFAULT_PASS}" | chpasswd
echo "root:${DEFAULT_PASS}" | chpasswd

# Allow SSH password login initially for USB/Wi-Fi bringup
mkdir -p /etc/ssh/sshd_config.d
cat > /etc/ssh/sshd_config.d/99-blueline-bringup.conf <<'SSHEOF'
PasswordAuthentication yes
PermitRootLogin yes
SSHEOF

# Select blueline Plymouth boot/shutdown theme BEFORE kernel initramfs generation
if command -v plymouth-set-default-theme >/dev/null 2>&1; then
  plymouth-set-default-theme blueline || true
fi
install -d -m 2775 -o root -g plugdev /var/lib/blueline || true

dpkg -i /tmp/kernel.deb
rm -f /tmp/kernel.deb

# Use upstream-signed regulatory.db so mainline cfg80211 enables 5GHz Wi-Fi
update-alternatives --set regulatory.db /lib/firmware/regulatory.db-upstream || true

# Enable Qualcomm mainline & bringup services
systemctl enable ssh || true
systemctl enable systemd-timesyncd.service || true
systemctl enable systemd-resolved.service || true
systemctl enable NetworkManager || true
if [ "${PROFILE}" != "denial" ]; then
  systemctl enable ModemManager || true
else
  systemctl disable ModemManager || true
  systemctl mask ModemManager || true
fi
systemctl enable zramswap || true
systemctl enable blueline-usb-gadget.service || true
systemctl enable blueline-resize-rootfs.service || true
systemctl enable blueline-camera-fix.service || true
systemctl enable blueline-wifi-fix.service || true
systemctl enable droid-juicer.service || true
systemctl enable rmtfs.service || true
systemctl enable pd-mapper.service || true
systemctl enable tqftpserv.service || true
systemctl enable hexagonrpcd.service || true
systemctl enable iio-sensor-proxy.service || true
systemctl enable upower.service || true
systemctl enable blueline-sched-tune.service || true
systemctl enable blueline-charge-guard.service || true
systemctl enable blueline-autobrightness.service || true
systemctl enable blueline-gnss.path || true
systemctl enable blueline-nfc.path || true
if [ "${PROFILE}" = "denial" ]; then
  mkdir -p /etc/apt/keyrings
  curl -fsSL "https://packages.denialwm.org/denial-repo-key.asc" -o /etc/apt/keyrings/denial.asc
  cat > /etc/apt/sources.list.d/denial.sources <<'DENIALEOF'
Types: deb
URIs: https://packages.denialwm.org/apt
Suites: trixie
Components: main
Architectures: arm64
Signed-By: /etc/apt/keyrings/denial.asc
DENIALEOF
  apt-get update
  apt-get install -y --no-install-recommends -o Dpkg::Options::="--force-confold" denial
  systemctl enable denial.service || true
  /usr/local/sbin/blueline-color-init.sh || true
elif [ "${PROFILE}" = "phosh" ]; then
  systemctl enable phosh.service || true
fi

# Clean apt cache to shrink image
apt-get clean
rm -rf /var/lib/apt/lists/*
EOF

# Install hardware daemon .deb packages across all profiles (fingerprint + SSC sensors)
HW_DEBS=()
if [ -d "${HW_DAEMONS_OUT_DIR}" ]; then
  for d in "${HW_DAEMONS_OUT_DIR}"/*.deb; do
    if [ -f "${d}" ]; then
      cp -v "${d}" "${ROOTFS_DIR}/tmp/"
      HW_DEBS+=("/tmp/$(basename "${d}")")
    fi
  done
fi
if [ "${#HW_DEBS[@]}" -gt 0 ]; then
  echo "==> Installing bundled hardware daemon .deb(s) (tz-qsee-fingerprintd, SSC iio-sensor-proxy)..."
  chroot "${ROOTFS_DIR}" /bin/bash -c "DEBIAN_FRONTEND=noninteractive dpkg -i ${HW_DEBS[*]} || (apt-get update && apt-get install -f -y --no-install-recommends && apt-get clean && rm -rf /var/lib/apt/lists/*)"
  rm -f "${ROOTFS_DIR}"/tmp/*.deb
fi

# Install prebuilt blueline-denial-apps and droidloom .deb packages (when present)
if [ "${PROFILE}" = "denial" ]; then
  EXTRA_DEBS=()
  for d in "${APPS_OUT_DIR}"/blueline-denial-apps_*.deb; do
    if [ -f "${d}" ]; then
      cp -v "${d}" "${ROOTFS_DIR}/tmp/"
      EXTRA_DEBS+=("/tmp/$(basename "${d}")")
    fi
  done
  for name in droidloom-base droidloom-image droidloom-runtime; do
    for d in "${DROIDLOOM_OUT_DIR}"/${name}_*.deb; do
      if [ -f "${d}" ]; then
        cp -v "${d}" "${ROOTFS_DIR}/tmp/"
        EXTRA_DEBS+=("/tmp/$(basename "${d}")")
      fi
    done
  done
  if [ "${#EXTRA_DEBS[@]}" -gt 0 ]; then
    echo "==> Installing bundled Denial apps & Droidloom .deb(s)..."
    chroot "${ROOTFS_DIR}" /bin/bash -c "DEBIAN_FRONTEND=noninteractive dpkg -i ${EXTRA_DEBS[*]} || (apt-get update && apt-get install -f -y --no-install-recommends)"
    rm -f "${ROOTFS_DIR}"/tmp/*.deb
  fi
fi

cleanup_mounts
trap - EXIT

# Restore systemd-resolved stub symlink for runtime
ln -sf ../run/systemd/resolve/stub-resolv.conf "${ROOTFS_DIR}/etc/resolv.conf"

INITRD_FILE="$(find "${ROOTFS_DIR}/boot" -maxdepth 1 -type f -name 'initrd.img-*' | sort -V | tail -n1)"
if [ -z "${INITRD_FILE}" ]; then
  echo "ERROR: No initrd.img-* generated in ${ROOTFS_DIR}/boot" >&2
  exit 1
fi
echo "==> Using initramfs: ${INITRD_FILE}"

echo "==> Packing Android boot.img..."
BOOT_IMG="${OUT_DIR}/blueline-boot-${PROFILE}.img"
bash "${SCRIPT_DIR}/pack-bootimg.sh" \
  "${KERNEL_OUT_DIR}/Image.gz" \
  "${KERNEL_OUT_DIR}/sdm845-google-blueline.dtb" \
  "${INITRD_FILE}" \
  "${BOOT_IMG}"

echo "==> Building 4K-block ext4 rootfs image (${IMAGE_SIZE_MB}MB) and sparse image..."
RAW_IMG="${WORK_DIR}/rootfs.raw.img"
SPARSE_IMG="${WORK_DIR}/blueline-debian-${PROFILE}.simg"

truncate -s "${IMAGE_SIZE_MB}M" "${RAW_IMG}"
mke2fs -t ext4 -b 4096 -L DEBIAN_ROOT -d "${ROOTFS_DIR}" "${RAW_IMG}"
img2simg "${RAW_IMG}" "${SPARSE_IMG}" 4096
zstd -T0 -9 -f "${SPARSE_IMG}" -o "${OUT_DIR}/blueline-debian-${PROFILE}.simg.zst"

rm -f "${RAW_IMG}" "${SPARSE_IMG}"
ls -lh "${OUT_DIR}"
