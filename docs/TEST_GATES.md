# 测试门禁与验证原则（TEST_GATES）

> 适用版本：v0.7.2 / v0.7.3 起的发布线。本文回答三个问题：
> 1. 门禁测试之间是什么**逻辑嵌套关系**、谁阻塞谁；
> 2. 每道门禁**具体测了什么**、能抓住哪类 bug；
> 3. 我们采用的**测试原则**，以及当前仍不覆盖的边界。
>
> 对应实现：`.github/workflows/ci.yml`、`.github/workflows/release.yml`、
> `.github/workflows/nightly.yml`，以及 `scripts/e2e_gpu_native.sh`、
> `scripts/e2e_compositor_alpha.sh`、`scripts/soak.sh`、
> `scripts/e2e_tab_tearoff.sh`、`scripts/e2e_multi_window_gpu.sh`。

## 1. 门禁的逻辑嵌套关系

测试按“离像素/用户越近，成本越高、覆盖越慢”分层；**内层契约是外层门禁的前提**，
外层门禁负责证明内层结论在真实组合路径、真实窗口和最终发布二进制上仍然成立。

```text
L0 纯逻辑/契约单测（无显示、无 GPU，快）
   app 891 + core 193 + scene/render/graphics/diagnostics + render-wgpu lib 46
        │  提供：damage/filter/color/alpha/plan/parser 的不变量
        ▼
L1 组件级渲染契约（llvmpipe/Vulkan 或硬件 GPU，无窗口）
   render-wgpu tests: gpu_text(38) / gpu_images(10+1 ignored) / gpu_color_font_env(1)
   生产路径多步 partial-vs-full：Frame → SceneBuilder → 共享 bbox filter →
   GpuImageRenderer，独立 renderer/target 作 full oracle，逐步逐字节相等
        │  提供：文字/图片/颜色/透明度/damage 在真实 GPU 后端上的像素正确性
        ▼
L2 Headless 应用 E2E（Xvfb + llvmpipe WGPU30 + 真实主循环 + Slint 合成）
   e2e_gpu_native：默认 GPU 路径 / CPU baseline / 失败回退 /
   opacity 0、0.54、0.99 矩阵 / 红色背景图 + 50% 透明度；
   稀疏 TUI 更新（首末行更新、中间静态行）+ 行级墨迹 + 精确数值断言
   e2e_tab_tearoff：X11 窗口拖出/新建窗口/PTY PID 与源内容保留
   e2e_tab_merge_back：单 Tab 的新窗口拖回原窗口合并/空源窗口关闭/PTY PID 保持
   e2e_tab_drag_preview：X11 拖出即时独立预览浮窗（不松手即可出现、跟随、动画、
   合并提示、Esc 取消、松手清理）
   e2e_tab_drop_insert_line：跨窗口拖到目标 Tab 左右半区点亮插入竖线并按 gap 插入（含光标不变成文本 I-beam）
   e2e_quake_mode：Quake 默认 super+t 开关/热键热更新立即生效、显示/最小化/恢复、隐藏态禁用恢复几何并释放热键
   e2e_multi_window_gpu：共享 WGPU30 device，关闭 B 后 A 仍继续 native 帧增长
        │  提供：真实 app/Slint/窗口事件循环下的组合正确性
        ▼
L3 合成器级 E2E（headless sway + grim，真实 Wayland 输出像素）
   e2e_compositor_alpha：opacity=1.0 在红/蓝桌面背板完全相同；
   opacity=0.54 必须按 46% 透出背板（红底 → rgb≈124,9,12；蓝底 → 7,9,129）
        │  提供：Slint 快照之外的“窗口真实合成结果”与父层/窗口 surface 透明度
        ▼
L4 发布候选门禁（同一个 commit / 同一个打包产物）
   Release workflow:
     gate-tests（同 SHA 的 workspace tests + GPU/X11 e2e）
     gate-compositor（同 SHA 的合成器透明门禁）
        │
        ▼
     build（tag==version==HEAD；签名可选；打包；校验和；记录 binary_sha）
        │
        ▼
     package-gate（下载刚构建的资产，校验 checksums 与 binary_sha：
                   打包后的 dist/xtervo-stripped 再跑 GPU e2e、合成器透明、
                   30m GPU-native soak；失败即不进入 publish）
        │
        ▼
     publish（再次校验 SHA-256，上传 GitHub Release 资产）
```

