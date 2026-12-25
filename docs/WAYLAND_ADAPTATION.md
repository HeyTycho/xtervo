# Wayland 原生适配（Phase 1）

> 分支：`feat/wayland-phase1`，基线 `6102bb9`（v0.5.0）。
> 前置调研：[`WAYLAND_SPIKE.md`](archive/WAYLAND_SPIKE.md)（GNOME 42 / headless 只读 spike）。
> 本轮目标：**能力探测 + 优雅降级**，不升级 winit/Slint、不新增系统依赖；
> X11/XWayland 行为必须与适配前一致。
>
> 2026-12-25 更新：新增 Wayland `GlobalShortcuts` portal 探测与可用时 Quake
> 注册/生命周期（§8），并复查 `xdg_toplevel_drag_v1` / layer-shell / 绝对定位 /
> 窗口图标的协议边界；GNOME 46 行为与日志契约保持不变。同时新增原生 Wayland
> `wl_data_device` 文本剪贴板/PRIMARY（`zwp_primary_selection_device_manager_v1`
> 合成器提供时）与外部 `text/uri-list` 文件拖放接收（vendor winit bridge；纯
> Wayland headless e2e：clipboard 12 PASS/0 FAIL、file drop 10 PASS/0 FAIL）。

---

## 1. 结论先行

在 Ubuntu 24.04.5 + GNOME Shell 46.0 / Mutter 46.2 + 真实 Wayland 会话上：

- **原生 Wayland 窗口可以正常启动、渲染、输入、全屏、resize、IME**；
- **原生 Wayland 文本剪贴板/PRIMARY 已可用**：通过 vendored winit
  `wl_data_device` selection bridge（set/get/clear，1 MiB/500 ms 有界读、最近
  keyboard/pointer serial；PRIMARY 走 `zwp_primary_selection_device_manager_v1`，
  合成器提供时）；失败回退 arboard/XWayland 并打印一次可读原因。图片剪贴板仍
  走 arboard/XWayland（纯 Wayland 无 `DISPLAY` 时不可用）；set/clear 需要最近
  输入 serial，失焦纯 Wayland 可能暂无 selection offer；
- **原生 Wayland 外部文件拖放已可用**：只接收 `text/uri-list` 并 fail-closed
  解析本地 `file://` URI（64 KiB/256 项/单路径 4096 字节上限，拒绝 HTTP/远程
  host/畸形/NUL/query/fragment），带窗口局部坐标 hover 到最近 pane；无窗口定位、
  运行时窗口图标仍不可用，已明确降级/拒绝，不再打印假成功日志；
- **全局热键 / Quake**：新增每进程一次、fail-closed 的
  `org.freedesktop.portal.GlobalShortcuts` 探测（进程内 zbus，不依赖 `gdbus`
  子进程）；GNOME 46（xdg-desktop-portal 1.18.4）未暴露该接口，
  日志明确 `[quake] GlobalShortcuts portal missing: ...`，Quake 保持 disabled、
  不注册 XWayland grab；仅当 portal 可用时才 `CreateSession`/`BindShortcuts`
  并监听 `Activated`，且 Wayland 只提供激活钩子（请求窗口注意/前置），
  不承诺定位/下拉显隐（见 §8）；
- **X11 回归**：强制 X11 客户端路径的 Quake 注册、`_NET_WM_ICON`、剪贴板/
  PRIMARY、窗口/渲染均保持原行为。

一句话：**纯 Wayland（无 XWayland）现已覆盖终端、IME、文本剪贴板/PRIMARY、
外部文件拖放与同进程跨窗口 Tab DnD；图片剪贴板、全局热键/Quake 完整定位、
layer-shell/绝对定位/运行时窗口图标与 `xdg_toplevel_drag_v1` 跟手仍受协议/
合成器边界限制。**

---

## 2. 平台探测设计

新增 `crates/app/src/platform.rs`，分两层判定，禁止用 `DISPLAY` 或
`xconn::connect().is_ok()` 判断“本进程是不是 X11”：

