"""The README animation and pictures, made from ChatDock's real screens.

    ChatDock.exe --selftest --selftest-only=readme --profile=<fresh test dir> --shots=<dir>
    python scripts/make_readme_media.py <dir>/readme docs

The self-test draws the pop-ups, the edge tab, the Browser's start page and Settings at twice their
size (off screen, a test profile with no logins). This script lays them over a desktop wallpaper of its own
like a short film (a camera that glides in and out, springy pop-ups, captions that rise in) and
writes docs/demo.webp (the README's), demo.mp4 (to share elsewhere) and the stills docs/popups.png, docs/panel.png
and docs/settings.png. Needs Pillow, numpy and ffmpeg.
"""
import base64
import glob
import json
import math
import os
import shutil
import subprocess
import sys
import tempfile
from functools import lru_cache
from multiprocessing import Pool

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

HERE = os.path.dirname(os.path.abspath(__file__))
SCREEN_W, SCREEN_H = 1920, 1032  # the work area the captures belong to (DIP)
OUT_W = 1600
OUT_H = round(OUT_W * SCREEN_H / SCREEN_W)  # 860
FPS = 30
LENGTH = 25.0
FONT = r"C:\Windows\Fonts\SegUIVar.ttf"

# ------------------------------------------------------------------------------------------------
# easing
# ------------------------------------------------------------------------------------------------


def clamp01(x):
    return 0.0 if x < 0 else 1.0 if x > 1 else x


def ease_in_out(x):
    x = clamp01(x)
    return 4 * x ** 3 if x < 0.5 else 1 - (-2 * x + 2) ** 3 / 2


def ease_out(x):
    return 1 - (1 - clamp01(x)) ** 4


def ease_in(x):
    return clamp01(x) ** 3


def spring(x):
    """0 → 1 with a small overshoot that settles (like a damped spring)."""
    x = clamp01(x)
    if x >= 1:
        return 1.0
    return 1 - math.exp(-6.2 * x) * math.cos(7.2 * x)


def span(t, start, length):
    return clamp01((t - start) / length)


def lerp(a, b, x):
    return a + (b - a) * x


def window(t, start, end, fade_in=0.5, fade_out=0.35):
    """How visible something is that shows from start to end (0..1)."""
    return min(ease_out(span(t, start, fade_in)), 1 - ease_in(span(t, end - fade_out, fade_out)))


# ------------------------------------------------------------------------------------------------
# the captured screens
# ------------------------------------------------------------------------------------------------


def load_shot(src, name):
    p = os.path.join(src, name + ".png")
    if not os.path.exists(p):
        with open(os.path.join(src, name + ".json"), encoding="utf-8") as f:
            data = base64.b64decode(json.load(f)["data"])
        with open(p, "wb") as f:
            f.write(data)
    return Image.open(p).convert("RGBA")


def cards_in(img):
    """The pop-up cards in a capture of the pop-up window, top to bottom: (top, bottom) in its
    pixels, with room for the card's shadow."""
    a = np.asarray(img)[:, :, 3]
    solid = (a > 245).sum(axis=1) > img.width * 0.5
    runs, start = [], None
    for y, on in enumerate(list(solid) + [False]):
        if on and start is None:
            start = y
        elif not on and start is not None:
            if y - start > 40:
                runs.append((start, y))
            start = None
    return runs


def crop_card(img, run, pad=28):
    top, bottom = run
    return img.crop((0, max(0, top - pad), img.width, min(img.height, bottom + pad))), max(0, top - pad)


def with_shadow(img, blur=26, offset=(0, 10), strength=0.55, pad=48):
    """img on a bigger see-through canvas with a soft drop shadow (sizes in its own pixels)."""
    w, h = img.size
    canvas = Image.new("RGBA", (w + pad * 2, h + pad * 2), (0, 0, 0, 0))
    alpha = img.getchannel("A").point(lambda v: int(v * strength))
    shadow = Image.new("RGBA", img.size, (0, 0, 0, 255))
    shadow.putalpha(alpha)
    layer = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    layer.paste(shadow, (pad + offset[0], pad + offset[1]))
    layer = layer.filter(ImageFilter.GaussianBlur(blur))
    layer.alpha_composite(img, (pad, pad))
    return layer, pad


