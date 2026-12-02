"""Render res/zhidie/icon.svg into the PNG/ICO files the Windows build needs.

Run locally after changing icon.svg:  python -I res/zhidie/make_icons.py
Needs Pillow only. It understands just what icon.svg uses: one clip circle, a sun
circle, linear gradients and paths made of absolute M/C/L/Z commands.
Outputs go to res/zhidie/icons/ and are committed.
"""
import os
import re
import sys
import xml.etree.ElementTree as ET

from PIL import Image, ImageDraw

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "icons")
NS = {"s": "http://www.w3.org/2000/svg"}
SS = 2048  # supersampled canvas
K = SS / 512


def hex_rgb(h):
    h = h.lstrip("#")
    return tuple(int(h[i:i + 2], 16) for i in (0, 2, 4))


def path_points(d):
    toks = re.findall(r"[MCLZ]|-?\d+(?:\.\d+)?", d)
    pts, cur, i = [], (0.0, 0.0), 0
    while i < len(toks):
        c = toks[i]
        i += 1
        if c in ("M", "L"):
            cur = (float(toks[i]), float(toks[i + 1]))
            i += 2
            pts.append(cur)
        elif c == "C":
            p1 = (float(toks[i]), float(toks[i + 1]))
            p2 = (float(toks[i + 2]), float(toks[i + 3]))
            p3 = (float(toks[i + 4]), float(toks[i + 5]))
            i += 6
            for n in range(1, 41):
                t = n / 40
                a, b, cc, dd = (1 - t) ** 3, 3 * (1 - t) ** 2 * t, 3 * (1 - t) * t * t, t ** 3
                pts.append((a * cur[0] + b * p1[0] + cc * p2[0] + dd * p3[0],
                            a * cur[1] + b * p1[1] + cc * p2[1] + dd * p3[1]))
            cur = p3
    return [(x * K, y * K) for x, y in pts]


def gradient(stops, horizontal):
    c0, c1 = hex_rgb(stops[0]), hex_rgb(stops[1])
    line = Image.new("RGBA", (256, 1))
    for x in range(256):
        t = x / 255
        line.putpixel((x, 0), tuple(round(c0[j] + (c1[j] - c0[j]) * t) for j in range(3)) + (255,))
    img = line.resize((SS, 1))
    img = img.resize((SS, SS))
    return img if horizontal else img.rotate(-90, expand=False).transpose(Image.FLIP_LEFT_RIGHT)


def render_master():
    root = ET.parse(os.path.join(HERE, "icon.svg")).getroot()
    grads = {}
    for g in root.iter("{%s}linearGradient" % NS["s"]):
        stops = [s.get("stop-color") for s in g.findall("s:stop", NS)]
        grads[g.get("id")] = gradient(stops, g.get("x2") == "1")
    canvas = Image.new("RGBA", (SS, SS), (0, 0, 0, 0))
    group = root.find("s:g", NS)
    for el in group:
        tag = el.tag.split("}")[1]
        fill = el.get("fill")
        mask = Image.new("L", (SS, SS), 0)
        dr = ImageDraw.Draw(mask)
        if tag == "rect":
            dr.rectangle([0, 0, SS, SS], fill=255)
        elif tag == "circle":
            cx, cy, r = (float(el.get(a)) * K for a in ("cx", "cy", "r"))
            dr.ellipse([cx - r, cy - r, cx + r, cy + r], fill=255)
        elif tag == "path":
            dr.polygon(path_points(el.get("d")), fill=255)
        m = re.match(r"url\(#(.+)\)", fill or "")
        src = grads[m.group(1)] if m else Image.new("RGBA", (SS, SS), hex_rgb(fill) + (255,))
        canvas.paste(src, (0, 0), mask)
    clip = root.find("s:defs/s:clipPath/s:circle", NS)
    cx, cy, r = (float(clip.get(a)) * K for a in ("cx", "cy", "r"))
    cmask = Image.new("L", (SS, SS), 0)
    ImageDraw.Draw(cmask).ellipse([cx - r, cy - r, cx + r, cy + r], fill=255)
    out = Image.new("RGBA", (SS, SS), (0, 0, 0, 0))
    out.paste(canvas, (0, 0), cmask)
    return out


def main() -> int:
    os.makedirs(OUT, exist_ok=True)
    master = render_master()

    def sized(n):
        return master.resize((n, n), Image.LANCZOS)

    for name, size in [("icon.png", 512), ("32x32.png", 32), ("64x64.png", 64),
                       ("128x128.png", 128), ("128x128@2x.png", 256), ("mac-icon.png", 1024)]:
        sized(size).save(os.path.join(OUT, name))
    sized(256).save(os.path.join(OUT, "icon.ico"),
                    sizes=[(s, s) for s in (16, 24, 32, 48, 64, 128, 256)])
    sized(64).save(os.path.join(OUT, "tray-icon.ico"),
                   sizes=[(s, s) for s in (16, 24, 32, 48, 64)])
    print("written to", OUT)
    return 0


if __name__ == "__main__":
    sys.exit(main())
