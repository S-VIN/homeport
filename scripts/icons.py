#!/usr/bin/env python3
"""Render PNG icons from the SVG sources in assets/logos (needs ImageMagick with librsvg)."""
import subprocess
from pathlib import Path

LOGOS = Path(__file__).resolve().parent.parent / 'assets/logos'


def render(svg: str, png: str, size: int) -> None:
    subprocess.run(['magick', '-background', 'none', '-density', str(72 * size // 128),
                    LOGOS / svg, '-resize', f'{size}x{size}', '-define', 'png:bit-depth=8', LOGOS / png], check=True)


for color in ('blue', 'green', 'red'):
    render(f'tray-{color}.svg', f'{color}.png', 64)
render('homeport-blue.svg', 'homeport-blue-512.png', 512)
