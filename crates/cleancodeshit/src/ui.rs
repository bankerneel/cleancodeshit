//! Terminal output: the writer, the banner and small formatting helpers.
//!
//! Output methods never fail. A closed pipe sets a flag and later writes are
//! dropped, so a cleanup the user confirmed still runs to the end and its
//! result still reaches the log.

use std::io::Write;

use crate::args::CREDIT;
use crate::style::Style;

pub struct Ui<'a> {
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    pub style: Style,
    /// Draw the spinner and in-place progress. True only on a terminal with
    /// colour on, so pipes and `NO_COLOR` get plain lines.
    pub animate: bool,
    /// Whether stdout is a terminal, which decides on the big title.
    pub terminal: bool,
    pub columns: usize,
    broken: bool,
    frame: usize,
    progress_shown: bool,
}

impl<'a> Ui<'a> {
    pub fn new(
        out: &'a mut dyn Write,
        err: &'a mut dyn Write,
        style: Style,
        terminal: bool,
        columns: usize,
    ) -> Self {
        Self {
            out,
            err,
            style,
            animate: terminal && style.color(),
            terminal,
            columns: if columns > 20 { columns } else { 80 },
            broken: false,
            frame: 0,
            progress_shown: false,
        }
    }

    /// Write text to stdout as is.
    pub fn raw(&mut self, text: &str) {
        if self.broken {
            return;
        }
        if self
            .out
            .write_all(text.as_bytes())
            .and_then(|()| self.out.flush())
            .is_err()
        {
            self.broken = true;
        }
    }

    pub fn line(&mut self, text: &str) {
        self.clear_progress();
        self.raw(&format!("{text}\n"));
    }

    pub fn blank(&mut self) {
        self.line("");
    }

    fn err_text(&mut self, text: &str) {
        self.clear_progress();
        // Standard error is best effort too.
        let _ = self
            .err
            .write_all(text.as_bytes())
            .and_then(|()| self.err.flush());
    }

    pub fn section(&mut self, title: &str) {
        let s = self.style;
        self.line("");
        self.line(&format!(
            "  {}{}{} {title}{}",
            s.bold(),
            s.yellow(),
            s.arrow(),
            s.reset()
        ));
    }

    pub fn info(&mut self, text: &str) {
        self.line(&format!("  {text}"));
    }

    pub fn note(&mut self, text: &str) {
        let s = self.style;
        self.line(&format!("  {}{text}{}", s.dim(), s.reset()));
    }

    pub fn warn(&mut self, text: &str) {
        let s = self.style;
        self.line(&format!("  {}{text}{}", s.yellow(), s.reset()));
    }

    /// An error line on stderr, in red when colour is on.
    pub fn fail(&mut self, text: &str) {
        let s = self.style;
        self.err_text(&format!("  {}{text}{}\n", s.red(), s.reset()));
    }

    /// Redraw the in-place progress line. It does nothing unless animating.
    pub fn progress(&mut self, text: &str) {
        if !self.animate {
            return;
        }
        let s = self.style;
        let frames = s.spinner();
        self.frame = (self.frame + 1) % frames.len();
        let line = format!(
            "\r\x1b[K  {}{}{} {}{text}{}",
            s.yellow(),
            frames[self.frame],
            s.reset(),
            s.dim(),
            s.reset()
        );
        self.progress_shown = true;
        self.raw(&line);
    }

    pub fn clear_progress(&mut self) {
        if self.progress_shown {
            self.progress_shown = false;
            self.raw("\r\x1b[K");
        }
    }

    /// Hide the cursor while a spinner draws. Always paired with
    /// [`Ui::show_cursor`].
    pub fn hide_cursor(&mut self) {
        if self.animate {
            self.raw("\x1b[?25l");
        }
    }

    pub fn show_cursor(&mut self) {
        if self.animate {
            self.raw("\x1b[?25h");
        }
    }

