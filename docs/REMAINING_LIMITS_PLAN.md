# 剩余已知限制落地计划

更新时间：2026-12-14（shaping Slice D / scrollback v3 收口）
范围：原 README「已知限制」中的 7 条。设置控件级焦点、多页 atlas、滚动恢复
v3（opt-in）已完成；跨窗口 X11 已完成；Wayland 原生 Tab 跨窗口 DnD 已通过
`third_party/winit` 最小补丁实现（见 `docs/WAYLAND_DND_DECISION.md`）；shaping Slice A/B/C/D 已实现（COLR v0/v1 与
有界 SVG 子集；shaping 默认关闭，SVG/COLR v1 剩余边界见
`docs/FONT_FALLBACK.md`）；IME 矩阵已完成 Ubuntu KVM Wayland fcitx5/ibus 与 Debian X11
行（RIME/KDE/sway/真实会话待测）；本地发布打包/容器验收/签名验签/Flatpak
元数据与本地 Docker 构建/运行已完成（账号发布、真实签名 key、Flathub 发布仍缺）。
Codex 审核项（重连 timer/稳定清零/复用 pane/Profile 保存/启动补帧/图片纹理并集）已收口，不在此表。

## 顺序

1. ~~设置控件级焦点~~（已完成）
2. ~~滚动历史/屏幕恢复~~（已完成，session v3 opt-in）
3. 连字/shaping + COLR/SVG（A/B/C/D 已完成；剩余边界见 `docs/FONT_FALLBACK.md`）
4. ~~多页 atlas~~（已完成，默认 4 页 texture array）
5. 跨窗口 Tab（L，X11 DnD；Wayland 上游）
6. IME 矩阵（验证，需真机）
7. 打包发布/签名/自动更新/Flatpak（M/L，部分需账号/密钥）

## 1. 设置控件级焦点

- 状态：**已完成**。49 条 catalog 带 token，搜索聚焦真实控件或滚动/高亮行/卡片；
  Tab 链、焦点环、动态列表回退均已实现并单测。
- 原方案记录（已完成）：
- 方案：
  - `SettingsHit` 增加 `control: &'static str`；catalog 48 条逐条映射。
  - `SettingField`/`SettingRow` 增加 `focus-token`/`focus-token` 高亮与 `focus()`；
    TextInput/Stepper/Segmented 用 `focus-token` 变化触发 focus。
  - `settings-open-result` 设置 `settings-control-focus`；Slint 按 token 聚焦并
    滚到该行（`absolute-y` 回传或每张卡内 `Flickable.viewport-y`）。
  - Tab/Shift+Tab 在可见控件间循环；Esc 回搜索/关闭。
- 验收：e2e 搜索 “cursor color” → 聚焦颜色输入；Tab 循环不进入隐藏控件；
  中英文结果都落到同一控件。

## 2. 滚动历史/屏幕恢复

- 现状：session v2 只存布局/几何/标题/cwd/Profile/pinned；不存 scrollback/屏幕。
- 方案：
  - core 增加 `Term::snapshot_lines(limit)` / `restore_lines(&[LineSnapshot])`，
    只导出可见属性（文本、样式、宽字符），不导出图片/超链接位置。
  - session v3 每 Tab 存有界 scrollback（默认 ≤2000 行/窗格，受内存预算限制）；
    `.bak` 兼容 v2。
  - 恢复时在 shell 启动前灌入历史（不经 PTY），再接真实输出；进程不恢复。
  - 上限/裁剪策略写进文档；损坏快照跳过该 Tab 历史而不是整份失败。
- 验收：单测 roundtrip；e2e 输出 100 行 → 关闭 → 重启 → 能滚回；
  session 文件尺寸/恢复耗时门禁；2m soak。

## 3. 连字/shaping + COLR/SVG

- 状态：**已完成 A/B/C/D**（GPU/CPU shaping 默认关闭；COLR v0/v1 与有界 SVG
  子集已落地，CPU/GPU 共用 `render-wgpu::color` 光栅器；SVG `<text>`/内嵌位图、
  COLR v1 负半径径向渐变/可变轴实例及混合单帧验收/15m soak 仍未覆盖）。
