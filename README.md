# blueline_debian

自己折腾的 **Google Pixel 3 (`google-blueline`)** 主线 Linux 镜像构建仓库：用户态是纯 **Debian `trixie` (arm64)**，内核基于 **`sdm845-mainline/linux` (`sdm845-7.3.7-r0`)** 加上一系列本地补丁，全部走 GitHub Actions 原生 ARM64 runner 自动出包，并且带了一个简单的 OTA 更新器。

写这个仓库的主要目的就是不想混用 Mobian / Alpine 的第三方源：高通主线需要的那套用户态组件（`rmtfs`、`pd-mapper`、`tqftpserv`、`qrtr-tools`、`droid-juicer`、`qbootctl`）Debian 官方源里本来就都有，内核自己打成 `.deb` 装进去，维护起来干净很多。

## 硬件驱动情况

实机为 Pixel 3 (SDM845 / 4GB RAM / UFS 4K 扇区)，当前状态如下：

| 模块 | 状态 | 说明 |
| --- | --- | --- |
| **显示 & GPU** | ✅ 可用 | LG SW43408 OLED + Adreno 630；支持 DCI-P3 D65 EDID、出厂 ICC、DSI DSPP PQ LUT HDR 通路（`10→8` 抖动 + 1023 档 HBM，可通过 `blueline-power` 开关 HDR）；`blueline-sched-tune.service` 为 `deniald` 开启 RT 调度、提高 RT `uclamp_min=512` 并将 GPU IRQ 绑至 Gold 大核 |
| **触控** | ✅ 可用 | `stmfts5`；`s2idle` 唤醒后偶发失灵，通过 `blueline-resume.sh` 自动重载模块并重新将 `stmfts_irq` 绑定到 Gold 大核恢复 |
| **USB-C & 充电** | ✅ 可用 | PMI8998 Type-C / PD PHY，支持 DRP、USB 3.0 5Gbps、9V/18W USB-PD 快充；已修复 `pmi8998_fg` 电量计电流正负号与初始化状态；附带原生 Denial GPUI 版 `blueline-power` 控制旁路供电/禁充与 HDR |
| **无线充电** | ✅ 可用 | `i2c10` 上的 `p9221` 驱动与 PMI8998 `DCIN` 通路（补丁 `0015`）已打通并随内核自动打包；修复电平中断风暴与遗留 WiPower 模式锁死，支持 Qi BPP 5V/900mA 与 EPP 9V/1100mA、`dc-plugin` 状态上报及旁路供电联动（三星无线反充实测输入 5.0V/874mA ≈ 4.38W，净入电池 +2.87W，中断零风暴） |
| **USB 网卡救急** | ✅ 可用 | 开机虚拟 USB NCM 网卡（手机端 `172.16.42.1/24`）；休眠时若未插线会由 `blueline-usb-sleep.sh` 自动解绑以便控制器挂起 |
| **Wi-Fi** | ✅ 可用 | `ath10k_snoc` (WCN3990)。为避开和 MPSS 启动抢跑导致 XPU 报错，改为 `blueline-wifi-fix.service` 延迟加载。已知休眠断连时卸载 peer 密钥会超时 `-110`（拖慢进休眠约 3 秒，不影响收发和唤醒） |
| **蜂窝 / 基带** | ✅ 可用 | Snapdragon X20；集成 `dmail` (phonewave, `qmap v5`)，已排序在 `blueline-wifi-fix.service` 之后避免拖崩 MPSS |
| **音频** | ✅ 可用 | WCD9340 + 双 CS35L36 立体声外放（带 ALSA UCM2 配置）以及 DMIC0/3/4 录音；`extclk` 改用 active-only 的 `RPMH_LN_BB_CLK3_A`（配合 `0012` 补丁清零休眠态），且 `HiFi.conf` 在 `SectionVerb` 开启 `AIF1_CAP Mixer SLIM TX0` 避免开机丢失 `HiFi` profile |
| **指纹** | ✅ 可用 | FPC1270，通过自建的 `qcom_qseecom_mobile.ko` + `tz-qsee-fingerprintd` 走 TrustZone（含 UFS RPMB listener 和 Keymaster4 HAT 鉴权） |
| **线性马达** | ✅ 可用 | `i2c5` 上的 `cs40l20` |
| **相机** | ✅ 可用 | 后摄 IMX363 + 双前摄 IMX355；开机由 `blueline-camera-fix.service` 重新 bind 避开 `MCLK2` 时序问题；通过补丁 `0016` 接入 `lc898219xi` 闭环 VCM 驱动支持后摄自动对焦；集成 `braun`（含连续自动对焦 CAF、启动/开流清零传感器 `HFLIP`/`VFLIP` 以与 `libcamera` 及上游 `rotation = <90>` 对齐避免倒置与 `-EPIPE`，以及 `/etc/braun/*.toml` 双前摄 `1.0x`/`0.7x` 角色配置）与原生 GPUI 相机应用，`libcamera` 同样可用 |
| **传感器 / SLPI** | ✅ 可用 | `hexagonrpcd` + `libssc` + `iio-sensor-proxy` 与 Phonewave `steinerd`（修复跳过 0 Hz SSC 档位、稳定 ≥20 Hz 连续采样）均已接通，加速度计/陀螺仪/磁力计/环境光/距离传感器工作正常；移掉无关传感器配置（`touch_gesture`/`max11261`/`sx932x`/`camera_vsync`）后 SLPI 深度睡眠恢复正常（~0.13 Hz / ~100%） |
| **温控** | ✅ 可用 | 已补齐 6 路 PM8998 ADC 热敏分区（`xo` / `sdm-skin` / `quiet` / `pa` / `pmi` / `usbc`） |
| **休眠 (`s2idle`)** | ✅ 可用 | 高通 PSCI 固件不提供 `deep` (S3)，系统走 `s2idle` + `CXSD`/`AOSD`。修完 UFS/GDSC/`clk-rpmh`/`MM1`/`ALC` 后，`7.43s` `s2idle` 实测 `qcom_stats` `cxsd` **91.8%**（`6.82s` / 24 次）、`aosd` **91.4%**（`6.79s` / 24 次），干净唤醒无看门狗 |
| **USB-C 视频输出** | ❌ 硬件不支持 | Pixel 3 物理上未接通 DP Alt Mode，无法直接转接 HDMI/DP |

