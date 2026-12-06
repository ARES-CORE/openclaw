#!/usr/bin/env python3
"""Render the ARES boot artwork (Plymouth theme images and GRUB theme images) with Pillow.

    python3 -I iso/splash/render.py <outdir>

Writes <outdir>/plymouth/*.png and <outdir>/grub/*.png. The ARES logotype is drawn from its
own polygons (no font), so it looks the same everywhere. Output is deterministic.
"""
import math
import os
import sys

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

SS = 4  # supersampling for anti-aliased edges
H = 200  # cap height of the logotype, in logo units

# --- ARES letterforms: angular, chamfered, one closed outline per part -----------------------
GLYPHS = {
    "A": (190, [
        [(0, 200), (72, 0), (118, 0), (190, 200), (148, 200), (95, 50), (42, 200)],
        [(58, 128), (132, 128), (120, 160), (46, 160)],  # blade-cut crossbar
    ], []),
    "R": (170, [
        [(0, 0), (130, 0), (170, 40), (170, 84), (130, 124), (0, 124)],
        [(0, 0), (38, 0), (38, 200), (0, 200)],
        [(86, 124), (130, 124), (170, 200), (126, 200)],
    ], [
        [(38, 34), (114, 34), (132, 52), (132, 72), (114, 90), (38, 90)],
    ]),
    "E": (150, [
        [(0, 0), (150, 0), (136, 34), (0, 34)],
        [(0, 0), (38, 0), (38, 200), (0, 200)],
        [(0, 83), (122, 83), (110, 117), (0, 117)],
        [(0, 166), (136, 166), (150, 200), (0, 200)],
    ], []),
    "S": (164, [
        [(22, 0), (164, 0), (150, 34), (44, 34), (38, 40), (38, 77), (44, 83), (142, 83),
         (164, 105), (164, 178), (142, 200), (0, 200), (14, 166), (120, 166), (126, 160),
         (126, 123), (120, 117), (22, 117), (0, 95), (0, 22)],
    ], []),
}
GAP = 46


def lerp(a, b, t):
    return tuple(int(round(x + (y - x) * t)) for x, y in zip(a, b))


def vgradient(size, stops):
    """Vertical gradient through (position, rgb) stops."""
    w, h = size
    img = Image.new("RGB", (1, h))
    px = img.load()
    for y in range(h):
        t = y / max(h - 1, 1)
        for (p0, c0), (p1, c1) in zip(stops, stops[1:]):
            if p0 <= t <= p1:
                px[0, y] = lerp(c0, c1, (t - p0) / (p1 - p0 or 1))
                break
    return img.resize((w, h))


