# IME 验证矩阵（2026-12-14，KVM guest）

本文记录 xtervo 在真实 KVM guest 上的 IME 逐行验证结果。**每一行必须独立成立**：
Wayland fcitx5、Wayland ibus、X11 XIM 是三条不同的输入链路，不能用一个 PASS
代替另一个；headless 环境拿不到的证据一律记 SKIP，不写 PASS。

- 验证分支：`agent/ime-matrix`（文档提交在 `deeb7c7b8101` 之后）
- 被测二进制：`xtervo 0.6.1`，commit `deeb7c7b8101`，
  sha256 `57fbba6d9eb64559e6cc5db27a5d4dbc20464df2e1c8d762bc7b0303628604a4`
- 本轮未改产品代码；只改 harness、补测试脚本与文档。

## 1. 环境

| 项 | 值 |
|---|---|
| Host | Docker 容器 `xtervo-ime`（镜像 `xtervo-kvm`），QEMU 8.2.2，`-enable-kvm -cpu host -smp 4 -m 5120 -machine q35` |
| Guest | Ubuntu 24.04.5 LTS，kernel `6.8.0-147-generic` |
| 桌面 | GNOME Shell 46.0 / Mutter 46.0 |
| Wayland | `gnome-shell --headless --wayland --no-x11 --virtual-monitor 1280x800` |
| X11 | Xvfb `2:21.1.12-1ubuntu1.9`，`:99`，`1280x800x24`，无窗口管理器 |
| fcitx5 | `fcitx5 5.1.7-1build3` + `fcitx5-chinese-addons 5.1.3-1build3` + `fcitx5-pinyin 5.1.3-1build3` |
| ibus | `ibus 1.5.29-2` + `ibus-libpinyin 1.15.7-1build2`（本轮为矩阵安装） |
| 截图 | Wayland `gnome-screenshot`；X11 `scrot 1.10`（不抢焦点） |

版本复核命令（guest）：

```bash
uname -r; . /etc/os-release; echo "$PRETTY_NAME"
gnome-shell --version
fcitx5 --version | head -1
ibus version
dpkg-query -W -f='${Package} ${Version}\n' \
  fcitx5 fcitx5-chinese-addons ibus ibus-libpinyin gnome-shell xvfb
/tmp/xtervo --version
sha256sum /tmp/xtervo
```

## 2. 状态表

