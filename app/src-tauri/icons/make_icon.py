# Draws the app icon (1024 px) used for icon.png, icon.icns and icon.ico.
# Needs Pillow and cairosvg: python3 make_icon.py icon-1024.png
import io, sys
import cairosvg
from PIL import Image, ImageFilter, ImageChops, ImageDraw

S = 1024
def svg(body, size=S):
    doc = f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 1024 1024">{body}</svg>'
    return Image.open(io.BytesIO(cairosvg.svg2png(bytestring=doc.encode(), output_width=size, output_height=size))).convert("RGBA")

# Apple icon grid: 824 px squircle centred on a 1024 canvas.
X0, Y0, W, R = 100, 100, 824, 186
SQ = f'<rect x="{X0}" y="{Y0}" width="{W}" height="{W}" rx="{R}" ry="{R}"/>'
mask = svg(f'<g fill="#fff">{SQ}</g>').split()[3]

# 1. background: deep indigo to ink blue, with soft aurora light
bg = svg('''<defs>
 <linearGradient id="g" x1="0" y1="0" x2="1" y2="1">
  <stop offset="0" stop-color="#2a1d6e"/><stop offset="0.55" stop-color="#16205a"/><stop offset="1" stop-color="#062c45"/>
 </linearGradient></defs><rect width="1024" height="1024" fill="url(#g)"/>''')
blobs = svg('''
 <circle cx="800" cy="230" r="230" fill="#ff5fd2" fill-opacity="0.85"/>
 <circle cx="230" cy="840" r="260" fill="#25d9ff" fill-opacity="0.75"/>
 <circle cx="560" cy="560" r="170" fill="#7a5cff" fill-opacity="0.55"/>''').filter(ImageFilter.GaussianBlur(120))
bg = Image.alpha_composite(bg, blobs)

def rr(x, y, w, h, r, extra=""):
    return f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" ry="{r}" {extra}/>'

# 2. three glass slabs, back to front: narrower and higher at the back
slabs = [(262, 262, 500, 132, 52), (222, 402, 580, 150, 58), (176, 562, 672, 196, 70)]
from PIL import ImageEnhance
frost = ImageEnhance.Color(bg.filter(ImageFilter.GaussianBlur(40))).enhance(1.5)
frost = ImageEnhance.Brightness(frost).enhance(1.25)
frost = Image.blend(frost, Image.new("RGBA", (S, S), (255, 255, 255, 255)), 0.07)
img = bg.copy()
for i, (x, y, w, h, r) in enumerate(slabs):
    # drop shadow
    sh = svg(f'<g fill="#050a24" fill-opacity="0.55">{rr(x, y + 18, w, h, r)}</g>').filter(ImageFilter.GaussianBlur(22))
    img = Image.alpha_composite(img, sh)
    m = svg(f'<g fill="#fff">{rr(x, y, w, h, r)}</g>').split()[3]
    glass = frost.copy(); glass.putalpha(m)
    img = Image.alpha_composite(img, glass)
    # tint and light: brighter at the top edge, like a lens catching light
    a_top, a_bot = (0.30, 0.02) if i == 2 else (0.22, 0.02)
    tint = svg(f'''<defs><linearGradient id="t" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="#ffffff" stop-opacity="{a_top}"/><stop offset="1" stop-color="#ffffff" stop-opacity="{a_bot}"/></linearGradient>
      <linearGradient id="s" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="#ffffff" stop-opacity="0.95"/><stop offset="0.5" stop-color="#ffffff" stop-opacity="0.18"/><stop offset="1" stop-color="#ffffff" stop-opacity="0.45"/></linearGradient></defs>
      {rr(x, y, w, h, r, 'fill="url(#t)"')}
      {rr(x + 2, y + 2, w - 4, h - 4, r - 2, 'fill="none" stroke="url(#s)" stroke-width="4"')}''')
    img = Image.alpha_composite(img, tint)
    # status dot at the left of each slab: the front one is lit (loaded)
    cx, cy, dr = x + r + 8, y + h / 2, (34 if i == 2 else 22)
    if i == 2:
        glow = svg(f'<circle cx="{cx}" cy="{cy}" r="{dr * 2.2}" fill="#4dffb4" fill-opacity="0.9"/>').filter(ImageFilter.GaussianBlur(30))
        img = Image.alpha_composite(img, glow)
        dot = svg(f'''<defs><radialGradient id="d" cx="0.38" cy="0.32" r="0.75">
          <stop offset="0" stop-color="#ffffff"/><stop offset="0.35" stop-color="#b9ffe0"/><stop offset="1" stop-color="#20e39a"/></radialGradient></defs>
          <circle cx="{cx}" cy="{cy}" r="{dr}" fill="url(#d)"/>''')
        # two soft bars: the model "running"
        bars = svg(f'''<g fill="#ffffff">{rr(cx + 70, cy - 38, 300, 26, 13, 'fill-opacity="0.82"')}{rr(cx + 70, cy + 14, 190, 24, 12, 'fill-opacity="0.42"')}</g>''')
        img = Image.alpha_composite(img, bars)
    else:
        dot = svg(f'<circle cx="{cx}" cy="{cy}" r="{dr}" fill="#ffffff" fill-opacity="0.38"/>'
                  + rr(cx + 52, cy - 10, w * 0.36, 20, 10, 'fill="#ffffff" fill-opacity="0.18"'))
    img = Image.alpha_composite(img, dot)

# 3. glassy sheen over the whole squircle and a fine inner rim
sheen = svg(f'''<defs><linearGradient id="h" x1="0" y1="0" x2="0" y2="1">
  <stop offset="0" stop-color="#ffffff" stop-opacity="0.20"/><stop offset="0.45" stop-color="#ffffff" stop-opacity="0"/></linearGradient>
  <linearGradient id="rim" x1="0" y1="0" x2="1" y2="1">
  <stop offset="0" stop-color="#ffffff" stop-opacity="0.55"/><stop offset="0.5" stop-color="#ffffff" stop-opacity="0.08"/><stop offset="1" stop-color="#ffffff" stop-opacity="0.30"/></linearGradient></defs>
  <rect x="{X0}" y="{Y0}" width="{W}" height="{W}" rx="{R}" fill="url(#h)"/>
  <rect x="{X0 + 3}" y="{Y0 + 3}" width="{W - 6}" height="{W - 6}" rx="{R - 3}" fill="none" stroke="url(#rim)" stroke-width="5"/>''')
img = Image.alpha_composite(img, sheen)

# clip to the squircle and add the outer shadow Apple's grid expects
out = Image.new("RGBA", (S, S), (0, 0, 0, 0))
shadow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
shadow.putalpha(mask.point(lambda v: v * 0.45))
shadow = ImageChops.offset(shadow, 0, 12).filter(ImageFilter.GaussianBlur(18))
out = Image.alpha_composite(out, shadow)
img.putalpha(mask)
out = Image.alpha_composite(out, img)
out.save(sys.argv[1] if len(sys.argv) > 1 else "icon-1024.png")
