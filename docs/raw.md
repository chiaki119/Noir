# Developing RAW files in Noir

**D** renders sensor data. **C** reads a JPEG stored by the camera. Each is a complete viewing mode. The choice follows you through the folder and resets to D in a new window. Press **I** to see the source, current raster size, available dimensions and zoom.

A camera may store a small JPEG, a full-size JPEG, or a black-and-white rendering of a color scene. One of the Ricoh GR IIIx test files does exactly that. Replacing the JPEG in the background would change the photograph in front of the viewer. Noir keeps these sources separate throughout zooming and navigation.

## Tested configurations

The table covers working files in this release. Other firmware, drive modes and crops may behave differently. File extensions alone are insufficient to select a sensor decoder.

| Camera | Sensor data tested | Notes |
| --- | --- | --- |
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

Linear phone DNGs, other DNG compression schemes, monochrome bodies and other RAW families are outside this sensor support list. C may work on another ARW or DNG if its container parses and a usable JPEG exists. An unsupported file or missing preview produces a message, never an automatic change of mode.

## Decoder boundary

[Noir's RAW entry point](../src/raw.rs) reads a bounded regular file, checks its TIFF header and verifies that the parsed format agrees with its extension. The system RAW handler never receives an ARW or DNG path.

- **Develop.** [FlashRaw 0.7.1](https://github.com/ybouane/flashraw/tree/cd5e014cad007b836aeccac42a05d99326ee13e3) runs on the CPU with SIMD and Rayon. Noir requires a recognized camera, supported layout, white balance and color matrix. It disables preview fallback, asks for strict decoding, and checks the returned source, warnings, completeness, size and byte count. Only a complete sensor frame is accepted.
- **Camera.** The parser identifies JPEG segments. When the framing agrees within 0.4%, a smaller JPEG can serve a fitted view with up to 20% enlargement. Noir passes only the JPEG bytes to the Windows JPEG decoder, verifies dimensions, uses the preview's orientation once and handles embedded profiles like other JPEGs. At 100% it requests the largest usable JPEG. A damaged smaller preview can be retried with the larger JPEG.
- **Detail.** For Bayer data at up to 40% fit, the initial rendering has half the width and height. Zooming past that threshold requests full detail on the same canvas. FlashRaw's automatic full-size Bayer path uses AHD. Three-channel Sony variants go directly to full size. Some noise and edge detail can change on refinement.

The renderer receives opaque 8-bit sRGB pixels. The developer uses as-shot white balance, the camera or file matrix and FlashRaw's standard tone processing. Sony files use a [small, reviewed camera table](licenses.md#camera-table-provenance). DNGs must supply their own matrix. The developer respects the DNG baseline exposure and supported pixel operations. Sony's reduced YCbCr data already carries a white balance and is handled accordingly.

For Sony Bayer images with an explicitly enabled, available distortion calibration, Noir applies the camera's embedded geometry at both resolutions. A validated lateral chromatic aberration correction can run in the same pass if enabled. The output dimensions remain constant. This extra bicubic pass trades speed for more faithful framing. It does not apply experimental Sony shading models. Required DNG corrections follow the DNG decoder's own rules.

## What to expect from color

An embedded JPEG is a reference for the camera's look. It can include proprietary tone curves, lens shading, geometric crops, local contrast, noise reduction and creative styles. In particular, some Ricoh files render darker toward the edges. Applying a constant exposure boost would also lift correctly exposed central areas. Use C to review the camera's exact rendition when it is available.

This version is for viewing on an SDR sRGB display. It does not provide a calibrated proof, HDR output or a RAW editor. Sensor compatibility and reproduction of a manufacturer's JPEG are separate questions.

## Limits and cancellation

- The foreground input limit is 512 MiB, with a further check against one quarter of available physical memory. Speculative reads stop at 96 MiB. Input is read in chunks of up to 4 MiB.
- RAW dimensions are limited to 16,384 per edge, 210 million stored samples and 70 million output pixels. The estimated working allocation beyond the input is capped at 2 GiB, half of available physical memory in the foreground or one quarter in the background, leaving 512 MiB in reserve.
- Foreground work uses up to eight available threads. Read-ahead uses at most four and never starts a full-size sensor development. The [adjacent-frame cache](architecture.md#scheduling) has its own budget.
- The decoder checks cancellation cooperatively. Rust panics that unwind through the decoder boundary become load errors. Decoding runs in process. The limits are estimates and cannot protect against every out-of-memory or native codec failure. A damaged stream without checksums can still yield plausible pixels. Open files from sources you trust.

## Reproducing the checks

The Rust tests construct a small lossless Bayer DNG in memory with a known crop, orientation and brightness step. The [desktop verifier](../tools/verify_raw.py) exercises both sources and full detail in the actual executable. It clears preview and sensor segments in separate temporary copies of the pinned GR III file, checks the other source still works, then tests a truncated header and recovery.

[The sample list](../tools/raw_samples.py) pins 27 CC0 files from [raw.pixls.us](https://raw.pixls.us/) by size and SHA-256. The optional GR IV check uses [DNG sample 1 from Raw-Files](https://raw-files.com/ricoh.html), downloaded separately under the photographer's terms. It is outside the CC0 set. No RAW photos ship with this repository. See the [test commands and measurements](performance.md).

This product includes DNG technology under license by Adobe.
