"""Window checks for the Release binary. Only targets our own PID.

Run from the checkout with Python 3.11+, Pillow >=11.2 and psutil.
Use --isolated to keep every test window off the interactive desktop.
No photos leave the machine. Benchmark samples are numbered in argument order.
"""
import argparse
import ctypes as c
from ctypes import wintypes as wt
import os
import shutil
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import time

from PIL import Image, ImageChops, ImageGrab
import psutil

u = c.windll.user32
u.SetThreadDpiAwarenessContext(c.c_void_p(-4))  # physical pixels
u.FindWindowExW.restype = wt.HWND
u.FindWindowExW.argtypes = [wt.HWND, wt.HWND, wt.LPCWSTR, wt.LPCWSTR]
u.GetWindowThreadProcessId.argtypes = [wt.HWND, c.POINTER(wt.DWORD)]
u.PostMessageW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
u.GetWindowTextW.argtypes = [wt.HWND, wt.LPWSTR, c.c_int]
u.GetWindowRect.argtypes = [wt.HWND, c.POINTER(wt.RECT)]
u.GetDpiForWindow.argtypes = [wt.HWND]
u.SetWindowPos.argtypes = [wt.HWND, wt.HWND, c.c_int, c.c_int, c.c_int, c.c_int, wt.UINT]
for query in (u.IsWindowVisible, u.IsZoomed, u.IsIconic):
    query.argtypes = [wt.HWND]
exe = Path('target/release/noir.exe').resolve()
launch = subprocess.Popen


def isolate():
    global launch
    from private_desktop import Desktop
    launch = Desktop().start


def wait_for(test, seconds=10):
    deadline = time.perf_counter() + seconds
    while time.perf_counter() < deadline:
        result = test()
        if result:
            return result
        time.sleep(.002)
    raise TimeoutError(test)


class Viewer:
    def __init__(self, root, path=None):
        self.log = root / 'timings.txt'
        self.log.write_text('')
        command = [exe] + (list(path) if isinstance(path, (tuple, list)) else [path] if path else [])
        self.start = time.perf_counter()
        self.child = launch(command, env=dict(os.environ, NOIR_TIMINGS=str(self.log)))
        try:
            self.process = psutil.Process(self.child.pid)
            self.hwnd = wait_for(self.find)
            self.frame(1 if path else 0)
            self.external = (time.perf_counter() - self.start) * 1000
        except BaseException:
            self.stop()
            raise

    def owns(self, hwnd):
        pid = wt.DWORD()
        u.GetWindowThreadProcessId(hwnd, c.byref(pid))
        return pid.value == self.child.pid and self.child.poll() is None

    def check_window(self):
        if not self.owns(self.hwnd):
            raise RuntimeError('The test window closed unexpectedly')

    def find(self):
        assert self.child.poll() is None, self.child.returncode
        h = None
        while (h := u.FindWindowExW(None, h, 'Noir.PhotoWindow', None)):
            if self.owns(h) and u.IsWindowVisible(h):
                return h

    def __enter__(self):
        return self

    def __exit__(self, *_):
        try:
            if self.child.poll() is None:
                self.post(0x10)
            code = self.child.wait(4)
            assert code == 0, code
        except subprocess.TimeoutExpired:
            raise TimeoutError('Noir did not exit after WM_CLOSE') from None
        finally:
            self.stop()

    def stop(self):
        if self.child.poll() is None:
            self.child.terminate()
            self.child.wait()

    def records(self):
        # Parse complete records from one snapshot of the trace.
        rows = self.log.read_bytes().split(b'\n')[:-1]
        return [tuple(map(int, row.split(maxsplit=3)[:3])) for row in rows]

    def frame(self, n, success=True):
        records = wait_for(lambda: (rows if len(rows := self.records()) > n else None))
        us, serial, valid = records[n]
        assert serial == n and bool(valid) == (n > 0 and success), records
        return us / 1000

    def post(self, msg, w=0, l=0):
        self.check_window()
        if not u.PostMessageW(self.hwnd, msg, w, l):
            raise c.WinError()

    def key(self, vk):
        self.post(0x100, vk)

    def title(self):
        self.check_window()
        text = c.create_unicode_buffer(1024)
        u.GetWindowTextW(self.hwnd, text, 1024)
        return text.value

    def rect(self):
        self.check_window()
        r = wt.RECT()
        if not u.GetWindowRect(self.hwnd, c.byref(r)):
            raise c.WinError()
        return r.left, r.top, r.right, r.bottom

    def resize_small(self):
        self.check_window()
        dpi = u.GetDpiForWindow(self.hwnd)
        assert dpi >= 96
        w, h = 380 * dpi // 96, 256 * dpi // 96
        x, y, _, _ = self.rect()
        # SWP_ASYNCWINDOWPOS | NOMOVE | NOZORDER | NOACTIVATE
        if not u.SetWindowPos(self.hwnd, None, 0, 0, w, h, 0x4016):
            raise c.WinError()
        wait_for(lambda: self.rect() == (x, y, x + w, y + h))

    def capture(self, delay=.2):
        time.sleep(delay)
        self.check_window()
        if launch != subprocess.Popen:
            from private_desktop import capture
            l, t, r, b = self.rect()
            return capture(self.hwnd, r-l, b-t)
        return ImageGrab.grab(window=self.hwnd)

    def state(self):
        self.check_window()
        if launch == subprocess.Popen:
            raise RuntimeError('State queries require --isolated')
        from private_desktop import state
        return state(self.hwnd)

    def rss(self):
        return self.process.memory_info().rss / 2**20

    def cpu(self):
        t = self.process.cpu_times()
        return t.user + t.system


