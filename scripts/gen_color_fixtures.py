#!/usr/bin/env python3
"""Generate the deterministic Slice D synthetic color font fixtures.

Outputs (under crates/render-wgpu/tests/fixtures/):
  - colr-v1-test.ttf: COLR v1 paint graph fixture built on colr-v0-test.ttf's
    glyphs/CPAL palette 0 (red/blue/white). Emoji mappings:
      U+1F600 (gid 3 emoji): PaintColrLayers of left/right/dot solid layers
      U+1F601 (gid 4 left):  PaintGlyph + PaintLinearGradient + clip box
      U+1F602 (gid 5 right): PaintComposite(Screen) of glyph 4 red backdrop and
                             PaintTranslate(-300,0) dot blue source
      U+1F603 (gid 6 dot):   PaintGlyph + PaintRadialGradient (red -> blue)
      U+1F604 (gid 2 M):     PaintGlyph + PaintSweepGradient (red -> blue)
  - svg-test.ttf: OpenType `SVG ` table fixture (no COLR/CPAL). Emoji mappings:
      U+1F600 (gid 3 emoji): plain SVG red/blue split + white dot
      U+1F601 (gid 4 left):  plain SVG solid green (used as malformed target)
      U+1F602 (gid 5 right): gzip-compressed SVG yellow + magenta corner
  - svg-shared-test.ttf: shared SVG document with distinct `glyph3`/`glyph4`
    elements (U+1F600 red+white circle, U+1F601 green+blue triangle), plus
    abusive pattern (U+1F602) and oversized absolute dimensions (U+1F603).
  - svg-defs-test.ttf: shared SVG document whose `glyph3`/`glyph4` definitions
    live inside `<defs>` (defs gradient + CSS style + shared `<use>` element),
    plus an abusive marker document (U+1F602) and a nested clip-path budget
    document (U+1F603, only rejected at large canvas sizes).
  - svg-budget-test.ttf: pre-tree path-work and intermediate-layer budget
    fixture: U+1F600 references a 101-segment shared path 800 times (80,800
    expanded segments, rejected in XML preflight before usvg), U+1F601
    references a bounded shared path 8 times (valid baseline), U+1F602 has a
    3-level nested clipPath isolated layer whose bounds are 2x the final glyph
    canvas (passes at 512px canvas, rejected at 1024px).
  - colr-v1-oversized-test.ttf: COLR v1 paint graph whose raw bytes are tiny
    but whose expanded traversal is 87381 nodes (4-way LayerList DAG, depth 8).
  - colr-v1-neg-radial-test.ttf: COLR v1 radial gradients whose color-line
    normalization extrapolates a negative start radius (U+1F620), negative end
    radius (U+1F621), both negative (U+1F622), and a non-concentric negative
    start radius (U+1F623). Exercises truncation at radius 0.
  - colr-v1-var-test.ttf: variable COLR v1 fixture with one `fvar` wght axis
    (400..700, default 400) and PaintVarSolid on U+1F600: palette 0 red with
    base alpha 1.0 and a variation delta making alpha 0 at wght=700. Default
    instance (normalized location 0) must ignore the delta.
  - svg-text-test.ttf: bounded plain `<text>`/`<tspan>` document (U+1F620) plus
    abuse documents: `<textPath>` (U+1F621), >MAX_SVG_TEXT_CHARS characters
    (U+1F622), huge x coordinate (U+1F623), CSS @import (U+1F624) and huge
    textLength (U+1F625).
  - svg-image-test.ttf: OpenType `SVG ` table with bounded embedded raster
    images (`data:image/...;base64,...`) plus abuse documents. New empty glyphs
    are appended to colr-v0-test.ttf (gid 7+); mappings start at U+1F610:
      U+1F610: standalone 4x4 PNG (left red / right blue)
      U+1F611: standalone 8x8 JPEG (solid green)
      U+1F612: standalone 4x4 GIF (left red / right blue)
      U+1F613: standalone 4x4 lossless WebP (left red / right blue)
      U+1F614/U+1F615: shared document `glyph<ID>` PNG + JPEG images (with a
                       top-level magenta decoy that must never render)
      U+1F616: external https href
      U+1F617: external xlink:href file URL
      U+1F618: PNG header 10000x10000 (over total pixel budget)
      U+1F619: PNG header 65537x1 (over MAX_SVG_DOC_DIM edge, tiny pixel count)
      U+1F61A: malformed base64 payload
      U+1F61B: unsupported data MIME (image/bmp)
      U+1F61C: data:image/svg+xml (nested SVG must never load)
      U+1F61D: decoded payload over 64 KiB image byte cap (87 KiB data URL)
      U+1F61E: <text> still rejected
      U+1F61F: element child inside <image> (rejected)

Requires fontTools (dev host has 4.63.0). Fixture bytes are committed so the
Rust tests do not need Python/fontTools.
"""

import base64
import gzip
import os
import struct
import zlib
from fontTools.ttLib import TTFont, newTable
from fontTools.ttLib.tables.DefaultTable import DefaultTable
from fontTools.ttLib.tables._g_l_y_f import Glyph

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FIXTURES = os.path.join(ROOT, "crates", "render-wgpu", "tests", "fixtures")
BASE = os.path.join(FIXTURES, "colr-v0-test.ttf")

GLYPH = {
    "M": 2,
    "emoji": 3,
    "left": 4,
    "right": 5,
    "dot": 6,
}

F2DOT14_ONE = 0x4000
F2DOT14_NEG_ONE = -0x4000


class RawTable(DefaultTable):
    def __init__(self, tag, data):
        super().__init__(tag)
        self._raw = bytes(data)

    def compile(self, ttFont):
        return self._raw


