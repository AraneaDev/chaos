//! What is written out in the source: `collection` and `string`.

use super::*;

/// What fills an empty text, the same as in `typescript::find`.
pub(super) const TEXT: &str = "Changed the text!";
const LONG_LIST: &str = "one of more than 200 items";

/// Whether a value comes out of an object, for which the order of a key and its value is tried.
/// Infection has the same limit, which keeps lists of plain values out of it.
fn is_from_object(expr: &Expression<'_>) -> bool {
    matches!(
        expr.unparenthesized(),
        Expression::Access(Access::Property(_) | Access::NullSafeProperty(_))
            | Expression::Call(Call::Method(_) | Call::NullSafeMethod(_))
    )
}

fn is_reference(expr: &Expression<'_>) -> bool {
    matches!(expr, Expression::UnaryPrefix(node) if node.operator.is_reference())
}

impl<'t> Finder<'t> {
    pub(super) fn literal(&mut self, node: &Literal<'_>) {
        let range = span_of(node);
        match node {
            Literal::String(_) => {
                // Its quotes, and a `b` that means nothing.
                let empty = self.text(range).trim_start_matches(['b', 'B']).len() == 2;
                self.string(range, empty);
            }
            Literal::Integer(_) | Literal::Float(_) => self.number(node),
            Literal::True(_) => self.boolean(range, true),
            Literal::False(_) => self.boolean(range, false),
            Literal::Null(_) => {}
        }
    }

    pub(super) fn composite(&mut self, node: &CompositeString<'_>) {
        if !matches!(node, CompositeString::ShellExecute(_)) {
            self.string(span_of(node), node.parts().is_empty());
        }
    }

    fn string(&mut self, range: Span, empty: bool) {
        if self.options.strings {
            let other = if empty { TEXT } else { "" };
            self.emit(Mutator::String, range, format!("'{other}'"));
        }
    }

    /// A filled array loses all of its items, all but the first, the first and the last.
    pub(super) fn array(
        &mut self,
        range: Span,
        elements: &TokenSeparatedSequence<'_, ArrayElement<'_>>,
    ) {
        let items = elements.nodes;
        let Some(first) = items.first() else {
            return;
        };
        let several = items.len() > 1;
        self.emit(Mutator::Collection, range, "[]".to_string());
        if several {
            let first = self.splice(span_of(first), &[]);
            self.emit(Mutator::Collection, range, format!("[{first}]"));
            self.item_left_out(range, items, 0);
            // Of two items that leaves the first, which is there already.
            if items.len() > 2 {
                self.item_left_out(range, items, items.len() - 1);
            }
        }
        for (index, item) in items.iter().enumerate() {
            let long = index >= MAX_OPERATORS;
            match item {
                ArrayElement::Variadic(spread) => {
                    if long {
                        return self.long_list(range);
                    }
                    if index > 0 && index < items.len() - 1 {
                        self.item_left_out(range, items, index);
                    }
                    self.spread(range, spread, several);
                }
                ArrayElement::KeyValue(pair)
                    // Nothing can be compared with a reference.
                    if !is_reference(pair.value)
                        && (is_from_object(pair.key) || is_from_object(pair.value)) =>
                {
                    if long {
                        return self.long_list(range);
                    }
                    let edit = (span_of(pair), self.greater(pair.key, pair.value));
                    let text = self.splice(range, &[edit]);
                    self.emit(Mutator::Collection, range, text);
                }
                _ => {}
            }
        }
    }

    /// Each change of an item holds the whole array, which adds up in a long one.
    fn long_list(&mut self, range: Span) {
        if self.wanted(Mutator::Collection) {
            self.skip(Mutator::Collection, range, LONG_LIST);
        }
    }