class Sprite:
    """A picture drawn at 2 px per DIP, placed in screen DIPs."""

    def __init__(self, img, ox=0.0, oy=0.0, px_per_dip=2.0):
        self.img = img
        self.ox, self.oy = ox, oy  # where (0, 0) of the picture is, relative to the DIP position (in DIP)
        self.ppd = px_per_dip

    @property
    def w(self):
        return self.img.width / self.ppd

    @property
    def h(self):
        return self.img.height / self.ppd


_scaled = {}


def scaled(sprite_id, img, f):
    """img made f times as big, with a good filter, cached on steps of 1/48."""
    q = max(1, math.ceil(f * 48)) / 48
    key = (sprite_id, q)
    if key not in _scaled:
        if len(_scaled) > 400:
            _scaled.clear()
        w, h = max(1, round(img.width * q)), max(1, round(img.height * q))
        _scaled[key] = img.resize((w, h), Image.LANCZOS) if (w, h) != img.size else img
    return _scaled[key], q


def put(canvas, sprite, x, y, cam, scale=1.0, alpha=1.0, anchor=(0.0, 0.0)):
    """Draws a sprite whose anchor point sits at screen DIP (x, y), seen through the camera."""
    if alpha <= 0.003:
        return
    k = cam.k
    f = k * scale / sprite.ppd  # output px per sprite px
    small, q = scaled(id(sprite), sprite.img, f)
    rest = f / q
    left = x - (sprite.ox + sprite.w * anchor[0]) * scale
    top = y - (sprite.oy + sprite.h * anchor[1]) * scale
    px, py = cam.to_out(left, top)
    w, h = small.width * rest, small.height * rest
    bx, by = math.floor(px), math.floor(py)
    bw, bh = math.ceil(px + w) - bx + 1, math.ceil(py + h) - by + 1
    if bx > canvas.width or by > canvas.height or bx + bw < 0 or by + bh < 0:
        return
    layer = small.transform(
        (bw, bh), Image.AFFINE, (1 / rest, 0, (bx - px) / rest, 0, 1 / rest, (by - py) / rest), resample=Image.BICUBIC
    )
    if alpha < 0.997:
        a = layer.getchannel("A").point(lambda v: int(v * alpha))
        layer.putalpha(a)
    canvas.alpha_composite(layer, (bx, by)) if bx >= 0 and by >= 0 else paste_clipped(canvas, layer, bx, by)


def paste_clipped(canvas, layer, bx, by):
    cx, cy = max(0, -bx), max(0, -by)
    layer = layer.crop((cx, cy, layer.width, layer.height))
    canvas.alpha_composite(layer, (bx + cx, by + cy))


class Camera:
    def __init__(self, cx, cy, zoom):
        zoom = max(1.0, zoom)
        vw, vh = SCREEN_W / zoom, SCREEN_H / zoom
        self.left = min(max(cx - vw / 2, 0), SCREEN_W - vw)
        self.top = min(max(cy - vh / 2, 0), SCREEN_H - vh)
        self.zoom = zoom
        self.k = OUT_W / SCREEN_W * zoom

    def to_out(self, x, y):
        return (x - self.left) * self.k, (y - self.top) * self.k


# ------------------------------------------------------------------------------------------------
# text
# ------------------------------------------------------------------------------------------------


def font(size, weight="Semibold Display"):
    f = ImageFont.truetype(FONT, size)
    try:
        f.set_variation_by_name(weight)
    except (OSError, ValueError):
        pass
    return f


@lru_cache(maxsize=None)
def text_sprite(text, size, weight, color):
    """A line of text drawn at 2x, as a sprite in output pixels (ppd 2: 1 'DIP' = 1 output px)."""
    f = font(size * 2, weight)
    l, t, r, b = f.getbbox(text)
    pad = 24
    img = Image.new("RGBA", (r - l + pad * 2, b - t + pad * 2), (0, 0, 0, 0))
    ImageDraw.Draw(img).text((pad - l, pad - t), text, font=f, fill=color)
    return Sprite(img, ox=pad / 2, oy=pad / 2)


