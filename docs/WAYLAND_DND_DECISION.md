# Wayland 跨窗口 Tab 拖放：原生实现（winit 0.30.13 最小补丁）

> 2026-12-15 更新。此前文档记录了“锁定上游 winit 0.30.13 / Slint 1.18.1 没有
> Wayland DnD，业务层无法绕过”的取证；本轮通过 **vendored 最小 winit 补丁**
> 已实现原生 Wayland 跨窗口 Tab DnD（source + destination），不需要升级
> Slint 或 winit 0.31，也不使用 XWayland。旧近似实现保留为关闭开关后的回退。

## 1. 结论

1. **原生 Wayland 跨窗口 Tab 拖拽已实现**：
   - `third_party/winit`（基于 0.30.13）新增 Wayland `wl_data_device` v3 bridge，
     直接使用 winit 自己的 `wayland-client` 连接/queue/seat/pointer serial
     （不经过 sctk data_device_manager，避开其 offer 引用环）；
   - **未修改 Slint**：xtervo 通过 `WinitWindowAccessor::with_winit_window`
     直接调用补丁暴露的 `WindowExtWaylandDragAndDrop::start_tab_drag`；
   - 同进程 xterxo 窗口之间使用每进程随机 nonce + 每拖拽一次性 token 的
     私有 MIME：`application/x-xtervo-tab-drag-v1-<process32hex>-<drag32hex>`，
     payload 再次校验 process nonce 并携带 drag token + `source WindowId +
     tab_key`；winit 在 `enter` 时只接受**同一 wl_data_device/seat 上当前活动
     本地 source drag** 的完整 per-drag MIME，并把本地 `source_drag_id` 随
     Drop 交给应用（source 记录发起 device，跨 device 的同 MIME offer 不匹配）。
     destination 首次消费必须同时匹配本地 drag_id 映射、一次性 token、
     source/tab_key 且未消费后才移除；伪造 MIME、重放、跨进程 payload 和
     跨 device 交错 offer 不会迁移 Tab。drop 后复用既有 Move Tab 事务，PTY /
     PaneId 不重启。
2. **默认开启**：`wayland_native_tab_drag = true`（配置可关闭，关闭后走旧
   窗口内重排/近似路径）。`wayland_tab_drag_out = "off" | "single" | "always"`
   继续控制**拖出所有窗口后释放**是否 tear-off；默认 `off` 时拖到已有窗口
   仍完成迁移，拖到窗口外不新建窗口。
3. **实测覆盖**（host headless Mutter 42.9 + Ubuntu 24.04 KVM guest headless
   GNOME Shell 46.0；均 22 PASS / 0 FAIL / 0 SKIP）：
   - `scripts/e2e_wayland_native_tab_dnd.sh`：**22 PASS / 0 FAIL**
     - 跨窗口：`window-1` 拖到 `window-2`（经真实 `--window` single-instance
       IPC 开第二窗）→ `start` → `target=window-2 enter` → `drop` →
       `moved tab into window=window-2 panes=2` → `source finished`；
     - roundtrip：拖出再回到源窗口释放 → 同窗口 drop noop、不迁移、不 tear-off；
     - tear-off：`single` 下拖出窗口外释放 → `cancelled -> tear-off`；
     - 默认 `off`：拖出窗口外不 tear-off；
     - 关闭 `wayland_native_tab_drag=false`：不启动原生 drag，回退旧近似日志路径。
   - **GNOME 46**（Ubuntu 24.04.5，GNOME Shell 46.0 headless + Mutter
     RemoteDesktop 注入）：cell=9x19，标定 Tab=(385,164)、plus=(463,164)
     后同一脚本 **22 PASS**；据此修正 e2e 指针归位（避免 GNOME 46 左上 hot
     corner 打开 overview）与首个窗口首击重试，host GNOME 42.9 复测仍 22 PASS；
     证据 `docs/evidence/dnd-matrix-2026-12-15/`；
   - **sway 1.7-6 / wlroots 0.15.1-6**（Debian 12 guest headless，wlr
     virtual-pointer 注入器 `scripts/wayland/wlr_vptr.c`）：**21 PASS**
     （`scripts/e2e_wayland_sway_tab_dnd.sh`）；
   - **KWin 6.6.4**（Fedora 42 guest headless `--virtual`，
     `org_kde_kwin_fake_input` v6 注入器 `scripts/wayland/kwin_fake_inject.c` +
     `Window Quick Tile Right`）：**21 PASS**
     （`scripts/e2e_wayland_kwin_tab_dnd.sh`）；
   - 旧近似回归（显式关 native）：`scripts/e2e_wayland_tab_drag_out.sh` 4/4 PASS；
   - X11 回归：`scripts/e2e_tab_tearoff.sh` PASS（shell PID 不变，窗口数=2）。