def packed(x, y):
    return (x & 65535) | ((y & 65535) << 16)


def smooth_motion(root):
    # The same marker must pass through intermediate widths on a wheel
    # gesture and a double-click. The toolbar fades over a flat white patch.
    path = root / 'motion.png'
    pattern = Image.new('RGB', (2304, 1536), (140, 140, 140))
    pattern.paste((248, 248, 248), (1056, 0, 1248, 1536))
    pattern.save(path)
    with Viewer(root, [path, path]) as v:
        v.resize_small()
        wait_for(lambda: v.state() & 8192)
        l, t, r, b = v.rect()
        w, h = r-l, b-t
        x, y = w // 2, h // 2
        middle = packed(x, y)
        patch = (x, h - round(61 * u.GetDpiForWindow(v.hwnd) / 96))

        def stripe(frame):
            row = frame.crop((0, y, w, y + 1)).getchannel('R')
            return sum(value > 200 for value in row.tobytes())

        def toggle():
            v.post(0x203, 1, middle)
            v.post(0x202, 0, middle)

        def follow(sample):
            # Sample our own render target on an unactivated desktop.
            # The unit tests check exact times without scheduling jitter.
            seen = []
            start = time.perf_counter()
            while time.perf_counter() - start < .16:
                seen.append(sample(v.capture(.012)))
            wait_for(lambda: v.state() & 8192)
            return seen, sample(v.capture(.06))

        def brightness(frame):
            return frame.getpixel(patch)[0]

        v.post(0x8074, 0, packed(x, h-1))
        shown = brightness(v.capture(.18))
        v.post(0x8074, 0, middle)
        fade, hidden = follow(brightness)
        fitted = stripe(v.capture(0))
        # Leave space for the double-click even at high desktop scales.
        steps = 4 if w < 960 else 1
        v.post(0x20a, (120 * steps) << 16, packed(l+x, t+y))
        zoom, enlarged = follow(stripe)
        toggle()
        actual, full = follow(stripe)
        toggle()
        back, restored = follow(stripe)
        assert 0 < fitted < enlarged < full
        assert abs(enlarged - fitted * 2**(steps / 4)) <= 3
        assert full == 192 and restored == fitted
        values = [('toolbar', shown, fade, hidden), ('wheel', fitted, zoom, enlarged),
                  ('double click', enlarged, actual, full), ('return', full, back, restored)]
        for name, before, seen, after in values:
            lo, hi = sorted((before, after))
            assert any(lo+1 < value < hi-1 for value in seen), (name, before, seen, after)
        print('PASS | wheel and double-click intermediate frames, fit return and toolbar fade')


