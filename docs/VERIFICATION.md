# 怎么验证 xtervo（验收手册）

> 面向“我要自己确认这些数字/功能是真的”的场景。所有命令都在仓库根目录执行。
> 约定：`export CARGO_HOME=$PWD/.cargo`（沙箱/CI 里 `~/.cargo` 只读时）。

## 1. 先复核数字（不需要编译）

```bash
python3 scripts/matrix_stats.py        # 矩阵口径：implemented/partial/not_started + 加权
python3 scripts/scope_tiers.py         # 按产品必要性分档（核心/P1/连接插件/不建议）
python3 scripts/check_docs_counts.py   # CLOSURE 与矩阵是否一致（发版前必跑）
python3 scripts/check_doc_links.py     # 文档相对链接
python3 scripts/gen_status_page.py     # 生成 .logs/status.html（路标/矩阵/计划/提交）
```

期望：

```text
matrix_stats:  weighted 65.7% / implemented 119 / 证据过短 0
scope_tiers:   P0 终端本体 98.0%（100 条）/ 连接插件 45.5%（可选）
check_docs_counts: PASS
check_doc_links:   checked: broken=0
```

逐条证据在 `docs/FEATURE_MATRIX.md` 的 **Test** 列（每条 implemented 都带可复跑命令或证据路径）。

## 2. 构建 + 测试门禁

```bash
cargo build --release -p xtervo-app
cargo test -p xtervo-core                 # 含 VT 兼容套件与 fuzz（约 1s 默认轮次）
cargo test -p xtervo-app --bin xtervo      # 期望 892 passed / 2 ignored（共 893，以实际输出为准）
./scripts/selfcheck.sh                   # 构建 + 单测 + 启动预算
RUN_IME=1 ./scripts/selfcheck.sh         # 加中文冒烟
```

注意：`plugin_v3` 里有 1–2 个既有时序用例在机器高负载时会偶发失败（wasmtime epoch 超时），
单跑或复跑即过；判定前先看失败用例名，别把它算成本轮回归。

> 门禁测试的完整嵌套关系、每项测什么与测试原则见
> [`TEST_GATES.md`](TEST_GATES.md)。

## 3. 内存门禁（2m/15m）

```bash
env DURATION=2m  BIN=$PWD/target/release/xtervo SOAK_NO_SHOTS=1 \
    XDG_RUNTIME_DIR=/tmp/soak-rt XTERVO_INSTANCE_DIR=/tmp/xtervo-inst ./scripts/soak.sh
env DURATION=15m BIN=$PWD/target/release/xtervo SOAK_NO_SHOTS=1 \
    XDG_RUNTIME_DIR=/tmp/soak-rt XTERVO_INSTANCE_DIR=/tmp/xtervo-inst ./scripts/soak.sh
```

判定看报告的 `verdict`、`RSS/PSS`、`threads/fds`、`fatal=0`：

```text
PASS 基线（参考）：RSS 355→392 MiB/2m（+45 MiB/min 预热段），threads 112 恒定，fd 97–98 恒定
红旗：线程/FD 持续增长、fatal>0、RSS 斜率 >150 MiB/min 且 15m 仍不收敛
```

报告落在 `.logs/soak/<时间戳>/report.md`（含 samples.csv）。

发布候选/严格门禁可在命令前加 `SOAK_STRICT=1`：线程增长 >32 或 FD 增长
>64 会进 `issues`（FAIL）。默认仍只记 `warnings`；这是为了不改既有
2m/15m PASS 阈值（AGENTS.md 的“不得改 soak 阈值”）。

## 4. 三个“环境卡点”怎么验（P0 当前 98.0%）

这三条**代码已就绪，但需要特定桌面/硬件环境**；下面给出拿到环境后的完整验证步骤。

### 4.1 TERM-016：Wayland IME / 锁键 / 平台键

**需要**：Wayland 合成器（GNOME/mutter、sway、weston 任一）+ fcitx5 与中文引擎
（或 ibus + libpinyin）。