## 2. 实现结构

### 2.1 winit 补丁（`third_party/winit`）

- `.cargo/config.toml` 用 `[patch.crates-io] winit = { path = "third_party/winit" }`
  同时覆盖 Slint 的 winit 0.30.2 依赖与 xterxo 自身；
- 新模块 `src/platform_impl/linux/wayland/dnd.rs`（raw wayland-client）：
  - `WinitState::new` 只绑定 **v3** `wl_data_device_manager`（`3..=3`；v1/v2
    返回 `Unsupported`，回退旧 Slint 拖拽路径），为每个 seat 创建独立
    `wl_data_device`；
  - pointer 按 `(窗口, seat)` 记录左键 press/release 的 seat + serial + down
    + 递增序号，并按窗口记录最近指针活动 seat（Enter/Motion/Leave/Press/
    Release 更新）；同时把每个指针 WindowEvent 的 (seat, 当时左键 press serial)
    快照入队，在 winit 事件循环**实际投递给 UI 前**更新 ui_pointer_activity；
    start 只接受该快照的 seat/serial 且要求当前 press 仍为同 serial+按下（若已
    Release/新 Press 覆盖则返回 NoPointerButton，fail closed，绝不借用后续
    press）；无 UI 快照时才依次回退最近原始活动 seat 的仍按下 press、该窗最近
    按下记录；关闭窗口移除 press/activity/队列；
  - `WinitDndShared::start_drag` 创建 `wl_data_source`，用该窗口当前 left-button
    serial 和 `wl_surface` 调 `start_drag`，分配唯一递增 `drag_id`，保存
    payload/source、发起 `device_id` 与**源窗口 handler**（关窗后仍能投递清理
    事件）；
  - source 事件：`send` 在 helper 线程中先 `fcntl` 强制 `O_NONBLOCK`，poll
    +1500ms 超时写 pipe（≤64 KiB）；写失败/线程创建失败时 fd 关闭，目标端
    读取会得到零/部分 EOF；`cancelled`/`dnd_finished` 立即移除并 destroy
    source，发 `Cancelled { drag_id }` / `Finished { drag_id }`；若 `cancelled`
    时存在已接 Drop 的本地 pending 传输，则中止 pending、不 finish，并发
    `Failed { drag_id: Some(id) }`（不按“拖出窗口外”tear-off）；
  - 目标端按 `wl_data_device`（seat）保存各自 target/offer/pending offer，
    `enter` 只接受窗口注册前缀（`enabled + handler`）且与**同一 device 上活动
    本地 source 的完整 per-drag MIME** 相同的 offer，accept+set_actions Move
    并把 `source_drag_id` 存入 target；`drop` 创建非阻塞 pipe、`receive` 并
    分配独立 `drop_id` 存入 pending（不用 source_drag_id 单键，避免并发覆盖），
    保存目标窗口 id；读线程在 1500ms 内非阻塞读取（≤64 KiB）通过 calloop
    channel 回传 `ReadDone{drop_id}`；主事件循环只有在**目标窗口未关闭
    （检查 WindowRequests.closed，覆盖 Window::drop 到事件循环清扫之间的窗口）+
    源事务仍在 + 读到的字节与 source 原始 payload 逐字节相等**（写失败/零或
    部分 EOF 必然不匹配；空/缺失 source 也不匹配）时才
    `finish()+destroy()+flush()` 并投递 `Drop { data, x, y, source_drag_id }`；
    读失败/超时/超长、payload 不匹配、source 已移除、目标在 Drop 前/传输中
    关闭时**不 finish**，destroy offer+flush 取消 source，清理本地事务并发
    `Failed`（不投递 Drop）；`selection` offer 立即 destroy，不保留引用环；
  - 事件回调在每窗口 `WindowRequests` 上注册（含 `dnd_enabled` gate），source
    事件发给源窗口，destination 事件发给指针所在窗口；
