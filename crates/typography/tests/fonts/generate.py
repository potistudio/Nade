"""Builds the color fonts the tests draw. Run from this directory:

    uv run --no-project --with fonttools --with pillow python generate.py

Every font has 1000 units per em. Glyph shapes are rectangles, so tests can name the color a
pixel must have.
"""

import gzip
import io

from fontTools.colorLib.builder import buildCOLR, buildCPAL
from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import newTable
from fontTools.ttLib.tables import otTables as ot
from fontTools.ttLib.tables.BitmapGlyphMetrics import SmallGlyphMetrics
from fontTools.ttLib.tables.C_B_D_T_ import cbdt_bitmap_format_17
from fontTools.ttLib.tables.E_B_D_T_ import ebdt_bitmap_format_1
from fontTools.ttLib.tables.E_B_L_C_ import (
    BitmapSizeTable,
    SbitLineMetrics,
    Strike,
    eblc_index_sub_table_1,
)
from fontTools.ttLib.tables.sbixGlyph import Glyph as SbixGlyph
from fontTools.ttLib.tables.sbixStrike import Strike as SbixStrike
from PIL import Image

RED, GREEN, BLUE = (1, 0, 0, 1), (0, 1, 0, 1), (0, 0, 1, 1)
YELLOW, BLACK = (1, 1, 0, 1), (0, 0, 0, 1)
FOREGROUND = 0xFFFF
FULL = (100, 0, 900, 800)
LEFT = (100, 0, 500, 800)
RIGHT = (500, 0, 900, 800)


def rect(box):
    pen = TTGlyphPen(None)
    if box:
        x0, y0, x1, y1 = box
        pen.moveTo((x0, y0))
        pen.lineTo((x0, y1))
        pen.lineTo((x1, y1))
        pen.lineTo((x1, y0))
        pen.closePath()
    return pen.glyph()


def font(family, shapes, cmap):
    order = [".notdef", *shapes]
    builder = FontBuilder(1000, isTTF=True)
    builder.setupGlyphOrder(order)
    builder.setupCharacterMap({ord(ch): name for ch, name in cmap.items()})
    builder.setupGlyf({name: rect(shapes.get(name)) for name in order})
    builder.setupHorizontalMetrics({name: (1000, (shapes.get(name) or [0])[0]) for name in order})
    builder.setupHorizontalHeader(ascent=800, descent=-200)
    builder.setupNameTable({"familyName": family, "styleName": "Regular"})
    builder.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
    builder.setupPost()
    # Same bytes on every run.
    builder.font.recalcTimestamp = False
    builder.font["head"].created = builder.font["head"].modified = 0
    return builder


def installable(builder, family):
    """The font database only takes fonts with a PostScript name."""
    name = family.replace(" ", "") + "-Regular"
    builder.setupNameTable({"familyName": family, "styleName": "Regular", "psName": name})


def solid(index, alpha=1.0):
    return {"Format": ot.PaintFormat.PaintSolid, "PaletteIndex": index, "Alpha": alpha}


def glyph(name, paint):
    return {"Format": ot.PaintFormat.PaintGlyph, "Glyph": name, "Paint": paint}


def line(*stops):
    return {"Extend": "pad", "ColorStop": [{"StopOffset": at, "PaletteIndex": index, "Alpha": 1.0} for at, index in stops]}