**嵌套含义：**

- **PR/push（`ci.yml`）** 的所有 job 并行，但都必须绿：
  `docs`（链接/计数/图标唯一性）→ `fmt` → `test`（22.04/24.04 core+app）→
  `render-contracts`（L0/L1）→ `gpu-xvfb`（L2）→ `compositor-alpha`（L3）→
  `linux-matrix`（4 发行版编译+core）→ `packaging-signing`。
  任何一个失败，PR 不允许合入，也不允许把同一 commit 当发布候选。
- **Release（`release.yml`）** 不是“另起一条更弱的测试”，而是**重新执行 L0–L3 +
  对最终二进制执行 L2/L3 + L4 soak**：`build` 依赖 `gate-tests` 和
  `gate-compositor`；`package-gate` 依赖 `build` 并对**将上传的产物**完整验证；
  `publish` 依赖 `build` 和 `package-gate`，且在 `publish` 内再次核对
  `SHA256SUMS` 与 `xtervo-stripped` 的 SHA-256 是否等于 `build` 记录的哈希。
  因此不存在“代码测试过了，但上传的二进制是另一份/未经测试”的路径。
- **Nightly（`nightly.yml`）** 是 L1/L2/L3 + 15m GPU soak 的定时复验，覆盖
  长时资源与更完整的 serial 运行；它不替代 PR/Release 门禁。
- **本地预检**遵循同一嵌套关系：按 `docs/TEST_GATES.md` 的复现命令执行 L0–L2
  （以及可用的 L3），证据摘要放 `docs/evidence/gates-<version>/`，原始大文件
  按 `docs/DISK_HYGIENE.md` 在对照后删除。

## 2. 每道门禁测了什么

### 2.1 L0 单元/契约测试

| 范围 | 代表用例 | 防止什么 |
|---|---|---|
| app | 891 个 bin 单测（2 ignored 为已有显式忽略项） | VT/配置/主题/渲染计划/插件/IME/剪贴板等回归 |
| app 颜色/透明度 | `theme_bg_rgb_is_not_rb_swapped_and_set_opacity_keeps_rgb`、`background_alpha_clamps_and_rounds`、`drawn_frame_applies_opacity_only_to_default_background` | `#0d1117` R/B 互换、`set_opacity` 重复打包、默认背景 alpha 错误、文字/ANSI 背景被误透明化 |
| app damage 过滤 | `disjoint_damage_filter_keeps_middle_cells_in_bounding_rect`、`shaped_damage_filter_keeps_whole_rows` | 分离脏区之间静态行被过滤掉、连字跨格被拆 |
| app 图标 | `scripts/check_settings_icons.py`（CI docs job） | 32 张设置卡片漏配/重复图标、icon 定义缺失 |
| core/scene/graphics/render/diagnostics | 193 + 13 + 12 + 46 + 18 等单测 | 终端语义、Scene/damage 映射、renderer/geometry、诊断/签名/打包脚本 |
| render-wgpu 库 | 46 单测 | atlas 页/LRU、颜色字形、image registry、headless/geometry |

### 2.2 L1 render-wgpu 组件契约（llvmpipe/Vulkan 或硬件 GPU）

- **生产路径多步 partial-vs-full**：
  `production_scene_builder_multi_step_partial_matches_full`
  （`crates/render-wgpu/tests/gpu_text.rs`）
  - 用真实 `xtervo_core::Frame` 走 `SceneBuilder::from_frame`；
  - 每步只把第 1 行与第 3 行标脏（两个不相邻 damage rect），第 2 行保持静态，
    第 4/5 行在 bbox 外；
  - 调用 **app 与测试共用的**
    `xtervo_render_wgpu::filter_scene_text_to_damage_bounds`（生产代码同源），
    断言 partial scene 的 damage 非 full、恰好两个 rect、过滤后保留第 0..=2 行
    （中间静态行不能丢）、bbox 外行不被误保留；
  - 复用 partial target/renderer 连续 8 步；每一步与**独立 renderer + 独立
    target** 的 full oracle **逐字节相等**；同时断言旧像素被改变、静态行仍有墨迹；
  - 失败信息包含 step 与 damage rects，便于定位。
