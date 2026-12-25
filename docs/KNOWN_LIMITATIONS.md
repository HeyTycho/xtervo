# 已知限制与实现边界（详细版）

> README 只保留当前限制摘要；本页保存截至 2026-12-25 的详细状态、实现边界与
> 验证说明。历史进度与待办见 [`REMAINING_LIMITS_PLAN.md`](REMAINING_LIMITS_PLAN.md)、
> [`FEATURE_MATRIX.md`](FEATURE_MATRIX.md) 与 [`CHANGELOG.md`](../CHANGELOG.md)。

> 截至 2026-12-25：原 7 项剩余限制中 **3 项已完成**（设置控件级焦点、多页
> atlas、滚动历史/屏幕恢复 v3）；**3 项仍部分完成**：连字 shaping + COLR/SVG
> （shaping 默认关闭；COLR v0/v1、有界 SVG 子集含内嵌位图与受限 `<text>` 已支持，
> 外部资源、任意可变轴实例与非 PNG sbix 位图仍回落，见 `docs/FONT_FALLBACK.md`）、
> IME 矩阵（Ubuntu KVM Wayland fcitx5 pinyin/RIME/ibus + Debian X11 已验证；2026-12-25
> 宿主机 GNOME 46 Wayland 复测 fcitx5 pinyin 通过，RIME/ibus 因宿主机缺数据包 SKIP，
> 其余未测）、发布分发（本地打包/容器/签名验签、Flatpak 本地 Docker 构建/运行已验证，
> Snap manifest 与 APT 仓库脚本、自动更新 CLI、本地崩溃报告已实现；账号上传/上架与
> 真实签名 key 未做）。
> 2026-12-25 新增完成：原生 Wayland `wl_data_device` 剪贴板/PRIMARY 与外部
> `text/uri-list` 文件拖放、会话恢复可选重连与周期滚动历史 autosave、GPU-native
> 分数 HiDPI/Sixel 缩放与混合 GPU 选择回退、COLR v1 负半径径向渐变与受限 SVG `<text>`、
> `--check-update`/`--update`、本地脱敏崩溃报告、Snap/APT 仓库产物、GlobalShortcuts
> portal 探测。其余条目是平台边界或已实现行为说明，不是待办。

- 终端字形光栅仍是 CPU（按需生成 atlas），但已改为双缓冲持久帧：`Image` 只做 refcount
  clone，不再每帧整屏 `SharedPixelBuffer` 拷贝；默认请求 GPU-native（Skia/WGPU30
  同源 device 合成终端 Scene），有 `/dev/dri` 且 WGPU30 可用时走 GPU；无 DRM、
  GPU 初始化失败或 1s 内确认不到 GPU API 会自动回退 CPU/Skia 或 `winit-software`。
  非不透明默认背景（`background_opacity < 100%`）由 GPU-native 直接合成：默认背景像素按
  直通 RGBA 输出（主题 RGB 不变、仅默认背景带 rounded opacity alpha），文字/抗锯齿边缘、
  内联图片、选区/搜索覆盖、彩色 emoji 与显式彩色 cell 背景保持不透明（alpha=255）；主题或
  opacity 变化强制整帧重绘。透明 pane 额外使用一张离屏 RGBA target 和一次受 damage scissor
  限制的直通 alpha 终合 pass。GPU 字形图集默认 4 页 1024² R8 texture array（4 MiB，
  `XTERVO_ATLAS_PAGES=1..=8` 可调）：先顺序填页，页满后整页 LRU 驱逐当前帧未引用
  的页；只有单帧可见字形把全部页都占用、确实放不下时才清空重建并重试当前帧
  （仍放不下则回退，不静默丢字形）。2026-12-25 评估：字形光栅只在 atlas miss 时
  在 CPU 进行并常驻上传；首帧后光标/局部刷新帧不再光栅化，未发现每帧 CPU 字形
  瓶颈，因此暂不重写 GPU 字形光栅器（见 `docs/GPU_GLYPH_RASTER_EVALUATION.md`）。
  GPU-native 在 150% 等分数缩放下按逻辑 grid 计算真实物理 target（60x16@1.5 →
  810x456，不再 840x464），内联 Sixel/IIP 按 `scale_factor` 缩放（64x6@1.5 →
  96x9）；混合 GPU Wayland 下若 `WGPU_ADAPTER_NAME` 无匹配或选中非显示 GPU，
  预检会记录原因并回退 CPU/Skia 而不是 panic。