```bash
# 0) 环境侦察（任一不满足就先装）
echo $XDG_SESSION_TYPE $WAYLAND_DISPLAY
ls /run/user/1000/wayland-*
command -v fcitx5 && fcitx5 --version

# 1) 启动输入法
fcitx5 -d
export GTK_IM_MODULE=fcitx QT_IM_MODULE=fcitx XMODIFIERS=@im=fcitx

# 2) 跑终端并开键盘日志
XTERVO_KEYLOG=1 SLINT_BACKEND=winit-software ./target/release/xtervo --shell /bin/cat

# 3) 先点击 pane 远处，再把光标移到目标格，输入 nihao 再按空格
# 期望日志： [ime] "你好"        ← 提交文本
#          [ime] spot pane=… cell=r,c win=x,y …   ← 候选锚点跟着终端光标，不是点击处

# 4) 组合键：在终端里跑 cat -v，依次按 Shift+Tab / Ctrl+Shift+J / Super 组合
#    默认模式期望： ^[[Z（Shift+Tab）
#    开启 kitty 协议（printf '\x1b[>1u'）后： CSI 9;2u / CSI 106;6u 形式

# 5) 锁键（caps/num）
#    caps lock 开时，kitty 协议的 CSI-u 应带 caps 位（;64），num lock 带 num 位（;128）
#    对照 scripts/e2e_keyboard_protocol.sh 的注入用例
```

判定：候选窗贴住光标格（不是鼠标旧位置）、切 pane/Tab 后输入不丢、`[ime] spot` 随之更新。

**2026-12-14 KVM guest evidence**：QEMU 8.2.2 + KVM，guest 为 Ubuntu 24.04.5 /
GNOME Shell 46.0 / fcitx5 5.1.7 + fcitx5-chinese-addons 5.1.3；用
`XTERVO_WL_NO_X11=1 XTERVO_BIN=… scripts/e2e_wayland_phase1.sh` 跑真实
Wayland headless session，结果 `PASS=15 FAIL=0 SKIP=2`，日志出现
`[ime] "你好"`，PTY 收到 UTF-8 `e4 bd a0 e5 a5 bd`。这是在 KVM guest 的
text-input-v3 路径上完成的，不是 Xvfb/XIM 替代。截图与原始日志保存在
`.logs/kvm-ime/`（`app-wl-ime.log`、`shots/03-wl-ime.png`）。

同一 guest 上另跑了独立行：Wayland ibus-libpinyin（连续 3 次
`PASS=11 FAIL=0 SKIP=0`，`ibus engine=libpinyin`，同样提交 `你好` 与
`e4 bd a0 e5 a5 bd`），以及 X11 + fcitx5 XIM（`scripts/e2e_x11_ime.sh`，
显式 `SLINT_BACKEND=winit-software`，`Map State: IsViewable` 720×412，
`[ime] "你好"`、`x11=true`）。X11 XIM 不是 text-input-v3，不能作为本条的
替代验收。

同一 guest 安装 `fcitx5-rime 5.1.4-2build2` + `librime-data` 后，用私有
XDG fcitx5 profile/RIME 数据（不改 guest 真实 `~/.config/fcitx5/profile`）跑
`scripts/e2e_wayland_rime.sh`：`PASS=14 FAIL=0 SKIP=0`，
`CurrentInputMethod=rime`、`GetCurrentSchema=luna_pinyin`，text-input-v3 提交
`[ime] "你好"` 与 UTF-8 `e4 bd a0 e5 a5 bd`。安装后复跑既有基线也通过：
Wayland fcitx5 pinyin `PASS=15 FAIL=0 SKIP=2`、Wayland ibus
`PASS=11 FAIL=0 SKIP=0`、X11 fcitx5 pinyin `PASS`。另测 X11 + fcitx5 RIME
XIM（`XTERVO_X11_IME=rime scripts/e2e_x11_ime.sh`）`PASS`，证据见
`x11-rime-preedit.png`（RIME 候选，非 pinyin）；它仍是 X11 XIM，**不是**
Wayland 验收。Wayland 候选窗可见性、切 Tab/分屏焦点边界、RIME 候选窗视觉
SKIP 项与原始证据见 [`IME_MATRIX.md`](IME_MATRIX.md) 和
[`evidence/ime-matrix-2026-12-14/`](evidence/ime-matrix-2026-12-14/)。

