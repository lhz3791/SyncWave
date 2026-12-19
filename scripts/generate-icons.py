#!/usr/bin/env python3
"""Regenerate desktop artwork from the single SVG using librsvg and Pillow."""
from pathlib import Path
from subprocess import run
from PIL import Image

root = Path(__file__).resolve().parent.parent
icons = root / 'src-tauri' / 'icons'
master = root / 'design' / 'logo-1024.png'
for size, out in [(32, icons / '32x32.png'), (128, icons / '128x128.png'),
                  (256, icons / '128x128@2x.png'), (1024, master)]:
    run(['rsvg-convert', '-w', str(size), '-h', str(size), '-o', out,
         root / 'scripts' / 'logo.svg'], check=True)
with Image.open(master) as image:
    image.save(icons / 'icon.ico', sizes=[(s, s) for s in (16, 24, 32, 48, 64, 128, 256)])
    image.save(icons / 'icon.icns')
