use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::OwnedHandle;

use crate::run::CancellationToken;

use super::{
    DOT, Directory, DirectoryEntry, EntryMetadata, FileIdentity, FsError, Opened, Removed, Result,
    ensure_standard_user, entry_kind, is_git_component, is_unsafe_attributes, sys, validate_name,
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
    /// Records this enumeration dropped on purpose. See [`Entries::skipped`].
    skipped: u64,
}

impl<'a> Entries<'a> {
    pub(super) fn new(directory: &'a mut Directory) -> Self {
        Self {
            directory,
            buffer: Box::new(sys::DirectoryBuffer([0; BATCH_SIZE])),
            written: 0,
            offset: None,
            restart: true,
            finished: false,
            skipped: 0,
        }
    }

    /// How many directory records this enumeration dropped so far because the
    /// cleaner must not touch them: reparse points, offline data and
    /// placeholders, names that fail the name policy (`.git`, disk images,
    /// trailing dots or spaces, DOS device names) and entries that proved
    /// unsafe when opened. The `.` and `..` records and entries that vanished
    /// are not counted. These entries are in the directory but are neither
    /// sized nor returned, so a caller can tell the size it measured leaves them
    /// out and that they stay in place.
    pub(crate) fn skipped(&self) -> u64 {
        self.skipped
    }

    /// The next entry, asking `stop` before every directory record and before
    /// every refill of the enumeration buffer. A true answer ends the
    /// enumeration with [`FsError::Cancelled`], so a directory full of
    /// skipped entries cannot keep cancellation waiting.
    pub(crate) fn next_checked(
        &mut self,
        stop: &dyn Fn() -> bool,
    ) -> Option<Result<DirectoryEntry>> {
        if self.finished {
            return None;
        }
        let result = ensure_standard_user()
            .and_then(|()| self.directory.pinned.verify_chain())
            .and_then(|()| self.next_entry(stop));
        self.finished = !matches!(result, Ok(Some(_)));
        result.transpose()
    }

    /// Read the next record that is safe to hand out.
    ///
    /// A record is dropped, never returned, when its attributes mark it as a
    /// reparse point, offline data or a recall placeholder, when its name fails
    /// [`validate_name`], or when opening it by that name proves it unsafe.
    /// `validate_name` rejects `.git` in any ASCII case, a disk image extension,
    /// a trailing dot or space, a DOS device name and any reserved character.
    /// This is the one place that keeps every `.git` out of a cleanup: the
    /// cleaner can only act on entries this iterator returns, and
    /// [`lookup`] refuses a `.git` record again if one is asked for by name.
    ///
    /// An entry that vanishes between its directory record and the verified
    /// open was deleted or renamed by someone else. It is skipped, because there
    /// is nothing left to clean and the caller's fresh listing confirms the
    /// directory is empty.
    fn next_entry(&mut self, stop: &dyn Fn() -> bool) -> Result<Option<DirectoryEntry>> {
        loop {
            if stop() {
                return Err(FsError::Cancelled);
            }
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
            let name: Vec<_> = record.name_units().collect();
            if matches!(name.as_slice(), [DOT] | [DOT, DOT]) {
                continue;
            }
            let Some(expected) = record.metadata(self.directory.identity().volume) else {
                self.skipped = self.skipped.saturating_add(1);
                continue;
            };
            if validate_name(&name).is_err() {
                self.skipped = self.skipped.saturating_add(1);
                continue;
            }
            let (actual, logical_bytes, allocated_bytes) =
                match self.directory.measure_component(&name, true) {
                    Ok(measured) => measured,
                    Err(FsError::UnsafeEntry) => {
                        self.skipped = self.skipped.saturating_add(1);
                        continue;
                    }
                    Err(FsError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                        continue;
                    }
                    Err(error) => return Err(error),
                };
            if actual != expected {
                return Err(FsError::Changed);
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
        let dir = self.directory.open_dir(&entry.name)?;
        if dir.identity() != entry.identity {
            return Err(FsError::Changed);
        }
        Ok(dir)
    }

    /// Open a directory this enumeration returned so that the same handle can
    /// list it, empty it and receive its disposition. The identity and kind
    /// the enumeration recorded must still match.
    pub(crate) fn open_removable_dir(&self, entry: &DirectoryEntry) -> Result<Opened> {
        self.directory
            .open_removable(&entry.name, entry.metadata(), true)
    }

    /// Remove one file this enumeration returned. The identity and kind the
    /// enumeration recorded must match the handle the disposition is set on.
    /// `stop` is asked immediately before the disposition.
    pub(crate) fn remove_file(
        &self,
        entry: &DirectoryEntry,
        stop: &dyn Fn() -> bool,
    ) -> Result<Removed> {
        self.directory
            .remove_file(&entry.name, entry.metadata(), true, stop)
    }
}

impl Iterator for Entries<'_> {
    type Item = Result<DirectoryEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let cancel = self.directory.cancel.clone();
        self.next_checked(&|| cancel.as_ref().is_some_and(CancellationToken::is_cancelled))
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
        self.name.as_chunks::<2>().0.iter().map(|pair| {
            let [low, high] = pair;
            u16::from_le_bytes([*low, *high])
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
        if name_len == 0 || name_len > 255 * 2 || !name_len.is_multiple_of(2) {
            return Err(FsError::InvalidDirectoryRecord);
        }
        let name_end = sys::NAME + name_len;
        let name = bytes
            .get(sys::NAME..name_end)
            .ok_or(FsError::InvalidDirectoryRecord)?;
        let next = u32_at(sys::NEXT)? as usize;
        if next != 0
            && (next < name_end || !next.is_multiple_of(8) || next > bytes.len() - sys::NAME)
        {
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