| 层 | 来源 | 使用场景 |
|---|---|---|
| **hint** | `WAYLAND_DISPLAY` / `WAYLAND_SOCKET` / `DISPLAY`，顺序与 winit 0.30.13 `EventLoop::new` 完全一致（空串按未设置） | `ui.show()` 之前：Quake 注册、圆角 worker、`--diagnose` |
| **confirmed** | winit raw window handle：`Xlib/Xcb` → X11，`Wayland` → Wayland | `ui.show()` 之后：图标、窗口扫描、最大化状态机 |

`Caps` 按后端给出能力，X11 全开，Wayland 全关：

```text
x11_window_ops / global_hotkey / window_icon / window_positioning /
xdnd_file_drop / x11_corners / x11_maximize_state
```

启动日志会同时打印 env hint 与 raw handle 确认：

```text
[platform] session=wayland desktop=ubuntu:GNOME wayland=wayland-0 x11_display=:0 xwayland=true ui_backend=wayland (env hint)
[platform] ui_backend=wayland (winit raw handle confirmed) ...
```

`--diagnose` 明确区分数据来源：

```text
ui_backend=wayland (env hint; 窗口未创建，按 winit env 规则推断) ...
xdg_app_id=xtervo
x11/xwayland view (DISPLAY=":0"; 不是本进程 Wayland 窗口，仅供参考):
screen=...   # XWayland 虚拟屏幕，不是 Wayland 窗口
x11/xwayland own windows (仅 X11 客户端，不含本进程 Wayland 窗口):
```

无 `DISPLAY` 时只打印 `x11: DISPLAY 未设置；跳过 X11/XWayland 探测`，不再输出
误导性的 screen/pointer/own windows。

---

## 3. 行为矩阵（本轮改动）

| 能力 | 原生 Wayland | X11 / XWayland | 实现 |
|---|---|---|---|
| 启动 / PTY / 软件渲染 | ✅ | ✅ | 不适配 |
| Skia/EGL、全屏、`xdg_toplevel.resize` | ✅（llvmpipe 可验证协议；真实 GPU 需本机驱动） | ✅ | 不改渲染路径 |
| 4K / 分数缩放 | GPU-native 按窗口 scale_factor 用物理像素渲染（字号/cell/基线一起缩放） | ✅（scale=1 不变） | CPU/Skia 兜底仍按逻辑分辨率，见下 |
| IME（text-input-v3 + fcitx5） | ✅ 实测提交“你好”；组合期按键 sink、`Ime::Enabled` 后重发 area、Palette/获焦恢复焦点 | ✅ XIM 原路径 | 保留隐藏 TextInput；不在 enable 前清 dirty |
| 剪贴板 / PRIMARY（应用内 OSC52/复制） | ✅ 文本走 `wl_data_device`（1 MiB/500 ms 有界读、最近 serial）；PRIMARY 在合成器提供 `zwp_primary_selection_device_manager_v1` 时可用；失败回退 arboard/XWayland 并记录原因；图片仍仅 arboard/XWayland | ✅ X11/arboard + PRIMARY | 纯 Wayland headless e2e 12 PASS/0 FAIL（xtervo↔GTK Wayland、clear、PRIMARY）；set/clear 需要最近输入 serial |
| 文件拖放 | ✅ 仅接收 `text/uri-list` 本地 `file://`（64 KiB/256 项/4096 字节路径上限，拒绝 HTTP/远程/畸形/NUL/query/fragment）；窗口局部坐标 hover/路由到 `drop_files_into_pane`，只读 pane 忽略 | ✅ XDND 原路径 | 纯 Wayland headless e2e 10 PASS/0 FAIL；非法/非目标 MIME 销毁 offer 不触发 drop |
| Tab 跨窗口拖放 | ✅ 原生 `wl_data_device` source/destination（`third_party/winit` 最小补丁，未改 Slint；默认开）；`wayland_tab_drag_out` 控制拖出释放 tear-off | ✅ XDND 拖出 tear-off + 拖入已有窗口 | 证据/边界见 [`WAYLAND_DND_DECISION.md`](WAYLAND_DND_DECISION.md)；仅同进程，`xdg_toplevel_drag_v1` 跟手未接 |
| 全局热键 / Quake | ⚠️ 用 zbus 探测 `org.freedesktop.portal.GlobalShortcuts`（进程缓存、fail-closed）。GNOME 46 无接口 → 明确 `[quake] ... portal missing`、Quake disabled、不注册；portal 可用时 `CreateSession`/`BindShortcuts`/监听 `Activated`，但只有激活钩子（请求注意/前置），无定位/下拉显隐 | ✅ 被动 grab 原路径 | Wayland 不再用 XWayland grab 假阳性；设置里无 portal 时拒绝启用并 toast；portal 注册失败回滚并 log 原因；详见 §8 |
| 窗口图标 | ❌ 运行时 `_NET_WM_ICON` 无意义 | ✅ `_NET_WM_ICON` 64×64 | Wayland 跳过线程，改由 `.desktop` + app_id |
| app_id / WM_CLASS | ✅ `app_id=xtervo` | ✅ `WM_CLASS=("xtervo","xtervo")`（保持 winit 默认） | 仅 Wayland 在 show 前 `set_xdg_app_id("xtervo")`；X11 不设置，避免改 WM_CLASS |
| 窗口定位 / 激活 | ❌ `set_position`/`focus_window` 空实现 | ✅ | 不自称成功；Quake 不支持 |
| 最大化状态机 | ⚠️ 交给 winit/xdg_toplevel | ✅ `_NET_WM_STATE` 状态机 | Wayland 明确跳过，不再空转 2s |
| SHAPE 圆角 | ❌ 合成器绘制 | ✅ 原 worker | Wayland 不 spawn、不查询 |
| 拖边 resize 自绘回退 | ❌ 无 X11 全局指针 | ✅ 原逻辑 | Wayland 不建 xresize，只用 winit `drag_resize_window` |
| resize 收尾 | ⚠️ pointer-up 可能被合成器吃掉 | ✅ 真实指针查询 | 按方向把补发的 PointerReleased 落到原抓手；900ms idle watchdog 兜底；新建 Tab 前清理未结束状态 |
| Bell | ⚠️ stderr BEL 回退 | ✅ X11 Bell | Wayland 不连 XWayland 假成功 |
| 会话几何 | 只存尺寸，`position_known=false` | 存位置 | 避免 Wayland 的 `(0,0)` 污染下次 X11 恢复 |

