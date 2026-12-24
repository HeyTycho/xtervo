#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Snap manifest 本地静态校验（不联网、不构建、不调用 snap install/upload，
# 不需要 snapcraft/sudo）。
#
# 覆盖：
#   1. bash -n packaging/snap/build-snap.sh；
#   2. PyYAML 解析 packaging/snap/snapcraft.yaml，校验基础字段、confinement、
#      amd64 平台、app 名为 xtervo、command 指向 bin/xtervo、common-id/desktop、
#      plugin/rust-channel/build-packages/stage-packages/override-build；
#   3. 校验 manifest 引用的仓库文件都存在，desktop/icon/AppStream metainfo
#      与现有 packaging 一致（desktop-file-validate/xmllint/appstreamcli 可选）；
#   4. 若 snapcraft 存在只打印信息，不执行构建；缺失时明确 SKIP（不伪造）。
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD

CHECKS=0
MANIFEST="$ROOT/packaging/snap/snapcraft.yaml"
DESKTOP="$ROOT/packaging/flatpak/io.github.HeyTycho.Xtervo.desktop"
METAINFO="$ROOT/packaging/flatpak/io.github.HeyTycho.Xtervo.metainfo.xml"
BUILD_SCRIPT="$ROOT/packaging/snap/build-snap.sh"

pass() {
    CHECKS=$((CHECKS + 1))
    printf '  PASS  %s\n' "$1"
}
fail() {
    printf '  FAIL  %s\n' "$1" >&2
    exit 1
}
skip() { printf '  SKIP  %s\n' "$1"; }
note() { printf '\n== %s ==\n' "$1"; }

assert_file() { [[ -f "$1" ]] && pass "$2" || fail "$2（缺文件 $1）"; }

note "1/4 脚本语法"
[[ -f "$BUILD_SCRIPT" ]] || fail "缺少 $BUILD_SCRIPT"
bash -n "$BUILD_SCRIPT" && bash -n "$0" &&
    pass "bash -n 通过（build-snap.sh / test_snap_manifest.sh）" ||
    fail "bash -n 失败"

note "2/4 manifest 结构 / 字段 / 引用文件"
assert_file "$MANIFEST" "packaging/snap/snapcraft.yaml 存在"
assert_file "$DESKTOP" "复用 desktop 文件存在（packaging/flatpak/）"
assert_file "$METAINFO" "复用 AppStream metainfo 存在（packaging/flatpak/）"
assert_file "$ROOT/assets/icon.png" "512 图标存在"
assert_file "$ROOT/assets/icon-small.png" "64 图标存在"

if command -v python3 >/dev/null 2>&1 && python3 -c 'import yaml' >/dev/null 2>&1; then
    if python3 - "$ROOT" "$MANIFEST" <<'PY'
import os
import re
import struct
import sys
import xml.etree.ElementTree as ET

import yaml

root, manifest_path = sys.argv[1], sys.argv[2]


def repo_file(rel):
    assert isinstance(rel, str) and rel, rel
    assert not os.path.isabs(rel), f"absolute path not allowed: {rel}"
    path = os.path.normpath(os.path.join(root, rel))
    assert path.startswith(root + os.sep), f"path escapes repo: {rel}"
    assert os.path.isfile(path), f"missing referenced file: {rel}"
    return path


with open(manifest_path, encoding="utf-8") as f:
    m = yaml.safe_load(f)
assert isinstance(m, dict), "manifest root must be a mapping"

assert m["name"] == "xtervo", m["name"]
assert m.get("title") == "xtervo", m.get("title")
assert isinstance(m["summary"], str) and m["summary"].strip()
assert len(m["summary"]) <= 79, f"summary too long ({len(m['summary'])} > 79)"
assert isinstance(m["description"], str) and len(m["description"].strip()) > 20
assert m["license"] == "GPL-3.0-only", m["license"]
assert m["base"] == "core24", m["base"]
assert m["build-base"] == "core24", m["build-base"]
assert m["grade"] == "stable", m["grade"]
# Terminals need the host shell, dotfiles, serial devices and plugins; classic
# is the deliberate choice. Guard against accidental devmode/strict drift.
assert m["confinement"] == "classic", m["confinement"]

platforms = m.get("platforms")
assert isinstance(platforms, dict) and list(platforms) == ["amd64"], platforms
assert m["adopt-info"] == "xtervo", m.get("adopt-info")
icon_path = repo_file(m["icon"])

