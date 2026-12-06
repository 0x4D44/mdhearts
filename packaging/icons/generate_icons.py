#!/usr/bin/env python3
"""Generate the mdhearts app icon set from code (original artwork).

Design: a rounded green "card table" tile holding a slightly tilted white playing
card with a red heart. Everything is drawn procedurally at 1024x1024 and
downsampled, so the output is reproducible and needs no source artwork.

Requires Pillow (pip install pillow). Run from anywhere:

    python3 packaging/icons/generate_icons.py

Outputs (next to this script):
    png/mdhearts-<size>.png   16..1024 px
    mdhearts.ico              Windows (16-256 px)
    mdhearts.icns             macOS (16-1024 px)
"""

from __future__ import annotations

import math
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

MASTER = 1024
SS = 2  # supersampling factor for smooth edges
PNG_SIZES = [16, 24, 32, 48, 64, 128, 256, 512, 1024]
ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]

FELT_TOP = (34, 139, 76)
FELT_BOTTOM = (14, 82, 44)
FELT_EDGE = (9, 56, 30)
CARD = (250, 248, 242)
CARD_EDGE = (200, 196, 186)
HEART = (214, 30, 48)
HEART_SHADE = (160, 16, 32)

OUT_DIR = Path(__file__).resolve().parent


def heart_points(
    cx: float, cy: float, scale: float, flip: bool = False, steps: int = 720
) -> list[tuple[float, float]]:
    """Classic parametric heart curve, centred on (cx, cy); flip turns it upside down."""
    sign = 1 if flip else -1
    pts = []
    for i in range(steps):
        t = 2 * math.pi * i / steps
        x = 16 * math.sin(t) ** 3
        y = 13 * math.cos(t) - 5 * math.cos(2 * t) - 2 * math.cos(3 * t) - math.cos(4 * t)
        # Curve spans x in [-16, 16], y in [-17, 12]; centre it vertically.
        pts.append((cx + x * scale, cy + sign * (y + 2.5) * scale))
    return pts


def vertical_gradient(size: int, top: tuple[int, int, int], bottom: tuple[int, int, int]) -> Image.Image:
    grad = Image.new("RGB", (1, size))
    for y in range(size):
        f = y / (size - 1)
        grad.putpixel((0, y), tuple(round(a + (b - a) * f) for a, b in zip(top, bottom)))
    return grad.resize((size, size))


def draw_master() -> Image.Image:
    n = MASTER * SS
    img = Image.new("RGBA", (n, n), (0, 0, 0, 0))

    # Felt tile (macOS-style rounded square with a small margin).
    margin = round(n * 0.06)
    radius = round(n * 0.2)
    mask = Image.new("L", (n, n), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        (margin, margin, n - margin, n - margin), radius=radius, fill=255
    )
    felt = vertical_gradient(n, FELT_TOP, FELT_BOTTOM).convert("RGBA")
    img.paste(felt, (0, 0), mask)
    ImageDraw.Draw(img).rounded_rectangle(
        (margin, margin, n - margin, n - margin),
        radius=radius,
        outline=FELT_EDGE,
        width=round(n * 0.012),
    )

    # Playing card on its own layer so it can be rotated.
    card_w, card_h = round(n * 0.50), round(n * 0.68)
    pad = round(n * 0.05)
    card = Image.new("RGBA", (card_w + 2 * pad, card_h + 2 * pad), (0, 0, 0, 0))
    cd = ImageDraw.Draw(card)
    cd.rounded_rectangle(
        (pad, pad, pad + card_w, pad + card_h),
        radius=round(card_w * 0.1),
        fill=CARD,
        outline=CARD_EDGE,
        width=round(n * 0.006),
    )
    ccx, ccy = card.width / 2, card.height / 2
    scale = card_w / 40
    cd.polygon(heart_points(ccx + scale * 0.6, ccy + scale * 0.8, scale), fill=HEART_SHADE)
    cd.polygon(heart_points(ccx, ccy, scale), fill=HEART)
    # Small corner pips.
    small = card_w / 210
    cd.polygon(heart_points(pad + card_w * 0.14, pad + card_h * 0.11, small), fill=HEART)
    cd.polygon(
        heart_points(pad + card_w * 0.86, pad + card_h * 0.89, small, flip=True), fill=HEART
    )

    card = card.rotate(-8, resample=Image.BICUBIC, expand=True)

    # Drop shadow under the card.
    shadow = Image.new("RGBA", card.size, (0, 0, 0, 0))
    shadow.putalpha(card.getchannel("A").point(lambda a: a * 0.45))
    shadow = shadow.filter(ImageFilter.GaussianBlur(n * 0.015))
    ox = (n - card.width) // 2
    oy = (n - card.height) // 2
    img.alpha_composite(shadow, (ox + round(n * 0.015), oy + round(n * 0.025)))
    img.alpha_composite(card, (ox, oy))

    return img.resize((MASTER, MASTER), Image.LANCZOS)


def main() -> None:
    master = draw_master()
    png_dir = OUT_DIR / "png"
    png_dir.mkdir(exist_ok=True)
    for size in PNG_SIZES:
        master.resize((size, size), Image.LANCZOS).save(png_dir / f"mdhearts-{size}.png", optimize=True)
    master.save(OUT_DIR / "mdhearts.ico", sizes=[(s, s) for s in ICO_SIZES])
    master.save(OUT_DIR / "mdhearts.icns")
    print(f"wrote icons to {OUT_DIR}")


if __name__ == "__main__":
    main()