- `gpu_text.rs`、`gpu_images.rs`、`gpu_color_font_env.rs` 全部在固定环境运行：
  `VK_ICD_FILENAMES=…/lvp_icd.x86_64.json`、`WGPU_BACKEND=vulkan`、
  `XTERVO_WGPU_FONT=/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf`；
  CI 断言日志出现 `adapter: … llvmpipe … backend=Vulkan`，并断言
  `gpu_color_font_env` 与多步用例未 ignored。required 字体/GPU 缺失直接失败
  （`XTERVO_TEST_STRICT_FONTS/GPU=1` 时拒绝 skip）。

### 2.3 L2 `e2e_gpu_native.sh`（Xvfb + llvmpipe WGPU30）

固定主题 `github-dark`（非对称底色 `#0d1117`）与固定字体
`JetBrains Mono`（日志断言 `JetBrainsMono` 已加载）；所有模式使用真实
`xtervo` 二进制与同一份 fixture，运行 7 个独立进程：

| 模式 | 启动条件 | 断言 |
|---|---|---|
| `cpu` | `SLINT_BACKEND=winit-software`，CPU terminal frame | 基线截图、背景 `top=#ff17110d`、行级墨迹 |
| `gpu` | **不传** `XTERVO_GPU_NATIVE`（验证默认路径）；`SLINT_WGPU_CPU=1`；`XTERVO_GPU_NATIVE_DEBUG=1` | `gpu_native_frames >= 2`（慢 runner 会合并帧，实测 3 帧）、draw_calls>0、有 `[gpu-native]` 日志、`DejaVu/ JetBrains` 字体记录、`image_quads=1`（整词匹配）、`image_uploads_total=1`、snapshot `image_uploads=1`、raw GPU target RGBA 全 alpha=255、GPU/CPU terminal 对比、静态行/动态行墨迹 |
| `fallback` | 请求 GPU 但强制软件 backend（无 WGPU 设备） | 不得出现 `[gpu-native] pane=`/`gpu_native_frames>0`；截图与 CPU baseline 完全一致 |
| `opacity0/54/99` | 请求 GPU，配置 `background_opacity=0`/`0.54`/`0.99` | `gpu_native_frames=0`、无 `[gpu-native] pane=`、snapshot top 精确为 `#00000000` / `#8a0c0907` / `#fc17110d`（Slint 预乘规则，覆盖 alpha 0/54%/99%）、终端内容非空 |
| `bgimage` | 红色 SVG 壁纸 + `background_opacity=0.5` + `background_dim=0` | `gpu_native_frames=0`；`top` 必须落在 github-dark 50% 叠红色的混色区间（r 110..170、g/b 0..40、a=255），拒绝“只剩纯红”和“完全不透” |

fixture 先打印标题/ASCII/ANSI 颜色/CJK/符号/ANSI 背景/Sixel/`IMAGE-AFTER`，
随后做 **60 轮稀疏 TUI 更新**：只改第 1 行与第 24 行，中间行保持不动，最后写入
`TOP-FINAL`/`BOTTOM-FINAL`；15s 后 snapshot。分析脚本：

- 从 GPU 日志解析实际 `target=WxH` 与窗口高度，动态计算 tabbar 高度，**不硬编码 TOP=32**；
- 全屏 diff 保留粗筛（`ratio<=5%`、`MAE<=2.0`、`ink_iou>=0.70`），但新增
  **行级墨迹断言**：静态行 `[1,2,5,7]` 的 GPU 墨迹必须在 CPU 的 50%..180% 之间，
  动态行 `[0,23]` 必须同时有墨迹（确认 fixture 已渲染到最终状态）。这样整屏
  空白/擦掉一整行不会被全局 IoU 掩盖；
- Sixel 红色像素 CPU/GPU 都必须存在且数量接近；`image_uploads` 精确匹配为 1。

### 2.4 L2 其他 GUI/X11 门禁

- **X11 Tab tear-off**（`scripts/e2e_tab_tearoff.sh`）：真实启动 Xvfb +
  xtervo，创建 2 个 tab，XTest 拖出窗口，验证窗口数变成 2、`[ui] tab tear-off`
  与 `moved tab into window` 日志、PTY shell PID 迁移前后一致、源 pane 内容保留、
  新窗口能输出。
