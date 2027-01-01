//! Windows half of the trust policy. See the parent module for the rules.

use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authentication::Identity::{
    LSA_HANDLE, LSA_OBJECT_ATTRIBUTES, LsaClose, LsaFreeMemory, LsaOpenPolicy,
    LsaQueryInformationPolicy, POLICY_ACCOUNT_DOMAIN_INFO, POLICY_VIEW_LOCAL_INFORMATION,
    PolicyAccountDomainInformation,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSidToSidW, GetNamedSecurityInfoW, GetSecurityInfo,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetLengthSid,
    GetSecurityDescriptorControl, IsValidSid, IsWellKnownSid, LookupAccountNameW,
    LookupAccountSidW, OWNER_SECURITY_INFORMATION, SID_NAME_USE, WinBuiltinAdministratorsSid,
    WinCreatorOwnerRightsSid, WinCreatorOwnerSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::Win32::System::SystemInformation::{
    GetVersionExW, OSVERSIONINFOEXW, OSVERSIONINFOW,
};
use windows_sys::Win32::System::WindowsProgramming::GetComputerNameW;

use crate::trusted_accounts::{self, Entry, VARIABLE};

const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_ALLOWED_COMPOUND_ACE_TYPE: u8 = 4;
const ACCESS_ALLOWED_OBJECT_ACE_TYPE: u8 = 5;
const ACCESS_ALLOWED_CALLBACK_ACE_TYPE: u8 = 9;
const ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE: u8 = 11;
const INHERIT_ONLY_ACE: u8 = 0x08;
/// `SE_DACL_PROTECTED`: the access list does not inherit from the parent.
const SE_DACL_PROTECTED: u16 = 0x1000;

const FILE_WRITE_DATA: u32 = 0x0000_0002;
const FILE_APPEND_DATA: u32 = 0x0000_0004;
const FILE_DELETE_CHILD: u32 = 0x0000_0040;
const DELETE: u32 = 0x0001_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const WRITE_OWNER: u32 = 0x0008_0000;
const GENERIC_ALL: u32 = 0x1000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

/// Rights that let a principal change the object, remove it, or change who
/// can: write, append, delete (including deleting a child), change the access
/// list, and take ownership.
const CHANGE_RIGHTS: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_DELETE_CHILD
    | DELETE
    | WRITE_DAC
    | WRITE_OWNER
    | GENERIC_ALL
    | GENERIC_WRITE;

/// Rights that let a principal remove, rename or re-permission a folder on
/// the way to something else: delete, delete a child, change the access
/// list, take ownership, and generic all (which maps to all of those).
/// Adding a file or a sub-folder to such a folder cannot replace what is
/// already below it, and some folders every machine carries grant exactly
/// that to broad principals (Users may add files under the volume root and
/// under `ProgramData`), so write, append and generic write do not count
/// above the folder holding the program. Generic write maps only to
/// write, append, extended attributes and attributes, none of which
/// removes or re-permissions anything, so it does not count here either.
const ANCESTOR_RIGHTS: u32 = FILE_DELETE_CHILD | DELETE | WRITE_DAC | WRITE_OWNER | GENERIC_ALL;

const TRUSTED_INSTALLER_SID: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

// Test hook: a value standing in for the environment variable, per thread, so
// tests can set it without touching the process environment.
#[cfg(test)]
thread_local! {
    pub(super) static TRUSTED_ACCOUNTS_OVERRIDE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
    pub(super) static PRODUCT_TYPE_OVERRIDE: std::cell::RefCell<Option<u16>> =
        const { std::cell::RefCell::new(None) };
}

/// `VER_NT_DOMAIN_CONTROLLER`: the machine is its own account domain, so the
/// domain SID it reports is not a local machine prefix.
const VER_NT_DOMAIN_CONTROLLER: u16 = 2;

/// The installed Windows product type, as `OSVERSIONINFOEXW.wProductType`
/// reports it (the same injectable reading PR #29 keeps behind its
/// `Directory::product_type`): 1 is a workstation, 2 a domain controller,
/// 3 a server that is not one. Zero when the call fails, which trusts
/// nothing extra rather than guessing.
fn product_type() -> u16 {
    #[cfg(test)]
    if let Some(value) = PRODUCT_TYPE_OVERRIDE.with(|value| *value.borrow()) {
        return value;
    }
    let mut info = OSVERSIONINFOEXW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOEXW>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a live, zeroed buffer with its extended size set. The
    // call takes the base struct pointer it shares the prefix with and fills
    // the extended fields, `wProductType` included, because the size says
    // so. Nothing is read on failure.
    let read = unsafe { GetVersionExW((&raw mut info).cast::<OSVERSIONINFOW>()) };
    if read == 0 {
        return 0;
    }
    u16::from(info.wProductType)
}

fn on_domain_controller() -> bool {
    product_type() == VER_NT_DOMAIN_CONTROLLER
}

fn trusted_accounts_setting() -> Option<String> {
    #[cfg(test)]
    if let Some(value) = TRUSTED_ACCOUNTS_OVERRIDE.with(|value| value.borrow().clone()) {
        return Some(value);
    }
    std::env::var(VARIABLE).ok()
}

/// The SIDs that may own and change tools: the invoking user, TrustedInstaller
/// and the two well-known administrative SIDs, plus the local accounts the
/// user listed in `CLEANCODESHIT_TRUSTED_ACCOUNTS`, which are treated like the
/// invoking user. `OWNER RIGHTS` and `CREATOR OWNER` stand for the owner of
/// the object, and the owner is vetted separately, so they add nobody.
struct Allowed {
    user: Box<[u8]>,
    trusted_installer: Box<[u8]>,
    extra: Vec<Box<[u8]>>,
}

/// The invoking user's SID and TrustedInstaller's, which never change while
/// the process runs.
type FixedSids = (Box<[u8]>, Box<[u8]>);

fn fixed_sids() -> Result<&'static FixedSids, String> {
    static FIXED: OnceLock<Result<FixedSids, String>> = OnceLock::new();
    FIXED
        .get_or_init(|| {
            let user = crate::windows_fs::current_principal()
                .map_err(|_| "the account running cleanup cannot be identified".to_owned())?
                .sid_bytes()
                .into();
            Ok((user, sid_from_string(TRUSTED_INSTALLER_SID)?))
        })
        .as_ref()
        .map_err(Clone::clone)
}

