"""Draws docs/img/delay.png from every full run of the `air` test: 17 December 2026 once, 27 December twice.
Runs with unfinished versions of Siphon are left out. App to ear, in ms."""
import os
from PIL import Image, ImageDraw, ImageFont

#        Windows alone, Sonar, Siphon, Siphon low latency
RUNS = [(72.8, 114.0, 89.0, 76.8), (90.0, 128.8, 101.0, 83.0), (73.0, 110.2, 94.0, 69.0)]
ROWS = [("Sonar", "#a0aaa4"), ("Siphon", "#46b07a"), ("Siphon, low latency", "#46b07a")]
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
S = 4  # drawn at four times the size it is shown, saved at two
W, H, X0, X1, LO, HI = 900, 330, 218, 770, -10, 45

im = Image.new("RGB", (W * S, H * S), "#10241b")
d = ImageDraw.Draw(im)
def text(x, y, t, size, weight, col, anchor="lm"):
    d.text((x * S, y * S), t, font=ImageFont.truetype(os.path.join(ROOT, "assets", f"Inter-{weight}.ttf"), size * S), fill=col, anchor=anchor)
def signed(v, digits=0):
    return "0" if v == 0 else f"{v:+.{digits}f}".replace("-", "\u2212")
px = lambda ms: X0 + (X1 - X0) * (ms - LO) / (HI - LO)

text(36, 40, "Delay added to game sound", 20, "SemiBold", "#f8faf7")
text(36, 67, "Compared with plain Windows, from the app to your ear. Further left is better.", 14, "Medium", "#aab4ad")
for ms in range(LO, HI + 1, 10):
    d.line([px(ms) * S, 96 * S, px(ms) * S, 236 * S], fill="#8d9790" if ms == 0 else "#1f3a2d", width=S)
    text(px(ms), 250, "Windows" if ms == 0 else f"{signed(ms)} ms", 12, "Medium", "#dde3dd" if ms == 0 else "#aab4ad", "mm")
for i, (name, col) in enumerate(ROWS):
    y = 118 + i * 48
    adds = sorted(r[i + 1] - r[0] for r in RUNS)
    text(X0 - 16, y, name, 14, "Medium", "#dde3dd", "rm")
    d.line([px(adds[0]) * S, y * S, px(adds[-1]) * S, y * S], fill=col, width=2 * S)
    for a in adds:
        for rad, c in ((8, "#10241b"), (6, col)):
            d.ellipse([(px(a) - rad) * S, (y - rad) * S, (px(a) + rad) * S, (y + rad) * S], fill=c)
    text(px(adds[-1]) + 18, y, f"{signed(adds[1], 1)} ms", 15, "SemiBold", "#f8faf7")
text(36, 286, "Each dot is one run of 20 clicks, the number is the middle one. Earbud held against a microphone, on one PC,", 12, "Medium", "#aab4ad")
text(36, 306, "17 and 27 December 2026. Below zero is possible because low latency mode skips Windows' own mixer.", 12, "Medium", "#aab4ad")
im.resize((W * 2, H * 2), Image.LANCZOS).save(os.path.join(ROOT, "docs", "img", "delay.png"), optimize=True)