---

## 4. 本轮实测（隔离 headless GNOME 46）

为了避免弹窗、抢焦点、覆盖真实剪贴板，全部交互测试在**独立 headless Mutter** 中完成：

- `gnome-shell --headless --wayland --virtual-monitor 1280x800`
- 私有 `HOME` / `XDG_RUNTIME_DIR` / `XDG_CONFIG_HOME` / `XDG_CACHE_HOME` / `XDG_DATA_HOME`
- 独立 `dbus-run-session`（私有 bus、私有 XWayland `:2/:3`）
- 输入用 `org.gnome.Mutter.RemoteDesktop` 注入（无需 root、不碰真实桌面）
- 截图用嵌套会话内的 `gnome-screenshot`（portal），输出 1280×800

证据目录：`.logs/wl/nested/`（本地，不提交）。

### 4.1 原生 Wayland

```text
[platform] xdg_app_id=xtervo
[platform] ... xwayland=false ui_backend=wayland (env hint)
[quake] GlobalShortcuts portal missing: org.freedesktop.portal.GlobalShortcuts not exposed by org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop (...); Wayland Quake disabled
[quake] 原生 Wayland 不支持全局热键 F12；Quake 仅能从命令面板/菜单触发...
READY TIMING ... cell=9x19
[platform] ui_backend=wayland (winit raw handle confirmed) ...
[maximize] 原生 Wayland：跳过 X11 最大化状态机，使用 winit
[ui] 原生 Wayland：跳过 X11 own_windows/遮挡检测（窗口由合成器管理）
[ui] 原生 Wayland 不设置 _NET_WM_ICON：图标由 .desktop + app_id=xtervo 决定
```

- `WAYLAND_DEBUG=1` 抓到 `xdg_toplevel.set_app_id("xtervo")`、`set_fullscreen(nil)`、
  `zwp_text_input_manager_v3` / `zwp_text_input_v3.enable/set_cursor_rectangle/commit`。
