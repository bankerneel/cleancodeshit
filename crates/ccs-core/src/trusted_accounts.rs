//! The opt-in list of extra local accounts that may hold write access to a
//! tool without making it untrusted (Windows only for now).
//!
//! The tool runner is strict by default: a file or folder that any principal
//! other than the invoking user, SYSTEM, Administrators or TrustedInstaller
//! can change is refused. Some machines grant `Modify` on `AppData` to an
//! extra local group on purpose, for example an agent sandbox group, and a
//! user-level `npm` under `%APPDATA%\npm` is then refused. The user can accept
//! that explicitly through the per-user environment variable
//! [`VARIABLE`], a semicolon-separated list of local account or group names
//! (`MACHINE\Group`) or SID strings. A listed SID is then treated like the
//! current user in access-list checks.
//!
//! These rules are shared with the CLI and the installer, which implement the
//! same parser. Keep them identical:
//!
//! 1. Entries are separated by `;`, trimmed, and empty entries are skipped.
//!    At most [`MAX_ENTRIES`] entries of at most [`MAX_ENTRY_CHARS`]
//!    characters each are read; the rest are ignored.
//! 2. An entry that starts with `S-` (any case) is a SID string and must be
//!    well formed. Any other entry is an account or group name, resolved by the
//!    operating system.
//! 3. A SID is trusted only when it has the form `S-1-5-21-A-B-C-RID`, a
//!    local or domain account or group, with `RID` of 1000 or more. Everything
//!    else is refused as broad or well known: Everyone (`S-1-1-0`), Users
//!    (`S-1-5-32-545`), Authenticated Users (`S-1-5-11`), Interactive
//!    (`S-1-5-4`), Guests (`S-1-5-32-546`), Anonymous (`S-1-5-7`), every other
//!    `BUILTIN` alias (`S-1-5-32-*`), every capability and AppContainer SID
//!    (`S-1-15-*`), and every other well-known or service SID.
//! 4. A name or SID that the system resolves must belong to the local machine
//!    (its domain is the computer name). A resolved domain account or group is
//!    refused. A SID the system cannot resolve, such as the account of a
//!    removed sandbox user, is accepted on the user's explicit say-so, because
//!    it names no one who can sign in.
//!
//! Refusal reasons from the trust policy name the offending account and SID
//! and say to add it to [`VARIABLE`].

/// The per-user environment variable that holds the list.
pub const VARIABLE: &str = "CLEANCODESHIT_TRUSTED_ACCOUNTS";

/// The most entries read from the list.
pub const MAX_ENTRIES: usize = 32;

/// The longest entry read, in characters.
pub const MAX_ENTRY_CHARS: usize = 256;

/// The RID from which local and domain accounts and groups are created.
const FIRST_ACCOUNT_RID: u64 = 1000;

/// One entry of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A well-formed SID string, as written.
    Sid(String),
    /// An account or group name for the system to resolve.
    Name(String),
}

/// Splits the variable's value into entries, by rule 1 and 2. A malformed SID
/// string is dropped, because it cannot name anyone.
pub fn parse_entries(raw: &str) -> Vec<Entry> {
    raw.split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .take(MAX_ENTRIES)
        .filter(|entry| entry.chars().count() <= MAX_ENTRY_CHARS)
        .filter_map(|entry| {
            if entry.len() >= 2 && entry[..2].eq_ignore_ascii_case("S-") {
                parse_sid(entry).map(|_| Entry::Sid(entry.to_ascii_uppercase()))
            } else {
                Some(Entry::Name(entry.to_owned()))
            }
        })
        .collect()
}

/// The numeric parts of a SID string, authority first, or `None` when it is
/// not `S-1-<authority>-<sub-authority>...` with numbers only.
fn parse_sid(text: &str) -> Option<Vec<u64>> {
    let mut parts = text.split('-');
    if !parts.next()?.eq_ignore_ascii_case("S") || parts.next()? != "1" {
        return None;
    }
    let numbers: Vec<u64> = parts
        .map(|part| {
            (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| part.parse::<u64>().ok())
                .flatten()
        })
        .collect::<Option<_>>()?;
    // An authority and at least one sub-authority.
    (numbers.len() >= 2).then_some(numbers)
}

