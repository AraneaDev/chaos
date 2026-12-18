//! `regex`: literals, and the text that a `RegExp` is made of.

use super::*;
use crate::typescript::regex::{Written, changes};

impl Finder<'_> {
    pub(super) fn regex_literal(&mut self, node: &RegExpLiteral<'_>) {
        let text = self.text(node.span);
        // The flags hold no slash.
        let Some((pattern, flags)) =
            (text.strip_prefix('/')).and_then(|text| text.rsplit_once('/'))
        else {
            return;
        };
        for changed in changes(pattern, Some(flags), Written::Literal) {
            self.emit(Mutator::Regex, node.span, format!("/{changed}/{flags}"));
        }
    }

    /// `new RegExp("..")` and `RegExp("..")`.
    pub(super) fn regex_text(&mut self, callee: &Expression<'_>, arguments: &[Argument<'_>]) {
        let string = |index: usize| {
            let argument: &Argument<'_> = arguments.get(index)?;
            match argument.as_expression()?.without_parentheses() {
                Expression::StringLiteral(text) => Some(text.span),
                _ => None,
            }
        };
        if !is_named(callee, &["RegExp"]) {
            return;
        }
        if let Some(pattern) = string(0) {
            let flags = string(1).map(|flags| self.text(flags));
            for changed in changes(self.text(pattern), flags, Written::Text) {
                self.emit(Mutator::Regex, pattern, changed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::Regex;

    #[test]
    fn literals_are_changed() {
        assert_eq!(
            made("x = a.test(/^b+/gi);", Regex),
            ["1:12 /^b+/gi -> /b+/gi", "1:12 /^b+/gi -> /^b/gi"]
        );
        assert_eq!(made("x = /[/]\\p{L}/u;", Regex).len(), 2);
    }

    #[test]
    fn the_text_that_a_regexp_is_made_of_is_changed() {
        assert_eq!(
            made("x = new RegExp('\\\\d+', 'u'); y = RegExp(\"^\");", Regex),
            [
                "1:16 '\\\\d+' -> '\\\\D+'",
                "1:16 '\\\\d+' -> '\\\\d'",
                "1:41 \"^\" -> \"\"",
            ]
        );
        assert!(
            made(
                "x = new RegExp(a, '^'); y = f('^'); z = new A.RegExp('^');",
                Regex
            )
            .is_empty()
        );
        // Other flags mean other rules.
        assert_eq!(made("x = new RegExp('\\\\p{L}', 'u');", Regex).len(), 1);
        assert!(made("x = new RegExp('\\\\p{L}');", Regex).is_empty());
    }

    #[test]
    fn a_text_inside_brackets_is_still_one() {
        assert_eq!(made("x = new RegExp(('^a'));", Regex), ["1:17 '^a' -> 'a'"]);
    }
}