## 桌面档位 & 内存

4GB 内存默认开了 `zram-tools`（zstd，50% 内存 ≈ 2GB swap）。CI 的 `profile` 参数可选：

* `denial`（**默认**）：Denial Wayland 合成器 + 移动壳（配套 `denialctl`、原生 GPUI 应用 `blueline-power`/`blueline-ota`/`calls`/`messages`/`camera`/`sensors`、Phonewave 后端 `dmail`/`braun`/`steinerd`/`callaudio`、**Droidloom** Android 容器以及 **COSMIC** 应用套件 `cosmic-files`/`term`/`edit`/`player`）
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

同时会发布到 GitHub Releases（tag 格式 `ota-YYYY.MM.DD-<short_sha>`），包含 `manifest.json`、`blueline-overlay_*.deb`、`blueline-denial-apps_*.deb`、内核 `.deb`、`boot.img` 以及按版本号增量跳过的 `droidloom-*`/`cosmic-*` 扩展包，手机里可直接用 `blueline-ota`（原生 Denial GPUI 界面）更新。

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

* `kernel/`：内核构建脚本、`config-sdm845.aarch64`、`debian-blueline.fragment` 和 `patches/0001..0016`
* `apps/`：原生 Denial GPUI 小工具源码（`blueline-power`、`blueline-ota`）
* `packaging/`：Denial/Phonewave 应用与 Droidloom 的 Debian 打包脚本及本地补丁
* `rootfs/`：`build-rootfs.sh`、`pack-bootimg.sh`、`pack-overlay-deb.sh` 及 `overlay/`（systemd 服务、调度/IRQ 调优、sleep 钩子、UCM2、`/etc/braun` 相机配置、OTA apply 脚本）
* `drivers/`：树外内核驱动（`cs40l20-blueline`、`p9221-blueline`）
* `fingerprint/`：`qcom-qseecom-mobile` 内核模块与 `tz-qsee-fingerprintd` 守护进程
* `DEVLOG.md`：早期调研和 bring-up 记录

## 后记：SDM845 休眠投票 (`cxsd`/`aosd`) 踩坑速记

排查 `blueline` 的 `s2idle` 硬件深度休眠（`qcom_stats/{cxsd,aosd}` 长期为 `0`）时，挖出了一整条隐蔽的拦截链，留给后来折腾 SDM845 主线的朋友直接复用：