/// Why a SID cannot be trusted by this list, or `None` when rule 3 accepts it.
/// A SID string that is not well formed is also refused.
pub fn refusal(sid: &str) -> Option<&'static str> {
    let Some(parts) = parse_sid(sid) else {
        return Some("it is not a valid SID");
    };
    let (authority, subs) = (parts[0], &parts[1..]);
    match (authority, subs) {
        (1, [0]) => return Some("Everyone is too broad to trust"),
        (5, [11]) => return Some("Authenticated Users is too broad to trust"),
        (5, [4]) => return Some("Interactive is too broad to trust"),
        (5, [7]) => return Some("Anonymous is too broad to trust"),
        (5, [32, 545]) => return Some("Users is too broad to trust"),
        (5, [32, 546]) => return Some("Guests is too broad to trust"),
        (5, [32, _]) => return Some("a BUILTIN group is too broad to trust"),
        (15, _) => return Some("a capability or AppContainer SID is not an account"),
        _ => {}
    }
    match (authority, subs) {
        (5, [21, _, _, _, rid]) if *rid >= FIRST_ACCOUNT_RID => None,
        (5, [21, _, _, _, _]) => Some("a well-known account or group is too broad to trust"),
        _ => Some("only a local account or group SID (S-1-5-21-...) can be trusted"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_split_trimmed_and_capped() {
        assert_eq!(
            parse_entries(" PC\\Sandbox ; ;S-1-5-21-1-2-3-1001;;"),
            vec![
                Entry::Name("PC\\Sandbox".to_owned()),
                Entry::Sid("S-1-5-21-1-2-3-1001".to_owned()),
            ]
        );
        assert!(parse_entries("").is_empty());
        assert!(parse_entries(" ; ;; ").is_empty());
        // SID strings are matched without regard to case and normalized.
        assert_eq!(
            parse_entries("s-1-5-21-1-2-3-1001"),
            vec![Entry::Sid("S-1-5-21-1-2-3-1001".to_owned())]
        );
        // A malformed SID names no one, so it is dropped.
        assert!(parse_entries("S-1-5-21-x-2-3-1001;S-2-5-21-1;S-1;S-").is_empty());

        let many = (0..MAX_ENTRIES + 10)
            .map(|index| format!("Name{index}"))
            .collect::<Vec<_>>()
            .join(";");
        assert_eq!(parse_entries(&many).len(), MAX_ENTRIES);
        let long = "x".repeat(MAX_ENTRY_CHARS + 1);
        assert!(parse_entries(&long).is_empty());
    }

    #[test]
    fn local_account_and_group_sids_are_accepted() {
        for sid in [
            "S-1-5-21-3634899114-1942586298-3026011395-1001",
            "S-1-5-21-1-2-3-1000",
            "S-1-5-21-1-2-3-2147483647",
        ] {
            assert_eq!(refusal(sid), None, "{sid}");
        }
    }

    #[test]
    fn broad_and_well_known_principals_are_refused() {
        for (sid, fragment) in [
            ("S-1-1-0", "Everyone"),
            ("S-1-5-11", "Authenticated Users"),
            ("S-1-5-4", "Interactive"),
            ("S-1-5-7", "Anonymous"),
            ("S-1-5-32-545", "Users"),
            ("S-1-5-32-546", "Guests"),
            ("S-1-5-32-547", "BUILTIN"),
            ("S-1-5-32-544", "BUILTIN"),
            ("S-1-15-2-1", "AppContainer"),
            ("S-1-15-3-1024-1-2-3-4-5-6-7", "AppContainer"),
            ("S-1-5-18", "S-1-5-21"),
            ("S-1-5-80-1-2-3-4-5", "S-1-5-21"),
            ("S-1-5-21-1-2-3-513", "well-known"),
            ("S-1-5-21-1-2-3-501", "well-known"),
            ("S-1-5-21-1-2-3-999", "well-known"),
            ("S-1-3-4", "S-1-5-21"),
            ("not a sid", "valid SID"),
        ] {
            let reason = refusal(sid).unwrap_or_else(|| panic!("{sid} was accepted"));
            assert!(reason.contains(fragment), "{sid}: {reason}");
        }
    }
}