def interaction(root):
    a, b = root / '一', root / 'Deux'
    a.mkdir()
    b.mkdir()
    one = a / 'frame 09.png'
    two = b / 'frame 01.png'
    three = a / 'frame 11.png'
    image = Image.new('RGB', (181, 113), (40, 80, 120))
    image.paste((250, 15, 15), (128, 14, 170, 43))
    image.save(one)
    Image.new('RGB', (187, 211), (45, 200, 90)).save(two)
    Image.new('RGB', (100, 144), (10, 20, 180)).save(three)
    with Viewer(root, [a / 'absent.png', one, one, a / 'readme.txt', two, one]) as v:
        assert v.title().startswith(one.name)
        assert v.state() & 128
        im = v.capture(.25)
        x, y = im.width // 2, im.height // 2
        marker = (250, 15, 15)
        assert im.getpixel((x+56, y-28)) == marker
        for dx, dy in [(28, 56), (-56, 28), (-28, -56), (56, -28)]:
            v.key(ord('R'))
            assert v.capture(.07).getpixel((x+dx, y+dy)) == marker
        assert not ImageChops.difference(im, v.capture(0)).getbbox()
        v.key(39)
        v.frame(2)
        assert v.title().startswith(two.name)
        v.key(39)
        v.frame(3)
        assert v.title().startswith(one.name)
        v.key(ord('R'))
        v.post(0x201, 1, packed(x, y))
        v.post(0x202, 0, packed(x-80, y+61))
        moved = v.capture()
        assert moved.getpixel((x-52, y+117)) == marker
        v.key(0x74)
        v.frame(4)
        assert v.title().startswith(one.name) and v.state() & 128
        assert not ImageChops.difference(moved, v.capture()).getbbox()
        v.post(0x201, 1, packed(x, y))
        v.key(0x70)
        wait_for(lambda: v.state() & 32)
        v.post(0x200, 1, packed(x+90, y+100))
        v.post(0x202, 0, packed(x+90, y+100))
        assert ImageChops.difference(moved, v.capture()).getbbox()
        v.key(27)
        wait_for(lambda: not v.state() & 32)
        assert not ImageChops.difference(moved, v.capture()).getbbox()
        v.key(0x70)
        wait_for(lambda: v.state() & 32)
        v.key(0x20)
        v.post(0x100, 0x20, 1 << 30)
        v.post(0x101, 0x20, 0xc0000001)
        wait_for(lambda: not v.state() & 32)
        assert not ImageChops.difference(moved, v.capture()).getbbox()
        assert len(v.records()) == 5
        v.key(ord('I'))
        wait_for(lambda: v.state() & 64)
        assert ImageChops.difference(moved, v.capture()).getbbox()
        v.key(ord('I'))
        assert not ImageChops.difference(moved, v.capture()).getbbox()
        v.key(37)
        v.frame(5)
        assert v.title().startswith(two.name)
        assert v.capture().getpixel((x, y)) == (45, 200, 90)
    with Viewer(root, a) as v:
        assert v.title().startswith(one.name) and not v.state() & 128
        v.key(39)
        v.frame(2)
        assert v.title().startswith(three.name)
        v.post(0x101, 39, 0xc0000001)
        v.post(0x100, 39, 1 << 30)
        time.sleep(.15)
        assert v.title().startswith(three.name) and len(v.records()) == 3
    print('PASS | cross-folder selection, missing and duplicate names, 4 turns, '
          'reload, canceled drag, help, info, folder argument')