    /// The banner: the big title when the terminal is wide enough, then the
    /// framed version line and the credit.
    pub fn banner(&mut self, version: &str) {
        let s = self.style;
        let [tl, tr, bl, br, h, v] = s.frame();
        let title = format!("cleancodeshit {version}");
        let tagline = "free disk space from developer caches (Windows preview)";
        let (dim, reset) = (s.dim(), s.reset());
        let bold_porcelain = format!("{}{}", s.bold(), s.porcelain());
        if let Some(lines) = self.big_title() {
            self.blank();
            for line in lines {
                self.line(&line);
            }
            let sub = format!("{title}  -  {tagline}");
            let width = sub.chars().count() + 6;
            if width + 2 > self.columns {
                self.line("");
                self.line(&format!("  {bold_porcelain}{title}{reset}"));
                self.line(&format!("  {dim}{tagline}{reset}"));
            } else {
                let rule = h.repeat(width - 2);
                self.line("");
                self.line(&format!("  {dim}{tl}{rule}{tr}{reset}"));
                self.line(&format!(
                    "  {dim}{v}{reset}  {bold_porcelain}{sub}{reset}  {dim}{v}{reset}"
                ));
                self.line(&format!("  {dim}{bl}{rule}{br}{reset}"));
            }
        } else {
            let width = tagline.chars().count() + 6;
            let pad = width.saturating_sub(title.chars().count() + 4);
            let rule = h.repeat(width - 2);
            self.line("");
            self.line(&format!("{dim}{tl}{rule}{tr}{reset}"));
            self.line(&format!(
                "{dim}{v}{reset}  {bold_porcelain}{title}{reset}{}{dim}{v}{reset}",
                " ".repeat(pad)
            ));
            self.line(&format!(
                "{dim}{v}{reset}  {dim}{tagline}{reset}  {dim}{v}{reset}"
            ));
            self.line(&format!("{dim}{bl}{rule}{br}{reset}"));
        }
        if s.ascii {
            self.info(CREDIT);
        } else {
            self.note(CREDIT);
        }
        self.blank();
    }

    fn big_title(&self) -> Option<Vec<String>> {
        if !self.terminal || self.style.ascii {
            return None;
        }
        let words: Vec<&str> = TITLE.split(' ').collect();
        let full = word_width(TITLE)?;
        if full + 4 <= self.columns {
            return Some(big_lines(self.style, TITLE));
        }
        let mut lines = Vec::new();
        for word in &words {
            if word_width(word)? + 4 > self.columns {
                return None;
            }
            lines.extend(big_lines(self.style, word));
        }
        Some(lines)
    }
}

const TITLE: &str = "CLEAN CODE SHIT";

/// One row of the "ANSI Shadow" block letters, or `None` for a letter the
/// table does not have.
fn glyph(letter: char, row: usize) -> Option<&'static str> {
    let rows: [&str; 6] = match letter {
        'C' => [
            " \u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557}",
            "\u{2588}\u{2588}\u{2554}\u{2550}\u{2550}\u{2550}\u{2550}\u{255d}",
            "\u{2588}\u{2588}\u{2551}     ",
            "\u{2588}\u{2588}\u{2551}     ",
            "\u{255a}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557}",
            " \u{255a}\u{2550}\u{2550}\u{2550}\u{2550}\u{2550}\u{255d}",
        ],
        'L' => [
            "\u{2588}\u{2588}\u{2557}     ",
            "\u{2588}\u{2588}\u{2551}     ",
            "\u{2588}\u{2588}\u{2551}     ",
            "\u{2588}\u{2588}\u{2551}     ",
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557}",
            "\u{255a}\u{2550}\u{2550}\u{2550}\u{2550}\u{2550}\u{2550}\u{255d}",
        ],
        'E' => [
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557}",
            "\u{2588}\u{2588}\u{2554}\u{2550}\u{2550}\u{2550}\u{2550}\u{255d}",
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557}  ",
            "\u{2588}\u{2588}\u{2554}\u{2550}\u{2550}\u{255d}  ",
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557}",
            "\u{255a}\u{2550}\u{2550}\u{2550}\u{2550}\u{2550}\u{2550}\u{255d}",
        ],
        'A' => [
            " \u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557} ",
            "\u{2588}\u{2588}\u{2554}\u{2550}\u{2550}\u{2588}\u{2588}\u{2557}",
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2554}\u{2550}\u{2550}\u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2551}  \u{2588}\u{2588}\u{2551}",
            "\u{255a}\u{2550}\u{255d}  \u{255a}\u{2550}\u{255d}",
        ],
        'N' => [
            "\u{2588}\u{2588}\u{2588}\u{2557}   \u{2588}\u{2588}\u{2557}",
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2557}  \u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2554}\u{2588}\u{2588}\u{2557} \u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2551}\u{255a}\u{2588}\u{2588}\u{2557}\u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2551} \u{255a}\u{2588}\u{2588}\u{2588}\u{2588}\u{2551}",
            "\u{255a}\u{2550}\u{255d}  \u{255a}\u{2550}\u{2550}\u{2550}\u{255d}",
        ],
        'O' => [
            " \u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557} ",
            "\u{2588}\u{2588}\u{2554}\u{2550}\u{2550}\u{2550}\u{2588}\u{2588}\u{2557}",
            "\u{2588}\u{2588}\u{2551}   \u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2551}   \u{2588}\u{2588}\u{2551}",
            "\u{255a}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2554}\u{255d}",
            " \u{255a}\u{2550}\u{2550}\u{2550}\u{2550}\u{2550}\u{255d} ",
        ],
        'D' => [
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557} ",
            "\u{2588}\u{2588}\u{2554}\u{2550}\u{2550}\u{2588}\u{2588}\u{2557}",
            "\u{2588}\u{2588}\u{2551}  \u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2551}  \u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2554}\u{255d}",
            "\u{255a}\u{2550}\u{2550}\u{2550}\u{2550}\u{2550}\u{255d} ",
        ],
        'S' => [
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557}",
            "\u{2588}\u{2588}\u{2554}\u{2550}\u{2550}\u{2550}\u{2550}\u{255d}",
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557}",
            "\u{255a}\u{2550}\u{2550}\u{2550}\u{2550}\u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2551}",
            "\u{255a}\u{2550}\u{2550}\u{2550}\u{2550}\u{2550}\u{2550}\u{255d}",
        ],
        'H' => [
            "\u{2588}\u{2588}\u{2557}  \u{2588}\u{2588}\u{2557}",
            "\u{2588}\u{2588}\u{2551}  \u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2554}\u{2550}\u{2550}\u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2551}  \u{2588}\u{2588}\u{2551}",
            "\u{255a}\u{2550}\u{255d}  \u{255a}\u{2550}\u{255d}",
        ],
        'I' => [
            "\u{2588}\u{2588}\u{2557}",
            "\u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2551}",
            "\u{2588}\u{2588}\u{2551}",
            "\u{255a}\u{2550}\u{255d}",
        ],
        'T' => [
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2557}",
            "\u{255a}\u{2550}\u{2550}\u{2588}\u{2588}\u{2554}\u{2550}\u{2550}\u{255d}",
            "   \u{2588}\u{2588}\u{2551}   ",
            "   \u{2588}\u{2588}\u{2551}   ",
            "   \u{2588}\u{2588}\u{2551}   ",
            "   \u{255a}\u{2550}\u{255d}   ",
        ],
        ' ' => ["   "; 6],
        _ => return None,
    };
    rows.get(row).copied()
}