@lru_cache(maxsize=None)
def blurred(sprite_key, radius):
    sp = text_sprite(*sprite_key)
    if radius <= 0:
        return sp
    return Sprite(sp.img.filter(ImageFilter.GaussianBlur(radius * 2)), sp.ox, sp.oy)


SCREEN_CAM = None  # a camera that maps output pixels 1:1 (for captions and titles)


class FlatCam:
    k = 1.0

    @staticmethod
    def to_out(x, y):
        return x, y


def rise_text(canvas, key, x, y, t, start, end=None, anchor=(0.0, 0.0), rise=18):
    """Text that rises into place, coming into focus (and goes away softly)."""
    shown = ease_out(span(t, start, 0.7))
    if end is not None:
        shown = min(shown, 1 - ease_in(span(t, end - 0.4, 0.4)))
    if shown <= 0:
        return
    radius = round((1 - ease_out(span(t, start, 0.55))) * 6)
    sp = blurred(key, radius)
    put(canvas, sp, x, y + (1 - ease_out(span(t, start, 0.8))) * rise, FlatCam, alpha=shown, anchor=anchor)


# ------------------------------------------------------------------------------------------------
# the film
# ------------------------------------------------------------------------------------------------

HEAD = ("", 44, "Semibold Display", (255, 255, 255, 255))
SUB = ("", 24, "Regular Display", (214, 214, 230, 255))


def head(text):
    return (text, *HEAD[1:])


def sub(text):
    return (text, *SUB[1:])


CAPTIONS = [
    # (from, to, headline, line under it)
    (4.3, 7.2, "Know who wrote.", "Pop-ups show up over whatever you're doing."),
    (7.6, 10.2, "Reply in one click.", "No window to switch to."),
    (10.9, 13.4, "Rest on the edge.", "A tab slides out. Nothing opens by accident."),
    (13.8, 16.5, "All your chats, one panel.", "Instagram, Facebook, X, Discord, and a browser."),
    (16.9, 19.3, "Make it yours.", "Every setting, easy to find."),
    (19.7, 21.8, "Click outside. It tucks away.", "And you're right where you were."),
]

CAM_KEYS = [
    # (time, centre x, centre y, zoom): the camera glides between them
    (0.0, 960, 516, 1.0),
    (3.9, 960, 516, 1.0),
    (5.1, 1920, 270, 1.65),
    (9.7, 1920, 270, 1.65),
    (11.0, 1920, 516, 1.5),
    (12.9, 1920, 516, 1.5),
    (13.9, 960, 516, 1.0),
    (LENGTH, 960, 516, 1.0),
]


def camera_at(t):
    for (t0, x0, y0, z0), (t1, x1, y1, z1) in zip(CAM_KEYS, CAM_KEYS[1:]):
        if t0 <= t <= t1:
            e = ease_in_out((t - t0) / (t1 - t0)) if t1 > t0 else 1
            return Camera(lerp(x0, x1, e), lerp(y0, y1, e), lerp(z0, z1, e))
    return Camera(*CAM_KEYS[-1][1:])


