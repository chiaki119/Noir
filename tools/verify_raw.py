"""Exercise the actual Windows executable on hash-pinned Sony and Ricoh files.

Fetch with raw_samples.py first. Run on a desktop with an unobscured primary
display. Only temporary copies are changed. Logs contain no EXIF or user paths.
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
from PIL import Image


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


def main():
    if not __debug__:
        raise SystemExit("Run with assertions enabled (without -O).")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=verify.exe)
    parser.add_argument("--samples", type=Path, default=raw_samples.DEFAULT_DIR)
    parser.add_argument("--runs", type=int, default=1)
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--gr-iv", type=Path,
                        help="Optional GR IV sample 1 from raw-files.com/ricoh.html (see docs/raw.md)")
    parser.add_argument("--raster", action="store_true", help="Also benchmark JPEG, PNG and empty startup")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    verify.exe = args.exe.resolve()
    samples = raw_samples.SAMPLES if args.all else raw_samples.SAMPLES[:2]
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
