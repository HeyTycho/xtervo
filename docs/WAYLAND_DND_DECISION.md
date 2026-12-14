# Wayland 跨窗口 Tab 拖放：取证、决策与近似实现

> 分支：`agent/wayland-dnd`。本文回答“原生 Wayland 下能否把 Tab 拖出窗口 /
> 拖进另一个 xtervo 窗口”，并记录当前锁定依赖下的可验证结论。
>
> **一句话结论：原生路径在当前锁定版本不可行，阻塞在上游（winit 0.30.13 +
> Slint 1.18.1 的 winit 后端），不是 xtervo 自己少写一个回调；协议本身存在，
> 新合成器也已支持。作为不伪装成原生 DnD 的降级，仓库新增了一个默认关闭的
> 单窗口“拖出即新建”近似，并带真实 headless Wayland e2e。**

---

## 1. 结论（TL;DR）

1. **原生跨窗口 Tab DnD：当前不可行。**
   - winit 0.30.13 的 Wayland 后端**完全没有** `wl_data_device` /
     `wl_data_source` / 拖放事件；只有 X11 的 XDND 接收端实现。
   - Slint 1.18.1 有 `DragArea`/`DropArea`，但“跨窗口/跨应用原生 DnD”的 winit
     后端没有实现 `WindowAdapter::start_drag`（默认返回 `false`，落到窗口内
     fallback）。1.18.0 changelog 明确写的是 **Qt** 后端支持原生 DnD，
     不是 winit。
   - Slint master 已实现跨窗口 DnD，但依赖 **winit 0.31** 的新 DataTransfer
     API；winit 0.31 目前仍是 beta。xtervo 不能只改业务代码拿到。
2. **协议/合成器不是第一阻塞点。**
   - `wl_data_device` 是 Wayland core，GNOME/KDE/sway 都支持；但 winit 不暴露
     seat/serial/data source，业务层无法绕过。
   - `xdg_toplevel_drag_v1` 在 wayland-protocols staging，`wayland-protocols
     0.32.13` 离线依赖里已有；但 **GNOME 46 / Mutter 46 不支持**，Mutter 48+
     才支持；KWin 6.0+、Sway 1.11+、Mir 2.26 支持。它只影响“窗口跟着指针
     移动/重新吸附”，不是普通数据 DnD 的前提。
3. **已实现的是近似，不是原生 DnD。**
   - 新配置 `wayland_tab_drag_out = "off"（默认）| "single" | "always"`。
   - `single`：Wayland 下且当前只有**一个** xtervo 窗口时，把有 ≥2 个 Tab 的
     源窗口里的 Tab 拖出窗口外释放 → 复用既有 Move Tab 事务新建窗口；PTY/
     `PaneId` 不重启。
   - 多窗口时 `single` 不动作（无法知道释放点下是否有另一个 xtervo 窗口，
     不能诚实地“拖入已有窗口”）；`always` 是实验项，会总是新建窗口，可能
     在用户想拖入已有窗口时多出一个窗口。
   - **默认 `off` 完全不改变旧行为**；窗口外释放只打印一行提示，让用户走
     `Move Tab to New Window`（命令面板/右键/`Ctrl+Alt+Shift+N`）。
4. **X11 行为不变**：X11 的“指针下窗口 → 拖入已有窗口；窗口外 → tear-off”
   路径原样保留，回归 e2e 通过。

---

## 2. 版本与测试环境

### 2.1 锁定版本（本仓库）

| 组件 | 版本 | 证据 |
|---|---|---|
| xtervo | 0.6.1 | `Cargo.toml` workspace |
| Slint | **1.18.1**（`=1.18.1`） | `Cargo.toml`、`Cargo.lock:5972` |
| winit | **0.30.13** | `Cargo.lock:7815`；Slint winit 后端声明 `winit = "0.30.2"`，lock 解析到 0.30.13 |
| wayland-protocols | **0.32.13** | `Cargo.lock:7296`（winit 的传递依赖） |
| smithay-client-toolkit | 0.19.2 | 离线 registry；含 `DataSource::start_drag` 参考实现 |
| Rust | 1.99.0 | 本机 `rustc --version` |

