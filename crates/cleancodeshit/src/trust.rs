//! The opt-in trust list.
//!
//! The access checks on the folders the run log relies on trust this account,
//! SYSTEM, Administrators and TrustedInstaller, and nobody else. On a machine
//! whose profile grants write access to another account, for example the group
//! an agent sandbox runs under, the checks refuse. The owner of the machine can
//! say that such a local account or group is theirs, and it is then treated
//! like the current account in every chain and access check.
//!
//! The list is strict by default (empty) and comes only from what the person
//! sets: the per-user environment variable `CLEANCODESHIT_TRUSTED_ACCOUNTS` and
//! the repeatable `--trust-account` flag, and the installer's `-TrustAccount`.
//! Each entry is an account name such as `MACHINE\CodexSandboxUsers` or a SID
//! string. The rules below are the same in the installer (`install.ps1`,
//! `Resolve-TrustList`) and in the tool trust of `ccs-core`. Keep them in step.
//!
//! The rules, in the order they apply to one entry:
//!
//! 1. A value is split on `;`. Blanks are dropped, spaces around an entry are
//!    trimmed, and a repeat (ignoring case) is kept once.
//! 2. An entry that starts with `S-1-` is a SID string. Anything else is a name
//!    and is looked up on this computer.
//! 3. Refused, by SID: Everyone `S-1-1-0`, Users `S-1-5-32-545`, Authenticated
//!    Users `S-1-5-11`, Interactive `S-1-5-4`, Guests `S-1-5-32-546`, Anonymous
//!    `S-1-5-7`, anything `S-1-15-*` (an app capability), and every other
//!    well-known or built-in principal.
//! 4. Only a local account or group of this computer is accepted:
//!    `S-1-5-21-<a>-<b>-<c>-<rid>` with `<a>-<b>-<c>` the machine's own account
//!    domain and `<rid>` of 1000 or more. A domain account or group, and the
//!    well-known local ones below 1000, are refused. A SID that no account has
//!    a name for (a deleted sandbox account) is fine when it is local.
//!
//! On a domain controller the whole list is refused: there the machine
//! domain is the directory's, so a domain group can match it and look local.
//!
//! A bad entry stops the run before anything is cleaned, with a message that
//! names it. Nothing here decides which accounts are good; it only refuses the
//! ones that are plainly too broad to be "yours".

/// The per-user environment variable that holds the list.
pub const ENV_VAR: &str = "CLEANCODESHIT_TRUSTED_ACCOUNTS";

/// The flag that adds one entry. It can be repeated.
#[cfg(any(windows, test))]
pub const FLAG: &str = "--trust-account";

/// The principals that are broad enough to include accounts nobody controls.
#[cfg(any(windows, test))]
const BROAD: &[(&str, &str)] = &[
    ("S-1-1-0", "Everyone"),
    ("S-1-5-32-545", "Users"),
    ("S-1-5-11", "Authenticated Users"),
    ("S-1-5-4", "Interactive"),
    ("S-1-5-32-546", "Guests"),
    ("S-1-5-7", "Anonymous"),
];

/// Why a list could not be used. The text names the entry and has no program
/// name prefix.
#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
pub struct TrustError(pub String);

/// One account that is trusted: its SID, and its name when it has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trusted {
    pub sid: String,
    pub name: Option<String>,
}

impl Trusted {
    /// `NAME (SID)`, or the SID alone for an account without a name.
    pub fn describe(&self) -> String {
        describe(&self.sid, self.name.as_deref())
    }
}

/// `NAME (SID)`, or the SID alone.
pub fn describe(sid: &str, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("{name} ({sid})"),
        None => sid.to_owned(),
    }
}

/// What this computer knows about accounts. The Windows implementation asks
/// Windows. Tests supply a fixed one.
#[cfg(any(windows, test))]
pub trait Directory {
    /// The SID of the account or group with this name, as text.
    fn sid_of(&self, name: &str) -> Result<String, String>;
    /// The name of the account with this SID, when it has one.
    fn name_of(&self, sid: &str) -> Option<String>;
    /// `S-1-5-21-<a>-<b>-<c>`: the account domain of this computer, which every
    /// local account's SID starts with.
    fn machine_domain(&self) -> Option<String>;
    /// The kind of this Windows installation, as Windows reports it: 2 is a
    /// domain controller, 1 a workstation and 3 a server. Zero when it could
    /// not be read. On a domain controller the machine domain above is the
    /// directory's, so a domain group can look like a local one.
    fn product_type(&self) -> u32 {
        0
    }
}

/// Every entry the person gave: the value of the environment variable first,
/// then each flag value in order. See rule 1.
pub fn entries(env: Option<&str>, flags: &[String]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let values = env.into_iter().chain(flags.iter().map(String::as_str));
    for value in values {
        for part in value.split(';') {
            let part = part.trim();
            if part.is_empty() || found.iter().any(|seen| seen.eq_ignore_ascii_case(part)) {
                continue;
            }
            found.push(part.to_owned());
        }
    }
    found
}

#[cfg(any(windows, test))]
fn looks_like_sid(entry: &str) -> bool {
    entry
        .get(..4)
        .is_some_and(|start| start.eq_ignore_ascii_case("S-1-"))
}

