#!/usr/bin/env python3
"""Generates the tray icons embedded in src/bin/tray.rs from icons/{intel,nvidia}.png.

Output: assets/<badge>-<size>.argb, raw ARGB32 (A,R,G,B per pixel), the format the
StatusNotifierItem IconPixmap wants, for badges intel, nvidia, hybrid and unknown.
Needs Pillow. Re-run after changing the PNGs:  python3 tools/gen_icons.py
"""
from PIL import Image
import os

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
SIZES = (22, 32, 48, 64)
WORK = 512  # draw big, then downscale for clean edges


def load(name):
    im = Image.open(os.path.join(ROOT, "icons", f"{name}.png")).convert("RGBA")
    return im.crop(im.getchannel("A").point(lambda v: 255 if v > 8 else 0).getbbox())


def fit(im, width_frac):
    """Logo scaled to `width_frac` of a square canvas, centred."""
    w = int(WORK * width_frac)
    h = round(im.height * w / im.width)
    r = im.resize((w, h), Image.LANCZOS)
    c = Image.new("RGBA", (WORK, WORK), (0, 0, 0, 0))
    c.paste(r, ((WORK - w) // 2, (WORK - h) // 2), r)
    return c


intel, nvidia = fit(load("intel"), 0.96), fit(load("nvidia"), 0.96)

# hybrid: left half of the Intel logo + right half of the Nvidia logo
hybrid = Image.new("RGBA", (WORK, WORK), (0, 0, 0, 0))
hybrid.paste(intel.crop((0, 0, WORK // 2, WORK)), (0, 0))
hybrid.paste(nvidia.crop((WORK // 2, 0, WORK, WORK)), (WORK // 2, 0))

# unknown: the hybrid mark in grey and translucent
grey = hybrid.convert("LA").convert("RGBA")
unknown = grey.copy()
unknown.putalpha(grey.getchannel("A").point(lambda v: v * 45 // 100))

os.makedirs(os.path.join(ROOT, "assets"), exist_ok=True)
for name, img in (("intel", intel), ("nvidia", nvidia), ("hybrid", hybrid), ("unknown", unknown)):
    for n in SIZES:
        r, g, b, a = img.resize((n, n), Image.LANCZOS).convert("RGBA").split()
        with open(os.path.join(ROOT, "assets", f"{name}-{n}.argb"), "wb") as f:
            f.write(Image.merge("RGBA", (a, r, g, b)).tobytes())

# menu icons: PNG (the DBusMenu icon-data format), one per mode, a bit larger than the
# 22 px tray size so they stay sharp on HiDPI
MENU = 24
for name, img in (("intel", intel), ("hybrid", hybrid), ("nvidia", nvidia)):
    img.resize((MENU, MENU), Image.LANCZOS).save(os.path.join(ROOT, "assets", f"menu-{name}.png"))
print("wrote", len(SIZES) * 4, "tray icons and 3 menu icons to assets/")
