#!/usr/bin/env python3
"""Generate the NSIS installer brand bitmaps from the Diasi logo.

The installer has exactly one visible surface — the progress page — and
its only brand carrier is the MUI header bitmap (150x57). This script
builds that bitmap from `assets/logo/diasi-logo.png`:

- the logo ships as a render on an opaque white background, so the
  mascot is cut out with a border-connected flood matte (interior
  whites — belly, eye rings — stay opaque), edges feathered and
  decontaminated against white;
- the cut-out head is composited on the flat near-black brand block
  (#0e0e0e, the desktop app's panel colour) next to the "Dias" wordmark.

No version number is baked in: the bitmap must survive every release.

Usage:  python3 scripts/generate-installer-assets.py
Output: apps/desktop/src-tauri/installer/header.bmp  (150x57, BMP 24-bit)
        /tmp/installer-assets/header-preview.png    (same pixels, for review)
"""

from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFont
from scipy import ndimage

REPO = Path(__file__).resolve().parent.parent
LOGO = REPO / "assets" / "logo" / "diasi-logo.png"
OUT_BMP = REPO / "apps/desktop" / "src-tauri" / "installer" / "header.bmp"
PREVIEW_DIR = Path("/tmp/installer-assets")

W, H = 150, 57
BLOCK = (14, 14, 14)          # #0e0e0e — app panel colour
WORDMARK = (245, 245, 245)    # #f5f5f5 — app primary text
FONT_CANDIDATES = [
    "/usr/share/fonts/truetype/noto/NotoSans-SemiBold.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
]

# Head crop in fractions of the 1600x1600 logo: ears + antenna at the
# top, chin just below the beak. The face (glasses) sits centred.
CROP = (0.185, 0.045, 0.815, 0.575)
HEAD_H = 50                    # px tall on the header block
HEAD_X = 5                     # left margin
TEXT_X = 66                    # wordmark left edge


def cut_out_mascot(logo: Image.Image) -> Image.Image:
    """RGBA mascot with the white background removed by flood matte."""
    rgb = np.asarray(logo.convert("RGB")).astype(np.float32)
    near_white = rgb.min(axis=2) > 240
    labels, _ = ndimage.label(near_white)
    border = set(np.unique(np.concatenate([
        labels[0, :], labels[-1, :], labels[:, 0], labels[:, -1],
    ]))) - {0}
    background = np.isin(labels, list(border))

    alpha = np.where(background, 0.0, 255.0)
    alpha = ndimage.gaussian_filter(alpha, sigma=2.0)
    a = (alpha / 255.0)[..., None]
    # Undo the white blend on feathered edge pixels so the fur does not
    # get a white halo on the dark block.
    clean = np.clip((rgb - (1.0 - a) * 255.0) / np.maximum(a, 1e-3), 0, 255)
    clean = np.where(a > 0.01, clean, 0)
    out = np.dstack([clean, alpha]).astype(np.uint8)
    return Image.fromarray(out, "RGBA")


def main() -> None:
    logo = Image.open(LOGO)
    mascot = cut_out_mascot(logo)
    w, h = mascot.size
    head = mascot.crop((int(CROP[0] * w), int(CROP[1] * h),
                        int(CROP[2] * w), int(CROP[3] * h)))
    head = head.resize((round(head.width * HEAD_H / head.height), HEAD_H),
                       Image.LANCZOS)

    canvas = Image.new("RGB", (W, H), BLOCK)
    canvas.paste(head, (HEAD_X, (H - HEAD_H) // 2), head)

    draw = ImageDraw.Draw(canvas)
    font_path = next(p for p in FONT_CANDIDATES if Path(p).exists())
    font = ImageFont.truetype(font_path, 21)
    # Slight letter-spacing, drawn per glyph.
    x = TEXT_X
    for ch in "Dias":
        draw.text((x, H // 2), ch, font=font, fill=WORDMARK, anchor="lm")
        x += round(draw.textlength(ch, font=font)) + 1

    OUT_BMP.parent.mkdir(parents=True, exist_ok=True)
    canvas.save(OUT_BMP, format="BMP")
    PREVIEW_DIR.mkdir(parents=True, exist_ok=True)
    canvas.save(PREVIEW_DIR / "header-preview.png")
    print(f"wrote {OUT_BMP} ({OUT_BMP.stat().st_size} bytes)")
    print(f"preview: {PREVIEW_DIR / 'header-preview.png'}")


if __name__ == "__main__":
    main()
