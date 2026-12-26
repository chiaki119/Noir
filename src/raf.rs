//! Fujifilm RAF stores its camera JPEG separately from the sensor stream.
//! Both the C key and the info panel can seek straight to that one segment.
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

pub const MAGIC: &[u8; 16] = b"FUJIFILMCCD-RAW ";

pub fn preview_span(header: &[u8], file_len: u64) -> Option<(u64, u64)> {
    if !header.starts_with(MAGIC) {
        return None;
    }
    let offset = u64::from(u32::from_be_bytes(header.get(84..88)?.try_into().ok()?));
    let len = u64::from(u32::from_be_bytes(header.get(88..92)?.try_into().ok()?));
    (offset >= 108 && (4..=96 << 20).contains(&len) && offset + len <= file_len)
        .then_some((offset, len))
}

pub fn preview(
    path: &Path,
    available: u64,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || cancelled() {
        return None;
    }
    let mut header = [0u8; 92];
    file.read_exact(&mut header).ok()?;
    let (offset, len) = preview_span(&header, meta.len())?;
    if len > available / 4 {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len as usize).ok()?;
    while bytes.len() < len as usize {
        if cancelled() {
            return None;
        }
        let begin = bytes.len();
        bytes.resize((begin + (1 << 20)).min(len as usize), 0);
        file.read_exact(&mut bytes[begin..]).ok()?;
        if begin == 0 && !bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            return None;
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_exact_offsets_without_trusting_the_container() {
        let mut h = [0; 92];
        h[..16].copy_from_slice(MAGIC);
        h[84..88].copy_from_slice(&148u32.to_be_bytes());
        h[88..92].copy_from_slice(&9000u32.to_be_bytes());
        assert_eq!(preview_span(&h, 9148), Some((148, 9000)));
        assert_eq!(preview_span(&h, 9147), None);
        for end in 0..92 {
            assert_eq!(preview_span(&h[..end], 9148), None);
        }
        h[84..88].copy_from_slice(&92u32.to_be_bytes());
        assert!(preview_span(&h, 9148).is_none());
        h[84..88].fill(255);
        assert_eq!(preview_span(&h, u32::MAX.into()), None);
        h[88..92].fill(255);
        assert_eq!(preview_span(&h, u64::MAX), None);
    }
}