- **X11 单 Tab 拖回合并**（`scripts/e2e_tab_merge_back.sh`）：把 Tab 拖出成新窗口后，
  再拖新窗口唯一的 Tab 回原窗口；验证源窗口关闭、窗口数回到 1、目标 tabs=2、
  PTY shell PID 不变且输出正常。
- **X11 Quake 模式**（`scripts/e2e_quake_mode.sh`）：禁用时不注册热键；config 热更新启用后
  立即 grab 默认 super+t；super+t 顶部居中显示 → 最小化隐藏（进程存活）→ 恢复；最小化
  隐藏态禁用会释放热键、取消最小化并恢复进入前几何；热更新换键 super+t→F11 后旧键不再触发。
- **X11 跨窗口插入竖线**（`scripts/e2e_tab_drop_insert_line.sh`）：拖到目标窗口 Tab 左/右半区
  点亮对应插入竖线（gap=0/1），松手按 gap 插入；拖拽悬停期间系统光标保持默认箭头
  （XFixes 像素比对），不再变形。
- **X11 拖出即时预览**（`scripts/e2e_tab_drag_preview.sh`）：指针离开源窗口立即出现
  override-redirect 预览浮窗（不等松手），缩放入场并跟随根指针；移回源窗口/ Esc
  取消时隐藏清理；悬停已有窗口切换 merge 提示并完成合并；窗口外松手 tear-off 后
  预览清理。
- **多窗口 GPU 隔离**（`scripts/e2e_multi_window_gpu.sh`）：两窗共享同一
  WGPU30 device/queue，关闭 window-2 后 `present_windows` 只剩 `[1]`，
  `present_ready/native_ready` 仍在，向 window-1 PTY 输出后 `native_frames`
  继续增长（本机验证 `8 -> 10`）。

### 2.5 L3 合成器透明门禁（`scripts/e2e_compositor_alpha.sh`）

启动 headless sway（`WLR_BACKENDS=headless`、`WLR_RENDERER=pixman`、`sway --unsupported-gpu`），
用 `swaymsg output HEADLESS-1 bg <color> solid_color` 设置两个已知背板色
（纯红 `#ff0000`、纯蓝 `#0000ff`），用 `grim -g` 抓取真实输出像素；启动
xtervo（`SLINT_BACKEND=winit-skia`、`XTERVO_CPU=1`，使用 CPU terminal frame），
把窗口浮动到固定几何，在窗口内部空背景点采样：

- `opacity=1.0`：红/蓝背板下同一采样点必须一致（本机 `(13,17,23)`，差值 0）；
- `opacity=0.54`：红底采样点必须偏红且不再是主题色（本机 `(124,9,12)`），
  蓝底必须偏蓝（本机 `(7,9,129)`），两者 L1 差 ≥120；
- 同时确认背板像素本身确实是红/蓝（防止 compositor 没画背景导致假绿）。

该测试覆盖了“Slint 内部 snapshot alpha 正确但真实窗口 surface/父层仍不透明”的盲区。

### 2.6 L4 GPU soak 严格门禁（`scripts/soak.sh`）

- 修复后端选择：`XTERVO_GPU=1`、`XTERVO_GPU_NATIVE=1` 或
  `SOAK_EXPECT_BACKEND=gpu-native` 时不再强制 `SLINT_BACKEND=winit-software`；
- soak 启动带 `XTERVO_DIAG_SOCKET/TOKEN`，采样器定期调用 diagnostics `snapshot`，
  写出 `gpu-probe-*.json`（含 `native_ready`、`present_ready`、`native_frames`、
  `present_frames`）；
- `SOAK_EXPECT_BACKEND=gpu-native` 时硬断言：
  - `app.log` 存在 `[gpu-native]` adapter/backend 初始化日志（记录 adapter/backend/device_type）；
  - 至少获得有效 probe，且同时 `native_ready && present_ready`；
  - `native_frames` 最大值 >0 且末次 probe 严格大于首次（持续增长，非 CPU 回退）；
  - app.log 存在 `[gpu-native] pane=` 帧日志；
  - 说明：`present_frames` 是 stage0 CPU 纹理上传计数；GPU-native 直接 WGPU30 合成时可为 0，因此只记录不作为失败条件；