2026-12-14 另在 Debian 12 KVM guest（`xtervo-debian`，SSH port 2223）用当前构建二进制
`/tmp/xtervo-sway`（commit `485028a3ac31`）跑 `scripts/e2e_wayland_sway.sh`：
headless `sway 1.7` / `libwlroots10 0.15.1-6`（`xwayland disable`）广播
`zwp_text_input_manager_v3` 与 `zwp_input_method_manager_v2`，`fcitx5 5.0.21`
私有 profile `DefaultIM=pinyin`，结果 `PASS=24 FAIL=0 SKIP=0`；协议日志显示
fcitx5 `zwp_input_method_keyboard_grab_v2` 收键并 `commit_string("你好")`，
应用 `zwp_text_input_v3.preedit_string("ni hao")` → `commit_string("你好")`，
`[ime] "你好"`，PTY 收到 UTF-8 `e4 bd a0 e5 a5 bd`，截图
`sway-fcitx5-commit.png` 显示 `你好`。限制：guest 无 `/dev/uinput`（内核无
`CONFIG_INPUT_UINPUT`，ydotool 失败），注入用 wtype 虚拟键盘（经 sway seat 进入
input-method-v2，未绕过 IME），不等同于 evdev/uinput/物理键盘；完成一次 IME 提交后
切换工作区或新开窗口会导致 sway 1.7/wlroots 0.15.1 在 `libwlroots.so.10` segfault，
因此焦点边界记 SKIP；证据见 `evidence/ime-matrix-2026-12-14/sway-fcitx5*` 与
[`IME_MATRIX.md`](IME_MATRIX.md) 第 15–17 行。

2026-12-14 另在 Fedora 42 Cloud KVM guest（`xtervo-fedora`，SSH port 2224）尝试
KDE/KWin：`kwin 6.6.4` 可 headless `--virtual` 启动，私有 `fcitx5 5.1.17` + pinyin
加载 waylandim/pinyin 并绑定 KWin `--inputmethod` 专用连接上的
`zwp_input_method_v1`，应用 `xtervo 0.6.1`（commit `485028a3ac31`）到达 READY、
`ui_backend=wayland ... xwayland=false`、`[ime] spot ... x11=false`。但 KWin 主 socket
不广播 `zwp_input_method_manager_v2`（只实现 input-method-v1），虚拟后端无输入设备且
无 `zwp_virtual_keyboard_manager_v1`；回退嵌套到 headless sway 1.10.1 + wtype 时
keymap/keycode 不匹配，fcitx5 只收到 Escape/1..5（`result:0`），PTY 只收到
`[27],[49]..[53]`，没有 `[ime] "你好"`。因此 KDE 行如实记 **SKIP**（
[`IME_MATRIX.md`](IME_MATRIX.md) 第 18 行，证据
`evidence/ime-matrix-2026-12-14/kde-skip.txt`），不计入 Wayland IME 验收。

可先用 headless X11 抓“点击不改变 spot / 侧栏开合会重发”的回归：

```bash
./scripts/e2e_ime_cursor.sh
```


### 4.1b Wayland 原生 Tab 跨窗口拖拽（winit 补丁）

**需要**：headless Mutter（`gnome-shell --headless --wayland --no-x11`）+
`dbus-run-session`、`python3-dbus`。实现/边界见
[`WAYLAND_DND_DECISION.md`](WAYLAND_DND_DECISION.md)。

```bash
cargo build -p xtervo-app --bin xtervo --offline
./scripts/e2e_wayland_native_tab_dnd.sh              # 原生跨窗口/roundtrip/tear-off/off/disabled
./scripts/e2e_wayland_tab_drag_out.sh                # 旧近似（脚本内显式关 native）
./scripts/e2e_tab_tearoff.sh                         # X11 回归
```