| # | 行 | 状态 | 证据（精确） |
|---|---|---|---|
| 1 | Wayland GNOME 46 + fcitx5 pinyin，text-input-v3 提交 | **PASS** | `PASS=15 FAIL=0 SKIP=2`；`[ime] "你好"`；PTY `bytes=[228, 189, 160, 229, 165, 189]`；`x11=false` |
| 2 | Wayland GNOME 46 + ibus-libpinyin，text-input-v3 提交 | **PASS** | 连续 3 次 `PASS=11 FAIL=0 SKIP=0`；`ibus engine=libpinyin`；`[ime] "你好"`；同一 UTF-8 字节 |
| 3 | X11 + fcitx5 XIM 提交（独立回归行） | **PASS** | 脚本全 PASS；窗口 `Map State: IsViewable` 720×412；`[ime] "你好"`；`x11=true`；PTY 同一 UTF-8 字节 |
| 4 | Wayland fcitx5 候选/preedit 视觉证据 | **SKIP** | 组合态截图已拍，但 headless 中 fcitx5 候选窗不可见；`org.gnome.Shell.Screenshot` 返回 `Screenshot is not allowed`；`gnome-screenshot` 会抢焦点并取消 preedit |
| 5 | X11 fcitx5 XIM 候选/preedit 视觉证据 | **PASS** | `x11-preedit.png` 可见 preedit `ni hao` 与候选 `1. 你好 2. 你 3. …`；空格前未提交 |
| 6 | Wayland fcitx5 组合中切 Tab 的 preedit 连续性 | **SKIP** | 当前脚本没有非抢焦点的 preedit 状态断言；`gnome-screenshot` 回退会失焦并取消组合态，不能证明快捷键前仍有非空 preedit、中间无 Commit/Disabled。需独立日志/截图路径后再签收 |
| 7 | Settings / 命令面板等覆盖层焦点边界 | **SKIP** | 本轮只验证 Tab/分屏；未打开 Settings，不把“没测”写成 PASS |
| 8 | ibus 候选/preedit 视觉证据 | **SKIP** | headless shell 以 `ibus-daemon --panel disable` 启动，候选窗不可见；只验证提交 |
| 9 | 真实 GNOME 用户会话 / 物理键盘 / 其他合成器 / RIME | **UNVERIFIED** | 本矩阵只覆盖 headless GNOME 46 + 虚拟注入 |
| 10 | Debian 12 KVM + X11 XIM（fcitx5） | **PASS** | `scripts/e2e_x11_ime.sh` PASS；Debian 12 / kernel 6.1.0-58-cloud-amd64 / fcitx5 5.0.21；`[ime] "你好"` + UTF-8 字节；`x11=true`；证据 `docs/evidence/ime-matrix-2026-12-14/debian-x11*` |
| 11 | Wayland fcitx5 切 Tab + 分屏后继续提交 | **PASS** | `XTERVO_E2E_IME_EXTRA=1`；`[ws] new tab: tabs=2`；`[ws] split pane=2 dir=Row`；pane 1/2/3 各一次 `[ime] "你好"`；不证明切换瞬间 preedit 连续（见第 6 行） |

## 3. 精确命令

### 3.1 把 harness 送进 guest

```bash
# host，仓库根目录
scp -i .tmp/kvm/vm/id_ed25519 -P 2222 \
  scripts/e2e_wayland_phase1.sh scripts/e2e_wayland_ibus.sh scripts/e2e_x11_ime.sh \
  tester@127.0.0.1:/tmp/
```

### 3.2 Wayland fcitx5（基线）

```bash
# guest
XTERVO_WL_NO_X11=1 XTERVO_BIN=/tmp/xtervo \
  XTERVO_E2E_OUT=/tmp/e2e-wl-final3 timeout 240 /tmp/e2e_wayland_phase1.sh
```

`SKIP=2` 是 `XTERVO_WL_NO_X11=1` 下第 4/5 节的 XWayland 剪贴板与隔离 X11
回归，不是 IME 缺失。

### 3.3 Wayland fcitx5（候选/焦点附加检查）

```bash
# guest
XTERVO_E2E_IME_EXTRA=1 XTERVO_WL_NO_X11=1 XTERVO_BIN=/tmp/xtervo \
  XTERVO_E2E_OUT=/tmp/e2e-wl-ime-extra7 timeout 300 /tmp/e2e_wayland_phase1.sh
```

附加检查默认关闭，避免改变基线 PASS 数量；打开后总数为 `PASS=23`。

### 3.4 Wayland ibus-libpinyin

```bash
# guest，安装一次
sudo apt-get update
sudo apt-get install -y ibus ibus-libpinyin

# guest，运行
XTERVO_BIN=/tmp/xtervo XTERVO_E2E_OUT=/tmp/e2e-wl-ibus4 \
  timeout 180 /tmp/e2e_wayland_ibus.sh
```

脚本强制私有 `dbus-run-session`，用 `GSETTINGS_BACKEND=keyfile` +
私有 `XDG_CONFIG_HOME` 写：

```text
org.gnome.desktop.input-sources sources       [('ibus','libpinyin'), ('xkb','us')]
org.gnome.desktop.input-sources mru-sources   [('ibus','libpinyin'), ('xkb','us')]
org.freedesktop.ibus.general preload-engines  ['libpinyin']
```

不写真实 dconf，也不改 guest 用户已有的 fcitx 配置。

