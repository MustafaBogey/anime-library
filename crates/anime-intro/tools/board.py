"""Side-by-side comparison board: the approved film (left) and the Rune port (right).

    python -I tools/board.py [--frames docs/frames] [--out docs/comparison-board.png] [--crop x,y,w,h]

Reads docs/frames/film/t<T>.png and docs/frames/rune/t<T>.png (1920x1080 each), prints the
mean absolute difference per frame (0-255, all channels) and the brightest-region error, and
writes a board with one row per moment.
"""
import argparse
import os
import sys

from PIL import Image, ImageChops, ImageDraw, ImageFont, ImageStat

TIMES = ["0.47", "1.40", "2.33", "2.53", "2.80", "3.72", "4.18", "4.85", "5.60", "6.52", "6.98"]


def font(size):
    for name in ("segoeui.ttf", "arial.ttf"):
        try:
            return ImageFont.truetype(name, size)
        except OSError:
            pass
    return ImageFont.load_default()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--frames", default="docs/frames")
    ap.add_argument("--out", default="docs/comparison-board.png")
    ap.add_argument("--crop", default=None, help="x,y,w,h in film pixels: compare a detail")
    ap.add_argument("--width", type=int, default=880, help="width of each panel")
    ap.add_argument("--diff", default=None, help="also write amplified difference images here")
    args = ap.parse_args()

    crop = tuple(int(v) for v in args.crop.split(",")) if args.crop else None
    pw = args.width
    src_w, src_h = (crop[2], crop[3]) if crop else (1920, 1080)
    ph = round(pw * src_h / src_w)
    label_h = 34
    gap = 8
    rows = []
    report = []
    for t in TIMES:
        fp = os.path.join(args.frames, "film", f"t{t}.png")
        rp = os.path.join(args.frames, "rune", f"t{t}.png")
        if not (os.path.exists(fp) and os.path.exists(rp)):
            continue
        a = Image.open(fp).convert("RGB")
        b = Image.open(rp).convert("RGB")
        if b.size != a.size:
            b = b.resize(a.size, Image.LANCZOS)
        if crop:
            box = (crop[0], crop[1], crop[0] + crop[2], crop[1] + crop[3])
            a, b = a.crop(box), b.crop(box)
        d = ImageChops.difference(a, b)
        mad = sum(ImageStat.Stat(d).mean) / 3.0
        p99 = sorted(d.convert("L").get_flattened_data())[int(0.99 * a.size[0] * a.size[1])]
        la = sum(ImageStat.Stat(a.convert("L")).mean) / 1.0
        lb = sum(ImageStat.Stat(b.convert("L")).mean) / 1.0
        report.append((t, mad, p99, la, lb))
        if args.diff:
            os.makedirs(args.diff, exist_ok=True)
            d.point(lambda v: min(255, v * 4)).save(os.path.join(args.diff, f"diff{t}.png"))
        rows.append((t, a.resize((pw, ph), Image.LANCZOS), b.resize((pw, ph), Image.LANCZOS), mad, la, lb))

    if not rows:
        sys.exit("no frame pairs found")
    head = 56
    W = 2 * pw + 3 * gap
    H = head + len(rows) * (ph + label_h + gap) + gap
    board = Image.new("RGB", (W, H), (14, 13, 20))
    dr = ImageDraw.Draw(board)
    f_head, f_lab = font(26), font(18)
    title = "Violet Eclipse — approved film (left) | Rune port, live renderer (right)"
    if crop:
        title += f"   detail {crop}"
    dr.text((gap, 14), title, fill=(230, 224, 250), font=f_head)
    y = head
    for t, a, b, mad, la, lb in rows:
        dr.text((gap, y + 6), f"t = {t} s   film", fill=(200, 190, 235), font=f_lab)
        dr.text((2 * gap + pw, y + 6), f"t = {t} s   Rune      mean |diff| {mad:.2f}/255   luma {la:.1f} vs {lb:.1f}", fill=(200, 190, 235), font=f_lab)
        y += label_h
        board.paste(a, (gap, y))
        board.paste(b, (2 * gap + pw, y))
        y += ph + gap
    os.makedirs(os.path.dirname(args.out) or ".", exist_ok=True)
    board.save(args.out)
    print(f"board: {args.out} ({W}x{H})")
    for t, mad, p99, la, lb in report:
        print(f"t={t:>5}  mean|diff|={mad:5.2f}  p99={p99:3d}  luma film {la:6.2f}  rune {lb:6.2f}")


if __name__ == "__main__":
    main()
