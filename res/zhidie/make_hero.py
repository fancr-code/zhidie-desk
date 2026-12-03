"""Render flutter/assets/zhidie_hero.png: soft mist blobs in the logo palette."""
import random
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter

W, H = 1280, 480
S = W / 560
img = Image.new("RGB", (W, H), "#1B3F86")
layer = Image.new("RGBA", (W, H), (0, 0, 0, 0))
d = ImageDraw.Draw(layer)
blobs = [  # x, y, w, h (mockup px), colour, alpha
    (-40, -60, 260, 220, (138, 205, 185), 215),
    (150, 60, 240, 200, (31, 143, 166), 230),
    (330, -50, 260, 200, (201, 232, 223), 190),
    (320, 120, 220, 180, (46, 139, 122), 230),
    (30, 140, 180, 150, (27, 47, 143), 235),
    (440, 40, 160, 150, (138, 205, 185), 120),
    (190, -90, 200, 170, (61, 86, 196), 200),
    (250, -40, 130, 110, (138, 205, 185), 110),
]
for x, y, w, h, c, a in blobs:
    d.ellipse([x * S, y * S, (x + w) * S, (y + h) * S], fill=c + (a,))
layer = layer.filter(ImageFilter.GaussianBlur(80))
img = Image.alpha_composite(img.convert("RGBA"), layer)
rnd = random.Random(7)
grain = Image.new("L", (W, H))
grain.putdata([128 + rnd.randint(-5, 5) for _ in range(W * H)])
img = Image.blend(img, Image.merge("RGBA", (grain, grain, grain, Image.new("L", (W, H), 255))), 0.035)
out = Path(__file__).resolve().parents[2] / "flutter" / "assets" / "zhidie_hero.png"
img.convert("RGB").save(out, optimize=True)
print(out, out.stat().st_size)
