//! A held 1:1 glance can stop after its last required scanline. Keep the
//! full decode's sequential access pattern without retaining earlier rows.
use super::{
    E_ABORT, E_INVALIDARG, E_OUTOFMEMORY, IWICBitmapSource, MAX_EDGE, MAX_PIXELS, Photo, Source,
    WICRect, WinResult, buffer,
};
use crate::detail::{Area, Detail};

pub(super) fn read(
    source: &IWICBitmapSource,
    (w, h): (u32, u32),
    tag: u32,
    area: Area,
    cancelled: &mut dyn FnMut() -> bool,
) -> WinResult<Option<Detail>> {
    let canvas = if tag >= 5 { (h, w) } else { (w, h) };
    let Some(rect @ (_, _, width, height)) = area.region(canvas) else {
        return Ok(None);
    };
    let pixels = stream((w, h), tag, rect, cancelled, |y, rows, data| {
        let rect = WICRect {
            X: 0,
            Y: y as i32,
            Width: w as i32,
            Height: rows as i32,
        };
        // SAFETY: the caller supplies a worker-local PBGRA source. Each
        // destination contains exactly rows * w pixels within its bounds.
        unsafe { source.CopyPixels(&rect, w * 4, data) }
    })?;
    Ok(area.with_photo(Photo {
        source: Source::Raster,
        width,
        height,
        original: (width, height),
        pixels,
    }))
}

