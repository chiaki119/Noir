# Developing RAW files in Noir

**D** develops sensor data for the supported camera and recording modes below. **C** opens the camera JPEG in an ARW, DNG or RAF. The choice follows you through the folder and resets to D in a new window. Press **I** to see the source, current raster size, available dimensions and zoom.

A camera may store a small JPEG, a full-size JPEG, or a black-and-white rendering of a color scene. One of the Ricoh GR IIIx test files does exactly that. Replacing the JPEG in the background would change the photograph in front of the viewer. Noir keeps these sources separate throughout zooming and navigation.

## Tested configurations

The table covers working files in this release. Other firmware, drive modes and crops may behave differently. File extensions alone are insufficient to select a sensor decoder.

| Camera | Sensor data tested | Notes |
| --- | --- | --- |
| Fujifilm GFX100S | 14-bit and 16-bit lossless compressed Bayer RAF | Both 4:3 files develop to 11648 × 8736. The camera JPEG is 4000 × 3000. |
| Sony DSLR-A100 | ARW1 | 3872 × 2592. The embedded JPEG is only 640 × 480. |
| Sony α5000 (ILCE-5000) | ARW2, 12-bit compressed | 5456 × 3632 with a 1616 × 1080 camera JPEG. Landscape and portrait checked. Added in v0.3.0. |
| Sony α7 II | ARW2 | Daylight and tungsten samples. |
| Sony α7 III | ARW2 and uncompressed | Both 12-bit and 14-bit source labels on compressed files. The test JPEG is 1616 × 1080. |
| Sony α7 IV | ARW2, uncompressed, lossless L/M/S | Full-frame M and S are three-channel data. |
| Sony α7R V | ARW2 and lossless L | 9504 × 6336. |
| Sony α7CR | ARW2, uncompressed, lossless L/M/S | Five full-frame files and four APS-C variants. The APS-C M sample is Bayer. Full-frame M and S are three-channel. |
| Ricoh GR, GR II | Lossless JPEG Bayer DNG | Includes a GR II file with a 35 mm crop and a radial gain opcode. |
| Ricoh GR III, GR IIIx | Lossless JPEG Bayer DNG | 6000 × 4000. Camera effects and peripheral brightness can differ. |
| Ricoh GR IV | Lossless JPEG Bayer DNG | 6192 × 4128 from the standard color model. |

For RAF, D requires a Fujifilm GFX100S with Bayer data identified by FlashRaw as `FujiCompressed`. The two lossless files above establish coverage for those settings only. Uncompressed RAF, X-Trans, other Fujifilm bodies, linear phone DNGs, other DNG compression schemes and monochrome bodies are outside the sensor support list.

C can work on other models if Noir recognizes the container and finds a usable JPEG. If the selected source is unavailable, Noir shows a message and keeps the selected mode.

## Decoder boundary