### 最大暗坑：Bootloader 遗留的 `ALC` BCM 投票（`0x50010 = 0x2000000f`）

* **症状**：就算 `cx.lvl`、`mx.lvl`、`xo.lvl`、`lnbclka3`、`MM1` 以及全部 30 项能被 `rpmh_send_msg` 抓到的 APSS 投票都已清零，4 个子系统（`adsp`/`cdsp`/`modem`/`slpi`）也都正常睡眠，`cxsd` 和 `aosd` 依然纹丝不动为 `0`。
* **为什么用 ftrace 永远抓不到**：高通 `ALC`（Active Latency Client，VCD 10，本质上是“禁止 DDR 睡眠以降低延迟”）在主线 `drivers/interconnect/qcom/sdm845.c` 里**没有任何节点接管**。Linux 从来没写过 `0x50010`，因此它既不会出现在 `interconnect_summary` / `rpmh_apps_rsc/cache`，也不会出现在 `rpmh_send_msg` 的休眠 trace 窗口里，导致 bootloader 留下的 `0x2000000f`（`valid=1, vote_y=0xf`）投票在硬件里永久生效。
* **怎么揪出来的**：通过 `rpmh_read()` 逐地址硬件回读扫遍 `cmd-db` 全部 123 个地址后，唯一露馅的未接管非零 BCM 就是 `0x50010 ALC = 0x2000000f`（诊断 debugfs 补丁已在定位完成后移除）。
* **修复与实测**：参考上游 LKML RFC（Michael Auer，`20261013202611.3070778-2/3-mick@yoxcu.de`），用补丁 [0014](kernel/patches/0014-interconnect-qcom-sdm845-drop-alc-boot-vote.patch) 在 `mem_noc` 上注册无消费者的 `alc` 节点与 `bcm_alc`（`.enable_mask = GENMASK(3, 0)`），让 `sync_state` 把 bootloader 遗留投票清零。`blueline` 实测 `0x50010` 硬件回读变为 `0x00000000`，`7.43s` `s2idle` 中 `cxsd` 计数 `24` / **`6.82s`（91.8%）**、`aosd` 计数 `24` / **`6.79s`（91.4%）**，干净唤醒无看门狗。

### 顺手排掉的另外 4 个真坑

* **UFS `bi_tcxo` 泄漏（补丁 [0011](kernel/patches/0011-scsi-ufs-qcom-guard-ufs_qcom_enable_lane_clks.patch)）**：`ufs_qcom_enable_lane_clks()` 缺少 `is_lane_clks_enabled` 保护，每次唤醒给 8 路 UFS 时钟和 `bi_tcxo` 永久泄漏 `+1` 引用计数。
* **`gcc`/`gpucc` `state_synced:0`（Commit `62b0a75`）**：因 `793000.rng` 未绑定驱动、`506a000.gmu` 由 GPU 内部接管，导致 9 个 GDSC 被打上 `stay_on=true`，把 `cx.lvl`/`mx.lvl` 锁死在 `0x3`；靠 cmdline 加 `fw_devlink.sync_state=timeout` 和 `CONFIG_HW_RANDOM_QCOM=y` 解开。
* **`clk-rpmh.c` 的 active-only (`_ao`) 时钟漏写 `SLEEP` TCS（补丁 [0012](kernel/patches/0012-clk-qcom-clk-rpmh-initialize-sleep-state-for-active-only.patch)）**：像 `RPMH_LN_BB_CLK3_A` 这种只 prepare `_ao` peer 的时钟，`RPMH_SLEEP_STATE` 位一直是 `0 -> 0`，导致 `sleep_val` 停在 `UINT_MAX` 被 `is_req_valid()` 跳过，休眠期 `lnbclka3` 仍被 VRM 锁在 `ON`。
* **`bcm_mm1.keepalive_sleep` 与 SLPI 无关传感器（补丁 [0013](kernel/patches/0013-interconnect-qcom-sdm845-drop-mm1-keepalive-sleep.patch)）**：`sdm845-mainline` 下游提交 `165cf047` 为了规避 IPA 唤醒卡死把 `MM1 = 0x20004001` 锁在了休眠态；另外手机端保留 `touch_gesture` / `max11261` / `sx932x` / `camera_vsync` 配置会让 SLPI 陷入 ~445 Hz 异常睡醒（移掉后立刻回到 0.13 Hz / 100% 深度睡眠）。
