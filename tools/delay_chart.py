"""Draws docs/img/delay.png from the `air` test: 17 December 2026, one run, 20 clicks per row, app to ear in ms."""
import os
from PIL import Image, ImageDraw, ImageFont

ALONE = 72.8  # Windows by itself. The bars show what comes on top.
ROWS = [("Sonar", 114.0, "#a0aaa4"), ("Siphon", 89.0, "#46b07a"), ("Siphon, low latency", 76.8, "#46b07a")]
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
S = 2  # drawn at twice the size it is shown
W, H, X0, FULL = 900, 306, 218, 560

def font(size, weight):
    return ImageFont.truetype(os.path.join(ROOT, "assets", f"Inter-{weight}.ttf"), size * S)

im = Image.new("RGB", (W * S, H * S), "#10241b")
d = ImageDraw.Draw(im)
def text(x, y, t, size, weight, col, anchor="lm"):
    d.text((x * S, y * S), t, font=font(size, weight), fill=col, anchor=anchor)

text(36, 40, "Delay added to game sound", 20, "SemiBold", "#f8faf7")
text(36, 67, "From the app to your ear. Shorter is better.", 14, "Medium", "#aab4ad")
top = max(ms for _, ms, _ in ROWS) - ALONE
for i, (name, ms, col) in enumerate(ROWS):
    y, add = 116 + i * 46, ms - ALONE
    end = X0 + FULL * add / top
    text(X0 - 16, y, name, 14, "Medium", "#dde3dd", "rm")
    d.rounded_rectangle([X0 * S, (y - 12) * S, end * S, (y + 12) * S], 4 * S, fill=col, corners=(False, True, True, False))
    text(end + 12, y, f"{add:.1f} ms", 15, "SemiBold", "#f8faf7")
d.line([X0 * S, 94 * S, X0 * S, 230 * S], fill="#4a544e", width=S)
text(36, 260, "Measured with an earbud held against a microphone, 20 clicks per row, on one PC, 17 December 2026.", 12, "Medium", "#aab4ad")
text(36, 280, f"Windows alone took {ALONE} ms in the same test. That part is not shown.", 12, "Medium", "#aab4ad")
im.save(os.path.join(ROOT, "docs", "img", "delay.png"), optimize=True)