def colr():
    base = "ABCDEFGHIJKLM"
    shapes = {ch: None for ch in base}
    # "A" is a plain glyph, "B" also has a monochrome outline.
    shapes.update({"A": FULL, "B": FULL, "full": FULL, "left": LEFT, "right": RIGHT})
    # A symbol in color, in a font that is not made for emoji.
    builder = font("Nade Test COLR", shapes, {**{ch: ch for ch in base}, "\u2764": "B"})
    installable(builder, "Nade Test COLR")
    # "J" has no outline but a line that gives it a box, as many color fonts do.
    pen = TTGlyphPen(None)
    pen.moveTo((100, 0))
    pen.lineTo((900, 800))
    pen.closePath()
    builder.font["glyf"]["J"] = pen.glyph()
    linear = {
        "Format": ot.PaintFormat.PaintLinearGradient,
        "ColorLine": line((0.0, 0), (1.0, 1)),
        "x0": 100, "y0": 0, "x1": 900, "y1": 0, "x2": 100, "y2": 800,
    }
    radial = {
        "Format": ot.PaintFormat.PaintRadialGradient,
        "ColorLine": line((0.0, 0), (1.0, 1)),
        "x0": 500, "y0": 400, "r0": 0, "x1": 500, "y1": 400, "r1": 400,
    }
    # Counter-clockwise from +x: red in the first quarter turn, then green, then blue.
    sweep = {
        "Format": ot.PaintFormat.PaintSweepGradient,
        "ColorLine": line((0.0, 0), (0.25, 0), (0.25, 2), (0.5, 2), (0.5, 1), (1.0, 1)),
        "centerX": 500, "centerY": 400, "startAngle": 0, "endAngle": 360,
    }
    builder.font["COLR"] = buildCOLR(
        {
            "B": [("left", 0), ("right", 1)],
            "C": glyph("full", linear),
            "D": glyph("full", radial),
            "E": glyph("full", sweep),
            # The full square minus its left half.
            "F": {
                "Format": ot.PaintFormat.PaintComposite,
                "CompositeMode": "src_out",
                "SourcePaint": glyph("full", solid(0)),
                "BackdropPaint": glyph("left", solid(1)),
            },
            "G": [("left", FOREGROUND), ("right", 1)],
            # The left half moved onto the right half.
            "H": {
                "Format": ot.PaintFormat.PaintTranslate,
                "dx": 400, "dy": 0,
                "Paint": glyph("left", solid(2)),
            },
            "I": glyph("full", solid(0, 0.5)),
            "J": glyph("full", solid(0)),
            # Gradients with all of their stops in one place.
            "K": glyph("full", {**linear, "ColorLine": line((0.5, 0))}),
            "L": glyph("full", {**radial, "ColorLine": line((0.5, 0), (0.5, 1))}),
            # Red without red, inside one outline: nothing.
            "M": glyph(
                "full",
                {
                    "Format": ot.PaintFormat.PaintComposite,
                    "CompositeMode": "src_out",
                    "SourcePaint": solid(0),
                    "BackdropPaint": solid(1),
                },
            ),
        },
        glyphMap=builder.font.getReverseGlyphMap(),
    )
    builder.font["CPAL"] = buildCPAL([[RED, BLUE, GREEN], [GREEN, YELLOW, BLACK]])
    builder.save("colr.ttf")


def svg():
    builder = font("Nade Test SVG", {ch: None for ch in "ABCDEFGH"}, {ch: ch for ch in "ABCDEFGH"})
    builder.font["CPAL"] = buildCPAL([[RED, BLUE], [GREEN, YELLOW]])
    # y grows downwards from the baseline. Glyphs 1 and 2 share a (compressed) document.
    shared = (
        '<svg xmlns="http://www.w3.org/2000/svg">'
        '<g id="glyph1"><rect x="100" y="-800" width="400" height="800" fill="var(--color0, #000)"/>'
        '<rect x="500" y="-800" width="400" height="800" fill="currentColor"/></g>'
        '<g transform="translate(100 -800)"><path id="glyph2" d="M0 0H800V800H0Z" fill="#00f"/></g>'
        "</svg>"
    )
    # A document of its own size, scaled to the em square: one unit is 100 font units.
    scaled = (
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">'
        '<rect id="glyph3" x="1" y="-8" width="8" height="8" fill="lime"/></svg>'
    )
    # The id, and an effect, right on a shape.
    faded = (
        '<svg xmlns="http://www.w3.org/2000/svg">'
        '<path id="glyph4" opacity="0.5" d="M100 -800H900V0H100Z" fill="red"/></svg>'
    )
    # `color` on an element is what `currentColor` stands for inside.
    square = "M100 -800H900V0H100Z"
    colored = (
        '<svg xmlns="http://www.w3.org/2000/svg">'
        f'<g id="glyph5" color="var(--color1, red)"><path d="{square}" fill="currentColor"/></g></svg>'
    )
    # Glyph 8 draws an element that contains two other glyphs.
    nested = (
        '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">'
        f'<g id="both"><path id="glyph6" d="{square}" fill="red"/>'
        '<path id="glyph7" d="M500 -800H900V0H500Z" fill="currentcolor"/></g>'
        '<g id="glyph8"><use xlink:href="#both"/></g></svg>'
    )
    # fontTools only writes str documents; one of these is compressed.
    data = compile_svg(
        [
            (gzip.compress(shared.encode(), mtime=0), 1, 2),
            (scaled, 3, 3),
            (faded, 4, 4),
            (colored, 5, 5),
            (nested, 6, 8),
        ]
    )
    raw = newTable("SVG ")
    raw.compile = lambda _font: data
    builder.font["SVG "] = raw
    builder.save("svg.ttf")


