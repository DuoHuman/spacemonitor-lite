"""Draws SpaceMonitor Lite's icon: a map of the disk (treemap tiles) on a dark rounded square.

    python scripts/make-icon.py

Writes crates/sm-lite/assets/app.ico (16-256 px, the exe's icon) and app-64.rgba (64x64 raw
RGBA, the window icon). Needs Pillow. Run it again after changing the drawing.
"""

import pathlib

from PIL import Image, ImageDraw

OUT = pathlib.Path(__file__).resolve().parent.parent / "crates" / "sm-lite" / "assets"
BG = (24, 30, 42, 255)
# (x0, y0, x1, y1) in 0..1 of the inner square, and the tile's color: one large folder, two
# middle ones, three small ones, as a treemap draws them.
TILES = [
    ((0.00, 0.00, 0.60, 1.00), (108, 142, 239, 255)),
    ((0.60, 0.00, 1.00, 0.55), (95, 184, 168, 255)),
    ((0.60, 0.55, 0.82, 1.00), (224, 168, 92, 255)),
    ((0.82, 0.55, 1.00, 0.78), (164, 154, 217, 255)),
    ((0.82, 0.78, 1.00, 1.00), (214, 139, 109, 255)),
]


def draw(n: int) -> Image.Image:
    s = 4  # supersampling for smooth edges
    N = n * s
    img = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle((0, 0, N - 1, N - 1), radius=int(N * 0.22), fill=BG)
    pad = N * 0.17
    gap = max(N * 0.035, s)
    inner = N - 2 * pad
    for (x0, y0, x1, y1), color in TILES:
        box = (pad + x0 * inner + gap / 2, pad + y0 * inner + gap / 2, pad + x1 * inner - gap / 2, pad + y1 * inner - gap / 2)
        d.rounded_rectangle(box, radius=int(N * 0.04), fill=color)
    return img.resize((n, n), Image.LANCZOS)


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    big = draw(256)
    big.save(OUT / "app.ico", sizes=[(16, 16), (20, 20), (24, 24), (32, 32), (40, 40), (48, 48), (64, 64), (128, 128), (256, 256)])
    (OUT / "app-64.rgba").write_bytes(draw(64).tobytes())
    draw(256).save(OUT / "app-256.png")
    print(f"wrote {OUT / 'app.ico'}, app-64.rgba, app-256.png")


if __name__ == "__main__":
    main()
