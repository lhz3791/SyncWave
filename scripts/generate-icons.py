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

# Monochrome masks at 4x for small native controls. The desktop logo above is unchanged.
symbols = root / 'src-tauri' / 'src' / 'native' / 'symbols'
symbols.mkdir(exist_ok=True)
for name, shape in {
    'windows': '<path d="M1 1h5.4v5.4H1zM7.6 1H13v5.4H7.6zM1 7.6h5.4V13H1zM7.6 7.6H13V13H7.6z"/>',
    'macos': '<path d="M7 3.3Q7 .6 9.8 .2Q9.7 2.9 7 3.3M12.5 4.6Q9.7 7.1 12.8 9.4C10.4 15.8 9.2 12.6 7.1 12.6S3.9 15.6 1.8 9.8C.2 5.5 2.6 2.2 6 3.7Q7 4.2 8.2 3.6Q10.8 2.5 12.5 4.6"/>',
    'linux': ('<path fill-rule="evenodd" d="M4 4C4-.8 10-.8 10 4C10 6 13 8 12.2 10.6L13.4 12.4L9 13.7L8.6 13H5.4L5 13.7L.6 12.4L1.8 10.6C1 8 4 6 4 4Z'
              'M4 10Q4 8 5.6 6Q7 7.3 8.4 6Q10 8 10 10L8.3 12H5.7Z'
              'M5.1 5L7 4.1L8.9 5L7 6ZM5.4 3.3a.55 .8 0 1 1 1.1 0a.55 .8 0 1 1-1.1 0M7.5 3.3a.55 .8 0 1 1 1.1 0a.55 .8 0 1 1-1.1 0"/>'),
    'computer': '<rect x="1" y="2" width="12" height="8" rx="1.2"/><path d="M7 10v2M4 12h6"/>',
    'folder': '<path d="M1 3a1 1 0 0 1 1-1h3l1.6 1.6H12a1 1 0 0 1 1 1V11a1 1 0 0 1-1 1H2a1 1 0 0 1-1-1ZM1 6h12"/>',
    'find': ('<path d="M5 2.5H2.2A1.2 1.2 0 0 0 1 3.7v5.1A1.2 1.2 0 0 0 2.2 10h8.6A1.2 1.2 0 0 0 12 8.8V8'
             'M6.5 10v2.5M4 12.5h5M8 1a5 5 0 0 1 5 5M8 3.5A2.5 2.5 0 0 1 10.5 6"/>'
             '<circle cx="8" cy="6" r=".8" fill="black" stroke="none"/>'),
    'pair': '<path d="M5 9l4-4M7 3l1-1a2.8 2.8 0 0 1 4 4l-2 2M7 11l-1 1a2.8 2.8 0 0 1-4-4l2-2"/>',
    'unpair': '<path d="M6.3 3.7L8 2a2.8 2.8 0 0 1 4 4L10.3 7.7M7.7 10.3L6 12a2.8 2.8 0 0 1-4-4l1.7-1.7M1.5 1.5l11 11"/>',
    'pending': ('<path d="M3.1 9.4a2.8 2.8 0 0 1 .3-5.5 3.9 3.9 0 0 1 7.4.8 2.4 2.4 0 0 1 .1 4.7"/>'
                '<path d="M7 6v6.6m-2.4-2.4L7 12.6l2.4-2.4"/>'),
    'search': '<circle cx="5.9" cy="5.9" r="4.9"/><path d="M9.5 9.5L13 13"/>',
    'chevron': '<path d="M2.5 5l4.5 4 4.5-4"/>',
    'power': '<path d="M7 1v5.5M3.5 3a5.5 5.5 0 1 0 7 0"/>',
    'check': '<path d="M1.5 7.5l3.5 3.4L12.5 3"/>',
    'close': '<path d="M2.5 2.5l9 9m0-9l-9 9"/>',
    'text': '<path d="M1 1.5h12M1 5h8M1 8.5h12M1 12h9"/>',
    'file': '<path d="M2 13V1h6l4 4v8zM8 1v4h4M4.5 7.5h5m-5 2.5H8"/>',
    'link': '<path d="M5.5 4.5l2.4-2.4A2.9 2.9 0 0 1 12 6.2L9.6 8.6M8.5 9.5l-2.4 2.4A2.9 2.9 0 0 1 2 7.8l2.4-2.4M5 9l4-4"/>',
    'image': ('<rect x="1" y="1.5" width="12" height="11" rx="1.5"/>'
              '<path d="M1.5 11l4-4 2 2 2.5-3 3 3.5"/><circle cx="5" cy="4.5" r=".6"/>'),
    'more': '<path d="M2 7h.1M7 7h.1M12 7h.1" stroke-width="2.3"/>',
}.items():
    style = '' if name in ('windows', 'macos', 'linux') else (
        'fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round"')
    if name in ('file', 'image', 'check', 'chevron', 'pending'):
        style += ' stroke-linejoin="round"'
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 14 14" {style}>{shape}</svg>'
    run(['rsvg-convert', '-w', '56', '-h', '56', '-o', symbols / f'{name}.png'],
        input=svg.encode(), check=True)