class Film:
    def __init__(self, src):
        scene = wallpaper()
        self.scene = Sprite(scene)
        toast1, toast2, sent = (load_shot(src, n) for n in ("toast1", "toast2", "toast2-sent"))
        self.toast_w = toast1.width / 2
        (mint_run,) = cards_in(toast1)[:1]
        nok_run, mint2_run = cards_in(toast2)[:2]
        _, mint_sent_run = cards_in(sent)[:2]
        self.mint, self.mint_top = self.card(toast1, mint_run)
        self.nok, self.nok_top = self.card(toast2, nok_run)
        self.mint_sent, _ = self.card(sent, mint_sent_run)
        self.mint_low = (mint2_run[0]) / 2  # where the older card sits once the new one is on top
        self.slot0 = mint_run[0] / 2
        self.toast_x = SCREEN_W - self.toast_w - 6
        self.toast_y = 10

        tab = load_shot(src, "tab")
        img, pad = with_shadow(tab, blur=18, offset=(-4, 6), strength=0.5, pad=40)
        self.tab = Sprite(img, ox=pad / 2, oy=pad / 2)
        self.tab_w, self.tab_h = tab.width / 2, tab.height / 2

        self.panels = {}
        for name in ("browser", "settings"):
            p = load_shot(src, name)
            img, pad = with_shadow(p, blur=40, offset=(-10, 0), strength=0.6, pad=80)
            self.panels[name] = Sprite(img, ox=pad / 2, oy=pad / 2)
            self.panel_w = p.width / 2

        icon = Image.open(os.path.join(HERE, "..", "assets", "icon.png")).convert("RGBA")
        self.icon = Sprite(icon.resize((240, 240), Image.LANCZOS))
        self.cursor = Sprite(cursor_sprite(3.0), ox=4 / 2 * 1.0, oy=4 / 2 * 1.0)
        self.backdrop = backdrop()
        self.scrim = scrim()

    @staticmethod
    def card(img, run):
        crop, top = crop_card(img, run)
        return Sprite(crop), top / 2

    # -- pieces ------------------------------------------------------------------------------

    def pop_ups(self, c, t, cam):
        x0 = self.toast_x
        mint_in = spring(span(t, 3.6, 0.9))
        nok_in = spring(span(t, 4.9, 0.9))
        down = spring(span(t, 4.9, 0.8))
        leave_nok, leave_mint = ease_in(span(t, 9.5, 0.45)), ease_in(span(t, 9.62, 0.45))
        if t >= 3.6 and leave_mint < 1:
            y = self.toast_y + lerp(self.mint_top, self.mint_top + self.mint_low - self.slot0, down)
            x = x0 + (1 - mint_in) * 90 + leave_mint * 140
            alpha = min(ease_out(span(t, 3.6, 0.35)), 1 - leave_mint)
            swap = ease_in_out(span(t, 8.15, 0.35))
            if swap < 1:
                put(c, self.mint, x, y, cam, alpha=alpha * (1 - swap))
            if swap > 0:
                put(c, self.mint_sent, x, y, cam, alpha=alpha * swap)
        if t >= 4.9 and leave_nok < 1:
            x = x0 + (1 - nok_in) * 90 + leave_nok * 140
            alpha = min(ease_out(span(t, 4.9, 0.35)), 1 - leave_nok)
            put(c, self.nok, x, self.toast_y + self.nok_top, cam, alpha=alpha)

    def chip_point(self):
        """The first quick reply ("Will reply soon") on the older card (screen DIP)."""
        y = self.toast_y + self.mint_low + (128 - 16)
        return self.toast_x + 138, y

    def hold_line(self, c, t, cam, cy):
        grow = ease_in_out(span(t, 11.2, 0.55))
        flash = math.sin(math.pi * span(t, 11.75, 0.3))
        fade = 1 - ease_out(span(t, 12.0, 0.3))
        if t < 11.1 or fade <= 0:
            return
        alpha = min(ease_out(span(t, 11.1, 0.15)), fade)
        top, bottom = cy * (1 - grow), cy + (SCREEN_H - cy) * grow
        x, _ = cam.to_out(SCREEN_W - 2, 0)
        _, y0 = cam.to_out(0, top)
        _, y1 = cam.to_out(0, bottom)
        _, track0 = cam.to_out(0, 0)
        _, track1 = cam.to_out(0, SCREEN_H)
        strip = Image.new("RGBA", (60, c.height), (0, 0, 0, 0))
        d = ImageDraw.Draw(strip)
        lx = 60 - (c.width - x) - 1
        d.line((lx, track0, lx, track1), fill=(167, 139, 250, int(45 * alpha)), width=2)
        cols = [(192, 132, 252), (139, 92, 246), (59, 130, 246), (8, 102, 255)]
        stops = [0, 0.4, 0.75, 1]

        def col(v):
            for (a, ca), (b, cb) in zip(zip(stops, cols), zip(stops[1:], cols[1:])):
                if v <= b:
                    m = (v - a) / (b - a)
                    return tuple(int(lerp(ca[i], cb[i], m)) for i in range(3))
            return cols[-1]

        glow = Image.new("RGBA", strip.size, (0, 0, 0, 0))
        g = ImageDraw.Draw(glow)
        step = 6
        width = 3.5 * cam.k * 1.2 + flash * 2
        for yy in range(int(y0), int(y1), step):
            cc = col(clamp01((yy - track0) / max(1, track1 - track0)))
            g.line((lx, yy, lx, min(y1, yy + step)), fill=(*cc, int(255 * alpha)), width=max(2, round(width)))
        halo = glow.filter(ImageFilter.GaussianBlur(7 + 7 * grow + 10 * flash))
        strip.alpha_composite(halo)
        strip.alpha_composite(halo)
        strip.alpha_composite(glow)
        for yy in (y0, y1):
            d2 = ImageDraw.Draw(strip)
            r = (2.4 + flash) * cam.k * 1.2
            d2.ellipse((lx - r, yy - r, lx + r, yy + r), fill=(245, 243, 255, int(255 * alpha)))
        c.alpha_composite(strip, (c.width - 60, 0))

    def edge_tab(self, c, t, cam, cy):
        out = spring(span(t, 11.8, 0.7))
        back = ease_in(span(t, 12.95, 0.3))
        if t < 11.8 or back >= 1:
            return
        x = SCREEN_W - self.tab_w * (out - back * 1.1)
        put(c, self.tab, x, cy - self.tab_h / 2, cam, alpha=1 - back)

    def panel(self, c, t, cam):
        opened = ease_out(span(t, 12.95, 0.6))
        closed = ease_in_out(span(t, 19.5, 0.5))
        if t < 12.95 or closed >= 1:
            return
        x = SCREEN_W - self.panel_w * (opened - closed)
        swap = ease_in_out(span(t, 16.6, 0.4))
        if swap < 1:
            put(c, self.panels["browser"], x, 0, cam)
        if swap > 0:
            put(c, self.panels["settings"], x, 0, cam, alpha=swap)

    def pointer(self, c, t, cam, tab_cy):
        """The mouse: where it is, plus a ripple on each click."""
        chip = self.chip_point()
        gear = (SCREEN_W - self.panel_w + 404, 23)
        game = (760, 600)  # somewhere on the desktop
        path = [
            (6.5, (1180, 640)),
            (7.5, chip),
            (9.9, chip),
            (11.15, (SCREEN_W - 3, tab_cy)),
            (12.15, (SCREEN_W - 3, tab_cy)),
            (12.6, (SCREEN_W - self.tab_w / 2, tab_cy + 8)),
            (15.5, (SCREEN_W - self.tab_w / 2 - 60, tab_cy + 40)),
            (16.35, gear),
            (18.6, gear),
            (19.3, game),
            (LENGTH, game),
        ]
        clicks = [7.85, 12.8, 16.5, 19.4]
        if t < 6.3:
            return
        alpha = ease_out(span(t, 6.3, 0.4)) * (1 - ease_in(span(t, 21.2, 0.4)))
        pos = path[0][1]
        for (t0, p0), (t1, p1) in zip(path, path[1:]):
            if t0 <= t <= t1:
                e = ease_in_out((t - t0) / (t1 - t0))
                # a gentle arc, like a hand moving the mouse
                bow = math.sin(math.pi * e) * 0.08 * math.hypot(p1[0] - p0[0], p1[1] - p0[1])
                pos = (lerp(p0[0], p1[0], e), lerp(p0[1], p1[1], e) - bow)
                break
            if t > t1:
                pos = p1
        press = 1.0
        for k in clicks:
            if k - 0.08 <= t <= k + 0.2:
                press = 1 - 0.12 * math.sin(math.pi * span(t, k - 0.08, 0.28))
            if k <= t <= k + 0.55:
                ripple(c, cam, pos, span(t, k, 0.55))
        put(c, self.cursor, pos[0], pos[1], cam, scale=press, alpha=alpha)

    # -- a frame -----------------------------------------------------------------------------

    def scene_frame(self, t):
        cam = camera_at(t)
        c = Image.new("RGBA", (OUT_W, OUT_H), (0, 0, 0, 255))
        put(c, self.scene, 0, 0, cam)
        tab_cy = 516
        self.pop_ups(c, t, cam)
        self.hold_line(c, t, cam, tab_cy)
        self.edge_tab(c, t, cam, tab_cy)
        self.panel(c, t, cam)
        self.pointer(c, t, cam, tab_cy)
        # captions, on the left, over a soft shade
        shade = max((window(t, a, b, 0.6, 0.5) for a, b, *_ in CAPTIONS), default=0)
        if shade > 0:
            s = self.scrim.copy()
            s.putalpha(s.getchannel("A").point(lambda v: int(v * shade)))
            c.alpha_composite(s)
        for a, b, h, line in CAPTIONS:
            if a - 0.1 <= t <= b + 0.1:
                rise_text(c, head(h), 72, OUT_H * 0.40, t, a, b)
                rise_text(c, sub(line), 74, OUT_H * 0.40 + 62, t, a + 0.12, b)
        return c

    def title_frame(self, t, outro=False):
        c = self.backdrop.copy()
        base = 0 if not outro else 21.6
        icon_in = ease_out(span(t, base + 0.15, 0.9))
        put(c, self.icon, OUT_W / 2, OUT_H / 2 - 92, FlatCam, scale=lerp(0.82, 1.0, spring(span(t, base + 0.15, 1.1))),
            alpha=icon_in, anchor=(0.5, 0.5))
        if not outro:
            rise_text(c, ("Your chats.", 64, "Semibold Display", (255, 255, 255, 255)), OUT_W / 2, OUT_H / 2 + 4, t, 0.55,
                      anchor=(0.5, 0))
            rise_text(c, ("Docked on the edge of your screen.", 64, "Semibold Display", (190, 180, 255, 255)), OUT_W / 2,
                      OUT_H / 2 + 82, t, 0.8, anchor=(0.5, 0))
        else:
            rise_text(c, ("ChatDock", 72, "Bold Display", (255, 255, 255, 255)), OUT_W / 2, OUT_H / 2 + 4, t, base + 0.5,
                      anchor=(0.5, 0))
            rise_text(c, ("Free for Windows 10 and 11", 28, "Regular Display", (214, 214, 230, 255)), OUT_W / 2,
                      OUT_H / 2 + 100, t, base + 0.75, anchor=(0.5, 0))
            rise_text(c, ("Instagram · Facebook · X · Discord · Telegram · WhatsApp · Spotify", 22, "Regular Display",
                          (150, 150, 175, 255)), OUT_W / 2, OUT_H / 2 + 146, t, base + 0.95, anchor=(0.5, 0))
        return c

    def frame(self, t):
        if t < 2.6:
            return self.title_frame(t)
        if t < 3.3:
            return Image.blend(self.title_frame(t), self.scene_frame(t), ease_in_out(span(t, 2.6, 0.7)))
        if t < 21.6:
            return self.scene_frame(t)
        if t < 22.4:
            return Image.blend(self.scene_frame(t), self.title_frame(t, True), ease_in_out(span(t, 21.6, 0.8)))
        last = self.title_frame(t, True)
        # the last moment fades to the first one's dark, so the loop has no jump
        return Image.blend(last, self.backdrop, ease_in_out(span(t, LENGTH - 0.6, 0.6)))


