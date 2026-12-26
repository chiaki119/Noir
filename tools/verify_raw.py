"""Exercise the Windows executable on hash-pinned Sony, Ricoh and Fujifilm files.

Fetch with raw_samples.py first. Use --isolated on a shared machine.
Only temporary copies are changed. Logs contain no EXIF or user paths.
"""
import argparse
from pathlib import Path
import shutil
from statistics import median
import tempfile
import time

import raw_samples
import verify
from verify import Viewer, wait_for
from PIL import Image, ImageChops


def rendered(viewer, n, kind, expected):
    viewer.frame(n, success=(kind != "none"))
    cols = viewer.log.read_text(encoding="ascii").splitlines()[n].split()
    assert cols[3] == kind, (n, kind, cols)
    size = tuple(map(int, cols[4:6]))
    assert tuple(map(int, cols[6:])) == expected, (expected, cols)
    if kind != "none":
        assert all(0 < a <= b for a, b in zip(size, expected)), cols
    return size


def detail(viewer, n, kind, expected):
    """Record a 1:1 submission only when a higher raster is pending."""
    if rendered(viewer, n, kind, expected) == expected:
        return n, None
    start = time.perf_counter()
    viewer.key(ord("1"))
    assert rendered(viewer, n + 1, kind, expected) == expected
    return n + 1, (time.perf_counter() - start) * 1000


def specimen(root, folder, sample, runs):
    path = folder / sample.name
    fit, external, zoom, camera, rss, peaks = [], [], [], [], [], []
    with tempfile.TemporaryDirectory(dir=root) as one:
        first = Path(one) / sample.name
        shutil.copyfile(path, first)
        for _ in range(runs):
            with Viewer(root, first) as v:
                fit.append(v.frame(1))
                external.append(v.external)
                rss.append(v.rss())
                n, elapsed = detail(v, 1, "sensor", sample.developed)
                peaks.append(v.process.memory_info().peak_wset / 2**20)
                if elapsed is not None:
                    zoom.append(elapsed)
                v.key(ord("0"))
                start = time.perf_counter()
                v.key(ord("C"))
                v.frame(n + 1)
                camera.append((time.perf_counter() - start) * 1000)
                n, _ = detail(v, n + 1, "camera", sample.camera)
                v.key(ord("0"))
                v.key(ord("D"))
                rendered(v, n + 1, "sensor", sample.developed)
        values = [median(fit), median(external), median(zoom) if zoom else None,
                  median(camera), median(rss), max(peaks)]
        print(sample.name, *(f"{v:.1f}" if v is not None else "-" for v in values), flush=True)


def raster_benchmarks(root, folder, runs):
    """A repeatable JPEG, alpha PNG and empty launch in isolated directories."""
    print("1 = GR III embedded JPEG, 2 = translucent 4K PNG")
    verify.benchmark(root, None, runs)
    raw_samples.verify(folder / "gr.dng", raw_samples.SAMPLES[1])
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        jpg = Path(tmp) / "camera.jpg"
        with (folder / "gr.dng").open("rb") as file:
            file.seek(30425920)
            jpg.write_bytes(file.read(2949020))
        verify.benchmark(root, jpg, runs, 1)
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        png = Path(tmp) / "alpha.png"
        Image.new("RGBA", (3840, 2160), (40, 75, 110, 128)).save(png)
        verify.benchmark(root, png, runs, 2)


def proof(root, folder):
    # The pinned GR III has exactly one 6112 x 4064 lossless sensor strip.
    # Its RGB thumbnail and full-resolution JPEG lie on either side of it.
    # Do not use these offsets with any other file.
    original = folder / "gr.dng"
    raw_samples.verify(original, raw_samples.SAMPLES[1])
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        photos = Path(tmp)
        first = photos / "1.dng"
        shutil.copyfile(original, first)
        data = bytearray(first.read_bytes())
        for offset, length in [(163200, 57600), (30425920, 2949020)]:
            data[offset:offset + length] = bytes(length)
        (photos / "2.dng").write_bytes(data)
        data = bytearray(first.read_bytes())
        data[220800:30425920] = bytes(30205120)
        (photos / "3.dng").write_bytes(data)
        (photos / "4.dng").write_bytes(b"II*\x00\x08\x00\x00\x00")
        del data
        size = (6000, 4000)
        with Viewer(root, first) as v:
            rendered(v, 1, "sensor", size)
            v.key(39)
            rendered(v, 2, "sensor", size)
            v.key(ord("C"))
            rendered(v, 3, "none", (0, 0))
            v.key(39)
            rendered(v, 4, "camera", size)
            v.key(ord("D"))
            rendered(v, 5, "none", (0, 0))
            v.key(39)
            rendered(v, 6, "none", (0, 0))
            v.key(39)
            rendered(v, 7, "sensor", size)
    print("PASS | stripped previews, stripped sensor, invalid header, recovery")