/// A SID string made of `S-1-` and decimal numbers, in upper case. `None` for
/// anything else.
#[cfg(any(windows, test))]
fn normalized_sid(text: &str) -> Option<String> {
    let upper = text.trim().to_ascii_uppercase();
    let rest = upper.strip_prefix("S-1-")?;
    let valid = !rest.is_empty()
        && rest.split('-').all(|part| {
            !part.is_empty() && part.len() <= 10 && part.bytes().all(|byte| byte.is_ascii_digit())
        });
    valid.then_some(upper)
}

/// Why a SID cannot be trusted, or `None` when it can. `machine` is the
/// computer's account domain, `S-1-5-21-<a>-<b>-<c>`. See rules 3 and 4.
#[cfg(any(windows, test))]
pub fn refusal(sid: &str, machine: Option<&str>) -> Option<String> {
    let Some(sid) = normalized_sid(sid) else {
        return Some("it is not a valid SID".to_owned());
    };
    if let Some((_, name)) = BROAD.iter().find(|(text, _)| *text == sid) {
        return Some(format!(
            "{name} is a broad group that includes accounts you do not control"
        ));
    }
    if sid.starts_with("S-1-15-") {
        return Some("it is an app capability SID".to_owned());
    }
    let Some(rest) = sid.strip_prefix("S-1-5-21-") else {
        return Some(
            "only a local account or group of this computer can be trusted, not a well-known or built-in principal"
                .to_owned(),
        );
    };
    let parts: Vec<&str> = rest.split('-').collect();
    let [first, second, third, rid] = parts.as_slice() else {
        return Some("it is not the SID of an account or group".to_owned());
    };
    let Ok(rid) = rid.parse::<u32>() else {
        return Some("it is not a valid SID".to_owned());
    };
    if rid < 1000 {
        return Some("it is a well-known account or group, not one you made".to_owned());
    }
    match machine {
        Some(machine) if machine.eq_ignore_ascii_case(&format!("S-1-5-21-{first}-{second}-{third}")) => None,
        Some(_) => Some(
            "it is not a local account or group of this computer (a domain account or group cannot be trusted)"
                .to_owned(),
        ),
        None => Some(
            "this computer's own account domain could not be read, so a local account cannot be told from a domain one"
                .to_owned(),
        ),
    }
}

/// Turn the entries into the accounts they name, refusing the whole list when
/// one cannot be trusted. The result holds each SID once.
#[cfg(any(windows, test))]
pub fn resolve(entries: &[String], directory: &dyn Directory) -> Result<Vec<Trusted>, TrustError> {
    // VER_NT_DOMAIN_CONTROLLER. On a domain controller NetUserModalsGet reads
    // the directory, so its groups can match the machine prefix and look
    // local. Refuse the whole list there; the strict checks still apply to a
    // run that trusts nobody.
    if !entries.is_empty() && directory.product_type() == 2 {
        return Err(TrustError(
            "trusting extra accounts is not supported on a domain controller".to_owned(),
        ));
    }
    let machine = directory.machine_domain();
    let mut accounts: Vec<Trusted> = Vec::new();
    for entry in entries {
        let sid = if looks_like_sid(entry) {
            normalized_sid(entry).ok_or_else(|| {
                TrustError(format!("cannot trust '{entry}': it is not a valid SID"))
            })?
        } else {
            directory.sid_of(entry).map_err(|why| {
                TrustError(format!(
                    "cannot trust '{entry}': {why}. Name a local account or group of this computer, or give its SID"
                ))
            })?
        };
        let sid = normalized_sid(&sid).ok_or_else(|| {
            TrustError(format!(
                "cannot trust '{entry}': Windows gave an unusable SID"
            ))
        })?;
        if let Some(reason) = refusal(&sid, machine.as_deref()) {
            return Err(TrustError(format!(
                "cannot trust '{entry}' ({sid}): {reason}"
            )));
        }
        if accounts.iter().any(|account| account.sid == sid) {
            continue;
        }
        let name = directory.name_of(&sid);
        accounts.push(Trusted { sid, name });
    }
    Ok(accounts)
}

/// The line printed whenever a list is in use.
pub fn announcement(accounts: &[Trusted]) -> String {
    let list: Vec<String> = accounts.iter().map(Trusted::describe).collect();
    format!("Trusting local accounts: {}", list.join(", "))
}

/// What a refusal says after it names an account that holds rights it should
/// not: how to trust that account, or why it cannot be trusted.
#[cfg(any(windows, test))]
pub fn advice(sid: &str, name: Option<&str>, machine: Option<&str>) -> String {
    if let Some(reason) = refusal(sid, machine) {
        return format!(
            "That account cannot be trusted ({reason}). Remove its access to the folder instead."
        );
    }
    let who = name.unwrap_or(sid).replace('\'', "''");
    format!(
        "If that account is yours, trust it. In PowerShell run \
[Environment]::SetEnvironmentVariable('{ENV_VAR}', '{who}', 'User') \
(separate several accounts with semicolons) and open a new terminal, or pass {FLAG} '{who}'."
    )
}

#[cfg(test)]
mod tests;