def wallpaper():
    """An abstract desktop wallpaper (2 px per DIP): deep blue, soft light and two silk ribbons."""
    w, h = SCREEN_W, SCREEN_H
    y, x = np.mgrid[0:h, 0:w].astype(np.float32)
    u, v = x / w, y / h
    img = np.zeros((h, w, 3), np.float32)
    img[:] = np.array([9, 10, 28], np.float32) * (1 - v[..., None]) + np.array([18, 12, 40], np.float32) * v[..., None]

    def blob(cx, cy, r, color, strength):
        d = ((u - cx) * w / h) ** 2 + (v - cy) ** 2
        img[:] += np.exp(-d / (r * r))[..., None] * np.array(color, np.float32) * strength

    blob(0.78, 0.28, 0.42, (124, 58, 237), 0.55)
    blob(0.18, 0.82, 0.48, (37, 99, 235), 0.42)
    blob(0.55, 1.05, 0.34, (236, 72, 153), 0.30)
    blob(0.98, 0.92, 0.26, (34, 211, 238), 0.20)

    def ribbon(y0, amp, freq, phase, width, c0, c1, strength):
        centre = y0 + amp * np.sin(freq * u * np.pi * 2 + phase) + 0.05 * np.sin(2.3 * u * np.pi * 2 + phase * 1.7)
        d = (v - centre) / width
        band = np.exp(-d * d) * (0.35 + 0.65 * np.clip(1 - np.abs(u - 0.6) * 1.1, 0, 1))
        edge = np.exp(-((d - 0.55) / 0.18) ** 2) * 0.6  # a brighter rim, like folded silk
        col = np.array(c0, np.float32) * (1 - u[..., None]) + np.array(c1, np.float32) * u[..., None]
        img[:] += (band + edge)[..., None] * col * strength

    ribbon(0.62, 0.10, 0.55, 0.6, 0.11, (99, 102, 241), (192, 132, 252), 0.55)
    ribbon(0.70, 0.08, 0.45, 2.1, 0.07, (59, 130, 246), (244, 114, 182), 0.40)
    vignette = np.clip(1 - 0.55 * (((u - 0.5) * 1.3) ** 2 + ((v - 0.45) * 1.5) ** 2), 0, 1)
    img *= vignette[..., None]
    img += np.random.default_rng(3).normal(0, 1.4, img.shape)  # (keeps the gradients from banding)
    pic = Image.fromarray(np.clip(img, 0, 255).astype(np.uint8), "RGB").filter(ImageFilter.GaussianBlur(1.2))
    return pic.resize((w * 2, h * 2), Image.BICUBIC).convert("RGBA")