- 原现状：fontdue 逐字形，无 shaping；COLR/SVG 回落单色/占位。
- 方案：
  - `rustybuzz` 做 run shaping，按 cell 宽度处理 ligature（默认关，字体支持才开）。
  - `swash` 或 `skrifa` 读 COLR v0/v1；SVG 走 `resvg` 预栅格化进 glyph atlas。
  - 新增渲染缓存 key（run text + font + size + features），避免每帧 shape。
- 验收：Fira Code `->`/`=>` 连字截图；CJK/emoji 宽度不回归；关闭开关零行为变化；
  e2e_image_display/render_damage + 2m soak。

## 4. 多页 atlas

- 现状：单张 `ATLAS_W` 纹理，满时 reset 重试；单帧超量回退 CPU。
- 方案：
  - `xtermo-render-wgpu` 的 atlas 改为 `texture_2d_array`（2–4 页），glyph 记录
    page+uv；shader 用 `textureSample` 数组；batch 按页拆 draw call。
  - 页满才 reset；统计 `atlas_pages/evictions`；保留单页快路径。
- 验收：CJK+italic+多字号混合帧不触发 CPU 回退；GPU snapshot 像素对比；
  显存上限门禁；e2e_gpu_native + 2m soak。

## 5. 跨窗口 Tab

- 已完成：`Move Tab to New Window`（命令面板/右键/`Ctrl+Alt+Shift+N`）迁移
  Tab + 分屏树 + PTY/runtime；PaneId 是进程级全局 id，迁移不重映射。X11
  拖出 tear-off、拖入已有窗口均已实现，目标已有 Tab 保留；迁移前校验目标
  窗口、leaf runtime、同 id/pending reconnect/关闭确认。
- 已完成（2026-12-15）：原生 Wayland 跨窗口 Tab DnD 通过 vendored
  `third_party/winit`（0.30.13）最小补丁实现 `wl_data_device` source +
  destination；未改 Slint；默认 `wayland_native_tab_drag = true`，同进程
  窗口间 drop 复用 Move Tab 事务（PTY 不重启）。`wayland_tab_drag_out =
  "off"（默认）| "single" | "always"` 控制拖出所有窗口释放是否 tear-off。
- 边界：仅同进程 Tab 迁移；Esc 取消与拖出窗口外释放都收到
  `wl_data_source.cancelled`（默认 off 下安全，显式 tear-off 模式会按
  tear-off 处理）；`xdg_toplevel_drag_v1` 跟手未接（新窗口位置由合成器
  决定）；GNOME 42/46 不支持该协议。完整证据与合成器矩阵见
  [`WAYLAND_DND_DECISION.md`](WAYLAND_DND_DECISION.md)。
- 验证：`scripts/e2e_wayland_native_tab_dnd.sh`（headless Mutter）
  22 PASS 覆盖跨窗口 drop、roundtrip 同窗口、tear-off、默认 off 与关闭开关；GNOME 46 headless 同脚本 22 PASS，sway 1.7 / KWin 6.6.4 headless 各 21 PASS（证据 docs/evidence/dnd-matrix-2026-12-15）
  回退；`scripts/e2e_wayland_tab_drag_out.sh`（显式关 native）4 PASS 覆盖
  旧近似；X11 `e2e_tab_tearoff` PASS；`e2e_tab_pin_drag` 回归同窗口排序。
- X11 装饰 frame 精确命中仍是 P2（与 Wayland 路径无关）。

## 6. IME 矩阵

- 需真机：GNOME/KDE/sway + fcitx5/ibus + pinyin/RIME；记录
  preedit/commit/disabled、候选窗位置、Ctrl/Alt 不吞键。
- 无代码改动前，不用 Xvfb/XIM 宣称验收。

## 7. 打包发布

- 已有 tar.gz/.deb/AppImage 脚本、AUR/Homebrew 文件；GPG 分离签名与
  `install-release.sh` 固定公钥验签已实现（默认未启用，需维护者 key）。
