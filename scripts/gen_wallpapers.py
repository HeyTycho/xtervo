#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Generate xtervo wordmark wallpapers in 1080p / 2K / 4K (16:9).

Requires Pillow + numpy (development-time only). Designs are rendered at 4K
and downsampled with Lanczos to 2560x1440 and 1920x1080 so compositions stay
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


def lerp(a: tuple[int, int, int], b: tuple[int, int, int], t: float) -> tuple[int, int, int]:
    return tuple(int(round(a[i] + (b[i] - a[i]) * t)) for i in range(3))  # type: ignore[return-value]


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
    # darken edges, keep center readable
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


def noise_free_vignette(canvas: Image.Image, strength: float = 0.28) -> None:
    """Quiet radial darkening behind text without PNG-hostile pixel noise."""
    overlay = Image.new("L", (W, H), 0)
    d = ImageDraw.Draw(overlay)
    d.ellipse([-int(0.18 * W), -int(0.25 * H), int(0.72 * W), int(1.25 * H)], fill=int(255 * strength))
    overlay = overlay.filter(ImageFilter.GaussianBlur(int(H * 0.16)))
    dark = Image.new("RGBA", (W, H), (3, 5, 8, 0))
    dark.putalpha(overlay)
    canvas.alpha_composite(dark)


# ---------------------------------------------------------------- designs

def design_midnight_grid() -> Image.Image:
    img = base_gradient(
        (15, 24, 40),
        (5, 8, 13),
        [
            (0.18, 0.22, 0.55, 0.55, (28, 68, 128), 0.42),
            (0.72, 0.55, 0.32, 0.30, (232, 163, 61), 0.055),
        ],
        vignette=0.55,
    )
    # subtle terminal-cell grid, brighter toward the bottom
    arr = np.asarray(img.convert("RGB"), dtype=np.float32)
    cell_w = max(18, int(H * 0.014))
    cell_h = max(32, int(H * 0.029))
    lw = max(1, int(H / 1440))
    xm = (np.arange(W) % cell_w < lw)[None, :]
    ym = (np.arange(H) % cell_h < lw)[:, None]
    grid = (xm | ym).astype(np.float32)
    fade = np.linspace(0.0, 1.0, H, dtype=np.float32)[:, None]
    fade = 0.15 + 0.85 * (fade ** 1.4)
    a = grid * fade * 0.075
    color = np.asarray((88, 166, 255), dtype=np.float32)[None, None, :]
    arr = arr * (1.0 - a[..., None]) + color * a[..., None]
    img = Image.fromarray(np.clip(arr, 0, 255).astype(np.uint8), "RGB").convert("RGBA")

    # faint terminal transcript on the right
    transcript = [
        ("$ xtervo --gpu-native", MUTED),
        ("[scene] frame 1 rev 4", (96, 118, 150)),
        ("[atlas] pages=4 r8=1024", (96, 118, 150)),
        ("[render] draw_calls=2 passes=1", (96, 118, 150)),
        ("[ok] damage=rect(0,0,80,24)", (80, 145, 125)),
    ]
    fs = int(H * 0.0128)
    ty = int(H * 0.19)
    for i, (line, color) in enumerate(transcript):
        tracked_text(
            img,
            int(0.59 * W),
            ty + i * int(H * 0.028),
            line,
            fs,
            color,
            alpha=58 if i == 0 else 42,
            tracking_em=0.0,
        )

    fm = int(H * 0.155)
    layer, meta = wordmark_layer(fm)
    wx, wy = int(0.082 * W), int(0.395 * H)
    add_glow(img, layer, (wx, wy), (70, 130, 220), strength=0.16, blur=int(H * 0.022))
    img.alpha_composite(layer, (wx, wy))

    # amber accent + tagline
    d = ImageDraw.Draw(img)
    line_y = wy + meta["height"] + int(H * 0.028)
    d.rounded_rectangle(
        [wx + meta["pad"], line_y, wx + meta["pad"] + int(H * 0.055), line_y + max(3, int(H / 480))],
        radius=2,
        fill=AMBER + (230,),
    )
    tracked_text(
        img,
        wx + meta["pad"],
        line_y + int(H * 0.055),
        "NATIVE TERMINAL  ·  LOW LATENCY  ·  LINUX",
        int(H * 0.0145),
        (178, 190, 205),
        alpha=205,
        tracking_em=0.075,
    )
    corner_marks(img, alpha=75)
    return img