判定（2026-12-15，host headless Mutter 42.9 + Ubuntu 24.04 KVM guest GNOME Shell 46.0 headless）：两家原生 e2e 均 **22 PASS / 0 FAIL / 0 SKIP**：
`[dnd] start source=window-1` → `[dnd] target=window-2 enter` → `[dnd] drop
target=window-2 source=window-1 tab_key=K` → `[ui] moved tab into
window=window-2 panes=2` → `[dnd] source=window-1 finished`；roundtrip 回到
源窗口释放记录 `same-window` noop、不迁移/不 tear-off；`tearoff`（single）
与 `off` / `disabled` 断言通过。X11 `e2e_tab_tearoff.sh` 断言窗口数=2、
shell PID 未重启、源内容保留。边界：仅同进程；Esc 取消与拖出窗口外共享
`cancelled`（默认 off 安全，显式 single/always 会 tear-off）；合成器
`xdg_toplevel_drag_v1` 跟手未接。

GNOME 46（Ubuntu 24.04.5，GNOME Shell 46.0，KVM guest `xtervo-ime` SSH 2222，
`gnome-shell --headless --wayland --no-x11 --virtual-monitor 1280x800`，
`org.gnome.Mutter.RemoteDesktop` 指针注入）实测：
- cell=9x19（host 为 9x22），标定 `XTERVO_E2E_TAB_X=385
  XTERVO_E2E_TAB_Y=164 XTERVO_E2E_PLUS_X=463 XTERVO_E2E_PLUS_Y=164`
  后运行同一脚本，**22 PASS / 0 FAIL / 0 SKIP**；
- 修正两处注入兼容性并已回灌脚本：指针归位从左上角
  `(-20000,-20000)` 改为右下角 `(20000,20000)`（GNOME 46 左上角 hot corner
  会打开 overview 吞掉后续点击/拖拽）；`ensure_two_tabs` 首击未出现 `tabs=2`
  时等待后重试一次（GNOME 46 首个窗口首击可能只激活窗口）；修正后 host
  GNOME 42.9 复测仍 **22 PASS**；
- 证据：`docs/evidence/dnd-matrix-2026-12-15/`（`gnome46-run.log`、
  `gnome46-cross.log`、`mutter42-host-run.log` 等）。

Debian 12 KVM guest：sway 1.7-6 / wlroots 0.15.1-6 headless
（`WLR_BACKENDS=headless`, HEADLESS-1 1280x800, `default_border none`）：
- sway 广播 `zwlr_virtual_pointer_manager_v1` v2；guest 安装
  `build-essential libwayland-dev pkg-config` 后编译
  `scripts/wayland/wlr_vptr.c`（绝对 motion + button）注入指针；单窗
  floating 720x420 坐标 Tab1=(385,207)、plus=(465,207)；
- **21 PASS / 0 FAIL / 0 SKIP**（cross/roundtrip/tearoff/off/disabled，
  `scripts/e2e_wayland_sway_tab_dnd.sh`，证据
  `docs/evidence/dnd-matrix-2026-12-15/sway-*`）。

Fedora 42 KVM guest：KWin 6.6.4 headless `--virtual`（1280x800，
`Placement=Centered`）：
- 主 socket 无 virtual-pointer/keyboard；改用 `--inputmethod` 私有连接广播的
  `org_kde_kwin_fake_input` v6；guest 安装 `gcc wayland-devel
  pkgconf-pkg-config` 编译 `scripts/wayland/kwin_fake_inject.c`（FIFO 注入
  绝对 motion/button），第二窗用 `org.kde.kglobalaccel` 的
  `Window Quick Tile Right` 平铺；坐标 Tab1=(385,207)、plus=(465,207)；
- **21 PASS / 0 FAIL / 0 SKIP**（`scripts/e2e_wayland_kwin_tab_dnd.sh`，
  证据 `docs/evidence/dnd-matrix-2026-12-15/kwin-*`）。

仍未测：物理输入设备/物理桌面（以上均 headless + 虚拟指针注入）；
`xdg_toplevel_drag_v1` 跟手未接。