### 2.2 实测环境（诚实边界）

- 宿主：Ubuntu 22.04 / kernel 6.8 / X11 会话（`XDG_SESSION_TYPE=x11`）。
- Wayland 实测：`gnome-shell --headless --wayland --no-x11 --virtual-monitor
  1280x800`，**GNOME Shell 42.9 / Mutter 42.9**，私有 `HOME`/`XDG_RUNTIME_DIR`/
  `dbus-run-session`，指针用 `org.gnome.Mutter.RemoteDesktop` 注入。
- **没有**在本机实测 GNOME 46 / KDE Plasma / sway 真机会话；它们的
  `xdg_toplevel_drag_v1` 支持情况来自上游发布说明/协议支持表（见 §3.4）。
  本实现只用 Wayland core 的指针隐式 grab 语义，不依赖
  `xdg_toplevel_drag_v1`，所以跨合成器的风险主要在“窗口外指针事件是否送达”，
  已在 Mutter 42 上实测；其他合成器仍应补一次真机矩阵。

---

## 3. 证据链：为什么原生路径现在不可行

### 3.1 Slint 1.18.1：DnD 元素有了，winit 后端的原生 DnD 没有

- Slint 1.17/1.18 的 `DragArea`/`DropArea`/`data-transfer` 首先服务**窗口内**
  DnD（`i-slint-core-1.18.1/items/drag_n_drop.rs`）。
- `WindowAdapter::start_drag` 的默认实现返回 `false`：
  `i-slint-core-1.18.1/window.rs`（"Re-implement this to support ... native
  drag"；默认 fallback 到窗口内拖拽）。
- `i-slint-backend-winit-1.18.1/winitwindowadapter.rs` **没有** `start_drag`
  实现，也没有 `DataTransferReceived` / `wl_data_device` 相关代码；grep
  `start_drag` 只命中 core 和 testing backend。
- Slint 1.18.0 changelog（2026-09-16）写得很清楚：
  > "Qt: Added native drag-and-drop: data from a `DragArea` can be dropped onto
  > other applications."
  这是 **Qt 后端**，不是 winit。
- 本机离线 registry 的 `slint-1.18.1/tests/native_drag.rs` 用 testing backend
  模拟 native drag；它证明的是 core 管线，不是 winit 真机能力。
- 2026-12-14 额外核对 crates.io 上**最新稳定**的 `i-slint-backend-winit 1.19.1`：
  仍依赖 `winit = "0.30.2"`，`winitwindowadapter.rs` 仍无 `start_drag` /
  `DataTransferReceived`；跨窗口 winit DnD 只在 Slint master。

因此 xtervo 现在即使把 Tab 改成 `DragArea`，在 winit/Wayland 上也仍然只会
走窗口内 fallback，不会出现原生 data offer。

### 3.2 winit 0.30.13：Wayland 没有任何 DnD 代码

在 `winit-0.30.13/src` 内：

- `grep -rn 'wl_data_device\|DataDevice\|data_offer'` → 0 命中（Wayland 后端）。
- 唯一的 DnD 实现是 **X11 接收端**：
  `src/platform_impl/linux/x11/dnd.rs`，处理 `XdndEnter/Position/Drop`，
  对应 `WindowEvent::HoveredFile/DroppedFile`。
- 没有拖放 **source**（发起端）API，也没有 Wayland 的 destination（接收端）。
- 公开 API 里 `Window::drag_window` / `drag_resize_window` 是“移动/缩放窗口”，
  不是 DnD；winit 不暴露 `wl_seat`、pointer button serial、`wl_data_source`。
- 上游 issue 长期跟踪：<https://github.com/rust-windowing/winit/issues/1881>
  （"Support drag and drop on wayland"）、
  <https://github.com/rust-windowing/winit/issues/4773>。
