# blueline_debian

自己折腾的 **Google Pixel 3 (`google-blueline`)** 主线 Linux 镜像构建仓库：用户态是纯 **Debian `trixie` (arm64)**，内核基于 **`sdm845-mainline/linux` (`sdm845-7.3.7-r0`)** 加上一系列本地补丁，全部走 GitHub Actions 原生 ARM64 runner 自动出包，并且带了一个简单的 OTA 更新器。

写这个仓库的主要目的就是不想混用 Mobian / Alpine 的第三方源：高通主线需要的那套用户态组件（`rmtfs`、`pd-mapper`、`tqftpserv`、`qrtr-tools`、`droid-juicer`、`qbootctl`）Debian 官方源里本来就都有，内核自己打成 `.deb` 装进去，维护起来干净很多。

## 硬件驱动情况

实机为 Pixel 3 (SDM845 / 4GB RAM / UFS 4K 扇区)，当前状态如下：

| 模块 | 状态 | 说明 |
| --- | --- | --- |
| **显示 & GPU** | ✅ 可用 | LG SW43408 OLED + Adreno 630；支持 DCI-P3 D65 EDID 与最高 1023 档 HBM 亮度。为防止息屏唤醒后黑屏，两路面板 LDO 保留了 `regulator-always-on` |
| **触控** | ✅ 可用 | `stmfts5`；`s2idle` 唤醒后偶发失灵，目前通过 `blueline-resume.sh` 自动重载模块恢复 |
| **USB-C & 充电** | ✅ 可用 | PMI8998 Type-C / PD PHY，支持 DRP、USB 3.0 5Gbps、9V/18W USB-PD 快充；已修复 `pmi8998_fg` 电量计电流正负号与初始化状态；附带 `blueline-power`（GTK3）控制旁路供电/禁充 |
| **无线充电** | 🟡 已有驱动 | `i2c10` 上的 `p9221` 驱动已合入，按需自测 |
| **USB 网卡救急** | ✅ 可用 | 开机虚拟 USB NCM 网卡（手机端 `172.16.42.1/24`）；休眠时若未插线会由 `blueline-usb-sleep.sh` 自动解绑以便控制器挂起 |
| **Wi-Fi** | ✅ 可用 | `ath10k_snoc` (WCN3990)。为避开和 MPSS 启动抢跑导致 XPU 报错，改为 `blueline-wifi-fix.service` 延迟加载。已知休眠断连时卸载 peer 密钥会超时 `-110`（拖慢进休眠约 3 秒，不影响收发和唤醒） |
| **蜂窝 / 基带** | ✅ 可用 | Snapdragon X20；集成 `dmail` (phonewave, `qmap v5`)，已排序在 `blueline-wifi-fix.service` 之后避免拖崩 MPSS |
| **音频** | ✅ 可用 | WCD9340 + 双 CS35L36 立体声外放（带 ALSA UCM2 配置）以及 DMIC0/3/4 录音；`extclk` 已改用 active-only 的 `RPMH_LN_BB_CLK3_A` |
| **指纹** | ✅ 可用 | FPC1270，通过自建的 `qcom_qseecom_mobile.ko` + `tz-qsee-fingerprintd` 走 TrustZone（含 UFS RPMB listener 和 Keymaster4 HAT 鉴权） |
| **线性马达** | ✅ 可用 | `i2c5` 上的 `cs40l20` |
| **相机** | ✅ 可用 | 后摄 IMX363 + 双前摄 IMX355；开机由 `blueline-camera-fix.service` 重新 bind 避开 `MCLK2` 时序问题，`libcamera` 可正常抓图 |
| **传感器 / SLPI** | 🟡 调试中 | `hexagonrpcd` + `libssc` + `iio-sensor-proxy` 已接通，并已为 `blueline` 启用 `hexagonrpcd-{suspend,resume}`；`smp2p_sleepstate` 中断注册已改为 threaded IRQ（补丁 `0009`）。待新内核刷机复测 SLPI 高频睡醒问题 |
| **温控** | ✅ 可用 | 已补齐 6 路 PM8998 ADC 热敏分区（`xo` / `sdm-skin` / `quiet` / `pa` / `pmi` / `usbc`） |
| **休眠 (`s2idle`)** | 🟡 流程通，待复测下电 | 高通 PSCI 固件不提供 `deep` (S3)，系统只支持 `s2idle`。锁屏/休眠/RTC 唤醒/亮屏重连 Wi-Fi 流程已跑通；`0011` 补丁已修复 UFS 8 路时钟和 `bi_tcxo` 的引用计数泄漏，刷入新内核后待复测 `qcom_stats` 的 `cxsd` / `aosd` 是否开始计数 |
| **USB-C 视频输出** | ❌ 硬件不支持 | Pixel 3 物理上未接通 DP Alt Mode，无法直接转接 HDMI/DP |