- 2026-12-14 本地已验证（不发布、不联网下载 release 产物、无维护者账号/密钥）：
  - `scripts/package.sh` 从当前树生成 tar.gz/.deb/`SHA256SUMS`，tar/.deb 内容、
    `Depends` 与可复现性回归通过；
  - AppImage：`packaging/appimage/build-appimage.sh` 固定 appimagetool 1.9.1 +
    type2 runtime 20251108（SHA-256 校验），按 tarball
    `SOURCE_DATE_EPOCH` 固定 AppDir mtime，二次构建逐字节一致；Ubuntu 22.04
    干净容器（`--network none`）无 FUSE 运行 + Xvfb 首帧退出 GUI smoke 通过；
  - tar.gz/.deb 在干净 Ubuntu 22.04 容器完成安装 → 升级（9.9.9 测试夹具）→
    回滚/降级 → 卸载，配置保留；tar 默认 `~/.local` 与自定义 prefix、GUI
    smoke 通过；
  - `install-release.sh` 用本地 fake curl/release 目录离线验证安装 → 升级 →
    `--rollback` → 二次回滚 → `--uninstall`（纯系统 PATH、不联网）、第二 prefix
    （`XTERVO_PREFIX`/`--prefix`）与坏校验和拒绝安装；
  - Flatpak 增加 `io.github.HeyTycho.Xtervo.metainfo.xml`，通过
    `appstreamcli validate --no-net`（AppStream 0.15.2）、desktop 与 YAML
    交叉校验；
  - Flatpak 本地 Docker 构建/运行验证（`scripts/test_flatpak_build.sh` +
    `packaging/docker/Dockerfile.flatpak-builder`，Fedora 41 容器，不装宿主包）：
    安装 `org.freedesktop.Platform/Sdk/rust-stable 25.08`，生成并提交 424 KiB
    `cargo-sources.json`（pinned `flatpak-cargo-generator.py`，重生成逐字节一致），
    固定 Skia 预编译 archive source；`flatpak-builder --repo=...` 完整编译约
    3m12s，本地 repo 安装后 `flatpak run --user --command=xtervo ... --version`
    输出 `xtervo 0.6.1`、`--help` 与 `/app` 安装树检查通过，desktop/AppStream
    校验通过；Xvfb 首帧 GUI smoke 在不配置 `font_family` 的默认字体下通过
    （winit-software；已补 Freedesktop `/usr/share/fonts/dejavu/...` 路径）；
    产物/缓存全部留在 `target/flatpak-build/`；
  - 新增可复现冒烟 `scripts/test_release_local.sh`（默认完整运行 85 项检查；跳过打包时 84 项）与干净容器镜像
    `packaging/docker/Dockerfile.packaging-smoke`；`test_packaging.sh` /
    `test_release_signing.sh` 回归通过；
  - 确认 dist/target/AppImage/.deb/tar.gz 未被 git 跟踪；`cargo-sources.json`
    作为 Flatpak 必需的 source metadata 已提交（424 KiB）。
- 待做（需要账号/密钥/网络/工具或真实环境）：
  - AppImage 上传 release + 纳入 `SHA256SUMS`/签名顺序；AUR/Homebrew 实际发布
    （账号）。
  - 发布签名落地：生成真实 key、配置 `XTERVO_GPG_PRIVATE_KEY` secret、发布
    公钥/指纹，并把签名设为 release 常规步骤（见 `docs/RELEASING.md` §4.6）。
  - 自动更新：检查 release → 下载 → 验签 → 调 install.sh --rollback 路径。
  - Flatpak：本地 `flatpak-builder` 构建、安装 repo、`--version`、宿主 shell
    （`flatpak-spawn --host`）、`XTERVO_FLATPAK_SANDBOX_SHELL=1` 回退、`FLATPAK_ID`
    app_id、默认字体 Xvfb GUI smoke 与 `.flatpak` bundle 安装已验证；仍未提交
    Flathub、无 release CI/自托管 `.flatpakrepo`。待测：Flatpak 下真实桌面
    Wayland/GPU/IME/SSH/Vault/Serial 环境验收。Snap/APT 仓库后置。不能对外宣称
    已上架 Flathub。
- 验收：干净容器安装/升级/回滚已本地验证；真实 release 上传/下载与签名失败
  拒绝安装仍需在配置维护者账号/密钥后按 `docs/RELEASING.md` 补测；文档已同步
  `packaging/README.md` 与 `packaging/flatpak/README.md`。

---

## 8. 2026-12-25 后续批次（白天调研；**18:00 后执行**）

