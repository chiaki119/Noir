# How Noir opens a photo

A double-click starts one Windows process. The first thing the window does with a file path is send it to the decoder. It has no catalog to update. Directory enumeration, text layout and GPU initialization can all wait.

## From the window to the display

| Component | Responsibility |
| --- | --- |
| [Window](../src/window.rs) | Win32 messages, per-monitor DPI, keyboard and mouse input, file picker, drops and full screen. Modal OS calls can reenter the window procedure. Release the thread-local state borrow before making them. |
| [Application](../src/app.rs) | Keep the visible frame during a new selection. Delay the busy indicator for 220 ms. Track selection, source switches and higher-resolution replacements separately. |
| [Loader](../src/loader.rs) | Two blocking workers, one for directory snapshots and one for decoding. Only one large decode runs at once. FlashRaw parallelizes individual jobs internally. |
| [Raster decoder](../src/decode.rs) | Windows Imaging Component (WIC), orientation, ICC conversion, transparency, JPEG scale selection and image limits. COM objects stay on their worker. |
| [RAW decoder](../src/raw.rs) | Inspect ARW or DNG, enforce the supported mode and memory policy, then produce either a sensor rendering or an embedded JPEG. See [RAW development](raw.md). |
| [View](../src/view.rs) | Fit, actual pixels, pan and pointer-anchored zoom in physical pixels. |
| [Renderer](../src/render.rs) | Direct2D targets, downsampling, visible tiles and compositing. |
| [Controls](../src/ui.rs) | Share one logical layout for drawing and hit testing. Load DirectWrite resources when text first appears. [Language selection](../src/lang.rs) follows the Windows UI language. |

A decoded photo owns tightly packed premultiplied BGRA8 pixels in sRGB. It also carries the source and the original, oriented dimensions. The same canvas coordinates describe the fitted preview and its full-resolution replacement. If a refinement fails, the preview stays visible. A change between sensor and JPEG views keeps the position when the original dimensions agree.

## Scheduling

The directory worker snapshots supported names in Windows natural order. Steps received before enumeration finishes are applied to that snapshot. F5 starts a fresh scan and bypasses the frame cache. The UI never waits for the scan or joins workers during window teardown.

The loader assigns a serial to each selection. Each worker publishes into one result slot and posts a pointer-free notification. A newer selection supersedes older work. The UI can cancel an in-flight RAW operation through its token. WIC loops check for superseding requests between strips. A blocking file read or a single codec call may still delay cancellation. Keyboard auto-repeat is throttled while opening a picture so that slow files can finish. Separate presses always advance the selection.

After 90 ms without a newer request the worker can read ahead, starting in the direction of travel. A matching in-flight prefetch can become the selected file. A cached entry must match its path, modification time and length. A preview also needs the same viewport. Changing RAW mode invalidates the cache, including equal-size JPEG and sensor outputs. Speculative reads skip symbolic links and files marked offline or recallable.

Adjacent decoded pixels share the smallest of 128 MiB, 1/32 of physical memory and 1/16 of available physical memory after reserving 512 MiB. After 20 idle seconds the worker releases these frames. This budget excludes the active picture, decoder scratch space, input bytes, display buffers and driver allocations. It is **not a process memory limit**.

## Color and scale

For ordinary files, WIC opens the first frame, or the largest of up to 128 icon entries. An embedded ICC profile takes priority over EXIF color space. Noir skips the transform for an exact copy of the system sRGB profile. If the transform fails it tries the original pixels. PNG orientation is read from a bounded inspection of pre-IDAT eXIf metadata. The output targets SDR sRGB. There is no per-monitor ICC proofing or HDR pipeline.

For JPEGs of 16 MP and above, the loader can select a native reduced level that gives at least 1.45 times the fitted dimensions on both axes. It requests more detail once target zoom exceeds 80% of the current sampling density. Camera previews have a separate [selection policy](raw.md). Oversized ordinary images are limited to 384 MiB of display pixels and 32,768 pixels per edge. Headers over 512 million pixels or 262,144 pixels per edge are rejected. The info overlay reports reduced dimensions.

For a pointer position `p` relative to window center, current image offset `o` and a scale change from `s` to `t`, the new offset is `p + (o - p) * t / s`. Four wheel detents double the target scale. Interpolation follows elapsed time. Over black margins the nearest image edge acts as the anchor. At 100% the image origin snaps to a physical pixel.

Direct2D starts with a software target. Interaction or a subsequent large upload can warm a hardware target off the UI thread. Moving uses linear or multisample filtering, settling uses cubic filtering where available. At an exact pixel match the renderer uses nearest-neighbor sampling. Large reductions use repeated 2 × 2 averages of premultiplied channel values with replicated odd edges. Tile padding keeps filter taps inside valid source data. Only visible tile bitmaps stay uploaded. Minimizing drops the renderer. Device errors discard target-specific resources and trigger a bounded retry.

## Working on Noir

Use the [build instructions](../README.md#build) from the repository root. Reproduce interaction and timing checks with the [desktop tests](performance.md). Keep changes to decoding covered by synthetic fixtures. Use small public, licensed examples for camera-specific reports. Never include a private photo or its location by default.

The [Windows workflow](../.github/workflows/windows.yml) checks pushes and pull requests. For a release, update the package version and lockfile, add matching notes under `docs/releases/`, then test a clean clone. Push a matching annotated `vX.Y.Z` tag after the main build passes. Only the tag publisher can write release files. It checks the hashes of the Windows build before publication.

The loader design draws on the [cache in qView](https://github.com/jurplel/qView/blob/b8b993a/src/qvimagecore.cpp), [JPEGView's directional read-ahead](https://github.com/sylikc/jpegview/blob/efd55a1/src/JPEGView/JPEGProvider.cpp) and [ViewSkater's cache](https://github.com/ggand0/viewskater/blob/6ab9bf7/src/cache.rs). Noir uses its own code and artwork.

This product includes DNG technology under license by Adobe.
