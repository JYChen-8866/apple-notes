#!/usr/bin/env python3
"""Build the release artwork from assets/apple_note.png:
  packaging/macos/AppIcon.icns      macOS app icon (rounded-square, shadow, transparent corners)
  packaging/windows/app.ico         Windows exe / installer icon
  packaging/macos/dmg-background.png  (+ @2x)  installer window background
Run locally (needs Pillow + iconutil):  python3 packaging/make-icons.py
"""
import os, subprocess, tempfile
from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = os.path.join(ROOT, "assets", "apple_note.png")
MAC = os.path.join(ROOT, "packaging", "macos")
WIN = os.path.join(ROOT, "packaging", "windows")
os.makedirs(MAC, exist_ok=True)
os.makedirs(WIN, exist_ok=True)


def rounded_icon(size: int) -> Image.Image:
    """The artwork as a macOS-style rounded square with a soft shadow, on a transparent canvas."""
    src = Image.open(SRC).convert("RGB")
    scale = 4  # supersample the mask edges
    big = size * scale
    # macOS grid: 824/1024 content with ~100 padding; corner radius ~22.5% of the content
    pad = round(big * 100 / 1024)
    w = big - 2 * pad
    radius = round(w * 0.225)
    art = src.resize((w, w), Image.LANCZOS).convert("RGBA")
    mask = Image.new("L", (w, w), 0)
    ImageDraw.Draw(mask).rounded_rectangle([0, 0, w - 1, w - 1], radius, fill=255)
    art.putalpha(mask)
    canvas = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    # shadow
    shadow = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    sm = Image.new("L", (big, big), 0)
    ImageDraw.Draw(sm).rounded_rectangle([pad, pad + round(big * 0.012), pad + w - 1, pad + w - 1 + round(big * 0.012)], radius, fill=90)
    sm = sm.filter(ImageFilter.GaussianBlur(big * 0.022))
    shadow.putalpha(sm)
    canvas = Image.alpha_composite(canvas, shadow)
    canvas.alpha_composite(art, (pad, pad))
    return canvas.resize((size, size), Image.LANCZOS)


def make_icns():
    sizes = [(16, "16x16"), (32, "16x16@2x"), (32, "32x32"), (64, "32x32@2x"), (128, "128x128"),
             (256, "128x128@2x"), (256, "256x256"), (512, "256x256@2x"), (512, "512x512"), (1024, "512x512@2x")]
    with tempfile.TemporaryDirectory() as tmp:
        iconset = os.path.join(tmp, "AppIcon.iconset")
        os.makedirs(iconset)
        cache = {}
        for px, name in sizes:
            if px not in cache:
                cache[px] = rounded_icon(px)
            cache[px].save(os.path.join(iconset, f"icon_{name}.png"))
        subprocess.run(["iconutil", "-c", "icns", iconset, "-o", os.path.join(MAC, "AppIcon.icns")], check=True)
    print("wrote packaging/macos/AppIcon.icns")


def make_ico():
    sizes = [16, 24, 32, 48, 64, 128, 256]
    icons = [rounded_icon(s) for s in sizes]
    icons[-1].save(os.path.join(WIN, "app.ico"), format="ICO", sizes=[(s, s) for s in sizes], append_images=icons[:-1])
    print("wrote packaging/windows/app.ico")


def font(size, bold=False, cjk=False):
    if cjk:
        cands = [
            "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/86ba2c91f017a3749571a82f2c6d890ac7ffb2fb.asset/AssetData/PingFang.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/STHeiti Medium.ttc",
        ]
        for p in cands:
            if os.path.exists(p):
                try:
                    return ImageFont.truetype(p, size, index=1 if bold and p.endswith("STHeiti Medium.ttc") else 0)
                except Exception:
                    pass
    p = "/System/Library/Fonts/SFNSRounded.ttf" if bold else "/System/Library/Fonts/SFNS.ttf"
    if not os.path.exists(p):
        p = "/System/Library/Fonts/Supplemental/Arial Rounded Bold.ttf" if bold else "/System/Library/Fonts/Supplemental/Arial.ttf"
    return ImageFont.truetype(p, size)


def make_background():
    s = 2  # draw at 2x
    W, H = 660 * s, 420 * s
    img = Image.new("RGB", (W, H), "#F4FDF9")
    d = ImageDraw.Draw(img)
    # soft vertical gradient: white at the top → mint at the bottom
    top, bot = (250, 255, 253), (214, 246, 235)
    for y in range(H):
        t = y / (H - 1)
        d.line([(0, y), (W, y)], fill=tuple(round(top[i] + (bot[i] - top[i]) * t) for i in range(3)))
    # soft coral glow behind the app icon slot (left) and mint glow behind Applications (right)
    glow = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    gd = ImageDraw.Draw(glow)
    gd.ellipse([110 * s - 150 * s, 190 * s - 150 * s, 110 * s + 150 * s, 190 * s + 150 * s], fill=(255, 122, 104, 34))
    gd.ellipse([490 * s - 150 * s, 190 * s - 150 * s, 490 * s + 150 * s, 190 * s + 150 * s], fill=(64, 190, 160, 30))
    glow = glow.filter(ImageFilter.GaussianBlur(46 * s))
    img = Image.alpha_composite(img.convert("RGBA"), glow).convert("RGB")
    d = ImageDraw.Draw(img)

    # title
    f_title = font(30 * s, bold=True)
    f_sub = font(12.5 * s, cjk=True)
    f_hint = font(12.5 * s, cjk=True, bold=True)
    f_small = font(11 * s, cjk=True)
    title = "Apple Notes"
    tw = d.textlength(title, font=f_title)
    d.text(((W - tw) / 2, 34 * s), title, font=f_title, fill=(18, 59, 50))
    sub = "备忘录  ·  Markdown 笔记"
    sw = d.textlength(sub, font=f_sub)
    d.text(((W - sw) / 2, 76 * s), sub, font=f_sub, fill=(72, 122, 110))

    # arrow from the app slot (170, 190) to the Applications slot (490, 190): dashed coral line
    y = 190 * s
    x0, x1 = 262 * s, 398 * s
    col = (255, 122, 104)
    x = x0
    dash, gap = 7 * s, 6 * s
    while x < x1 - 12 * s:
        d.line([(x, y), (min(x + dash, x1 - 12 * s), y)], fill=col, width=3 * s)
        x += dash + gap
    # arrow head
    hx = x1
    d.polygon([(hx + 4 * s, y), (hx - 15 * s, y - 11 * s), (hx - 15 * s, y + 11 * s)], fill=col)

    # hint text at the bottom
    hint = "将 Apple Notes 拖入「应用程序」文件夹即可安装"
    hw = d.textlength(hint, font=f_hint)
    d.text(((W - hw) / 2, 332 * s), hint, font=f_hint, fill=(38, 86, 75))
    note = "首次打开请右键 → 打开（未公证的本地签名应用）"
    nw = d.textlength(note, font=f_small)
    d.text(((W - nw) / 2, 358 * s), note, font=f_small, fill=(96, 134, 125))

    for scale, name in ((1, "dmg-background.png"), (2, "dmg-background@2x.png")):
        out = img.resize((660 * scale, 420 * scale), Image.LANCZOS) if scale == 1 else img
        out.save(os.path.join(MAC, name))
    print("wrote packaging/macos/dmg-background.png (+@2x)")


if __name__ == "__main__":
    make_icns()
    make_ico()
    make_background()