- 资源/场景门槛沿用现有：存活、fatal/OOM、RSS/PSS/线程/FD、22 Tab、3 分屏、
  Settings/搜索/复制/resize 覆盖；`SOAK_STRICT=1` 把线程/FD 增长升级为硬失败；
- 报告写入 adapter/backend/device_type、各 probe 的 `native_frames`/`present_frames`、
  二进制 SHA-256、commit、时长与证据路径。

### 2.7 L4 Release workflow 嵌套

`release.yml` 的 job 依赖：

```text
gate-tests ───────┐
gate-compositor ──┼─> build ─> package-gate ─> publish
```

- `gate-tests`：tag==version==HEAD；`cargo test --workspace --locked -- --test-threads=1`；
  构建 debug helper；跑 `e2e_gpu_native.sh`、`e2e_tab_tearoff.sh`、
  `e2e_multi_window_gpu.sh`（固定 llvmpipe/Mesa/字体环境）。
- `gate-compositor`：同 SHA 构建 debug 二进制并跑 `e2e_compositor_alpha.sh`。
- `build`：可选 GPG 签名、`scripts/package.sh dist`、校验和、
  `sha256sum xtervo-stripped` 输出为 job output；上传 workflow artifact
  `release-assets`；**不再直接上传 GitHub Release**。
- `package-gate`：下载 `release-assets`；校验 `SHA256SUMS` 和
  `xtervo-stripped` SHA-256 与 build 输出一致；对 **打包后的 stripped 二进制**
  跑 `e2e_gpu_native.sh`、`e2e_compositor_alpha.sh`；再用该二进制跑
  `30m` `SOAK_EXPECT_BACKEND=gpu-native SOAK_STRICT=1` GPU soak；上传 gate 证据。
- `publish`：`needs: [build, package-gate]`；再次校验 checksums 和二进制 SHA，
  才上传 release assets（tar.gz/deb/stripped/SHA256SUMS[/asc]）。

### 2.8 Nightly

`nightly.yml` 每日 18:00 UTC（Asia/Shanghai 02:00）与手动触发：
serial `render-wgpu` 全量测试（含 adapter 断言）+ GPU e2e + 多窗口 GPU +
合成器透明 + release 二进制 15m `SOAK_EXPECT_BACKEND=gpu-native SOAK_STRICT=1`。
真实硬件 GPU 矩阵、物理 Wayland/IME 桌面与更长 24h/72h soak 仍需在硬件机/手工
验收（见 §5）。

## 3. 测试原则

1. **No silent skip（必需前置条件缺失必须红）**：CI 校验字体文件、Vulkan ICD、
   测试必需资产；关键颜色/GPU 回归测试在严格模式（`XTERVO_TEST_STRICT_FONTS/GPU=1`）
   下缺字体/缺 adapter 必须 panic，不允许 `else return` 显示绿色。仅明确列名的
   可选环境测试可跳过并在日志说明。
2. **Partial == Full（同后端零容差）**：任何 damage/滚动/overlay 优化都必须能在
   同一 adapter、同一字体、同一 target 序列下，与独立 full oracle 逐字节一致；
   跨后端 CPU/GPU 才使用容差粗筛，且粗筛必须配合局部结构断言（行级墨迹、固定像素、
   图片上传计数），不能只依赖整屏 IoU。
3. **测试生产路径，不测试复制品**：damage 过滤逻辑抽到
   `xtervo_render_wgpu::filter_scene_text_to_damage_bounds`，app 与 GPU 测试调用
   同一函数；e2e 运行真实 `xtervo` 主循环与真实窗口，不用 stub 替代。
4. **非对称默认值原则**：颜色用非对称 `#0d1117`（防止 R/B 互换被灰度掩盖）；
   透明度用 0/0.54/0.99/1 + 背景图混合；布局/尺寸从运行日志读取，不硬编码
   32px tabbar 或默认主题。
5. **测试真实失败模式**：分离脏区+静态中间行、稀疏 TUI 更新、默认启动（不强制
   环境变量）、opacity 回退、真实合成器双背板、打包后二进制、后端探针——每项都
   对应曾经发生或评审发现的真实风险。
