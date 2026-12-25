<p align="center"><img src="docs/media/noir.png" width="64" height="64" alt=""></p>
<h1 align="center">Noir</h1>
<p align="center">A quiet photo viewer for Windows. One portable executable, with RAW development built in.</p>
<p align="center">
  <a href="https://github.com/chiaki119/Noir/releases/latest/download/Noir.exe"><strong>Download for Windows x64</strong></a> &nbsp; · &nbsp;
  <a href="https://github.com/chiaki119/Noir/releases/latest">Release notes &amp; checksums</a> &nbsp; · &nbsp;
  <a href="README.zh-CN.md">简体中文</a>
</p>

![Noir showing a street at dusk, with the floating controls visible](docs/media/noir-at-dusk.jpg)

<sub>Noir on Windows · Photograph © chiaki119</sub>

Open a photo and move the pointer away. The controls fade, leaving the picture on a black canvas. Roll the wheel to look closer, or hold **Z** over a detail to check focus at actual pixels. Release the key to return to the same view, then use the arrow keys to walk through the folder.

Noir is a native Win32 app written in Rust. It reads files in place, keeps a small cache of neighboring images and leaves your originals untouched. There is no catalog, account or background service.

## Get started

Run **Noir.exe** on 64-bit Windows 10 or 11. The [portable ZIP](https://github.com/chiaki119/Noir/releases/download/v0.3.0/Noir-0.3.0-windows-x64.zip) adds a bilingual quick guide and licenses. Extract it anywhere. The app also runs alone, without an installer, separate RAW extension or Visual C++ redistributable.

Drop a picture into the window, press **Ctrl+O**, or pass a path such as `Noir.exe ".\Pictures\Dusk.jpg"`. Move to the bottom edge for controls, drag the top edge to move the window, or right-click for the menu. The interface follows Windows in English or Simplified Chinese.

The executable is unsigned. To verify a download, compare `Get-FileHash .\Noir.exe -Algorithm SHA256` in PowerShell with its entry in [SHA256SUMS.txt](https://github.com/chiaki119/Noir/releases/latest/download/SHA256SUMS.txt).

## Viewing

| Action | Mouse or keyboard |
| --- | --- |
| Zoom at the pointer · pan | Wheel · left drag |
| Toggle fit and actual pixels at the pointer | Double-click |
| Check detail at the pointer, or see the whole photo when already at 100% | Hold **Z** and release to return |
| Fit without enlarging · actual pixels | Middle click or **0** · **1** |
| Zoom at the center | **+** / **−** |
| Previous · next | **←** / **→**, Page Up / Page Down, Backspace / Space, mouse side buttons |
| First · last | Home / End |
| Full screen | **F**, F11, Enter or Alt+Enter |
| Leave full screen · close a window | Esc |
| Show file, dimensions, source and zoom | **I** |
| Switch transparency between black and white | **T** |
| Camera JPEG · develop RAW | **C** · **D** |
| Reload and rescan the folder | F5 |

## Files and color

**Everyday images** include JPEG, PNG, BMP, TIFF, GIF, ICO and JPEG XR. WebP, HEIF/HEIC and AVIF depend on installed Windows codecs. Animated and multi-page images open on the first frame. For icons, Noir selects a large rendition.

**RAW** opens in **D** mode. Noir develops the sensor data on the CPU. At smaller viewing sizes it can start with a half-resolution rendering, then load full detail when you zoom in. **C** shows the JPEG the camera saved, including its creative look. The two views never replace one another automatically. A selection applies to subsequent RAW files in that window.

| Format | Tested cameras |
| --- | --- |
| Sony ARW | DSLR-A100, α5000, α7 II, α7 III, α7 IV, α7R V, α7CR |
| Ricoh DNG | GR, GR II, GR III, GR IIIx, GR IV (color) |

Check the [tested compression modes and limits](docs/raw.md) before relying on a particular camera. Other ARW or DNG files may have a readable camera preview. Phone DNGs and other RAW families are outside the current development list.

Noir handles orientation and converts supported embedded profiles to SDR sRGB. It does not simulate every camera tone curve or lens correction. There is no HDR or per-monitor soft proofing. Very large images are subject to [memory and dimension limits](docs/architecture.md#color-and-scale).

## Performance

Noir schedules zoom and drag updates at the current monitor's refresh rate. When you step through a folder it starts reading the next photo in the direction of travel. See [timing measurements from v0.2.0 and current test instructions](docs/performance.md).

## Build

Use the x64 MSVC Rust toolchain, Visual Studio Build Tools with **Desktop development with C++**, and a Windows SDK with `rc.exe`. CI uses Rust 1.101.0. Run Cargo from the repository root so it loads the included camera table.

```powershell
git clone https://github.com/chiaki119/Noir.git
cd Noir
cargo build --release --locked
.\target\release\noir.exe
```

For a distributable build, run `python tools/release.py` with Python 3.11 or newer. This writes the audited EXE, ZIP and SHA-256 file to `dist\`. See [architecture](docs/architecture.md), [tests](docs/performance.md) and [camera data provenance](docs/licenses.md).

## License

Noir is [MIT licensed](LICENSE). [Third-party notices](THIRD-PARTY-NOTICES.txt) are included in the executable and ZIP. The [photograph in the screenshot](docs/media/README.md) is © chiaki119, all rights reserved, and excluded from the software license.

This product includes DNG technology under license by Adobe.