fn stream(
    (w, h): (u32, u32),
    tag: u32,
    (x, y, width, height): (u32, u32, u32, u32),
    cancelled: &mut dyn FnMut() -> bool,
    mut fetch: impl FnMut(usize, usize, &mut [u8]) -> WinResult<()>,
) -> WinResult<Vec<u8>> {
    // Remove the transpose first. Both flips below act on native axes.
    let swap = tag >= 5;
    let (x, y, cw, ch) = if swap {
        (y, x, height, width)
    } else {
        (x, y, width, height)
    };
    let count = u64::from(cw) * u64::from(ch);
    if !(1..=8).contains(&tag)
        || w.max(h) > MAX_EDGE
        || u64::from(w) * u64::from(h) > MAX_PIXELS
        || !(1..=10_000_000).contains(&count)
        || cw > w.saturating_sub(x)
        || ch > h.saturating_sub(y)
    {
        return Err(E_INVALIDARG.into());
    }
    if cancelled() {
        return Err(E_ABORT.into());
    }
    let flip_x = matches!(tag, 2 | 3 | 7 | 8);
    let flip_y = matches!(tag, 3 | 4 | 6 | 7);
    let left = if flip_x { w - x - cw } else { x } as usize;
    let top = if flip_y { h - y - ch } else { y } as usize;
    let (w, cw, ch) = (w as usize, cw as usize, ch as usize);
    let bottom = top + ch;
    const BLOCK: usize = 4 << 20;
    let rows = if swap { 32 } else { 128.min(BLOCK / (w * 4)) };
    let mut raw = buffer(w * 4 * rows.min(bottom))?;
    let mut pixels = Vec::new();
    let len = count as usize * 4;
    pixels.try_reserve_exact(len).map_err(|_| E_OUTOFMEMORY)?;
    for start in (0..bottom).step_by(rows) {
        if cancelled() {
            return Err(E_ABORT.into());
        }
        let end = (start + rows).min(bottom);
        fetch(start, end - start, &mut raw[..(end - start) * w * 4])?;
        if end <= top {
            continue;
        }
        // Commit only once we reach the requested part of the image.
        while pixels.len() < len {
            if cancelled() {
                return Err(E_ABORT.into());
            }
            pixels.resize((pixels.len() + BLOCK).min(len), 0);
        }
        let lo = start.max(top);
        let first = if flip_y { bottom - end } else { lo - top };
        let n = end - lo;
        let at = |i| ((if flip_y { end - 1 - i } else { lo + i }) - start) * w + left;
        let src = raw.as_chunks::<4>().0;
        let dst = pixels.as_chunks_mut::<4>().0;
        if swap {
            // Write the short columns as contiguous runs in the destination.
            for (x, row) in dst.chunks_exact_mut(ch).enumerate() {
                let x = if flip_x { cw - 1 - x } else { x };
                for (i, p) in row[first..first + n].iter_mut().enumerate() {
                    *p = src[at(i) + x];
                }
            }
        } else {
            for (i, row) in dst[first * cw..][..n * cw].chunks_exact_mut(cw).enumerate() {
                row.copy_from_slice(&src[at(i)..][..cw]);
                if flip_x {
                    row.reverse();
                }
            }
        }
    }
    if cancelled() {
        Err(E_ABORT.into())
    } else {
        Ok(pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color(x: usize, y: usize) -> [u8; 4] {
        if (x + y) % 7 == 3 {
            [0; 4]
        } else {
            [x as u8, y as u8, (y >> 8) as u8, 255]
        }
    }

    #[test]
    fn every_orientation_is_exact_and_stops_at_the_last_required_row() {
        for (w, h) in [(11u32, 259u32), (12, 260)] {
            for tag in 1..=8 {
                let (ow, oh) = if tag < 5 { (w, h) } else { (h, w) };
                let crossing = if tag < 5 {
                    (3, 114, 4, 37)
                } else {
                    (28, 3, 83, 4)
                };
                for rect @ (left, top, width, height) in [
                    (0, 0, 1, 1),
                    (ow - 1, oh - 1, 1, 1),
                    (ow - 3, 0, 3, 4),
                    (0, oh - 3, 4, 3),
                    (0, 3, ow, 1),
                    (2, 0, 1, oh),
                    crossing,
                ] {
                    let mut next = 0;
                    let actual = stream((w, h), tag, rect, &mut || false, |y, rows, dst| {
                        assert_eq!(y, next);
                        assert_eq!(dst.len(), rows * w as usize * 4);
                        next += rows;
                        for (i, p) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                            *p = color(i % w as usize, y + i / w as usize);
                        }
                        Ok(())
                    })
                    .unwrap();
                    let mut expected = Vec::new();
                    let mut last = 0;
                    for y in top..top + height {
                        for x in left..left + width {
                            let (u, v) = match tag {
                                1 => (x, y),
                                2 => (w - 1 - x, y),
                                3 => (w - 1 - x, h - 1 - y),
                                4 => (x, h - 1 - y),
                                5 => (y, x),
                                6 => (y, h - 1 - x),
                                7 => (w - 1 - y, h - 1 - x),
                                8 => (w - 1 - y, x),
                                _ => unreachable!(),
                            };
                            expected.extend(color(u as usize, v as usize));
                            last = last.max(v + 1);
                        }
                    }
                    assert!(actual == expected, "orientation {tag}, rect {rect:?}");
                    assert_eq!(next, last as usize);
                }
            }
        }
    }

    #[test]
    fn malformed_cancelled_or_incomplete_reads_never_return_pixels() {
        for rect in [
            (u32::MAX, 0, 3, 1),
            (0, 0, 0, 1),
            (0, 511, 1, 2),
            (0, 0, 21, 1),
        ] {
            assert!(stream((20, 512), 1, rect, &mut || false, |_, _, _| unreachable!()).is_err());
        }
        let calls = std::cell::Cell::new(0);
        let err = stream(
            (20, 512),
            1,
            (9, 499, 1, 1),
            &mut || calls.get() > 0,
            |_, _, _| {
                calls.set(calls.get() + 1);
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.code(), E_ABORT);
        assert_eq!(calls.get(), 1);
        let err = stream((20, 512), 5, (31, 2, 2, 1), &mut || false, |y, _, _| {
            if y == 0 {
                Ok(())
            } else {
                Err(E_INVALIDARG.into())
            }
        })
        .unwrap_err();
        assert_eq!(err.code(), E_INVALIDARG);
    }
}