def compile_svg(documents):
    import struct

    entries, blobs = b"", b""
    start = 2 + 12 * len(documents)
    for document, first, last in documents:
        blob = document if isinstance(document, bytes) else document.encode()
        entries += struct.pack(">HHLL", first, last, start + len(blobs), len(blob))
        blobs += blob
    return struct.pack(">HLL", 0, 10, 0) + struct.pack(">H", len(documents)) + entries + blobs


def png(size):
    """Red left half, blue right half."""
    image = Image.new("RGBA", (size, size), (255, 0, 0, 255))
    image.paste((0, 0, 255, 255), (size // 2, 0, size, size))
    out = io.BytesIO()
    image.save(out, "PNG")
    return out.getvalue()


def sbix():
    builder = font("Nade Test sbix", {"A": None}, {"A": "A"})
    table = builder.font["sbix"] = newTable("sbix")
    for ppem in (20, 100):
        strike = SbixStrike(ppem=ppem, resolution=72)
        # 80 % of an em, one tenth in from the left, on the baseline.
        strike.glyphs["A"] = SbixGlyph(
            glyphName="A", graphicType="png ", originOffsetX=ppem // 10, originOffsetY=0, imageData=png(ppem * 8 // 10)
        )
        strike.glyphs[".notdef"] = SbixGlyph(glyphName=".notdef")
        table.strikes[ppem] = strike
    builder.save("sbix.ttf")


def cbdt():
    builder = font("Nade Test CBDT", {"A": None, "B": None}, {"A": "A", "B": "B"})
    ppem, size = 100, 80
    metrics = SmallGlyphMetrics()
    metrics.height = metrics.width = metrics.BearingY = size
    metrics.BearingX, metrics.Advance = 10, ppem
    bitmap = cbdt_bitmap_format_17(None, None)
    bitmap.metrics, bitmap.imageData = metrics, png(size)
    # "B" is a grey bitmap: nothing to draw in color.
    grey = ebdt_bitmap_format_1(None, None)
    grey.metrics, grey.imageData = metrics, b"\xff" * (size * size)
    data = builder.font["CBDT"] = newTable("CBDT")
    data.version, data.strikeData = 3.0, [{"A": bitmap, "B": grey}]

    strike = Strike()
    strike.indexSubTables = []
    for name, image_format in (("A", 17), ("B", 1)):
        index = eblc_index_sub_table_1(None, None)
        index.names, index.indexFormat, index.imageFormat = [name], 1, image_format
        strike.indexSubTables.append(index)
    table = strike.bitmapSizeTable = BitmapSizeTable()
    for side in ("hori", "vert"):
        lines = SbitLineMetrics()
        for name in (
            "ascender", "descender", "widthMax", "caretSlopeNumerator", "caretSlopeDenominator",
            "caretOffset", "minOriginSB", "minAdvanceSB", "maxBeforeBL", "minAfterBL", "pad1", "pad2",
        ):
            setattr(lines, name, 0)
        setattr(table, side, lines)
    table.colorRef, table.ppemX, table.ppemY, table.bitDepth, table.flags = 0, ppem, ppem, 32, 1
    table.startGlyphIndex, table.endGlyphIndex = 1, 2
    location = builder.font["CBLC"] = newTable("CBLC")
    location.version, location.strikes = 3.0, [strike]
    builder.save("cbdt.ttf")


def emoji():
    """Like many emoji fonts, only draws keycaps and flags as ligatures: their parts are empty.

    "W" is an exception, drawn on its own and part of no flag.
    """
    parts = {"1": "one", "\u20e3": "cap", "\ufe0f": "selector", "\U0001F1EF": "J", "\U0001F1F5": "P", "\U0001F1FD": "X"}
    parts["\U0001F1FC"] = "W"
    shapes = {name: None for name in [*parts.values(), "keycap", "flag", "smile"]}
    builder = font("Nade Test Emoji", {**shapes, "full": FULL}, {**parts, "\U0001F600": "smile"})
    installable(builder, "Nade Test Emoji")
    builder.font["COLR"] = buildCOLR(
        {"keycap": [("full", 0)], "flag": [("full", 1)], "smile": [("full", 2)], "W": [("full", 1)]},
        glyphMap=builder.font.getReverseGlyphMap(),
        version=0,
    )
    builder.font["CPAL"] = buildCPAL([[RED, BLUE, YELLOW]])
    features = "feature ccmp { sub one selector cap by keycap; sub J P by flag; } ccmp;"
    addOpenTypeFeaturesFromString(builder.font, features)
    builder.save("emoji.ttf")


for build in (colr, svg, sbix, cbdt, emoji):
    build()
