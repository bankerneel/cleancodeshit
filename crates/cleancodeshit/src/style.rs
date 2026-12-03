//! Brand colours and glyphs, in truecolor, 256-colour and basic ANSI modes.
//!
//! The palette is the website's: `#F3F5F8` for standard text, `#FFC83D` for
//! emphasis, `#8E919B` for dim text and `#E5383B` for danger. With colour off
//! every colour string is empty, so rendering code never branches on it.

use ccs_core::Risk;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorLevel {
    Off,
    Basic,
    Ansi256,
    TrueColor,
}

/// The facts colour detection needs. Tests build these by hand.
pub struct Detect<'a> {
    pub no_color_flag: bool,
    pub stdout_is_terminal: bool,
    /// False when the console refused virtual terminal processing.
    pub vt_enabled: bool,
    pub var: &'a dyn Fn(&str) -> Option<String>,
    /// A real Windows console, which supports 24-bit colour once VT is on.
    pub native_console: bool,
}

pub fn detect_color(detect: &Detect<'_>) -> ColorLevel {
    let var = |name: &str| (detect.var)(name).filter(|value| !value.is_empty());
    if detect.no_color_flag
        || var("NO_COLOR").is_some()
        || !detect.stdout_is_terminal
        || !detect.vt_enabled
        || var("TERM").as_deref() == Some("dumb")
    {
        return ColorLevel::Off;
    }
    if matches!(var("COLORTERM").as_deref(), Some("truecolor" | "24bit")) || detect.native_console {
        return ColorLevel::TrueColor;
    }
    if var("TERM").is_some_and(|term| term.contains("256color")) {
        return ColorLevel::Ansi256;
    }
    ColorLevel::Basic
}

/// Whether to draw ASCII symbols only. `CLEANCODESHIT_ASCII=1` forces it and
/// `=0` forces Unicode. Otherwise a Windows console that is not a known
/// Unicode-capable terminal gets ASCII, because the classic console fonts
/// lack the box, block and braille glyphs.
pub fn detect_ascii(flag: bool, var: &dyn Fn(&str) -> Option<String>) -> bool {
    if flag {
        return true;
    }
    match var("CLEANCODESHIT_ASCII").as_deref() {
        Some("1") => return true,
        Some("0") => return false,
        _ => {}
    }
    if var("TERM").as_deref() == Some("dumb") {
        return true;
    }
    cfg!(windows)
        && ["WT_SESSION", "TERM_PROGRAM", "COLORTERM", "ConEmuANSI"]
            .iter()
            .all(|name| var(name).is_none_or(|value| value.is_empty()))
}

#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub level: ColorLevel,
    pub ascii: bool,
}

impl Style {
    /// No colour and ASCII symbols: what a pipe or a test gets.
    #[cfg(test)]
    pub fn plain() -> Self {
        Self {
            level: ColorLevel::Off,
            ascii: true,
        }
    }

    pub fn color(self) -> bool {
        self.level != ColorLevel::Off
    }

