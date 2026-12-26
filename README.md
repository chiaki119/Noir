<p align="center"><img src="docs/media/noir.png" width="64" height="64" alt=""></p>
<h1 align="center">Noir</h1>
<p align="center">A quiet photo viewer for Windows. One portable executable, with RAW development built in.</p>
<p align="center">
  <a href="https://github.com/chiaki119/Noir/releases/download/v0.4.0/Noir.exe"><strong>Download v0.4.0 for Windows x64</strong></a> &nbsp; · &nbsp;
  <a href="https://github.com/chiaki119/Noir/releases/tag/v0.4.0">Release notes &amp; checksums</a> &nbsp; · &nbsp;
  <a href="README.zh-CN.md">简体中文</a>
</p>

![Noir showing a street at dusk, with the floating controls visible](docs/media/noir-at-dusk.jpg)

<sub>Noir on Windows · Photograph © chiaki119</sub>

Open a photo and move the pointer away. The controls fade, leaving the picture on a black canvas. Roll the wheel to look closer, or hold **Z** over a detail to check focus at actual pixels. Release the key to return to the same view, then use the arrow keys to walk through the folder.

Noir is a native Win32 app written in Rust. It reads files in place and caches nearby photos in memory. Viewing is read-only. Rotation and RAW development leave the original image and its metadata untouched. There is no catalog, account or background service.

## Get started

Run **Noir.exe** on 64-bit Windows 10 or 11. The [portable ZIP](https://github.com/chiaki119/Noir/releases/download/v0.4.0/Noir-0.4.0-windows-x64.zip) adds a bilingual quick guide and licenses. Extract it anywhere. The app also runs alone, without an installer, separate RAW extension or Visual C++ redistributable.

The v0.4.0 executable is unsigned. To verify a download, compare `Get-FileHash .\Noir.exe -Algorithm SHA256` in PowerShell with its entry in [SHA256SUMS.txt](https://github.com/chiaki119/Noir/releases/download/v0.4.0/SHA256SUMS.txt).

## Viewing photos

Drop a photo or folder into the window, press **Ctrl+O**, or pass a path such as `Noir.exe ".\Pictures\Dusk.jpg"`. Open several files together to browse just those photos. To return to the current photo’s folder, right-click and choose **Browse all in folder**.

Move to the bottom edge for controls, drag the top edge to move the window, or press **F1** for shortcuts. The interface follows Windows in English or Simplified Chinese.

| Action | Mouse or keyboard |
| --- | --- |
| Open photos · show shortcuts | **Ctrl+O** · **F1** or **?** |
| Zoom at the pointer · pan | Wheel · left drag |
| Pan by 10% of the window · nudge by one screen pixel | **Shift+arrow** · **Ctrl+arrow** |
| Toggle fit and actual pixels at the pointer | Double-click |
| Check detail at the pointer, or see the whole photo when already at 100% | Hold **Z** and release to return |
| Fit without enlarging · actual pixels | Middle click or **0** · **1** |
| Zoom at the center | **+** / **−** |
| Previous · next | **←** / **→**, Page Up / Page Down, Backspace / Space, mouse side buttons |
| First · last | Home / End |
| Keep zoom, relative center and rotation across photos | **L** |
| Rotate the view 90° right · left | **R** · **Shift+R** |
| Full screen | **F**, F11, Enter or Alt+Enter |
| Dismiss shortcuts, leave full screen or close the window | Esc |
| Show file details, zoom and available camera settings | **I** |
| Show the luma histogram and pure black/white percentages | **H** |
| Play or pause an animated GIF | **P** |
| Switch transparency between black and white | **T** |
| Camera JPEG · develop RAW | **C** · **D** |
| Reload and rescan the folder or selection | F5 |

To compare focus across a burst, press **1**, pan to the subject, then press **L** and step through the shots. Press **L** again to fit each new photo. Opening a new set resets the lock.

**H** measures the entire decoded image, including areas outside the window. It labels reduced previews and skips fully transparent pixels. The percentages refer to the rendered sRGB image, so they cannot tell you whether the RAW sensor clipped.

## Files and color

**Everyday images** include JPEG, PNG, BMP, TIFF, GIF, ICO and JPEG XR. WebP, HEIF/HEIC and AVIF depend on installed Windows codecs. Multi-page files and other animations show the first frame. For icons, Noir selects a large rendition.

**Animated GIFs** open on the first frame. Press **P** to start or pause playback. **H** pauses on the current frame for inspection. Playback is limited to 32 MiB, 4,096 frames, 8,388,608 canvas pixels and 16,384 pixels per edge.

**RAW** opens in **D** mode. Noir develops the sensor data on the CPU. A fitted view can start at half width and height, then load full detail when you zoom in. On supported files, **Z** can develop just the area under the pointer. **C** shows the camera’s embedded JPEG. Noir keeps your choice for subsequent RAW files in that window.

| Format | Tested cameras |
| --- | --- |
| Sony ARW | DSLR-A100, α5000, α7 II, α7 III, α7 IV, α7R V, α7CR |
| Ricoh DNG | GR, GR II, GR III, GR IIIx, GR IV (color) |
| Fujifilm RAF | GFX100S, 14-bit and 16-bit lossless compressed Bayer RAF (11,648 × 8,736) |

Check the [tested compression modes and limits](docs/raw.md) for your camera. GFX100S support does not extend to uncompressed RAF or X-Trans sensors. Other ARW, DNG or RAF files may have a readable camera JPEG. Phone DNGs and other RAW families are outside the current development list.

RAW development accepts files up to 512 MiB, subject to available memory. A full GFX100S image alone occupies about 388 MiB before decoder buffers. Press **C** to try the embedded JPEG if memory is tight.

Noir handles orientation and converts supported embedded profiles to SDR sRGB. It does not simulate every camera tone curve or lens correction. There is no HDR or per-monitor soft proofing. Very large images are subject to [memory and dimension limits](docs/architecture.md#color-and-scale).

## Performance

Noir schedules zoom and drag updates at the current monitor’s refresh rate. Smooth wheel zoom, double-click transitions and toolbar fades stay enabled even when Windows animations are off. Noir leaves that setting unchanged.

When memory permits, Noir reads ahead in the direction of travel. It skips read-ahead for RAW files over 96 MiB in development mode. Large PNG, TIFF and BMP files can load in strips to reduce memory use when fitting the photo. See [performance measurements and test instructions](docs/performance.md) for the 0.4.0 development tests and the older 0.2.0 baseline.

## Build

Use the x64 MSVC Rust toolchain, Visual Studio Build Tools with **Desktop development with C++**, and a Windows SDK with `rc.exe`. CI uses Rust 1.101.0. Run Cargo from the repository root so it loads the included camera table.

```powershell
cargo build --release --locked
.\target\release\noir.exe
```

For a distributable build, run `python tools/release.py` with Python 3.11 or newer. This writes the audited EXE, ZIP and SHA-256 file to `dist\`. See [architecture](docs/architecture.md), [tests](docs/performance.md) and [camera data provenance](docs/licenses.md).

## License

Noir is [MIT licensed](LICENSE). [Third-party notices](THIRD-PARTY-NOTICES.txt) are included in the executable and ZIP. The [photograph in the screenshot](docs/media/README.md) is © chiaki119, all rights reserved, and excluded from the software license.

This product includes DNG technology under license by Adobe.
