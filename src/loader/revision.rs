//! A re-export can preserve length and modification time. Read identity
//! only for files we actually use, never for every name in a directory.
use std::{
    fs,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
    time::SystemTime,
};
use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::*};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    modified: SystemTime,
    created: Option<SystemTime>,
    pub(super) bytes: u64,
    identity: Option<(u64, [u8; 16])>,
    changed: Option<i64>,
}

#[cfg(test)]
impl Stamp {
    pub(crate) fn example(bytes: u64) -> Self {
        Self {
            modified: SystemTime::UNIX_EPOCH,
            created: None,
            bytes,
            identity: None,
            changed: None,
        }
    }
}

pub(crate) fn stamp(path: &Path, speculative: bool) -> Option<Stamp> {
    let meta = if speculative {
        fs::symlink_metadata(path).ok()?
    } else {
        fs::metadata(path).ok()?
    };
    // Avoid following links and hydrating offline/cloud placeholders on speculation.
    let remote = FILE_ATTRIBUTE_OFFLINE.0
        | FILE_ATTRIBUTE_RECALL_ON_OPEN.0
        | FILE_ATTRIBUTE_UNPINNED.0
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0;
    if speculative && (meta.file_type().is_symlink() || meta.file_attributes() & remote != 0) {
        return None;
    }
    fingerprint(path, &meta)
}

pub(super) fn fingerprint(path: &Path, meta: &fs::Metadata) -> Option<Stamp> {
    if !meta.is_file() {
        return None;
    }
    let mut result = Stamp {
        modified: meta.modified().ok()?,
        created: meta.created().ok(),
        bytes: meta.len(),
        identity: None,
        changed: None,
    };
    // Some shares only support ordinary metadata. The richer queries
    // can fail independently, and both remain off the UI thread.
    if let Ok(file) = fs::File::options()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .open(path)
    {
        let handle = HANDLE(file.as_raw_handle());
        let mut basic = FILE_BASIC_INFO::default();
        let mut id = FILE_ID_INFO::default();
        // SAFETY: synchronous read-only queries on a live handle. Each
        // information class is paired with its exact struct and byte count.
        unsafe {
            if GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&raw mut basic).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            )
            .is_ok()
            {
                result.changed = Some(basic.ChangeTime);
            }
            if GetFileInformationByHandleEx(
                handle,
                FileIdInfo,
                (&raw mut id).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
            .is_ok()
            {
                result.identity = Some((id.VolumeSerialNumber, id.FileId.Identifier));
            }
        }
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_and_change_time_distinguish_equal_lengths_and_timestamps() {
        let original = Stamp {
            identity: Some((11, [7; 16])),
            changed: Some(20),
            ..Stamp::example(42)
        };
        for identity in [None, Some((13, [7; 16])), Some((11, [8; 16]))] {
            assert_ne!(
                Stamp {
                    identity,
                    ..original
                },
                original
            );
        }
        assert_ne!(
            Stamp {
                changed: Some(21),
                ..original
            },
            original
        );
    }
}
