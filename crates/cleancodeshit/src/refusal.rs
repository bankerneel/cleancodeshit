//! Plain messages for the core's refusals.
//!
//! The core words its errors for a log. These turn the known ones into a
//! sentence a person can act on. Every cleanup refusal happens before the
//! first item is touched, so each of those says nothing was removed.

use crate::ui::sanitize;

const MAX_MESSAGE_CHARS: usize = 300;

/// Why a scan could not start or finish.
pub fn for_scan(prog: &str, message: &str) -> String {
    if message.contains("elevated") {
        return elevated(prog);
    }
    format!("The scan was refused: {}.", bounded(message))
}

/// Why a cleanup was refused. The core only refuses before it touches anything.
pub fn for_clean(prog: &str, message: &str) -> String {
    if message.contains("too old") {
        stale(prog)
    } else if message.contains("elevated") {
        elevated(prog)
    } else if message.contains("unavailable in this build") {
        "Cleaning is not available on this system in this build. Nothing was removed.".to_owned()
    } else if message.contains("danger items need the typed word yes")
        || message.contains("not exactly yes")
    {
        "Danger items need the word yes typed exactly. Nothing was removed.".to_owned()
    } else if message.contains("needs confirmation") {
        "The cleanup needs your confirmation first. Nothing was removed.".to_owned()
    } else if message.contains("absent from this scan") || message.contains("scan again") {
        format!(
            "The scan no longer matches this selection. Run {prog} again to scan again. Nothing was removed."
        )
    } else {
        format!(
            "The cleanup was refused: {}. Nothing was removed.",
            bounded(message)
        )
    }
}

pub fn stale(prog: &str) -> String {
    format!(
        "The scan is more than 30 minutes old, so it cannot authorize cleanup. Run {prog} again to scan again. Nothing was removed."
    )
}

pub fn busy(prog: &str) -> String {
    format!(
        "Another cleanup is already running for this Windows account, in another terminal or in the desktop app. Wait for it to finish, then run {prog} again. Nothing was removed."
    )
}

pub fn elevated(prog: &str) -> String {
    format!(
        "{prog} will not run as administrator. Open a normal, non-elevated terminal and run it again. It only cleans the profile of the user running it, and it never asks for administrator rights."
    )
}

/// Windows refused the Ctrl+C handler, so a removal could not be stopped in a
/// controlled way. A dry run and the list still work.
pub fn no_ctrl_handler(prog: &str) -> String {
    format!(
        "{prog} could not set up Ctrl+C handling on this console, so it will not remove anything. Nothing was removed. Run {prog} --dry-run or {prog} --list to look without changing anything, or try a different terminal."
    )
}

/// The refusal for every run that would clean on a system without a verified
/// Rust cleaner. It points to the Bash cleaner, which stays the shipped tool.
pub fn unsupported_system(prog: &str) -> String {
    format!(
        "{prog} cleans on Windows only in this preview. On macOS and Linux use the Bash cleaner, which stays the shipped tool there: see https://cleancodeshit.app/ or run: brew install bankerneel/tap/cleancodeshit"
    )
}

fn bounded(message: &str) -> String {
    sanitize(&message.chars().take(MAX_MESSAGE_CHARS).collect::<String>())
        .trim_end_matches('.')
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_refusals_become_sentences_that_say_nothing_was_removed() {
        for (core, expected) in [
            (
                "the scan is too old to authorize cleanup; scan again",
                "more than 30 minutes old",
            ),
            ("item absent from this scan: bun", "no longer matches"),
            (
                "danger items need the typed word yes; nothing was cleaned",
                "word yes typed exactly",
            ),
            (
                "the typed answer was not exactly yes; nothing was cleaned",
                "word yes typed exactly",
            ),
            ("live cleanup needs confirmation", "needs your confirmation"),
            (
                "live cleanup is unavailable in this build",
                "not available on this system",
            ),
        ] {
            let text = for_clean("ccsh", core);
            assert!(text.contains(expected), "{core} -> {text}");
            assert!(text.contains("Nothing was removed"), "{text}");
        }
        assert!(for_clean("ccsh", "scan again").contains("Run ccsh again"));
    }

    #[test]
    fn an_unknown_refusal_is_bounded_and_cannot_carry_controls() {
        let text = for_clean("p", &format!("odd\x1b[31m{}", "x".repeat(1000)));
        assert!(!text.contains('\x1b'));
        assert!(text.chars().count() < 400, "{}", text.chars().count());
        assert!(text.starts_with("The cleanup was refused: odd?[31m"));
    }

    #[test]
    fn an_elevated_token_gets_one_clear_instruction() {
        let core = "elevated Windows tokens cannot access the filesystem adapter";
        for text in [for_scan("ccsh", core), for_clean("ccsh", core)] {
            assert!(
                text.starts_with("ccsh will not run as administrator."),
                "{text}"
            );
            assert!(text.contains("non-elevated terminal"));
        }
        assert!(for_scan("p", "no profile").starts_with("The scan was refused: no profile"));
    }

    #[test]
    fn stale_busy_and_unsupported_name_the_program_and_the_next_step() {
        assert!(stale("ccsh").contains("Run ccsh again"));
        assert!(busy("ccsh").contains("desktop app"));
        assert!(busy("ccsh").contains("Nothing was removed"));
        let message = unsupported_system("ccsh");
        assert!(message.contains("Bash cleaner"));
        assert!(message.contains("brew install bankerneel/tap/cleancodeshit"));
    }

    #[test]
    fn a_refused_ctrl_c_handler_says_nothing_was_removed_and_what_still_works() {
        let text = no_ctrl_handler("ccsh");
        assert!(text.contains("Nothing was removed"), "{text}");
        assert!(text.contains("ccsh --dry-run"), "{text}");
        assert!(text.contains("ccsh --list"), "{text}");
    }
}