    fn item_left_out(&mut self, range: Span, items: &[ArrayElement<'_>], index: usize) {
        let gone = match items.get(index + 1) {
            Some(next) => Span {
                start: span_of(&items[index]).start,
                end: span_of(next).start,
            },
            None => Span {
                start: span_of(&items[index - 1]).end,
                end: span_of(&items[index]).end,
            },
        };
        let text = self.splice(range, &[(gone, String::new())]);
        self.emit(Mutator::Collection, range, text);
    }

    /// `...$a` in an array gives its first item only, or is one item itself. When it is all that
    /// there is, the array becomes what it spreads.
    fn spread(&mut self, range: Span, spread: &VariadicArrayElement<'_>, several: bool) {
        let item = span_of(spread);
        let value = self.splice(span_of(spread.value), &[]);
        if !several {
            let text = self.bare(spread.value);
            self.emit(Mutator::Collection, range, text);
        }
        for text in [format!("[...{value}][0]"), value] {
            let text = self.splice(range, &[(item, text)]);
            self.emit(Mutator::Collection, range, text);
        }
    }

    /// `yield $k => $v` without its key.
    pub(super) fn without_key(&mut self, range: Span, node: &YieldPair<'_>) {
        let key = Span {
            start: span_of(node.key).start,
            end: span_of(node.value).end,
        };
        let value = self.splice(span_of(node.value), &[]);
        for text in [value, self.greater(node.key, node.value)] {
            let text = self.splice(range, &[(key, text)]);
            self.emit(Mutator::Collection, range, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Collection, String as Text};

    #[test]
    fn an_array_loses_items() {
        assert_eq!(made("$x = [$a];", Collection), ["1:6 [$a] -> []"]);
        assert_eq!(
            made("$x = ['a' => 1, $b, 3,];", Collection),
            [
                "1:6 ['a' => 1, $b, 3,] -> []",
                "1:6 ['a' => 1, $b, 3,] -> ['a' => 1]",
                "1:6 ['a' => 1, $b, 3,] -> [$b, 3,]",
                "1:6 ['a' => 1, $b, 3,] -> ['a' => 1, $b,]",
            ]
        );
        assert_eq!(
            made("$x = array($a, $b);", Collection),
            [
                "1:6 array($a, $b) -> []",
                "1:6 array($a, $b) -> [$a]",
                "1:6 array($a, $b) -> array($b)",
            ]
        );
        assert_eq!(
            made("$x = [$a, $b];", Collection),
            [
                "1:6 [$a, $b] -> []",
                "1:6 [$a, $b] -> [$a]",
                "1:6 [$a, $b] -> [$b]",
            ]
        );
        assert_eq!(
            made("$x = [\n  'a' => 1,\n  'b' => 2,\n];", Collection).len(),
            3
        );
        for src in ["$x = [];", "[$a, $b] = $c;", "list($a, $b) = $c;"] {
            assert!(made(src, Collection).is_empty(), "{src}");
        }
    }

    #[test]
    fn a_spread_goes_away() {
        assert_eq!(
            made("$x = [...$a];", Collection),
            [
                "1:6 [...$a] -> []",
                "1:6 [...$a] -> $a",
                "1:6 [...$a] -> [[...$a][0]]",
                "1:6 [...$a] -> [$a]",
            ]
        );
        assert_eq!(
            made("$x = [1, ...$a, 2];", Collection)[4..],
            [
                "1:6 [1, ...$a, 2] -> [1, 2]",
                "1:6 [1, ...$a, 2] -> [1, [...$a][0], 2]",
                "1:6 [1, ...$a, 2] -> [1, $a, 2]",
            ]
        );
    }

    #[test]
    fn a_key_is_compared_with_its_value() {
        assert_eq!(
            made("$x = ['a' => $b->c, 'd' => 1];", Collection)[3..],
            ["1:6 ['a' => $b->c, 'd' => 1] -> ['a' > $b->c, 'd' => 1]"]
        );
        assert_eq!(
            made("$x = [$a && $b => $c->d()];", Collection)[1..],
            ["1:6 [$a && $b => $c->d()] -> [($a && $b) > $c->d()]"]
        );
    }

    #[test]
    fn a_spread_of_two_items_goes_away_once() {
        assert_eq!(
            made("$x = [$a, ...$b,];", Collection),
            [
                "1:6 [$a, ...$b,] -> []",
                "1:6 [$a, ...$b,] -> [$a]",
                "1:6 [$a, ...$b,] -> [...$b,]",
                "1:6 [$a, ...$b,] -> [$a, [...$b][0],]",
                "1:6 [$a, ...$b,] -> [$a, $b,]",
            ]
        );
    }

    #[test]
    fn a_key_is_not_compared_with_a_reference() {
        assert_eq!(
            made("$x = [$a->b => &$c];", Collection),
            ["1:6 [$a->b => &$c] -> []"]
        );
    }

    #[test]
    fn the_items_of_a_long_array_are_tried_up_to_a_limit() {
        let src = format!("<?php\n$x = [{}];", "...$a, ".repeat(MAX_OPERATORS + 50));
        let found = found_in(&src, &FindOptions::default());
        let skipped: Vec<_> = found.skipped.iter().map(|s| s.reason).collect();
        assert_eq!(skipped, [LONG_LIST]);
    }

    #[test]
    fn a_yield_loses_its_key() {
        assert_eq!(
            made("function f() { yield $k => $v; yield $v; }", Collection),
            [
                "1:16 yield $k => $v -> yield $v",
                "1:16 yield $k => $v -> yield $k > $v",
            ]
        );
    }

    #[test]
    fn texts_are_emptied_and_filled_when_asked_for() {
        let options = FindOptions {
            strings: true,
            ..FindOptions::default()
        };
        assert_eq!(
            made_with(
                "$x = f('a', \"\", \"b$c\", b'', <<<A\n  d\n  A, <<<'A'\n  A);",
                &options,
                Text
            ),
            [
                "1:8 'a' -> ''",
                "1:13 \"\" -> 'Changed the text!'",
                "1:17 \"b$c\" -> ''",
                "1:24 b'' -> 'Changed the text!'",
                "1:29 <<<A d A -> ''",
                "3:6 <<<'A' A -> 'Changed the text!'",
            ]
        );
        assert!(made("$x = 'a';", Text).is_empty());
        // The name of a file says where to look something up.
        assert!(made_with("require 'a.php'; `ls`; 'a';", &options, Text).is_empty());
    }
}
