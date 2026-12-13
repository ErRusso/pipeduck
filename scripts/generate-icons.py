#!/usr/bin/env python3
"""Generate PipeDuck icons from the SVG sources.

The sources are in assets/icons:
  * source-pipeduck.svg           full logo with wordmark (1024x1024)
  * source-pipeduck-mark.svg      application and tray icon
  * source-pipeduck-symbolic.svg  monochrome glyph

This script produces:
  * source-pipeduck.png, the full logo used by the README
  * hicolor application and symbolic icons
  * StatusNotifierItem ARGB pixmaps for idle and active states

Each size is rendered directly from the vector source.

Requires rsvg-convert (librsvg) and Pillow:
    python3 -m pip install pillow
"""

from __future__ import annotations

import io
import subprocess
from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
ICONS = ROOT / "assets" / "icons"
FULL = ICONS / "source-pipeduck.svg"
MARK = ICONS / "source-pipeduck-mark.svg"
SYMBOLIC = ICONS / "source-pipeduck-symbolic.svg"

# Green "ducking" dot in the bottom-right corner, in the 512x512 space of the mark.
ACTIVE_DOT = (
    '<circle cx="420" cy="420" r="92" fill="#06101a"/>'
    '<circle cx="420" cy="420" r="78" fill="#2ee66b"/>'
)

HICOLOR_SIZES = (16, 22, 24, 32, 48, 64, 128, 256, 512)
PIXMAP_SIZES = (16, 22, 24, 32, 48, 64)


def render(svg: str, size: int) -> Image.Image:
    result = subprocess.run(
        ["rsvg-convert", "--width", str(size), "--height", str(size)],
        input=svg.encode(),
        capture_output=True,
        check=True,
    )
    return Image.open(io.BytesIO(result.stdout)).convert("RGBA")


def write_argb(image: Image.Image, path: Path) -> None:
    data = image.tobytes()
    payload = bytearray(len(data))
    for index in range(0, len(data), 4):
        r, g, b, a = data[index : index + 4]
        payload[index : index + 4] = (a, r, g, b)
    path.write_bytes(payload)


def main() -> None:
    full = FULL.read_text()
    mark = MARK.read_text()
    active = mark.replace("</svg>", f"{ACTIVE_DOT}</svg>")
    symbolic = SYMBOLIC.read_text()

    render(full, 1024).save(ICONS / "source-pipeduck.png", optimize=True)

    for size in HICOLOR_SIZES:
        directory = ICONS / "hicolor" / f"{size}x{size}" / "apps"
        directory.mkdir(parents=True, exist_ok=True)
        render(mark, size).save(directory / "pipeduck.png", optimize=True)
        render(symbolic, size).save(directory / "pipeduck-symbolic.png", optimize=True)

    pixmap_directory = ICONS / "pixmap"
    pixmap_directory.mkdir(parents=True, exist_ok=True)
    for size in PIXMAP_SIZES:
        write_argb(render(mark, size), pixmap_directory / f"pipeduck-{size}.argb")
        write_argb(render(active, size), pixmap_directory / f"pipeduck-on-{size}.argb")


if __name__ == "__main__":
    main()
