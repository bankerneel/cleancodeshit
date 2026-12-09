use super::*;

const MACHINE: &str = "S-1-5-21-111-222-333";
const SANDBOX: &str = "S-1-5-21-111-222-333-1007";

struct Fake {
    machine: Option<&'static str>,
    product_type: u32,
}

impl Directory for Fake {
    fn sid_of(&self, name: &str) -> Result<String, String> {
        match name.to_ascii_lowercase().as_str() {
            "box\\codexsandboxusers" | "codexsandboxusers" => Ok(SANDBOX.to_owned()),
            "everyone" => Ok("S-1-1-0".to_owned()),
            "users" | "builtin\\users" => Ok("S-1-5-32-545".to_owned()),
            "corp\\engineers" => Ok("S-1-5-21-900-800-700-2345".to_owned()),
            "box\\administrator" => Ok("S-1-5-21-111-222-333-500".to_owned()),
            _ => Err("no account has that name".to_owned()),
        }
    }

    fn name_of(&self, sid: &str) -> Option<String> {
        (sid == SANDBOX).then(|| "BOX\\CodexSandboxUsers".to_owned())
    }

    fn machine_domain(&self) -> Option<String> {
        self.machine.map(str::to_owned)
    }

    fn product_type(&self) -> u32 {
        self.product_type
    }
}

fn directory() -> Fake {
    Fake {
        machine: Some(MACHINE),
        product_type: 1,
    }
}