6. **先失败后修复**：每个 bug 先补能在旧实现/旧行为上失败的回归测试（单测/GPU
   差分/e2e/负向断言），修复后再变绿；负向验证（例如人为擦掉一行/强制旧过滤应失败）
   属于门禁验收的一部分。
7. **精确断言而非宽松子串**：`image_quads=1` 用整词边界匹配；图片上传总数精确
   等于 1；opacity 预乘颜色给出精确十六进制 key；R/B 断言同时检查 CPU/GPU 两个
   独立来源，避免共同错误互相掩盖。
8. **同一产物验证（Artifact is the tested thing）**：发布门禁验证的不是源码构建的
   另一个二进制，而是从 build job 传下来的 `dist/xtervo-stripped`；校验和与
   SHA-256 跨 job 比对；publish 还要再校验一次。
9. **Soak 必须证明后端**：不能只看 PASS；必须有 adapter/backend 日志 + 连续
   diagnostics `native_frames` 增长且无 CPU 回退；软件 soak 与 GPU soak 分开标记。
10. **证据可复核**：每个门禁输出 SHA/commit/adapter/font/diff/行级墨迹/探针/
    soak 报告；长期结论写入 `docs/evidence/`，原始大产物按 `docs/DISK_HYGIENE.md`
    对照完即删。
11. **确定性基线**：CI 固定 Mesa/lavapipe ICD、字体、scale=1、serial 测试线程数；
    测试不依赖真实网络/用户显示 :1/系统主题。
12. **磁盘卫生**：每次实验前 `scripts/disk_hygiene.sh begin <name>`，对照产物放
    `.logs/exp-<name>`，完成后 `finish`；CI 无状态，不受本机缓存影响。

## 4. 事故 bug ↔ 门禁映射

| 历史事故/风险 | 直接失败的测试 |
|---|---|
| 分离脏区清屏擦掉之间静态行文字 | app `disjoint_damage_filter_keeps_middle_cells_in_bounding_rect`；GPU `production_scene_builder_multi_step_partial_matches_full`（保留行断言 + partial/full 字节相等）；e2e `static_row[1..7]` 墨迹 + 60 轮稀疏更新 |
| `theme_bg_rgb()` R/B 互换（`#0d1117`→`#17110d`） | app 颜色单测；e2e CPU/GPU `top=#ff17110d`；opacity 精确 key |
| `set_opacity()` 重复打包 | app `theme_bg_rgb_is_not_rb_swapped_and_set_opacity_keeps_rgb` |
| `background_opacity` 在 GPU-native 被忽略 | e2e `opacity0/54/99`（`gpu_native_frames=0` + 精确预乘 top）；合成器 alpha 门禁 |
| Slint 父层挡住透明（内部 snapshot 有 alpha 但窗口不透明） | 合成器双背板像素断言（红/蓝背板差值 ≥120） |
| 背景图透明混合错误/只剩纯红 | e2e `bgimage` 混色区间（拒绝纯红/纯主题色） |
| 默认 GPU-native 开关回退被强制 `XTERVO_GPU_NATIVE=1` 掩盖 | e2e `gpu` 模式不传该变量，仍要求 native 帧/日志/图像 |
| 图片 Sixel 被重复上传或缺失（子串 `image_quads=10` 误匹配） | e2e 整词匹配 + `image_uploads=1` 精确计数 + 红色像素 |
| soak 在软件回退下假 PASS | `SOAK_EXPECT_BACKEND=gpu-native` + adapter 日志 + 探针 native_frames 增长 |
| 设置图标重复/漏配 | `scripts/check_settings_icons.py`（CI docs job） |

## 5. 当前本地验证结果（候选 v0.7.3（代码同 72ced19，基于 v0.7.2 修复），2026-12-17）

环境：Linux x86_64；llvmpipe Vulkan（`/usr/share/vulkan/icd.d/lvp_icd.x86_64.json`）；
JetBrains Mono / DejaVu / Noto CJK 字体；本机沙箱无硬件 GPU 设备透传。

- `scripts/check_settings_icons.py`：PASS（32 张卡片图标显式且唯一；46 enum 定义齐全）
- `python3 scripts/check_doc_links.py`：broken=0；`check_docs_counts.py`：PASS
- `cargo fmt --all -- --check`：PASS
- `cargo test --workspace --locked --offline -- --test-threads=1`：全绿
  （app **897 passed / 2 ignored**；core 193；render-wgpu lib 46；
  gpu_color_font_env 1；gpu_images 10 + 1 ignored；gpu_text 38；scene 13+12；
  graphics/render/diagnostics 等其余套件均 0 failed）
