#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Generate xtervo full-bleed wordmark wallpapers in 1080p / 2K / 4K (16:9).

Requires Pillow + numpy (development-time only). Designs are rendered at 4K and
downsampled with Lanczos to 2560x1440 and 1920x1080 so compositions stay
identical across resolutions.

Output: promo/wallpapers/xtervo-<design>-<w>x<h>.png + preview.png
"""
from __future__ import annotations

import pathlib
import random

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "promo" / "wallpapers"
FONT_BOLD = "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Bold.ttf"
FONT_REG = "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf"
TEXT = "xtervo"
TRACKING_EM = -0.028

SIZES = {
    "4k": (3840, 2160),
    "2k": (2560, 1440),
    "1080p": (1920, 1080),
}
W, H = SIZES["4k"]

WHITE = (244, 246, 248)
MUTED = (139, 148, 158)
AMBER = (232, 163, 61)
BLUE = (88, 166, 255)
TEAL = (63, 185, 150)

# Wordmark fills most of the screen width.
WORDMARK_WIDTH_RATIO = 0.88
WORDMARK_CENTER_Y = 0.42


def base_gradient(
    top: tuple[int, int, int],
    bottom: tuple[int, int, int],
    glows: list[tuple[float, float, float, float, tuple[int, int, int], float]],
    vignette: float = 0.55,
) -> Image.Image:
    yy, xx = np.mgrid[0:H, 0:W].astype(np.float32)
    t = (yy / (H - 1)) * 0.72 + (xx / (W - 1)) * 0.28
    arr = np.asarray(top, dtype=np.float32)[None, None, :] * (1.0 - t[..., None])
    arr += np.asarray(bottom, dtype=np.float32)[None, None, :] * t[..., None]
    for cx, cy, rx, ry, color, strength in glows:
        d = ((xx - cx * W) / (rx * W)) ** 2 + ((yy - cy * H) / (ry * H)) ** 2
        g = np.exp(-d * 2.1) * strength
        arr += np.asarray(color, dtype=np.float32)[None, None, :] * g[..., None]
    dx = (xx / W - 0.5) * 2.0
    dy = (yy / H - 0.5) * 2.0
    v = 1.0 - vignette * np.clip((dx * dx + dy * dy) * 0.5, 0.0, 1.0) ** 1.2
    arr *= v[..., None]
    return Image.fromarray(np.clip(arr, 0, 255).astype(np.uint8), "RGB").convert("RGBA")


def wordmark_layer(
    font_size: int,
    color: tuple[int, int, int] = WHITE,
    cursor_color: tuple[int, int, int] = AMBER,
    alpha: int = 255,
    cursor: bool = True,
) -> tuple[Image.Image, dict[str, int]]:
    font = ImageFont.truetype(FONT_BOLD, font_size)
    advances = [font.getlength(ch) for ch in TEXT]
    tracking = TRACKING_EM * font_size
    text_w = sum(advances) + tracking * (len(TEXT) - 1)
    bbox = font.getbbox(TEXT)
    text_h = bbox[3] - bbox[1]
    pad = int(round(font_size * 0.12))
    cursor_h = int(round(text_h * 0.60))
    cursor_w = int(round(cursor_h * 0.44))
    gap = int(round(font_size * 0.14))
    width = int(round(pad * 2 + text_w + (gap + cursor_w if cursor else 0)))
    height = int(round(pad * 2 + text_h))
    layer = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    draw = ImageDraw.Draw(layer)
    x = pad
    for ch, advance in zip(TEXT, advances):
        draw.text((x, pad - bbox[1]), ch, font=font, fill=color + (alpha,))
        x += advance + tracking
    if cursor:
        x0 = pad + text_w + gap
        y1 = pad + text_h
        draw.rounded_rectangle(
            [x0, y1 - cursor_h, x0 + cursor_w, y1],
            radius=max(2, cursor_w // 7),
            fill=cursor_color + (alpha,),
        )
    meta = {
        "pad": pad,
        "text_w": int(round(text_w)),
        "text_h": int(round(text_h)),
        "cursor_w": cursor_w,
        "cursor_h": cursor_h,
        "gap": gap,
        "width": width,
        "height": height,
    }
    return layer, meta


def tracked_width(text: str, font_size: int, tracking_em: float, bold: bool = False) -> int:
    font = ImageFont.truetype(FONT_BOLD if bold else FONT_REG, font_size)
    tracking = tracking_em * font_size
    return int(sum(font.getlength(ch) + tracking for ch in text) - tracking)


def tracked_text(
    canvas: Image.Image,
    x: int,
    baseline: int,
    text: str,
    font_size: int,
    color: tuple[int, int, int],
    alpha: int = 255,
    tracking_em: float = 0.06,
    bold: bool = False,
) -> int:
    font = ImageFont.truetype(FONT_BOLD if bold else FONT_REG, font_size)
    draw = ImageDraw.Draw(canvas)
    tracking = tracking_em * font_size
    cx = float(x)
    for ch in text:
        draw.text((cx, baseline), ch, font=font, fill=color + (alpha,), anchor="ls")
        cx += font.getlength(ch) + tracking
    return int(cx - x)


def centered_text(
    canvas: Image.Image,
    center_x: int,
    baseline: int,
    text: str,
    font_size: int,
    color: tuple[int, int, int],
    alpha: int = 255,
    tracking_em: float = 0.06,
    bold: bool = False,
) -> int:
    width = tracked_width(text, font_size, tracking_em, bold=bold)
    x = int(center_x - width / 2)
    tracked_text(
        canvas,
        x,
        baseline,
        text,
        font_size,
        color,
        alpha=alpha,
        tracking_em=tracking_em,
        bold=bold,
    )
    return width


def add_glow(
    canvas: Image.Image,
    image: Image.Image,
    xy: tuple[int, int],
    color: tuple[int, int, int],
    strength: float = 0.35,
    blur: int = 24,
) -> None:
    alpha = image.getchannel("A").filter(ImageFilter.GaussianBlur(blur))
    alpha = alpha.point(lambda v: int(min(255, v * strength)))
    glow = Image.new("RGBA", image.size, color + (0,))
    glow.putalpha(alpha)
    canvas.alpha_composite(glow, xy)


def corner_marks(canvas: Image.Image, color: tuple[int, int, int] = MUTED, alpha: int = 70) -> None:
    draw = ImageDraw.Draw(canvas)
    m = int(H * 0.045)
    ln = int(H * 0.022)
    lw = max(2, int(H / 1080))
    for x, sx in ((m, 1), (W - m, -1)):
        for y, sy in ((m, 1), (H - m, -1)):
            draw.line([(x, y), (x + sx * ln, y)], fill=color + (alpha,), width=lw)
            draw.line([(x, y), (x, y + sy * ln)], fill=color + (alpha,), width=lw)


def dark_overlay(
    canvas: Image.Image,
    box: tuple[float, float, float, float],
    strength: float,
    blur: int,
    color: tuple[int, int, int] = (3, 5, 8),
) -> None:
    overlay = Image.new("L", (W, H), 0)
    d = ImageDraw.Draw(overlay)
    d.ellipse([box[0] * W, box[1] * H, box[2] * W, box[3] * H], fill=int(255 * strength))
    overlay = overlay.filter(ImageFilter.GaussianBlur(blur))
    dark = Image.new("RGBA", (W, H), color + (0,))
    dark.putalpha(overlay)
    canvas.alpha_composite(dark)


def big_wordmark(
    canvas: Image.Image,
    glow_color: tuple[int, int, int],
    glow_strength: float = 0.16,
    width_ratio: float = WORDMARK_WIDTH_RATIO,
    center_y: float = WORDMARK_CENTER_Y,
    color: tuple[int, int, int] = WHITE,
) -> tuple[int, int, dict[str, int]]:
    target_w = int(W * width_ratio)
    fs = max(24, int(round(target_w / 4.45)))
    layer, meta = wordmark_layer(fs, color=color)
    for _ in range(3):
        if abs(layer.width - target_w) <= 2:
            break
        fs = max(16, int(round(fs * target_w / max(1, layer.width))))
        layer, meta = wordmark_layer(fs, color=color)
    x = (W - layer.width) // 2
    y = int(H * center_y - layer.height / 2)
    add_glow(canvas, layer, (x, y), glow_color, strength=glow_strength, blur=int(H * 0.022))
    canvas.alpha_composite(layer, (x, y))
    return x, y, meta


def tagline_block(
    canvas: Image.Image,
    wordmark_x: int,
    wordmark_y: int,
    meta: dict[str, int],
    line1: str,
    line2: str | None = None,
    accent: tuple[int, int, int] = AMBER,
    accent_alpha: int = 220,
    text_alpha: int = 205,
) -> None:
    center_x = W // 2
    top = wordmark_y + meta["height"] + int(H * 0.028)
    d = ImageDraw.Draw(canvas)
    rule_w = int(H * 0.09)
    rule_h = max(3, int(H / 430))
    d.rounded_rectangle(
        [center_x - rule_w // 2, top, center_x + rule_w // 2, top + rule_h],
        radius=max(2, rule_h // 2),
        fill=accent + (accent_alpha,),
    )
    baseline = top + int(H * 0.055)
    centered_text(
        canvas,
        center_x,
        baseline,
        line1,
        int(H * 0.0165),
        (190, 202, 214),
        alpha=text_alpha,
        tracking_em=0.10,
    )
    if line2:
        centered_text(
            canvas,
            center_x,
            baseline + int(H * 0.040),
            line2,
            int(H * 0.0115),
            (120, 132, 146),
            alpha=text_alpha - 25,
            tracking_em=0.14,
        )


# ---------------------------------------------------------------- designs

def design_midnight_grid() -> Image.Image:
    img = base_gradient(
        (15, 24, 40),
        (5, 8, 13),
        [
            (0.18, 0.22, 0.60, 0.55, (28, 68, 128), 0.40),
            (0.72, 0.58, 0.36, 0.34, (232, 163, 61), 0.055),
        ],
        vignette=0.55,
    )
    arr = np.asarray(img.convert("RGB"), dtype=np.float32)
    cell_w = max(18, int(H * 0.014))
    cell_h = max(32, int(H * 0.029))
    lw = max(1, int(H / 1440))
    xm = (np.arange(W) % cell_w < lw)[None, :]
    ym = (np.arange(H) % cell_h < lw)[:, None]
    grid = (xm | ym).astype(np.float32)
    fade = np.linspace(0.0, 1.0, H, dtype=np.float32)[:, None]
    fade = 0.15 + 0.85 * (fade ** 1.35)
    a = grid * fade * 0.085
    color = np.asarray((88, 166, 255), dtype=np.float32)[None, None, :]
    arr = arr * (1.0 - a[..., None]) + color * a[..., None]
    img = Image.fromarray(np.clip(arr, 0, 255).astype(np.uint8), "RGB").convert("RGBA")

    transcript = [
        "$ xtervo --gpu-native",
        "[scene] frame 1 rev 4",
        "[atlas] pages=4 r8=1024",
        "[render] draw_calls=2 passes=1",
        "[ok] damage=rect(0,0,80,24)",
    ]
    fs = int(H * 0.0118)
    ty = int(H * 0.17)
    for i, line in enumerate(transcript):
        tracked_text(
            img,
            int(0.60 * W),
            ty + i * int(H * 0.026),
            line,
            fs,
            (80, 100, 130) if i == 0 else (70, 90, 115),
            alpha=48 if i == 0 else 36,
            tracking_em=0.0,
        )

    x, y, meta = big_wordmark(img, glow_color=(70, 130, 220), glow_strength=0.18)
    tagline_block(
        img,
        x,
        y,
        meta,
        "NATIVE TERMINAL  ·  LOW LATENCY  ·  LINUX",
        accent=AMBER,
    )
    corner_marks(img, alpha=75)
    return img


def design_amber_signal() -> Image.Image:
    img = base_gradient(
        (18, 19, 24),
        (5, 6, 8),
        [
            (0.82, 0.44, 0.34, 0.45, (160, 95, 24), 0.32),
            (0.14, 0.84, 0.38, 0.30, (46, 56, 76), 0.30),
        ],
        vignette=0.68,
    )
    # subtle warm vertical light bands framing the wordmark
    band = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    bd = ImageDraw.Draw(band)
    bd.rectangle([int(0.80 * W), 0, int(0.815 * W), H], fill=AMBER + (26,))
    bd.rectangle([int(0.19 * W), 0, int(0.20 * W), H], fill=(200, 210, 225, 14))
    band = band.filter(ImageFilter.GaussianBlur(int(H * 0.004)))
    img.alpha_composite(band)
    # soft warm halo behind the cursor side
    dark_overlay(img, (0.52, 0.20, 0.95, 0.82), 0.10, int(H * 0.09), color=(232, 163, 61))

    x, y, meta = big_wordmark(
        img,
        glow_color=(232, 163, 61),
        glow_strength=0.20,
        width_ratio=0.86,
    )
    tagline_block(
        img,
        x,
        y,
        meta,
        "NATIVE TERMINAL  /  LOW LATENCY",
        "A FOCUSED, GPU-NATIVE LINUX TERMINAL",
        accent=AMBER,
    )
    corner_marks(img, alpha=55)
    return img


def design_deep_current() -> Image.Image:
    img = base_gradient(
        (7, 20, 27),
        (6, 9, 23),
        [
            (0.22, 0.28, 0.58, 0.50, (20, 112, 120), 0.30),
            (0.74, 0.62, 0.55, 0.45, (45, 76, 170), 0.30),
        ],
        vignette=0.58,
    )
    small_w, small_h = W // 4, H // 4
    ribbons = Image.new("RGBA", (small_w, small_h), (0, 0, 0, 0))
    rd = ImageDraw.Draw(ribbons)

    def wave_band(
        base_y: float,
        amp: float,
        freq: float,
        phase: float,
        thick: float,
        color: tuple[int, int, int, int],
        slope: float,
    ) -> None:
        top: list[tuple[float, float]] = []
        bottom: list[tuple[float, float]] = []
        for i in range(small_w + 1):
            xx = i / small_w
            yy = base_y + amp * np.sin(2 * np.pi * (freq * xx + phase)) + slope * (xx - 0.5)
            t = thick * (0.55 + 0.45 * np.sin(2 * np.pi * (0.7 * xx + phase * 1.9)))
            top.append((i, (yy - t / 2) * small_h))
            bottom.append((i, (yy + t / 2) * small_h))
        rd.polygon(top + list(reversed(bottom)), fill=color)

    wave_band(0.64, 0.13, 1.15, 0.08, 0.24, (24, 150, 145, 82), -0.12)
    wave_band(0.56, 0.10, 1.45, 0.42, 0.19, (46, 115, 220, 86), 0.14)
    wave_band(0.70, 0.11, 0.88, 0.74, 0.17, (96, 72, 190, 68), -0.05)
    ribbons = ribbons.filter(ImageFilter.GaussianBlur(int(0.012 * small_w + 0.02 * small_h)))
    img.alpha_composite(ribbons.resize((W, H), Image.LANCZOS))

    line_layer = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    ld = ImageDraw.Draw(line_layer)
    pts: list[tuple[float, float]] = []
    for i in range(0, 201):
        xx = i / 200
        yy = 0.66 + 0.075 * np.sin(2 * np.pi * (1.1 * xx + 0.17)) - 0.09 * (xx - 0.5)
        pts.append((xx * W, yy * H))
    ld.line(pts, fill=(120, 210, 255, 95), width=max(2, int(H / 720)), joint="curve")
    line_layer = line_layer.filter(ImageFilter.GaussianBlur(int(H * 0.0035)))
    img.alpha_composite(line_layer)

    d = ImageDraw.Draw(img)
    rng = random.Random(7)
    for _ in range(90):
        xx = rng.uniform(0.06, 0.95) * W
        yy = rng.uniform(0.06, 0.34) * H
        r = rng.choice([1.2, 1.6, 2.2]) * (H / 2160)
        a = rng.randint(18, 56)
        d.ellipse([xx - r, yy - r, xx + r, yy + r], fill=(170, 205, 230, a))

    # dark quiet band behind the centered wordmark for legibility over aurora
    dark_overlay(img, (0.02, 0.22, 0.98, 0.72), 0.42, int(H * 0.11))
    x, y, meta = big_wordmark(img, glow_color=(60, 160, 170), glow_strength=0.16)
    tagline_block(
        img,
        x,
        y,
        meta,
        "NATIVE TERMINAL  ·  GPU-NATIVE  ·  LOW LATENCY",
        accent=(90, 210, 210),
    )
    corner_marks(img, alpha=65)
    return img


def design_terminal_rain() -> Image.Image:
    img = base_gradient(
        (8, 12, 18),
        (4, 7, 11),
        [
            (0.78, 0.22, 0.52, 0.42, (28, 55, 95), 0.42),
            (0.18, 0.78, 0.44, 0.36, (20, 85, 75), 0.22),
        ],
        vignette=0.62,
    )
    rng = random.Random(19)
    fs = int(H * 0.0128)
    font = ImageFont.truetype(FONT_REG, fs)
    col_w = int(fs * 0.80)
    row_h = int(fs * 1.14)
    chars = "01#{}[]<>/\\|=+-_*:;.'"
    palette = [BLUE, TEAL, (160, 180, 205), AMBER]
    layer = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    ld = ImageDraw.Draw(layer)
    cols = W // col_w
    for ci in range(cols):
        x = ci * col_w + fs // 3
        edge = min(1.0, abs((x / W) - 0.5) * 1.9)
        col_strength = 0.28 + 0.72 * edge
        rows = H // row_h
        y_off = rng.randint(0, row_h)
        color = rng.choice(palette)
        for ri in range(rows):
            if rng.random() < 0.55:
                continue
            y = y_off + ri * row_h
            fade = 0.35 + 0.65 * (ri / max(1, rows - 1))
            a = int(rng.uniform(18, 64) * col_strength * fade)
            if a < 6:
                continue
            ld.text((x, y), rng.choice(chars), font=font, fill=color + (a,), anchor="ls")
    img.alpha_composite(layer)
    # quiet band behind the huge wordmark
    dark_overlay(img, (0.0, 0.20, 1.0, 0.74), 0.50, int(H * 0.10))

    x, y, meta = big_wordmark(img, glow_color=(70, 130, 220), glow_strength=0.16)
    tagline_block(
        img,
        x,
        y,
        meta,
        "NATIVE TERMINAL  ·  LOW LATENCY  ·  LINUX",
        "$ xtervo",
        accent=(88, 166, 255),
        accent_alpha=190,
    )
    corner_marks(img, alpha=65)
    return img


DESIGNS = {
    "midnight-grid": design_midnight_grid,
    "amber-signal": design_amber_signal,
    "deep-current": design_deep_current,
    "terminal-rain": design_terminal_rain,
}


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    rendered: dict[str, Image.Image] = {}
    for name, fn in DESIGNS.items():
        img = fn().convert("RGB")
        rendered[name] = img
        for size in SIZES.values():
            out = img if size == (W, H) else img.resize(size, Image.LANCZOS)
            path = OUT / f"xtervo-{name}-{size[0]}x{size[1]}.png"
            out.save(path, format="PNG", optimize=True)
            print(f"wrote {path.relative_to(ROOT)} ({path.stat().st_size // 1024} KiB)")

    pw, ph = 960, 540
    sheet = Image.new("RGB", (pw * 2, ph * 2), (7, 10, 14))
    for i, name in enumerate(["midnight-grid", "amber-signal", "deep-current", "terminal-rain"]):
        thumb = rendered[name].resize((pw, ph), Image.LANCZOS)
        sheet.paste(thumb, ((i % 2) * pw, (i // 2) * ph))
    preview = OUT / "preview.png"
    sheet.save(preview, format="PNG", optimize=True)
    print(f"wrote {preview.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