### 3.5 X11 + fcitx5 XIM

```bash
# guest
XTERVO_BIN=/tmp/xtervo XTERVO_E2E_OUT=/tmp/e2e-x11-verify3 \
  timeout 120 /tmp/e2e_x11_ime.sh
```

脚本要求并断言：

- `SLINT_BACKEND=winit-software`，且日志里 `actual_renderer=winit-software`；
- `xwininfo` 里 `Map State: IsViewable`（不是“进程还活着”就算有窗口）；
- `[platform] ui_backend=x11 (winit raw handle confirmed)`；
- `[ime] "你好"`、UTF-8 `e4 bd a0 e5 a5 bd`、`[ime] spot ... x11=true`。

## 4. 逐行细节

### 4.1 Wayland fcitx5 提交（PASS）

`app-wl-ime.log` 关键行（行号来自本轮副本）：

```text
40:   [platform] ui_backend=wayland (winit raw handle confirmed) ... xwayland=false
6366: [ime] spot pane=1 cell=0,0 ... x11=false
6369: [ime] "你好"
6371: [send] pane=1 flags=0 modify=0 bytes=[228, 189, 160, 229, 165, 189]
6374: [ime] spot pane=1 cell=0,4 ... x11=false
```

这是 GNOME 46 的 text-input-v3 路径，不是 Xvfb/XIM 替代。截图
`wayland-fcitx5-commit.png` 显示终端里的 `你好`。

### 4.2 Wayland ibus 提交（PASS）

`app.log`（ibus4）：

```text
686: [ime] spot pane=1 cell=0,0 ... x11=false
688: [ime] "你好"
690: [send] pane=1 flags=0 modify=0 bytes=[228, 189, 160, 229, 165, 189]
692: [ime] spot pane=1 cell=0,4 ... x11=false
```

`ibus engine` 返回 `libpinyin`，`ibus list-engine` 能列出该 engine。连续
`ibus2/ibus3/ibus4` 三次 `PASS=11 FAIL=0 SKIP=0`。

**限制**：headless Shell 启动的 ibus panel 是 disabled。提交链路可靠，但
候选窗/预编辑窗在本环境不可见，因此第 8 行是 SKIP。

### 4.3 X11 fcitx5 XIM（PASS，但不是 Wayland 验收）

`app.log`：

```text
6:  [render] requested_backend=winit-software；actual_renderer=winit-software ...
29: [platform] ui_backend=x11 (winit raw handle confirmed) ... x11_display=:99
47: [ime] "你好"
48: [send] pane=1 flags=0 modify=0 bytes=[228, 189, 160, 229, 165, 189]
```

`xwininfo.txt`：

```text
Window id: 0x400005 "e2e-x11-ime"
Width: 720
Height: 412
Map State: IsViewable
```

这条行证明“在没有 DRM 的 headless X11 上，显式 `winit-software` 能创建窗口
并走通 XIM 提交”，修复了之前“请求 WGPU 但没有 DRM，窗口建不出来”的复现
问题。它**不是** text-input-v3 证据，不能用于 TERM-016 的 Wayland 判定
（见 `AGENTS.md` 输入/IME 专项第 2 条）。

一个测试工件：脚本先发一次 `F13` 吸收 XIM 首次按键激活，应用会把 F13 的
UTF-8 `[239, 156, 144]` 写进 PTY（`app.log:36`）。这是 harness 注入产生的
字节，不是 IME 提交。

### 4.4 候选/preedit

- **X11（PASS）**：`scrot` 在空格前抓到 fcitx5 候选窗：
  `ni hao` + `1. 你好 2. 你 3. …`，见 `x11-fcitx5-preedit.png`。
  这里必须用 `scrot`；`gnome-screenshot` 会抢焦点，导致 preedit 在截图时
  被提交（最早一版就是这样丢掉 `你好` 的）。
