//! What Windows knows about accounts, for the trust list (see `trust`).
//!
//! Every `unsafe` block says why it is sound. They call documented Win32
//! functions with live buffers this module owns, using the usual two calls: one
//! to learn the size and one to fill a buffer of that size.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows_sys::Win32::NetworkManagement::NetManagement::{
    NetApiBufferFree, NetUserModalsGet, USER_MODALS_INFO_2,
};
use windows_sys::Win32::Security::{
    LookupAccountNameW, LookupAccountSidW, PSID, SID_NAME_USE, SidTypeAlias, SidTypeGroup,
    SidTypeUser,
};
use windows_sys::Win32::System::SystemInformation::{
    GetVersionExW, OSVERSIONINFOEXW, OSVERSIONINFOW,
};

use crate::private_dir::Sid;
use crate::trust::Directory;

/// `NERR_Success`.
const NERR_SUCCESS: u32 = 0;
/// A name longer than this is not an account name.
const NAME_LIMIT: usize = 512;

/// The accounts of this computer, as Windows reports them.
pub struct Accounts;

impl Directory for Accounts {
    fn sid_of(&self, name: &str) -> Result<String, String> {
        if name.is_empty() || name.len() > NAME_LIMIT || name.contains('\0') {
            return Err("that is not an account name".to_owned());
        }
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut sid_bytes = 0_u32;
        let mut domain_chars = 0_u32;
        let mut kind: SID_NAME_USE = 0;
        // SAFETY: `wide` is NUL-terminated and live. Null buffers with zero
        // sizes make the call report the sizes it needs, and every output is a
        // live variable.
        let sized = unsafe {
            LookupAccountNameW(
                null(),
                wide.as_ptr(),
                null_mut(),
                &mut sid_bytes,
                null_mut(),
                &mut domain_chars,
                &mut kind,
            )
        };
        if sized != 0 || sid_bytes == 0 {
            return Err(last_error_text());
        }
        // Words, so the SID is aligned for the calls that read it.
        let mut sid = vec![0_u32; (sid_bytes as usize).div_ceil(4)];
        let mut domain = vec![0_u16; domain_chars.max(1) as usize];
        // SAFETY: `sid` holds at least `sid_bytes` writable bytes, `domain` at
        // least `domain_chars` writable units, and the sizes are live in/out
        // variables set by the call above.
        let found = unsafe {
            LookupAccountNameW(
                null(),
                wide.as_ptr(),
                sid.as_mut_ptr().cast(),
                &mut sid_bytes,
                domain.as_mut_ptr(),
                &mut domain_chars,
                &mut kind,
            )
        };
        if found == 0 {
            return Err(last_error_text());
        }
        // A user, a group or a local group (an alias). A computer, a domain or a
        // label is not something to trust.
        if kind != SidTypeUser && kind != SidTypeGroup && kind != SidTypeAlias {
            return Err("that is not a user or a group".to_owned());
        }
        // SAFETY: the successful lookup stored a valid SID in `sid`, which is
        // live and aligned.
        let copied = unsafe { Sid::copy(sid.as_ptr().cast_mut().cast()) }
            .map_err(|error| error.to_string())?;
        copied.text().map_err(|error| error.to_string())
    }