def u24(v):
    assert 0 <= v < (1 << 24), v
    return bytes([(v >> 16) & 0xFF, (v >> 8) & 0xFF, v & 0xFF])


def f2dot14(v):
    raw = int(round(v * 16384))
    assert -32768 <= raw <= 32767
    return struct.pack(">h", raw)


def solid(palette, alpha=1.0):
    return struct.pack(">BH", 2, palette) + f2dot14(alpha)


def paint_glyph(gid, child):
    # PaintGlyph: format=10, paintOffset u24 (from PaintGlyph start), glyphID u16
    # Place the child immediately after this 6-byte record.
    return struct.pack(">B", 10) + u24(6) + struct.pack(">H", gid) + child


def color_line(stops, extend=0):
    # stops: list of (offset, palette_index, alpha)
    out = struct.pack(">BH", extend, len(stops))
    for offset, palette, alpha in stops:
        out += f2dot14(offset) + struct.pack(">H", palette) + f2dot14(alpha)
    return out


def linear_gradient(blob_prefix_len, p0, p1, p2, stops, extend=0):
    # PaintLinearGradient begins after blob_prefix_len bytes in the blob.
    # colorLineOffset is relative to the gradient paint start.
    head_len = 1 + 3 + 12
    line = color_line(stops, extend)
    return (
        struct.pack(">B", 4)
        + u24(head_len)
        + struct.pack(">hhhhhh", p0[0], p0[1], p1[0], p1[1], p2[0], p2[1])
        + line
    )


def radial_gradient(p0, r0, p1, r1, stops, extend=0):
    head_len = 1 + 3 + 12
    line = color_line(stops, extend)
    return (
        struct.pack(">B", 6)
        + u24(head_len)
        + struct.pack(">hhHhhH", p0[0], p0[1], r0, p1[0], p1[1], r1)
        + line
    )


def sweep_gradient(center, start_angle, end_angle, stops, extend=0):
    head_len = 1 + 3 + 8
    line = color_line(stops, extend)
    return (
        struct.pack(">B", 8)
        + u24(head_len)
        + struct.pack(">hh", center[0], center[1])
        + f2dot14(start_angle)
        + f2dot14(end_angle)
        + line
    )


def translate(dx, dy, child):
    # PaintTranslate: format=14, paintOffset u24, dx i16, dy i16 (8 bytes)
    return (
        struct.pack(">B", 14)
        + u24(8)
        + struct.pack(">hh", dx, dy)
        + child
    )


def composite(mode, source, backdrop):
    # PaintComposite: format=32, sourcePaintOffset u24, compositeMode u8,
    # backdropPaintOffset u24 (8 bytes). Both offsets are relative to start.
    source_offset = 8 + len(backdrop)
    backdrop_offset = 8
    return (
        struct.pack(">B", 32)
        + u24(source_offset)
        + struct.pack(">B", mode)
        + u24(backdrop_offset)
        + backdrop
        + source
    )


def colr_v1_table():
    # Base glyph paint blobs. Internal offsets are relative to each paint
    # table's own start, so blobs can be moved wholesale inside the lists.
    glyph_blobs = {}
    # gid 3: three solid layers (left red, right blue, dot white) via LayerList.
    glyph_blobs[3] = struct.pack(">BBI", 1, 3, 0)  # PaintColrLayers

    # gid 4: left square filled with horizontal red -> blue linear gradient.
    lin = linear_gradient(
        6,
        (0, 500),
        (450, 500),
        (0, 0),
        [(0.0, 0, 1.0), (1.0, 1, 1.0)],
    )
    glyph_blobs[4] = paint_glyph(GLYPH["left"], lin)

    # gid 5: Screen composite of red left backdrop + translated blue dot.
    backdrop = paint_glyph(GLYPH["left"], solid(0))
    source = translate(-300, 0, paint_glyph(GLYPH["dot"], solid(1)))
    glyph_blobs[5] = composite(13, source, backdrop)  # CompositeMode::Screen=13

    # gid 6: dot filled with radial gradient red (center) -> blue (edge).
    rad = radial_gradient(
        (500, 500),
        0,
        (500, 500),
        250,
        [(0.0, 0, 1.0), (1.0, 1, 1.0)],
    )
    glyph_blobs[6] = paint_glyph(GLYPH["dot"], rad)

    # gid 2: M filled with a 360-degree sweep gradient red -> blue.
    # skrifa maps stored angle a to degrees = a*180+180, so -1..+1 = 0..360.
    sweep = sweep_gradient(
        (300, 350),
        -1.0,
        1.0,
        [(0.0, 0, 1.0), (1.0, 1, 1.0)],
    )
    glyph_blobs[2] = paint_glyph(GLYPH["M"], sweep)

    # LayerList: 3 solid layers for gid 3.
    layer_blobs = [
        paint_glyph(GLYPH["left"], solid(0)),
        paint_glyph(GLYPH["right"], solid(1)),
        paint_glyph(GLYPH["dot"], solid(2)),
    ]
    layer_list = bytearray(struct.pack(">I", len(layer_blobs)))
    layer_offsets_pos = len(layer_list)
    layer_list += b"\x00" * (4 * len(layer_blobs))
    layer_offsets = []
    for blob in layer_blobs:
        layer_offsets.append(len(layer_list))
        layer_list += blob
    for i, off in enumerate(layer_offsets):
        struct.pack_into(">I", layer_list, layer_offsets_pos + i * 4, off)

    # BaseGlyphList: sorted base glyph records + paint blobs.
    gids = sorted(glyph_blobs)
    base_list = bytearray(struct.pack(">I", len(gids)))
    base_list += b"\x00" * (6 * len(gids))
    for i, gid in enumerate(gids):
        blob = glyph_blobs[gid]
        paint_off = len(base_list)
        struct.pack_into(">HI", base_list, 4 + i * 6, gid, paint_off)
        base_list += blob

    # ClipList: clip box for gid 4 equal to its glyph bounds (0,100)-(450,900).
    clip_list = bytearray()
    clip_list += struct.pack(">B", 1)  # format 1
    clip_list += struct.pack(">I", 1)  # numClips
    clip_list += struct.pack(">HH", 4, 4) + u24(12)  # record; clipbox at +12
    clip_list += struct.pack(">Bhhhh", 1, 0, 100, 450, 900)

    # Header (v0 fields + v1 offsets).
    header_len = 34
    base_off = header_len
    layer_off = base_off + len(base_list)
    clip_off = layer_off + len(layer_list)
    header = bytearray()
    header += struct.pack(">HH", 1, 0)  # version=1, numBaseGlyphRecords=0
    header += struct.pack(">I", 0)  # baseGlyphRecordsOffset
    header += struct.pack(">I", 0)  # layerRecordsOffset
    header += struct.pack(">H", 0)  # numLayerRecords
    header += struct.pack(">I", base_off)
    header += struct.pack(">I", layer_off)
    header += struct.pack(">I", clip_off)
    header += struct.pack(">I", 0)  # varIndexMapOffset
    header += struct.pack(">I", 0)  # itemVariationStoreOffset
    assert len(header) == header_len
    return bytes(header + base_list + layer_list + clip_list)