- 标签页支持拖拽排序（有落点提示）；分屏支持分隔条拖拽、双击 pane 手柄
  最大化/还原、拖拽手柄交换 pane。X11 支持把 Tab **拖出窗口**松手新建窗口，
  也支持拖到另一个 xtervo 窗口内松手（PTY/runtime 迁移，目标已有 Tab 保留）。
  原生 Wayland 跨窗口 DnD 已实现：`third_party/winit` 最小补丁接入
  `wl_data_device` source/destination（未改 Slint），默认
  `wayland_native_tab_drag = true`，同进程 xtervo 窗口间拖 Tab 直接复用
  Move Tab 事务、PTY 不重启；`wayland_tab_drag_out = "off"（默认）| "single" | "always"`
  控制拖出窗口外释放是否 tear-off。边界与实测见
  `docs/WAYLAND_DND_DECISION.md`（仅同进程；Esc 取消与窗口外取消在协议层
  同源；`xdg_toplevel_drag_v1` 跟手未接）。关闭原生开关回退旧的 Slint
  拖拽/单窗口近似；Wayland 也可用 Tab 右键「移到新窗口」或命令面板
  `Move Tab to New Window`。
- 原生 Wayland 外部文件拖放已支持：`third_party/winit` 的 `wl_data_device` bridge
  只接受 `text/uri-list`，按 64 KiB / 256 项 / 单路径 4096 字节上限 fail-closed
  解析本地 `file://` URI（拒绝 HTTP/远程 host/畸形编码/NUL/query/fragment），
  带窗口局部坐标 hover 并通过现有 `drop_files_into_pane` 插入/忽略只读 pane；
  非 `text/uri-list` 与不合法列表销毁 offer 且不触发 drop。纯 Wayland 剪贴板/
  PRIMARY 走 `wl_data_device` + `zwp_primary_selection_device_manager_v1`（若合成器
  提供）：需要最近输入 serial；原生失败时回退 arboard/XWayland，图片剪贴板仍走
  arboard/XWayland（纯 Wayland 无 `DISPLAY` 时不可用并记录一次限制）。
- 字体可选本机等宽字体（内置 JetBrains Mono / DejaVu 回退），中文自动回退
  WenQuanYi Micro Hei / Droid / Noto CJK，彩色 emoji 默认开启（Noto Color Emoji
  CBDT/CBLC/sbix，`XTERVO_COLOR_EMOJI=0` 可关）。GPU-native 路径可用
  `XTERVO_GPU_LIGATURES=1` 开启主字体 ASCII 连字 shaping（默认关；关闭时与
  逐字符路径逐字节一致）；CPU 回退路径提供同样的可选主字体 shaping（默认关），
  用 `XTERVO_CPU_LIGATURES=1` 开启，truthy 解析与 GPU 开关一致。COLR v0/v1、
  有界 `SVG ` 表子集与 CBDT/CBLC/sbix PNG 彩色 emoji 已支持（GPU 使用独立、
  按需分配的 RGBA color atlas，默认总常驻 8 MiB；`XTERVO_COLOR_EMOJI=0` 可关）；
  SVG `<image>` 内嵌位图已支持受限 data URL（PNG/JPEG/GIF/WebP；单图解码 ≤64 KiB、
  总解码 ≤128 KiB、图数 ≤64、单边 ≤65536、像素总量计入 8M 预算；预检拒绝外链/畸形/超限/
  SVG-in-SVG）。SVG `<text>/<tspan>` 已支持受限纯文本子集（仅使用 `discover_font_path()`
  提供的单一本地等宽字体内存库，不扫系统字体/不联网；≤256 字符、≤64 text 节点、
  ≤512 布局字形，拒绝 textPath/tref/altGlyph/外链/CSS import/混合图文）；COLR v1
  负半径径向渐变按规范在 r=0 截断（Pad 插值/Repeat/Reflect/退化安全），可变轴默认实例
  正确处理但任意非默认轴实例仍不支持；GPU 非 PNG sbix（JPEG/TIFF）仍回落单色。
  外部资源、textPath 等其余 SVG/COLR 边界详见 `docs/FONT_FALLBACK.md`。