最终代码/证据（2026-12-15，commit `a9f16cd`，`dist/xtervo-dnd-main5`
sha256 `9be8ba75cd035dadd0b19cb25b3765eefdc13bf2b7df953aa6330f519f12ffd7`）：
- 原生 e2e **22 PASS / 0 FAIL**（`.logs/e2e-main5-final.log`）；日志顺序
  `Drop → moved → Finished`，disabled 窗口注册 `enabled=false`；旧近似
  **4 PASS**（`.logs/e2e-legacy-main5.log`）；X11 tear-off **PASS**
  （`.logs/e2e-x11-main5.log`）；
- app 全量单测 **888 passed / 0 failed / 2 ignored**；winit `dnd::tests`
  **2 passed**（在线 dev-deps 复测：阻塞 FD 强制 `O_NONBLOCK` 超时、空读超时、
  64KiB 截断、roundtrip）；
- 15m 内存门禁 **PASS**（`.logs/soak-dnd-main5-15m/report.md`，实际 909s，
  67 cycles，fatal=0，线程 112→112、FD 120→120、子进程 25→25；RSS
  518.7→632.2 MiB（+5.09 MiB/min，R²=0.31，启发式 WARN）、PSS 508.8→622.2
  MiB 峰值 635.9 MiB；heap probe 91 次采样 live 232.7→641.8 MiB，与既有
  长跑同量级，未见线程/FD 泄漏）；
- Codex 只读复审：最新完成轮 #6（`baf0068`）**96/100**，唯一剩余 P1
  （UI 事件 seat 快照仍可能借用同批后续 press serial）已在 `f2efa10`
  修复（快照 `(seat, serial)`，start 只接受同 serial 仍按下，否则
  fail closed；e2e 复测 22 PASS）。针对 `a9f16cd` 的复审 #7 因 Codex
  额度限制（15:02 恢复）未生成输出，**尚无最终签收**。

### 4.2 UI-TERM-001：候选窗像素位置

**需要**：同上环境 + `grim`（Wayland 截图）。

```bash
XTERVO_KEYLOG=1 SLINT_BACKEND=winit-software ./target/release/xtervo --shell /bin/cat
# 先点击终端远处 → 再把光标移到目标格 → 输入 nihao（不按空格，先出候选窗）
grim -g "$(slurp)" /tmp/ime.png        # 或整屏 grim /tmp/ime.png
```

判定：候选窗左上角应落在 `[ime] spot` 日志给出的 `win=x,y` 附近（误差 ≤ 一个 cell 高度）；
把 pane 拖动/分屏后再试，`spot` 与截图应同步变化。

### 4.3 UI-WIN-005：真机 GPU 流畅度

> **注意**：agent 沙箱里看不到 `/dev/dri`/NVIDIA 设备节点（bwrap 隔离），所以这条必须在**宿主机**上跑。
> 仓库提供一键脚本：`./scripts/verify_gpu_host.sh`（只读，产物在 `.logs/gpu-host-verify/`）；
> 加 `--check` 直接输出 PASS/FAIL（退出码 0/1），不用自己看日志：

```bash
./scripts/verify_gpu_host.sh --check
# PASS  GPU 可见：NVIDIA GeForce RTX 4060
# PASS  未回退：actual_renderer=winit-skia
# PASS  GPU 渲染生效：actual_renderer=winit-skia
# PASS  damage 路径 draw_p95=36.9µs（阈值 <500µs）
# PASS  full 200x50 total_p50=1603µs（阈值 <5000µs）
# RESULT: PASS（UI-WIN-005 的真机 GPU 部分可转 implemented）
```

判定阈值：damage 路径 `draw_p95_us < 500`、`full_200x50 total_p50_us < 5000`；
WGPU 显示链路失败但 Skia GPU 仍生效时只给 WARN（`XTERVO_GPU_NATIVE` 属实验路径）。


**需要**：有可用驱动的 NVIDIA/AMD/Intel GPU 机器（`nvidia-smi -L` 或 `vulkaninfo --summary` 正常）。

