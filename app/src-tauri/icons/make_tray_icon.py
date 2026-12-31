# Draws the menu bar icon for macOS: the three slabs of the app icon (make_icon.py) in black
# on transparent, which macOS recolours. Needs Pillow: python3 make_tray_icon.py tray-template.png
import sys
from PIL import Image, ImageDraw

PX = 44   # 22 points at Retina size; the drawing is 17 points wide, like the system's own icons
UP = 16   # drawn larger and scaled down, for smooth edges
SLABS = [(13, 9, 18, 6, 3, 140), (9, 17, 26, 7, 3, 190), (5, 26, 34, 11, 4, 255)]

alpha = Image.new("L", (PX * UP, PX * UP), 0)
draw = ImageDraw.Draw(alpha)

def rect(x, y, w, h, r, value):
    draw.rounded_rectangle([x * UP, y * UP, (x + w) * UP - 1, (y + h) * UP - 1], r * UP, fill=value)

for slab in SLABS:
    rect(*slab)
# The front slab is the loaded model: its status dot and bar are cut out.
x, y, w, h, *_ = SLABS[-1]
rect(x + 4, y + 3, 5, 5, 2.5, 0)
rect(x + 13, y + 4, 14, 3, 1.5, 0)

icon = Image.new("RGBA", (PX, PX), (0, 0, 0, 0))
icon.putalpha(alpha.resize((PX, PX), Image.LANCZOS))
icon.save(sys.argv[1] if len(sys.argv) > 1 else "tray-template.png", optimize=True)
