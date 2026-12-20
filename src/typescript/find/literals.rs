//! What is written out in the source: `collection` and `string`.

use super::blocks::calls_super;
use super::*;

/// Functions whose text is a name that the code looks something up by.
const LOOK_UP_NAME: [&str; 2] = ["require", "Symbol"];

pub(super) fn is_named(expr: &Expression<'_>, names: &[&str]) -> bool {
    matches!(expr.without_parentheses(), Expression::Identifier(name)
        if names.contains(&name.name.as_str()))
}

pub(super) fn looks_up_name(call: &CallExpression<'_>) -> bool {
    is_named(&call.callee, &LOOK_UP_NAME)
}

pub(super) fn is_string(expr: &Expression<'_>) -> bool {
    matches!(expr.without_parentheses(), Expression::StringLiteral(_))
}

/// What fills an empty text and an empty array. As long as the texts of Stryker, with the spaces
/// and the capital in the same places.
const TEXT: &str = "Changed the text!";
const ITEM: &str = "Changed the item";

/// What takes the place of a text.
fn other_text(text: &StringLiteral<'_>) -> String {
    let other = if text.value.is_empty() { TEXT } else { "" };
    format!("\"{other}\"")
}

impl Finder<'_> {
    pub(super) fn array(&mut self, node: &ArrayExpression<'_>) {
        let text = if node.elements.is_empty() {
            format!("[\"{ITEM}\"]")
        } else {
            "[]".to_string()
        };
        self.emit(Mutator::Collection, node.span, text);
    }

    pub(super) fn object(&mut self, node: &ObjectExpression<'_>) {
        if !node.properties.is_empty() {
            self.emit(Mutator::Collection, node.span, "{}".to_string());
        }
    }

    /// `Array(..)` and `new Array(..)`, with `new` as `made_by`.
    pub(super) fn array_call(
        &mut self,
        range: Range,
        made_by: &str,
        callee: &Expression<'_>,
        arguments: &[Argument<'_>],
    ) {
        if is_named(callee, &["Array"]) {
            let inside = if arguments.is_empty() { "[]" } else { "" };
            let text = format!("{made_by}Array({inside})");
            self.emit(Mutator::Collection, range, text);
        }
    }

    pub(super) fn string(&mut self, node: &StringLiteral<'_>) {
        if self.options.strings {
            self.emit(Mutator::String, node.span, other_text(node));
        }
    }

    /// The text that names a method of a class, as Stryker does. The names of fields and of
    /// what is in an object stay.
    pub(super) fn method_text(&mut self, method: &MethodDefinition<'_>) {
        // Under another name it is no constructor, and cannot call `super`.
        let stays = method.kind.is_constructor() && calls_super(&method.value);
        if method.value.body.is_some() && !stays {
            self.key_text(&method.key, method.span);
        }
    }

    /// The same for an `accessor`, which Stryker does not count as a field.
    pub(super) fn accessor_text(&mut self, accessor: &AccessorProperty<'_>) {
        if accessor.r#type == AccessorPropertyType::AccessorProperty {
            self.key_text(&accessor.key, accessor.span);
        }
    }

    fn key_text(&mut self, key: &PropertyKey<'_>, member: Range) {
        if !self.options.strings {
            return;
        }
        let text = match key {
            PropertyKey::StaticStringLiteral(text) => text,
            key => {
                let key = key.as_expression().map(Expression::without_parentheses);
                if let Some(Expression::StringLiteral(text)) = key {
                    self.string(text);
                }
                return;
            }
        };
        let place = Place::Statement {
            statement: span_of(member),
        };
        let original = normalise(self.text(text.span));
        self.emit_full(
            Mutator::String,
            text.span,
            original,
            other_text(text),
            place,
        );
    }

    pub(super) fn template(&mut self, node: &TemplateLiteral<'_>) {
        if self.options.strings {
            let empty = node.span.size() == 2;
            let text = if empty { TEXT } else { "" };
            self.emit(Mutator::String, node.span, format!("`{text}`"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Collection, String as Text};

    fn texts(src: &str, path: &str) -> Vec<String> {
        let options = FindOptions {
            strings: true,
            ..FindOptions::default()
        };
        made_with(src, path, &options, Text)
    }

    #[test]
    fn a_filled_collection_is_emptied() {
        assert_eq!(
            made("x = [a, [b]]; y = { c: { ...d } };", Collection),
            [
                "1:5 [a, [b]] -> []",
                "1:9 [b] -> []",
                "1:19 { c: { ...d } } -> {}",
                "1:24 { ...d } -> {}",
            ]
        );
        assert!(
            made(
                "x = {}; const { a, b: [c] } = d; ({ a, b: [c] } = d);",
                Collection
            )
            .is_empty()
        );
    }

    #[test]
    fn an_empty_array_is_filled() {
        assert_eq!(
            made("x = [];", Collection),
            ["1:5 [] -> [\"Changed the item\"]"]
        );
    }

    #[test]
    fn the_arguments_of_array_are_removed_or_added() {
        assert_eq!(
            made("x = Array(5); y = new Array<string>(a, b);", Collection),
            [
                "1:5 Array(5) -> Array()",
                "1:19 new Array<string>(a, b) -> new Array()",
            ]
        );
        assert_eq!(
            made("x = Array(); y = new Array; z = new Array();", Collection),
            [
                "1:5 Array() -> Array([])",
                "1:18 new Array -> new Array([])",
                "1:33 new Array() -> new Array([])",
            ]
        );
        assert!(made("x = new Set(a); y = a.Array(b);", Collection).is_empty());
    }

    /// Code can look at how long a text is, at its spaces and at its capitals. Where a test
    /// misses the text of Stryker for such a reason, it has to miss this one too.
    #[test]
    fn what_fills_an_empty_one_has_the_shape_of_what_stryker_puts_there() {
        let shape = |text: &str| -> String {
            let of = |c: char| match c {
                _ if c.is_lowercase() => 'a',
                _ if c.is_uppercase() => 'A',
                _ => c,
            };
            text.chars().map(of).collect()
        };
        assert_eq!(shape(TEXT), shape("Stryker was here!"));
        assert_eq!(shape(ITEM), shape("Stryker was here"));
    }

    #[test]
    fn texts_need_the_option() {
        assert!(made("x = 'a' + `b`;", Text).is_empty());
    }

    #[test]
    fn a_text_is_emptied_and_an_empty_one_filled() {
        assert_eq!(
            texts(
                "x = 'a'; y = \"\"; z = `b${'c'}`; w = ``; v = `${d}`;",
                "a.ts"
            ),
            [
                "1:5 'a' -> \"\"",
                "1:14 \"\" -> \"Changed the text!\"",
                "1:22 `b${'c'}` -> ``",
                "1:26 'c' -> \"\"",
                "1:37 `` -> `Changed the text!`",
                "1:45 `${d}` -> ``",
            ]
        );
        assert_eq!(texts("x = a`b`;", "a.ts"), ["1:6 `b` -> ``"]);
        assert_eq!(
            texts("x = a['b']; f('c'); throw new D('e');", "a.ts").len(),
            3
        );
        assert_eq!(texts("switch (a) { case 'b': }", "a.ts").len(), 1);
    }

    #[test]
    fn texts_that_are_names_or_nothing_stay() {
        for src in [
            "import a from 'b';",
            "export * from 'b';",
            "export default 'b';",
            "a = require('b'); c = Symbol('d');",
            "a = await import('b');",
            "'use strict'; function f() { 'use client'; }",
            "a; 'b';",
            "a = { 'b': c, ['d']: e }; class F { 'g' = h; }",
            "let a: 'b' | `c${string}`;",
        ] {
            assert!(texts(src, "a.ts").is_empty(), "{src}");
        }
        assert_eq!(
            texts("x = <a b=\"c\" d={'e'}>f{'g'}</a>;", "a.tsx"),
            ["1:17 'e' -> \"\"", "1:24 'g' -> \"\""]
        );
        // Only the text itself, not what is in a call next to it.
        assert_eq!(
            texts("a = require(b('c')); d = Symbol(`e`);", "a.ts").len(),
            2
        );
    }

    #[test]
    fn the_options_of_an_import_are_changed() {
        let src = "a = import('./a.json', { with: { type: 'json' } });";
        assert_eq!(
            made(src, Collection),
            [
                "1:24 { with: { type: 'json' } } -> {}",
                "1:32 { type: 'json' } -> {}",
            ]
        );
        assert_eq!(texts(src, "a.ts"), ["1:40 'json' -> \"\""]);
        assert_eq!(
            made("a = import('b', f(1 + 2));", Mutator::Arithmetic).len(),
            5
        );
    }

    #[test]
    fn the_text_that_names_a_method_of_a_class_is_changed() {
        assert_eq!(
            texts(
                "class A { 'b'() {} static get ''() { return c; } ['d']() {} }",
                "a.ts"
            ),
            [
                "1:11 'b' -> \"\"",
                "1:31 '' -> \"Changed the text!\"",
                "1:51 'd' -> \"\"",
            ]
        );
        assert_eq!(
            texts(
                "class A { accessor 'b' = c; static accessor \"d\"; accessor ['e'] = f; }",
                "a.ts"
            ),
            ["1:20 'b' -> \"\"", "1:45 \"d\" -> \"\"", "1:60 'e' -> \"\"",]
        );
        // Fields, objects, what has no code, and a constructor that could not call `super`.
        for src in [
            "class A { 'b' = c; static 'd'; }",
            "a = { 'b'() {}, get 'c'() { return d; } };",
            "class A { 'b'(): void; 'c'?(): void; }",
            "declare class A { 'b'(): void; }",
            "abstract class A { abstract accessor 'b': number; }",
            "class A extends B { 'constructor'() { super(); } }",
        ] {
            assert!(texts(src, "a.ts").is_empty(), "{src}");
        }
    }
}