def colr_v1_oversized_table():
    """COLR v1 graph with an exponentially shared paint DAG.

    A root PaintColrLayers points at 4 layers; each layer is another
    PaintColrLayers pointing at the next 4 layers, 8 levels deep. The raw
    font bytes are tiny but the expanded traversal skrifa would perform is
    1 + 4 + ... + 4**8 = 87381 paint nodes. The rasterizer pre-validation must
    reject this bounded traversal instead of relying only on a callback cap.
    """
    levels = 8
    branch = 4
    layer_blobs = []
    for level in range(levels):
        if level == levels - 1:
            blob = paint_glyph(GLYPH["left"], solid(0))
        else:
            first = (level + 1) * branch
            blob = struct.pack(">BBI", 1, branch, first)
        layer_blobs.extend([blob] * branch)

    layer_list = bytearray(struct.pack(">I", len(layer_blobs)))
    offsets_pos = len(layer_list)
    layer_list += b"\x00" * (4 * len(layer_blobs))
    offsets = []
    for blob in layer_blobs:
        offsets.append(len(layer_list))
        layer_list += blob
    for i, off in enumerate(offsets):
        struct.pack_into(">I", layer_list, offsets_pos + i * 4, off)

    root_paint = struct.pack(">BBI", 1, branch, 0)
    base_list = bytearray(struct.pack(">I", 1))
    base_list += struct.pack(">HI", GLYPH["emoji"], len(base_list) + 6)
    base_list += root_paint

    # ClipList empty; header still points to all three lists.
    clip_list = bytearray(struct.pack(">B", 1)) + struct.pack(">I", 0)
    header_len = 34
    base_off = header_len
    layer_off = base_off + len(base_list)
    clip_off = layer_off + len(layer_list)
    header = bytearray()
    header += struct.pack(">HH", 1, 0)
    header += struct.pack(">I", 0)
    header += struct.pack(">I", 0)
    header += struct.pack(">H", 0)
    header += struct.pack(">I", base_off)
    header += struct.pack(">I", layer_off)
    header += struct.pack(">I", clip_off)
    header += struct.pack(">I", 0)
    header += struct.pack(">I", 0)
    assert len(header) == header_len
    return bytes(header + base_list + layer_list + clip_list)


def colr_v1_paints_table(paints, item_variation_store=None):
    """COLR v1 table with BaseGlyphPaintRecords -> raw paint blobs.

    `paints` maps base glyph id -> paint graph bytes. `item_variation_store` is
    an optional raw ItemVariationStore appended after the ClipList.
    """
    gids = sorted(paints)
    base_list = bytearray(struct.pack(">I", len(gids)))
    base_list += b"\x00" * (6 * len(gids))
    for i, gid in enumerate(gids):
        blob = paints[gid]
        paint_off = len(base_list)
        struct.pack_into(">HI", base_list, 4 + i * 6, gid, paint_off)
        base_list += blob

    layer_list = struct.pack(">I", 0)
    clip_list = struct.pack(">B", 1) + struct.pack(">I", 0)
    header_len = 34
    base_off = header_len
    layer_off = base_off + len(base_list)
    clip_off = layer_off + len(layer_list)
    ivs_off = 0
    body = bytearray()
    if item_variation_store is not None:
        ivs_off = clip_off + len(clip_list)
        body += item_variation_store
    header = bytearray()
    header += struct.pack(">HH", 1, 0)
    header += struct.pack(">I", 0)
    header += struct.pack(">I", 0)
    header += struct.pack(">H", 0)
    header += struct.pack(">I", base_off)
    header += struct.pack(">I", layer_off)
    header += struct.pack(">I", clip_off)
    header += struct.pack(">I", 0)
    header += struct.pack(">I", ivs_off)
    assert len(header) == header_len
    return bytes(header + base_list + layer_list + clip_list + body)


