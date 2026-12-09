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
//! 4. Local accounts and local groups only. The SID must carry this
//!    computer's own account-domain prefix `S-1-5-21-A-B-C`, read from the
//!    local security policy (`LsaQueryInformationPolicy`,
//!    `PolicyAccountDomainInformation`), and a name the system resolves must
//!    belong to the computer (its domain is the computer name). A domain
//!    account or group, an account of another computer, and a SID with a
//!    prefix that is not this computer's are refused, whether or not the SID
//!    resolves. A SID that has this computer's prefix but no longer resolves,
//!    such as the account of a removed sandbox user, is accepted on the user's
//!    explicit say-so, because it names no one who can sign in. When the
//!    computer's prefix cannot be read, no `S-1-5-21` SID is trusted.
//!
//! Refusal reasons from the trust policy name the offending account and SID
//! and, for an account that can be trusted, give the exact PowerShell line to
//! set [`VARIABLE`] (see [`powershell_line`]). For one that cannot, they say
//! why.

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

/// The account-domain prefix `S-1-5-21-A-B-C` of a SID string, in upper case,
/// or `None` for a SID that is not under `S-1-5-21`. The machine's own prefix
/// is what the local account database hands out RIDs under.
pub fn account_domain_prefix(sid: &str) -> Option<String> {
    let parts = parse_sid(sid)?;
    match parts.as_slice() {
        [5, 21, a, b, c, ..] => Some(format!("S-1-5-21-{a}-{b}-{c}")),
        _ => None,
    }
}

/// Whether `sid` carries exactly `machine_prefix`, the account-domain prefix
/// of this computer. A prefix that does not match is a domain account, an
/// account of another computer, or a made-up one, and none of those is local.
pub fn belongs_to_machine(sid: &str, machine_prefix: &str) -> bool {
    account_domain_prefix(sid).is_some_and(|prefix| prefix == machine_prefix)
}

/// The PowerShell line that sets the per-user list to `existing` (the current
/// value, if any) plus `sid`, ready to paste. A single quote in the value is
/// doubled, the way PowerShell wants it inside a single-quoted string.
pub fn powershell_line(existing: Option<&str>, sid: &str) -> String {
    let mut value = existing
        .map(|current| current.trim().trim_end_matches(';').to_owned())
        .unwrap_or_default();
    if !parse_entries(&value)
        .iter()
        .any(|entry| matches!(entry, Entry::Sid(listed) if listed.eq_ignore_ascii_case(sid)))
    {
        if !value.is_empty() {
            value.push(';');
        }
        value.push_str(sid);
    }
    format!(
        "[Environment]::SetEnvironmentVariable('{VARIABLE}', '{}', 'User')",
        value.replace('\'', "''")
    )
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
    fn only_a_sid_with_the_machine_prefix_belongs_to_the_machine() {
        let machine = "S-1-5-21-3634899114-1942586298-3026011395";
        assert_eq!(
            account_domain_prefix("S-1-5-21-3634899114-1942586298-3026011395-1001").as_deref(),
            Some(machine)
        );
        assert_eq!(account_domain_prefix("S-1-5-32-544"), None);
        assert_eq!(account_domain_prefix("S-1-5-21-1-2"), None);
        assert!(belongs_to_machine(
            "S-1-5-21-3634899114-1942586298-3026011395-1001",
            machine
        ));
        // A made-up prefix, a prefix that differs in one part, and a prefix
        // that only starts the same way are all foreign.
        for foreign in [
            "S-1-5-21-111-222-333-4242",
            "S-1-5-21-3634899114-1942586298-3026011396-1001",
            "S-1-5-21-3634899114-1942586298-30260113950-1001",
        ] {
            assert!(!belongs_to_machine(foreign, machine), "{foreign}");
        }
    }

    #[test]
    fn the_powershell_line_keeps_the_list_and_never_repeats_a_sid() {
        let sid = "S-1-5-21-1-2-3-1001";
        let set = |value: &str| {
            format!(
                "[Environment]::SetEnvironmentVariable('CLEANCODESHIT_TRUSTED_ACCOUNTS', '{value}', 'User')"
            )
        };
        assert_eq!(powershell_line(None, sid), set(sid));
        assert_eq!(powershell_line(Some("  "), sid), set(sid));
        assert_eq!(
            powershell_line(Some("PC\\Group;"), sid),
            set(&format!("PC\\Group;{sid}"))
        );
        assert_eq!(powershell_line(Some(sid), sid), set(sid));
        assert_eq!(
            powershell_line(Some("O'Brien"), sid),
            set(&format!("O''Brien;{sid}"))
        );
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