def design_amber_signal() -> Image.Image:
    img = base_gradient(
        (17, 18, 23),
        (5, 6, 8),
        [
            (0.83, 0.44, 0.28, 0.42, (160, 95, 24), 0.30),
            (0.12, 0.85, 0.35, 0.25, (50, 60, 80), 0.30),
        ],
        vignette=0.68,
    )
    # giant translucent wordmark cropped to the right as a backdrop texture
    ghost, gmeta = wordmark_layer(int(H * 0.27), color=(225, 230, 238), alpha=18, cursor=False)
    img.alpha_composite(ghost, (int(W - ghost.width * 0.80), int(H * 0.16)))

    # tall amber cursor block on the right
    bar_w = int(H * 0.058)
    bar_h = int(H * 0.39)
    bx = int(0.795 * W)
    by = int(0.285 * H)
    bar = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    bd = ImageDraw.Draw(bar)
    radius = int(bar_w * 0.16)
    bd.rounded_rectangle(
        [bx + int(H * 0.018), by + int(H * 0.028), bx + bar_w + int(H * 0.018), by + bar_h + int(H * 0.028)],
        radius=radius,
        fill=(0, 0, 0, 0),
    )
    # soft glow + crisp amber bar
    glow = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    gd = ImageDraw.Draw(glow)
    gd.rounded_rectangle([bx, by, bx + bar_w, by + bar_h], radius=radius, fill=AMBER + (120,))
    glow = glow.filter(ImageFilter.GaussianBlur(int(H * 0.035)))
    img.alpha_composite(glow)
    d = ImageDraw.Draw(img)
    d.rounded_rectangle(
        [bx, by, bx + bar_w, by + bar_h],
        radius=radius,
        fill=AMBER + (238,),
    )
    # dim inner vertical highlight
    d.rounded_rectangle(
        [bx + int(bar_w * 0.28), by + int(bar_h * 0.035), bx + int(bar_w * 0.42), by + int(bar_h * 0.965)],
        radius=max(2, int(bar_w * 0.07)),
        fill=(255, 221, 168, 110),
    )

    # main wordmark
    fm = int(H * 0.128)
    layer, meta = wordmark_layer(fm)
    wx, wy = int(0.082 * W), int(0.455 * H)
    add_glow(img, layer, (wx, wy), (232, 163, 61), strength=0.10, blur=int(H * 0.02))
    img.alpha_composite(layer, (wx, wy))

    d = ImageDraw.Draw(img)
    line_y = wy + meta["height"] + int(H * 0.033)
    d.line(
        [(wx + meta["pad"], line_y), (wx + meta["pad"] + int(H * 0.085), line_y)],
        fill=(232, 163, 61, 235),
        width=max(3, int(H / 480)),
    )
    tracked_text(
        img,
        wx + meta["pad"],
        line_y + int(H * 0.058),
        "NATIVE TERMINAL  /  LOW LATENCY",
        int(H * 0.014),
        (178, 184, 195),
        alpha=205,
        tracking_em=0.085,
    )
    tracked_text(
        img,
        wx + meta["pad"],
        line_y + int(H * 0.095),
        "A FOCUSED, GPU-NATIVE LINUX TERMINAL",
        int(H * 0.0108),
        (110, 120, 134),
        alpha=190,
        tracking_em=0.12,
    )
    corner_marks(img, alpha=55)
    return img