- 新的 DnD API 在 **PR #4571**（merged 2026-07-16，master）：
  <https://github.com/rust-windowing/winit/pull/4571>。0.30.13 发布于
  2026-03-02，早于该 PR，且 0.30.x 没有回移；winit 0.31 仍是 beta
  （2026-12-08 的 `v0.31.0-beta.5`）。

### 3.3 Slint master 的跨窗口 DnD 依赖 winit 0.31

Slint issue #1967 在 2026-07-19 关闭时维护者写明：

> "1.17 has drag&drop support, and ... cross window d&d is implemented in
> master (although it does need winit 0.31 to be released for
> rust-windowing/winit#4571)"

即：Slint 业务层 API 已有，但 xtervo 锁定的 Slint 1.18.1 的 winit 后端还没接；
Slint master 的实现又要求 winit 0.31。升级是“Slint + winit + 后端行为”的
组合升级，不是本 spike 能安全完成的事。

### 3.4 协议本身：存在，但“协议存在 ≠ winit/Slint 暴露”

`wayland-protocols 0.32.13` 离线源里已经有 staging 的
`xdg-toplevel-drag-v1`：

- 代码模块：`wayland-protocols-0.32.13/src/xdg.rs` 的
  `#[cfg(feature = "staging")] pub mod toplevel_drag`
- XML：`protocols/staging/xdg-toplevel-drag/xdg-toplevel-drag-v1.xml`
- 协议语义：应用创建 `wl_data_source`，用
  `wl_data_device.start_drag(serial, ...)` 开始拖拽；再把
  `xdg_toplevel_drag_v1.attach(toplevel)`，让窗口在拖拽中跟随指针。

合成器支持（`xdg_toplevel_drag_v1`）：

| 合成器 | 支持 | 证据 |
|---|---|---|
| GNOME 46 / Mutter 46 | **否** | Mutter 48 才支持；GNOME 48 发布说明（2025-03）：<https://thisweek.gnome.org/posts/2025/03/twig-192/> |
| GNOME 48+ / Mutter 48+ | 是 | 同上；wayland.app 当前表 Mutter 51 勾选 |
| KDE / KWin | **6.0+ 是** | 实现 commit 2023-09-13，tag 命中 `v6.0.0`：<https://invent.kde.org/plasma/kwin/-/commit/b336691b3ef8e53a3845154c219ea968a9687a7a> |
| sway | **1.11+ 是** | wayland.app 当前表 Sway 1.11 勾选；Sway 1.11 基于 wlroots 0.19 |
| Mir | 2.26+ 是 | wayland.app |
| 其他（Weston/Wayfire/niri 等当前版本） | 表中未勾选 | <https://wayland.app/protocols/xdg-toplevel-drag-v1> |

注意：`xdg_toplevel_drag_v1` **不是**普通跨窗口数据 DnD 的前提；`wl_data_device`
是 core 协议，GNOME 46/KDE/sway 都有。GNOME 46 缺的是“拖拽时让 toplevel 跟着
指针移动/重新吸附”的增强，数据 drop 本身仍可走 `wl_data_device`。所以即使
将来 winit 0.31+ 接入，GNOME 46 上的 tear-off 也只能是“新建窗口由合成器放置”，
不能要求窗口跟手；drop 进已有窗口则可以工作（前提是接收窗口实现 data_device）。

### 3.5 为什么不能“绕过 winit 直接写 wayland-client”

理论上可从 raw window handle 拿到 `wl_display`/`wl_surface` 指针，但：

1. 发起 DnD 需要**触发按键事件的 serial**（`wl_data_device.start_drag` 的
   `serial` 参数）；winit 0.30.13 不暴露 pointer/keyboard serial。
2. `wl_data_device`/`wl_data_source`/`wl_seat` 对象属于 winit 自己的
   `wl_display` 连接；新开一个 `wayland-client` 连接拿不到 winit 的 seat 对象，
   也不能把另一个连接的 `wl_surface` 当 origin。用 `wl_display` 指针强行共享
   连接会和 winit 的事件队列/对象生命周期冲突，不是 bounded fix。
3. `xdg_toplevel_drag_v1` 也需要同一个 `wl_data_source` + serial；不能绕开。
4. `WAYLAND_DEBUG`/日志里没有可安全解析的 serial；伪造 serial 会被
   Mutter/KWin 拒绝，属于“假实现”。

结论：在 winit 0.30.13 上，业务层没有可安全实现的 Wayland DnD source。
`smithay-client-toolkit 0.19.2` 的 `DataSource::start_drag` 是现成参考，但它
需要 sctk 自己的 `Connection`/`Seat`/`Serial`，同样接不进 winit。

### 3.6 Portal 路径：没有“开始拖拽”的 portal

`xdg-desktop-portal` 提供文件选择、打开 URI、截图、录屏、远程桌面输入注入、
全局快捷键等；**没有**让应用发起 DnD 的 portal。`RemoteDesktop` 能把指针
事件注入到会话，但不能把“拖拽中的 Tab 数据”交给另一个应用窗口，也不能让
源窗口进入原生 DnD 状态。用 portal 拼一个“假 DnD”既不可移植，也会变成命令式
UX，不应声称原生。参考：<https://flatpak.github.io/xdg-desktop-portal/docs/>

---

## 4. 方案比较

| 方案 | 可行性 | 代价/风险 | 结论 |
|---|---|---|---|
| A. 等/升级 winit 0.31 + Slint 后端，实现原生 `wl_data_device` source/destination | 上游已有 API，但 winit 0.31 仍 beta；Slint 锁定 winit 0.30 | 升级 Slint/winit、后端事件、输入 serial、DropArea 接收、跨合成器矩阵 | **正确方向，但不在本 spike 范围** |
| B. fork winit/Slint，补 `start_drag` + `wl_data_device` | 技术可行 | 维护 fork；winit 0.30 API 缺 serial/seat，需要改后端；GNOME 46 仍无 toplevel drag | 不做；成本/风险超过收益 |
| C. 强制 XWayland（取消 `WAYLAND_DISPLAY`）走现有 X11 DnD | 能工作 | 变成 XWayland 窗口：分数缩放/IME/焦点/性能回退；不是原生 Wayland | 仅可作为用户手动 escape hatch，不默认、不宣传 |
| D. 内部近似：拖出窗口释放 → 复用 Move Tab 事务新建窗口 | **已实现**（`single`/`always`，默认 off） | 只能 tear-off，不能拖入已有窗口；新窗口位置由合成器决定 | **本分支采用，明确标注非原生** |
| E. 只保留命令/右键 Move Tab | 现状 | 无 DnD 手势 | 默认行为；作为 `off` 的回退 |

---

## 5. 已实现：Wayland 拖出近似（默认关闭）

### 5.1 配置

`~/.config/xtervo/config.toml`（或 `XTERVO_CONFIG` 指向的文件）。启用单窗口近似：

```toml
# off（默认）| single | always
wayland_tab_drag_out = "single"
```

- `off`：保持旧行为；窗口外释放只重排（或忽略），日志提示使用
  `Move Tab to New Window`。未知值也按 `off`。
- `single`：仅当当前只有**一个** xtervo 窗口、且源窗口 Tab 数 ≥ 2 时，
  Wayland 窗口外释放 → 新建窗口并迁移该 Tab；多窗口不动作。
- `always`：不检查窗口数，总是新建；多窗口时无法区分“拖到已有窗口”，
  可能产生第三个窗口。实验项。

### 5.2 精确的用户可见行为

| 场景 | 默认 `off` | `single` | `always` |
|---|---|---|---|
| Wayland 单窗口，≥2 Tab，拖出窗口外释放 | 不变（重排/忽略）+ 提示 | **新建窗口并迁移 Tab** | 新建窗口并迁移 Tab |
| Wayland 多窗口，拖出源窗口释放 | 不变 + 提示 | 不变 + 提示（无法判断目标窗口） | 新建窗口（可能不是用户想拖入的那个） |
| Wayland 任意窗口内释放 | 重排 | 重排 | 重排 |
| Wayland 最后一个 Tab 拖出 | 不迁移 | 不迁移 | 不迁移 |
| X11 窗口外释放 | tear-off（原逻辑） | 同左 | 同左 |
| X11 拖到另一个 xtervo 窗口 | 拖入已有窗口（原逻辑） | 同左 | 同左 |
| 新窗口位置 | — | 合成器决定，不保证在指针下 | 同左 |
| PTY/进程 | — | 复用 Move Tab 事务，不重启 | 同左 |

明确不成立的能力：

- 没有 data offer/MIME、没有跨进程拖放；
- 不能把 Tab 拖进**已有** xtervo 窗口；
- 不能保证新窗口出现在指针位置；
- 不是 `xdg_toplevel_drag_v1`，窗口不会跟手。

### 5.3 实现点

- `crates/app/src/config.rs`：新增
  `WaylandTabDragOut { Off, Single, Always }`、配置字段与解析/单测；
  默认 `off`。
- `crates/app/src/main.rs`：`wayland_tab_drop_route(mode, released_outside,
  tabs, windows)` 纯函数 + 单测；`on_tab_reorder` 增加第 4 个参数
  `released_outside`，Wayland 分支只做“新建窗口 → 复用既有迁移事务”。
  X11 分支不动。
- `crates/app/ui/main.slint`：`tab-reorder` 回调增加 `bool`；在 `up` 事件里用
  窗口坐标判断释放点是否在窗口外（`up-win-x/y`）。
- `scripts/e2e_wayland_tab_drag_out.sh`：headless Mutter 真机 e2e，覆盖
  `single` 与默认 `off`。

### 5.4 为什么用“释放点在窗口外”而不是全局指针

Wayland 客户端没有 `XQueryPointer`/窗口 Z 序查询；窗口位置也不对客户端公开。
但 Wayland 有**指针隐式 grab**：按下后，合成器继续把 move/up 事件发给按下
时的 surface，即使指针移到窗口外。winit/Slint 会把这些事件的 surface-local
坐标送进 Slint（可为负）。本实现只用这个坐标判断“窗口外”，不猜全局位置。
实测日志见 §6。

---

## 6. 实测证据

### 6.1 原生 Wayland（headless Mutter 42.9）

用本分支构建：

```bash
CARGO_TARGET_DIR=.target-wayland-dnd cargo build -p xtervo-app --bin xtervo --offline
XTERVO_BIN=$PWD/.target-wayland-dnd/debug/xtervo \
  ./scripts/e2e_wayland_tab_drag_out.sh
```

结果：

```text
== case single (wayland_tab_drag_out=single) ==
PASS: single: 记录 wayland drag-out
PASS: single: Tab 已迁移到新窗口
== case default (wayland_tab_drag_out=default) ==
PASS: default: 默认 off 明确不 tear-off
PASS: default: 未创建第二个窗口

结果：PASS=4 FAIL=0 SKIP=0
证据：.logs/e2e-wayland-tab-drag-out（gnome-shell.log / *.log）
```

`single` 的关键日志：

```text
[ui] wayland tab drag-out from=0 windows=1 mode=single x=-372.0
[ui] moved tab into window=window-2 panes=1 tabs=[("Terminal 1", 1)]
```

- `x=-372.0` 是窗口内坐标；负值证明 winit/Slint 在 Wayland 隐式 grab 下确实
  收到了窗口外指针事件（不是 X11 查询）。
- `moved tab into window=window-2` 证明复用的是既有迁移事务。

默认 `off` 的关键日志：

```text
[ui] wayland tab drop outside: no tear-off (mode=off windows=1); use Move Tab to New Window
```

同一场景下没有 `moved tab into window=window-2`，窗口数保持 1。

### 6.2 单测

```bash
CARGO_TARGET_DIR=.target-wayland-dnd \
  cargo test -p xtervo-app --bin xtervo --offline wayland_tab_drag_out
```

覆盖：默认 `off`；`off/single/always` 解析；未知值回退 `off`；
窗口内释放永不 tear-off；单 Tab 永不迁移；`single` 多窗口拒绝；
`always` 多窗口新建（实验）；配置写回再读。

### 6.3 X11 回归（本分支二进制）

```bash
E2E_OUT=.tmp/x11-tearoff E2E_DISPLAY=:290 ./scripts/e2e_tab_tearoff.sh
# PASS: Tab tear-off（窗口数=2，shell PID 未重启，源内容保留）

E2E_OUT=.tmp/x11-drop E2E_DISPLAY=:288 ./scripts/e2e_tab_drop_window.sh
# PASS: Tab 拖入已有窗口（2 窗口、目标原 Tab 保留、shell PID 未重启、源内容保留）
```

说明：这两个脚本需要 Xvfb/openbox/xwin/xclick；本次在 worktree 里临时只读
引用主 checkout 的 `.perf`（未提交）并独立构建运行。结论是 X11 分支的行为/
迁移事务没有被 Wayland 分支改坏。

---

## 7. 复现与验证清单

```bash
# 1) 构建（不污染其它 worktree）
CARGO_TARGET_DIR=.target-wayland-dnd cargo build -p xtervo-app --bin xtervo --offline

# 2) 单测
CARGO_TARGET_DIR=.target-wayland-dnd \
  cargo test -p xtervo-app --bin xtervo --offline wayland_tab_drag_out

# 3) 原生 Wayland e2e（默认 off + single）
XTERVO_BIN=$PWD/.target-wayland-dnd/debug/xtervo \
  ./scripts/e2e_wayland_tab_drag_out.sh

# 4) X11 回归
E2E_DISPLAY=:290 ./scripts/e2e_tab_tearoff.sh
E2E_DISPLAY=:288 ./scripts/e2e_tab_drop_window.sh
```

手动体验（真实 Wayland 会话）：

1. 在配置中设 `wayland_tab_drag_out = "single"`；
2. 只开一个 xtervo 窗口，至少两个 Tab；
3. 把其中一个 Tab 拖出窗口并松开；
4. 应新建窗口，原 Tab/分屏/PTY 迁移过去，源窗口其余 Tab 保留；
5. 再开第二个 xtervo 窗口，重复拖出：`single` 不应新建第三个窗口，
   而是提示用 `Move Tab to New Window`。

---

## 8. 剩余 blocker 与 revisit 条件

### 8.1 当前 blocker（按优先级）

1. **winit 0.30.13 没有 Wayland DnD API/实现**（source 和 destination 都没有）。
2. **Slint 1.18.1 的 winit 后端没有接 `WindowAdapter::start_drag`**；1.18 的
   原生 DnD 只在 Qt 后端。
3. Slint master 的跨窗口 DnD **需要 winit 0.31**；截至 2026-12-14，winit 0.31
   仍是 beta（`v0.31.0-beta.5`）；最新稳定 Slint 1.19.1 的后端仍锁
   `winit 0.30.2` 且无 `start_drag`，所以升级到 1.19.1 也不够。
4. 合成器层面：`xdg_toplevel_drag_v1` 在 **GNOME 46 不支持**（Mutter 48+ 才
   支持）；GNOME 46 上即使升级 winit/Slint，也只能做“数据 drop + 合成器放置
   新窗口”，不能窗口跟手。KWin 6.0+、Sway 1.11+、Mir 2.26+ 已支持。

### 8.2 何时可以重开

同时满足：

- winit 发布 **0.31 stable**（含 PR #4571 的 DataTransfer source/destination）；
- Slint 发布一个 **winit 后端实现 `start_drag` + `DataTransferReceived`** 的
  稳定版本（或 xtervo 愿意跟 Slint master/自维护 patch）；
- xtervo 完成 Slint/winit 升级，且不破坏 IME/剪贴板/分数缩放/多窗口所有权；
- 在 GNOME 48+、KDE Plasma 6、sway 1.11+ 真机各跑一次矩阵。

### 8.3 重开后的实现草案

1. 源窗口在 Tab pointer-down 时准备 `DataTransfer`，携带一个私有 MIME
   （如 `application/x-xtervo-tab`，值为进程内 `tab_key` + 源窗口 id）；
2. 达到拖拽阈值后调用 winit/Slint 的 native drag（winit 0.31 的
   `start_drag`）；若合成器支持 `xdg_toplevel_drag_v1`，创建/attach 一个
   代表新窗口的 `xdg_toplevel`，让窗口跟手；
3. 每个 xtervo 窗口用 `DropArea`/data_device 接收端接收；只接受本进程的
   私有 MIME，拒绝外部文本/文件；
4. drop 在已有窗口 → 复用现有迁移事务（目标窗口校验/`PaneId` 全局 id 不变）；
   drop 在桌面/窗口外 → 新建窗口（已有 Move Tab 事务）；
5. 能力探测：合成器没有 `xdg_toplevel_drag_v1` 时仍可做数据 DnD，但新窗口
   位置交给合成器；GNOME 46 明确提示“不支持窗口跟手”。

### 8.4 不要做什么

- 不要把“拖出后调用 Move Tab to New Window”包装成原生 DnD；
- 不要用 `WAYLAND_DEBUG`/日志猜 serial 或伪造 serial；
- 不要用 XWayland 的 `xconn` 查询 Wayland 窗口（会得到假阳性/假阴性）；
- 不要默认强制 XWayland 来“修复”DnD（丢失原生缩放/IME/焦点语义）；
- 不要在 Wayland 多窗口下默认 `always`（会制造不可控的第三窗口）。

---

## 9. 参考

- Slint 1.18.1 changelog（Qt native DnD）：
  <https://github.com/slint-ui/slint/blob/v1.18.1/CHANGELOG.md>
- Slint issue #1967（跨窗口 DnD 需要 winit 0.31）：
  <https://github.com/slint-ui/slint/issues/1967>
- Slint DragArea/DropArea 文档：
  <https://docs.slint.dev/latest/docs/slint/guide/development/drag-and-drop.md>
- winit 0.30.13 release（2026-03-02）：
  <https://github.com/rust-windowing/winit/releases/tag/v0.30.13>
- winit issue #1881：
  <https://github.com/rust-windowing/winit/issues/1881>
- winit PR #4571（新 DnD API，master 2026-07-16）：
  <https://github.com/rust-windowing/winit/pull/4571>
- winit 0.31 beta.5（2026-12-08）：
  <https://github.com/rust-windowing/winit/releases/tag/v0.31.0-beta.5>
- 最新稳定 Slint 后端仍锁 winit 0.30.2（2026-12-14 核对）：
  <https://crates.io/crates/i-slint-backend-winit/1.19.1>
- wayland-protocols `xdg-toplevel-drag-v1` XML：
  <https://gitlab.freedesktop.org/wayland/wayland-protocols/-/blob/main/staging/xdg-toplevel-drag/xdg-toplevel-drag-v1.xml>
- Wayland Explorer 合成器支持表：
  <https://wayland.app/protocols/xdg-toplevel-drag-v1>
- Mutter 48 支持 xdg-toplevel-drag（GNOME 48，2025-03）：
  <https://thisweek.gnome.org/posts/2025/03/twig-192/>
- KWin 实现 commit（tag 命中 v6.0.0）：
  <https://invent.kde.org/plasma/kwin/-/commit/b336691b3ef8e53a3845154c219ea968a9687a7a>
- xdg-desktop-portal 文档（无 DnD source portal）：
  <https://flatpak.github.io/xdg-desktop-portal/docs/>
