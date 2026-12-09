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
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FileDispositionInfo, SetFileInformationByHandle,
};

use super::{BASE_NAMES, ScratchBase};
use crate::process::trust;

/// The per-run directory, held open without delete sharing so it cannot be
/// renamed or replaced while a child may be using it.
pub(super) struct Held {
    handle: OwnedHandle,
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

pub(super) fn create(base: &ScratchBase, name: &str) -> io::Result<(PathBuf, Held)> {
    let mut path = base.home.clone();
    for part in &base.parent_rel {
        path.push(part);
    }
    // The profile folders exist on a real machine. A fixture home may not
    // have them yet, and they are plain folders, so make them the ordinary way.
    fs::create_dir_all(&path)?;
    for part in BASE_NAMES {
        path.push(part);
        ensure_protected(&path)?;
    }
    path.push(name);
    create_protected(&path)?;
    let file = fs::OpenOptions::new()
        .access_mode(DELETE | FILE_LIST_DIRECTORY)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    let handle = OwnedHandle::from(file);
    Ok((path, Held { handle }))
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
