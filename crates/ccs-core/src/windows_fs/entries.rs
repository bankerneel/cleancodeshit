use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::OwnedHandle;

use crate::run::CancellationToken;

use super::{
    Directory, DirectoryEntry, EntryMetadata, FileIdentity, FsError, Result, ensure_standard_user,
    entry_kind, filename, is_git_component, is_unsafe_attributes, sys, validate_name,
};

const BATCH_SIZE: usize = 32 * 1024;

/// A bounded iterator over entries verified against the open directory handle.
pub struct Entries<'a> {
    directory: &'a mut Directory,
    buffer: Box<sys::DirectoryBuffer<BATCH_SIZE>>,
    written: usize,
    offset: Option<usize>,
    restart: bool,
    finished: bool,
    cancel: Option<&'a CancellationToken>,
}

impl<'a> Entries<'a> {
    pub(super) fn new(directory: &'a mut Directory) -> Self {
        Self::inner(directory, None)
    }

    pub(super) fn new_with_cancel(
        directory: &'a mut Directory,
        cancel: &'a CancellationToken,
    ) -> Self {
        Self::inner(directory, Some(cancel))
    }

    fn inner(directory: &'a mut Directory, cancel: Option<&'a CancellationToken>) -> Self {
        Self {
            directory,
            buffer: Box::new(sys::DirectoryBuffer([0; BATCH_SIZE])),
            written: 0,
            offset: None,
            restart: true,
            finished: false,
            cancel,
        }
    }

    fn check_cancel(&self) -> Result<()> {
        if self.cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(FsError::Cancelled);
        }
        Ok(())
    }

    fn next_entry(&mut self) -> Result<Option<DirectoryEntry>> {
        loop {
            self.check_cancel()?;
            let offset = match self.offset {
                Some(offset) => offset,
                None => {
                    let handle = &self.directory.pinned.handle;
                    let Some(written) = sys::enumerate(handle, &mut self.buffer, self.restart)?
                    else {
                        return Ok(None);
                    };
                    self.written = written;
                    self.restart = false;
                    0
                }
            };
            let batch = self
                .buffer
                .0
                .get(offset..self.written)
                .ok_or(FsError::InvalidDirectoryRecord)?;
            let record = Record::parse(batch)?;
            self.offset = record.next.map(|next| offset + next);
            #[cfg(test)]
            super::hooks::trigger_enum_record();
            self.check_cancel()?;
            let Some(expected) = record.metadata(self.directory.identity().volume) else {
                continue;
            };
            let name: Vec<_> = record.name_units().collect();
            if validate_name(&name).is_err() {
                continue;
            }
            let (actual, logical_bytes, allocated_bytes) =
                match self.directory.measure_component(&name, true) {
                    Ok(measured) => measured,
                    Err(FsError::UnsafeEntry) => continue,
                    Err(error) => {
                        return Err(FsError::Entry {
                            name: OsString::from_wide(&name),
                            error: Box::new(error),
                        });
                    }
                };
            if actual != expected {
                return Err(FsError::Entry {
                    name: OsString::from_wide(&name),
                    error: Box::new(FsError::Changed),
                });
            }
            return Ok(Some(DirectoryEntry {
                name: OsString::from_wide(&name),
                identity: actual.identity,
                kind: actual.kind,
                logical_bytes,
                allocated_bytes,
            }));
        }
    }
}

impl Entries<'_> {
    pub(crate) fn open_verified_dir(&self, entry: &DirectoryEntry) -> Result<Directory> {
        let wide = filename(&entry.name)?;
        self.directory.open_child_dir_exact(&wide, entry.identity)
    }

    pub(crate) fn open_verified_dir_for_delete(&self, entry: &DirectoryEntry) -> Result<Directory> {
        let wide = filename(&entry.name)?;
        self.directory
            .open_child_dir_for_delete(&wide, entry.identity, true)
    }

    /// Mark one entry this enumeration returned for deletion. The identity the
    /// enumeration recorded must still match, and the directory refuses an
    /// entry that is nonempty, read-only, in use or no longer verifiable.
    #[cfg(test)]
    pub(crate) fn delete_verified(&self, entry: &DirectoryEntry) -> Result<()> {
        self.delete_verified_cancellable(entry, None)
    }

    pub(crate) fn delete_verified_cancellable(
        &self,
        entry: &DirectoryEntry,
        cancel: Option<&CancellationToken>,
    ) -> Result<()> {
        if is_git_component(entry.name.encode_wide()) {
            return Err(FsError::UnsafeEntry);
        }
        self.directory
            .delete_verified_with_cancel(&entry.name, entry.identity, cancel)
    }
}