def navigate(root, folder, samples):
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        paths = []
        for i, s in enumerate(samples[:8]):
            path = Path(tmp) / (str(i + 1) + Path(s.name).suffix)
            shutil.copyfile(folder / s.name, path)
            paths.append(path)
        with Viewer(root, paths[0]) as v:
            latency = []
            for i in range(1, 2 * len(paths) + 1):
                time.sleep(.25)
                start = time.perf_counter()
                v.key(39)
                j = i % len(paths)
                rendered(v, i + 1, "sensor", samples[j].developed)
                latency.append((time.perf_counter() - start) * 1000)
                assert v.title().startswith(paths[j].name)
            print("Forward ms", [round(x, 1) for x in latency], "median", round(median(latency), 1))
            # A new request should supersede any in-flight full-resolution job.
            v.key(ord("1"))
            for _ in range(39):
                v.key(39)
                time.sleep(.018)
            j = 39 % len(paths)
            wait_for(lambda: v.title().startswith(paths[j].name))
            # INFO: the title may lead the actual paint. Use a known final
            # rendition change to fence both the selection and decoder queue.
            v.key(ord("C"))
            wait_for(lambda: b" camera " in v.log.read_bytes().splitlines()[-1])
            n = len(v.records()) - 1
            rendered(v, n, "camera", samples[j].camera)
            time.sleep(.25)
            assert len(v.records()) == n + 1
            print("PASS | rapid navigation, cancellation, final source and dimensions")