/// Display width of one word in glyph columns, or `None` for an unknown letter.
fn word_width(word: &str) -> Option<usize> {
    word.chars()
        .map(|letter| glyph(letter, 0).map(|row| row.chars().count()))
        .sum()
}

/// The six printed rows of a title or one word. Brand yellow is reserved for
/// the word SHIT.
fn big_lines(style: Style, text: &str) -> Vec<String> {
    let letters: Vec<char> = text.chars().collect();
    (0..6)
        .map(|row| {
            let mut line = String::new();
            let mut color = "";
            for (at, letter) in letters.iter().enumerate() {
                if at == 0 || letters[at - 1] == ' ' {
                    let rest: String = letters[at..].iter().collect();
                    let next = if rest == "SHIT" || rest.starts_with("SHIT ") {
                        style.yellow()
                    } else {
                        style.porcelain()
                    };
                    if next != color {
                        line.push_str(next);
                        color = next;
                    }
                }
                line.push_str(glyph(*letter, row).unwrap_or(""));
            }
            format!("  {}{line}{}", style.bold(), style.reset())
        })
        .collect()
}

/// Bytes in binary units, one decimal from KiB up.
pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// A size that may be a lower bound. A partial scan that measured nothing is
/// unknown, never zero.
pub fn measured(bytes: u64, partial: bool) -> String {
    match (partial, bytes) {
        (false, bytes) => human(bytes),
        (true, 0) => "unknown".to_owned(),
        (true, bytes) => format!(">= {}", human(bytes)),
    }
}

/// A bar of `width` cells filled in proportion to `value / max`.
pub fn bar(style: Style, value: u64, max: u64, width: usize) -> String {
    let filled = if max > 0 && value > 0 {
        let share = value as f64 * width as f64 / max as f64;
        (share + 0.5) as usize
    } else {
        0
    }
    .clamp(usize::from(max > 0 && value > 0), width);
    format!(
        "{}{}{}{}{}",
        style.yellow(),
        style.full().repeat(filled),
        style.dim(),
        style.empty().repeat(width - filled),
        style.reset()
    )
}

/// Replace control and direction-override characters, so text that came from
/// a file name or an error cannot move the cursor or recolour the terminal.
pub fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control()
                || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// Break text into lines of at most `width` characters at spaces. A word