- 公开 API（`winit::platform::wayland::dnd`）：
  - `DndEvent::{Enter, Motion, Leave, Drop { x, y, data, source_drag_id }, Failed { drag_id: Option<u64> }, Cancelled { drag_id }, Finished { drag_id }}`
  - `DndHandler = Arc<dyn Fn(DndEvent) + Send + Sync>`
  - `WindowExtWaylandDragAndDrop::{set_dnd_handler, set_dnd_enabled, start_tab_drag -> Result<u64, _>}`
  - `StartDragError::{Unsupported, NoPointerButton, PayloadTooLarge, Wayland}`
- 补丁只改 Wayland 后端；X11 后端不编译/不触及，`set_dnd_handler` 在 X11 无操作，
  `start_tab_drag` 返回 `Unsupported`。

### 2.2 xterxo 侧（`crates/app/src/wayland_dnd.rs`）

- 窗口就绪（`start_maximize_when_window_ready` 确认 Wayland 后）注册每窗口
  DnD handler；
- Slint UI 在 Tab 拖拽态指针离开窗口边界时调用 `tab-drag-native(i) -> bool`：
  Rust 侧检查配置/tabs≥2/后端，调用 `start_tab_drag(MIME, payload)`；成功后
  UI 清除本窗口拖拽态（ghost/插入线/拖拽下标），后续由 Wayland 事件驱动；
- 目标窗口 `Drop`：解析 payload；同窗口 → noop；跨窗口 → 调既有
  `move_tab_to_window(source, target, tab_key, false)`；
- 源窗口 `Cancelled { drag_id }`：通过 winit drag_id 找到本笔事务；若尚未
  Finished/消费，清理事务（token + drag_id 映射）并按
  `wayland_tab_drop_route(mode, true, tabs, windows)` 决定是否
  `move_tab_to_new_window`；已收到本地 Drop 的取消在 winit 侧改发 `Failed`
  （清理事务、不 tear-off）；Finished 之后迟到的 cancelled 只记录、不 tear-off；
- 源窗口 `Finished { drag_id }`：标记事务 finished 但保留 token + drag_id 映射
  供目标事件循环随后投递的 Drop（携带同一 source_drag_id）一次性消费；5s 无
  Drop 后清理；`Failed`（写线程/目标读线程失败/目标关窗）清理对应事务、不迁移、
  不 tear-off；
- `wayland_tab_drag_out` 旧近似路径在 `wayland_native_tab_drag=false` 时保持原样。

## 3. 配置与行为

```toml
# 原生 Wayland 跨窗口 Tab 拖拽（默认 true；false = 回退旧路径）
wayland_native_tab_drag = true
# 拖出所有窗口释放：off（默认，不新建）| single（单窗口时新建）| always
wayland_tab_drag_out = "off"
```

| 场景 | 默认（native=true, drag_out=off） | native=false |
|---|---|---|
| 拖到另一个 xtervo 窗口 | 原生 DnD drop → Move Tab（PTY 不重启） | 无法拖入（旧行为） |
| 拖出窗口外释放 | 原生 cancelled → 不新建窗口（提示/保持） | 旧近似策略 |
| 拖出后回到源窗口释放 | 原生同窗口 drop noop | 旧局部重排/近似 |
| `wayland_tab_drag_out="single"` + 拖出释放 | 原生 cancelled → tear-off 新窗口 | 旧近似 tear-off |
| X11 | 原 XDND / tear-off 路径不变 | 同左 |
| 最后一个 Tab | 不允许拖拽启动 | 同左 |

## 4. 为什么选择最小 winit 补丁而不是等 winit 0.31 / fork Slint

历史取证结论仍成立：

- 未打补丁的 winit 0.30.13 Wayland 后端没有 `wl_data_device` source/destination；
- Slint 1.18.1 的 winit 后端没有 `WindowAdapter::start_drag`；Slint master 的
  跨窗口 DnD 依赖 winit 0.31（当前 beta）的 DataTransfer API（winit PR #4571）；
- 直接用 raw wayland-client 绕过不可行：raw window handle 只给 `wl_surface`，
  当前 libwayland-client 不公开 `wl_proxy_get_display`；新开连接不能复用
  winit 的 seat/serial/surface；伪造 serial 会被合成器拒绝；
