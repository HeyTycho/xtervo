# Wayland DnD 测试注入器（非产品代码）

`e2e_wayland_sway_tab_dnd.sh` / `e2e_wayland_kwin_tab_dnd.sh` 需要以下两个小工具：

## wlr_vptr（sway / wlroots virtual-pointer）

- 依赖：`wayland-client` 开发头、`wayland-scanner`、`gcc`，以及
  `wlr-virtual-pointer-unstable-v1.xml`（来自 wlroots / wlr-protocols）。
- 生成与编译：
  ```bash
  wayland-scanner client-header wlr-virtual-pointer-unstable-v1.xml wlr-virtual-pointer-unstable-v1-client-protocol.h
  wayland-scanner private-code wlr-virtual-pointer-unstable-v1.xml wlr-virtual-pointer-unstable-v1-protocol.c
  gcc -O2 -o /tmp/wlr_vptr wlr_vptr.c wlr-virtual-pointer-unstable-v1-protocol.c $(pkg-config --cflags --libs wayland-client)
  ```
- Debian 12 guest 安装依赖：`apt-get install -y build-essential libwayland-dev pkg-config`
  （bookworm 无 wlr-protocols 包；XML 可取自 wlroots/wlr-protocols 源码或
  Cargo 的 `wayland-protocols-wlr` crate）。
- 协议广播检查：`wayland-info` 应列出 `zwlr_virtual_pointer_manager_v1`。

## kwin_fake_inject（KWin org_kde_kwin_fake_input）

- 依赖：`wayland-client` 开发头、`wayland-scanner`、`gcc`，以及
  `org_kde_kwin_fake_input` v6 XML（KDE plasma-wayland-protocols 的
  `fake-input.xml`）。
- 生成与编译：
  ```bash
  wayland-scanner client-header fake-input.xml fake-input-client-protocol.h
  wayland-scanner private-code fake-input.xml fake-input-protocol.c
  gcc -O2 -o /tmp/kwin_fake_inject kwin_fake_inject.c fake-input-protocol.c $(pkg-config --cflags --libs wayland-client)
  ```
- 需通过 KWin 的私有 `--inputmethod` 连接启动：
  ```bash
  mkfifo /tmp/kwin-fake.fifo
  printf '#!/bin/sh\nexec /tmp/kwin_fake_inject /tmp/kwin-fake.fifo\n' > /tmp/kwin-fake-wrapper.sh
  chmod +x /tmp/kwin-fake-wrapper.sh
  kwin_wayland --virtual --no-lockscreen --no-kactivities \
    --socket wayland-kde --inputmethod /tmp/kwin-fake-wrapper.sh \
    --width 1280 --height 800
  ```
- Fedora 42 guest 安装依赖：`dnf install -y gcc wayland-devel pkgconf-pkg-config`。
- 测试脚本还使用 KWin 的 `Placement=Centered`（`kwinrc`）与
  `org.kde.kglobalaccel` 的 `Window Quick Tile Right` 摆放第二窗口。