def logo_mask(scale):
    """Coverage mask (L) of the ARES word at `scale` pixels per logo unit."""
    width = sum(GLYPHS[c][0] for c in "ARES") + GAP * 3
    pad = 8
    big = Image.new("L", (int((width + 2 * pad) * scale * SS), int((H + 2 * pad) * scale * SS)), 0)
    draw = ImageDraw.Draw(big)
    x = pad
    for c in "ARES":
        adv, solids, holes = GLYPHS[c]
        k = scale * SS
        for poly in solids:
            draw.polygon([((x + px) * k, (pad + py) * k) for px, py in poly], fill=255)
        for poly in holes:
            draw.polygon([((x + px) * k, (pad + py) * k) for px, py in poly], fill=0)
        x += adv + GAP
    return big.resize((big.width // SS, big.height // SS), Image.LANCZOS)


def logo(scale):
    mask = logo_mask(scale)
    fill = vgradient(mask.size, [(0, (255, 120, 64)), (0.42, (226, 28, 45)), (1, (96, 8, 18))])
    # Bevel: a bright upper edge and a dark lower edge, like forged metal.
    shift = max(1, int(2 * scale))
    upper = ImageChops.subtract(mask, ImageChops.offset(mask, 0, shift))
    lower = ImageChops.subtract(mask, ImageChops.offset(mask, 0, -shift))
    out = Image.new("RGBA", mask.size, (0, 0, 0, 0))
    out.paste(fill, (0, 0), mask)
    out.paste((255, 214, 170), (0, 0), upper.point(lambda v: v * 3 // 4))
    out.paste((40, 0, 6), (0, 0), lower.point(lambda v: v // 2))
    # A thin horizontal cut across the word: the signature line.
    cut = Image.new("L", mask.size, 0)
    ImageDraw.Draw(cut).rectangle([0, int(mask.height * 0.505), mask.width, int(mask.height * 0.515)], fill=255)
    out.putalpha(ImageChops.subtract(mask, cut))
    return out


def glow(src, radius, color, strength=1.0):
    a = src.getchannel("A").filter(ImageFilter.GaussianBlur(radius))
    a = a.point(lambda v: min(255, int(v * strength)))
    img = Image.new("RGBA", src.size, color + (0,))
    img.putalpha(a)
    return img


def padded(img, pad):
    out = Image.new("RGBA", (img.width + 2 * pad, img.height + 2 * pad), (0, 0, 0, 0))
    out.alpha_composite(img, (pad, pad))
    return out


def ring(size, radius, width, segments, color, ticks=0, tick_len=0):
    """HUD ring: arc segments [(start_deg, end_deg)] plus optional tick marks."""
    big = Image.new("RGBA", (size * SS, size * SS), (0, 0, 0, 0))
    d = ImageDraw.Draw(big)
    c = size * SS / 2
    r = radius * SS
    box = [c - r, c - r, c + r, c + r]
    for a0, a1 in segments:
        d.arc(box, a0, a1, fill=color, width=int(width * SS))
    for i in range(ticks):
        ang = 2 * math.pi * i / ticks
        r0, r1 = r + 6 * SS, r + (6 + tick_len) * SS
        d.line([(c + r0 * math.cos(ang), c + r0 * math.sin(ang)),
                (c + r1 * math.cos(ang), c + r1 * math.sin(ang))],
               fill=color[:3] + (color[3] // 2,), width=SS * 2)
    img = big.resize((size, size), Image.LANCZOS)
    halo = glow(img, 6, color[:3], 1.6)
    halo.alpha_composite(img)
    return halo


def radial(size, inner, outer, center=(0.5, 0.42), power=1.6):
    w, h = size
    small = Image.new("RGB", (w // 4, h // 4))
    px = small.load()
    cx, cy = center[0] * small.width, center[1] * small.height
    far = math.hypot(max(cx, small.width - cx), max(cy, small.height - cy))
    for y in range(small.height):
        for x in range(small.width):
            t = min(1.0, (math.hypot(x - cx, y - cy) / far)) ** (1 / power)
            px[x, y] = lerp(inner, outer, t)
    return small.resize(size, Image.BICUBIC)


def soft_dot(size, color):
    img = Image.new("RGBA", (size, size), color + (0,))
    a = Image.new("L", (size, size), 0)
    ImageDraw.Draw(a).ellipse([size * 0.38, size * 0.38, size * 0.62, size * 0.62], fill=255)
    a = a.filter(ImageFilter.GaussianBlur(size / 7))
    core = Image.new("L", (size, size), 0)
    ImageDraw.Draw(core).ellipse([size * 0.45, size * 0.45, size * 0.55, size * 0.55], fill=255)
    img.putalpha(ImageChops.lighter(a.point(lambda v: min(255, v * 2)), core))
    return img


def beam(w, h, color):
    img = Image.new("RGBA", (w, h), color + (0,))
    a = Image.new("L", (w, h), 0)
    px = a.load()
    for x in range(w):
        fx = 1 - abs(2 * x / (w - 1) - 1)
        for y in range(h):
            fy = 1 - abs(2 * y / (h - 1) - 1)
            px[x, y] = int(255 * (fx ** 1.5) * (fy ** 3))
    img.putalpha(a)
    return img


def glare(w, h):
    """Diagonal light sweep that crosses the logotype, fully transparent at every edge."""
    img = Image.new("RGBA", (w, h), (255, 236, 220, 0))
    band = Image.new("L", (w, h), 0)
    d = ImageDraw.Draw(band)
    half = w * 0.07
    slant = w * 0.18
    d.polygon([(w / 2 - half + slant, 0), (w / 2 + half + slant, 0),
               (w / 2 + half - slant, h), (w / 2 - half - slant, h)], fill=150)
    band = band.filter(ImageFilter.GaussianBlur(w * 0.05))
    # Elliptical falloff so the band fades out long before the image border.
    fade = Image.new("L", (w, h), 0)
    ImageDraw.Draw(fade).ellipse([w * 0.26, h * 0.2, w * 0.74, h * 0.8], fill=255)
    fade = fade.filter(ImageFilter.GaussianBlur(w * 0.09))
    img.putalpha(ImageChops.multiply(band, fade))
    return img


def text(s, size, color, spacing=0.0, bold=True):
    path = FONT_BOLD if bold else FONT
    font = ImageFont.truetype(path, size)
    adv = [font.getlength(ch) + size * spacing for ch in s]
    width = int(sum(adv) + size)
    img = Image.new("RGBA", (width, int(size * 1.5)), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    x = size / 2
    for ch, a in zip(s, adv):
        d.text((x, size * 0.2), ch, font=font, fill=color)
        x += a
    return img.crop(img.getbbox())


def find_font(names):
    for root in ("/usr/share/fonts/truetype/dejavu", "/usr/share/fonts/dejavu", "/usr/share/fonts/TTF"):
        for n in names:
            p = os.path.join(root, n)
            if os.path.exists(p):
                return p
    sys.exit("DejaVu fonts not found: apt-get install fonts-dejavu-core")


FONT = find_font(["DejaVuSansMono.ttf"])
FONT_BOLD = find_font(["DejaVuSansMono-Bold.ttf"])
CRIMSON = (226, 28, 45)
EMBER = (255, 110, 60)
STEEL = (196, 178, 172)


def save(img, path):
    img.save(path, optimize=True)


def plymouth(out):
    os.makedirs(out, exist_ok=True)
    word = logo(1.3)
    save(padded(word, 40), f"{out}/logo.png")
    save(glow(padded(word, 40), 18, (255, 40, 24), 1.4), f"{out}/logo-glow.png")
    save(ring(760, 340, 3, [(200, 330), (20, 150)], CRIMSON + (230,), ticks=72, tick_len=10), f"{out}/ring-outer.png")
    save(ring(760, 300, 2, [(-60, 40), (100, 175), (230, 260)], EMBER + (210,)), f"{out}/ring-inner.png")
    save(soft_dot(28, (255, 140, 80)), f"{out}/spark.png")
    save(beam(1400, 18, (255, 120, 80)), f"{out}/beam.png")
    save(glare(520, 520), f"{out}/glare.png")
    save(radial((1920, 1080), (54, 6, 12), (0, 0, 0)), f"{out}/background.png")
    save(Image.new("RGBA", (8, 8), (0, 0, 0, 255)), f"{out}/black.png")
    save(Image.new("RGBA", (8, 2), CRIMSON + (200,)), f"{out}/line.png")
    save(Image.new("RGBA", (8, 4), (70, 18, 24, 255)), f"{out}/bar-track.png")
    save(vgradient((8, 4), [(0, EMBER), (1, CRIMSON)]).convert("RGBA"), f"{out}/bar-fill.png")
    save(text("O P E N C L A W   ·   S I S T E M A   A R E S", 26, STEEL + (255,)), f"{out}/tagline.png")
    save(text("ARES//OPENCLAW", 18, CRIMSON + (255,), 0.15), f"{out}/hud-left.png")
    save(text("NÚCLEO RUST · ARRANQUE SEGURO", 18, STEEL + (200,), 0.08, bold=False), f"{out}/hud-right.png")
    save(text("APAGANDO", 22, STEEL + (255,), 0.4), f"{out}/shutdown.png")


def grub(out):
    os.makedirs(out, exist_ok=True)
    bg = radial((1920, 1080), (46, 5, 10), (0, 0, 0), center=(0.5, 0.33)).convert("RGBA")
    word = logo(1.05)
    halo = glow(padded(word, 60), 22, (255, 40, 24), 1.3)
    x = (1920 - halo.width) // 2
    bg.alpha_composite(halo, (x, 120))
    bg.alpha_composite(word, (x + 60, 180))
    tag = text("O P E N C L A W   ·   S I S T E M A   A R E S", 22, STEEL + (255,))
    bg.alpha_composite(tag, ((1920 - tag.width) // 2, 180 + word.height + 22))
    d = ImageDraw.Draw(bg)
    for y, alpha in ((96, 200), (1080 - 96, 200)):
        d.line([(0, y), (1920, y)], fill=CRIMSON + (alpha,), width=2)
    d.rectangle([0, 0, 1920, 95], fill=(0, 0, 0, 255))
    d.rectangle([0, 1080 - 95, 1920, 1080], fill=(0, 0, 0, 255))
    save(bg.convert("RGB"), f"{out}/background.png")
    # Nine-slice pixmaps for the highlighted menu entry: dark glass with a crimson edge.
    slices = {
        "c": ((32, 8, 12, 230), None), "n": ((32, 8, 12, 230), "top"), "s": ((32, 8, 12, 230), "bottom"),
        "e": ((32, 8, 12, 230), "right"), "w": ((32, 8, 12, 230), "left"),
        "ne": ((32, 8, 12, 230), "top"), "nw": ((32, 8, 12, 230), "top"),
        "se": ((32, 8, 12, 230), "bottom"), "sw": ((32, 8, 12, 230), "bottom"),
    }
    for name, (fill, edge) in slices.items():
        img = Image.new("RGBA", (6, 6), fill)
        d = ImageDraw.Draw(img)
        if edge == "top":
            d.line([(0, 0), (5, 0)], fill=CRIMSON + (255,), width=2)
        elif edge == "bottom":
            d.line([(0, 5), (5, 5)], fill=CRIMSON + (255,), width=2)
        elif edge == "left":
            d.line([(0, 0), (0, 5)], fill=EMBER + (255,), width=3)
        save(img, f"{out}/select_{name}.png")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    plymouth(os.path.join(sys.argv[1], "plymouth"))
    grub(os.path.join(sys.argv[1], "grub"))