- LD_PRELOAD/符号劫持捕获 serial/connection 太脆弱；XWayland escape hatch
  可工作但破坏原生缩放/IME/焦点语义。

对 xtervo 的自绘 Tab 手势，最小 winit 补丁（约 380 行 dnd 模块 + 若干接线）
比升级 Slint/winit 或 fork Slint 后端小得多；未来可平滑迁移到 winit 0.31 +
Slint 上游 DnD，删除 vendored 补丁。

## 5. 验证命令与证据

```bash
# 单测（payload/配置）
cargo test -p xtervo-app --bin xtervo --offline -- wayland_

# 原生 Wayland 跨窗口/roundtrip/tear-off/off/disabled e2e（headless Mutter）
./scripts/e2e_wayland_native_tab_dnd.sh
# 旧近似回退 e2e（脚本内显式 wayland_native_tab_drag=false）
./scripts/e2e_wayland_tab_drag_out.sh
# X11 tear-off 回归
./scripts/e2e_tab_tearoff.sh
```

证据目录（gitignored `.logs/`）：`e2e-wayland-native-tab-dnd`（22 PASS）、
`e2e-old-dnd-fallback`（4 PASS）、`tab-tearoff-*`、`e2e-main5-final.log`
（最终 commit `a9f16cd`，二进制 sha256
`9be8ba75cd035dadd0b19cb25b3765eefdc13bf2b7df953aa6330f519f12ffd7`）、
`e2e-legacy-main5.log`（4 PASS）、`e2e-x11-main5.log`（PASS）、
`soak-dnd-main5-15m/report.md`（15m PASS 909s；线程 112→112、FD 120→120；
RSS/PSS 增长标注 WARN 启发式）；合成器矩阵证据
`docs/evidence/dnd-matrix-2026-12-15/`（GNOME 42.9 + GNOME Shell 46.0 各
22 PASS，sway 1.7 + KWin 6.6.4 各 21 PASS）。Codex 最新完成复审 #6 为 96/100，
唯一剩余 P1（UI seat 快照可能借用后续 serial）已在 `f2efa10` 修复；
针对 `a9f16cd` 的复审 #7 因 Codex 额度限制（15:02 恢复）尚未生成。
长测/内存门禁与详细证据见 `docs/VERIFICATION.md`。

## 6. 已知限制与后续

1. **只支持同进程 xtervo 窗口间的 Tab 迁移**：payload 是进程内 WindowId +
   tab_key；跨进程 xtervo 目标会忽略 payload（tab 留在源窗口，不丢失）。
2. **Esc 取消语义**：Wayland source 在“拖出窗口外释放”和“按 Esc 取消”都收到
   `wl_data_source.cancelled`；协议没有区分字段，winit pointer 状态在拖拽期间也
   保持按下。默认 `wayland_tab_drag_out="off"` 下 Esc 不产生窗口；显式开启
   `single`/`always` 时 Esc 也会按 tear-off 处理。该限制已在此记录，若需严格
   区分需要合成器扩展或输入事件旁路。
3. **`xdg_toplevel_drag_v1` 未接入**：tear-off 新窗口位置由合成器决定，不跟手。
   协议在 KWin 6+/sway 1.11+/GNOME 48+ 可用，GNOME 42/46 不支持；后续可作为
   可选增强（不阻塞 core DnD）。能力边界与跟进决定见 §7。
4. **合成器矩阵**：已在四家 headless 合成器完成完整 e2e：host Mutter 42.9
   （22 PASS）、Ubuntu 24.04 GNOME Shell 46.0（22 PASS）、Debian 12 sway 1.7
   （21 PASS，wlr virtual-pointer 注入）、Fedora 42 KWin 6.6.4
   （21 PASS，私有 `org_kde_kwin_fake_input` v6 注入）。物理输入设备/物理
   桌面与 GNOME 48+ 的 `xdg_toplevel_drag_v1` 跟手仍未测。KDE/KWin 的 IME 行
   仍为 SKIP（与 DnD 无关）。