现状：`main` `a535520` 已完成死代码清理、GPU-native 非不透明默认背景、
SVG 内嵌位图、会话恢复可选重连远端 Profile；2m/15m soak PASS，RTX 5080
X11 透明度矩阵与 render-wgpu/app/core 测试已记录（app 仅 1 个既有
宿主 `~/.ssh/config` 相关环境失败）。剩余可开发限制按下表拆分；按
`AGENTS.md` 工作时间规则，**本批次不在白天开工，2026-12-25 18:00 后执行**。
每条在独立 worktree 开发，主进程统一审查合并；触及渲染/循环必须 2m+15m soak。

| # | 工作流 | 代码落点 | 验收 / 门禁 | 外部条件 |
|---|---|---|---|---|
| 1 | 原生 Wayland 剪贴板 / PRIMARY | `third_party/winit` `wl_data_device`：跟踪 serial、set_selection/data_source、Selection offer 与有界 pipe 读取；`crates/app` 剪贴板抽象优先原生 Wayland，失败回退 XWayland/arboard；图片/PRIMARY 能力分级 | 纯 Wayland（`DISPLAY` 未设）与 XWayland 文本复制/粘贴互测；GTK Wayland 外部客户端互测；X11 回归；2m soak | GNOME ext-data-control 不存在，必须走普通 data_device |
| 2 | 原生 Wayland 文件拖放 | `third_party/winit` DnD bridge 接收 `text/uri-list`（仅数据 offer、URL 解析/大小上限/拒绝外链文件）；`wayland_dnd` 路由到现有 `drop_files_into_pane` / hover 预览；X11 路径不动 | 单元：URI 列表解码/拒绝畸形/越界；e2e：外部 Wayland source 或 headless 注入 -> 路径插入 PTY；只读 pane 忽略；X11 `xdrop` 回归 | 复用现有 headless Mutter 注入工具；合成器不支持 file DnD 时明确 no-op |
| 3 | 2026-12-24 真机问题修复 | GPU-native 分数缩放 target 宽度按逻辑 grid/scale 对齐（840 vs 810）；Sixel/IIP 在 Scene 中乘 scale_factor；GPU 选择非显示 GPU/无匹配`WGPU_ADAPTER_NAME` 改为可捕获失败并 CPU/Skia 回退，不 panic | 新单测 + 150%/100% 快照对比；错误 adapter 启动回退测试；e2e_gpu_native；15m soak | 混合 GPU Wayland 需区分「显示 GPU 与所选 GPU」；不可静默用错 GPU |
| 4 | SVG/COLR 边缘补全 | `<text>`：受控字体库 + 有界文本预算；COLR v1 负半径按规范在 r=0 截断；可变轴实例（或明确 unsupported 文档）；GPU sbix JPEG/TIFF 评估 | fixture/像素单测；畸形/超限/资源滥用 fail-closed；现有 color/SVG 测试不回归 | 不引入系统字体扫描和外部网络资源；`<text>` 需先确认 resvg/usvg text 特性离线可用 |
| 5 | 会话健壮性 | `restore_scrollback` 增加周期/异常崩溃前有界 autosave（默认关、预算沿用 v3 上限）；损坏/ENOSPC/权限失败日志与回退；会话明文/加密权衡（Vault 口令不可在启动前阻塞，先做可选加密方案调研） | 单测 roundtrip/预算/失败注入；e2e 崩溃 marker 后恢复；2m soak；不得改现有阈值 | 加密若需新密钥体系，先给方案不硬上 |
| 6 | 发布/分发代码 | 自动更新：`--check-update`/设置入口，复用 release GPG 验签与 `install-release.sh` 安全路径，离线 fake release 测试；本地崩溃报告 bundle（panic 落盘、下次启动提示/`diag` 读取，不上传）；Snap manifest；APT 仓库生成脚本（`apt-ftparchive`/gpg） | 离线 fake release 升级/验签失败拒绝；panic 报告单测；脚本本地容器/目录测试；不执行真实发布 | 真实上传/发布 Flathub/AUR/Homebrew/AppImage 与签名 key 仍需账号/密钥/CI，代码与文档就绪不冒称已发布 |
| 7 | Wayland 平台边界 | portal `GlobalShortcuts` 探测与可用时 Quake 注册（GNOME 46 无 portal 时明确 disabled，不假注册）；`xdg_toplevel_drag_v1` 协议能力探测/可用时接入调研；layer-shell/绝对窗口定位/窗口图标记录为协议边界 | mock D-Bus/能力矩阵单测；GNOME46 行为不回归；有协议环境 e2e（若可得） | GNOME 46 不提供 GlobalShortcuts/layer-shell/xdg_toplevel_drag_v1；不得用 XWayland 假阳性 |
| 8 | 真机 IME 矩阵复测 | 当前宿主 GNOME 46 Wayland + fcitx5（已运行）；pinyin/RIME/ibus、候选窗位置、Ctrl/Alt 不吞键、Caps/Num Lock、焦点切换；更新 `docs/IME_MATRIX.md` | 真实与隔离会话证据；不以 Xvfb/XIM 代替 | 物理键盘焦点边界/多合成器仍需用户实机确认 |
| 9 | GPU 字形光栅化评估 | 先用现有 GPU-native 统计/profile 测 CPU glyph raster 占比；评估 Skia/Swash GPU 字形或持久纹理收益；若收益明确再做小切片，禁止每帧新 buffer/整屏重绘掩盖 | 基准前后同机对照（damage/full/内存）；无明确收益则只留结论 | 大改渲染需独立分支与 15m soak；不默认破坏 CPU/软件回退 |