- IME：X11 走 winit 的 XIM（fcitx5 / ibus）；原生 Wayland 走 text-input-v3。
  GNOME 46 + fcitx5（pinyin）已在 KVM guest 的真实 Wayland session 中实测提交中文；
  fcitx5 RIME（luna_pinyin）、ibus-libpinyin 与 X11 fcitx5 XIM（pinyin/RIME）也已单独回归，
  Debian 12 headless sway 1.7（wlroots 0.15.1）+ fcitx5 pinyin 也已在 KVM guest 通过
  text-input-v3 提交（仅 wtype 虚拟键盘注入；真实 evdev/uinput/物理键盘与焦点边界等
  SKIP 项见 [`docs/IME_MATRIX.md`](IME_MATRIX.md)）。Fedora 42 上的 KDE/KWin 6.6.4
  headless 尝试只建立到 fcitx5 input-method-v1 上下文，未取得可用输入提交路径，按
  SKIP 记录（上述矩阵第 18 行），不计为通过。2026-12-25 在宿主机 GNOME 46 Wayland
  headless 复测 `e2e_wayland_phase1.sh`（纯 Wayland，无 DISPLAY）：PASS=15 FAIL=0
  SKIP=2（fcitx5 pinyin text-input-v3 提交中文通过）；`e2e_wayland_rime.sh` 因宿主机缺
  `/usr/share/rime-data/luna_pinyin.schema.yaml` SKIP，ibus-libpinyin 宿主机未安装未跑。
  Wayland 候选窗可见性和 Settings 焦点边界等未覆盖项见上述矩阵。其他合成器/输入法仍需矩阵验证。
- 设置页搜索支持 ↑/↓ 选择、Enter 打开；命中后可聚焦到具体控件（输入框/开关/
  步进器/分段选择）或滚动到行/卡片，`Tab` 焦点链已补。动态列表行仍需用 Tab
  进入；只读路径/只读 socket 行会高亮并滚动而不是抢键盘焦点。