def design_deep_current() -> Image.Image:
    img = base_gradient(
        (7, 20, 27),
        (6, 9, 23),
        [
            (0.25, 0.30, 0.55, 0.45, (20, 112, 120), 0.28),
            (0.72, 0.55, 0.50, 0.42, (45, 76, 170), 0.28),
        ],
        vignette=0.58,
    )
    # soft aurora ribbons, blurred on a small layer for speed
    small_w, small_h = W // 4, H // 4
    ribbons = Image.new("RGBA", (small_w, small_h), (0, 0, 0, 0))
    rd = ImageDraw.Draw(ribbons)

    def wave_band(base_y: float, amp: float, freq: float, phase: float, thick: float, color: tuple[int, int, int, int], slope: float) -> None:
        top: list[tuple[float, float]] = []
        bottom: list[tuple[float, float]] = []
        for i in range(small_w + 1):
            x = i / small_w
            y = base_y + amp * np.sin(2 * np.pi * (freq * x + phase)) + slope * (x - 0.5)
            t = thick * (0.55 + 0.45 * np.sin(2 * np.pi * (0.7 * x + phase * 1.9)))
            top.append((i, (y - t / 2) * small_h))
            bottom.append((i, (y + t / 2) * small_h))
        rd.polygon(top + list(reversed(bottom)), fill=color)

    wave_band(0.62, 0.13, 1.15, 0.08, 0.22, (24, 150, 145, 78), -0.12)
    wave_band(0.56, 0.10, 1.45, 0.42, 0.18, (46, 115, 220, 82), 0.14)
    wave_band(0.68, 0.11, 0.88, 0.74, 0.16, (96, 72, 190, 64), -0.05)
    ribbons = ribbons.filter(ImageFilter.GaussianBlur(int(0.012 * small_w + 0.02 * small_h)))
    img.alpha_composite(ribbons.resize((W, H), Image.LANCZOS))
    # thin glowing current line
    line_layer = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    ld = ImageDraw.Draw(line_layer)
    pts: list[tuple[float, float]] = []
    for i in range(0, 201):
        x = i / 200
        y = 0.63 + 0.075 * np.sin(2 * np.pi * (1.1 * x + 0.17)) - 0.09 * (x - 0.5)
        pts.append((x * W, y * H))
    ld.line(pts, fill=(120, 210, 255, 110), width=max(2, int(H / 720)), joint="curve")
    line_layer = line_layer.filter(ImageFilter.GaussianBlur(int(H * 0.0035)))
    img.alpha_composite(line_layer)

    # sparse dot stars upper-right
    d = ImageDraw.Draw(img)
    rng = random.Random(7)
    for _ in range(95):
        x = rng.uniform(0.50, 0.96) * W
        y = rng.uniform(0.07, 0.42) * H
        r = rng.choice([1.2, 1.6, 2.2]) * (H / 2160)
        a = rng.randint(18, 60)
        d.ellipse([x - r, y - r, x + r, y + r], fill=(170, 205, 230, a))

    # wordmark lower-left on dark ribbon area
    fm = int(H * 0.14)
    layer, meta = wordmark_layer(fm)
    wx, wy = int(0.082 * W), int(0.485 * H)
    add_glow(img, layer, (wx, wy), (60, 160, 170), strength=0.12, blur=int(H * 0.02))
    img.alpha_composite(layer, (wx, wy))
    line_y = wy + meta["height"] + int(H * 0.030)
    d = ImageDraw.Draw(img)
    d.line(
        [(wx + meta["pad"], line_y), (wx + meta["pad"] + int(H * 0.07), line_y)],
        fill=(90, 210, 210, 210),
        width=max(3, int(H / 480)),
    )
    tracked_text(
        img,
        wx + meta["pad"],
        line_y + int(H * 0.054),
        "NATIVE TERMINAL  ·  GPU-NATIVE  ·  LOW LATENCY",
        int(H * 0.0138),
        (185, 200, 210),
        alpha=205,
        tracking_em=0.075,
    )
    corner_marks(img, alpha=65)
    return img