执行顺序建议：3 -> 1 -> 2 -> 4 -> 5 -> 6 -> 7（8 可与测试并行，9 先测量再决定）；
每项完成更新 README / FEATURE_MATRIX / 证据并按仓库流程提交、合并、推送远端。

### 2026-12-25 执行结果（用户确认“现在可以开始”后）

- 已完成并合并到 `main`：
  - Wayland 原生剪贴板/PRIMARY（`fdc5d08`，wl_data_device + primary selection；纯
    Wayland headless e2e 12 PASS/0 FAIL）；外部 `text/uri-list` 文件拖放
    （`c458426`，e2e 10 PASS/0 FAIL；拒绝 HTTP/畸形/非目标 MIME）。
  - 渲染修复（`cb7f85f`）：150% GPU-native target 810x456、Sixel 96x9、无效
    WGPU_ADAPTER_NAME 清除回退、混合 GPU 非显示适配器检测后 CPU/Skia 回退、不 panic。
  - SVG/COLR 边缘（`933fcd4`）：COLR v1 负半径径向规范处理、受限纯文本
    `<text>/<tspan>`、可变轴默认实例验证；外部资源/textPath/任意轴/非 PNG sbix 仍边界。
  - 会话滚动历史周期 autosave（`a9f19e5`，opt-in `autosave_scrollback`，15s 有界
    后台捕获、与布局写入协调、SIGKILL 恢复 e2e PASS）；加密仅方案文档
    `docs/SESSION_ENCRYPTION_PROPOSAL.md`。
  - 自动更新 CLI + 本地卸载/回滚路径 + 本地脱敏崩溃报告（`b19e543`，
    `scripts/test_update_local.sh` 112 PASS）；Snap manifest 与 APT 仓库生成脚本
    （`dcc4f6a`，静态/离线测试 PASS，未实际 pack/签名托管/发布）。
  - GlobalShortcuts portal 探测与可用时注册生命周期（`a547570`，13 项测试含 mock
    portal）；GNOME46 明确 unavailable、无假注册；`xdg_toplevel_drag_v1`/layer-shell/
    绝对定位/窗口图标边界记录于 `docs/WAYLAND_ADAPTATION.md` §8。
- 验证：`xtervo-scene`/`xtervo-render-wgpu` 全测通过；`xtervo-app` 962 passed /
  1 failed（既有宿主 `~/.ssh/config` 相关环境失败）/ 2 ignored；2m/15m soak 与
  合并后 e2e 见 `.logs/keep/merged-features-2026-12-25/`；渲染/循环改动按规则跑门禁。
- 仅外部条件阻塞：真实 GlobalShortcuts 合成器 e2e、Flathub/AUR/Homebrew/AppImage/
  Snap/APT 发布与真实签名 key、真实 GitHub release 在线下载验收、IME 多桌面真机矩阵、
  Wayland 协议边界（定位/layer-shell/xdg_toplevel_drag_v1/窗口图标）、纯 Wayland 图片剪贴板。
