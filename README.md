# blueline_debian

自己折腾的 **Google Pixel 3 (`google-blueline`)** 主线 Linux 镜像构建仓库：用户态是纯 **Debian `trixie` (arm64)**，内核基于 **`sdm845-mainline/linux` (`sdm845-7.3.7-r0`)** 加上一系列本地补丁，全部走 GitHub Actions 原生 ARM64 runner 自动出包，并且带了一个简单的 OTA 更新器。

写这个仓库的主要目的就是不想混用 Mobian / Alpine 的第三方源：高通主线需要的那套用户态组件（`rmtfs`、`pd-mapper`、`tqftpserv`、`qrtr-tools`、`droid-juicer`、`qbootctl`）Debian 官方源里本来就都有，内核自己打成 `.deb` 装进去，维护起来干净很多。

## 硬件驱动情况

实机为 Pixel 3 (SDM845 / 4GB RAM / UFS 4K 扇区)，当前状态如下：

| 模块 | 状态 | 说明 |
| --- | --- | --- |
| **显示 & GPU** | ✅ 可用 | LG SW43408 OLED + Adreno 630；支持 DCI-P3 D65 EDID、出厂 ICC、DSI DSPP PQ LUT HDR 通路（`10→8` 抖动 + 1023 档 HBM）、60Hz 平滑背光渐变（补丁 `0023`）与 `bluelined` 原生 Rust 事件驱动自动亮度；`blueline-sched-tune.service` 为 `deniald` 开启 RT 调度与 GPU IRQ 绑核 |
| **触控** | ✅ 可用 | `stmfts5`；补丁 `0017` 已在驱动内修复 `s2idle` 唤醒竞态并自动重试上电，`blueline-resume.sh` 仅保留失联兜底与 IRQ 绑核 |
| **USB-C & 充电** | ✅ 可用 | PMI8998 Type-C / PD PHY，支持 DRP、USB 3.0 5Gbps、9V/18W USB-PD 快充；已修复 `pmi8998_fg` 电量计电流正负号；统一 Rust 守护 `bluelined` + 原生 GPUI **Pixel Manager** 集成旁路/禁充、电量上限、自动亮度、HDR、NFC 读卡、外设、Titan M、光谱仪与系统更新 |
| **无线充电** | ✅ 可用 | `i2c10` 上的 `p9221` 驱动与 PMI8998 `DCIN` 通路（补丁 `0015`）已打通并随内核自动打包；支持 Qi BPP 5V/900mA 与 EPP 9V/1100mA、`dc-plugin` 状态上报及旁路供电联动 |
| **USB 多功能 Gadget** | ✅ 可用 | 基于 ConfigFS 的多功能切换（`ncm` 网卡 `172.16.42.1/24` / `storage` 启动盘 ISO 列表直选 / `hid` 键鼠 / `uvc` 摄像头 / `off`），通过 `bluelined` 在 Pixel Manager 内免 root 弹窗一键切换；休眠未插线时由 `blueline-usb-sleep.sh` 自动解绑保休眠 |
| **Wi-Fi** | ✅ 可用 | `ath10k_snoc` (WCN3990)。`blueline-wifi-fix.service` 延迟加载避开 MPSS 启动竞态；补丁 `0024` 已修复断连/休眠期 `DISABLE_KEY` 3 秒 `-110` 超时拖慢进休眠的问题 |
| **蜂窝 / GPS** | ✅ 可用 | Snapdragon X20；集成 `dmail` (phonewave, `qmap v5`)；`bluelined` 内置按需 QMI LOC 硬件 GPS（关闭时零后台零功耗，开启后在 Pixel Manager 显示实时星历/坐标一键复制并提供 NMEA `127.0.0.1:2948`） |
| **音频** | ✅ 可用 | WCD9340 + 双 CS35L36 立体声外放（顶部听筒微调平衡）+ 双麦立体声录音（底部 `DMIC4` + 顶部 `DMIC0`，另提供后置 `DMIC3`）+ PipeWire WebRTC 回声消除/降噪虚拟麦（`90-blueline-audio.conf`） |
| **指纹** | ✅ 可用 | FPC1270，通过自建的 `qcom_qseecom_mobile.ko` + `tz-qsee-fingerprintd` 走 TrustZone（含 UFS RPMB listener 和 Keymaster4 HAT 鉴权） |
| **线性马达** | ✅ 可用 | `i2c5` 上的 `cs40l20`，由 `bluelined` 提供清脆短振并可在 Pixel Manager 外设页直接测试多种触感波形 |
| **相机 & 闪光灯** | ✅ 可用 | 后摄 IMX363（2016×1512 60fps binned 低果冻预览 + 12MP 全像素连拍）+ `lc898219xi` 闭环 VCM 连续对焦 + `lc898123f40` 纯陀螺仪 OIS（`STILL` 防果冻、关闭未校准 Shift）+ 60Hz Smith Predictor 平滑自动曝光 + 双前摄 IMX355（含 `ak7375` AF）+ PMI8998 双色温闪光灯/手电筒 |
| **传感器 / SLPI** | ✅ 可用 | `hexagonrpcd` + `libssc` + `iio-sensor-proxy` 与 Phonewave `steinerd`（修复跳过 0 Hz SSC 档位、稳定 ≥20 Hz 连续采样）均已接通，加速度计/陀螺仪/磁力计/环境光/距离传感器工作正常；后置 **ST VD6281** 6 通道多光谱传感器（补丁 `0026`，IIO 按需单次/连测采样 + 500ms 自动断电）在 Pixel Manager 展示色温与 6 通道柱状图；SLPI Active Edge（`max11261`）默认禁用保护深睡，可在 Pixel Manager 芯片页按需开关 |
| **NFC** | ✅ 可用 | NXP PN557（`i2c3 @ 0x28`），启用 `CONFIG_NFC_DIGITAL`，补丁 `0027` 放开 Listen Mode 卡模拟，补丁 `0028` 启用 TagCmd (`0x80`) MIFARE Classic 接口；`bluelined` 原生 Rust Generic Netlink + `AF_NFC` 读卡、M1 标准密钥扇区读取与门禁卡模拟（关闭时硬断电零功耗），Pixel Manager 独立 **NFC** 页提供读卡、可模拟判定、持久化卡包、一键模拟未加密 ISO14443-A UID 门禁卡、MIFARE Classic 扇区读取（标准公开密钥 + 自有卡片自定义密钥文件）与刷卡历史 |
| **Titan M 安全芯片** | ✅ 可用 | Google Citadel（`spi4 @ 0`，补丁 `0025`），暴露 `/dev/citadel0`；`bluelined` 原生 Rust Nugget V1 客户端按需读取固件版本、Chip ID、Board ID 与深睡统计并在 Pixel Manager 展示 |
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

* `kernel/`：内核构建脚本、`config-sdm845.aarch64`、`debian-blueline.fragment` 和 `patches/0001..0028`
* `apps/`：统一 Rust 硬件守护 `bluelined`、原生 GPUI 应用 **Pixel Manager**（`blueline-apps`，整合电源/NFC/外设/芯片/OTA）与离线充电界面 `blueline-charger`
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
