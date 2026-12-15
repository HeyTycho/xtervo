# Wayland DnD 合成器矩阵证据（2026-12-15）

二进制：xtervo 0.6.1，commit `a9f16cdd29a4`，sha256
`9be8ba75cd035dadd0b19cb25b3765eefdc13bf2b7df953aa6330f519f12ffd7`。

## Host headless Mutter 42.9（GNOME 42.9）

- 命令：`XTERVO_BIN=dist/xtervo-dnd-main5 ./scripts/e2e_wayland_native_tab_dnd.sh`
- 坐标：脚本默认（TAB=(426,141), PLUS=(503,141), TARGET=(1200,400)）。
- 结果：**22 PASS / 0 FAIL / 0 SKIP**，原始输出见 `mutter42-host-run.log`。

## Ubuntu 24.04 KVM guest：GNOME Shell 46.0（headless Mutter 46）

- Guest：Ubuntu 24.04.5 LTS，GNOME Shell 46.0，KVM `xtervo-ime` SSH 2222；
  `gnome-shell --headless --wayland --no-x11 --virtual-monitor 1280x800`；
  指针注入：`org.gnome.Mutter.RemoteDesktop.Session`。
- 命令：
  ```bash
  XTERVO_BIN=/tmp/xtervo-dnd-final XTERVO_E2E_OUT=/tmp/xt-dnd-g46-final \
    XTERVO_E2E_TAB_X=385 XTERVO_E2E_TAB_Y=164 \
    XTERVO_E2E_PLUS_X=463 XTERVO_E2E_PLUS_Y=164 \
    ./scripts/e2e_wayland_native_tab_dnd.sh
  ```
- 坐标差异：GNOME 46 guest cell=9x19（host cell=9x22），窗口桌面位置在
  (279,153)，Tab1=(385,164)，plus=(463,164)。
- 结果：**22 PASS / 0 FAIL / 0 SKIP**，原始输出见 `gnome46-run.log`；
  各 case 日志见 `gnome46-*.log`（cross 含
  `start → enter → drop → moved → Finished`）。
- 发现并修正的 e2e 注入问题：
  1. 原 `NotifyPointerMotionRelative(-20000,-20000)` 归零会触发 GNOME 46
     左上角 hot corner 打开 overview，后续点击/拖拽落在 overview；改为
     右下角归位（无 hot corner）再相对移动到目标。
  2. GNOME 46 首个窗口首击有时只激活窗口；`ensure_two_tabs` 首击未出现
     `tabs=2` 时等待 0.6s 重试一次。
  - 修正后 host GNOME 42.9 复测仍 **22 PASS / 0 FAIL**。
## Debian 12 KVM guest：sway 1.7-6 / wlroots 0.15.1-6（headless）

- Guest：Debian GNU/Linux 12，KVM `xtervo-debian` SSH 2223；headless sway
  （`WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1
  WLR_HEADLESS_OUTPUTS=1`，输出 HEADLESS-1 1280x800，`default_border none`）。
- 注入：sway 广播 `zwlr_virtual_pointer_manager_v1` v2；guest 安装
  `build-essential libwayland-dev pkg-config`，编译 `scripts/wayland/wlr_vptr.c`
  （绝对 motion + button press/release），坐标 Tab1=(385,207)、plus=(465,207)
  （单窗 floating 720x420）。
- 结果：**21 PASS / 0 FAIL / 0 SKIP**（cross 5、roundtrip 4、tearoff 4、
  off 4、disabled 4）；原始输出见 `sway-run.log`，各 case 日志见
  `sway-*.log`。sway 脚本：`scripts/e2e_wayland_sway_tab_dnd.sh`。

## Fedora 42 KVM guest：KWin 6.6.4（headless `--virtual`）

- Guest：Fedora Linux 42，KVM `xtervo-fedora` SSH 2224；KWin 6.6.4
  `kwin_wayland --virtual --no-lockscreen --no-kactivities --socket wayland-kde
  --inputmethod <wrapper> --width 1280 --height 800`（`QT_QPA_PLATFORM=offscreen`）；
  `kwinrc` 固定 `[Windows] Placement=Centered`。
- 注入：`--inputmethod` 私有连接广播 `org_kde_kwin_fake_input` v6（主 socket
  无 virtual-pointer/keyboard）；guest 安装 `gcc wayland-devel
  pkgconf-pkg-config`，编译 `scripts/wayland/kwin_fake_inject.c` +
  `fake-input.xml`（plasma-wayland-protocols），通过 FIFO 发绝对 motion/button；
  第二窗口用 `org.kde.kglobalaccel` 的 `Window Quick Tile Right` 平铺。
- 结果：**21 PASS / 0 FAIL / 0 SKIP**；原始输出见 `kwin-run.log`，各 case 日志见
  `kwin-*.log`。KWin 脚本：`scripts/e2e_wayland_kwin_tab_dnd.sh`。

- 未覆盖：物理输入设备/物理桌面；`xdg_toplevel_drag_v1` 跟手未接；GNOME 48 /
  KWin 6+ 的 xdg_toplevel_drag 可选增强未做。
