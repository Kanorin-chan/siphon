"""Draws docs/img/waves.png from the clicks that `siphon air <output> <mic> 0.2 <folder>` recorded.
Each row is one real recorded click, the one closest to the middle of its row. python tools/wave_chart.py <folder> [out.png]"""
import glob, os, sys
import numpy as np
from PIL import Image, ImageDraw, ImageFont

ROWS = [("Windows alone", "Windows alone", "#f0d597"), ("Sonar", "Sonar", "#a0aaa4"), ("ours Game", "Siphon", "#46b07a"), ("ours Game low latency", "Siphon, low latency", "#46b07a")]
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
S, W, X0, X1, LEN = 2, 900, 200, 860, 9600
T0, T1 = 50.0, 140.0  # ms shown

def load(folder, name):
    f = [p for p in glob.glob(os.path.join(folder, name + " *.f32")) if os.path.basename(p)[len(name) + 1:-4].replace(".", "").isdigit()]
    if len(f) != 1:
        sys.exit(f"need exactly one recording of '{name}', found {len(f)}")
    c = np.fromfile(f[0], np.float32).reshape(-1, LEN)
    return float(os.path.basename(f[0])[len(name) + 1:-4]), c - c.mean(axis=1, keepdims=True)

def typical(c):
    mid = np.median(np.abs(c), axis=0)
    return c[np.argmin([np.abs(np.abs(x) - mid).sum() for x in c])]

def main(folder, out):
    data = [(label, col, *load(folder, n)) for n, label, col in ROWS]
    alone, H = data[0][2], 100 + 92 * len(data) + 92
    im = Image.new("RGB", (W * S, H * S), "#10241b")
    d = ImageDraw.Draw(im)
    def text(x, y, t, size, weight, col, anchor="lm"):
        d.text((x * S, y * S), t, font=ImageFont.truetype(os.path.join(ROOT, "assets", f"Inter-{weight}.ttf"), size * S), fill=col, anchor=anchor)
    px = lambda ms: X0 + (X1 - X0) * (ms - T0) / (T1 - T0)
    text(36, 40, "The same click, recorded at the ear", 20, "SemiBold", "#f8faf7")
    text(36, 67, "Further left is sooner. Every row is drawn equally loud.", 14, "Medium", "#aab4ad")
    bottom = 100 + 92 * len(data)
    for ms in range(int(T0), int(T1) + 1, 10):
        d.line([px(ms) * S, 100 * S, px(ms) * S, bottom * S], fill="#1f3a2d", width=S)
        if ms % 20 == 0:
            text(px(ms), bottom + 16, f"{ms} ms", 12, "Medium", "#aab4ad", "mm")
    for i, (label, col, at, clicks) in enumerate(data):
        y, x = 146 + 92 * i, typical(clicks)
        x = x / np.abs(x).max()
        # Evenly spaced edges, each column one sample into the next so the line has no holes.
        edges = np.linspace(T0 * 48, T1 * 48, (X1 - X0) * S + 1).astype(int)
        for k in range(len(edges) - 1):
            seg = x[edges[k]:edges[k + 1] + 1]
            d.line([X0 * S + k, (y - 34 * seg.max()) * S - 1, X0 * S + k, (y - 34 * seg.min()) * S + 1], fill=col)
        text(X0 - 16, y - 9, label, 14, "Medium", "#dde3dd", "rm")
        text(X0 - 16, y + 11, f"{at:.1f} ms" if i == 0 else f"{at - alone:+.1f} ms".replace("-", "\u2212"), 13, "SemiBold", "#f8faf7", "rm")
    text(36, bottom + 46, f"Time since the app sent the click. Earbud held against a microphone, on one PC, {min(len(r[3]) for r in data)} clicks per row.", 12, "Medium", "#aab4ad")
    text(36, bottom + 66, "Each wave is one real recording, the most typical of its row.", 12, "Medium", "#aab4ad")
    im.save(out, optimize=True)

if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else os.path.join(ROOT, "docs", "img", "waves.png"))