/// longer than the width stays whole.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let needed =
            current.chars().count() + word.chars().count() + usize::from(!current.is_empty());
        if !current.is_empty() && needed > width {
            lines.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::ColorLevel;

    fn render(ascii: bool, level: ColorLevel, terminal: bool, columns: usize) -> String {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let style = Style { level, ascii };
        Ui::new(&mut out, &mut err, style, terminal, columns).banner("2.0.0-alpha.1");
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn human_sizes_use_binary_units() {
        assert_eq!(human(0), "0 B");
        assert_eq!(human(1023), "1023 B");
        assert_eq!(human(1024), "1.0 KiB");
        assert_eq!(human(1536), "1.5 KiB");
        assert_eq!(human(5 * 1024 * 1024 * 1024), "5.0 GiB");
        assert_eq!(human(u64::MAX), "16777216.0 TiB");
    }

    #[test]
    fn partial_sizes_are_lower_bounds_and_never_zero() {
        assert_eq!(measured(2048, false), "2.0 KiB");
        assert_eq!(measured(2048, true), ">= 2.0 KiB");
        assert_eq!(measured(0, true), "unknown");
        assert_eq!(measured(0, false), "0 B");
    }

    #[test]
    fn bars_scale_and_keep_a_sliver_for_small_values() {
        let style = Style::plain();
        assert_eq!(bar(style, 0, 100, 10), "..........");
        assert_eq!(bar(style, 100, 100, 10), "##########");
        assert_eq!(bar(style, 50, 100, 10), "#####.....");
        assert_eq!(bar(style, 1, 1_000_000, 10), "#.........");
        assert_eq!(bar(style, 5, 0, 10), "..........");
    }

    #[test]
    fn untrusted_text_cannot_carry_control_characters() {
        assert_eq!(sanitize("a\x1b[31mb\r\nc\u{202e}d"), "a?[31mb??c?d");
        assert_eq!(sanitize("plain text"), "plain text");
    }

    #[test]
    fn wrapping_breaks_at_spaces() {
        assert_eq!(wrap("one two three four", 9), ["one two", "three", "four"]);
        assert_eq!(wrap("unbreakable-word", 4), ["unbreakable-word"]);
        assert!(wrap("", 10).is_empty());
    }

    #[test]
    fn the_big_title_needs_a_unicode_terminal_wide_enough() {
        let wide = render(false, ColorLevel::Off, true, 120);
        assert!(wide.contains('\u{2588}'), "{wide}");
        assert!(wide.contains("cleancodeshit 2.0.0-alpha.1  -  free disk space"));
        // One word per line when the full title is too wide.
        let narrow = render(false, ColorLevel::Off, true, 60);
        assert!(narrow.contains('\u{2588}'));
        // Too narrow for any word, or not a terminal, or ASCII: no big title.
        for plain in [
            render(false, ColorLevel::Off, true, 30),
            render(false, ColorLevel::Off, false, 120),
            render(true, ColorLevel::Off, true, 120),
        ] {
            assert!(!plain.contains('\u{2588}'), "{plain}");
            assert!(plain.contains("cleancodeshit 2.0.0-alpha.1"));
        }
    }

    #[test]
    fn every_banner_carries_the_credit_and_ascii_stays_ascii() {
        for banner in [
            render(true, ColorLevel::Off, false, 80),
            render(false, ColorLevel::TrueColor, true, 80),
        ] {
            assert!(banner.contains(CREDIT), "{banner}");
        }
        let ascii = render(true, ColorLevel::Off, true, 80);
        assert!(ascii.is_ascii(), "{ascii}");
        assert!(!ascii.contains('\x1b'));
    }

    #[test]
    fn title_widths_match_the_glyph_rows() {
        assert_eq!(word_width("SHIT"), Some(8 + 8 + 3 + 9));
        assert_eq!(word_width("CLEAN"), Some(8 + 8 + 8 + 8 + 10));
        assert_eq!(word_width("CLEAN CODE SHIT").map(|w| w > 60), Some(true));
        assert_eq!(word_width("Q"), None);
        for letter in "CLEANODSHIT ".chars() {
            let width = glyph(letter, 0).map(|row| row.chars().count());
            for row in 0..6 {
                assert_eq!(
                    glyph(letter, row).map(|text| text.chars().count()),
                    width,
                    "{letter:?} row {row}"
                );
            }
        }
    }

    #[test]
    fn a_closed_pipe_drops_output_without_failing() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut out = Closed;
        let mut err = Vec::new();
        let mut ui = Ui::new(&mut out, &mut err, Style::plain(), false, 80);
        ui.info("first");
        ui.info("second");
        ui.fail("still reaches stderr");
        assert!(
            String::from_utf8(err)
                .unwrap()
                .contains("still reaches stderr")
        );
    }
}