- IME：fcitx5 + pinyin，注入 `nihao Space` → `[ime] "你好"`、
  `[send] bytes=[228,189,160,229,165,189]`，截图
  `.logs/wl/nested/shots/06-nested-ime.png`。
- 合成器 tile（`Super+Left`）后窗口 640×800，内容重排，截图
  `.logs/wl/nested/shots/07-nested-tile.png`。
- 纯 Wayland 剪贴板历史失败路径（无输入 serial/无 `DISPLAY` 时仍会回退并打印可读原因）；
  2026-12-25 后纯 Wayland 文本设置/读取由原生 `wl_data_device` 处理，新增
  `scripts/e2e_wayland_native_clipboard.sh`（12 PASS/0 FAIL）与
  `scripts/e2e_wayland_native_file_drop.sh`（10 PASS/0 FAIL）验证；失败提示仍为
  一次可读 `[clipboard] 不可用：...`，进程不崩溃。

### 4.2 Wayland 窗口 + 私有 XWayland 剪贴板

xtervo 仍以原生 Wayland 窗口运行（`ui_backend=wayland`，`xwayland=true`），
arboard 回退到私有 `:3`：

```text
[clipboard] 复制 6 字节: "WLCLIP"
[clipboard] osc52 query ... reply bytes=6
[clipboard] PRIMARY 写入 5 字节
[clipboard] osc52 query ... reply bytes=5
```

在嵌套 `:3` 上 `xclip -selection clipboard -o` → `WLCLIP`，
`xclip -selection primary -o` → `WLPRI`。真实桌面剪贴板未被触碰。

### 4.3 X11 回归（隔离嵌套 `:3`）

```text
[platform] ... x11_display=:3 ui_backend=x11 (env hint)
[quake] 全局热键 F12 已注册
[platform] ui_backend=x11 (winit raw handle confirmed) ...
[maximize] runtime ready win=0x200003 ...
[icon] 写入窗口 0x200003，4098 个 CARDINAL
[ui] _NET_WM_ICON 已设置 (win=0x200003)
```

- `xwininfo`：`720x412+0+0`，`WM_CLASS ("xtervo", "xtervo")`（与适配前一致），`_NET_WM_ICON` 64×64；
- OSC52 CLIPBOARD/PRIMARY 在嵌套 `:3` 上写入/回读成功；
- 截图 `.logs/wl/nested/shots/05-x11-nested.png`。

> 嵌套 `:3` 没有 EWMH window manager（headless 会话未起 WM），因此
> `wmctrl`/最大化状态机/Quake 定位类行为只验证了“注册成功、日志正确、
> 图标/渲染正常”，完整 WM 行为仍由真实 X11 会话覆盖；本轮未改这些代码路径。

### 4.4 测试与内存

```text
cargo test --workspace --offline
→ 1069 passed, 0 failed, 0 ignored（含需要 /dev/ptmx 的终端测试）
```

2 分钟隔离 Wayland 采样（debug 二进制、单 pane、`/bin/cat`，期间做过 IME、
全屏/tile、截图和注入）：

```text
25 次采样（每 5s，t=0..120s）：
RSS     247756 KiB 恒定（+0 KiB）
threads 14 恒定
fds     27 恒定
进程无 panic/OOM；采样后仍存活
```

> 本机没有 Xvfb/openbox/`.perf`，`scripts/soak.sh` 的 X11 全量工作负载
> **ENV-SKIP**，不能伪 PASS；本轮改动只做启动期平台门控与诊断，不触及终端/
> 渲染循环，2m 采样作为内存门禁，15m/30m 留给发布候选。

---

## 5. 本轮明确不做

- 不升级 winit/Slint，不新增 `wayland-client`/`smithay` 直接依赖（Wayland DnD/剪贴板使用 vendored winit 的 raw wayland-client v3 bridge）；
- 原生 Wayland 剪贴板只支持文本；图片剪贴板仍走 arboard/XWayland；set/clear 需要最近输入 serial；PRIMARY 需要合成器提供 `zwp_primary_selection_device_manager_v1`；
- 外部文件拖放只接受 `text/uri-list` 本地 `file://`，远程/HTTP/其它 MIME fail-closed；Tab 跨窗口 DnD 通过 `third_party/winit` 补丁实现（见 `WAYLAND_DND_DECISION.md`）；
- 不实现完整 Wayland Quake 语义（顶部下拉定位、always-on-top、隐藏后
  unminimize/show）；`org.freedesktop.portal.GlobalShortcuts` 只做真实探测 +
  portal 可用时注册快捷键与激活钩子，GNOME 46 无该接口时明确 disabled；