impl Allowed {
    /// Reads the list fresh on every check, so a change to the variable
    /// between two runs is never hidden behind a cache.
    fn current() -> Result<Self, String> {
        // On a domain controller the account-domain SID the local policy
        // reports is the domain SID, so domain principals would pass the
        // machine-prefix check as if they were local. A non-empty trust
        // list is refused outright there. An empty list (strict mode) is
        // unaffected.
        let list_is_nonempty = trusted_accounts_setting()
            .is_some_and(|raw| !trusted_accounts::parse_entries(&raw).is_empty());
        if list_is_nonempty && on_domain_controller() {
            return Err(
                "trusting extra accounts is not supported on a domain controller".to_owned(),
            );
        }
        let (user, trusted_installer) = fixed_sids()?;
        Ok(Self {
            user: user.clone(),
            trusted_installer: trusted_installer.clone(),
            extra: trusted_extras(),
        })
    }

    /// The accounts a SID may belong to with no listing: the user, the
    /// system and administrative accounts, and the owner stand-ins.
    fn is_baseline(&self, sid: *mut c_void) -> bool {
        // SAFETY: `sid` points into a live security descriptor read by the
        // caller, and the stored SIDs are complete copies of valid SIDs.
        unsafe {
            IsValidSid(sid) != 0
                && (IsWellKnownSid(sid, WinLocalSystemSid) != 0
                    || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
                    || IsWellKnownSid(sid, WinCreatorOwnerRightsSid) != 0
                    || IsWellKnownSid(sid, WinCreatorOwnerSid) != 0
                    || EqualSid(sid, self.user.as_ptr().cast_mut().cast()) != 0
                    || EqualSid(sid, self.trusted_installer.as_ptr().cast_mut().cast()) != 0)
        }
    }

    fn contains(&self, sid: *mut c_void) -> bool {
        self.is_baseline(sid)
            || self.extra.iter().any(|extra| {
                // SAFETY: both pointers are complete, valid SIDs.
                unsafe { EqualSid(sid, extra.as_ptr().cast_mut().cast()) != 0 }
            })
    }