def ripple(c, cam, pos, p):
    x, y = cam.to_out(*pos)
    r = lerp(6, 30, ease_out(p)) * cam.k
    a = int(150 * (1 - p))
    layer = Image.new("RGBA", c.size, (0, 0, 0, 0))
    ImageDraw.Draw(layer).ellipse((x - r, y - r, x + r, y + r), outline=(255, 255, 255, a), width=max(2, round(2.2 * cam.k)))
    c.alpha_composite(layer)


ARROW = [(0, 0), (0, 21), (5, 16.2), (8.6, 24.4), (12, 23), (8.5, 15), (15, 15)]


def cursor_sprite(scale):
    pts = [(x * scale + 4, y * scale + 4) for x, y in ARROW]
    w, h = int(20 * scale + 14), int(28 * scale + 14)
    shadow = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    ImageDraw.Draw(shadow).polygon([(x + 1.5 * scale / 1.5, y + 2.5 * scale / 1.5) for x, y in pts], fill=(0, 0, 0, 120))
    shadow = shadow.filter(ImageFilter.GaussianBlur(2.5 * scale / 1.5))
    arrow = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    d = ImageDraw.Draw(arrow)
    d.polygon(pts, fill=(255, 255, 255, 255))
    d.line(pts + [pts[0]], fill=(17, 17, 17, 255), width=max(1, round(scale)), joint="curve")
    shadow.alpha_composite(arrow)
    return shadow


