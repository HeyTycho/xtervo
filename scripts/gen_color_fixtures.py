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

Requires fontTools (dev host has 4.29.1). Fixture bytes are committed so the
Rust tests do not need Python/fontTools.
"""

import gzip
import os
import struct
from fontTools.ttLib import TTFont, newTable
from fontTools.ttLib.tables.DefaultTable import DefaultTable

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
    font.save(out_colr)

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
    doc_right_gzip = gzip.compress(doc_right_plain, mtime=0)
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
    font.save(out_svg)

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
    font.save(out_shared)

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
    font.save(out_defs)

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
    font.save(out_budget)

    # --- Oversized COLR v1 graph fixture ---
    font = TTFont(BASE)
    del font["COLR"]
    font["COLR"] = RawTable("COLR", colr_v1_oversized_table())
    out_oversized = os.path.join(FIXTURES, "colr-v1-oversized-test.ttf")
    font.save(out_oversized)

    print(f"wrote {out_colr} ({os.path.getsize(out_colr)} bytes)")
    print(f"wrote {out_svg} ({os.path.getsize(out_svg)} bytes)")
    print(f"wrote {out_shared} ({os.path.getsize(out_shared)} bytes)")
    print(f"wrote {out_defs} ({os.path.getsize(out_defs)} bytes)")
    print(f"wrote {out_budget} ({os.path.getsize(out_budget)} bytes)")
    print(f"wrote {out_oversized} ({os.path.getsize(out_oversized)} bytes)")


if __name__ == "__main__":
    main()