def design_terminal_rain() -> Image.Image:
    img = base_gradient(
        (8, 12, 18),
        (4, 7, 11),
        [
            (0.78, 0.20, 0.48, 0.38, (28, 55, 95), 0.42),
            (0.20, 0.76, 0.42, 0.35, (20, 85, 75), 0.22),
        ],
        vignette=0.62,
    )
    # columns of faint terminal glyphs, denser toward the edges
    rng = random.Random(19)
    fs = int(H * 0.0122)
    font = ImageFont.truetype(FONT_REG, fs)
    col_w = int(fs * 0.78)
    row_h = int(fs * 1.12)
    chars = "01#{}[]<>/\\|=+-_*:;.'"
    palette = [BLUE, TEAL, (160, 180, 205), AMBER]
    layer = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    ld = ImageDraw.Draw(layer)
    cols = W // col_w
    for ci in range(cols):
        x = ci * col_w + fs // 3
        # keep center-left calmer for the wordmark
        edge = min(1.0, abs((x / W) - 0.42) * 1.9)
        col_strength = 0.25 + 0.75 * edge
        rows = H // row_h
        y_off = rng.randint(0, row_h)
        color = rng.choice(palette)
        for ri in range(rows):
            if rng.random() < 0.58:
                continue
            y = y_off + ri * row_h
            fade = (0.35 + 0.65 * (ri / max(1, rows - 1)))
            a = int(rng.uniform(18, 62) * col_strength * fade)
            if a < 6:
                continue
            ld.text((x, y), rng.choice(chars), font=font, fill=color + (a,), anchor="ls")
    # darken center-left behind the wordmark before compositing rain back at full
    noise_free_vignette(img, strength=0.42)
    img.alpha_composite(layer)

    # thin horizontal rule + prompt
    d = ImageDraw.Draw(img)
    fm = int(H * 0.155)
    layer_wm, meta = wordmark_layer(fm)
    wx, wy = int(0.082 * W), int(0.385 * H)
    add_glow(img, layer_wm, (wx, wy), (70, 130, 220), strength=0.14, blur=int(H * 0.022))
    img.alpha_composite(layer_wm, (wx, wy))
    line_y = wy + meta["height"] + int(H * 0.030)
    d = ImageDraw.Draw(img)
    d.line(
        [(wx + meta["pad"], line_y), (wx + meta["pad"] + int(H * 0.085), line_y)],
        fill=(88, 166, 255, 185),
        width=max(2, int(H / 600)),
    )
    tracked_text(
        img,
        wx + meta["pad"],
        line_y + int(H * 0.055),
        "NATIVE TERMINAL  ·  LOW LATENCY  ·  LINUX",
        int(H * 0.014),
        (175, 188, 202),
        alpha=205,
        tracking_em=0.075,
    )
    tracked_text(
        img,
        wx + meta["pad"],
        line_y + int(H * 0.093),
        "$ xtervo",
        int(H * 0.0112),
        (120, 140, 160),
        alpha=180,
        tracking_em=0.02,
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
        for label, size in SIZES.items():
            out = img if size == (W, H) else img.resize(size, Image.LANCZOS)
            path = OUT / f"xtervo-{name}-{size[0]}x{size[1]}.png"
            out.save(path, format="PNG", optimize=True)
            print(f"wrote {path.relative_to(ROOT)} ({path.stat().st_size // 1024} KiB)")

    # 2x2 preview sheet using 1080p thumbs
    pw, ph = 960, 540
    sheet = Image.new("RGB", (pw * 2, ph * 2), (7, 10, 14))
    order = ["midnight-grid", "amber-signal", "deep-current", "terminal-rain"]
    for i, name in enumerate(order):
        thumb = rendered[name].resize((pw, ph), Image.LANCZOS)
        sheet.paste(thumb, ((i % 2) * pw, (i // 2) * ph))
    preview = OUT / "preview.png"
    sheet.save(preview, format="PNG", optimize=True)
    print(f"wrote {preview.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