    fn name_of(&self, sid: &str) -> Option<String> {
        let sid = Sid::from_text(sid).ok()?;
        let mut name_chars = 0_u32;
        let mut domain_chars = 0_u32;
        let mut kind: SID_NAME_USE = 0;
        // SAFETY: the SID is valid and live. Null buffers with zero sizes make
        // the call report the sizes it needs.
        let sized = unsafe {
            LookupAccountSidW(
                null(),
                sid.as_ptr(),
                null_mut(),
                &mut name_chars,
                null_mut(),
                &mut domain_chars,
                &mut kind,
            )
        };
        let wanted = std::io::Error::last_os_error().raw_os_error();
        if sized != 0 || wanted != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            return None;
        }
        let mut name = vec![0_u16; name_chars.max(1) as usize];
        let mut domain = vec![0_u16; domain_chars.max(1) as usize];
        // SAFETY: the buffers hold at least the sizes reported above, and the
        // sizes are live in/out variables.
        let found = unsafe {
            LookupAccountSidW(
                null(),
                sid.as_ptr(),
                name.as_mut_ptr(),
                &mut name_chars,
                domain.as_mut_ptr(),
                &mut domain_chars,
                &mut kind,
            )
        };
        if found == 0 {
            return None;
        }
        let name = text_of(&name, name_chars as usize);
        let domain = text_of(&domain, domain_chars as usize);
        if name.is_empty() {
            return None;
        }
        Some(if domain.is_empty() {
            name
        } else {
            format!("{domain}\\{name}")
        })
    }

    fn machine_domain(&self) -> Option<String> {
        let mut buffer: *mut u8 = null_mut();
        // SAFETY: a null server name means this computer, level 2 returns a
        // USER_MODALS_INFO_2, and `buffer` is a live out-pointer.
        let status = unsafe { NetUserModalsGet(null(), 2, &mut buffer) };
        if status != NERR_SUCCESS || buffer.is_null() {
            return None;
        }
        // SAFETY: a successful level 2 call stored a USER_MODALS_INFO_2 at
        // `buffer`, and its domain SID points into the same allocation, which is
        // freed only after the SID was copied.
        let text = unsafe {
            let sid: PSID = (*buffer.cast::<USER_MODALS_INFO_2>()).usrmod2_domain_id;
            Sid::copy(sid).ok().and_then(|sid| sid.text().ok())
        };
        // SAFETY: `buffer` was allocated by NetUserModalsGet and is freed once.
        unsafe { NetApiBufferFree(buffer.cast()) };
        text
    }

    fn product_type(&self) -> u32 {
        let mut info = OSVERSIONINFOEXW {
            dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOEXW>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a live, zeroed version buffer with its size set to
        // the extended struct. The call takes the base struct pointer it
        // shares a prefix with, and fills the extended fields (wProductType
        // included) because the size says so. Nothing is read on failure.
        let read =
            unsafe { GetVersionExW(&mut info as *mut OSVERSIONINFOEXW as *mut OSVERSIONINFOW) };
        if read == 0 {
            return 0;
        }
        u32::from(info.wProductType)
    }
}

/// The first `length` units of a buffer, as text.
fn text_of(buffer: &[u16], length: usize) -> String {
    let units = buffer.get(..length.min(buffer.len())).unwrap_or_default();
    OsString::from_wide(units).to_string_lossy().into_owned()
}

fn last_error_text() -> String {
    // ERROR_NONE_MAPPED is the usual answer for a name that does not exist.
    const NONE_MAPPED: i32 = 1332;
    match std::io::Error::last_os_error().raw_os_error() {
        Some(NONE_MAPPED) => "no account has that name".to_owned(),
        Some(code) => format!("Windows could not look it up (error {code})"),
        None => "Windows could not look it up".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust::{self, resolve};

    #[test]
    fn the_machine_domain_is_this_computers_account_domain_sid() {
        let machine = Accounts.machine_domain().unwrap();
        let rest = machine.strip_prefix("S-1-5-21-").unwrap();
        assert_eq!(rest.split('-').count(), 3, "{machine}");
        assert!(rest.split('-').all(|part| part.parse::<u32>().is_ok()));
    }

    #[test]
    fn the_product_type_reads_as_workstation_or_server_on_a_test_machine() {
        let product_type = Accounts.product_type();
        assert!(
            product_type == 1 || product_type == 3,
            "product type {product_type}"
        );
    }

    #[test]
    fn a_name_and_its_sid_round_trip_and_an_unknown_name_is_refused() {
        // Administrators is a built-in alias on every Windows.
        let administrators = "S-1-5-32-544";
        let name = Accounts.name_of(administrators).unwrap();
        assert!(name.contains('\\'), "{name}");
        assert_eq!(Accounts.sid_of(&name).unwrap(), administrators);
        let error = Accounts.sid_of("no-such-account-xyz-91234").unwrap_err();
        assert!(error.contains("no account"), "{error}");
        assert!(Accounts.sid_of("").is_err());
        assert!(Accounts.name_of("S-1-5-21-1-2-3-91234").is_none());
    }

    #[test]
    fn the_real_directory_accepts_a_local_sid_and_refuses_broad_groups() {
        let machine = Accounts.machine_domain().unwrap();
        let local = format!("{machine}-91234");
        let accepted = resolve(std::slice::from_ref(&local), &Accounts).unwrap();
        assert_eq!(accepted[0].sid, local);
        // A broad group, by SID and by the name Windows gives it.
        let users = Accounts.name_of("S-1-5-32-545").unwrap();
        for entry in ["S-1-5-32-545", "S-1-1-0", users.as_str()] {
            let refused = resolve(&[entry.to_owned()], &Accounts).unwrap_err();
            assert!(refused.0.contains("cannot trust"), "{}", refused.0);
        }
        // A domain account is not a local one, even with the right shape.
        let foreign = resolve(&["S-1-5-21-1-2-3-91234".to_owned()], &Accounts).unwrap_err();
        assert!(foreign.0.contains("not a local account"), "{}", foreign.0);
        assert!(trust::refusal(&local, Some(&machine)).is_none());
    }
}
