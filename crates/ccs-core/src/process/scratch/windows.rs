//! Windows half of the private base: protected DACLs and a pinned handle.

use std::ffi::c_void;
use std::fs;
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::time::Duration;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_NAME_NORMALIZED, FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo,
    GetFinalPathNameByHandleW, SetFileInformationByHandle,
};

use super::{BASE_NAMES, ScratchBase};
use crate::process::trust;

/// The per-run directory, held open so it cannot be renamed or replaced while
/// a child may be using it, and the chain of folders above it, each held open
/// without delete sharing for as long as the run directory exists. The run
/// handle is declared first, so it closes first.
pub(super) struct Held {
    handle: OwnedHandle,
    _chain: Vec<OwnedHandle>,
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// The invoking user's SID as the string SDDL wants.
fn user_sid_string() -> io::Result<String> {
    let principal = crate::windows_fs::current_principal()
        .map_err(|_| io::Error::other("the account running cleanup cannot be identified"))?;
    let mut text: *mut u16 = null_mut();
    // SAFETY: the principal holds a complete SID, and `text` is a writable
    // output that receives a LocalAlloc block on success.
    let ok = unsafe {
        ConvertSidToStringSidW(principal.sid_bytes().as_ptr().cast_mut().cast(), &mut text)
    };
    if ok == 0 || text.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success `text` is a NUL-terminated UTF-16 string, which stays
    // valid until the LocalFree below.
    let converted = unsafe {
        let mut length = 0;
        while *text.add(length) != 0 {
            length += 1;
        }
        let units = std::slice::from_raw_parts(text, length);
        let converted = std::ffi::OsString::from_wide(units)
            .to_string_lossy()
            .into_owned();
        LocalFree(text.cast());
        converted
    };
    Ok(converted)
}

/// Creates one directory whose DACL is protected and names only the user,
/// SYSTEM and Administrators. An existing directory is an `AlreadyExists`
/// error and is left as it is.
fn create_protected(path: &Path) -> io::Result<()> {
    let sddl = format!(
        "D:PAI(A;OICI;FA;;;{})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
        user_sid_string()?
    );
    let sddl: Vec<u16> = std::ffi::OsStr::new(&sddl)
        .encode_wide()
        .chain([0])
        .collect();
    let mut descriptor: *mut c_void = null_mut();
    // SAFETY: `sddl` is NUL-terminated and `descriptor` is a writable output
    // that receives a LocalAlloc block on success.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let path = wide(path);
    // SAFETY: `path` is NUL-terminated and `attributes` points at a valid
    // security descriptor that outlives the call.
    let created = unsafe { CreateDirectoryW(path.as_ptr(), &attributes) };
    let error = io::Error::last_os_error();
    // SAFETY: `descriptor` was allocated by the conversion above and is freed
    // exactly once.
    unsafe { LocalFree(descriptor) };
    if created == 0 { Err(error) } else { Ok(()) }
}

/// Makes `path` if it is missing, then requires it to be a real folder, not a
/// link, that passes the trust policy: owned by the user or an administrative
/// account, with no write access for anyone else.
fn ensure_protected(path: &Path) -> io::Result<()> {
    match create_protected(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other(
            "a folder for temporary files is a link or not a folder",
        ));
    }
    // A base that already exists must be exactly what this function would
    // have made: protected, and open to the user, SYSTEM and Administrators
    // only.
    trust::check_private_directory(path).map_err(|reason| {
        io::Error::other(format!(
            "a folder for temporary files is not private: {reason}"
        ))
    })
}

/// `READ_CONTROL`: read the security descriptor through the handle.
const READ_CONTROL: u32 = 0x0002_0000;

/// The path a handle really points at, lower-cased for comparison.
fn final_path(file: &fs::File) -> io::Result<String> {
    let mut buffer = vec![0u16; 1024];
    loop {
        // SAFETY: the handle is a live file handle and `buffer` is writable
        // for the length passed.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                FILE_NAME_NORMALIZED,
            )
        } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length < buffer.len() {
            return Ok(String::from_utf16_lossy(&buffer[..length]).to_lowercase());
        }
        buffer.resize(length + 1, 0);
    }
}

