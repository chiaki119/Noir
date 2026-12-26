# How Noir opens a photo

A double-click starts one Windows process. The [window](../src/window.rs) sends the path to the [loader](../src/loader.rs) before directory enumeration, text layout or GPU initialization. Noir keeps no catalog and writes no changes to the photo.

## Window and navigation

The Win32 thread owns input, per-monitor DPI, full screen and the [application state](../src/app.rs). Modal OS calls can reenter the window procedure, so release the thread-local borrow first. [Controls](../src/ui.rs) share a layout for drawing and hit testing. DirectWrite initializes when text first appears. [Language selection](../src/lang.rs) follows the Windows UI language.

The file picker, drops and command line use the same opening rules.

- A single photo starts decoding immediately. A second worker lists supported siblings. A folder opens the first supported photo without recursing.
- For directory navigation, a [Shell worker](../src/explorer.rs) can request the foreground Explorer tab's order. It has 160 ms to match the directory and all enumerated names. Ambiguous, late or incomplete results and views over 32,768 items fall back to Windows natural order with ordinal ties. Large lists sort in runs of 2,048 with cancellation during the merge. The directory worker reclaims retired listings.
- Multiple paths form an ordered selection across folders. The worker filters unsupported entries and removes duplicate paths. F5 bypasses the image cache and rebuilds the current scope, including previously missing selection entries. **Browse all in folder** returns to the current photo's directory.

Steps and jumps queued during enumeration apply to the finished snapshot. A late Explorer reply cannot reorder it. Held keys slow down during a load so a slow photo can finish. Separate presses supersede work immediately. The previous image stays visible while opening. Busy indicators wait 220 ms for a selection and 300 ms for more detail.

## Scheduling

The loader serializes foreground decodes and speculative reads on one worker. FlashRaw can parallelize a single job internally. Independent selection and scan generations reject obsolete results. Pointer-free window messages signal bounded slots for a directory, a complete photo and an optional crop. FlashRaw receives a cancellation token. WIC loops check between strips. Individual blocking reads and codec calls can still delay cancellation.

A [file stamp](../src/loader/revision.rs) combines length and modification time with creation time, Windows change time, volume and file ID where available. Workers query these attributes read-only for files they use. Some shares expose only basic metadata. This is a best-effort identity check with no file watcher or content hash. Refinement, compaction, metadata and GIF startup check against the displayed version. A detected replacement leaves the preview intact for an explicit F5 reload.

Directional prefetch waits 16 ms after a step. Following the prediction within 150 ms removes that delay. Other reads normally wait 90 ms. A new selection interrupts the wait and can promote a matching read in progress. Speculation skips symbolic links and offline, unpinned or recallable files. Cache reuse requires matching path, stamp and RAW mode. Previews generally require the same viewport. A half-size sensor preview can survive a resize if it still covers the new fit.

Adjacent pixels share the smallest of 128 MiB, 1/32 of physical memory and 1/16 of available physical memory after reserving 512 MiB. They expire after 20 idle seconds. A full-density image of at least 100 MP suppresses prefetch. The budget excludes active pixels, temporary crops, input bytes, codec scratch space, GIF playback and display resources. Process memory can exceed it.

## Color and scale

A [decoded photo](../src/decode.rs) carries tightly packed premultiplied BGRA8 pixels in SDR sRGB, a source and the oriented original dimensions. Preview and detail share a canvas capped at 400 MiB and 32,768 pixels per edge. Raster headers above 512 MP or 262,144 pixels per edge are rejected. A permanently reduced canvas defines the highest available detail.

Windows Imaging Component (WIC) objects stay on their worker. Noir reads the first frame or the largest of up to 128 icon entries, handles all eight EXIF orientations and checks PNG eXIf before IDAT. Embedded ICC takes priority over EXIF color space. Exact system sRGB skips conversion. Failed transforms retry with original pixels. Output has no monitor-specific proofing or HDR stage.

- At 16 MP and above, JPEG can use a native reduced level that oversamples both fitted dimensions by at least 45%. Large PNG, TIFF and BMP images fitting at 34.5% or less can stream straight into a [half-size overview](../src/decode/overview.rs) after color conversion and orientation.
- [RAW](../src/raw.rs) has two explicit paths for supported ARW, DNG and RAF files. D develops sensor data with FlashRaw. C reads an embedded JPEG. Neither silently switches source. Eligible Bayer images use half dimensions at up to 40% fit. Switching between closely matching aspect ratios preserves the subject and field of view. See [RAW development](raw.md) for camera support and memory limits.
- Detail starts above 80% of preview sampling density, or 120% for camera JPEGs. Actual pixels always request available detail. Failure leaves the preview visible.