def backdrop():
    """Deep night blue with a soft violet glow above the middle."""
    y, x = np.mgrid[0:OUT_H, 0:OUT_W].astype(np.float32)
    d = np.hypot((x - OUT_W / 2) / OUT_W, (y - OUT_H * 0.32) / OUT_H)
    glow = np.clip(1 - d / 0.62, 0, 1) ** 2.2
    base = np.array([7, 7, 14], np.float32)
    tint = np.array([88, 60, 190], np.float32)
    img = base + glow[..., None] * tint * 0.55
    noise = np.random.default_rng(7).normal(0, 1.2, img.shape)  # (keeps the gradient from banding)
    img = np.clip(img + noise, 0, 255).astype(np.uint8)
    return Image.fromarray(img, "RGB").convert("RGBA")


def scrim():
    """A dark shade on the left, behind the captions."""
    y, x = np.mgrid[0:OUT_H, 0:OUT_W].astype(np.float32)
    d = np.hypot(x / (OUT_W * 0.62), (y - OUT_H * 0.45) / (OUT_H * 0.42))
    a = np.clip(1 - d, 0, 1) ** 1.4 * 170
    img = np.zeros((OUT_H, OUT_W, 4), np.uint8)
    img[..., 0:3] = (6, 6, 12)
    img[..., 3] = a.astype(np.uint8)
    return Image.fromarray(img, "RGBA")


