# blueline_debian

纯 **Debian 主线 (`trixie`, arm64)** + **`sdm845-mainline` 内核** 的 Google Pixel 3 (`google-blueline`) GitHub Actions 自动构建仓库。

## 为什么是这个组合？

* **用户态 100% 纯 Debian 官方源**：不引入 Mobian 或 Alpine 源，高通主线必需的 `droid-juicer`、`rmtfs`、`protection-domain-mapper` (`pd-mapper`)、`tqftpserv`、`qrtr-tools`、`qbootctl` 均直接来自 Debian 官方仓库。
* **内核用 `sdm845-mainline` + pmaports 基础配置**：相比 Debian 官方通用的 `linux-image-arm64`，保留了 SDM845 / Pixel 3 社区尚未合入上游的显示、电源、音频等补丁，同时打成标准 `.deb` 包安装进系统。
* **针对 4GB 内存优化**：默认内置 `zram-tools`（zstd 压缩，50% 内存 = 2GB zram swap），并提供 4 种桌面档位可选：
  * `phosh`（**默认推荐**）：GNOME/GTK 生态手机桌面，内存占用比完整 GNOME 低约一半，触控适配好。
  * `cli`：纯命令行 + USB 网卡 + SSH，最省内存，适合挂载原厂分区做逆向/调试。
  * `sway`：Wayland 轻量平铺桌面。
  * `gnome`：完整 GNOME 桌面（4GB 内存配合 zram 可启动，但开浏览器容易吃紧，适合尝鲜对比）。

## GitHub Actions 触发方式

进入仓库的 **Actions -> Build Debian for Pixel 3 (blueline) -> Run workflow**，可选参数：
* `kernel_tag`：`sdm845-mainline/linux` 的 tag，默认 `sdm845-7.1-rc1-r0`
* `debian_suite`：默认 `trixie`
* `profile`：`phosh` / `cli` / `sway` / `gnome`

构建完成后在 Artifacts 下载：
* `blueline-boot-<profile>.img`
* `blueline-debian-<profile>.simg.zst`
* `linux-image-*.deb` / `linux-headers-*.deb`

## 刷入方法（Fastboot）

> **注意**：会清空 `userdata` 分区，请先备份手机数据；建议保持原厂 Android 的 `vendor_a/b` 和 `modem_a/b` 分区不要擦除，首次开机时 `droid-juicer` 会自动从中提取固件到 `/lib/firmware`。

```bash
# 1. 解压 sparse rootfs 镜像
zstd -d blueline-debian-phosh.simg.zst

# 2. 手机进入 fastboot 模式，刷入 boot 和 userdata
fastboot flash boot blueline-boot-phosh.img
fastboot flash userdata blueline-debian-phosh.simg
fastboot reboot
```

* 首次启动后 `droid-juicer` 会自动挂载原厂 `vendor`/`modem` 提取固件并自动重启一次。
* 首次启动后 `blueline-resize-rootfs.service` 会自动在线扩容 ext4 填满整个 `userdata` 分区，无需手动 `resize2fs`。
* 默认账户：`debian` / `debian`（`root` 密码同为 `debian`，进系统后请修改）。
* USB 网卡救急：插上电脑会虚拟出一个 USB NCM 网卡，手机端 IP 为 `172.16.42.1/24`（电脑端手动配 `172.16.42.2/24` 即可 `ssh debian@172.16.42.1`）。

## 挂载原厂系统分区做逆向 / 调试

系统启动后，原厂 Android 分区都在 `/dev/disk/by-partlabel/` 下，可直接只读挂载查看 `mixer_paths`、固件或提取 DTB：

```bash
sudo mkdir -p /mnt/vendor /mnt/modem
sudo mount -o ro /dev/disk/by-partlabel/vendor_a /mnt/vendor
sudo mount -o ro /dev/disk/by-partlabel/modem_a /mnt/modem
```