- 不实现 layer-shell/绝对窗口定位：GNOME 不提供 `wlr-layer-shell`，xdg-shell
  也没有绝对坐标/置顶协议；
- 不修改 `third_party/winit`，不自行绑定/伪造 `xdg_toplevel_drag_v1`、
  `xdg_toplevel_icon_v1` 或 layer-shell（边界见 §8）；
- 不改 X11 的 EWMH/XDND/XIM/图标/圆角逻辑，只加门控。

## 6. 后续（Phase 2/3）

1. **原生剪贴板**：文本/PRIMARY 已实现（§3）；剩余为图片剪贴板原生 Wayland 路径
   （当前仍走 arboard/XWayland，需要图像 MIME + 编解码预算）与失焦/慢源边界打磨。
2. **DnD**：外部 `text/uri-list` 与同进程 Tab DnD 已实现；剩余为跨应用其它 MIME/
   目录递归语义与 `xdg_toplevel_drag_v1`（合成器协议支持边界）。
3. **Quake 全局热键**：GlobalShortcuts 探测/注册已实现（§8）；后续是在提供
   该 portal 的合成器（KDE Plasma 6 / 支持 portal 的 GNOME 版本）上做真实 e2e，
   并评估 portal v2 `activation_token` 与窗口显隐/定位的可行边界；GNOME 46
   继续明确禁用。
4. **app_id/打包**：验证安装后的 `xtervo.desktop`（`Icon=xtervo`、
   `StartupWMClass=xtervo`）在 GNOME/KDE Overview 中正确显示图标与分组。
5. **真机矩阵**：GNOME 46 / KDE Plasma 6 / 不同 GPU + fcitx5/ibus；30m soak。

## 7. 证据与复现

本地证据（不提交）：

```text
.logs/wl/nested/gnome-shell.log          # headless Mutter / XWayland :2,:3
.logs/wl/nested/app.log                  # 原生 Wayland 启动
.logs/wl/nested/app-ime.log              # fcitx5 提交“你好”
.logs/wl/nested/app-wlclip.log           # Wayland 窗口 + XWayland 剪贴板
.logs/wl/nested/app-x11.log              # X11 客户端路径
.logs/wl/nested/soak-2m.txt              # 2m RSS/线程/FD
.logs/wl/nested/shots/                   # 嵌套截图
```

复现脚本：`scripts/e2e_wayland_phase1.sh`（headless Mutter 隔离，不弹宿主窗口）。
手工最小命令见脚本头部注释；核心环境：

```bash
export HOME=$PWD/.logs/wl/nested/home
export XDG_RUNTIME_DIR=$PWD/.logs/wl/nested/rt
export XDG_CONFIG_HOME=$PWD/.logs/wl/nested/config
export XDG_CACHE_HOME=$PWD/.logs/wl/nested/cache
gnome-shell --headless --wayland --virtual-monitor 1280x800
# 另一个 shell（同一 XDG_RUNTIME_DIR）
env -u DISPLAY WAYLAND_DISPLAY=wayland-0 target/debug/xtervo --diagnose
```

注意：`WAYLAND_DISPLAY`/`DISPLAY` 必须显式设置；headless 会话的 XWayland
`:2` 可能因 systemd X11 services 失败而不可用，测试脚本优先使用 `:3`
（Mutter 的 managed services display）。


---

## 8. Wayland 平台边界与 GlobalShortcuts portal（2026-12-25）

> 代码：`crates/app/src/portal_shortcuts.rs`、`crates/app/src/quake.rs`、
> `crates/app/src/main.rs`；未修改 `third_party/winit`。

### 8.1 GlobalShortcuts portal 探测与 Quake 生命周期

**探测（每进程一次，fail-closed）**

