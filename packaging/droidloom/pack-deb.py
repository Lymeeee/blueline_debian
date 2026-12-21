#!/usr/bin/env python3
"""Convert official aarch64 Droidloom pacman archives into Debian 13 arm64 .deb packages."""

import argparse
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

HELPER = "/usr/lib/droidloom/droidloom-package-helper"
PACMAN_ONLY = (".BUILDINFO", ".MTREE", ".PKGINFO", "usr/share/libalpm")
DEBIAN_DEPENDS = (
    "libc6 (>= 2.39), libgcc-s1, libgbm1, libdrm2, libwayland-client0, "
    "libxkbcommon0, libpipewire-0.3-0t64, libvulkan1, pipewire, systemd, polkitd, "
    "pkexec, util-linux, e2fsprogs, iproute2, nftables, iptables, adb, kmod, tar, zstd"
)
DEBIAN_RECOMMENDS = "wireplumber, mesa-vulkan-drivers"

RUNTIME_BINARIES = {
    "usr/bin/droidloom-supervisor": "droidloom-supervisor",
    "usr/bin/droidloomctl": "droidloomctl",
    "usr/bin/droidloomd": "droidloomd",
    "usr/bin/droidloom-wayland": "droidloom-wayland",
    "usr/bin/droidloom-applications": "droidloom-applications",
    "usr/bin/droidloom-audio": "droidloom-audio",
    "usr/bin/droidloom-gpu-server": "droidloom-gpu-server",
    "usr/bin/droidloom-devices": "droidloom-devices",
    "usr/bin/droidloom-doctor": "droidloom-doctor",
    "usr/lib/droidloom/droidloom-package-helper": "droidloom-package-helper",
}


def parse_pkginfo(archive: Path) -> dict:
    raw = subprocess.check_output(["bsdtar", "-xOf", str(archive), ".PKGINFO"], text=True)
    fields: dict[str, list[str]] = {}
    for line in raw.splitlines():
        if " = " in line:
            k, v = line.split(" = ", 1)
            fields.setdefault(k, []).append(v)

    pkgver = fields["pkgver"][0]
    version, release = pkgver.rsplit("-", 1)
    deps = []
    for dep in fields.get("depend", []):
        if not dep.startswith("droidloom-"):
            continue
        idx = next((i for i, ch in enumerate(dep) if ch in "<>="), len(dep))
        name = dep[:idx]
        rest = dep[idx:]
        if not rest:
            deps.append(name)
        else:
            v_idx = next((i for i, ch in enumerate(rest) if ch not in "<>="), len(rest))
            op, ver = rest[:v_idx], rest[v_idx:]
            if op == "<":
                op = "<<"
            elif op == ">":
                op = ">>"
            deps.append(f"{name} ({op} {ver})")

    return {
        "name": fields["pkgname"][0],
        "version": version,
        "release": release,
        "description": fields["pkgdesc"][0],
        "license": " AND ".join(fields.get("license", ["GPL-3.0-or-later"])),
        "built": fields["builddate"][0],
        "deps": deps,
    }


def maintainer_scripts(name: str) -> dict[str, str]:
    stop = f"[ ! -x {HELPER} ] || {HELPER} before-upgrade\n"
    configure = (
        f'if [ "$1" = configure ] && [ -x {HELPER} ]; then\n'
        "  if [ -d /run/systemd/system ]; then\n"
        "    systemctl daemon-reload\n"
        "    deb-systemd-invoke --user daemon-reload || :\n"
        "  fi\n"
        f"  {HELPER} after-install\n"
        "fi\n"
    )
    wrap = lambda body: f"#!/bin/sh\nset -e\n{body}"
    if name == "droidloom-runtime":
        return {
            "preinst": wrap(stop),
            "prerm": wrap(f'[ "$1" != remove ] || {HELPER} before-remove\n'),
            "postinst": wrap(configure),
        }
    if name == "droidloom-gapps":
        return {
            "preinst": wrap(stop),
            "prerm": wrap(stop),
            "postinst": wrap(configure),
        }
    return {"preinst": wrap(stop)}


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("archive", type=Path)
    parser.add_argument("output_dir", type=Path)
    parser.add_argument("--cargo-target", type=Path, default=None)
    args = parser.parse_args()

    meta = parse_pkginfo(args.archive)
    args.output_dir.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="deb-arm64-") as tmp:
        root = Path(tmp) / "root"
        root.mkdir()
        cmd = ["bsdtar", "-xf", str(args.archive), "-C", str(root)]
        cmd.extend(f"--exclude={p}" for p in PACMAN_ONLY)
        subprocess.check_call(cmd)

        if meta["name"] == "droidloom-runtime" and args.cargo_target is not None:
            for rel_dst, bin_name in RUNTIME_BINARIES.items():
                src_bin = args.cargo_target / bin_name
                dst_bin = root / rel_dst
                if not src_bin.is_file():
                    raise FileNotFoundError(f"Missing compiled binary: {src_bin}")
                dst_bin.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src_bin, dst_bin)
                os.chmod(dst_bin, 0o755)

        docs = root / "usr/share/doc" / meta["name"]
        docs.mkdir(parents=True, exist_ok=True)
        (docs / "copyright").write_text(
            f"License: {meta['license']}\nThe notices are in /usr/share/licenses.\n"
        )

        du_out = subprocess.check_output(
            ["du", "-s", "--apparent-size", "--block-size=1024", str(root)], text=True
        )
        installed_kb = int(du_out.split()[0])

        depends = list(meta["deps"])
        recommends_line = ""
        if meta["name"] == "droidloom-runtime":
            depends.append(DEBIAN_DEPENDS)
            recommends_line = f"Recommends: {DEBIAN_RECOMMENDS}\n"
        depends_line = f"Depends: {', '.join(depends)}\n" if depends else ""

        control_dir = root / "DEBIAN"
        control_dir.mkdir()
        (control_dir / "control").write_text(
            f"Package: {meta['name']}\n"
            f"Version: {meta['version']}-{meta['release']}\n"
            "Architecture: arm64\n"
            "Maintainer: blueline-ci <blueline-ci@github-actions>\n"
            f"Installed-Size: {installed_kb}\n"
            f"{depends_line}{recommends_line}"
            "Section: otherosfs\n"
            "Priority: optional\n"
            "Homepage: https://github.com/denialwm/droidloom\n"
            f"Description: {meta['description']}\n"
        )

        menu_rel = "etc/xdg/menus/applications-merged/droidloom.menu"
        if (root / menu_rel).is_file():
            (control_dir / "conffiles").write_text(f"/{menu_rel}\n")

        for script_name, body in maintainer_scripts(meta["name"]).items():
            script_path = control_dir / script_name
            script_path.write_text(body)
            os.chmod(script_path, 0o755)

        out_deb = args.output_dir / f"{meta['name']}_{meta['version']}-{meta['release']}_arm64.deb"
        env = os.environ.copy()
        env["SOURCE_DATE_EPOCH"] = meta["built"]
        subprocess.check_call(
            ["dpkg-deb", "--root-owner-group", "-Zzstd", "-z9", "--build", str(root), str(out_deb)],
            env=env,
        )
        print(f"Built {out_deb}")


if __name__ == "__main__":
    main()
