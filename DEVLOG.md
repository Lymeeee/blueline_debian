# 开发与决策日志 (DEVLOG)

本文件记录 `blueline_debian` 项目的技术调研结论、架构决策、已执行步骤及思考过程。

---

## 1. 背景调研与路线决策

### 1.1 Nura (原 postmarketOS) 对 Google Pixel 3 (`google-blueline`) 的现状
* SoC：Qualcomm Snapdragon 845 (SDM845)，4GB RAM，UFS 4K 扇区存储，A/B 分区布局。
* Nura Wiki 页面核心价值在于已经验证跑通的硬件底子：
  * 内核：`linux-postmarketos-qcom-sdm845`（上游为 `gitlab.com/sdm845-mainline/linux`，当前 pmaports 追踪 tag 为 `sdm845-7.1-rc1-r0`）。
  * 引导参数（直接取自 `pmaports/device/testing/device-google-blueline/deviceinfo`）：
    * `pagesize=4096`
    * `base=0x00000000`, `kernel_offset=0x00008000`, `ramdisk_offset=0x01000000`, `second_offset=0x00000000`, `tags_offset=0x00000100`
    * `dtb=qcom/sdm845-google-blueline`（采用 `append_dtb=true`，即 `cat Image.gz dtb > Image.gz-dtb`）
    * `rootfs_image_sector_size=4096`（UFS 必须用 4K 块大小建 ext4 和 sparse image）

### 1.2 为什么选择「纯 Debian 主线 (`trixie`) + `sdm845-mainline` 内核」？
* **不选 Fedora / Arch ARM**：高通主线用户态组件（`droid-juicer`、`rmtfs`、`pd-mapper`、`tqftpserv`、`qrtr-tools`、`qbootctl`）已由 DebianOnMobile 团队直接打入 **Debian 官方主线仓库**，纯 Debian 开箱即用程度最高；Fedora 的 SELinux/BLS 与 Android `boot.img` 冲突最大，Arch ARM 需要手动从 AUR 维护高通服务。
* **不直接用 Debian 官方 `linux-image-arm64`**：虽然官方内核已包含 `sdm845-google-blueline.dtb`，但缺少 `sdm845-mainline` 的 out-of-tree 补丁且 Kconfig 偏服务器通用配置，外设支持会比 Nura 少一截。
* **折中方案优势**：100% 纯 Debian 官方 rootfs（不沾 Mobian 源、不沾 Alpine musl），只把 `sdm845-mainline` 内核编成 `.deb` 装进去，既干净又保留全部已修通硬件，后续想改 DTS/内核驱动做逆向也直接在这个仓库的 CI 里改即可。

### 1.3 关于 4GB 内存与 GNOME 桌面的考量
* Pixel 3 只有 **4GB 物理内存**：
  * 完整桌面版 **GNOME Shell** 开机即占 ~1.2-1.5GB，再开浏览器极易 OOM，且 5.5 寸竖屏交互不如移动壳顺手。
  * **Phosh**（同属 GNOME/GTK 生态，基于 wlroots/phoc）开机约 500-700MB，应用与 GNOME 通用，触控友好。
* **应对策略**：
  1. 在内核与用户态默认启用 **`zram-tools`（zstd，50% 内存 = 2GB zram swap）**，缓解 4GB 内存压力。
  2. 在 CI 中将桌面做成可切换的 `profile`（`phosh` / `cli` / `sway` / `gnome`），默认跑 `phosh`，用户可随时一键编出完整 `gnome` 或纯 `cli` 镜像对比。

---

## 2. 已完成操作记录

1. **环境检查与仓库创建**
   * 确认 `gh` CLI 已登录 GitHub 账号 `Lymeeee`（具备 `repo` 与 `workflow` 权限）。
   * 创建公开仓库：`https://github.com/Lymeeee/blueline_debian`。
   * 在 `/home/lyme/blueline_mainline` 初始化 git（分支 `main`）并关联 `origin`。