A [detail crop](../src/detail.rs) must cover the viewport with filter padding, stay within 10 MP and occupy less than a third of the canvas. An eligible WIC pass can publish one complete crop within the first 90% of its scan. Scaling or a color transform disables this shortcut. Selected Bayer pipelines can [develop a padded region](../src/raw/region.rs) first when processing depends only on a bounded neighborhood.

Holding Z or comparing locked views at 100% and above can finish with the crop alone. The [strip reader](../src/decode/peek.rs) stops at the last needed row. Panning outside coverage reveals the preview. A settled wide view cancels unneeded work and retires unused crops after 4.5 seconds.

A settled full raster of at least 16 MP at 34.5% or less can compact to half dimensions using the renderer's filter. The delay is 9 seconds above 128 MiB and 16 seconds otherwise, shortened to 1.8 seconds under memory pressure or 1.5 seconds when minimized. Weak references let the cache recover whichever version the window kept if navigation or zoom raced the replacement.

## Playback and inspection

GIF opens as a still. The [GIF decoder](../src/gif.rs) composites offset frames on the logical screen. P starts or pauses [playback](../src/playback.rs). The worker keeps one canvas after disposal and decodes one frame ahead. It honors transparency, background and previous-frame disposal, repeat counts and delays. Delays below 20 ms become 100 ms. Playback accepts up to 32 MiB encoded, 8,388,608 canvas pixels, 16,384 pixels per edge and 4,096 frames. Help and minimization suspend the clock.

I and H start [metadata inspection](../src/inspector.rs) on demand. The bounded [EXIF reader](../src/photo.rs) skips GPS, maker notes and thumbnails. H pauses playback and separately measures the current full or preview raster. The [histogram](../src/histogram.rs) ignores fully transparent pixels, undoes premultiplication and bins Rec. 709 luma on sRGB code values into 256 bins. Exact RGB black and white fractions are counted separately. Both workers discard stale results.

## View and rendering

The [view](../src/view.rs) uses physical pixels. For pointer `p` relative to window center, offset `o` and scale change from `s` to `t`, the new offset is `p + (o - p) * t / s`. The nearest image edge anchors zoom over a margin. Four wheel detents double the scale. A critically damped spring in log scale carries velocity and brakes on reversal. Double-click toggles fit and actual pixels over 110 ms. Dragging or scrolling takes over from the visible pose.

Fit uses the Windows drag threshold for the current DPI. Once dragging or zoomed, a single pixel counts. Z temporarily toggles fit or actual pixels at the pointer. Release or lost focus restores the saved pose. L carries target magnification and relative center across photos until a fresh open or unlock. R and Shift+R rotate the view in quarter turns. T changes the matte behind transparency.

The toolbar stops accepting clicks when it starts its 120 ms fade. The fade, wheel spring and double-click transition run independently of the Windows animation preference. The first input requests paint immediately. The [frame clock](../src/frame.rs) coalesces further updates at the monitor's nominal refresh rate, defaulting to 60 Hz. It skips missed deadlines and stops when motion, fades and uploads settle. The window waits for messages or a one-shot high-resolution timer with a timed message wait as fallback.

[Direct2D](../src/render.rs) starts in software and warms the hardware device on a worker. The window stages uploads in batches and retains the previous layer until the replacement covers the viewport. Reuse requires a matching photo and canvas. A spare layer can hold a complete level up to 64 MiB or a partial crop up to 32 MiB including padding. A large texture can retain 16 MiB of nearby tiles within 32 pixels of the viewport. Minimizing drops the renderer. Device errors discard target-specific resources and trigger a bounded retry.

Motion uses linear or multisample filtering and settled views use cubic where available. Exact pixel matches and zooms of at least 8× use nearest neighbor. At 100% the image origin snaps to a physical pixel. Large reductions repeatedly average 2 × 2 premultiplied samples with replicated odd edges. Padding keeps filter taps inside valid source pixels.

## Working on Noir

Use the [build instructions](../README.md#build) from the repository root. Reproduce interaction and timing checks with the [desktop tests](performance.md). Keep changes to decoding covered by synthetic fixtures. Use small public, licensed examples for camera-specific reports. Never include a private photo or its location by default.

The [Windows workflow](../.github/workflows/windows.yml) checks pushes and pull requests. For a release, update the package version and lockfile, add matching notes under `docs/releases/`, then test a clean clone. Push a matching annotated `vX.Y.Z` tag after the main build passes. Only the tag publisher can write release files. It checks the hashes of the Windows build before publication.

The loader design draws on the [cache in qView](https://github.com/jurplel/qView/blob/b8b993a/src/qvimagecore.cpp), [JPEGView's directional read-ahead](https://github.com/sylikc/jpegview/blob/efd55a1/src/JPEGView/JPEGProvider.cpp) and [ViewSkater's cache](https://github.com/ggand0/viewskater/blob/6ab9bf7/src/cache.rs). Noir uses its own code and artwork.

This product includes DNG technology under license by Adobe.
