# tz-qsee-fingerprintd

**Userspace `net.reactivated.Fprint` D-Bus Daemon & Hardware Plugins for Qualcomm QSEE**  
**Author:** Nitescu Ion Laurentiu `<contact@nyl.ro>`  
**License:** `GPL-2.0-or-later`

---

## 1. Overview

`tz-qsee-fingerprintd` implements the standard `net.reactivated.Fprint.Manager` and `net.reactivated.Fprint.Device` system D-Bus interfaces on top of `/dev/qseecom_mobile`. It includes:
- **`src/listener_worker.c`:** Normal-world QSEE storage listener workers (`Listener 10` File System and `Listener 28672` GPFS) jailing TrustZone template files inside `/var/lib/tz-qsee-fingerprintd/templates/`.
- **`src/dbus_device.c`:** Full multi-finger D-Bus state machine synchronizing `/var/lib/tz-qsee-fingerprintd/<user>.fingers` with TrustZone template FIDs (`CMD 0x0E`).
- **`src/plugin_loader.c`:** Automatic Device Tree `/proc/device-tree/compatible` detection and dynamic plugin loading.
- **`plugins/fp4_icnf7312/`:** Reference hardware plugin for the **Fairphone 4** (`Chipone ICNF7312` / `fngap64` / `Pangu R60C`). See [`plugins/fp4_icnf7312/README.md`](plugins/fp4_icnf7312/README.md) for hardware & protocol details.

---

## 2. Building

### Native Build (ARM64):
```sh
meson setup build --prefix=/usr
ninja -C build
sudo ninja -C build install
```

### Cross-Compiled Build (x86_64 -> aarch64):
```sh
meson setup build-aarch64 --cross-file aarch64-cross.txt --prefix=/usr
ninja -C build-aarch64
```