# ------------------------------------------------------------------------------------------------
# output
# ------------------------------------------------------------------------------------------------

_film = None


def _init(src):
    global _film
    _film = Film(src)


def _render(args):
    i, out = args
    _film.frame(i / FPS).convert("RGB").save(os.path.join(out, f"f{i:04d}.png"))
    return i


def stills(film, out_dir):
    """Still pictures for the README, at screen size (1 px per DIP, then 2x for sharpness)."""
    def shot(draw, box, name):
        cam = Camera(SCREEN_W / 2, SCREEN_H / 2, 1.0)
        cam.k = 1.0  # 1 output px per DIP
        c = Image.new("RGBA", (SCREEN_W, SCREEN_H), (0, 0, 0, 255))
        put(c, film.scene, 0, 0, cam)
        draw(c, cam)
        c.crop(box).convert("RGB").save(os.path.join(out_dir, name), optimize=True)

    def popups(c, cam):
        put(c, film.nok, film.toast_x, film.toast_y + film.nok_top, cam)
        put(c, film.mint, film.toast_x, film.toast_y + film.mint_top + film.mint_low - film.slot0, cam)

    def panel(name):
        def draw(c, cam):
            put(c, film.panels[name], SCREEN_W - film.panel_w, 0, cam)
        return draw

    shot(popups, (SCREEN_W - 620, 0, SCREEN_W, 520), "popups.png")
    shot(panel("browser"), (SCREEN_W - 700, 0, SCREEN_W, SCREEN_H), "panel.png")
    shot(panel("settings"), (SCREEN_W - 700, 0, SCREEN_W, SCREEN_H), "settings.png")


def main():
    src, out_dir = sys.argv[1:3]
    os.makedirs(out_dir, exist_ok=True)
    film = Film(src)
    stills(film, out_dir)
    frames = tempfile.mkdtemp(prefix="chatdock-film-")
    n = int(LENGTH * FPS)
    with Pool(max(1, (os.cpu_count() or 2) - 2), initializer=_init, initargs=(src,)) as pool:
        for i in pool.imap_unordered(_render, [(i, frames) for i in range(n)], chunksize=4):
            if i % 75 == 0:
                print(f"frame {i}/{n}", flush=True)
    ff = shutil.which("ffmpeg") or "ffmpeg"
    pattern = os.path.join(frames, "f%04d.png")
    subprocess.run([ff, "-y", "-loglevel", "error", "-framerate", str(FPS), "-i", pattern, "-vf", "scale=1200:-2:flags=lanczos",
                    "-c:v", "libwebp_anim", "-quality", "82", "-compression_level", "6", "-loop", "0",
                    os.path.join(out_dir, "demo.webp")], check=True)
    subprocess.run([ff, "-y", "-loglevel", "error", "-framerate", str(FPS), "-i", pattern, "-c:v", "libx264", "-pix_fmt", "yuv420p",
                    "-crf", "20", "-preset", "slow", "-movflags", "+faststart", os.path.join(out_dir, "demo.mp4")], check=True)
    shutil.rmtree(frames, ignore_errors=True)
    for name in ("demo.webp", "demo.mp4", "popups.png", "panel.png", "settings.png"):
        p = os.path.join(out_dir, name)
        print(f"{name}: {os.path.getsize(p) / 1e6:.2f} MB")


if __name__ == "__main__":
    main()
