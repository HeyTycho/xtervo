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
