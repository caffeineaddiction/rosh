#!/usr/bin/env python3
"""Draws the rosh icon (a prompt: `>_`) and writes it in every format the
platforms want:

    assets/icon.svg       the same drawing as vector, for editing and the web
    assets/icon.png       1024 px, full square
    assets/icon.ico       Windows: 16 to 256 px, embedded in rosh.exe by build.rs
    assets/icon.icns      macOS: the drawing inside Apple's margin, for rosh.app

Run it from anywhere: `python3 tools/make_icon.py`. It needs Pillow.
`--prompt '$'` draws `$_` instead.
"""

import argparse
import pathlib

from PIL import Image, ImageDraw, ImageFont

SIZE = 1024  # the drawing's own units
SCALE = 2  # drawn this much larger, then scaled down: smooth edges

BACKGROUND_TOP = (0x23, 0x28, 0x34)
BACKGROUND_BOTTOM = (0x12, 0x15, 0x1B)
BORDER = (0x3A, 0x41, 0x52)
PROMPT = (0xE6, 0xE9, 0xEF)
CURSOR = (0xF0, 0xC6, 0x74)  # the cursor colour of wash's theme

RADIUS = 228  # corners of the square
STROKE = 96  # thickness of the prompt and height of the cursor
# The chevron's three points and the cursor's box. Both stand on y = 742.
CHEVRON = [(292, 326), (500, 510), (292, 694)]
CURSOR_BOX = (566, 646, 800, 742)
CURSOR_RADIUS = 22


def draw(prompt: str) -> Image.Image:
    s = SCALE
    size = SIZE * s
    # Background: a vertical gradient, cut to a rounded square.
    gradient = Image.new("RGB", (1, size))
    for y in range(size):
        t = y / (size - 1)
        gradient.putpixel((0, y), tuple(round(a + (b - a) * t) for a, b in zip(BACKGROUND_TOP, BACKGROUND_BOTTOM)))
    gradient = gradient.resize((size, size))
    mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, size - 1, size - 1), RADIUS * s, fill=255)
    icon = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    icon.paste(gradient, (0, 0), mask)

    pen = ImageDraw.Draw(icon)
    inset = 6 * s
    pen.rounded_rectangle((inset, inset, size - 1 - inset, size - 1 - inset), (RADIUS - 6) * s, outline=BORDER, width=12 * s)

    if prompt == ">":
        points = [(x * s, y * s) for x, y in CHEVRON]
        pen.line(points, fill=PROMPT, width=STROKE * s, joint="curve")
        r = STROKE * s / 2
        for x, y in points:  # round ends and a round corner
            pen.ellipse((x - r, y - r, x + r, y + r), fill=PROMPT)
    else:
        font = ImageFont.truetype(find_bold_mono(), 560 * s)
        left, top, right, bottom = pen.textbbox((0, 0), prompt, font=font)
        # Stand the character on the cursor's line, in the chevron's place.
        x = (CHEVRON[0][0] + CHEVRON[1][0]) / 2 * s - (left + right) / 2
        y = CURSOR_BOX[3] * s - bottom + 40 * s
        pen.text((x, y), prompt, font=font, fill=PROMPT)

    pen.rounded_rectangle(tuple(v * s for v in CURSOR_BOX), CURSOR_RADIUS * s, fill=CURSOR)
    return icon.resize((SIZE, SIZE), Image.LANCZOS)


def find_bold_mono() -> str:
    for path in (
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf",
        "/usr/share/fonts/dejavu/DejaVuSansMono-Bold.ttf",
        "/System/Library/Fonts/Menlo.ttc",
        "C:/Windows/Fonts/consolab.ttf",
    ):
        if pathlib.Path(path).exists():
            return path
    raise SystemExit("no bold monospace font found for a prompt other than '>'")


def svg(prompt: str) -> str:
    c = lambda rgb: "#%02x%02x%02x" % rgb
    if prompt == ">":
        points = " ".join(f"{x},{y}" for x, y in CHEVRON)
        mark = (
            f'<polyline points="{points}" fill="none" stroke="{c(PROMPT)}" '
            f'stroke-width="{STROKE}" stroke-linecap="round" stroke-linejoin="round"/>'
        )
    else:
        x = (CHEVRON[0][0] + CHEVRON[1][0]) / 2
        mark = (
            f'<text x="{x}" y="{CURSOR_BOX[3]}" text-anchor="middle" font-size="560" font-weight="bold" '
            f'font-family="DejaVu Sans Mono, Menlo, Consolas, monospace" fill="{c(PROMPT)}">{prompt}</text>'
        )
    x0, y0, x1, y1 = CURSOR_BOX
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {SIZE} {SIZE}">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="{c(BACKGROUND_TOP)}"/>
      <stop offset="1" stop-color="{c(BACKGROUND_BOTTOM)}"/>
    </linearGradient>
  </defs>
  <rect width="{SIZE}" height="{SIZE}" rx="{RADIUS}" fill="url(#bg)"/>
  <rect x="12" y="12" width="{SIZE - 24}" height="{SIZE - 24}" rx="{RADIUS - 12}" fill="none" stroke="{c(BORDER)}" stroke-width="12"/>
  {mark}
  <rect x="{x0}" y="{y0}" width="{x1 - x0}" height="{y1 - y0}" rx="{CURSOR_RADIUS}" fill="{c(CURSOR)}"/>
</svg>
"""


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--prompt", default=">", help="the character before the cursor (default: >)")
    parser.add_argument("--out", default=None, help="directory to write to (default: assets/ next to tools/)")
    args = parser.parse_args()
    out = pathlib.Path(args.out) if args.out else pathlib.Path(__file__).resolve().parent.parent / "assets"
    out.mkdir(parents=True, exist_ok=True)

    icon = draw(args.prompt)
    (out / "icon.svg").write_text(svg(args.prompt))
    icon.save(out / "icon.png")
    icon.save(out / "icon.ico", sizes=[(n, n) for n in (16, 20, 24, 32, 40, 48, 64, 128, 256)])
    # Apple's icons leave a margin: the shape is 824 of 1024 wide.
    padded = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    padded.paste(icon.resize((824, 824), Image.LANCZOS), (100, 100))
    padded.save(out / "icon.icns")
    print(f"wrote icon.svg, icon.png, icon.ico and icon.icns to {out}")


if __name__ == "__main__":
    main()