def changed_file(root):
    path = root / 'reshoot.jpg'
    Image.new('RGB', (6000, 4000), (50, 10, 5)).save(path)
    with Viewer(root, [path, path]) as v:
        frame = v.capture(.2)
        xy = frame.width // 2, frame.height // 2
        assert frame.getpixel(xy)[0] >= 48
        assert not v.state() & 2
        # Same dimensions, different file length, held at the same pathname.
        newer = root / 'other.jpg'
        Image.new('RGB', (6000, 4000), (10, 30, 190)).save(newer, comment=b'updated')
        assert newer.stat().st_size != path.stat().st_size
        newer.replace(path)
        v.key(ord('I'))
        v.key(ord('1'))
        time.sleep(.4)
        assert not v.state() & (1 | 2 | 4 | 64)
        assert v.capture(0).getpixel(xy) == frame.getpixel(xy)
        v.key(0x74)
        wait_for(lambda: v.state() & (2 | 4 | 64) == 70)
        assert v.capture().getpixel(xy)[2] > 180
    # An export tool can deliberately preserve dimensions, length and dates.
    # An atomic replace must still invalidate a recently cached neighbor.
    path = root / 'cached.bmp'
    neighbor = root / 'other.bmp'
    replacement = root / 'export.bmp'
    old = (198, 86, 53)
    new = (43, 96, 217)
    for dest, color in [(path, old), (neighbor, (22, 25, 12)), (replacement, new)]:
        Image.new('RGB', (119, 107), color).save(dest)
    stamp = path.stat()
    os.utime(replacement, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    with Viewer(root, [path, neighbor]) as v:
        im = v.capture()
        xy = im.width // 2, im.height // 2
        assert im.getpixel(xy) == old
        v.key(39)
        v.frame(2)
        replacement.replace(path)
        assert path.stat().st_size == stamp.st_size
        assert path.stat().st_mtime_ns == stamp.st_mtime_ns
        v.key(37)
        v.frame(3)
        assert v.capture().getpixel(xy) == new
    print('PASS | safe preview until F5, metadata guard, equal-time equal-length replacement')


def unobstructed(root):
    path = root / 'tiny.png'
    Image.new('RGBA', (120, 120), (131, 86, 43, 215)).save(path)
    with Viewer(root, [path, path]) as v:
        v.resize_small()
        wait_for(lambda: v.state() & 8192)
        original = v.capture(.1)
        v.key(ord('H'))
        wait_for(lambda: v.state() & (512 | 64) == 576)
        chart = v.capture(.1)
        assert ImageChops.difference(original, chart).getbbox()
        for release in (0x101, 0x1f, 0x08):
            v.post(0x8073, 0, packed(-1, -1))
            wait_for(lambda: v.state() & 16)
            # No hidden hover targets should overlay a held glance.
            v.post(0x8074, 0, packed(original.width // 2, original.height - 52))
            assert not ImageChops.difference(original, v.capture(.04)).getbbox()
            assert v.state() & 512
            v.post(release, ord('Z') if release == 0x101 else 0)
            wait_for(lambda: not v.state() & 16)
            assert not ImageChops.difference(chart, v.capture(.04)).getbbox()
        x, y = original.width // 2, original.height // 2
        v.post(0x201, 1, packed(x, y))
        v.post(0x8074, 1, packed(x+20, y+20))
        moved = v.capture(.1)
        assert moved.getpixel((x, y)) == original.getpixel((x, y))
        v.post(0x202, 0, packed(x+20, y+20))
        assert v.capture(.1).getpixel((x, y)) == chart.getpixel((x, y))
    print('PASS | unobstructed Z and drag, chart restored on release, cancel and loss of focus')


def inspection(root):
    files = []
    for scale, value in [(1, (211, 95, 43)), (2, (131, 149, 247))]:
        w, h = 1200 * scale, 800 * scale
        shot = Image.new('RGB', (w, h), (16, 16, 16))
        sx, sy = w * 5 // 8, h // 4
        shot.paste(value, (sx-5, sy-5, sx+5, sy+5))
        files.append(root / f'frame{scale}.png')
        shot.save(files[-1])
    damaged = root / 'bad.jpg'
    damaged.write_bytes(b'bad')
    with Viewer(root, files + [damaged]) as v:
        left, top, right, bottom = v.rect()
        cx, cy = (right - left) // 2, (bottom - top) // 2
        v.key(ord('1'))
        v.key(ord('R'))
        v.post(0x201, 1, packed(cx, cy))
        v.post(0x202, 0, packed(cx-200, cy-150))
        assert v.capture().getpixel((cx, cy)) == (211, 95, 43)
        v.key(ord('L'))
        wait_for(lambda: v.state() & 4096)
        v.key(39)
        v.frame(2)
        second = v.capture()
        assert second.getpixel((cx, cy)) == (131, 149, 247)
        assert second.getpixel((cx-7, cy)) == (16, 16, 16)
        v.key(ord('H'))
        wait_for(lambda: v.state() & 512)
        assert ImageChops.difference(second, v.capture()).getbbox()
        v.key(39)
        v.frame(3, False)
        v.key(39)
        v.frame(4)
        wait_for(lambda: v.state() & 512)
        v.key(ord('H'))
        wait_for(lambda: not v.state() & (64 | 512))
        assert v.capture().getpixel((cx, cy)) == (211, 95, 43)
        v.key(ord('L'))
        v.key(39)
        v.frame(5)
        assert not v.state() & 4096 and v.capture().getpixel((cx, cy)) == (16, 16, 16)
    print('PASS | locked relative focus, rotation across sizes, histogram lifecycle, reset to fit')


def animation(root):
    poster, other = root / 'animated.gif', root / 'after.png'
    colors = [(221, 51, 12), (0, 197, 100), (55, 110, 245)]
    images = [Image.new('RGB', (147, 95), c) for c in colors]
    images[0].save(poster, save_all=True, append_images=images[1:], loop=0, duration=240)
    images[2].save(other)
    with Viewer(root, [poster, other]) as v:
        rect = v.rect()
        xy = (rect[2] - rect[0]) // 2, (rect[3] - rect[1]) // 2
        assert v.state() & 2048 and not v.state() & 1024
        assert v.capture(.4).getpixel(xy) == colors[0] and len(v.records()) == 2
        v.key(ord('P'))
        v.frame(3)
        v.key(ord('P'))
        wait_for(lambda: not v.state() & 1024)
        assert v.capture(.36).getpixel(xy) == colors[1]
        assert len(v.records()) == 4
        v.key(ord('P'))
        v.frame(4)
        assert v.capture(0).getpixel(xy) == colors[2]
        v.post(0x112, 0xf020)
        wait_for(lambda: u.IsIconic(v.hwnd))
        time.sleep(.55)
        assert len(v.records()) == 5
        v.post(0x112, 0xf120)
        wait_for(lambda: not u.IsIconic(v.hwnd))
        v.frame(5)
        assert v.capture(0).getpixel(xy) == colors[0]
        v.key(ord('H'))
        wait_for(lambda: v.state() & 512)
        assert not v.state() & 1024
        v.key(ord('H'))
        v.key(ord('P'))
        v.frame(6)
        v.key(39)
        v.frame(7)
        assert v.title().startswith(other.name)
        assert not v.state() & (1024 | 2048)
        assert v.capture(.6).getpixel(xy) == colors[2]
        assert len(v.records()) == 8
    print('PASS | GIF poster, play, pause, defer when minimized, resume, loop, inspection, cancel')


def smoke(root):
    with Viewer(root) as v:
        assert v.title() == 'Noir'
        assert v.capture().getbbox()
    folder = root / '测试 照片'
    folder.mkdir()
    # Opaque fiducial in a 50% transparent field, with odd-height raster.
    sample = Image.new('RGBA', (240, 161), (0, 200, 100, 128))
    sample.paste((240, 0, 0, 255), (147, 73, 154, 88))
    sample.save(folder / '相片1.png')
    Image.new('RGB', (3100, 2100), (45, 80, 220)).save(folder / '相片2.jpg')
    (folder / '相片10.jpg').write_bytes(b'damaged')
    with Viewer(root, folder / '相片1.png') as v:
        rect = v.rect()
        im = v.capture()
        cx, cy = im.width // 2, im.height // 2
        assert im.getpixel((cx, cy)) == (0, 100, 50)
        assert im.getpixel((cx+30, cy)) == (240, 0, 0)
        v.key(ord('T'))
        matte = v.capture()
        assert matte.getpixel((cx, cy)) == (127, 227, 177)
        assert matte.getpixel((cx-130, cy)) == (0, 0, 0)
        v.key(ord('T'))
        v.post(0x20a, 480 << 16, packed(rect[0]+cx+30, rect[1]+cy))
        z = v.capture(.5)
        assert z.getpixel((cx+30, cy))[0] >= 235
        assert z.getpixel((cx-160, cy))[1] == 100
        v.post(0x201, 1, packed(cx, cy))
        v.post(0x200, 1, packed(cx+90, cy+42))
        v.post(0x202, 0, packed(cx+90, cy+42))
        pan = v.capture()
        assert pan.getpixel((cx+120, cy+42))[0] >= 235
        v.key(48)
        assert v.capture().getpixel((cx+30, cy)) == (240, 0, 0)
        v.key(39)
        v.frame(2)
        assert v.title().startswith('相片2.jpg')
        v.key(39)
        v.frame(3, False)
        assert v.title().startswith('相片10.jpg')
        v.key(39)
        v.frame(4)
        assert v.title().startswith('相片1.png')

        # With CS_DBLCLKS a fast second thumb-button press becomes DBLCLK.
        point = packed(cx, cy)
        v.post(0x20b, 2 << 16, point)  # XBUTTON2 down
        v.post(0x20c, 2 << 16, point)
        v.frame(5)
        assert v.title().startswith('相片2.jpg')
        v.post(0x20d, 2 << 16, point)  # XBUTTON2 double-click
        v.post(0x20c, 2 << 16, point)
        v.frame(6, False)
        assert v.title().startswith('相片10.jpg')
        v.post(0x20b, 1 << 16, point)  # XBUTTON1 back
        v.post(0x20c, 1 << 16, point)
        v.frame(7)
        assert v.title().startswith('相片2.jpg')

        fullscreen = (0, 0, u.GetSystemMetrics(0), u.GetSystemMetrics(1))
        alt_enter = (1 << 29) | 1
        v.post(0x104, 13, alt_enter)
        wait_for(lambda: v.rect() == fullscreen)
        v.post(0x104, 13, alt_enter | (1 << 30))  # ignore auto-repeat
        v.key(0x24)  # Home also confirms the previous message was processed.
        v.frame(8)
        assert v.title().startswith('相片1.png') and v.rect() == fullscreen
        v.key(27)
        wait_for(lambda: v.rect() == rect)
        v.key(0x23)  # End
        v.frame(9, False)
        assert v.title().startswith('相片10.jpg')
        v.key(0x24)
        v.frame(10)
        assert v.title().startswith('相片1.png')

        for _ in range(31):
            v.key(39)
        wait_for(lambda: v.title().startswith('相片2.jpg'))
        wait_for(lambda: v.capture(.05).getpixel((cx, cy))[2] > 200)
        v.key(0x7a)
        wait_for(lambda: v.rect() == fullscreen)
        v.key(27)
        wait_for(lambda: v.rect() == rect)
        v.post(0x112, 0xf030)  # maximize
        time.sleep(.3)
        maximized = v.rect()
        assert u.IsZoomed(v.hwnd)
        v.key(0x7a)
        wait_for(lambda: v.rect() == fullscreen)
        v.key(27)
        wait_for(lambda: u.IsZoomed(v.hwnd) and v.rect() == maximized)
        v.post(0x112, 0xf120)
        wait_for(lambda: v.rect() == rect)
        v.resize_small()
        small = v.capture()
        assert small.getpixel((small.width // 2, small.height // 2))[2] > 200
    # 24 MP: going from a fit preview to full detail must preserve both
    # the active zoom and a translation requested during the decode.
    large = root / 'large.jpg'
    marker = Image.new('RGB', (6000, 4000), (0, 0, 0))
    marker.paste((255, 255, 255), (2940, 1940, 3060, 2060))
    marker.save(large, quality=97)
    del marker
    with Viewer(root, large) as v:
        im = v.capture()
        x, y = im.width // 2, im.height // 2
        assert im.getpixel((x, y))[0] > 245
        assert im.getpixel((x + 50, y))[0] < 10
        # Neither intermediate motion nor a tiny delta delivered only on
        # button-up should change the geometry of a fitted image.
        region = (x-55, y-55, x+55, y+55)
        for move in (True, False):
            v.post(0x201, 1, packed(x, y))
            if move:
                v.post(0x200, 1, packed(x+2, y-1))
            v.post(0x202, 0, packed(x+2, y+2))
            assert v.capture(.08).crop(region).tobytes() == im.crop(region).tobytes()
        v.key(49)
        v.post(0x201, 1, packed(x, y))
        # The release can carry a final movement with no intervening mouse move.
        v.post(0x200, 1, packed(x+90, y))
        v.post(0x202, 0, packed(x+140, y))
        if min(im.width/6000, im.height/4000) < .34:
            v.frame(2)
        im = v.capture()
        assert im.getpixel((x, y))[0] < 10
        assert im.getpixel((x+195, y))[0] > 245
        assert im.getpixel((x+205, y))[0] < 10
        # At 1:1, holding Z fits the entire photo. Auto-repeat must leave
        # the original, panned position intact for key-up.
        v.key(ord('Z'))
        v.post(0x100, ord('Z'), 1 << 30)
        overview = v.capture()
        assert overview.getpixel((x, y))[0] > 245
        assert overview.getpixel((x+50, y))[0] < 10
        v.post(0x101, ord('Z'), 0xc0000001)
        restored = v.capture()
        assert restored.getpixel((x, y))[0] < 10
        assert restored.getpixel((x+195, y))[0] > 245
        assert restored.getpixel((x+205, y))[0] < 10
        v.post(0x112, 0xf020)
        wait_for(lambda: u.IsIconic(v.hwnd))
        time.sleep(.3)
        v.post(0x112, 0xf120)
        wait_for(lambda: not u.IsIconic(v.hwnd))
        im = v.capture(.45)
        assert im.getpixel((x+195, y))[0] > 245
        assert im.getpixel((x+205, y))[0] < 10
        # Double-click from a panned 1:1 crop back to fit, then zoom at
        # the center. Check the final geometry independently of frame rate.
        for actual in (False, True):
            v.post(0x203, 1, packed(x, y))
            v.post(0x202, 0, packed(x, y))
            im = v.capture(.3)
            assert im.getpixel((x, y))[0] > 245
            assert (im.getpixel((x+50, y))[0] > 245) == actual
    print('PASS | alpha, matte, zoom, drag, fit, navigation, side buttons, bad file, '
          'fullscreen, key repeat, restore, small window, click jitter, JPEG detail, hold Z, minimize, double-click')


def benchmark(root, path, runs, sample=1):
    timings, external = [], []
    for i in range(runs):
        with Viewer(root, path) as v:
            timings.append(v.frame(1 if path else 0))
            external.append(v.external)
            if i == runs-1:
                time.sleep(.8)
                rss = v.rss()
                cpu = v.cpu()
                time.sleep(2)
                idle = (v.cpu() - cpu) * 1000
    print(f'sample {sample}' if path else 'empty', 'ms', timings, 'median', median(timings),
          'external median', round(median(external), 2),
          'RSS MiB', round(rss, 1), 'idle CPU ms/2s', round(idle, 2), flush=True)


def browse(root, source):
    """Use one private copy, with 60 names, on an NTFS volume."""
    first = root / ('DSC0' + source.suffix)
    shutil.copyfile(source, first)
    for i in range(1, 60):
        os.link(first, root / (f'DSC{i}' + source.suffix))
    with Viewer(root, first) as v:
        times = []
        for i in range(1, 9):
            time.sleep(.5)
            start = time.perf_counter()
            v.key(39)
            v.frame(i + 1)
            times.append(round((time.perf_counter() - start) * 1000, 2))
            assert v.title().startswith(f'DSC{i}.')
        print('8 forward (ms)', times, 'median', median(times))
        time.sleep(.5)
        start = time.perf_counter()
        before = len(v.records())
        for _ in range(45):
            v.post(0x100, 39, 1 << 30)
            time.sleep(.033)
        elapsed = time.perf_counter() - start
        frames = len(v.records()) - before
        print('held right', round(elapsed, 3), 'seconds, submitted', frames, 'photos')
        time.sleep(.6)
        print('RSS MiB', round(v.rss(), 1))


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Verification needs assertions. Disable -O and PYTHONOPTIMIZE.')
    parser = argparse.ArgumentParser()
    parser.add_argument('--isolated', action='store_true')
    parser.add_argument('--bench', action='store_true')
    parser.add_argument('--browse', type=Path)
    parser.add_argument('--exe', type=Path, default=exe)
    parser.add_argument('--runs', type=int, default=5)
    parser.add_argument('paths', type=Path, nargs='*')
    args = parser.parse_args()
    if args.runs < 1:
        parser.error('--runs must be at least 1')
    exe = args.exe.resolve()
    if args.isolated:
        isolate()
    with tempfile.TemporaryDirectory(prefix='noir-') as temp:
        root = Path(temp)
        if args.browse:
            browse(root, args.browse)
        elif args.bench:
            for sample, path in enumerate([None] + args.paths):
                benchmark(root, path, args.runs, sample)
        else:
            smoke(root)
            if args.isolated:
                smooth_motion(root)
                interaction(root)
                changed_file(root)
                unobstructed(root)
                inspection(root)
                animation(root)