2. **内核配置与构建脚本 (`kernel/`)**
   * 从 pmaports 拉取 `config-postmarketos-qcom-sdm845.aarch64`（9674 行）作为基线配置，确认已包含 `CONFIG_ZRAM=y`（zstd）、`CONFIG_EXT4_FS=y`、`CONFIG_EROFS_FS=m`、`CONFIG_USB_CONFIGFS_NCM=y`、`CONFIG_CGROUPS=y` 等。
   * 新增 `kernel/debian-blueline.fragment`：补充 `CONFIG_EROFS_FS=y`、`CONFIG_F2FS_FS=y`、`CONFIG_AUTOFS_FS=y`，并关闭 `DEBUG_INFO`/`DEBUG_INFO_BTF` 防止 CI 编 `bindeb-pkg` 时内存和包体暴涨。
   * 编写 `kernel/build-kernel.sh`：拉取 `sdm845-mainline/linux` 指定 tag，使用 `LLVM=1 ARCH=arm64` 交叉编译出 `Image.gz`、`sdm845-google-blueline.dtb` 及标准 `linux-image-*.deb` / `linux-headers-*.deb`。

3. **Debian Rootfs 与 Boot 镜像脚本 (`rootfs/`)**
   * 编写 `rootfs/pack-bootimg.sh`：按 Pixel 3 精确偏移和 4096 pagesize 打包 `boot.img`，cmdline 使用 `root=LABEL=DEBIAN_ROOT` 自动定位根分区（兼容刷入 `userdata` 或 `system`）。
   * 编写 `rootfs/build-rootfs.sh`：用 `mmdebstrap` 构建纯 Debian `trixie` arm64 rootfs，安装高通主线组件、`droid-juicer`、zram 与 USB NCM 网卡救急服务，装入自编内核 `.deb` 生成 `initrd.img`，输出 `boot.img` 与 4K 块大小 Android sparse 镜像（`.simg.zst`）。
   * 编写 `rootfs/overlay/`：预置 `zramswap`（zstd 50%）、`blueline-usb-gadget.service`（USB 网卡 IP `172.16.42.1/24`）以及 `blueline-resize-rootfs.service`（首次开机自动在线扩容 ext4 填满整个 `userdata` 分区）。

4. **CI 工作流配置 (`.github/workflows/build.yml`)**
   * 设计两阶段流水线：`build-kernel` -> `build-image`，产物自动通过 GitHub Actions Artifacts 上传，支持 `workflow_dispatch` 手动选择内核 tag、Debian 版本和桌面 profile。
   * **修复首轮 CI 问题**：首轮 `sdm845-7.1-rc1-r0` 内核主体与 DTB 一次编译通过，但在 `bindeb-pkg` 阶段触发 `dpkg-checkbuilddeps` 跨架构依赖检查报错（`libssl-dev` 等）。已在 `kernel/build-kernel.sh` 中增加 `DPKG_FLAGS="-d -j$(nproc)"` 并在 CI 中补齐 `build-essential`、`libdw-dev`；同时提前用 `make -j$(nproc) Image.gz modules qcom/sdm845-google-blueline.dtb` 全核编译 997 个模块，避免 `bindeb-pkg` 默认 `-j1` 单核慢爬。
   * **优化编译耗时（关闭 DWARF5 / BTF_MODULES）**：pmaports 基线开启了 `CONFIG_DEBUG_INFO_DWARF5=y` 与 `CONFIG_DEBUG_INFO_BTF_MODULES=y`，导致 `pahole` 给 997 个模块逐个生成 BTF 拖慢构建至 ~50+ 分钟。已在 `debian-blueline.fragment` 与 `build-kernel.sh` 中双重强制开启 `CONFIG_DEBUG_INFO_NONE=y` 并关闭 `DEBUG_INFO_DWARF5` / `DEBUG_INFO_BTF_MODULES`。
   * **绕过 `bindeb-pkg` 的 `binary-headers` 交叉编译报错**：内核 7.x 的 `bindeb-pkg` 在 `binary-headers` 阶段会交叉编译 arm64 `fixdep` 导致缺少 `sys/types.h` 报错。改为在 `kernel/build-kernel.sh` 中编完 `Image.gz` + `modules` + `dtb` 后，直接用 `make modules_install INSTALL_MOD_STRIP=1` + `dpkg-deb --build` 打包标准 `linux-image-<ver>_1_arm64.deb`（带 `depmod` 与 `update-initramfs` postinst），一步到位且避免重复编译。
   * **修复 `build-image` 阶段并支持复用内核**：`build-kernel` 已成功产出并上传 `blueline-kernel-sdm845-7.1-rc1-r0`（run `46645888614`）；`build-image` 阶段补装 `arch-test` 并完善 chroot 的 `/proc` `/sys` `/dev` 绑定挂载，同时为 CI 增加 `reuse_kernel_run_id` 参数以便改 rootfs 时免重编内核。
   * **修复 Ubuntu `mkbootimg` 缺 `gki` 模块并切到原生 ARM64 runner**：`rootfs/pack-bootimg.sh` 改为内置纯 Python 3 打包标准 Android Boot Image v0（零外部依赖）；`build-image` 与 `build-kernel` 均切换至 `ubuntu-24.04-arm` 原生 ARM64 runner，摆脱 15 分钟 QEMU 模拟耗时，实测 2m19s 出包。

