# Noir 0.2.0 measurements

These are local x64 Release results with Rust 1.101.0, static CRT, thin LTO and the production camera table. The test PC ran Windows 11 build 26300 on a Ryzen 7 9800X3D, 32 GiB RAM and a GeForce RTX 5090 D v2. The display was 3840 × 2160 at 150%, with a 1650 × 1107 window. RAW development ran on the CPU. Direct2D can use the GPU for display.

## Opening a file

Three fresh processes per sample. Each file was alone in a temporary directory and had already been read. **Fit** measures from Rust main through the first successful Direct2D EndDraw with the photograph, excluding the blank frame. **External** starts before process creation and ends when the harness observes the visible window and complete timing record, polled roughly every 2 ms. Both are medians. Neither measures disk-cold startup, desktop composition or panel latency.

| File | Fit ms | External ms | 1:1 ms | C ms | Fit MiB | Peak MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Empty window | 19.7 | 26.2 | — | — | 40.0 | — |
| 3840 × 2160 translucent solid PNG | 39.4 | 46.0 | — | — | 89.5 | — |
| 6000 × 4000 GR III JPEG, standalone | 66.3 | 72.9 | — | — | 95.0 | — |
| α7 III compressed | 53.3 | 59.2 | 88.7 | 42.6 | 95.1 | 284.8 |
| α7 IV lossless L | 108.8 | 114.6 | 257.6 | 56.5 | 113.1 | 465.2 |
| α7R V lossless L | 108.2 | 114.3 | 233.3 | 50.4 | 125.0 | 649.3 |
| α7CR lossless L | 103.5 | 109.9 | 232.9 | 45.8 | 124.7 | 641.7 |
| α7CR lossless M | 167.8 | 173.8 | — | 40.5 | 176.7 | 494.0 |
| GR III | 72.2 | 78.0 | 107.3 | 83.1 | 95.6 | 290.0 |
| GR IV | 72.4 | 79.2 | 111.8 | 86.3 | 97.6 | 303.2 |

**1:1** is additional key-to-submission latency for a higher resolution sensor raster. The M sample already opens at full resolution. **C** times switching to the camera JPEG after returning to fit. Neither is included in the launch numbers. The α7 IV L file requests geometric lens correction. The α7CR L file here does not. Lens correction can add substantial CPU work, especially at 60 MP.

Fit memory is process working set including shared pages. RAW rows use the median right after first display and the largest process peak up through the sensor detail step, before C. Ordinary image rows use the last process 0.8 seconds after display. For those rows the subsequent two-second user and kernel CPU time delta was below counter resolution. Memory figures exclude dedicated VRAM.

## Navigation

The first eight [public samples](../tools/raw_samples.py) were visited twice in one window with 250 ms between a completed draw and the next Right key. The 16 observed key-to-submission times in milliseconds were:

```text
24.4  17.0  6.6  80.5  51.1  4.4  80.2  4.8
 6.6   4.4  4.5  94.4  55.1  4.4  77.0  4.5
```

The median was 11.8 ms with read-ahead enabled. The range reflects cache hits, different compression modes and full-size decodes. A burst of 39 separate key presses at 18 ms intervals finished on the expected photo and accepted the final source switch.

## Reproduce

Run from the project root on Windows. The first group is suitable for CI. Two opt-in timing tests are ignored by default.

```powershell
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --release
python tools/release.py
```

The desktop checks need an interactive session, Python 3.11+, Pillow with window capture support and psutil. The default public sample set is two files, about 56 MiB. The full 27-file CC0 set takes about 1.11 GiB. Downloads stay under the ignored target directory.

```powershell
python -m pip install "Pillow>=11.2.1" psutil
python tools/verify.py --exe dist/Noir.exe
python tools/raw_samples.py --all
python tools/verify_raw.py --exe dist/Noir.exe --all --raster --runs 3
```

For the final row, download [GR IV sample 1](https://raw-files.com/ricoh.html) for local testing and append `--gr-iv ".\_R001301.DNG"` with its actual path. The verifier checks the expected size and hash. To run only the two standard RAW files, omit `--all` from both commands. The harness sets `NOIR_TIMINGS` for each child process. The log contains elapsed microseconds, frame generation, success, source, rendered width and height and full dimensions. It contains no path or EXIF data.
