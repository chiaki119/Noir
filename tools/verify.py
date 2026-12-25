"""Interactive desktop checks for the Release binary. Only targets our own PID.

Run from the checkout with Python 3.11+, Pillow >=11.2 and psutil.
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

from PIL import Image, ImageGrab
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
        command = [exe] + ([path] if path else [])
        self.start = time.perf_counter()
        self.child = subprocess.Popen(command, env=dict(os.environ, NOIR_TIMINGS=str(self.log)))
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
        return ImageGrab.grab(window=self.hwnd)

    def rss(self):
        return self.process.memory_info().rss / 2**20

    def cpu(self):
        t = self.process.cpu_times()
        return t.user + t.system


def packed(x, y):
    return (x & 65535) | ((y & 65535) << 16)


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
    print('PASS | alpha, matte, zoom, drag, fit, navigation, side buttons, bad file, '
          'fullscreen, key repeat, restore, small window, JPEG detail, hold Z, minimize')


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
    parser.add_argument('--bench', action='store_true')
    parser.add_argument('--browse', type=Path)
    parser.add_argument('--exe', type=Path, default=exe)
    parser.add_argument('--runs', type=int, default=5)
    parser.add_argument('paths', type=Path, nargs='*')
    args = parser.parse_args()
    if args.runs < 1:
        parser.error('--runs must be at least 1')
    exe = args.exe.resolve()
    with tempfile.TemporaryDirectory(prefix='noir-') as temp:
        root = Path(temp)
        if args.browse:
            browse(root, args.browse)
        elif args.bench:
            for sample, path in enumerate([None] + args.paths):
                benchmark(root, path, args.runs, sample)
        else:
            smoke(root)
