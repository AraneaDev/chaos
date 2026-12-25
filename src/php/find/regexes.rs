//! Regular expressions: `regex`.

use super::*;
use crate::php::patterns::changes;

impl<'t> Finder<'t> {
    /// The functions whose name starts with `preg_`.
    pub(super) fn pattern_function(
        &mut self,
        range: Span,
        name: &str,
        arguments: &[&Expression<'_>],
    ) {
        let Some(first) = arguments.first() else {
            return;
        };
        if name == "preg_quote" {
            let text = self.bare(first);
            return self.emit(Mutator::Regex, range, text);
        }
        self.patterns(first, name == "preg_replace_callback_array");
        // Nothing is found, and nothing matched.
        if name == "preg_match"
            && let Some(matches) = arguments.get(2)
        {
            let text = format!("(int) ({} = [])", self.bare(matches));
            self.emit(Mutator::Regex, range, text);
        }
    }

    /// A pattern, or an array with patterns as its values or as its keys.
    fn patterns(&mut self, argument: &Expression<'_>, as_keys: bool) {
        let elements = match argument.unparenthesized() {
            Expression::Array(node) => &node.elements,
            Expression::LegacyArray(node) => &node.elements,
            pattern => return self.pattern(pattern),
        };
        for item in elements.nodes {
            let pattern = if as_keys {
                item.get_key()
            } else {
                item.get_value()
            };
            if let Some(pattern) = pattern {
                self.pattern(pattern);
            }
        }
    }

    fn pattern(&mut self, pattern: &Expression<'_>) {
        let pattern = pattern.unparenthesized();
        if matches!(pattern, Expression::Literal(Literal::String(_))) {
            let range = span_of(pattern);
            for changed in changes(self.text(range)) {
                self.emit(Mutator::Regex, range, changed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use Mutator::Regex;

    use super::*;

    #[test]
    fn the_pattern_of_a_function_changes() {
        for function in [
            "preg_match",
            "\\preg_match_all",
            "preg_replace",
            "preg_split",
            "preg_grep",
        ] {
            let at = function.len() + 7;
            assert_eq!(
                made(&format!("$x = {function}('/^a$/i', $b);"), Regex),
                [
                    format!("1:{at} '/^a$/i' -> '/a$/i'"),
                    format!("1:{at} '/^a$/i' -> '/^a/i'"),
                    format!("1:{at} '/^a$/i' -> '/^a$/'"),
                ]
            );
        }
        assert!(made("$x = preg_match($a, '/^a/'); $x = f('/^a/');", Regex).is_empty());
    }

    #[test]
    fn every_pattern_in_an_array_changes() {
        assert_eq!(
            made("$x = preg_replace(['/^a/', '/b$/'], 'c', $d);", Regex),
            ["1:20 '/^a/' -> '/a/'", "1:28 '/b$/' -> '/b/'"]
        );
        assert_eq!(
            made(
                "$x = preg_replace_callback_array(['/^a/' => $b], $c);",
                Regex
            ),
            ["1:35 '/^a/' -> '/a/'"]
        );
    }

    #[test]
    fn a_match_finds_nothing() {
        assert_eq!(
            made("$x = preg_match($a, $b, $c);", Regex),
            ["1:6 preg_match($a, $b, $c) -> (int) ($c = [])"]
        );
    }

    #[test]
    fn a_quoted_text_is_no_longer_quoted() {
        assert_eq!(
            made("$x = preg_quote($a, '/');", Regex),
            ["1:6 preg_quote($a, '/') -> $a"]
        );
    }
}
