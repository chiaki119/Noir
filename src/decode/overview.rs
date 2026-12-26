//! Stream the first 2x2 pass of the oriented PBGRA image. Read the source
//! in increasing row order, even when those rows become reversed columns.
use super::{
    E_ABORT, E_INVALIDARG, E_OUTOFMEMORY, IWICBitmapSource, MAX_EDGE, MAX_PIXELS, WICRect,
    WinResult, buffer, half,
};

pub(super) fn read(
    source: &IWICBitmapSource,
    w: u32,
    h: u32,
    tag: u32,
    pixels: &mut Vec<u8>,
    cancelled: &mut dyn FnMut() -> bool,
) -> WinResult<()> {
    stream(w, h, tag, pixels, cancelled, |y, rows, bytes| {
        let rect = WICRect {
            X: 0,
            Y: y as i32,
            Width: w as i32,
            Height: rows as i32,
        };
        // SAFETY: dimensions are checked before the first strip. The caller
        // has already converted to PBGRA and supplies exactly rows * w * 4.
        unsafe { source.CopyPixels(&rect, w * 4, bytes) }
    })
}

fn stream(
    w: u32,
    h: u32,
    tag: u32,
    pixels: &mut Vec<u8>,
    cancelled: &mut dyn FnMut() -> bool,
    mut fetch: impl FnMut(usize, usize, &mut [u8]) -> WinResult<()>,
) -> WinResult<()> {
    if w.max(h) > MAX_EDGE
        || !(1..=MAX_PIXELS).contains(&(u64::from(w) * u64::from(h)))
        || !(1..=8).contains(&tag)
    {
        return Err(E_INVALIDARG.into());
    }
    let mut check = || -> WinResult<()> {
        if cancelled() {
            Err(E_ABORT.into())
        } else {
            Ok(())
        }
    };
    check()?;
    let (w, h) = (w as usize, h as usize);
    let (dw, dh) = (w.div_ceil(2), h.div_ceil(2));
    let flip_x = matches!(tag, 2 | 3 | 7 | 8);
    let flip_y = matches!(tag, 3 | 4 | 6 | 7);
    let mirror_input = flip_x && w % 2 == 1;
    let mirror_output = flip_x && !mirror_input;
    let len = dw * dh * 4;
    // A failed profile conversion can retry with the same output allocation.
    pixels.truncate(if tag <= 2 { 0 } else { len });
    pixels
        .try_reserve_exact(len - pixels.len())
        .map_err(|_| E_OUTOFMEMORY)?;
    if tag > 2 {
        while pixels.len() < len {
            check()?;
            pixels.resize((pixels.len() + (4 << 20)).min(len), 0);
        }
    }

    // Even strips, at most 4 MiB of input and 1 MiB of reduced pixels.
    let rows = 2 * 64.min((1 << 20) / (dw * 4));
    let mut raw = buffer(w * 4 * rows.min(h))?;
    let mut small = buffer(dw * 4 * rows.min(h).div_ceil(2))?;
    let mut y = 0;
    while y < h {
        check()?;
        // On a reversed odd axis the replicated edge is the FIRST sample
        // in source order. Isolate that row, or mirror the odd-width strip
        // before reducing. Every other flip commutes with the 2x2 average.
        let n = if flip_y && h % 2 == 1 && y == 0 {
            1
        } else {
            rows.min(h - y)
        };
        let input = &mut raw[..w * 4 * n];
        fetch(y, n, input)?;
        check()?;
        if mirror_input {
            reverse_rows(input, w);
        }
        half(input, w, n, w * 4, &mut small)?;
        let count = n.div_ceil(2);
        let strip = &mut small[..dw * count * 4];
        if mirror_output && tag <= 4 {
            reverse_rows(strip, dw);
        }
        let first = if flip_y {
            dh - (y + n).div_ceil(2)
        } else {
            y / 2
        };
        match tag {
            1 | 2 => pixels.extend_from_slice(strip),
            3 | 4 => {
                let out = &mut pixels[first * dw * 4..][..strip.len()];
                for (to, from) in out
                    .rchunks_exact_mut(dw * 4)
                    .zip(strip.chunks_exact(dw * 4))
                {
                    to.copy_from_slice(from);
                }
            }
            _ => {
                let src = strip.as_chunks::<4>().0;
                for (x, row) in pixels
                    .as_chunks_mut::<4>()
                    .0
                    .chunks_exact_mut(dh)
                    .enumerate()
                {
                    let x = if mirror_output { dw - 1 - x } else { x };
                    for (i, p) in row[first..first + count].iter_mut().enumerate() {
                        let j = if flip_y { count - 1 - i } else { i };
                        *p = src[j * dw + x];
                    }
                }
            }
        }
        y += n;
    }
    check()
}