with open(os.path.join(root, "Cargo.toml"), encoding="utf-8") as f:
    cargo = f.read()
pkg_section = re.search(
    r"(?ms)^\[workspace\.package\](.*?)(?=^\[|\Z)", cargo
)
assert pkg_section, "Cargo.toml missing [workspace.package]"
version = re.search(r'^version\s*=\s*"([^"]+)"', pkg_section.group(1), re.M)
rust_version = re.search(
    r'^rust-version\s*=\s*"([^"]+)"', pkg_section.group(1), re.M
)
assert version and rust_version, "Cargo.toml missing version/rust-version"
version = version.group(1)
rust_version = rust_version.group(1)

apps = m.get("apps")
assert isinstance(apps, dict) and list(apps) == ["xtervo"], apps
app = apps["xtervo"]
assert app["command"] == "bin/xtervo", app["command"]
assert os.path.basename(app["command"]) == "xtervo"
assert app["common-id"] == "io.github.HeyTycho.Xtervo", app["common-id"]
desktop_target = "usr/share/applications/io.github.HeyTycho.Xtervo.desktop"
assert app["desktop"] == desktop_target, app["desktop"]

parts = m.get("parts")
assert isinstance(parts, dict) and list(parts) == ["xtervo"], list(parts or {})
part = parts["xtervo"]
assert part["plugin"] == "rust", part["plugin"]
assert part["source"] == ".", part["source"]
assert str(part["rust-channel"]) == rust_version, (
    f"rust-channel={part['rust-channel']} != Cargo rust-version={rust_version}"
)

required_build = [
    "build-essential",
    "cmake",
    "ninja-build",
    "pkg-config",
    "python3",
    "libudev-dev",
    "libxkbcommon-dev",
    "libxkbcommon-x11-dev",
    "libx11-dev",
    "libxcursor-dev",
    "libxrandr-dev",
    "libxi-dev",
    "libgl1-mesa-dev",
    "libfontconfig1-dev",
    "libfreetype6-dev",
    "libwayland-dev",
]
for pkg in required_build:
    assert pkg in part["build-packages"], f"missing build-package: {pkg}"

required_stage = [
    "fonts-dejavu-core",
    "libfontconfig1",
    "libfreetype6",
    "libgl1",
    "libwayland-client0",
    "libx11-6",
    "libx11-xcb1",
    "libxkbcommon0",
    "libxkbcommon-x11-0",
    "libxcursor1",
    "libxrandr2",
    "libxi6",
    "libudev1",
]
for pkg in required_stage:
    assert pkg in part["stage-packages"], f"missing stage-package: {pkg}"

build = part.get("override-build", "")
assert isinstance(build, str) and build
assert "cargo build --locked --release -p xtervo-app --bin xtervo" in build
assert 'craftctl set version="$version"' in build
assert '"$CRAFT_PART_INSTALL/bin/xtervo"' in build
for rel in [
    "packaging/flatpak/io.github.HeyTycho.Xtervo.desktop",
    "packaging/flatpak/io.github.HeyTycho.Xtervo.metainfo.xml",
    "assets/icon.png",
    "assets/icon-small.png",
    "LICENSE",
    "THIRD_PARTY_NOTICES.md",
    "docs/LICENSING.md",
]:
    assert rel in build, f"override-build missing {rel}"

# Every repo-relative path mentioned by the manifest must exist.
manifest_text = yaml.safe_dump(m, sort_keys=True)
referenced = set(
    re.findall(r"(?<![\w/])((?:packaging|assets|docs)/[A-Za-z0-9._+/-]+)", manifest_text)
)
for rel in [m["icon"], *sorted(referenced)]:
    repo_file(rel)
for rel in [
    "packaging/flatpak/io.github.HeyTycho.Xtervo.desktop",
    "packaging/flatpak/io.github.HeyTycho.Xtervo.metainfo.xml",
    "Cargo.toml",
    "Cargo.lock",
    "LICENSE",
    "THIRD_PARTY_NOTICES.md",
    "docs/LICENSING.md",
]:
    repo_file(rel)

# Desktop entry integration (shared with Flatpak).
desktop_rel = "packaging/flatpak/io.github.HeyTycho.Xtervo.desktop"
meta_rel = "packaging/flatpak/io.github.HeyTycho.Xtervo.metainfo.xml"
with open(os.path.join(root, desktop_rel), encoding="utf-8") as f:
    desktop = f.read()