    /// For the private scratch folders: only the user, SYSTEM,
    /// Administrators and the owner stand-ins. The listed accounts and
    /// TrustedInstaller are not part of a folder made for the runner itself.
    fn is_exactly_ours(&self, sid: *mut c_void) -> bool {
        // SAFETY: as in `is_baseline`.
        unsafe {
            IsValidSid(sid) != 0
                && (IsWellKnownSid(sid, WinLocalSystemSid) != 0
                    || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
                    || IsWellKnownSid(sid, WinCreatorOwnerRightsSid) != 0
                    || IsWellKnownSid(sid, WinCreatorOwnerSid) != 0
                    || EqualSid(sid, self.user.as_ptr().cast_mut().cast()) != 0)
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    std::ffi::OsStr::new(text)
        .encode_wide()
        .chain([0])
        .collect()
}

fn sid_from_string(text: &str) -> Result<Box<[u8]>, String> {
    let wide = wide(text);
    let mut sid: *mut c_void = null_mut();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string and `sid` is a writable
    // output that receives a LocalAlloc block on success.
    if unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut sid) } == 0 || sid.is_null() {
        return Err("an account identifier could not be built".to_owned());
    }
    // SAFETY: ConvertStringSidToSidW returned a valid SID, so its length is
    // readable and the whole SID lies in the block copied before it is freed.
    let bytes = unsafe {
        let length = GetLengthSid(sid) as usize;
        let copy: Box<[u8]> = std::slice::from_raw_parts(sid.cast::<u8>(), length).into();
        LocalFree(sid);
        copy
    };
    Ok(bytes)
}

/// The text form of a SID.
fn sid_text(sid: *mut c_void) -> String {
    let mut text: *mut u16 = null_mut();
    // SAFETY: `sid` is a valid SID and `text` is a writable output that
    // receives a LocalAlloc block on success.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 || text.is_null() {
        return "an unreadable SID".to_owned();
    }
    // SAFETY: on success `text` is a NUL-terminated UTF-16 string that stays
    // valid until the LocalFree below.
    unsafe {
        let mut length = 0;
        while *text.add(length) != 0 {
            length += 1;
        }
        let converted = std::ffi::OsString::from_wide(std::slice::from_raw_parts(text, length))
            .to_string_lossy()
            .into_owned();
        LocalFree(text.cast());
        converted
    }
}

fn utf16_prefix(buffer: &[u16], length: u32) -> String {
    let length = (length as usize).min(buffer.len());
    std::ffi::OsString::from_wide(&buffer[..length])
        .to_string_lossy()
        .into_owned()
}

/// `(domain, name)` of the account a SID belongs to, or `None` when the system
/// cannot resolve it (the account was removed, or its domain is unreachable).
fn account_of_sid(sid: *mut c_void) -> Option<(String, String)> {
    let mut name = [0u16; 256];
    let mut domain = [0u16; 256];
    let mut name_len = name.len() as u32;
    let mut domain_len = domain.len() as u32;
    let mut kind: SID_NAME_USE = 0;
    // SAFETY: `sid` is a valid SID and every buffer is writable for the length
    // passed with it.
    let ok = unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            sid,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        )
    };
    (ok != 0).then(|| {
        (
            utf16_prefix(&domain, domain_len),
            utf16_prefix(&name, name_len),
        )
    })
}

/// The local computer's name.
fn computer_name() -> Option<String> {
    let mut buffer = [0u16; 64];
    let mut length = buffer.len() as u32;
    // SAFETY: the buffer is writable for the length passed with it.
    (unsafe { GetComputerNameW(buffer.as_mut_ptr(), &mut length) } != 0)
        .then(|| utf16_prefix(&buffer, length))
}

/// This computer's account-domain prefix `S-1-5-21-A-B-C`, read from the
/// local security policy, or `None` when it cannot be read. Local accounts and
/// local groups are created under this prefix and no other.
pub(super) fn machine_account_prefix() -> Option<String> {
    let attributes = LSA_OBJECT_ATTRIBUTES::default();
    let mut policy: LSA_HANDLE = 0;
    // SAFETY: a null system name means the local computer, `attributes` is a
    // zeroed LSA_OBJECT_ATTRIBUTES as the call requires, and `policy` is a
    // writable output.
    let status = unsafe {
        LsaOpenPolicy(
            std::ptr::null(),
            &attributes,
            POLICY_VIEW_LOCAL_INFORMATION as u32,
            &mut policy,
        )
    };
    if status != 0 || policy == 0 {
        return None;
    }
    let mut buffer: *mut c_void = null_mut();
    // SAFETY: `policy` is the open handle from above and `buffer` is a
    // writable output that receives an LSA allocation on success.
    let status =
        unsafe { LsaQueryInformationPolicy(policy, PolicyAccountDomainInformation, &mut buffer) };
    let prefix = if status == 0 && !buffer.is_null() {
        // SAFETY: for PolicyAccountDomainInformation the buffer holds a
        // POLICY_ACCOUNT_DOMAIN_INFO whose DomainSid points into the same
        // allocation, valid until LsaFreeMemory below.
        let sid = unsafe { (*buffer.cast::<POLICY_ACCOUNT_DOMAIN_INFO>()).DomainSid };
        (!sid.is_null())
            .then(|| trusted_accounts::account_domain_prefix(&sid_text(sid)))
            .flatten()
    } else {
        None
    };
    // SAFETY: `buffer` came from LsaQueryInformationPolicy (or is null, which
    // LsaFreeMemory refuses harmlessly) and `policy` is open; each is
    // released once.
    unsafe {
        if !buffer.is_null() {
            LsaFreeMemory(buffer);
        }
        LsaClose(policy);
    }
    prefix
}