def var_solid(palette, alpha, var_index_base):
    # PaintVarSolid: format=3, paletteIndex u16, alpha F2Dot14, varIndexBase u32.
    return (
        struct.pack(">B", 3)
        + struct.pack(">H", palette)
        + f2dot14(alpha)
        + struct.pack(">I", var_index_base)
    )


def fvar_wght_table():
    # One wght axis, 400..700 with default 400 (Fixed 16.16 values).
    axis = (
        b"wght"
        + struct.pack(">iii", 400 << 16, 400 << 16, 700 << 16)
        + struct.pack(">HH", 0, 1)
    )
    assert len(axis) == 20
    header = struct.pack(">HHHHHHHH", 1, 0, 16, 2, 1, 20, 0, 0)
    assert len(header) == 16
    return header + axis


def item_variation_store_wght_alpha_delta():
    """ItemVariationStore: one wght region, one delta set changing alpha by -1.0.

    Region axes: start 0.0, peak 1.0, end 1.0. Delta set 0 is a single signed
    16-bit F2Dot14 delta of -16384 (alpha -1.0 at normalized wght=1.0).
    """
    region_list = (
        struct.pack(">HH", 1, 1) + struct.pack(">hhh", 0, F2DOT14_ONE, F2DOT14_ONE)
    )
    item_data = (
        struct.pack(">HHH", 1, 1, 1)
        + struct.pack(">H", 0)
        + struct.pack(">h", -16384)
    )
    header_len = 12
    region_off = header_len
    data_off = region_off + len(region_list)
    header = (
        struct.pack(">H", 1)
        + struct.pack(">I", region_off)
        + struct.pack(">H", 1)
        + struct.pack(">I", data_off)
    )
    assert len(header) == header_len
    return header + region_list + item_data


def add_emoji_cmap(font, mapping):
    # Only the format 12 subtable can carry supplementary-plane emoji code points.
    found = False
    for table in font["cmap"].tables:
        if table.format == 12:
            table.cmap.update(mapping)
            found = True
    assert found, "base fixture is missing its format 12 cmap subtable"


def svg_table(docs):
    # docs: list of (start_gid, end_gid, raw_document_bytes)
    doc_list_offset = 10
    records_len = 2 + 12 * len(docs)
    data = bytearray()
    records = bytearray(struct.pack(">H", len(docs)))
    body = bytearray()
    for start, end, raw in docs:
        doc_offset = records_len + len(body)  # relative to doc list start
        records += struct.pack(">HHII", start, end, doc_offset, len(raw))
        body += raw
    # Header: version u16 + docListOffset u32 + 4 padding bytes (offset 10).
    header = struct.pack(">HI", 0, doc_list_offset) + b"\x00\x00\x00\x00"
    assert len(header) == doc_list_offset
    data += header + records + body
    return bytes(data)


# Fixed deterministic raster payloads (4x4/8x8); embedded so regeneration does
# not depend on an imaging library. Data URLs are generated from these bytes.
PNG_RED_BLUE_B64 = (
    "iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAIAAAAmkwkpAAAAG0lEQVR4nGP8z8DAwMDAyPCf"
    "gYGBiQEJ4OYAAF7TAge/1IRjAAAAAElFTkSuQmCC"
)
JPEG_GREEN_B64 = (
    "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAIBAQEBAQIBAQECAgICAgQDAgICAgUEBAMEBgUG"
    "BgYFBgYGBwkIBgcJBwYGCAsICQoKCgoKBggLDAsKDAkKCgr/2wBDAQICAgICAgUDAwUKBwYH"
    "CgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgr/wAAR"
    "CAAIAAgDAREAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAA"
    "AgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkK"
    "FhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWG"
    "h4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl"
    "5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREA"
    "AgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYk"
    "NOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOE"
    "hYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk"
    "5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwD1iv8AK8/xTP/Z"
)
GIF_RED_BLUE_B64 = (
    "R0lGODdhBAAEAIEAAP8AAAAA/wAAAAAAACwAAAAABAAEAAAIDgABAAgQQCBBgwUHBggIADs="
)
WEBP_RED_BLUE_B64 = (
    "UklGRh4AAABXRUJQVlA4TBIAAAAvA8AAAA8Q87//8x8OOhDR/wA="
)


def data_url(mime, raw):
    return f"data:{mime};base64,{base64.b64encode(raw).decode('ascii')}"


def png_header_only(width, height):
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    crc = zlib.crc32(b"IHDR" + ihdr) & 0xFFFFFFFF
    return (
        b"\x89PNG\r\n\x1a\n"
        + struct.pack(">I", len(ihdr))
        + b"IHDR"
        + ihdr
        + struct.pack(">I", crc)
    )


# Fixed head.modified values (fontTools epoch) matching the committed fixture
# bytes so re-running the generator is deterministic and does not churn fonts.
FIXTURE_MODIFIED = {
    "colr-v1-test.ttf": 3880099809,
    "svg-test.ttf": 3880099809,
    "svg-shared-test.ttf": 3880110076,
    "svg-defs-test.ttf": 3880113508,
    "svg-budget-test.ttf": 3880117771,
    "svg-image-test.ttf": 3880120000,
    "colr-v1-oversized-test.ttf": 3880110076,
    "colr-v1-neg-radial-test.ttf": 3880125000,
    "colr-v1-var-test.ttf": 3880125000,
    "svg-text-test.ttf": 3880125000,
}


def save_fixture(font, path):
    font.recalcTimestamp = False
    font["head"].modified = FIXTURE_MODIFIED[os.path.basename(path)]
    font.save(path)


