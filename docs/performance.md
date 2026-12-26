# Noir measurements and verification

## 0.4.0 development measurements

The following development measurements used isolated Win32 desktops, two logical processors at below-normal priority and a 1650 × 1107 client area. Other work was running on the PC. Use these as local comparisons under a CPU limit. The older unrestricted baseline below used different conditions.

For a 9504 × 6336 synthetic picture, two optimized test builds alternated for four launches each. The table gives the largest process peak working set observed through fit, in MiB. The first build decoded full-size lossless images. The second averaged 2 × 2 blocks as the decoded strips arrived. Both rendered the same fitted pixels in all three comparisons.

| Input | Full raster | Streamed overview |
| --- | ---: | ---: |
| Translucent PNG | 333.2 | 159.5 |
| TIFF | 333.6 | 159.0 |
| BMP | 333.2 | 158.8 |

On the [public GFX100S files](../tools/raw_samples.py), the first center Z view took 95 ms on the 14-bit file and 106 ms on the rotated 16-bit file in one run. The test waited for the actual crop to reach the render target. Repeating the previous position took 2.4 and 2.1 ms respectively. Peak working set through Z was 442 and 467 MiB, rising to 927 and 971 MiB after requesting a complete 1:1 development. Each captured crop matched the corresponding full development pixel for pixel. These are individual observations, sensitive to the cache, system load, file and driver.

## 0.2.0 baseline

These are local x64 Release results with Rust 1.101.0, static CRT, thin LTO and the production camera table. The test PC ran Windows 11 build 26300 on a Ryzen 7 9800X3D, 32 GiB RAM and a GeForce RTX 5090 D v2. The display was 3840 × 2160 at 150%, with a 1650 × 1107 window. RAW development ran on the CPU. Direct2D can use the GPU for display.

### Opening a file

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

### Navigation

The first eight [public samples](../tools/raw_samples.py) were visited twice in one window with 250 ms between a completed draw and the next Right key. The 16 times below measure key press to submission in milliseconds.

```text
24.4  17.0  6.6  80.5  51.1  4.4  80.2  4.8
 6.6   4.4  4.5  94.4  55.1  4.4  77.0  4.5
```

The median was 11.8 ms with read-ahead enabled. The range reflects cache hits, different compression modes and full-size decodes. A burst of 39 separate key presses at 18 ms intervals finished on the expected photo and accepted the final source switch.

## Reproduce

Run from the project root on Windows. The first group is suitable for CI. Six opt-in tests cover three timings and three comparisons with external files. The packaging command replaces the main artifacts in the local dist directory.

```powershell
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --release
python tools/release.py
```

The desktop checks need a Windows session, Python 3.11+, Pillow and psutil. The default public set contains two files, about 56 MiB. The full set contains 29 CC0 files, about 1.34 GiB. Downloads stay under the ignored target directory. The isolated checks create a separate desktop without switching to it. The verification-only build allows readback of its own render target. The portable build omits this facility.

```powershell
python -m pip install "Pillow>=11.2.1" psutil
python tools/raw_samples.py --all
python tools/verify_raw.py --isolated --exe dist/Noir.exe --all --raster --runs 3
cargo build --locked --release --features window-tests --target-dir target/window-checks
python tools/verify.py --isolated --exe target/window-checks/release/noir.exe
python tools/verify_raw.py --isolated --regions --gfx --exe target/window-checks/release/noir.exe
```

For the optional GR IV row see [RAW samples and commands](raw.md#reproducing-the-checks). The harness sets NOIR_TIMINGS for each child process. The log contains elapsed microseconds, frame generation, success, source, rendered width and height and full dimensions. It contains no path or EXIF data.

For the WIC pixel test, set NOIR_RASTER_CHECK to a PNG, TIFF, BMP or JPEG file or a directory containing them. Run `cargo test --release fit_and_peek_match_full_wic -- --ignored --nocapture`. Include opaque and transparent images over 16 MP. The test compares eligible 1:1 crops against the full image at five positions and checks the streamed non-JPEG overview against an independent pass over the decoded image.