## 3. 真机实测 Bring-up 与 `v7.4-wip2` 升级

1. **首次刷机实测成果**
   * Pixel 3 成功进入纯 Debian `trixie` 系统，自动扩容 51GB `userdata` 成功，USB NCM 网卡（`172.16.42.1/24`）可用。
   * 现场定位并修复 3 个问题：
     * `phosh.service` 未默认启用且缺少 `kbd`（`chvt`）；
     * 设备本地 `vendor_a` 分区 ext4 目录损坏导致 `droid-juicer` 无法提取 GPU/DSP 固件；推入 `a630_sqe.fw` + `a630_gmu.bin` + `firmware-google-pixel3` 全套后，Adreno 630 3D 加速与 Phosh 桌面成功点亮；
     * Wi-Fi 缺少 `ath10k/WCN3990/hw1.0/firmware-5.bin` 且 `board-2.bin` 内 variant 为小写 `google_blueline`（DTS 为 `Google_blueline`），修复大小写后可扫到热点，同时补装 `wireless-regdb` 解决 0 格信号与 5GHz 限制。

2. **升级至 `sdm845-mainline` `v7.4-wip2`（USB-C DRD + 满血 USB3 + 音频 + 基带）**
   * 查实 Google 官方下游 `sdm845-b1c1-usb.dtsi`：Pixel 3 使用高通 `PMI8998` 内置 Type-C / PD PHY（非外置 FUSB302），且主板硬件未接通 USB-C DP Alt Mode（Pixel 8 才开始支持，后续可通过 USB3 + DisplayLink 扩展坞替代）。
   * `v7.4-wip2` 原生已合入 `pmi8998_typec` + `pmi8998_vbus` + `usb_1_dwc3` (`dr_mode = "otg"; usb-role-switch`) + `usb_1_qmpphy`（修复了 7.1 里写反的 `vdda-phy`/`vdda-pll` 供电并接通 `orientation-switch`）+ `wcd9340` / `cs35l36` 双扬声器音频。
   * 新增补丁 `kernel/patches/0001-blueline-enable-usb-c-dual-power-role-vbus.patch`，将 `power-role` 升级为 `dual` 并挂接 `&pmi8998_vbus`（5V @ 900mA 对外供电）。
   * 将全套 Pixel 3 固件（含大小写修复后的 `board-2.bin`）、`kbd`、`wireless-regdb`、`modemmanager`、`libqmi-utils`、`usbutils`、USB 3.0 gadget (`bcdUSB=0x0300`) 及 `phosh.service` 自启全部固化进构建脚本。
   * 补充预装外设用户态套装：`iio-sensor-proxy`（SLPI 传感器）、`geoclue-2.0`（GPS）、`libcamera-tools`/`v4l-utils`/`gnome-snapshot`（前后三摄）、`callaudiod`（音频路由）、`phosh-mobile-settings`（移除 `trixie` 中不存在的 `neard` 和 `millipixels`）。