def add_extra_glyphs(font, names, start_cp):
    """Append empty glyphs and map consecutive emoji code points to them."""
    order = font.getGlyphOrder()
    for name in names:
        glyph = Glyph()
        glyph.numberOfContours = 0
        # Insert directly: glyf.__setitem__ would mutate its glyph order early.
        font["glyf"].glyphs[name] = glyph
        font["hmtx"].metrics[name] = (500, 0)
    font.setGlyphOrder(order + list(names))
    add_emoji_cmap(
        font,
        {start_cp + i: name for i, name in enumerate(names)},
    )
    return {name: font.getGlyphID(name) for name in names}


def main():
    # --- COLR v1 fixture ---
    font = TTFont(BASE)
    del font["COLR"]
    # Keep CPAL palette 0 == [red, blue, white].
    font["COLR"] = RawTable("COLR", colr_v1_table())
    add_emoji_cmap(
        font,
        {
            0x1F600: "emoji",
            0x1F601: "left",
            0x1F602: "right",
            0x1F603: "dot",
            0x1F604: "M",
        },
    )
    out_colr = os.path.join(FIXTURES, "colr-v1-test.ttf")
    save_fixture(font, out_colr)

    # --- SVG fixture ---
    font = TTFont(BASE)
    del font["COLR"]
    del font["CPAL"]
    doc_emoji = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<rect width="100" height="100" fill="#ff0000"/>'
        '<rect x="50" width="50" height="100" fill="#0000ff"/>'
        '<circle cx="50" cy="50" r="12" fill="#ffffff"/>'
        "</svg>"
    ).encode("ascii")
    doc_left = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<rect width="100" height="100" fill="#00ff00"/>'
        "</svg>"
    ).encode("ascii")
    doc_right_plain = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<rect width="100" height="100" fill="#ffff00"/>'
        '<rect width="50" height="50" fill="#ff00ff"/>'
        "</svg>"
    ).encode("ascii")
    doc_right_gzip = bytearray(gzip.compress(doc_right_plain, mtime=0))
    # Python 3.12 writes OS=Unix (3); normalize to the historical OS=255 byte
    # so regenerated bytes stay identical to the committed fixture.
    doc_right_gzip[9] = 0xFF
    doc_right_gzip = bytes(doc_right_gzip)
    font["SVG "] = RawTable(
        "SVG ",
        svg_table(
            [
                (GLYPH["emoji"], GLYPH["emoji"], doc_emoji),
                (GLYPH["left"], GLYPH["left"], doc_left),
                (GLYPH["right"], GLYPH["right"], doc_right_gzip),
            ]
        ),
    )
    add_emoji_cmap(
        font,
        {
            0x1F600: "emoji",
            0x1F601: "left",
            0x1F602: "right",
        },
    )
    out_svg = os.path.join(FIXTURES, "svg-test.ttf")
    save_fixture(font, out_svg)

    # --- Shared-document SVG fixture (OpenType glyph<ID> selection + abusive docs) ---
    font = TTFont(BASE)
    del font["COLR"]
    del font["CPAL"]
    shared_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<g id="glyph3">'
        '<rect width="100" height="100" fill="#ff0000"/>'
        '<circle cx="50" cy="50" r="24" fill="#ffffff"/>'
        "</g>"
        '<g id="glyph4">'
        '<rect width="100" height="100" fill="#00ff00"/>'
        '<polygon points="50,10 90,90 10,90" fill="#0000ff"/>'
        "</g>"
        "</svg>"
    ).encode("ascii")
    pattern_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<defs><pattern id="p" patternUnits="userSpaceOnUse" '
        'width="100000" height="100000">'
        '<rect width="100000" height="100000" fill="#ff0000"/>'
        "</pattern></defs>"
        '<rect width="100" height="100" fill="url(#p)"/>'
        "</svg>"
    ).encode("ascii")
    huge_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="10000000" '
        'height="10000000" viewBox="0 0 10000000 10000000">'
        '<rect width="10000000" height="10000000" fill="#00ffff"/>'
        "</svg>"
    ).encode("ascii")
    font["SVG "] = RawTable(
        "SVG ",
        svg_table(
            [
                (GLYPH["emoji"], GLYPH["left"], shared_doc),
                (GLYPH["right"], GLYPH["right"], pattern_doc),
                (GLYPH["dot"], GLYPH["dot"], huge_doc),
            ]
        ),
    )
    add_emoji_cmap(
        font,
        {
            0x1F600: "emoji",
            0x1F601: "left",
            0x1F602: "right",
            0x1F603: "dot",
        },
    )
    out_shared = os.path.join(FIXTURES, "svg-shared-test.ttf")
    save_fixture(font, out_shared)

    # --- Defs-shared SVG fixture (+ marker/clip-path abuse docs) ---
    font = TTFont(BASE)
    del font["COLR"]
    del font["CPAL"]
    defs_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<defs>'
        '<style>.fill-green{fill:#00ff00}.fill-blue{fill:#0000ff}</style>'
        '<linearGradient id="g3" x1="0" y1="0" x2="1" y2="0">'
        '<stop offset="0" stop-color="#ff0000"/>'
        '<stop offset="1" stop-color="#0000ff"/>'
        '</linearGradient>'
        '<circle id="shared-dot" cx="50" cy="50" r="18" fill="#ffffff"/>'
        '<g id="glyph3">'
        '<rect width="100" height="100" fill="url(#g3)"/>'
        '<use href="#shared-dot"/>'
        '</g>'
        '<g id="glyph4">'
        '<rect class="fill-green" width="100" height="100"/>'
        '<polygon class="fill-blue" points="50,10 90,90 10,90"/>'
        '</g>'
        '</defs>'
        '<rect width="100" height="100" fill="#ff00ff"/>'
        '</svg>'
    ).encode("ascii")
    marker_path = "M0,0" + "".join(
        f" L{(i * 17) % 100},{(i * 29) % 100}" for i in range(800)
    )
    marker_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<defs>'
        '<marker id="m" markerWidth="6" markerHeight="6" refX="3" refY="3" '
        'markerUnits="userSpaceOnUse">'
        '<g><rect width="6" height="6" fill="#ff0000"/>'
        '<circle cx="3" cy="3" r="2" fill="#0000ff"/></g>'
        '<rect x="1" y="1" width="2" height="2" fill="#00ff00"/>'
        '</marker>'
        '</defs>'
        f'<path d="{marker_path}" fill="none" stroke="#ffff00" stroke-width="1" '
        'marker-mid="url(#m)" marker-end="url(#m)"/>'
        '</svg>'
    ).encode("ascii")
    nested_clip_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="2048" height="2048" '
        'viewBox="0 0 2048 2048">'
        '<defs>'
        '<clipPath id="c1"><rect width="2048" height="2048"/></clipPath>'
        '<clipPath id="c2" clip-path="url(#c1)">'
        '<rect width="2048" height="2048"/></clipPath>'
        '<clipPath id="c3" clip-path="url(#c2)">'
        '<rect width="2048" height="2048"/></clipPath>'
        '</defs>'
        '<g id="glyph6" clip-path="url(#c3)">'
        '<rect width="2048" height="2048" fill="#ff00ff"/>'
        '</g>'
        '</svg>'
    ).encode("ascii")
    font["SVG "] = RawTable(
        "SVG ",
        svg_table(
            [
                (GLYPH["emoji"], GLYPH["left"], defs_doc),
                (GLYPH["right"], GLYPH["right"], marker_doc),
                (GLYPH["dot"], GLYPH["dot"], nested_clip_doc),
            ]
        ),
    )
    add_emoji_cmap(
        font,
        {
            0x1F600: "emoji",
            0x1F601: "left",
            0x1F602: "right",
            0x1F603: "dot",
        },
    )
    out_defs = os.path.join(FIXTURES, "svg-defs-test.ttf")
    save_fixture(font, out_defs)

    # --- Pre-tree path work / actual layer surface budget fixture ---
    font = TTFont(BASE)
    del font["COLR"]
    del font["CPAL"]
    shared_abuse_path = "M0,0" + "".join(
        f" L{(i * 13) % 100},{(i * 29) % 100}" for i in range(1, 101)
    )
    shared_path_abuse_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        f'<defs><path id="p" d="{shared_abuse_path}" fill="#ff0000"/></defs>'
        + "".join(
            f'<use href="#p" x="{i % 10}" y="{i // 10}"/>' for i in range(800)
        )
        + "</svg>"
    ).encode("ascii")
    shared_path_ok_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<defs><path id="p" d="M0,0 L100,0 L100,100 L0,100 Z" '
        'fill="#00ff00"/></defs>'
        + "".join(f'<use href="#p" x="{i * 2}" y="{i * 2}"/>' for i in range(8))
        + "</svg>"
    ).encode("ascii")
    big_clip_layer_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="2048" height="2048" '
        'viewBox="0 0 2048 2048">'
        '<defs>'
        '<clipPath id="c1"><rect width="2048" height="2048"/></clipPath>'
        '<clipPath id="c2" clip-path="url(#c1)">'
        '<rect width="2048" height="2048"/></clipPath>'
        '<clipPath id="c3" clip-path="url(#c2)">'
        '<rect width="2048" height="2048"/></clipPath>'
        '</defs>'
        '<g clip-path="url(#c3)">'
        '<rect x="-1024" y="-1024" width="4096" height="4096" '
        'fill="#ff00ff"/>'
        '</g>'
        '</svg>'
    ).encode("ascii")
    font["SVG "] = RawTable(
        "SVG ",
        svg_table(
            [
                (GLYPH["emoji"], GLYPH["emoji"], shared_path_abuse_doc),
                (GLYPH["left"], GLYPH["left"], shared_path_ok_doc),
                (GLYPH["right"], GLYPH["right"], big_clip_layer_doc),
            ]
        ),
    )
    add_emoji_cmap(
        font,
        {
            0x1F600: "emoji",
            0x1F601: "left",
            0x1F602: "right",
        },
    )
    out_budget = os.path.join(FIXTURES, "svg-budget-test.ttf")
    save_fixture(font, out_budget)

    # --- Embedded raster-image SVG fixture (+ abuse documents) ---
    font = TTFont(BASE)
    del font["COLR"]
    del font["CPAL"]
    image_names = [
        "img_png",
        "img_jpeg",
        "img_gif",
        "img_webp",
        "img_shared_png",
        "img_shared_jpeg",
        "img_external_http",
        "img_external_file",
        "img_huge_pixels",
        "img_huge_dim",
        "img_invalid_base64",
        "img_invalid_mime",
        "img_svg_mime",
        "img_oversized_payload",
        "img_text",
        "img_child",
    ]
    image_gids = add_extra_glyphs(font, image_names, 0x1F610)
    png_raw = base64.b64decode(PNG_RED_BLUE_B64)
    jpeg_raw = base64.b64decode(JPEG_GREEN_B64)
    gif_raw = base64.b64decode(GIF_RED_BLUE_B64)
    webp_raw = base64.b64decode(WEBP_RED_BLUE_B64)
    png_url = data_url("image/png", png_raw)
    jpeg_url = data_url("image/jpeg", jpeg_raw)
    gif_url = data_url("image/gif", gif_raw)
    webp_url = data_url("image/webp", webp_raw)

    def image_doc(href_attr, extra=""):
        return (
            '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
            'viewBox="0 0 100 100">'
            f'<image x="0" y="0" width="100" height="100" {href_attr}>{extra}</image>'
            "</svg>"
        ).encode("utf-8")

    png_doc = image_doc(f'href="{png_url}"')
    jpeg_doc = image_doc(f'href="{jpeg_url}"')
    gif_doc = image_doc(f'href="{gif_url}"')
    webp_doc = image_doc(f'href="{webp_url}"')
    shared_gid_png = image_gids["img_shared_png"]
    shared_gid_jpeg = image_gids["img_shared_jpeg"]
    shared_image_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<rect width="100" height="100" fill="#ff00ff"/>'
        f'<g id="glyph{shared_gid_png}"><image width="100" height="100" '
        f'href="{png_url}"/></g>'
        f'<g id="glyph{shared_gid_jpeg}"><image width="100" height="100" '
        f'href="{jpeg_url}"/></g>'
        "</svg>"
    ).encode("utf-8")
    external_http_doc = image_doc('href="https://example.com/image.png"')
    external_file_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" '
        'xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<image width="100" height="100" xlink:href="file:///etc/passwd"/>'
        "</svg>"
    ).encode("ascii")
    huge_pixels_url = data_url("image/png", png_header_only(10000, 10000))
    huge_pixels_doc = image_doc(f'href="{huge_pixels_url}"')
    huge_dim_url = data_url("image/png", png_header_only(65537, 1))
    huge_dim_doc = image_doc(f'href="{huge_dim_url}"')
    invalid_base64_doc = image_doc('href="data:image/png;base64,AAAAA"')
    invalid_mime_url = data_url("image/bmp", b"BM" + b"\x00" * 32)
    invalid_mime_doc = image_doc(f'href="{invalid_mime_url}"')
    svg_mime_url = data_url(
        "image/svg+xml",
        b'<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>',
    )
    svg_mime_doc = image_doc(f'href="{svg_mime_url}"')
    oversized_payload_url = data_url(
        "image/png", png_raw + b"\x00" * (64 * 1024)
    )
    oversized_payload_doc = image_doc(f'href="{oversized_payload_url}"')
    text_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        f'<image width="100" height="100" href="{png_url}"/>'
        '<text x="10" y="50">still unsupported</text>'
        "</svg>"
    ).encode("ascii")
    image_child_doc = image_doc(f'href="{png_url}"', '<rect width="10" height="10"/>')

    image_docs = [
        (image_gids["img_png"], image_gids["img_png"], png_doc),
        (image_gids["img_jpeg"], image_gids["img_jpeg"], jpeg_doc),
        (image_gids["img_gif"], image_gids["img_gif"], gif_doc),
        (image_gids["img_webp"], image_gids["img_webp"], webp_doc),
        (
            image_gids["img_shared_png"],
            image_gids["img_shared_jpeg"],
            shared_image_doc,
        ),
        (
            image_gids["img_external_http"],
            image_gids["img_external_http"],
            external_http_doc,
        ),
        (
            image_gids["img_external_file"],
            image_gids["img_external_file"],
            external_file_doc,
        ),
        (
            image_gids["img_huge_pixels"],
            image_gids["img_huge_pixels"],
            huge_pixels_doc,
        ),
        (
            image_gids["img_huge_dim"],
            image_gids["img_huge_dim"],
            huge_dim_doc,
        ),
        (
            image_gids["img_invalid_base64"],
            image_gids["img_invalid_base64"],
            invalid_base64_doc,
        ),
        (
            image_gids["img_invalid_mime"],
            image_gids["img_invalid_mime"],
            invalid_mime_doc,
        ),
        (
            image_gids["img_svg_mime"],
            image_gids["img_svg_mime"],
            svg_mime_doc,
        ),
        (
            image_gids["img_oversized_payload"],
            image_gids["img_oversized_payload"],
            oversized_payload_doc,
        ),
        (
            image_gids["img_text"],
            image_gids["img_text"],
            text_doc,
        ),
        (
            image_gids["img_child"],
            image_gids["img_child"],
            image_child_doc,
        ),
    ]
    font["SVG "] = RawTable("SVG ", svg_table(image_docs))
    out_image = os.path.join(FIXTURES, "svg-image-test.ttf")
    save_fixture(font, out_image)

    # --- Oversized COLR v1 graph fixture ---
    font = TTFont(BASE)
    del font["COLR"]
    font["COLR"] = RawTable("COLR", colr_v1_oversized_table())
    out_oversized = os.path.join(FIXTURES, "colr-v1-oversized-test.ttf")
    save_fixture(font, out_oversized)

    # --- COLR v1 negative-radius radial gradient fixture ---
    font = TTFont(BASE)
    del font["COLR"]
    neg_names = ["neg_r0", "neg_r1", "neg_both", "neg_tip"]
    neg_gids = add_extra_glyphs(font, neg_names, 0x1F620)
    neg_paints = {
        # Stops -1..1 normalized onto circles 100..300 -> projected r0 = -100.
        neg_gids["neg_r0"]: paint_glyph(
            GLYPH["dot"],
            radial_gradient(
                (500, 500), 100, (500, 500), 300,
                [(-1.0, 0, 1.0), (1.0, 1, 1.0)],
            ),
        ),
        # Stops 0..1.5 normalized onto circles 300..0 -> projected r1 = -150.
        neg_gids["neg_r1"]: paint_glyph(
            GLYPH["dot"],
            radial_gradient(
                (500, 500), 300, (500, 500), 0,
                [(0.0, 0, 1.0), (1.5, 1, 1.0)],
            ),
        ),
        # Stops -1..-0.5 normalized onto circles 50..200 -> r0=-100, r1=-25.
        neg_gids["neg_both"]: paint_glyph(
            GLYPH["dot"],
            radial_gradient(
                (500, 500), 50, (500, 500), 200,
                [(-1.0, 0, 1.0), (-0.5, 1, 1.0)],
            ),
        ),
        # Non-concentric circles, projected start radius -150 at tip (375,500).
        neg_gids["neg_tip"]: paint_glyph(
            GLYPH["dot"],
            radial_gradient(
                (300, 500), 50, (500, 500), 250,
                [(-1.0, 0, 1.0), (1.0, 1, 1.0)],
            ),
        ),
    }
    font["COLR"] = RawTable("COLR", colr_v1_paints_table(neg_paints))
    out_neg = os.path.join(FIXTURES, "colr-v1-neg-radial-test.ttf")
    save_fixture(font, out_neg)

    # --- Variable COLR v1 default-instance fixture ---
    font = TTFont(BASE)
    del font["COLR"]
    font["fvar"] = RawTable("fvar", fvar_wght_table())
    var_paints = {
        GLYPH["emoji"]: paint_glyph(
            GLYPH["dot"], var_solid(0, 1.0, 0)
        ),
    }
    font["COLR"] = RawTable(
        "COLR",
        colr_v1_paints_table(
            var_paints,
            item_variation_store=item_variation_store_wght_alpha_delta(),
        ),
    )
    out_var = os.path.join(FIXTURES, "colr-v1-var-test.ttf")
    save_fixture(font, out_var)

    # --- SVG text fixture (plain text/tspan + abuse documents) ---
    font = TTFont(BASE)
    del font["COLR"]
    del font["CPAL"]
    text_names = [
        "text_basic",
        "text_path",
        "text_many",
        "text_huge_x",
        "text_css_import",
        "text_huge_len",
        "text_external_href",
    ]
    text_gids = add_extra_glyphs(font, text_names, 0x1F620)
    text_basic_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<text x="2" y="80" font-size="60" fill="#00ff00">M'
        '<tspan fill="#ff0000">M</tspan></text>'
        "</svg>"
    ).encode("ascii")
    text_path_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<defs><path id="p" d="M0,50 L100,50"/></defs>'
        '<text x="0" y="50" font-size="20" fill="#00ff00">'
        '<textPath href="#p">M</textPath></text>'
        "</svg>"
    ).encode("ascii")
    text_many_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<text x="0" y="50" font-size="5" fill="#00ff00">'
        + "M" * 300
        + "</text></svg>"
    ).encode("ascii")
    text_huge_x_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<text x="100000000" y="50" font-size="20" fill="#00ff00">M</text>'
        "</svg>"
    ).encode("ascii")
    text_css_import_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<defs><style>@import url("https://example.com/a.css");</style></defs>'
        '<text x="10" y="50" font-size="20" fill="#00ff00">M</text>'
        "</svg>"
    ).encode("ascii")
    text_huge_len_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<text x="10" y="50" font-size="20" textLength="100000000" '
        'fill="#00ff00">M</text>'
        "</svg>"
    ).encode("ascii")
    text_external_href_doc = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" '
        'viewBox="0 0 100 100">'
        '<use href="https://example.com/a.svg#glyph"/>'
        '<text x="10" y="50" font-size="20" fill="#00ff00">M</text>'
        "</svg>"
    ).encode("ascii")
    text_docs = [
        (text_gids["text_basic"], text_gids["text_basic"], text_basic_doc),
        (text_gids["text_path"], text_gids["text_path"], text_path_doc),
        (text_gids["text_many"], text_gids["text_many"], text_many_doc),
        (text_gids["text_huge_x"], text_gids["text_huge_x"], text_huge_x_doc),
        (
            text_gids["text_css_import"],
            text_gids["text_css_import"],
            text_css_import_doc,
        ),
        (
            text_gids["text_huge_len"],
            text_gids["text_huge_len"],
            text_huge_len_doc,
        ),
        (
            text_gids["text_external_href"],
            text_gids["text_external_href"],
            text_external_href_doc,
        ),
    ]
    font["SVG "] = RawTable("SVG ", svg_table(text_docs))
    # fontdb requires a PostScript name (name ID 6) to accept a face.
    font["name"].setName("XtervoColrTest-Regular", 6, 3, 1, 0x409)
    font["name"].setName("XtervoColrTest-Regular", 6, 1, 0, 0)
    out_text = os.path.join(FIXTURES, "svg-text-test.ttf")
    save_fixture(font, out_text)

    print(f"wrote {out_colr} ({os.path.getsize(out_colr)} bytes)")
    print(f"wrote {out_svg} ({os.path.getsize(out_svg)} bytes)")
    print(f"wrote {out_shared} ({os.path.getsize(out_shared)} bytes)")
    print(f"wrote {out_defs} ({os.path.getsize(out_defs)} bytes)")
    print(f"wrote {out_budget} ({os.path.getsize(out_budget)} bytes)")
    print(f"wrote {out_image} ({os.path.getsize(out_image)} bytes)")
    print(f"wrote {out_oversized} ({os.path.getsize(out_oversized)} bytes)")
    print(f"wrote {out_neg} ({os.path.getsize(out_neg)} bytes)")
    print(f"wrote {out_var} ({os.path.getsize(out_var)} bytes)")
    print(f"wrote {out_text} ({os.path.getsize(out_text)} bytes)")


if __name__ == "__main__":
    main()