fn is_local_domain(domain: &str) -> bool {
    computer_name().is_some_and(|computer| computer.eq_ignore_ascii_case(domain))
}

/// Resolves a name to a SID with `LookupAccountNameW`, together with the
/// domain it belongs to.
fn sid_of_name(name: &str) -> Option<(Box<[u8]>, String)> {
    let wide = wide(name);
    let mut sid = [0u8; 68];
    let mut sid_len = sid.len() as u32;
    let mut domain = [0u16; 256];
    let mut domain_len = domain.len() as u32;
    let mut kind: SID_NAME_USE = 0;
    // SAFETY: `wide` is NUL-terminated and every buffer is writable for the
    // length passed with it.
    let ok = unsafe {
        LookupAccountNameW(
            std::ptr::null(),
            wide.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut sid_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        )
    };
    (ok != 0).then(|| {
        (
            sid[..sid_len as usize].into(),
            utf16_prefix(&domain, domain_len),
        )
    })
}

/// The SIDs the user listed that rules 3 and 4 of [`trusted_accounts`] accept.
/// An entry that is refused, or does not resolve to a local account or group,
/// is left out, so it trusts nobody.
fn trusted_extras() -> Vec<Box<[u8]>> {
    if on_domain_controller() {
        return Vec::new();
    }
    let Some(raw) = trusted_accounts_setting() else {
        return Vec::new();
    };
    let entries = trusted_accounts::parse_entries(&raw);
    if entries.is_empty() {
        return Vec::new();
    }
    // Local accounts and groups carry this computer's prefix. Without it
    // nothing can be told apart from a made-up or foreign one, so nothing is
    // trusted.
    let Some(machine) = machine_account_prefix() else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::Sid(text) => trusted_accounts::refusal(&text)
                .map_or_else(|| sid_from_string(&text).ok(), |_| None),
            Entry::Name(name) => sid_of_name(&name).and_then(|(sid, domain)| {
                let text = sid_text(sid.as_ptr().cast_mut().cast());
                (trusted_accounts::refusal(&text).is_none() && is_local_domain(&domain))
                    .then_some(sid)
            }),
        })
        // Resolved or not, a trusted SID must carry this computer's prefix. A
        // domain account, another computer's account and a made-up prefix are
        // refused. One that has the prefix but no longer resolves names no one
        // who can sign in, so the user's say-so is enough. One that resolves
        // must also be an account of this computer.
        .filter(|sid| {
            let sid = sid.as_ptr().cast_mut().cast();
            trusted_accounts::belongs_to_machine(&sid_text(sid), &machine)
                && account_of_sid(sid).is_none_or(|(domain, _)| is_local_domain(&domain))
        })
        .collect()
}

/// `NAME (SID)` for a refusal reason.
fn describe(sid: *mut c_void) -> String {
    let text = sid_text(sid);
    match account_of_sid(sid) {
        Some((domain, name)) if domain.is_empty() => format!("{name} ({text})"),
        Some((domain, name)) => format!("{domain}\\{name} ({text})"),
        None => format!("an unnamed account ({text})"),
    }
}

/// What to do about a principal the policy refused: add it to the list, or
/// why it cannot be added.
fn advice(sid: *mut c_void) -> String {
    if on_domain_controller()
        && trusted_accounts_setting()
            .is_some_and(|raw| !trusted_accounts::parse_entries(&raw).is_empty())
    {
        return format!(
            "it cannot be added to {VARIABLE}: trusting extra accounts is not supported on a domain controller"
        );
    }
    let text = sid_text(sid);
    if let Some(why) = trusted_accounts::refusal(&text) {
        return format!("it cannot be added to {VARIABLE}: {why}");
    }
    match machine_account_prefix() {
        None => format!(
            "it cannot be added to {VARIABLE}: this computer's account prefix could not be read"
        ),
        Some(machine) if !trusted_accounts::belongs_to_machine(&text, &machine) => format!(
            "it cannot be added to {VARIABLE}: it is not a local account or group of this computer"
        ),
        Some(_) => {
            let existing = trusted_accounts_setting();
            format!(
                "{} and start a new session: {}",
                super::HOW_TO_TRUST,
                trusted_accounts::powershell_line(existing.as_deref(), &text)
            )
        }
    }
}

