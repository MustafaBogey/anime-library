"""Ink bounds of each text line (wordmark, katakana, tagline) in film vs Rune frames."""
import sys
from PIL import Image
BANDS = {"word": (610, 730), "kana": (745, 780), "tag": (805, 850)}
def bounds(path, band, thr):
    im = Image.open(path).convert("L"); px = im.load()
    xs = [x for x in range(300, 1620) for y in range(band[0], band[1], 1) if px[x, y] > thr]
    ys = [y for y in range(band[0], band[1]) for x in range(300, 1620, 2) if px[x, y] > thr]
    return (min(xs), max(xs), min(ys), max(ys)) if xs else None
t = sys.argv[1] if len(sys.argv) > 1 else "5.60"
for name, band in BANDS.items():
    thr = 90
    print(name, "film", bounds(f"docs/frames/film/t{t}.png", band, thr), "rune", bounds(f"docs/frames/rune/t{t}.png", band, thr))