- **Wayland（SKIP）**：`04-wl-ime-preedit.png` 确实是在组合态（首个
  `你好` 之后、空格之前）拍的，但画面里没有 fcitx 候选窗。headless 下：

  ```text
  gdbus call ... org.gnome.Shell.Screenshot.Screenshot ...
  -> org.freedesktop.DBus.Error.AccessDenied: Screenshot is not allowed
  ```

  `gnome-screenshot` 能拍，但会触发窗口 `focused=false/true`，输入法收到
  Disabled 后 preedit 已经消失。因此 Wayland 候选窗的**像素位置/可见性**
  仍未被验证，不能凭这张图说候选窗 PASS。

### 4.5 切 Tab / 分屏后继续提交（PASS；preedit 连续性 SKIP）

`XTERVO_E2E_IME_EXTRA=1` 的流程：

1. 终端里提交一次 `你好`；
2. 组合 `nihao`（不按空格），3s 时截图；
3. 组合中按 `Ctrl+Shift+T` 切 Tab（本行只验证动作成功和之后能继续提交，不证明组合态 preedit 在切换瞬间被保留）；
4. 在新 Tab 输入 `nihao` + 空格，提交到 pane 2；
5. `Ctrl+Shift+E` 分屏；
6. 在新 pane 输入 `nihao` + 空格，提交到 pane 3。

`app-wl-ime.log`（extra7）：

```text
6865:  [ime] "你好"
6867:  [send] pane=1 ... bytes=[228, 189, 160, 229, 165, 189]
89413: [ws] new tab: tabs=2
95767: [ime] "你好"
95768: [send] pane=2 ... bytes=[228, 189, 160, 229, 165, 189]
95777: [ws] split pane=2 dir=Row
100062: [ime] "你好"
100063: [send] pane=3 ... bytes=[228, 189, 160, 229, 165, 189]
```

额外断言：没有 `[send] ... bytes=[27]`（无 Esc 泄漏）、没有
`[ime] stale preedit reset (>8s)`（不依赖 8s 超时自愈）、裸拼音没有写进
PTY。注意：这些断言只能证明“切 Tab/分屏后仍能提交”，不能证明“快捷键前
存在非空 preedit 且中间没有 Commit/Disabled”；因此第 6 行明确记 SKIP。
即使截图走了会失焦的 `gnome-screenshot` 回退，也只降低该行证据，不影响
“之后各 pane 提交中文”的结论。截图 `wayland-fcitx5-focus.png` 显示 Terminal 2 的两个 pane 都是
`你好`。连续 extra5/6/7 三次 `PASS=23 FAIL=0 SKIP=2`。

**未测**：打开 Settings / 命令面板后再回终端。应用代码里
`on_settings_toggled(false)` 会 `focus_terminal()`，但本轮没有把它算进
PASS；第 7 行保持 SKIP。

## 5. 证据路径

### 5.1 提交进仓库的副本

`docs/evidence/ime-matrix-2026-12-14/`：

| 文件 | 内容 |
|---|---|
| `environment.txt` | 版本/二进制/容器 |
| `wayland-fcitx5.txt`, `wayland-fcitx5-run.txt` | fcitx5 基线日志行与完整 stdout |
| `wayland-fcitx5-commit.png` | 终端里的 `你好` |
| `wayland-fcitx5-focus.txt`, `wayland-fcitx5-focus.png` | 切 Tab/分屏后两个 pane 的 `你好` |
| `wayland-fcitx5-preedit.png` | 组合态截图（无候选窗，仅证明“未提前提交”） |
| `wayland-ibus.txt`, `wayland-ibus-run.txt`, `wayland-ibus-commit.png` | ibus 行 |
| `x11-fcitx5.txt`, `x11-fcitx5-run.txt` | X11 XIM 行 |
| `x11-fcitx5-preedit.png` | `ni hao` + 候选 `1. 你好` |
| `x11-fcitx5-commit.png` | X11 终端里的 `你好` |