- `e2e_gpu_native.sh`（llvmpipe）：**PASS**
  - 默认 GPU 路径 `native_frames=29`、`draw_calls=112`、`image_uploads=1`、
    固定字体 JetBrainsMono、raw target alpha 全 255；
  - CPU/GPU terminal diff：ratio 4.6270%、MAE 0.456、ink_iou 0.997；
  - 静态行墨迹 CPU/GPU：row1 1635/1557、row2 2513/2474、row5 4437/4437、row7 654/636；
    动态行 0/23 均存在；
  - opacity0/54/99 精确 top key 通过；bgimage 混色 `#ff0c0986` 通过；
  - fallback 与 CPU snapshot 完全一致（differing=0）。
- `e2e_tab_tearoff.sh`：PASS（window count=2，shell PID 前后一致，源内容保留）
- `e2e_tab_merge_back.sh`：PASS（单 Tab 拖回合并，window count=1，tabs=2，shell PID 不变）
- `e2e_tab_drag_preview.sh`：PASS（预览窗在源窗口外出现/跟随/缩放 188→254px、移回隐藏、
  Esc 取消、merge 提示合并、tear-off 新建窗口后清理）
- `e2e_tab_drop_insert_line.sh`：PASS（gap=1/gap=0 竖线点亮与按位置插入、拖拽期间光标图像不变）
- `e2e_quake_mode.sh`：PASS（默认 super+t；禁用不占键、热更新启用/换键立即生效、显示/隐藏/恢复、禁用恢复原几何并释放热键）
- `e2e_multi_window_gpu.sh`：PASS（present_windows [1,2]→[1]，native_frames 8→10）
- `e2e_compositor_alpha.sh`（容器 headless sway/grim）：PASS
  - opaque red/blue 均 `(13,17,23)` diff=0；alpha=0.54 red `(124,9,12)` / blue `(7,9,129)` diff=234
- `soak.sh` 2m GPU-native 严格模式（llvmpipe，debug 二进制）：**PASS**（124s）
  - adapter=`llvmpipe (LLVM 15.0.7, 256 bits)` backend=Vulkan device_type=Cpu；
  - diagnostics probes=3，`native_frames=[5, 1337, 2430]` 持续增长，无 CPU 回退；
    `present_frames=[0, 0, 0]`（GPU-native 直接 WGPU30 合成，stage0 不参与，已记录）；
  - 22 Tab、3 分屏、Settings 4/24、搜索 7、复制 12、resize 18/18；fatal=0；
    线程 170→170、FD 121→121、RSS 787.4→819.2 MiB（短跑 WARN，启发式阈值）；
  - release workflow 将在上传前对打包产物跑 30m GPU-native soak。
- 证据归档：`docs/evidence/gates-v0.7.3/README.md`（测试结果摘要、e2e diff/行级墨迹、
  soak report/summary、合成器采样结果；大截图/PPM 按磁盘卫生规范不入库）。
- 官方 Release 门禁（2026-12-17，run
  <https://github.com/HeyTycho/xtervo/actions/runs/49979149268>）：`gate-tests` /
  `gate-compositor` / `build` / `package-gate`（打包二进制 GPU e2e + 合成器透明 +
  30m 严格 GPU-native soak）/ `publish` 全部通过；v0.7.3 资产已发布并校验安装
  （commit `6b9ef29aada4`，sha256 `968fb752...`）。
- 硬件桌面/真实 RTX 4060：本沙箱无法透传 GPU 设备（Nvidia Vulkan 初始化失败），
  真实硬件桌面矩阵按既有流程在宿主/自托管 runner 手工验收；GPU 路径逻辑已在
  llvmpipe Vulkan 上验证，且同一套门禁可在持有 GPU 的环境直接运行
  （见 §6 的 `XTERVO_E2E_FORCE_CPU_ADAPTER=0` 用法）。

## 6. 本地复现命令