/// Opens a folder and keeps it open without delete sharing. While the handle
/// lives, the folder and every folder above it cannot be renamed, deleted or
/// replaced, so what was checked is still what the path names. The handle is
/// refused when it is a link or junction, or when it is not the object the
/// path resolves to.
fn open_held(path: &Path) -> io::Result<OwnedHandle> {
    let file = fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other(
            "a folder for temporary files is a link or not a folder",
        ));
    }
    let resolved = fs::canonicalize(path)?.to_string_lossy().to_lowercase();
    if final_path(&file)? != resolved {
        return Err(io::Error::other(
            "a folder for temporary files changed while it was being opened",
        ));
    }
    Ok(OwnedHandle::from(file))
}

pub(super) fn create(base: &ScratchBase, name: &str) -> io::Result<(PathBuf, Held)> {
    let mut intended = base.home.clone();
    for part in &base.parent_rel {
        intended.push(part);
    }
    // The deepest folder that exists. It is opened and held first, then the
    // whole chain from it up to the volume root is judged, before anything is
    // created. A link or junction anywhere, or a folder that another account
    // can write to, delete from or re-permission, refuses the run.
    let existing = intended
        .ancestors()
        .find(|level| fs::symlink_metadata(level).is_ok())
        .map(Path::to_path_buf)
        .ok_or_else(|| io::Error::other("no folder above the scratch base exists"))?;
    let mut chain = vec![open_held(&existing)?];
    trust::check_ancestor_chain(&existing).map_err(|reason| {
        io::Error::other(format!(
            "a folder above the scratch base is not trusted: {reason}"
        ))
    })?;
    // Profile folders that a fixture home may not have yet are plain folders
    // made below the held, judged folder, and each is held as it is made.
    let mut missing: Vec<&Path> = intended
        .ancestors()
        .take_while(|level| *level != existing.as_path())
        .collect();
    missing.reverse();
    for level in missing {
        // Made with a protected access list of their own, never with the
        // permissions inherited from the vetted ancestor: an inherit-only
        // entry on that ancestor would otherwise reach these folders.
        // `ensure_protected` verifies the created list before the folder
        // is held and used.
        ensure_protected(level)?;
        chain.push(open_held(level)?);
    }
    let mut path = intended;
    for part in BASE_NAMES {
        path.push(part);
        ensure_protected(&path)?;
        chain.push(open_held(&path)?);
    }
    path.push(name);
    create_protected(&path)?;
    // The protected list given at creation is verified before the
    // per-run directory is used.
    trust::check_private_directory(&path).map_err(|reason| {
        io::Error::other(format!(
            "a folder for temporary files is not private: {reason}"
        ))
    })?;
    let file = fs::OpenOptions::new()
        .access_mode(DELETE | FILE_LIST_DIRECTORY)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    let handle = OwnedHandle::from(file);
    Ok((
        path,
        Held {
            handle,
            _chain: chain,
        },
    ))
}

/// Removes what is in the directory, then marks the held directory for
/// deletion through the handle that was created for it.
pub(super) fn remove(held: &Held, path: &Path) {
    for attempt in 0..10 {
        let mut clean = true;
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                let target = entry.path();
                let removed = match entry.file_type() {
                    Ok(kind) if kind.is_dir() => fs::remove_dir_all(&target),
                    Ok(kind)
                        if kind.is_symlink() && fs::metadata(&target).is_ok_and(|m| m.is_dir()) =>
                    {
                        fs::remove_dir(&target)
                    }
                    _ => fs::remove_file(&target),
                };
                clean &= removed.is_ok();
            }
        }
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the handle is a live directory handle opened with DELETE
        // access, and `info` is an initialized FILE_DISPOSITION_INFO of the
        // size passed.
        let marked = unsafe {
            SetFileInformationByHandle(
                held.handle.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if clean && marked != 0 {
            return;
        }
        if attempt < 9 {
            // A process that was just killed can still hold something open.
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