assert "Type=Application" in desktop
assert "Exec=xtervo" in desktop
assert "TryExec=xtervo" in desktop
assert "Icon=io.github.HeyTycho.Xtervo" in desktop
assert desktop_target.endswith(
    "/" + os.path.basename(desktop_rel)
), (desktop_target, desktop_rel)

# PNG icons must have the expected dimensions.
def png_size(path):
    with open(path, "rb") as f:
        header = f.read(24)
    assert header[:8] == b"\x89PNG\r\n\x1a\n", f"not a PNG: {path}"
    return struct.unpack(">II", header[16:24])


assert png_size(icon_path) == (512, 512), png_size(icon_path)
small = repo_file("assets/icon-small.png")
assert png_size(small) == (64, 64), png_size(small)

# AppStream metainfo integration.
meta_path = repo_file(meta_rel)
meta_root = ET.parse(meta_path).getroot()
assert meta_root.tag == "component", meta_root.tag
assert meta_root.findtext("id") == app["common-id"], meta_root.findtext("id")
assert meta_root.findtext("project_license") == "GPL-3.0-only"
assert meta_root.findtext("metadata_license") == "CC0-1.0"
launchable = meta_root.find("./launchable[@type='desktop-id']")
assert launchable is not None and launchable.text == os.path.basename(desktop_rel), (
    launchable.text if launchable is not None else None
)
releases = [
    r.attrib.get("version") for r in meta_root.findall("./releases/release")
]
assert version in releases, f"metainfo releases {releases} lack Cargo version {version}"

print(
    f"manifest ok: xtervo {version}, rust {rust_version}, classic/core24/amd64, "
    f"app=xtervo command={app['command']}"
)
PY
    then
        pass "YAML 结构/字段、Cargo 版本与 rust-channel、desktop/icon/metainfo 交叉校验通过"
    else
        fail "Snap manifest 校验失败：$MANIFEST"
    fi
else
    skip "PyYAML 未安装，跳过 manifest YAML 解析（仍需 python3 + PyYAML 才能完整校验）"
fi

note "3/4 可用工具校验 desktop / XML / AppStream（可选）"
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$DESKTOP" &&
        pass "desktop-file-validate 通过" || fail "desktop 文件校验失败"
else
    skip "desktop-file-validate 未安装"
fi
if command -v xmllint >/dev/null 2>&1; then
    xmllint --noout "$METAINFO" &&
        pass "xmllint --noout 通过" || fail "metainfo XML 不合法"
else
    skip "xmllint 未安装"
fi
if command -v appstreamcli >/dev/null 2>&1; then
    APPSTREAM_LOG="$(mktemp "${TMPDIR:-/tmp}/xtervo-snap-appstream.XXXXXX")"
    if appstreamcli validate --no-net "$METAINFO" >"$APPSTREAM_LOG" 2>&1; then
        rm -f -- "$APPSTREAM_LOG"
        pass "appstreamcli validate --no-net 通过"
    elif ! grep -qE '^E:' "$APPSTREAM_LOG" && grep -qE '^W:' "$APPSTREAM_LOG"; then
        # The shared metainfo currently has a pre-existing developer-id warning;
        # do not hide real errors, but do not fail on that warning either.
        rm -f -- "$APPSTREAM_LOG"
        pass "appstreamcli validate --no-net 无 error（仅有既有 warning）"
    else
        cat "$APPSTREAM_LOG" >&2
        rm -f -- "$APPSTREAM_LOG"
        fail "AppStream metainfo 校验失败"
    fi
else
    skip "appstreamcli 未安装"
fi

note "4/4 构建工具状态（不构建、不发布）"
if command -v snapcraft >/dev/null 2>&1; then
    printf '  INFO  snapcraft 可用：%s\n' "$(snapcraft --version 2>&1 | head -n 1)"
    printf '  INFO  未执行 snapcraft pack，避免在静态测试里联网/构建；见 packaging/snap/README.md\n'
else
    skip "snapcraft 未安装；未执行真实 Snap 构建（不伪造通过）"
fi
if command -v snap >/dev/null 2>&1; then
    printf '  INFO  snap CLI 可用：%s（不执行 install/upload/publish）\n' \
        "$(snap --version 2>&1 | head -n 1)"
else
    skip "snap CLI 未安装"
fi

note "结果"
printf '  %d 项检查通过，0 失败\n' "$CHECKS"