fn reverse_rows(bytes: &mut [u8], width: usize) {
    for row in bytes.as_chunks_mut::<4>().0.chunks_exact_mut(width) {
        row.reverse();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streamed_strips_equal_orient_then_half() {
        // Singletons, all four parities, strip boundaries and a short tail.
        for (w, h) in [
            (1usize, 1usize),
            (1, 3),
            (3, 1),
            (2, 2),
            (3, 3),
            (4, 3),
            (3, 4),
            (17, 127),
            (18, 128),
            (17, 129),
            (18, 129),
            (17, 258),
            (18, 259),
        ] {
            let input: Vec<_> = (0..w * h)
                .flat_map(|i| {
                    let a = (i * 59 + i / w * 37) as u8;
                    [a & i as u8, a & (i * 17) as u8, a / 3, a]
                })
                .collect();
            for tag in 1..=8 {
                let (ow, oh) = if tag < 5 { (w, h) } else { (h, w) };
                let mut oriented = vec![0; input.len()];
                for (i, p) in input.as_chunks::<4>().0.iter().enumerate() {
                    let (x, y) = (i % w, i / w);
                    let (u, v) = match tag {
                        1 => (x, y),
                        2 => (w - 1 - x, y),
                        3 => (w - 1 - x, h - 1 - y),
                        4 => (x, h - 1 - y),
                        5 => (y, x),
                        6 => (h - 1 - y, x),
                        7 => (h - 1 - y, w - 1 - x),
                        8 => (y, w - 1 - x),
                        _ => unreachable!(),
                    };
                    oriented[(v * ow + u) * 4..][..4].copy_from_slice(p);
                }
                let mut expected = Vec::new();
                half(&oriented, ow, oh, ow * 4, &mut expected).unwrap();
                // A prior, failed colour transform may have filled the buffer.
                let mut actual = vec![255; expected.len() + 4];
                let mut next = 0;
                stream(
                    w as u32,
                    h as u32,
                    tag,
                    &mut actual,
                    &mut || false,
                    |y, rows, dst| {
                        assert_eq!(y, next);
                        next += rows;
                        assert!(dst.len() <= 4 << 20);
                        dst.copy_from_slice(&input[y * w * 4..next * w * 4]);
                        Ok(())
                    },
                )
                .unwrap();
                assert_eq!(next, h);
                assert!(actual == expected, "{w}x{h}, tag {tag}");
            }
        }
    }

    #[test]
    fn cancellation_and_codec_failure_stop_before_another_strip() {
        let calls = std::cell::Cell::new(0);
        let mut pixels = Vec::new();
        let err = stream(
            31,
            301,
            6,
            &mut pixels,
            &mut || calls.get() > 0,
            |_, _, _| {
                calls.set(calls.get() + 1);
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.code(), E_ABORT);
        assert_eq!(calls.get(), 1);
        let err = stream(31, 301, 1, &mut pixels, &mut || false, |y, _, _| {
            if y == 0 {
                Ok(())
            } else {
                Err(E_INVALIDARG.into())
            }
        })
        .unwrap_err();
        assert_eq!(err.code(), E_INVALIDARG);
        for (w, h, tag) in [
            (MAX_EDGE + 1, 1, 1),
            (1, 0, 1),
            (MAX_EDGE, MAX_EDGE, 1),
            (1, 1, 9),
        ] {
            assert!(
                stream(
                    w,
                    h,
                    tag,
                    &mut pixels,
                    &mut || false,
                    |_, _, _| unreachable!()
                )
                .is_err()
            );
        }
    }
}