/// A security descriptor read from a file, freed on drop.
struct Descriptor {
    block: *mut c_void,
    owner: *mut c_void,
    dacl: *mut ACL,
}

impl Descriptor {
    fn read(path: &Path) -> Result<Self, String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut owner: *mut c_void = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let mut block: *mut c_void = null_mut();
        // SAFETY: `wide` is NUL-terminated, the group and SACL outputs are
        // not requested, and the owner, DACL and descriptor outputs are
        // writable. On success they point into `block`, which Drop frees.
        let status = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut block,
            )
        };
        if status != ERROR_SUCCESS {
            return Err("permissions cannot be read".to_owned());
        }
        Ok(Self { block, owner, dacl })
    }

    /// Reads the descriptor of the exact object `file` is a handle on, by
    /// handle rather than by path, so the verdict describes the pinned
    /// file even if the path is later repointed.
    fn read_handle(file: &fs::File) -> Result<Self, String> {
        use std::os::windows::io::AsRawHandle;

        let mut owner: *mut c_void = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let mut block: *mut c_void = null_mut();
        // SAFETY: `file` is a live handle owned by the caller for the whole
        // check, the group and SACL outputs are not requested, and the
        // owner, DACL and descriptor outputs are writable. On success they
        // point into `block`, which Drop frees.
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle().cast(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut block,
            )
        };
        if status != ERROR_SUCCESS {
            return Err("permissions cannot be read".to_owned());
        }
        Ok(Self { block, owner, dacl })
    }

    /// Whether the access list is protected from inheritance.
    fn dacl_is_protected(&self) -> bool {
        let mut control = 0u16;
        let mut revision = 0u32;
        // SAFETY: `block` is the live descriptor and both outputs are
        // writable.
        let ok = unsafe { GetSecurityDescriptorControl(self.block, &mut control, &mut revision) };
        ok != 0 && control & SE_DACL_PROTECTED != 0
    }

    /// Calls `visit` with the mask, flags and trustee of every allow entry,
    /// or fails when the list cannot be read.
    fn for_each_allow(
        &self,
        what: &str,
        mut visit: impl FnMut(u8, u32, *mut c_void) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut info = ACL_SIZE_INFORMATION::default();
        // SAFETY: `dacl` is a valid ACL inside the live descriptor and `info`
        // is a writable ACL_SIZE_INFORMATION of the size passed.
        let ok = unsafe {
            GetAclInformation(
                self.dacl,
                (&raw mut info).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        if ok == 0 {
            return Err(format!("the {what} access list cannot be read"));
        }
        for index in 0..info.AceCount {
            let mut ace: *mut c_void = null_mut();
            // SAFETY: `index` is below the ACL's entry count and `ace` is a
            // writable output that receives a pointer into the ACL.
            if unsafe { GetAce(self.dacl, index, &mut ace) } == 0 || ace.is_null() {
                return Err(format!("the {what} access list cannot be read"));
            }
            // SAFETY: GetAce returned a pointer to a complete entry, which
            // starts with its header.
            let (ace_type, flags) = unsafe {
                let header = &*ace.cast::<ACE_HEADER>();
                (header.AceType, header.AceFlags)
            };
            match ace_type {
                ACCESS_ALLOWED_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_ACE_TYPE => {
                    if flags & INHERIT_ONLY_ACE != 0 {
                        continue;
                    }
                    let entry = ace.cast::<ACCESS_ALLOWED_ACE>();
                    // SAFETY: both types share this layout: header, access
                    // mask, then the trustee SID, which lies inside the entry.
                    let (mask, sid) = unsafe {
                        (
                            (*entry).Mask,
                            (&raw const (*entry).SidStart).cast_mut().cast::<c_void>(),
                        )
                    };
                    visit(flags, mask, sid)?;
                }
                ACCESS_ALLOWED_COMPOUND_ACE_TYPE
                | ACCESS_ALLOWED_OBJECT_ACE_TYPE
                | ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE => {
                    // Files never carry these. Refuse rather than guess.
                    return Err(format!(
                        "the {what} has an access list entry of a kind that cannot be checked"
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        if !self.block.is_null() {
            // SAFETY: `block` was allocated by GetNamedSecurityInfoW, which
            // documents LocalFree as the release call, and is freed once.
            unsafe { LocalFree(self.block) };
        }
    }
}

/// Fails when `path` is owned by, or grants change rights to, a principal
/// outside the allowed set. The reasons name the principal and its SID and say
/// whether it can be added to `CLEANCODESHIT_TRUSTED_ACCOUNTS`.
fn check_object_with(
    allowed: &Allowed,
    path: &Path,
    what: &str,
    rights: u32,
) -> Result<(), String> {
    let descriptor = Descriptor::read(path).map_err(|reason| format!("the {what} {reason}"))?;
    check_descriptor(allowed, &descriptor, what, rights)
}

/// [`check_object_with`] for a file already pinned by handle: the verdict
/// comes from `Descriptor::read_handle` on that handle, not from a fresh
/// lookup by path.
fn check_object_with_handle(
    allowed: &Allowed,
    file: &fs::File,
    what: &str,
    rights: u32,
) -> Result<(), String> {
    let descriptor =
        Descriptor::read_handle(file).map_err(|reason| format!("the {what} {reason}"))?;
    check_descriptor(allowed, &descriptor, what, rights)
}

fn check_descriptor(
    allowed: &Allowed,
    descriptor: &Descriptor,
    what: &str,
    rights: u32,
) -> Result<(), String> {
    if descriptor.owner.is_null() || !allowed.contains(descriptor.owner) {
        let who = if descriptor.owner.is_null() {
            "no one".to_owned()
        } else {
            describe(descriptor.owner)
        };
        let advice = if descriptor.owner.is_null() {
            String::new()
        } else {
            format!("; {}", advice(descriptor.owner))
        };
        return Err(format!("the {what} is owned by {who}{advice}"));
    }
    if descriptor.dacl.is_null() {
        return Err(format!("the {what} can be changed by every account"));
    }
    descriptor.for_each_allow(what, |_, mask, sid| {
        if mask & rights != 0 && !allowed.contains(sid) {
            return Err(format!(
                "the {what} can be changed by {}; {}",
                describe(sid),
                advice(sid)
            ));
        }
        Ok(())
    })
}

/// Every folder strictly above `folder`, up to and including the volume
/// root. For `C:\a\b` this is `C:\a` and then `C:\`; for the root itself it
/// is empty.
fn folders_above(folder: &Path) -> impl Iterator<Item = &Path> {
    folder.ancestors().skip(1)
}

/// Checks every folder above `folder` up to the volume root with
/// [`ANCESTOR_RIGHTS`], under the same allowed principals and owner rule as
/// the object itself: the user, SYSTEM, Administrators, TrustedInstaller,
/// and the accounts listed in `CLEANCODESHIT_TRUSTED_ACCOUNTS` count, and
/// every level must be owned by one of those. Only rights that can remove,
/// rename or re-permission what is below count at these levels: adding a
/// file or a sub-folder to an ancestor does not, which is what lets the
/// volume root and `ProgramData` pass with the add rights they normally
/// grant broad principals. An inherit-only entry does not count against
/// the folder it sits on (see `for_each_allow`).
fn check_folders_above(allowed: &Allowed, folder: &Path, what: &str) -> Result<(), String> {
    for level in folders_above(folder) {
        check_object_with(allowed, level, what, ANCESTOR_RIGHTS)?;
    }
    Ok(())
}

/// Refuses a path with a reparse point (a junction, a symbolic link, a mount
/// point) at any level, the file itself included.
///
/// Each level is read with `symlink_metadata`, which opens it with
/// `FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS` and so reports
/// the link itself instead of following it. A path is therefore never
/// resolved before it is judged: resolving through a junction first would
/// check the target's access list and miss that whoever owns the junction can
/// repoint it.
pub(super) fn reject_reparse_points(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("the path is not absolute".to_owned());
    }
    let mut levels: Vec<&Path> = path.ancestors().collect();
    levels.reverse();
    for level in levels {
        // The drive root has no parent and cannot be a reparse point here.
        if level.parent().is_none() {
            continue;
        }
        let meta = fs::symlink_metadata(level)
            .map_err(|_| "a level of the path cannot be inspected".to_owned())?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("the path goes through a link or junction".to_owned());
        }
    }
    Ok(())
}

/// Checks an existing folder that will hold the scratch base, and every
/// folder above it up to the volume root: no link or junction at any level
/// (judged on the path as written, before it is resolved). The folder itself
/// keeps the full change-rights rule, because a new file or folder made in
/// it is what the run then holds and uses. Every folder above it counts
/// only removal and re-permission rights (see [`ANCESTOR_RIGHTS`]). At every
/// level the owner must be the user, SYSTEM, Administrators,
/// TrustedInstaller or a trusted account, and no other principal may hold
/// the rights that count there. The caller holds a handle on the folder, so
/// it cannot be replaced after this returns.
pub(super) fn check_ancestor_chain(dir: &Path) -> Result<(), String> {
    reject_reparse_points(dir).map_err(|reason| format!("a folder above the home: {reason}"))?;
    let allowed = Allowed::current()?;
    check_object_with(
        &allowed,
        dir,
        "folder above the scratch base",
        CHANGE_RIGHTS,
    )?;
    check_folders_above(&allowed, dir, "folder above the scratch base")
}

/// Refuses a path that is not on a genuine local volume (a substituted
/// drive, a mapped network drive or a UNC path), by the same volume test
/// the filesystem adapter pins a home with. Tools are run only from local
/// volumes.
fn check_local_volume(path: &Path, what: &str) -> Result<(), String> {
    if crate::windows_fs::on_local_volume(path) {
        Ok(())
    } else {
        Err(format!(
            "the {what} is not on a local volume: it is on a network or substituted drive, which this version does not run tools from"
        ))
    }
}

pub(super) fn check_directory(dir: &Path) -> Result<(), String> {
    reject_reparse_points(dir).map_err(|reason| format!("the folder: {reason}"))?;
    check_local_volume(dir, "folder")?;
    let allowed = Allowed::current()?;
    check_object_with(&allowed, dir, "folder", CHANGE_RIGHTS)?;
    check_folders_above(&allowed, dir, "folder above the folder")
}

pub(super) fn check_executable(path: &Path) -> Result<(), String> {
    // The path as written, never a canonical form. In particular the
    // immediate parent must be a real folder, not a junction.
    reject_reparse_points(path).map_err(|reason| format!("the program: {reason}"))?;
    check_local_volume(path, "program")?;
    let allowed = Allowed::current()?;
    check_object_with(&allowed, path, "program file", CHANGE_RIGHTS)?;
    if let Some(parent) = path.parent() {
        check_object_with(
            &allowed,
            parent,
            "folder holding the program",
            CHANGE_RIGHTS,
        )?;
        check_folders_above(&allowed, parent, "folder above the program")?;
    }
    Ok(())
}

/// Opens a file for reading with read-only sharing and holds the handle:
/// while it is held, no other process can open the file for writing or
/// delete it. The handle is opened on the file itself
/// (`FILE_FLAG_OPEN_REPARSE_POINT`), so a link at `path` is pinned as the
/// link and then refused by the handle reparse check, never followed.
/// Used for the program file, an interpreter and any script a launch runs,
/// before that file's owner and access checks (which then read the pinned
/// handle) and until the tool exits. A sharing violation means another
/// program already holds the file open for writing (or with write
/// access), so the launch is refused.
pub(super) fn pin_file(path: &Path) -> Result<fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;

    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    // SAFETY of the share mode is a policy choice, not a memory one: read
    // access with FILE_SHARE_READ allows other readers and refuses writers
    // and deleters while the handle lives.
    match fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => Ok(file),
        Err(error) if error.raw_os_error() == Some(32) => {
            // ERROR_SHARING_VIOLATION: another open handle conflicts with
            // holding this file read-only.
            Err(format!("{name} is open for writing by another program"))
        }
        Err(_) => Err(format!("{name} could not be opened to hold it unchanged")),
    }
}

/// Refuses a pinned file that is itself a link or junction, judged on the
/// handle (opened with `FILE_FLAG_OPEN_REPARSE_POINT`, so the link itself
/// is the object) rather than by a fresh lookup through the path.
fn check_handle_not_reparse(file: &fs::File, what: &str) -> Result<(), String> {
    let reparse = file
        .metadata()
        .map(|meta| meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        .map_err(|_| format!("the {what}: the path cannot be inspected"))?;
    if reparse {
        return Err(format!(
            "the {what}: the path goes through a link or junction"
        ));
    }
    Ok(())
}

/// The owner and access check for one pinned file, read from its handle:
/// change rights for no principal outside the allowed set.
pub(super) fn check_pinned_file(file: &fs::File, what: &str) -> Result<(), String> {
    check_handle_not_reparse(file, what)?;
    let allowed = Allowed::current()?;
    check_object_with_handle(&allowed, file, what, CHANGE_RIGHTS)
}

/// [`check_executable`] for a program file already pinned by handle: the
/// file's own reparse and access verdicts come from the handle, the
/// folders above it (which are not pinned) are judged by path as before,
/// and there is no separate path-based check of the file after the pin.
/// The caller keeps `file` until the following launch exits and launches
/// by the same `path`.
pub(super) fn check_executable_pinned(path: &Path, file: &fs::File) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("the program: the path is not absolute".to_owned());
    }
    check_handle_not_reparse(file, "program")?;
    let Some(parent) = path.parent() else {
        return Err("the program: the path is not absolute".to_owned());
    };
    reject_reparse_points(parent).map_err(|reason| format!("the program: {reason}"))?;
    check_local_volume(path, "program")?;
    let allowed = Allowed::current()?;
    check_object_with_handle(&allowed, file, "program file", CHANGE_RIGHTS)?;
    check_object_with(
        &allowed,
        parent,
        "folder holding the program",
        CHANGE_RIGHTS,
    )?;
    check_folders_above(&allowed, parent, "folder above the program")
}

/// The strict check for the private scratch folders the runner makes for
/// itself: a real folder, owned by the user or Administrators, with a
/// protected access list whose allow entries name only the user, SYSTEM and
/// Administrators. The accounts listed in `CLEANCODESHIT_TRUSTED_ACCOUNTS`
/// do not count here, however trusted they are elsewhere.
pub(super) fn check_private_directory(dir: &Path) -> Result<(), String> {
    reject_reparse_points(dir).map_err(|reason| format!("the folder: {reason}"))?;
    let allowed = Allowed::current()?;
    let descriptor = Descriptor::read(dir).map_err(|reason| format!("the folder {reason}"))?;
    let owner_ok = !descriptor.owner.is_null()
        && (allowed.is_exactly_ours(descriptor.owner)
            // SAFETY: both SIDs are valid.
            || unsafe {
                IsWellKnownSid(descriptor.owner, WinBuiltinAdministratorsSid) != 0
            });
    if !owner_ok {
        return Err("the folder is not owned by the user or Administrators".to_owned());
    }
    if descriptor.dacl.is_null() || !descriptor.dacl_is_protected() {
        return Err("the folder does not have a protected access list of its own".to_owned());
    }
    descriptor.for_each_allow("folder", |_, _, sid| {
        if allowed.is_exactly_ours(sid) {
            Ok(())
        } else {
            Err(format!(
                "the folder grants access to {}, not only the user, SYSTEM and Administrators",
                describe(sid)
            ))
        }
    })
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        ANCESTOR_RIGHTS, CHANGE_RIGHTS, DELETE, FILE_APPEND_DATA, FILE_DELETE_CHILD,
        FILE_WRITE_DATA, GENERIC_ALL, GENERIC_WRITE, WRITE_DAC, WRITE_OWNER, folders_above,
    };

    #[test]
    fn ancestor_rights_cover_removal_but_not_adding() {
        // Removing or re-permitting a folder on the way to a program counts
        // at every level above the folder holding it. Generic all maps to
        // all of those rights, so it counts too.
        for rights in [
            FILE_DELETE_CHILD,
            DELETE,
            WRITE_DAC,
            WRITE_OWNER,
            GENERIC_ALL,
        ] {
            assert_ne!(ANCESTOR_RIGHTS & rights, 0, "{rights:#x}");
        }
        // Adding a file or a sub-folder to an ancestor does not count: it
        // cannot replace what is below it, and folders such as the volume
        // root and `ProgramData` grant it to broad principals by default.
        // Generic write maps only to adding and attributes, so it does not
        // count above the holder either. All three still count on the
        // program file and the folder holding it, through CHANGE_RIGHTS,
        // because a new file there can be found first.
        for rights in [FILE_WRITE_DATA, FILE_APPEND_DATA, GENERIC_WRITE] {
            assert_eq!(ANCESTOR_RIGHTS & rights, 0, "{rights:#x}");
            assert_ne!(CHANGE_RIGHTS & rights, 0, "{rights:#x}");
        }
        assert_eq!(CHANGE_RIGHTS | ANCESTOR_RIGHTS, CHANGE_RIGHTS);
    }

    #[test]
    fn folders_above_run_to_the_volume_root_and_skip_the_folder_itself() {
        let collected: Vec<PathBuf> = folders_above(Path::new(r"C:\a\b\c"))
            .map(Path::to_path_buf)
            .collect();
        assert_eq!(
            collected,
            vec![
                PathBuf::from(r"C:\a\b"),
                PathBuf::from(r"C:\a"),
                PathBuf::from(r"C:\"),
            ]
        );
        assert_eq!(folders_above(Path::new(r"C:\")).count(), 0);
    }
}