5. **文件 DnD 与 Tab DnD 隔离**：Tab 拖拽 MIME 只服务 xterxo tab（每进程 nonce +
   每拖拽一次性 token，destination 只接受匹配活动本地 source 完整 MIME 的
   offer，Drop 绑定本地 source_drag_id 与一次性事务）；外部应用不会收到 Tab
   MIME。2026-12-25 新增外部文件拖放接收：仅当 MIME 恰为 `text/uri-list` 时
   按 64 KiB/256 项/4096 字节路径上限 fail-closed 解析本地 `file://` URI（拒绝
   HTTP/远程/畸形/NUL/query/fragment），通过独立 handler 路由到
   `drop_files_into_pane`；非目标 MIME/非法列表销毁 offer 且不触发 drop。证据：
   `scripts/e2e_wayland_native_file_drop.sh`（10 PASS/0 FAIL）与纯 Wayland
   headless Mutter。
6. **维护成本**：`third_party/winit` 是 vendored 补丁（Apache-2.0），升级 winit
   或 Slint 时需重新应用/迁移；补丁范围仅 Wayland 后端新增文件/接线，X11 路径
   不变。
7. **协议版本**：需要 compositor 提供 `wl_data_device_manager` v3（Mutter 42+、
   KWin/ sway 现代版本均提供）；v1/v2 时 bridge 返回 Unsupported 并回退旧
   Slider 拖拽/近似路径，不会接管手势。


## 7. `xdg_toplevel_drag_v1` 能力边界与跟进决定（2026-12-25 复查）

1. **协议要求**：`xdg_toplevel_drag_v1` 是 wayland-protocols staging 协议
   （当前依赖 `wayland-protocols 0.32.13` 已通过 `staging` feature 生成
   `xdg::toplevel_drag::v1` 绑定）。客户端必须在
   `wl_data_device.start_drag` **之前**用 `wl_data_source` 创建
   `xdg_toplevel_drag_manager_v1.get_xdg_toplevel_drag`，并在新
   `xdg_toplevel` map **之前**调用 `xdg_toplevel_drag_v1.attach`；拖拽期间
   由合成器像 `xdg_toplevel.move` 一样移动窗口，`dnd_drop_performed` 后按
   move 结束语义落定位置。否则 tear-off 新窗口位置只能由合成器决定。
2. **winit 当前能力（0.30.13 + 现有最小补丁）**：`third_party/winit` 的
   Wayland 补丁只为 `wl_data_device` source/destination 新增 `dnd.rs`，
   绑定了 `wl_data_device_manager` v3；`winit/src` 中没有
   `xdg_toplevel_drag_manager_v1` 的全局绑定，也没有暴露 attach-before-map
   的窗口创建钩子、raw wayland 连接/queue/seat/serial 或可转移的
   `wl_data_source`。协议 crate 里存在生成绑定并不代表 winit 绑定或使用了它。
3. **应用侧为什么不做**：应用只能拿到 winit 窗口的 raw `wl_surface`；新开
   wayland 连接无法复用 winit 的 seat/serial/surface，伪造 serial 会被合成器
   拒绝；在 map 前 attach 也必须在 winit 创建 `xdg_toplevel` 的过程中完成。
   在不改 `third_party/winit` 的约束下，应用侧无法安全实现跟手，也不做
   LD_PRELOAD/符号劫持等脆弱方案。
4. **合成器/协议探测边界**：GNOME 42/46（Mutter 46.2）不广播
   `xdg_toplevel_drag_manager_v1`；KWin 6+/sway 1.11+/GNOME 48+ 支持该
   staging 协议，但当前未对跟手做 e2e 验证。应用侧没有直接 wayland 连接，
   无法在不改 winit 的前提下做真实协议探测；因此**不打印**任何 `xdg_toplevel_drag`
   可用/已启用假日志，也不把 tear-off 描述为跟手。
5. **决定与后续**：当前 tear-off 新窗口位置由合成器决定，不跟手；
   `wayland_tab_drag_out` 行为/默认 off 与 Esc=cancelled 边界保持不变。
   若未来要做，最小改动是在 `third_party/winit` 绑定
   `xdg_toplevel_drag_manager_v1`：在 `start_tab_drag` 前创建 drag 对象，
   tear-off 新窗口 map 前 attach，并在协议 global 缺失（GNOME 42/46）时无
   副作用回退；需要 KWin 6+/sway 1.11+/GNOME 48+ 的真实 headless e2e 证据，
   不阻塞现有核心 DnD。layer-shell、绝对窗口定位、运行时窗口图标的协议边界
   见 `WAYLAND_ADAPTATION.md` §8.3。