## 桌面档位 & 内存

4GB 内存默认开了 `zram-tools`（zstd，50% 内存 ≈ 2GB swap）。CI 的 `profile` 参数可选：

* `denial`（**默认**）：Denial Wayland 合成器 + 移动壳（配套 `denialctl` 和本地设置）
* `phosh`：GNOME/GTK 生态移动桌面，省内存、触控成熟
* `cli`：纯命令行 + USB 网卡 + SSH，适合调试/逆向
* `sway`：轻量 Wayland 平铺窗口管理器
* `gnome`：完整 GNOME 桌面（4GB 内存勉强能跑，开浏览器容易吃紧）

## 构建（GitHub Actions）

仓库推送到 `main` 会自动跑 `.github/workflows/build.yml`，也可以手动到 **Actions -> Build Debian for Pixel 3 (blueline) -> Run workflow** 触发，参数包括：

* `kernel_tag`：默认 `sdm845-7.3.7-r0`（目前 `sdm845-mainline/linux` 最新 tag）
* `debian_suite`：默认 `trixie`
* `profile`：`denial` / `phosh` / `cli` / `sway` / `gnome`
* `reuse_kernel_run_id`：只改 rootfs 时可以填旧 run ID 复用内核，省掉编译内核的时间

构建完成后会在 Artifacts 里产出：

* `blueline-boot-<profile>.img`
* `blueline-debian-<profile>.simg.zst`
* `linux-image-*.deb`

同时会发布到 GitHub Releases（tag 格式 `ota-YYYY.MM.DD-<short_sha>`），包含 `manifest.json`、`blueline-overlay_*.deb`、内核 `.deb` 和 `boot.img`，手机里可直接用 `blueline-ota`（GTK3 图形界面）更新。

## 刷入方法（Fastboot）

> **注意**：下面的命令会清空 `userdata` 分区，刷之前先备份数据。不要擦除原厂 Android 的 `vendor_a/b` 和 `modem_a/b` 分区，部分固件需要从里面提取。

```bash
# 1. 解压 sparse rootfs 镜像
zstd -d blueline-debian-denial.simg.zst

# 2. 手机进 fastboot（电源键 + 音量下），刷入 boot 和 userdata
fastboot flash boot blueline-boot-denial.img
fastboot flash userdata blueline-debian-denial.simg
fastboot reboot
```

刷完开机后的几件小事：

* `blueline-resize-rootfs.service` 会自动在线把 ext4 扩容到整个 `userdata` 分区，不用手动 `resize2fs`。
* 默认账号：`debian` / `debian`（`root` 密码也是 `debian`，记得改）。
* 如果 Wi-Fi 暂时没连上，插上 USB 数据线到电脑，手机会虚拟出一个 NCM 网卡，IP 是 `172.16.42.1/24`（电脑端手动配 `172.16.42.2/24` 后 `ssh debian@172.16.42.1`）。
* 需要对比原厂文件时，可以直接只读挂载原厂分区：

```bash
sudo mkdir -p /mnt/vendor /mnt/modem
sudo mount -o ro /dev/disk/by-partlabel/vendor_a /mnt/vendor
sudo mount -o ro /dev/disk/by-partlabel/modem_a /mnt/modem
```

## 目录速览

* `kernel/`：内核构建脚本、`config-sdm845.aarch64`、`debian-blueline.fragment` 和 `patches/0001..0011`
* `rootfs/`：`build-rootfs.sh`、`pack-bootimg.sh`、`pack-overlay-deb.sh` 及 `overlay/`（systemd 服务、sleep 钩子、UCM2、OTA 与电源小工具）
* `drivers/`：树外内核驱动（`cs40l20-blueline`、`p9221-blueline`）
* `fingerprint/`：`qcom-qseecom-mobile` 内核模块与 `tz-qsee-fingerprintd` 守护进程
* `DEVLOG.md`：早期调研和 bring-up 记录