def regions(root, folder, sample, turn=False):
    """Compare held-Z crops and their full sensor equivalents on the render target."""
    path = folder / sample.name
    # Duplicate argument scopes prefetch to one file without copying the RAW.
    with Viewer(root, [path, path]) as v:
        assert rendered(v, 1, "sensor", sample.developed) != sample.developed
        if turn:
            v.key(ord("R"))
        l, t, r, b = v.rect()
        cx, cy = (r - l) // 2, (b - t) // 2
        # Outside the client Z uses its exact center, including half-pixels.
        points = [(-1, -1), (cx + cx // 4, cy - cy // 4)]
        wait_for(lambda: v.state() & 8192)
        before = v.capture(.1)
        seen = []
        latency = []
        for point in (points[0], points[1], points[1]):
            start = time.perf_counter()
            v.post(0x8073, 0, verify.packed(*point))
            # Shown region, idle worker and active peek. A capture would
            # repaint, so measure actual presentation first.
            wait_for(lambda: v.state() & 0x15 == 0x15)
            latency.append(round((time.perf_counter() - start) * 1000, 1))
            seen.append(v.capture(0))
            v.post(0x101, ord("Z"), 0xc0000001)
            wait_for(lambda: v.state() & 0x1f == 0x0c)
            assert not ImageChops.difference(before, v.capture(0)).getbbox()
        assert ImageChops.difference(*seen[:2]).getbbox()
        assert not ImageChops.difference(*seen[1:]).getbbox()
        assert len(v.records()) == 2
        peek_peak = v.process.memory_info().peak_wset / 2**20
        v.key(ord("1"))
        rendered(v, 2, "sensor", sample.developed)
        # Let the zoom toast expire before comparing all pixels.
        time.sleep(.8)
        assert not ImageChops.difference(seen[0], v.capture(0)).getbbox()
        v.key(ord("0"))
        time.sleep(.8)
        v.post(0x8073, 0, verify.packed(*points[1]))
        wait_for(lambda: v.state() & 0x12 == 0x12)
        assert not ImageChops.difference(seen[1], v.capture(.1)).getbbox()
        print("PASS |", sample.name, "turned" if turn else "normal", "exact sensor crops,",
              "first / moved / repeat ms", latency, "peak through Z MiB", round(peek_peak, 1),
              "through full MiB", round(v.process.memory_info().peak_wset / 2**20, 1), flush=True)


def compare(root, folder):
    """Lock two 100 MP frames at 1:1. The old crop's timer cannot evict a visible one."""
    # The third large sensor cannot be prefetched. It must not evict
    # the useful reverse-direction preview of the first picture.
    third = root / "third.raf"
    shutil.copyfile(folder / "gfx14.raf", third)
    paths = [folder / "gfx14.raf", folder / "gfx16.raf", third]
    with Viewer(root, paths) as v:
        v.key(ord("L"))
        v.key(ord("1"))
        wait_for(lambda: v.state() & 0x1005 == 0x1005)
        first = v.capture(.85)
        v.key(39)
        v.frame(2)
        wait_for(lambda: v.state() & 0x1005 == 0x1005)
        time.sleep(.3)
        start = time.perf_counter()
        v.key(37)
        v.frame(3)
        fit = (time.perf_counter() - start) * 1000
        wait_for(lambda: v.state() & 0x1005 == 0x1005)
        crop = (time.perf_counter() - start) * 1000
        time.sleep(4.7)
        assert v.state() & 0x1005 == 0x1005
        assert len(v.records()) == 4
        assert not ImageChops.difference(first, v.capture(0)).getbbox()
        v.key(ord("L"))
        rendered(v, 4, "sensor", (11648, 8736))
        assert not v.state() & 4096
        assert not ImageChops.difference(first, v.capture(1.3)).getbbox()
        print(f"PASS | locked 1:1, retained crop, reverse {fit:.1f} ms, sharp {crop:.1f} ms")


def main():
    if not __debug__:
        raise SystemExit("Run with assertions enabled (without -O).")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--isolated", action="store_true")
    parser.add_argument("--exe", type=Path, default=verify.exe)
    parser.add_argument("--samples", type=Path, default=raw_samples.DEFAULT_DIR)
    parser.add_argument("--runs", type=int, default=1)
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--gfx", action="store_true")
    parser.add_argument("--regions", action="store_true",
                        help="Only check Z/detail on an isolated window-tests build")
    parser.add_argument("--gr-iv", type=Path,
                        help="Optional GR IV sample 1 from raw-files.com/ricoh.html (see docs/raw.md)")
    parser.add_argument("--raster", action="store_true", help="Also benchmark JPEG, PNG and empty startup")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    if args.regions and not args.isolated:
        parser.error("--regions requires --isolated and a window-tests build")
    verify.exe = args.exe.resolve()
    if args.isolated:
        verify.isolate()
    samples = raw_samples.selected_samples(args.all, args.gfx)
    for s in samples:
        raw_samples.verify(args.samples / s.name, s)
    if args.gr_iv:
        # The photographer offers this file for testing. It is not in the CC0 set.
        gr_iv = raw_samples.Sample(
            args.gr_iv.name, 31_806_950, "https://raw-files.com/ricoh.html",
            "1f5a4c67a9b56628793eeac785930af189014743426342b38f8cf5767b64432a",
            (6192, 4128), (6192, 4128),
        )
        raw_samples.verify(args.gr_iv, gr_iv)
    with tempfile.TemporaryDirectory(prefix="noir-raw-") as tmp:
        root = Path(tmp)
        if args.regions:
            for s in samples:
                if s.name in ("sony.arw", "gfx14.raf", "gfx16.raf"):
                    for i in range(args.runs):
                        regions(root, args.samples, s, s.name == "gfx16.raf")
            if args.gfx or args.all:
                compare(root, args.samples)
            return
        if args.raster:
            raster_benchmarks(root, args.samples, args.runs)
        print("Sample | fit ms | external ms | 1:1 ms | camera switch ms | fit RSS MiB | peak through 1:1 MiB")
        for s in samples:
            specimen(root, args.samples, s, args.runs)
        if args.gr_iv:
            specimen(root, args.gr_iv.parent, gr_iv, args.runs)
        proof(root, args.samples)
        navigate(root, args.samples, samples)


if __name__ == "__main__":
    main()