[Noir's RAW entry point](../src/raw.rs) checks the TIFF header for ARW and DNG or the Fujifilm signature for RAF. Whole-file decoding also checks the parsed format against the extension. Noir never passes a RAW path to the system RAW handler.

- **Develop.** [FlashRaw 0.7.1](https://github.com/ybouane/flashraw/tree/cd5e014cad007b836aeccac42a05d99326ee13e3) runs on the CPU with SIMD and Rayon. Noir requires a recognized camera, supported layout, white balance and color matrix. It disables preview fallback, asks for strict decoding, and checks the returned source, warnings, completeness, size and byte count. Only a complete sensor frame is accepted.
- **Camera.** The [RAF reader](../src/raf.rs) checks the JPEG offset and length in the first 92 bytes and reads just that segment. For ARW and DNG, Noir first tries a [bounded directory and JPEG header check](../src/raw/embedded.rs). Unfamiliar layouts fall back to the whole-file parser. At 100% Noir requests the largest usable JPEG. When framing agrees within 0.4%, a smaller JPEG can serve a fitted view with up to 20% enlargement. A damaged smaller preview can be retried with the larger JPEG. The Windows JPEG decoder receives only JPEG bytes. Noir verifies dimensions, applies orientation once and handles embedded profiles like other JPEGs.
- **Detail.** At up to 40% fit, Bayer crops with two even dimensions start at half width and height (5824 × 4368 on the tested GFX100S files). Zooming past that threshold requests full detail on the same canvas. FlashRaw's automatic full-size Bayer path uses AHD. Odd-sized crops and three-channel Sony variants go directly to full size. Some noise and edge detail can change on refinement.
- **Focus check.** Holding **Z** can display a [1:1 sensor crop](../src/raw/region.rs) without developing the entire frame. Eligible files are compressed GFX100S RAF and supported Sony ARW2 or lossless Bayer files with no active lens corrections, opcodes or black-level measurement from masked pixels. Noir still reads the RAW file. It maps the request back through orientation and crop, adds an eight-pixel margin where available and aligns to Bayer pairs. Other cases use full development.

The renderer receives opaque 8-bit sRGB pixels. The developer uses as-shot white balance, the camera or file matrix and FlashRaw's standard tone processing. Sony and Fujifilm files use a [small, reviewed camera table](licenses.md#camera-table-provenance). DNGs must supply their own matrix. The developer respects the DNG baseline exposure and supported pixel operations. Sony's reduced YCbCr data already carries a white balance and is handled accordingly.

For Sony Bayer images with an explicitly enabled, available distortion calibration, Noir applies the camera's embedded geometry at both resolutions. A validated lateral chromatic aberration correction can run in the same pass if enabled. The output dimensions remain constant. This extra bicubic pass trades speed for more faithful framing. It does not apply experimental Sony shading models. Required DNG corrections follow the DNG decoder's own rules.

## What to expect from color

An embedded JPEG is a reference for the camera's look. It can include proprietary tone curves, lens shading, geometric crops, local contrast, noise reduction and creative styles. In particular, some Ricoh files render darker toward the edges. Applying a constant exposure boost would also lift correctly exposed central areas. Use C to review the camera's exact rendition when it is available.

This version is for viewing on an SDR sRGB display. It does not provide a calibrated proof, HDR output or a RAW editor. Sensor compatibility and reproduction of a manufacturer's JPEG are separate questions.

## Limits and cancellation

- Whole-file reads are capped at 512 MiB in the foreground and 96 MiB for read-ahead, with a further limit of one quarter of available physical memory. Chunks are at most 4 MiB. Direct JPEG reads are capped at 96 MiB and one quarter of available memory. RAF camera mode can therefore open a bounded JPEG even in a file larger than 512 MiB.
- Sensor development allows 16,384 pixels per edge and 210 million stored samples. The full crop may contain up to 70 million pixels for ARW and DNG or 104,857,600 pixels for RAF (400 MiB at four bytes per pixel).
- The estimated working allocation beyond the input is capped at 2 GiB. It must also stay within half of available physical memory in the foreground or one quarter in the background, leaving 512 MiB in reserve. The padded crop buffer must fit alongside the full-frame estimate. The requested region may cover at most 10 million pixels and must be smaller than a third of the frame. With margins it may reach 11 million pixels.
- Foreground work uses up to eight available threads. Read-ahead uses at most four and never starts a full-size sensor development. The [adjacent-frame cache](architecture.md#scheduling) has its own budget.
- The decoder checks cancellation cooperatively. Rust panics that unwind through the decoder boundary become load errors. Decoding runs in process. The limits are estimates and cannot protect against every out-of-memory or native codec failure. A damaged stream without checksums can still yield plausible pixels. Open files from sources you trust.

## Reproducing the checks

The Rust tests construct a small lossless Bayer DNG in memory with a known crop, orientation and brightness step. The [desktop verifier](../tools/verify_raw.py) exercises both sources and full detail in the actual executable. It clears preview and sensor segments in separate temporary copies of the pinned GR III file, checks the other source still works, then tests a truncated header and recovery.

[The sample list](../tools/raw_samples.py) pins 29 CC0 files from [raw.pixls.us](https://raw.pixls.us/) by size and SHA-256. Both tools default to the α7 III and GR III. Add `--gfx` to include the two GFX100S files or `--all` to select all 29. Use `--check` on the downloader to verify existing files offline.

```powershell
python tools/raw_samples.py --gfx
python tools/verify_raw.py --isolated --gfx --exe dist/Noir.exe
```

For the desktop focus checks, use `--regions --isolated --gfx` with `--exe` pointing to a `window-tests` build. For [byte comparisons](../src/raw/tests.rs), set `NOIR_RAW_CHECK` to a semicolon-separated list of file paths. The sensor test compares four crops per qualifying file against full development. The camera test compares direct and whole-file JPEG results at fit and full size for ARW and DNG. Each test requires at least one successful comparison.

```powershell
$env:NOIR_RAW_CHECK = 'target/acceptance/raw/gfx14.raf;target/acceptance/raw/gfx16.raf'
cargo test --release sensor_crops_match_full_development -- --ignored --nocapture
$env:NOIR_RAW_CHECK = 'target/acceptance/raw/sony.arw;target/acceptance/raw/gr.dng'
cargo test --release camera_fast_path_matches_whole_file -- --ignored --nocapture
```

The optional `--gr-iv` argument takes the path to [DNG sample 1 from Raw-Files](https://raw-files.com/ricoh.html), downloaded separately under the photographer's terms. It is outside the CC0 set. No RAW photos ship with this repository. See the [test commands and measurements](performance.md).

This product includes DNG technology under license by Adobe.