fn list(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn failure(items: &[&str]) -> String {
    match resolve(&list(items), &directory()) {
        Err(TrustError(message)) => message,
        Ok(accounts) => panic!("expected a refusal, got {accounts:?}"),
    }
}

#[test]
fn values_are_split_trimmed_and_deduplicated() {
    let found = entries(
        Some(" BOX\\A ; ;S-1-5-21-1-2-3-1000;box\\a;"),
        &list(&["BOX\\B;BOX\\A", "  ", "s-1-5-21-1-2-3-1000"]),
    );
    assert_eq!(found, ["BOX\\A", "S-1-5-21-1-2-3-1000", "BOX\\B"]);
    assert!(entries(None, &[]).is_empty());
    assert!(entries(Some(" ; ;"), &[]).is_empty());
}

#[test]
fn a_local_account_by_name_or_by_sid_is_accepted() {
    let by_name = resolve(&list(&["BOX\\CodexSandboxUsers"]), &directory()).unwrap();
    assert_eq!(by_name.len(), 1);
    assert_eq!(by_name[0].sid, SANDBOX);
    assert_eq!(by_name[0].name.as_deref(), Some("BOX\\CodexSandboxUsers"));
    assert_eq!(
        by_name[0].describe(),
        format!("BOX\\CodexSandboxUsers ({SANDBOX})")
    );
    // A SID that no account has a name for is fine when it is local.
    let unnamed = resolve(&list(&["s-1-5-21-111-222-333-1999"]), &directory()).unwrap();
    assert_eq!(unnamed[0].sid, "S-1-5-21-111-222-333-1999");
    assert_eq!(unnamed[0].name, None);
    assert_eq!(unnamed[0].describe(), "S-1-5-21-111-222-333-1999");
    // The same account under its name and its SID is kept once.
    let twice = resolve(&list(&["codexsandboxusers", SANDBOX]), &directory()).unwrap();
    assert_eq!(twice.len(), 1);
}

#[test]
fn every_broad_or_well_known_principal_is_refused() {
    for (sid, name) in [
        ("S-1-1-0", "Everyone"),
        ("S-1-5-32-545", "Users"),
        ("S-1-5-11", "Authenticated Users"),
        ("S-1-5-4", "Interactive"),
        ("S-1-5-32-546", "Guests"),
        ("S-1-5-7", "Anonymous"),
    ] {
        let message = failure(&[sid]);
        assert!(message.contains(name), "{message}");
        assert!(message.contains(sid), "{message}");
    }
    // By name too.
    assert!(failure(&["Everyone"]).contains("Everyone"));
    assert!(failure(&["BUILTIN\\Users"]).contains("Users"));
    // Other well-known principals are not local accounts.
    for sid in [
        "S-1-5-18",
        "S-1-5-32-544",
        "S-1-5-2",
        "S-1-2-0",
        "S-1-5-5-0-1234",
    ] {
        assert!(
            failure(&[sid]).contains("only a local account or group"),
            "{sid}"
        );
    }
}

#[test]
fn a_capability_sid_a_domain_group_and_a_wellknown_local_rid_are_refused() {
    assert!(failure(&["S-1-15-3-1024-1065365936-1281604716"]).contains("capability"));
    assert!(failure(&["S-1-15-2-1"]).contains("capability"));
    let domain = failure(&["CORP\\Engineers"]);
    assert!(
        domain.contains("not a local account or group of this computer"),
        "{domain}"
    );
    assert!(failure(&["S-1-5-21-900-800-700-1105"]).contains("not a local account"));
    // Even the machine's own Administrator account is a well-known one.
    assert!(failure(&["BOX\\Administrator"]).contains("well-known"));
    assert!(failure(&["S-1-5-21-111-222-333-513"]).contains("well-known"));
    // The domain itself is not an account.
    assert!(failure(&["S-1-5-21-111-222-333"]).contains("not the SID of an account"));
}

#[test]
fn without_a_known_machine_domain_no_local_account_can_be_told_from_a_domain_one() {
    let unknown = Fake {
        machine: None,
        product_type: 1,
    };
    let refused = resolve(&list(&[SANDBOX]), &unknown).unwrap_err();
    assert!(refused.0.contains("could not be read"), "{}", refused.0);
}

#[test]
fn a_domain_controller_refuses_the_whole_trust_list() {
    // Product type 2 is a domain controller: there the machine domain is the
    // directory's, so even a SID with the machine prefix can be a domain one.
    let controller = Fake {
        machine: Some(MACHINE),
        product_type: 2,
    };
    let refused = resolve(&list(&[SANDBOX]), &controller).unwrap_err();
    assert!(
        refused
            .0
            .contains("trusting extra accounts is not supported on a domain controller"),
        "{}",
        refused.0
    );
    // Trusting nobody is still fine there: the strict checks apply as usual.
    assert!(resolve(&[], &controller).unwrap().is_empty());
    // A workstation (1) and a member server (3) are not domain controllers.
    for product_type in [1, 3] {
        let other = Fake {
            machine: Some(MACHINE),
            product_type,
        };
        assert_eq!(resolve(&list(&[SANDBOX]), &other).unwrap().len(), 1);
    }
}

#[test]
fn bad_entries_name_themselves_and_stop_the_whole_list() {
    assert!(failure(&["nobody"]).contains("'nobody'"));
    assert!(failure(&["nobody"]).contains("no account has that name"));
    assert!(failure(&["S-1-oops"]).contains("not a valid SID"));
    assert!(failure(&["S-1-5-21-111-222-333-99999999999"]).contains("not a valid SID"));
    // One good entry does not rescue a bad one.
    let message = failure(&["BOX\\CodexSandboxUsers", "Everyone"]);
    assert!(message.contains("Everyone"), "{message}");
}

#[test]
fn the_announcement_names_every_trusted_account() {
    let accounts = resolve(
        &list(&["BOX\\CodexSandboxUsers", "S-1-5-21-111-222-333-1999"]),
        &directory(),
    )
    .unwrap();
    let line = announcement(&accounts);
    assert!(line.starts_with("Trusting local accounts: "), "{line}");
    assert!(line.contains("BOX\\CodexSandboxUsers (S-1-5-21-111-222-333-1007)"));
    assert!(line.contains("S-1-5-21-111-222-333-1999"));
}

#[test]
fn advice_says_exactly_how_to_trust_an_account_that_can_be_trusted() {
    let text = advice(SANDBOX, Some("BOX\\CodexSandboxUsers"), Some(MACHINE));
    assert!(text.contains("CLEANCODESHIT_TRUSTED_ACCOUNTS"), "{text}");
    assert!(
        text.contains(
            "[Environment]::SetEnvironmentVariable('CLEANCODESHIT_TRUSTED_ACCOUNTS', 'BOX\\CodexSandboxUsers', 'User')"
        ),
        "{text}"
    );
    assert!(
        text.contains("--trust-account 'BOX\\CodexSandboxUsers'"),
        "{text}"
    );
    // An account without a name is trusted by its SID.
    let unnamed = advice("S-1-5-21-111-222-333-1999", None, Some(MACHINE));
    assert!(unnamed.contains("'S-1-5-21-111-222-333-1999'"), "{unnamed}");
    // A quote in a name is doubled for PowerShell.
    let quoted = advice(SANDBOX, Some("BOX\\O'Brien"), Some(MACHINE));
    assert!(quoted.contains("'BOX\\O''Brien'"), "{quoted}");
}

#[test]
fn advice_for_a_broad_group_says_to_remove_its_access_instead() {
    let text = advice("S-1-1-0", Some("Everyone"), Some(MACHINE));
    assert!(text.contains("cannot be trusted"), "{text}");
    assert!(text.contains("Remove its access"), "{text}");
    assert!(!text.contains("--trust-account"), "{text}");
}