- 会话快照恢复布局/几何（含 HiDPI `scale_factor`，按逻辑像素对位网格）/标题/cwd/
  Profile 关联和 Tab pinned。屏幕/滚动历史默认不恢复；设置页开启「恢复滚动历史
  与屏幕内容」（`restore_scrollback=true`）后，正常退出/手动 Restart Session
  时会把每个 pane 的可见屏 + 有界历史（0–2000 行，默认 500；超预算丢最旧、
  保留最新，可见屏始终保留）写入 session v3 的 gzip+base64 字段，恢复在 PTY
  输出之前完成。损坏/缺字段的单个 leaf 历史只丢该 pane，布局与其它窗口继续。
  资源上限：单 leaf 压缩 512 KiB / 解压 8 MiB，整次会话写入 1,000,000 cells /
  恢复解压 32 MiB（跨所有窗口共享），session.json 与 `.bak` 文件 32 MiB；
  手动重启的 actor 导出/编码在后台逐个进行且有界等待，不阻塞 UI；每个 pane
  只占一段有界等待切片，慢 pane 不会饿死后续健康 pane；每次导出前按剩余 leaf
  从会话 cell 预算预留有界额度作为 `max_cells`（成功编码只扣实际消耗并退回
  未用部分，超时/失败保守保留），因此所有在途/迟到未编码快照与已编码 cell
  合计不超过 1,000,000 cells 预算；pane 变宽时 actor 按当前实际尺寸裁剪历史。
  Unix 上 session.json、临时文件与 `.bak` 创建即 0600（仅所有者读写）；内容仍是
  磁盘明文（可能含密码/令牌），且异常崩溃时可能没有最新历史。
  `restore_session_on_startup=true` 时每 2s autosave（默认只存布局，不阻塞 UI）；
  额外开启 `autosave_scrollback=true`（Settings → Terminal → Behavior，仅当
  `restore_scrollback && restore_session_on_startup` 生效）时，后台每 15s 做一次
  有界滚动历史捕获，不与布局写入/导出重叠、复用现有 cell/压缩/32 MiB 预算和原子写；
  SIGKILL 后可由 running marker 恢复最近一次安全快照；保存失败/ENOSPC 有日志且保留
  原 session/.bak。会话加密目前只有方案文档 `docs/SESSION_ENCRYPTION_PROPOSAL.md`，
  产品代码仍未加密。异常退出通过 running marker 检测并恢复。默认恢复远端 Profile 时仍回退普通
  shell（保留标题/布局/cwd）；设置页 Terminal → Behavior 开启 `restore_connect_profiles`
  （仅启动/恢复生效）后，恢复会尝试通过现有启动路径重连 SSH/Serial/Telnet：
  Serial/Telnet 启动失败回退普通 shell；SSH 仅在有效 `StrictHostKeyChecking` 为
  ask/yes/true、known_hosts 有未撤销主机密钥、跳板机主机密钥已知，且凭据（agent/
  密码/加密私钥口令）可非交互取得（Vault 未锁定等）时重连，否则记录原因并回退普通
  shell；启动期不弹 Vault/askpass/known_hosts 对话框。
- 打包/发布：已有 tar.gz/.deb、`scripts/install-release.sh`、AppImage 构建脚本，
  以及 AUR（`xtervo-bin`）/Homebrew 打包文件；发布包支持可选 GPG 分离签名
  （`SHA256SUMS.asc`，默认未启用；安装器可用固定公钥+指纹验签）。Flatpak
  manifest、已提交的 `cargo-sources.json` 与 Skia 预编译 archive 固定在
  `packaging/flatpak/`；2026-12-23 用 `scripts/test_flatpak_build.sh` 在 Docker
  Fedora 41 容器完成本地 `flatpak-builder --repo=...` 构建、从 repo 安装、
  `flatpak run --command=xtervo ... --version`、宿主 shell（`flatpak-spawn
  --host`）、`FLATPAK_ID` app_id 与默认字体的 Xvfb GUI smoke；
  `scripts/build_flatpak_bundle.sh` 可导出 `dist/xtervo-<version>-x86_64.flatpak`。
  Flatpak **未发布到 Flathub**，无 CI/`.flatpakrepo`，真实桌面环境验收仍未完成。
  本地已验证 AppImage
  可复现构建与干净容器运行，以及 tar/.deb 干净容器安装/升级/回滚/卸载、
  `install-release.sh` 离线流程（`scripts/test_release_local.sh`）。但
  **AUR/Homebrew 尚未发布，AppImage 尚未上传 release**。自动更新提供显式 CLI
  `xtervo --check-update` / `--update`（或 `--check-update --install`）：校验
  SHA-256、配置固定公钥时用 `gpgv` 强制验签、解压到私有临时目录后只执行包内
  `install.sh --prefix`，保留 rollback 且不后台静默更新；离线回归
  `scripts/test_update_local.sh`。panic 写入本地脱敏崩溃报告（0600、≤128 KiB、保留 5 份，
  不上传），下次启动提示且 `--diagnose`/`xtervo diag crash` 可读。Snap manifest
  （`packaging/snap/`，静态校验通过，未实际 `snapcraft pack`/未上架）与 APT 仓库
  生成脚本（`scripts/build_apt_repo.sh`，本地 Packages/Release/GPG 验签测试通过，未托管/上传）
  已实现。发布签名已实现但默认未启用；真实 release 上传/下载与签名 key 在线验收仍需
  维护者账号/密钥。平台支持矩阵见 [`docs/PLATFORM_SUPPORT.md`](PLATFORM_SUPPORT.md)。