3. **v7.4-wip2 实测验证与修复回写**
   * **满血 USB 3.0 + USB-C DRP**：实测 `lsusb -t` 跑满 `5000M`（5Gbps），`/sys/class/typec/port0` 支持 `source [sink]` 与 `host [device]`。
   * **音频双扬声器 UCM2**：新增 `rootfs/overlay/usr/share/alsa/ucm2/Google/blueline/{Pixel 3.conf,HiFi.conf}` 及 `conf.d/sdm845` 软链，消除 Dummy Output，PipeWire 识别为 `Built-in Audio Stereo Speakers`，**实机外放测试通过**。
   * **Wi-Fi 5GHz 排查**：`wireless-regdb` 默认指向 Debian 自签名版导致内核 `cfg80211` 拒载，已切换为 `regulatory.db-upstream` 并确认 `iw phy0 info` 已开放 5GHz 信道（23~30 dBm）；目前 2.4GHz 信号满格可用，5GHz 仍无响应（疑似 `board-2.bin` 里的 `bdwlan` BDF 校准表版本问题，后续可换 `EVT1.0`/`EVT1.1` 测试）。
   * **触控休眠恢复**：`stmfts` 在 `s2idle` 唤醒后无响应，新增 `/usr/lib/systemd/system-sleep/blueline-resume.sh` 唤醒后自动重载 `stmfts`，**实机测试恢复正常**。
   * **前后三摄全部复活**：开机时 `imx355` 抢跑在 `camss` 初始化 `MCLK2` 之前导致 I2C `-6` 进而卡死 `v4l2-async`；新增 `blueline-camera-fix.service`（采用 sysfs `bind`）在开机后自动绑定 `17-0010`/`17-001a`，三颗镜头（IMX363 + 双 IMX355）全部被 `libcamera` 与 PipeWire（补装 `libcamera-ipa` + `libspa-0.2-libcamera`）识别，底层 `cam` 抓图正常（后摄 1080p 23fps / 12MP 30fps，前摄 60~120fps）。
     * 已知小问题：① 上游 `v7.4-wip2` DTS 把两颗前摄 `orientation` 错标为 `BACK`；② `gnome-snapshot` 在 Adreno 630 Freedreno 上渲染 PipeWire dmabuf 存在黑屏闪白条 bug。
   * **基带 & 外设**：`qmicli -d qrtr://0` 与 `nmcli dev`（`qrtr0`）已确认高通 X20 基带在线；USB-C DP Alt Mode 确认系 Pixel 3 硬件/厂商层面阉割（Pixel 8 起才支持），外接显示器需走 USB 3.0 + DisplayLink 扩展坞。

## 4. 下次待办（TODO）
1. DTS 小补丁：把 `sdm845-google-common.dtsi` 两颗前摄 `imx355` 的 `orientation` 改为 `MEDIA_ORIENTATION_FRONT`。
2. 音频补齐：在 `HiFi.conf` 中补充三颗数字麦克风（`DMIC0`/`DMIC3`/`DMIC4`）录音路由。
3. Wi-Fi 5GHz：对比测试 `firmware-google-pixel3` 里其他 `bdwlan` 校准文件；如遇开机被基带 `XPU violation` 竞态撞挂，给 `ath10k_snoc` 加开机延迟加载。
4. 基带实测：插 SIM 卡实测 4G 移动数据与 GPS (`geoclue-2.0`)。
