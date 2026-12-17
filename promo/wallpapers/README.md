# xtervo wallpapers

4 套基于 xtervo 字标（JetBrains Mono Bold + 琥珀光标块）的深色 16:9 背景图。
版式为**超大字标铺满画面**（目标宽度约 88% 屏幕宽、水平居中，垂直居中偏上），
全部按 4K 原生绘制后 Lanczos 下采样到 2K/1080p，构图一致。

| 设计 | 风格 | 文件 |
|---|---|---|
| **Midnight Grid** | 深蓝渐变 + 终端 cell 网格 + 顶部淡色终端日志，超大字标 | `xtervo-midnight-grid-{1920x1080,2560x1440,3840x2160}.png` |
| **Amber Signal** | 近黑底 + 暖色光带 + 琥珀光标，超大字标，最克制 | `xtervo-amber-signal-{...}.png` |
| **Deep Current** | 青/蓝/紫极光丝带 + 星点，超大字标，适合 OLED/深色桌面 | `xtervo-deep-current-{...}.png` |
| **Terminal Rain** | 暗色终端字符雨，超大字标居中 | `xtervo-terminal-rain-{...}.png` |

快速总览：`preview.png`（4 套 1080p 缩略拼图，1920x1080）。

## 使用（终端背景图）

在 xtervo Settings → 背景 → 选择图片，或写入 `~/.config/xtervo/config.toml`：

```toml
background_image = "/abs/path/to/xtervo-deep-current-2560x1440.png"
background_opacity = 0.80   # 终端默认背景不透明度；建议 0.72–0.88 保证文字对比度
background_dim = 0.35       # 压暗图片；深色壁纸 0.2–0.45 即可
```

适配建议：1080p 用 `1920x1080`，2K(1440p) 用 `2560x1440`，4K 用 `3840x2160`；
Wayland/X11 缩放为 100%/125% 时按物理面板分辨率选最大匹配即可（桌面会按
cover 方式裁剪）。

## 重新生成

```bash
python3 scripts/gen_wallpapers.py
```

需要 Pillow + numpy 与 `fonts-jetbrains-mono`；设计、配色、排版逻辑都在脚本中，
字标参数与 `scripts/gen_wordmark.py` 保持一致（`xtervo`、tracking -0.028em、
琥珀光标 `#E8A33D`）。