    fn pick(
        self,
        truecolor: &'static str,
        ansi256: &'static str,
        basic: &'static str,
    ) -> &'static str {
        match self.level {
            ColorLevel::Off => "",
            ColorLevel::TrueColor => truecolor,
            ColorLevel::Ansi256 => ansi256,
            ColorLevel::Basic => basic,
        }
    }

    pub fn reset(self) -> &'static str {
        self.pick("\x1b[0m", "\x1b[0m", "\x1b[0m")
    }

    pub fn bold(self) -> &'static str {
        self.pick("\x1b[1m", "\x1b[1m", "\x1b[1m")
    }

    pub fn porcelain(self) -> &'static str {
        self.pick("\x1b[38;2;243;245;248m", "\x1b[38;5;255m", "\x1b[37m")
    }

    pub fn yellow(self) -> &'static str {
        self.pick("\x1b[38;2;255;200;61m", "\x1b[38;5;221m", "\x1b[33m")
    }

    pub fn dim(self) -> &'static str {
        self.pick("\x1b[38;2;142;145;155m", "\x1b[38;5;245m", "\x1b[2;37m")
    }

    pub fn red(self) -> &'static str {
        self.pick("\x1b[38;2;229;56;59m", "\x1b[38;5;167m", "\x1b[31m")
    }

    fn safe_badge(self) -> &'static str {
        self.pick(
            "\x1b[38;2;17;18;22;48;2;243;245;248m",
            "\x1b[38;5;233;48;5;255m",
            "\x1b[30;47m",
        )
    }

    fn caution_badge(self) -> &'static str {
        self.pick(
            "\x1b[38;2;17;18;22;48;2;255;200;61m",
            "\x1b[38;5;233;48;5;221m",
            "\x1b[30;43m",
        )
    }

    pub fn ok(self) -> &'static str {
        if self.ascii { "OK" } else { "\u{2714}" }
    }

    pub fn fail(self) -> &'static str {
        if self.ascii { "X" } else { "\u{2718}" }
    }

    pub fn arrow(self) -> &'static str {
        if self.ascii { ">" } else { "\u{203a}" }
    }

    pub fn dot(self) -> &'static str {
        if self.ascii { "*" } else { "\u{25cf}" }
    }

    pub fn full(self) -> &'static str {
        if self.ascii { "#" } else { "\u{2588}" }
    }

    pub fn empty(self) -> &'static str {
        if self.ascii { "." } else { "\u{2591}" }
    }

    fn hazard(self) -> &'static str {
        if self.ascii { "/" } else { "\u{25a8}" }
    }

    /// Top left, top right, bottom left, bottom right, horizontal, vertical.
    pub fn frame(self) -> [&'static str; 6] {
        if self.ascii {
            ["+", "+", "+", "+", "-", "|"]
        } else {
            [
                "\u{256d}", "\u{256e}", "\u{2570}", "\u{256f}", "\u{2500}", "\u{2502}",
            ]
        }
    }

    pub fn spinner(self) -> &'static [&'static str] {
        if self.ascii {
            &["|", "/", "-", "\\"]
        } else {
            &[
                "\u{280b}", "\u{2819}", "\u{2839}", "\u{2838}", "\u{283c}", "\u{2834}", "\u{2826}",
                "\u{2827}", "\u{2807}", "\u{280f}",
            ]
        }
    }

    /// The risk label, padded to seven visible cells.
    pub fn risk_badge(self, risk: Risk) -> String {
        let reset = self.reset();
        match risk {
            Risk::Safe => format!("{}{:<7}{reset}", self.safe_badge(), "safe"),
            Risk::Caution => format!("{}{:<7}{reset}", self.caution_badge(), "caution"),
            Risk::Danger => {
                if self.color() {
                    format!(
                        "{}{}{reset}{}{}{reset}",
                        self.bold().to_owned() + self.red(),
                        "danger",
                        self.caution_badge(),
                        self.hazard()
                    )
                } else {
                    format!("{:<7}", "danger")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    fn level(pairs: &[(&str, &str)], flag: bool, terminal: bool, vt: bool) -> ColorLevel {
        let var = env(pairs);
        detect_color(&Detect {
            no_color_flag: flag,
            stdout_is_terminal: terminal,
            vt_enabled: vt,
            var: &var,
            native_console: false,
        })
    }

    #[test]
    fn colour_is_off_in_pipes_with_no_color_and_without_vt() {
        assert_eq!(level(&[], false, false, true), ColorLevel::Off);
        assert_eq!(level(&[], true, true, true), ColorLevel::Off);
        assert_eq!(
            level(&[("NO_COLOR", "1")], false, true, true),
            ColorLevel::Off
        );
        assert_eq!(
            level(&[("TERM", "dumb")], false, true, true),
            ColorLevel::Off
        );
        assert_eq!(level(&[], false, true, false), ColorLevel::Off);
        // An empty NO_COLOR does not count, as the standard says.
        assert_eq!(
            level(&[("NO_COLOR", "")], false, true, true),
            ColorLevel::Basic
        );
    }

    #[test]
    fn colour_depth_follows_the_terminal() {
        assert_eq!(
            level(&[("COLORTERM", "truecolor")], false, true, true),
            ColorLevel::TrueColor
        );
        assert_eq!(
            level(&[("COLORTERM", "24bit")], false, true, true),
            ColorLevel::TrueColor
        );
        assert_eq!(
            level(&[("TERM", "xterm-256color")], false, true, true),
            ColorLevel::Ansi256
        );
        assert_eq!(
            level(&[("TERM", "xterm")], false, true, true),
            ColorLevel::Basic
        );
        let var = env(&[]);
        let console = detect_color(&Detect {
            no_color_flag: false,
            stdout_is_terminal: true,
            vt_enabled: true,
            var: &var,
            native_console: true,
        });
        assert_eq!(console, ColorLevel::TrueColor);
    }

    #[test]
    fn ascii_can_be_forced_either_way() {
        let none = env(&[]);
        assert!(detect_ascii(true, &none));
        assert!(detect_ascii(false, &env(&[("CLEANCODESHIT_ASCII", "1")])));
        assert!(!detect_ascii(false, &env(&[("CLEANCODESHIT_ASCII", "0")])));
        assert!(detect_ascii(false, &env(&[("TERM", "dumb")])));
        let windows_terminal = env(&[("WT_SESSION", "abc")]);
        assert!(!detect_ascii(false, &windows_terminal));
    }

    #[test]
    fn colour_strings_are_empty_when_off_and_ascii_has_no_unicode() {
        let off = Style {
            level: ColorLevel::Off,
            ascii: true,
        };
        assert_eq!(off.reset(), "");
        assert_eq!(off.yellow(), "");
        assert_eq!(off.risk_badge(Risk::Safe), "safe   ");
        assert_eq!(off.risk_badge(Risk::Caution), "caution");
        assert_eq!(off.risk_badge(Risk::Danger), "danger ");
        for glyph in [
            off.ok(),
            off.fail(),
            off.arrow(),
            off.dot(),
            off.full(),
            off.empty(),
        ] {
            assert!(glyph.is_ascii(), "{glyph}");
        }
        assert!(off.frame().iter().all(|part| part.is_ascii()));
        assert!(off.spinner().iter().all(|frame| frame.is_ascii()));
    }

    #[test]
    fn the_brand_palette_is_exact_in_truecolor() {
        let style = Style {
            level: ColorLevel::TrueColor,
            ascii: false,
        };
        assert_eq!(style.porcelain(), "\x1b[38;2;243;245;248m");
        assert_eq!(style.yellow(), "\x1b[38;2;255;200;61m");
        assert_eq!(style.dim(), "\x1b[38;2;142;145;155m");
        assert_eq!(style.red(), "\x1b[38;2;229;56;59m");
        assert!(style.risk_badge(Risk::Danger).contains("danger"));
    }
}