```bash
nvidia-smi -L                      # 或 glxinfo -B / vulkaninfo --summary
./target/release/xtervo             # 默认 GPU（Skia / wgpu）；日志确认没有 exec 回退
XTERVO_GPU_NATIVE=1 XTERVO_GPU_NATIVE_DEBUG=1 ./target/release/xtervo   # 帧统计
XTERVO_GPU_NATIVE=1 XTERVO_GPU_NATIVE_DUMP=/tmp/frame ./target/release/xtervo  # 首帧回读 PPM

./scripts/bench_render.sh          # 渲染 P95（damage / full）
./scripts/bench.sh                 # PTY→可见吞吐
```

判定（参考基线，见 `docs/PERFORMANCE.md` §2.5）：

```text
damage 路径 P95 约 37–40 µs；full 200x50 约 1.66 ms；PTY→可见 10 MiB ≈ 178 ms ≈ 56 MiB/s
真机 GPU 下不得出现“1s 内确认不到 GPU API → exec 回退软件”的日志
```

## 5. 功能冒烟（手验，10 分钟）

| 功能 | 操作 | 期望 |
|---|---|---|
| TabBar `+` / `>_` | 一键运行 `./scripts/e2e_tabbar_plus_profile.sh` | `+` 直接开默认 Tab；`>_` 纯 Profile 列表、↓+Enter 可打开第二个 Profile；截图在 `.logs/tabbar-plus-profile/e2e/shots/` |
| 分屏拖拽 | 两个 pane，拖右上角手柄到另一个 pane | 交换位置，`Ctrl+Alt+Z` 可撤销 |
| 广播危险命令 | 开广播输入（右键菜单），输入 `rm -rf /` 回车 | 红条 + 二次确认，可只发当前 pane |
| 工作区 | 命令面板 `Save Layout as Workspace` → 起名 → 设置页 Workspaces 列表 | 可打开/重命名/删除/导出 JSON |
| 竖排 TabBar | 设置 → Window → Left/Right | Tab 竖排、滚动、按钮固定、上/下布局不变 |
| 录制 | 命令面板 `Start Recording` → 跑点输出 → `Export Recording…` | 导出原始字节，重放能看到颜色/图片序列 |
| 菜单装饰 | 安装示例插件（`docs/examples/plugin-v3-echo`），清单加 `menu = true` | 右键菜单末尾出现该命令 |
| 安全模式 | `echo 3 > ~/.local/state/xtervo/session.crashes` + 留 `session.running` 后启动 | 日志 `[safe-mode]`，本次不加载插件 |
| 崩溃应用后的键盘 | shell 里跑 `sh -c 'printf "\033[>7u"; kill -9 $$'`，回到提示符后按 `Ctrl+G` | 屏幕不出现 `7;5u`/`9;5:3u` 等 CSI-u 尾巴；日志有 `[keyboard] 前台进程变化：复位 …` |
| 内联图片 | `img2sixel`/`chafa` 输出图片；点击图片 | 位置正确，灯箱可缩放 |

## 6. 证据在哪

```text
.logs/                    门禁报告、e2e 截图、状态页（gitignored，可重跑）
docs/evidence/            长期证据（如 ssh-plugin-poc 的 banner/错误截图与 probe 日志）
docs/FEATURE_MATRIX.md    每条目的 Test 列（命令 + 证据路径）
docs/CLOSURE.md           汇总数字与口径
```

## 7. 如果你想复跑“今晚这批”的全部验证

```bash
cargo test -p xtervo-core && cargo test -p xtervo-app --bin xtervo
python3 scripts/check_docs_counts.py && python3 scripts/check_doc_links.py
python3 scripts/scope_tiers.py
env DURATION=2m BIN=$PWD/target/release/xtervo SOAK_NO_SHOTS=1 \
  XDG_RUNTIME_DIR=/tmp/soak-rt XTERVO_INSTANCE_DIR=/tmp/xtervo-inst ./scripts/soak.sh
./scripts/e2e_workspace_ui.sh          # 需要 Xvfb + openbox（脚本自带）
./scripts/vt_compat_suite.sh           # 32 PASS / 0 FAIL / 9 XFAIL
./scripts/fuzz_vt.sh                   # 确定性 fuzz
```
