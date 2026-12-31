//! What Chaos prints on its two outputs. A name or a message can come from the tests of a project,
//! and nothing in it may steer the terminal. Everything else in the crate is kept from printing by
//! the lints at the top of `lib.rs`, so that it goes through here.

use crate::tui::{HIDDEN, is_hidden};
use std::borrow::Cow;
use std::io::{self, Write};

/// The text with a dot for each character that a terminal would act on or not show. Line ends and
/// tabs stay, and so do the marks that join letters and emoji. Those only change how a character
/// looks.
pub(crate) fn safe(text: &str) -> Cow<'_, str> {
    let is_kept =
        |c: char| matches!(c, '\n' | '\t' | '\u{200c}' | '\u{200d}' | '\u{fe0f}') || !is_hidden(c);
    if text.chars().all(is_kept) {
        return Cow::Borrowed(text);
    }
    // One of Windows is a line end too.
    let text = text.replace("\r\n", "\n");
    let shown = |c| if is_kept(c) { c } else { HIDDEN };
    Cow::Owned(text.chars().map(shown).collect())
}

/// A line on stderr.
#[allow(clippy::print_stderr)]
pub(crate) fn say(message: &str) {
    eprintln!("chaos: {}", safe(message));
}

/// The same, below the line with how far it is.
#[allow(clippy::print_stderr)]
pub(crate) fn say_below(message: &str) {
    eprintln!("\nchaos: {}", safe(message));
}

/// Replaces the line with how far it is. Empty takes the line away.
#[allow(clippy::print_stderr)]
pub(crate) fn show_progress(text: &str) {
    eprint!("\r{}\x1b[K", safe(text));
    let _ = io::stderr().flush();
}

/// The result, as text for a person.
pub(crate) fn print(text: &str) -> io::Result<()> {
    write(&safe(text))
}

/// Stdout, for what is printed piece by piece. Each piece is a text of its own, as `write!` has it.
pub(crate) struct Printer;

impl Write for Printer {
    fn write(&mut self, piece: &[u8]) -> io::Result<usize> {
        print(&String::from_utf8_lossy(piece))?;
        Ok(piece.len())
    }

    /// `print` holds nothing back.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The result as JSON. JSON itself only escapes a part of what a terminal acts on. The rest is
/// written as an escape as well, which a reader takes for the same character.
pub(crate) fn print_json(json: &str) -> io::Result<()> {
    write(&safe_json(json))
}

fn safe_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c == '\n' || !is_hidden(c) {
            out.push(c);
            continue;
        }
        for unit in c.encode_utf16(&mut [0; 2]) {
            out.push_str(&format!("\\u{unit:04x}"));
        }
    }
    out
}

fn write(text: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_keeps_its_lines_and_tabs_and_nothing_else_that_is_hidden() {
        let clean = "a\n\tb é 乱 ─ ✔\u{fe0f} 👩\u{200d}🔬 \u{645}\u{6cc}\u{200c}\u{631}\n";
        assert!(matches!(safe(clean), Cow::Borrowed(text) if text == clean));
        assert_eq!(
            safe("a\r\n\tb\rc\u{1b}[2J\u{7}\u{9b}\u{202e}\u{200b}\n"),
            "a\n\tb·c·[2J····\n"
        );
    }

    #[test]
    fn json_stays_the_same_data() {
        let data = "a\n\u{1b}[2J\u{7f}\u{9b}\u{202e}\u{e0001} é";
        let json = serde_json::to_string_pretty(&[data]).unwrap();
        let safe = safe_json(&json);
        assert!(!safe.contains(|c| c != '\n' && is_hidden(c)), "{safe:?}");
        assert_eq!(serde_json::from_str::<[String; 1]>(&safe).unwrap(), [data]);
        let plain = serde_json::to_string_pretty(&["a\n\u{1b}[2J é"]).unwrap();
        assert_eq!(safe_json(&plain), plain);
    }
}