- 进程内 zbus（不依赖外部 `gdbus`/`busctl`；无 session bus 地址、连接失败、
  服务不存在、超时、Introspect 非 XML/不可识别、解析失败都返回 unavailable）。
- `org.freedesktop.DBus.Introspectable.Introspect` 读取
  `org.freedesktop.portal.Desktop` `/org/freedesktop/portal/desktop` 的 XML，
  纯解析器检查 `org.freedesktop.portal.GlobalShortcuts`；存在时再通过
  `org.freedesktop.DBus.Properties.Get(... "version")` 读取版本（失败不冒充版本）。
- 缓存 `OnceLock`；启动期输出明确日志：
  - 缺失/不可用：`[quake] GlobalShortcuts portal missing: ...` /
    `[quake] GlobalShortcuts portal missing (probe unavailable: ...); Wayland Quake disabled`
  - 可用：`[quake] GlobalShortcuts portal available (... version=N)`
- 探测在带 2s 总超时的工作线程中执行，不阻塞启动/UI 线程。

**GNOME 46（本机实测）**

- 本机 xdg-desktop-portal 1.18.4 的 `/org/freedesktop/portal/desktop` 无
  `org.freedesktop.portal.GlobalShortcuts`（`gdbus introspect` 已验证）。
- 行为：启动日志先输出 `[quake] GlobalShortcuts portal missing: ...`，再输出
  既有契约 `[quake] 原生 Wayland 不支持全局热键 <hotkey>；Quake 仅能从命令面板/菜单触发
  （合成器未提供 GlobalShortcuts portal）`；即使配置 `quake_enabled=true` 也
  不创建 session、不注册 XWayland grab、不出现 `已注册` / `GlobalShortcuts
  shortcut registered` 日志；设置开关拒绝启用并 toast；菜单/命令明确降级。

**portal 可用时的注册与清理（best effort）**

- 仅后端确认为 Wayland 且探测 `Available` 时才尝试；后台线程执行：
  1. `CreateSession(options{handle_token,session_handle_token})`；
  2. 等待 `org.freedesktop.portal.Request.Response`（订阅先于方法调用，按
     request path 匹配；3s 超时；0 成功 / 1 用户取消 / 2 其它错误都处理）；
  3. `BindShortcuts(session_handle, [(id="xtervo-quake", description,
     preferred_trigger)], parent_window="", options{handle_token})`；
     等待 Response（15s 超时），要求结果 `shortcuts` 含 `xtervo-quake`；
  4. 监听 `GlobalShortcuts.Activated/Deactivated`，只接受当前 session +
     `xtervo-quake` 的激活；
  5. 禁用/换键/退出（`quake::shutdown`）时向
     `org.freedesktop.portal.Session.Close` 发送 Close 并关闭连接；pending
     request 超时/取消时同时 `Request.Close`（失败也由连接消失兜底清理）。
- 快捷键转换（纯函数，XDG shortcuts 规范）：`super+t` → `LOGO+t`、
  `Super+T` → `LOGO+t`、`Ctrl+Shift+F12` → `CTRL+SHIFT+F12`、`F12` → `F12`；
  非法修饰键/键名同步返回错误，不创建 session。
- 失败路径：任何 D-Bus error / 超时 / 取消 / 缺字段/缺 shortcut id 都输出
  `[quake] GlobalShortcuts registration failed: <reason>; Quake remains disabled`，
  回滚 `quake_enabled=false` 与 UI 开关、保存配置并 toast；不会打印注册成功日志。

**Wayland 激活钩子的确切范围（不声称完整 Quake）**

- 当前 Wayland 仍不支持：绝对定位/顶部下拉几何（xdg-shell 无绝对坐标）、
  always-on-top/sticky、隐藏后 unminimize/show（winit 0.30 Wayland 的
  `set_position`/`focus_window`/`set_window_level`/`set_visible` 为空实现，
  `set_minimized(false)` 被忽略）。GNOME 46 也没有 `wlr-layer-shell`。