```bash
# 磁盘隔离，实验后清理
scripts/disk_hygiene.sh begin gates

export VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json
export WGPU_BACKEND=vulkan SLINT_SCALE_FACTOR=1 SLINT_WGPU_CPU=1
export XTERVO_WGPU_FONT=/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf
export XTERVO_TEST_STRICT_FONTS=1 XTERVO_TEST_STRICT_GPU=1

python3 scripts/check_doc_links.py
python3 scripts/check_docs_counts.py
python3 scripts/check_settings_icons.py
cargo fmt --all -- --check
cargo test --workspace --locked -- --test-threads=1

cargo build --locked -p xtervo-app --bin xtervo --bin xwin --bin xclick --bin xkey
export XTERVO_BIN="$PWD/target/debug/xtervo"
export XTERVO_INSTANCE_DIR="$PWD/.logs/exp-gates/inst"
install -d -m 700 "$XTERVO_INSTANCE_DIR"
export XTERVO_GPU_NATIVE_OUT="$PWD/.logs/exp-gates/gpu-e2e"
DISPLAY_NUM=:77 ./scripts/e2e_gpu_native.sh
E2E_DISPLAY=:290 E2E_OUT="$PWD/.logs/exp-gates/x11" ./scripts/e2e_tab_tearoff.sh
E2E_DISPLAY=:153 E2E_OUT="$PWD/.logs/exp-gates/mw" ./scripts/e2e_multi_window_gpu.sh
# compositor-alpha 需要 sway/grim/dbus-run-session；本机可用容器镜像：
# docker run --rm --security-opt seccomp=unconfined -w /w -v "$PWD:/w" \
#   xtervo-ime-sway:latest env XTERVO_BIN=/w/target/debug/xtervo ...
ALPHA_E2E_OUT="$PWD/.logs/exp-gates/alpha" ./scripts/e2e_compositor_alpha.sh

env -u SLINT_BACKEND -u XTERVO_CPU \
  XTERVO_GPU=1 XTERVO_GPU_NATIVE=1 SOAK_EXPECT_BACKEND=gpu-native SOAK_STRICT=1 \
  SOAK_DISPLAY=:143 SOAK_OUT="$PWD/.logs/exp-gates/soak" DURATION=2m \
  BIN="$PWD/target/debug/xtervo" \
  SOAK_XWIN="$PWD/target/debug/xwin" SOAK_XCLICK="$PWD/target/debug/xclick" \
  SOAK_XKEY="$PWD/target/debug/xkey" ./scripts/soak.sh

# 真实硬件 GPU：去掉 SLINT_WGPU_CPU=1，使用真实 ICD，并设置：
# XTERVO_E2E_FORCE_CPU_ADAPTER=0 VK_ICD_FILENAMES=/path/to/<vendor>_icd.json

scripts/disk_hygiene.sh finish gates
```

## 7. 已知边界（诚实声明）

- **硬件 GPU/桌面矩阵**：GitHub runner 与当前沙箱只有 lavapipe；真实
  NVIDIA/AMD/Intel、Wayland 物理输出、IME/剪贴板管理器组合仍需在自托管硬件机
  按 `scripts/verify_gpu_host.sh`、`e2e_wayland_*`、`e2e_compositor_alpha.sh`
  手工验收；发布 notes 需记录候选 commit/资产 SHA。
- **长时 soak**：Release gate 已含 30m GPU-native soak，Nightly 15m，PR/本地 2m；
  不覆盖 24h/72h、设备热插拔/驱动重置后的长期恢复。
- **设备丢失/恢复注入**：目前有失败回退路径测试（启动时无 WGPU 设备），尚未在
  CI 中注入运行中 device loss；列入后续 nightly/manual 清单。
- **同进程 opacity 热切换（1→0.54→1）**：单元测试覆盖 `Renderer::set_opacity`
  与 GPU plan/invalidate；合成器/E2E 目前覆盖不同启动配置，热切换 e2e 待补。
- **跨后端全屏阈值**：当前 CPU/GPU 粗筛保持 5%/MAE2/IoU0.7（来自 llvmpipe 基线），
  靠行级墨迹和精确点断言防漏；不同硬件抗锯齿差异需要独立基线（未伪造更紧阈值）。
- **字体依赖**：CI 固定并校验 JetBrains Mono/DejaVu/Noto；本机缺少字体会让
  required 测试变红（这是设计目标，不是 flaky）。