### 5.2 Host 原始副本（gitignored）

`.logs/kvm-ime/2026-12-14-ime-matrix/`：

```text
wayland-fcitx5-baseline/   app-wl-ime.log, run.txt, shots/
wayland-fcitx5-extra/      app-wl-ime.log, shots/04,05, ime-flow.log
wayland-ibus/              app.log, ibus.log, input-sources.txt, shots/
wayland-ibus2/ wayland-ibus3/  前两次 ibus 运行原始日志
x11-fcitx5/                app.log, xwininfo.txt, shots/
```

### 5.3 Guest 原始路径（`/tmp`，重启会丢）

```text
/tmp/e2e-wl-final3/        fcitx5 基线
/tmp/e2e-wl-ime-extra7/    fcitx5 候选/焦点
/tmp/e2e-wl-ibus4/         ibus 主证据（ibus2/3 为前两次）
/tmp/e2e-x11-verify3/      X11 XIM
```

## 6. 明确未验证 / 非声明

以下项目在本轮**没有** PASS 证据，不要从上面的结果外推：

- Wayland fcitx5 候选窗的可见性、像素位置、贴光标校验（UI-TERM-001）；
- Wayland ibus 的候选/preedit 视觉；
- Settings / 命令面板 / 搜索框覆盖层的 IME 焦点边界；
- 真实 GNOME 用户会话（非 headless）、物理键盘、真实 seat；
- sway / weston / KDE 等其他合成器；
- RIME、ibus 以外的 Wayland IME；
- X11 + ibus；
- Caps/Num Lock、kitty keyboard protocol 与 IME 的组合（另有 `e2e_keyboard_protocol.sh`）；
- GPU/DRM 路径下的 IME（本轮 X11 明确走 `winit-software`）。

## 7. Harness 变更

- `scripts/e2e_wayland_phase1.sh`
  - 新增 `XTERVO_E2E_IME_EXTRA=1` 可选段：组合态截图 + 切 Tab + 分屏焦点边界；
  - `inject` 支持 chord，但修饰键必须走 **evdev keycode**（`NotifyKeyboardKeysym`
    的 `Control_L/Shift_L` 不会更新 `ctrl/shift` 状态）；
  - 焦点流程使用**一条长注入会话**：每次新建 RemoteDesktop session 会让窗口
    短暂失焦并吃掉第一个键，分开注入测到的是“会话重建”，不是焦点边界；
  - `setsid` + `kill_tree` 收尾，避免旧窗口进程残留污染截图；
  - `nested_shot_dbus` 优先走 Shell 截图接口，失败再回退 `gnome-screenshot`；
  - 默认行为/基线 PASS 数不变（仍 `PASS=15 FAIL=0 SKIP=2`）。
- `scripts/e2e_wayland_ibus.sh`（新增）：独立 ibus 行，强制私有 bus + keyfile
  GSettings；engine 不可用时 SKIP，不伪 PASS。
- `scripts/e2e_x11_ime.sh`（新增）：独立 X11 XIM 行，强制
  `SLINT_BACKEND=winit-software`，用 `xwininfo` 证明窗口 map，用 `scrot`
  截 preedit，避免 `gnome-screenshot` 抢焦点。
- 未改产品 Rust/Slint 代码。

## 8. 复跑顺序

```text
1) bash -n 三个脚本
2) Wayland fcitx5 基线          -> PASS=15 FAIL=0 SKIP=2
3) Wayland fcitx5 附加          -> PASS=23 FAIL=0 SKIP=2
4) Wayland ibus                 -> PASS=11 FAIL=0 SKIP=0
5) X11 XIM                      -> PASS（exit 0）
```

如果第 4 步 `ibus engine` 不是 `libpinyin`，脚本按 SKIP 退出（exit 2），
不要把它手动改成 PASS；先查 `ibus.log`、`input-sources.txt` 与
`gnome-shell.log`。