- 因此 portal 可用时只注册全局快捷键并声明**激活钩子**：收到 `Activated`
  后向窗口发出注意/激活请求（winit 在 Wayland 走 `xdg_activation` + 窗口
  `request_user_attention`），日志明确写“Wayland 激活钩子…无绝对定位/下拉显隐”；
  不打印 `[quake] show w×h at x,y`、不假装 hide/show 或完整 Quake 对等。
- 命令 `view.toggle-quake` 在 portal 可用时执行同一激活钩子；无 portal 时保持
  原降级日志/toast。portal v2 的 `activation_token`/窗口隐藏恢复留作后续评估。

**测试与证据**

- 纯函数/状态机单测 + 私有 `dbus-daemon` mock portal：
  `cargo test -p xtervo-app --bin xtervo --release --offline --locked portal_shortcuts`
  覆盖 introspection XML/gdbus 文本解析、缺失/损坏 fail-closed、超时 helper、
  hotkey→trigger 转换、Request.Response 0/1/2 解析、状态机（错误 path、stale
  事件、失败/禁用返回 Close handle）、无 portal 服务（unavailable）、仅
  Settings 接口（missing）、完整 CreateSession/BindShortcuts/Activated/Close
  session、Bind 取消、Bind/Create 超时清理。
- 隔离启动（私有 HOME/XDG/instance 目录、非用户 `xtervo`、超时退出）在
  GNOME 46 Wayland 上验证明确 `portal missing` 日志、无假注册、无 `[quake] show`；
  真实带 GlobalShortcuts portal 的合成器（KDE/支持 portal 的 GNOME）e2e 仍待
  具备协议环境后补测。

### 8.2 `xdg_toplevel_drag_v1`

- **协议现状**：`xdg_toplevel_drag_v1` 属于 wayland-protocols staging；
  当前依赖 `wayland-protocols 0.32.13` 通过 `staging` feature 已生成
  `xdg::toplevel_drag::v1` 绑定，但这是协议 crate 的生成代码，不等于 winit
  使用。它要求客户端在 `wl_data_device.start_drag` 前为 `wl_data_source`
  创建 `xdg_toplevel_drag_v1`，并在新 `xdg_toplevel` map 前 `attach` 才能让
  tear-off 窗口跟手。
- **winit 现状**：`third_party/winit`（0.30.13 最小补丁）只为 `wl_data_device`
  source/destination 新增 `dnd.rs`；没有绑定
  `xdg_toplevel_drag_manager_v1`，也没有暴露 attach-before-map 的窗口创建钩子、
  raw wayland 连接/serial/data_source。应用侧只能拿到 `wl_surface`，无法在
  winit 之外安全创建 `xdg_toplevel`/复用其 seat+serial，因此不做应用侧伪实现。
- **合成器边界**：GNOME 42/46（本机 Mutter 46.2）不提供该协议；
  KWin 6+/sway 1.11+/GNOME 48+ 在文档/协议层可用，但尚未做跟手 e2e。
- **决定**：保持当前 tear-off 位置由合成器决定、不声明跟手；不做假运行时
  能力探测/假成功日志；未来可选增强需要给 `third_party/winit` 打绑定
  `xdg_toplevel_drag_manager_v1` + 在 map 前 attach 的最小补丁，并在支持的
  合成器上补 e2e；不阻塞现有同进程跨窗口 Tab DnD（见
  `WAYLAND_DND_DECISION.md` §7）。

### 8.3 layer-shell / 绝对窗口定位 / 窗口图标

- **layer-shell**：GNOME/Mutter 不导出 `zwlr_layer_shell_v1`，winit 0.30 也不
  绑定；无法用 layer-shell 实现顶部下拉、独占区（exclusive zone）或置顶。
- **绝对定位 / 置顶**：xdg-shell 不提供客户端绝对坐标；winit Wayland
  `set_position`/`set_window_level`/`focus_window` 为空操作。Quake 的
  `x,y` 停靠/恢复仍只在 X11 可用；Wayland 不写假位置日志。
- **窗口图标**：Wayland 使用 app_id + `.desktop`（`Icon=xtervo`）；
  `_NET_WM_ICON` 对原生 Wayland 窗口无效。`xdg_toplevel_icon_v1` 仍是 staging，
  winit 0.30.13 未绑定且 GNOME 46 不支持，因此运行时图标继续明确跳过。