impl Iterator for Entries<'_> {
    type Item = Result<DirectoryEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let result = ensure_standard_user()
            .and_then(|()| self.check_cancel())
            .and_then(|()| self.directory.pinned.verify_chain())
            .and_then(|()| self.next_entry());
        self.finished = matches!(result, Ok(None))
            || matches!(&result, Err(error) if !matches!(error, FsError::Entry { .. }));
        result.transpose()
    }
}

impl std::iter::FusedIterator for Entries<'_> {}

/// Recall-on-open is visible in directory records, including exact-name
/// queries. This lookup leaves the sequential enumeration cursor untouched.
pub(super) fn lookup(
    parent: &OwnedHandle,
    name: &[u16],
    volume: u64,
    exact: bool,
) -> Result<EntryMetadata> {
    let mut buffer = sys::DirectoryBuffer([0; 1024]);
    let length = sys::lookup(parent, &mut buffer, name)?
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let data = buffer
        .0
        .get(..length)
        .ok_or(FsError::InvalidDirectoryRecord)?;
    let record = Record::parse(data)?;
    if record.next.is_some() {
        return Err(FsError::InvalidDirectoryRecord);
    }
    if exact && name.iter().copied().ne(record.name_units()) {
        return Err(FsError::Changed);
    }
    if is_git_component(record.name_units()) {
        return Err(FsError::UnsafeEntry);
    }
    record.metadata(volume).ok_or(FsError::UnsafeEntry)
}

struct Record<'a> {
    next: Option<usize>,
    attributes: u32,
    id: [u8; 16],
    name: &'a [u8],
}

impl<'a> Record<'a> {
    fn name_units(&self) -> impl Iterator<Item = u16> + '_ {
        self.name.chunks_exact(2).filter_map(|pair| {
            let [low, high] = pair else { return None };
            Some(u16::from_le_bytes([*low, *high]))
        })
    }

    fn metadata(&self, volume: u64) -> Option<EntryMetadata> {
        if is_unsafe_attributes(self.attributes) {
            return None;
        }
        Some(EntryMetadata {
            identity: FileIdentity {
                volume,
                id: self.id,
            },
            kind: entry_kind(self.attributes),
        })
    }

    fn parse(bytes: &'a [u8]) -> Result<Self> {
        let header = bytes
            .get(..sys::NAME)
            .ok_or(FsError::InvalidDirectoryRecord)?;
        let u32_at = |offset| read_array(header, offset).map(u32::from_le_bytes);
        let name_len = u32_at(sys::NAME_LENGTH)? as usize;
        if name_len == 0 || name_len > 255 * 2 || name_len % 2 != 0 {
            return Err(FsError::InvalidDirectoryRecord);
        }
        let name_end = sys::NAME + name_len;
        let name = bytes
            .get(sys::NAME..name_end)
            .ok_or(FsError::InvalidDirectoryRecord)?;
        let next = u32_at(sys::NEXT)? as usize;
        if next != 0 && (next < name_end || next % 8 != 0 || next > bytes.len() - sys::NAME) {
            return Err(FsError::InvalidDirectoryRecord);
        }
        Ok(Self {
            next: (next != 0).then_some(next),
            attributes: u32_at(sys::ATTRIBUTES)?,
            id: read_array(header, sys::ID)?,
            name,
        })
    }
}

fn read_array<const N: usize>(buffer: &[u8], offset: usize) -> Result<[u8; N]> {
    buffer
        .get(offset..)
        .and_then(<[u8]>::first_chunk::<N>)
        .copied()
        .ok_or(FsError::InvalidDirectoryRecord)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_filename_truncated_at_reported_length() {
        let mut bytes = [0u8; 1024];
        bytes[sys::NAME_LENGTH..sys::NAME_LENGTH + 4].copy_from_slice(&4u32.to_le_bytes());
        let short_batch = &bytes[..sys::NAME + 2];
        assert!(matches!(
            Record::parse(short_batch),
            Err(FsError::InvalidDirectoryRecord)
        ));
    }

    #[test]
    fn refuses_offset_outside_reported_length_or_overlapping_current_record() {
        let mut bytes = [0u8; 1024];
        bytes[sys::NAME_LENGTH..sys::NAME_LENGTH + 4].copy_from_slice(&4u32.to_le_bytes());
        for invalid in [8u32, 513, 1016] {
            bytes[sys::NEXT..sys::NEXT + 4].copy_from_slice(&invalid.to_le_bytes());
            assert!(matches!(
                Record::parse(&bytes[..512]),
                Err(FsError::InvalidDirectoryRecord)
            ));
        }
    }
}
