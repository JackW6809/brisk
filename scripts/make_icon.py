#!/usr/bin/env python3
"""Draws Brisk's app icon: a yellow road with vertex nodes, as iD draws a
selected road, on a blue tile, with speed streaks for "brisk".

Writes assets/icon.png (1024 x 1024) and assets/windows/brisk.ico. Needs Pillow:
    python3 -m pip install pillow
    python3 scripts/make_icon.py
"""

from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

S = 4  # supersampling factor, for smooth edges
N = 1024 * S
OUT = Path(__file__).resolve().parent.parent / "assets" / "icon.png"


def px(v):
    return int(round(v * S))


def bezier(p0, p1, p2, p3, steps=200):
    pts = []
    for i in range(steps + 1):
        t = i / steps
        u = 1 - t
        x = u**3 * p0[0] + 3 * u * u * t * p1[0] + 3 * u * t * t * p2[0] + t**3 * p3[0]
        y = u**3 * p0[1] + 3 * u * u * t * p1[1] + 3 * u * t * t * p2[1] + t**3 * p3[1]
        pts.append((x, y))
    return pts


def thick_line(draw, pts, width, colour):
    """A polyline with round joins and caps."""
    w = px(width)
    sp = [(px(x), px(y)) for x, y in pts]
    draw.line(sp, fill=colour, width=w, joint="curve")
    r = w / 2
    for x, y in (sp[0], sp[-1]):
        draw.ellipse([x - r, y - r, x + r, y + r], fill=colour)


def main():
    img = Image.new("RGBA", (N, N), (0, 0, 0, 0))

    # Tile on Apple's icon grid: an 824 px rounded square, centred.
    lo, hi, radius = 100, 924, 186
    shadow = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    ImageDraw.Draw(shadow).rounded_rectangle([px(lo), px(lo + 14), px(hi), px(hi + 14)], px(radius), fill=(0, 0, 0, 90))
    img.alpha_composite(shadow.filter(ImageFilter.GaussianBlur(px(18))))

    # Blue gradient, lighter at the top.
    grad = Image.new("RGBA", (N, N))
    top, bottom = (58, 140, 240), (16, 72, 176)
    gd = ImageDraw.Draw(grad)
    for y in range(N):
        t = y / (N - 1)
        gd.line([(0, y), (N, y)], fill=tuple(int(a + (b - a) * t) for a, b in zip(top, bottom)) + (255,))
    mask = Image.new("L", (N, N), 0)
    ImageDraw.Draw(mask).rounded_rectangle([px(lo), px(lo), px(hi), px(hi)], px(radius), fill=255)
    img.paste(grad, (0, 0), mask)

    # Faint map blocks in the background.
    blocks = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    bd = ImageDraw.Draw(blocks)
    for x0, y0, x1, y1 in [(160, 160, 340, 320), (160, 370, 290, 520), (660, 610, 860, 790), (770, 440, 870, 560)]:
        bd.rounded_rectangle([px(x0), px(y0), px(x1), px(y1)], px(22), fill=(255, 255, 255, 26))
    clipped = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    clipped.paste(blocks, (0, 0), mask)
    img.alpha_composite(clipped)

    draw = ImageDraw.Draw(img)

    # Speed streaks beside the road, parallel to it, trailing its leading end.
    d = (0.58, -0.81)  # direction of travel (towards the top-right node)
    n = (-0.81, -0.58)  # to the road's upper-left side
    base = (650, 470)
    for off, back, length, alpha in [(150, 0, 190, 160), (215, 40, 150, 120), (280, 80, 110, 85)]:
        cx = base[0] + n[0] * off - d[0] * back
        cy = base[1] + n[1] * off - d[1] * back
        a = (cx - d[0] * length / 2, cy - d[1] * length / 2)
        b = (cx + d[0] * length / 2, cy + d[1] * length / 2)
        layer = Image.new("RGBA", (N, N), (0, 0, 0, 0))
        thick_line(ImageDraw.Draw(layer), [a, b], 30, (255, 255, 255, alpha))
        img.alpha_composite(layer)  # blend; drawing directly would punch holes

    # The road: casing, then yellow fill (iD's selected-road look).
    road = bezier((300, 800), (420, 640), (560, 650), (620, 520)) + bezier((620, 520), (680, 390), (760, 330), (820, 240))[1:]
    thick_line(draw, road, 150, (40, 40, 48, 255))
    thick_line(draw, road, 112, (255, 214, 64, 255))
    # Centre line.
    dash = road[::12]
    layer = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    for i in range(0, len(dash) - 1, 2):
        thick_line(ImageDraw.Draw(layer), [dash[i], dash[i + 1]], 12, (255, 255, 255, 220))
    img.alpha_composite(layer)
    draw = ImageDraw.Draw(img)

    # Vertex nodes: white with a dark ring, ends a little larger.
    for (x, y), r in [(road[0], 46), (road[len(road) // 2], 40), (road[-1], 46)]:
        draw.ellipse([px(x - r), px(y - r), px(x + r), px(y + r)], fill=(40, 40, 48, 255))
        ri = r - 13
        draw.ellipse([px(x - ri), px(y - ri), px(x + ri), px(y + ri)], fill=(255, 255, 255, 255))

    img = img.resize((1024, 1024), Image.LANCZOS)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    img.save(OUT)
    print(f"wrote {OUT}")
    # The Windows exe icon, in the sizes Explorer and the taskbar ask for.
    ico = OUT.parent / "windows" / "brisk.ico"
    ico.parent.mkdir(parents=True, exist_ok=True)
    img.convert("RGBA").save(ico, sizes=[(s, s) for s in (16, 24, 32, 48, 64, 128, 256)])
    print(f"wrote {ico}")


if __name__ == "__main__":
    main()