- GPU 字形光栅化评估：见 `docs/GPU_GLYPH_RASTER_EVALUATION.md`，当前无每帧光栅瓶颈，
  本批不做重写。

---

## 9. 剩余限制任务计划与必要性评估（2026-12-25）

> 范围：当前仍未完成、仅部分完成或属于平台协议边界的条目；已完成项见 §8 与
> [`KNOWN_LIMITATIONS.md`](KNOWN_LIMITATIONS.md)。必要性分级：
> **P0** 公开发布/安全前置；**P1** 高用户价值或关键验证缺口；
> **P2** 可选渠道/体验增强；**P3** 平台边界/设计取舍，仅记录、不默认排期。
>
> **2026-12-25 决策更新**：暂不考虑上架/公开发布。#1 Flathub、#2 真实 release
> 发布与签名、#3 AppImage 纳入 release、#6 真实 Flatpak 桌面验收、#9 Flatpak
> aarch64/Serial、#10 Snap 上架、#11 APT 托管、#12 AUR/Homebrew 发布均标记为
> **暂缓**、不排期；本地构建脚本、manifest、bundle 与文档保留，待重新决定发布时
> 再恢复。因此当前没有激活的 P0 任务，最高优先级为 P1。

### 9.1 任务清单

| # | 任务 | 当前状态 / 缺口 | 必要性 | 评估与验收建议 | 依赖 / 阻塞 |
|---|---|---|---|---|---|
| 1 | Flathub 提交与上架 | manifest、`cargo-sources.json`、`flathub.json`、本地 Docker 构建、宿主 shell、`FLATPAK_ID` app_id 与 `.flatpak` bundle 已验证；未提 PR、未审核 | **暂缓** | 暂不考虑上架；保留 manifest/本地 bundle，待发布决策恢复时再做 PR/review 与真实安装验收 | 维护者 GitHub 账号、人工 review、Flathub AI 政策 |
| 2 | 真实 release 发布与签名 | tar/deb/AppImage 本地可复现，GPG 签名逻辑已实现但默认未启用；真实 GitHub Release 在线上传/下载/验签未做 | **暂缓** | 暂不考虑公开 release；本地打包/签名逻辑与文档保留，恢复发布时再配置真实 key 并在线验收 | 维护者账号、密钥、CI |
| 3 | AppImage 纳入 release | 构建脚本与本地容器验证完成，未上传 release / `SHA256SUMS` / 签名顺序 | **暂缓** | 随 release 发布一起暂缓；本地 AppImage 构建/容器验证已可用 | 依赖 #2 |
| 4 | 会话加密 | 只有 [`SESSION_ENCRYPTION_PROPOSAL.md`](SESSION_ENCRYPTION_PROPOSAL.md) 方案；`session.json`/`.bak` 明文 | **P1** | 安全/隐私风险明确；实现 opt-in 加密、兼容迁移与损坏/权限失败测试，不阻塞启动 | 加密方案评审、密钥管理（Vault/OS keyring） |
| 5 | 真机 IME 矩阵补全 | GNOME 46 + fcitx5 pinyin 已复测；RIME/ibus 因宿主缺包 SKIP，物理键盘、其他合成器、候选窗与焦点边界未覆盖 | **P1** | CJK 是核心卖点；按 [`IME_MATRIX.md`](IME_MATRIX.md) 补真实会话证据，不以 Xvfb/XIM 代替 | 真实桌面、输入法数据包、物理输入设备 |
| 6 | 真实 Flatpak 桌面验收 | 容器 Xvfb 软件渲染 + 本地 bundle 通过；真实 Wayland/GPU/IME/SSH/Vault/Serial 未验 | **暂缓** | Flatpak 本地 bundle 保留；真实桌面验收随上架/发布一起恢复 | Flatpak 运行环境；依赖 #1/#2 |
| 7 | 真机 NVIDIA / 多 GPU 性能数据 | 有修复与回退测试；真机帧率/延迟数据不足 | **P1** | 验证渲染声明与混合 GPU 回退，补数据后更新性能文档 | 真机 NVIDIA/多 GPU |
| 8 | 纯 Wayland 图片剪贴板 / 无焦点粘贴 | 文本/PRIMARY 原生；图片仍需 arboard/XWayland，纯 Wayland 无 `DISPLAY` 时不可用 | **P2** | 有明确用户需求再实现图片 MIME/受限场景；否则保持 fallback 与文档 | 合成器协议与图片剪贴板支持 |
| 9 | Flatpak 架构 / 设备支持 | 仅 `x86_64`（Skia archive 限制）；Serial 设备在沙箱受限 | **暂缓** | 仅影响 Flatpak 分发；本地 x86_64 bundle 保留，随上架决策一起评估 | 上游 Skia 构建、Flathub 权限政策 |
| 10 | Snap 实际上架 | manifest、构建脚本、静态校验已实现；未 `snapcraft pack`/未上架 | **暂缓** | 暂不上架；manifest/脚本/静态校验保留，有发布需求再做 | Snap Store 账号、Snapcraft 环境 |
| 11 | APT 仓库托管 | 生成脚本与离线签名/验签测试通过；未托管/上传 | **暂缓** | 暂不托管仓库；生成脚本与离线测试保留，有分发需求再做 | GPG key、静态仓库托管 |
| 12 | AUR / Homebrew 发布 | 打包文件存在；均未发布 | **暂缓** | 暂不考虑上架/发布；打包文件保留，待恢复分发时再决定 | AUR 账号、tap 账号 |
| 13 | 真实 GlobalShortcuts 合成器 e2e | portal 探测与注册生命周期、mock 测试完成；GNOME 46 无 portal；缺真实支持合成器 e2e | **P2** | 有 KDE/支持 portal 环境时验证；GNOME 明确不可用属平台边界 | 支持 portal 的合成器 |
| 14 | Wayland 协议边界：绝对定位 / layer-shell / `xdg_toplevel_drag_v1` / 运行图标 | Quake 仅能依赖 portal 激活；协议/合成器限制已记录文档 | **P3** | 不在普通 `xdg_toplevel` 能力内，移植性差；协议普及后再评估 | Wayland / compositor |
| 15 | GPU 字形光栅重写 | 评估显示当前无每帧 CPU 字形瓶颈；仍 CPU 侧按 atlas miss 光栅 | **P3** | 暂无收益证据；出现真实瓶颈或数据后再开分支，需 15m soak | 性能数据 |
| 16 | SVG / COLR 剩余边缘 | 外部资源、`textPath`/`tref`、任意非默认可变轴、非 PNG sbix 仍回落/拒绝；连字默认关 | **P3** | 长尾兼容，按真实用户样例优先级再做 | 无（按反馈） |
| 17 | 设置动态列表行焦点 / 只读行体验 | 动态行仍需 Tab 进入；只读行只高亮滚动 | **P3** | 小体验优化，非阻塞 | 无 |
| 18 | 后台静默自动更新 / 更新 UI、崩溃上传 | 仅显式 CLI 更新；崩溃报告仅本地脱敏保存、不上传 | **P3**（设计选择，不计划） | 安全/隐私取舍明确；保持显式更新与本地报告，除非策略改变 | 策略决定 |
| 19 | Tabby 插件兼容 / 像素级替代 | 非项目定位 | **P3**（不做） | 独立终端定位，避免兼容层维护负担 | 无 |
| 20 | Tab pin / Profile 外观覆盖语义 | 设计语义：pin 固定左侧；Profile 外观 pane 级 pin | **P3**（文档语义，不计划改） | 保持当前行为，必要时只改文档/设置说明 | 无 |
| 21 | 完整 VT220 / xterm 全量套件认证 | 有自研兼容套件与 XFAIL；无全量认证 | **P3** | 按 bug 补契约测试比追求全量认证性价比高 | 无 |

### 9.2 排序建议

1. **暂缓（不排期）**：#1 Flathub、#2 真实 release/签名、#3 AppImage release、#6 Flatpak 真机验收、#9 Flatpak aarch64/Serial、#10 Snap、#11 APT、#12 AUR/Homebrew（用户 2026-12-25 决定暂不考虑上架）；
2. **P1（当前最高优先级）**：#4 会话加密、#5 IME 真机矩阵、#7 GPU 真机数据；
3. **P2**：按用户需求推进（#8 纯 Wayland 图片剪贴板、#13 真实 GlobalShortcuts 合成器 e2e）；
4. **P3**：不主动排期，仅记录平台边界/设计取舍；用户报具体问题再处理。
