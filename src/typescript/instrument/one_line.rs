//! Writes code on one line, so that a copy of it moves nothing that comes after it.

use crate::typescript::parse::parse;
use oxc_allocator::Allocator;
use oxc_ast::AstKind;
use oxc_ast::ast::*;
use oxc_ast_visit::Visit;
use oxc_span::{GetSpan, Span as Range};
use std::collections::BTreeMap;
use std::path::Path;

/// What can stand around an expression, so that it is read as it is in its file: `await` and
/// `yield` can be operators or names, and `super(..)` needs a constructor.
const AROUND: [(&str, &str); 5] = [
    ("class _ extends _{async*_(){(", "\n)}}"),
    ("class _ extends _{async _(){(", "\n)}}"),
    ("class _ extends _{*_(){(", "\n)}}"),
    ("class _ extends _{constructor(){(", "\n)}}"),
    ("function _(){(", "\n)}"),
];

fn is_line_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Gives what `look` makes of `code`, an expression, parsed in the first surroundings that
/// allow it. `look` also gets the range of the code in the text that was parsed.
fn read<R>(code: &str, path: &Path, look: impl Fn(&str, &Program<'_>, Range) -> R) -> Option<R> {
    AROUND.iter().find_map(|(before, after)| {
        let text = format!("{before}{code}{after}");
        let allocator = Allocator::default();
        let program = parse(&allocator, &text, path).ok()?;
        let range = Range::sized(before.len() as u32, code.len() as u32);
        Some(look(&text, &program, range))
    })
}

/// The expression `code` without line ends and comments. Nothing when that cannot be done
/// without changing what it does, or when it cannot be read.
pub(super) fn one_line(code: &str, path: &Path) -> Option<String> {
    if !code.contains(is_line_end) && !code.contains("//") {
        return Some(code.to_string());
    }
    read(code, path, |text, program, range| {
        let mut joiner = Joiner {
            text,
            edits: BTreeMap::new(),
            impossible: false,
        };
        joiner.visit_program(program);
        for comment in &program.comments {
            joiner.replace(comment.span, " ".to_string());
        }
        (!joiner.impossible).then(|| joiner.join(range))
    })
    .flatten()
}

/// Whether `code` has to be in brackets to stay together next to a dot, a bracket or a word.
/// What is reached or called through it has to stay without, since brackets end a `?.` chain
/// and a template in brackets belongs to no tag. Nothing when `code` is not one expression: a
/// lone quote could go together with that of the next mutant.
pub(super) fn needs_brackets(code: &str, path: &Path) -> Option<bool> {
    read(code, path, |_, program, range| {
        let mut finder = Whole { range, bare: None };
        finder.visit_program(program);
        finder.bare.map(|bare| !bare)
    })
    .flatten()
}

/// Words after which the tokenizer that Vite uses takes a `/` for the start of a regular
/// expression, also when they name a property.
const BEFORE_REGEX: [&str; 14] = [
    "await",
    "case",
    "default",
    "delete",
    "do",
    "else",
    "in",
    "instanceof",
    "new",
    "return",
    "throw",
    "typeof",
    "void",
    "yield",
];

/// `a["default"] / b` for `a.default / b`. With the latter Vite loses its way in the rest of the
/// file, and then refuses a file with `import.meta.glob` or an `import()` of a template.
pub(super) fn keep_division(code: String, path: &Path) -> String {
    if !code.contains('/') || !BEFORE_REGEX.iter().any(|word| code.contains(word)) {
        return code;
    }
    let kept = read(&code, path, |text, program, range| {
        let mut finder = Divided {
            edits: BTreeMap::new(),
        };
        finder.visit_program(program);
        let joiner = Joiner {
            text,
            edits: finder.edits,
            impossible: false,
        };
        joiner.join(range)
    });
    kept.unwrap_or(code)
}

/// Finds the properties with such a name before a `/`.
struct Divided {
    edits: BTreeMap<(u32, u32), String>,
}

impl Divided {
    /// Looks at what stands last in the left side of a `/`.
    fn ends(&mut self, left: &Expression<'_>) {
        let node = match left {
            Expression::StaticMemberExpression(node) => node,
            Expression::ChainExpression(chain) => match &chain.expression {
                ChainElement::StaticMemberExpression(node) => node,
                _ => return,
            },
            Expression::BinaryExpression(node) => return self.ends(&node.right),
            Expression::UnaryExpression(node) => return self.ends(&node.argument),
            Expression::AwaitExpression(node) => return self.ends(&node.argument),
            _ => return,
        };
        let end = node.span.end;
        self.left(node.object.span(), &node.property, node.optional, end);
    }

    fn left(&mut self, object: Range, name: &IdentifierName<'_>, optional: bool, end: u32) {
        if name.span.end == end && BEFORE_REGEX.contains(&name.name.as_str()) {
            let dot = if optional { "?." } else { "" };
            let text = format!("{dot}[\"{}\"]", name.name);
            self.edits.insert((object.end, end), text);
        }
    }
}

impl<'a> Visit<'a> for Divided {
    fn visit_binary_expression(&mut self, it: &BinaryExpression<'a>) {
        if it.operator == BinaryOperator::Division {
            self.ends(&it.left);
        }
        oxc_ast_visit::walk::walk_binary_expression(self, it);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        if it.operator == AssignmentOperator::Division
            && let AssignmentTarget::StaticMemberExpression(node) = &it.left
        {
            self.left(node.object.span(), &node.property, false, node.span.end);
        }
        oxc_ast_visit::walk::walk_assignment_expression(self, it);
    }
}

/// Finds the outermost expression of a range.
struct Whole {
    range: Range,
    bare: Option<bool>,
}

impl<'a> Visit<'a> for Whole {
    fn enter_node(&mut self, kind: AstKind<'a>) {
        if self.bare.is_none() && kind.span() == self.range {
            self.bare = Some(matches!(
                kind,
                AstKind::ChainExpression(_)
                    | AstKind::CallExpression(_)
                    | AstKind::StaticMemberExpression(_)
                    | AstKind::ComputedMemberExpression(_)
                    | AstKind::PrivateFieldExpression(_)
                    | AstKind::IdentifierReference(_)
                    | AstKind::ThisExpression(_)
                    | AstKind::TemplateLiteral(_)
                    | AstKind::TaggedTemplateExpression(_)
            ));
        }
    }
}

/// Collects what has to change before every line end left can become a space.
struct Joiner<'t> {
    text: &'t str,
    /// By start, with the end.
    edits: BTreeMap<(u32, u32), String>,
    impossible: bool,
}

impl Joiner<'_> {
    fn of(&self, range: Range) -> &str {
        &self.text[range.start as usize..range.end as usize]
    }

    fn replace(&mut self, range: Range, text: String) {
        self.edits.insert((range.start, range.end), text);
    }

    /// Ends what can also end with its line.
    fn end(&mut self, range: Range) {
        if !self.of(range).ends_with(';') {
            self.replace(Range::empty(range.end), ";".to_string());
        }
    }

    /// The same for a member of a type, which a comma can end as well.
    fn end_member(&mut self, range: Range) {
        let after = self.text[range.end as usize..].trim_start();
        if !self.of(range).ends_with([';', ',']) && !after.starts_with([';', ',']) {
            self.end(range);
        }
    }

    /// Writes the line ends in a text or a template as escapes.
    fn escape(&mut self, range: Range) {
        if !self.of(range).contains(is_line_end) {
            return;
        }
        let mut out = String::new();
        let mut rest = self.of(range).chars().peekable();
        while let Some(c) = rest.next() {
            let escaped = c == '\\';
            let Some(c) = (if escaped { rest.next() } else { Some(c) }) else {
                break;
            };
            if c == '\r' {
                rest.next_if_eq(&'\n');
            }
            match c {
                // The text goes on with the next line as if there was no line end.
                _ if escaped && is_line_end(c) => {}
                _ if escaped => out.extend(['\\', c]),
                '\n' | '\r' => out.push_str("\\n"),
                '\u{2028}' => out.push_str("\\u2028"),
                '\u{2029}' => out.push_str("\\u2029"),
                _ => out.push(c),
            }
        }
        self.replace(range, out);
    }

    /// JSX drops the white space around a line end, and the lines that then have nothing left.
    /// Between the others it puts a space.
    fn jsx_text(&mut self, range: Range) {
        let text = self.of(range);
        if !text.contains(is_line_end) {
            return;
        }
        if text.contains(['\u{2028}', '\u{2029}']) {
            self.impossible = true;
            return;
        }
        let blank = |c: char| matches!(c, ' ' | '\t');
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let last = text.matches('\n').count();
        let lines: Vec<&str> = (text.split('\n').enumerate())
            .map(|(index, line)| {
                let line = match index {
                    0 => line,
                    _ => line.trim_start_matches(blank),
                };
                match index == last {
                    true => line,
                    false => line.trim_end_matches(blank),
                }
            })
            .filter(|line| !line.is_empty())
            .collect();
        let joined = lines.join(" ");
        self.replace(range, joined);
    }

    fn join(&self, range: Range) -> String {
        let mut out = String::new();
        let mut at = range.start;
        for ((start, end), text) in self.edits.range((range.start, 0)..=(range.end, u32::MAX)) {
            // A comment in a text that is written anew.
            if *start < at || *end > range.end {
                continue;
            }
            self.copy(&mut out, Range::new(at, *start));
            out.push_str(text);
            at = *end;
        }
        self.copy(&mut out, Range::new(at, range.end));
        out
    }

    fn copy(&self, out: &mut String, range: Range) {
        out.extend((self.of(range).chars()).map(|c| if is_line_end(c) { ' ' } else { c }));
    }
}

impl<'a> Visit<'a> for Joiner<'_> {
    fn enter_node(&mut self, kind: AstKind<'a>) {
        let range = kind.span();
        match kind {
            AstKind::StringLiteral(_) | AstKind::TemplateElement(_) => self.escape(range),
            AstKind::JSXText(_) => self.jsx_text(range),
            // Tools do not agree on what a line end in here means.
            AstKind::JSXAttribute(node) => {
                if let Some(JSXAttributeValue::StringLiteral(text)) = &node.value {
                    self.impossible |= self.of(text.span).contains(is_line_end);
                }
            }
            // A tag can ask for the template as it is written.
            AstKind::TaggedTemplateExpression(node) => {
                self.impossible |=
                    (node.quasi.quasis.iter()).any(|part| self.of(part.span).contains(is_line_end));
            }
            AstKind::Function(node) if node.body.is_none() => self.end(range),
            AstKind::ExpressionStatement(_)
            | AstKind::Directive(_)
            | AstKind::ReturnStatement(_)
            | AstKind::ThrowStatement(_)
            | AstKind::BreakStatement(_)
            | AstKind::ContinueStatement(_)
            | AstKind::DebuggerStatement(_)
            | AstKind::DoWhileStatement(_)
            | AstKind::PropertyDefinition(_)
            | AstKind::AccessorProperty(_)
            | AstKind::TSTypeAliasDeclaration(_) => self.end(range),
            AstKind::TSPropertySignature(_)
            | AstKind::TSMethodSignature(_)
            | AstKind::TSIndexSignature(_)
            | AstKind::TSCallSignatureDeclaration(_)
            | AstKind::TSConstructSignatureDeclaration(_) => self.end_member(range),
            _ => {}
        }
    }

    fn visit_statement(&mut self, it: &Statement<'a>) {
        // Not for the one in the head of a `for`, which is no statement.
        if let Statement::VariableDeclaration(node) = it {
            self.end(node.span);
        }
        oxc_ast_visit::walk::walk_statement(self, it);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(code: &str) -> Option<String> {
        one_line(code, Path::new("a.tsx"))
    }

    #[test]
    fn line_ends_become_spaces_and_comments_go() {
        assert_eq!(joined("a +\r\n  b").unwrap(), "a +    b");
        assert_eq!(joined("a // b\n && c /* d\n */").unwrap(), "a    && c  ");
        assert_eq!(joined("'//' + a").unwrap(), "'//' + a");
        assert_eq!(joined("a + b").unwrap(), "a + b");
    }

    #[test]
    fn what_ends_with_its_line_gets_a_semicolon() {
        assert_eq!(
            joined("() => {\nlet a = 1\na\n++b\nreturn\na\n}").unwrap(),
            "() => { let a = 1; a; ++b; return; a; }"
        );
        assert_eq!(
            joined("() => { for (let a = 1\n; ; ) if (a) b()\nelse c(); }").unwrap(),
            "() => { for (let a = 1 ; ; ) if (a) b(); else c(); }"
        );
        assert_eq!(
            joined("class {\na\nb = 1\nc() {}\n}").unwrap(),
            "class { a; b = 1; c() {} }"
        );
        assert_eq!(
            joined("() => {\ninterface A {\na: b\nc(): d,\n}\ntype B = A\nfunction e(): A\nfunction e() {}\n}").unwrap(),
            "() => { interface A { a: b; c(): d, } type B = A; function e(): A; function e() {} }"
        );
    }

    #[test]
    fn line_ends_in_texts_are_written_as_escapes() {
        assert_eq!(joined("`a\r\nb${c\n}\\\nd`").unwrap(), "`a\\nb${c }d`");
        assert_eq!(joined("'a\\\nb' + '\u{2028}'").unwrap(), "'ab' + '\\u2028'");
        assert_eq!(joined("a`b\nc`"), None);
        assert_eq!(joined("a`b${\nc}d`").unwrap(), "a`b${ c}d`");
    }

    #[test]
    fn text_in_jsx_keeps_its_meaning() {
        assert_eq!(
            joined("<a>\n  b\n\n  c {d}\n  </a>").unwrap(),
            "<a>b c {d}</a>"
        );
        assert_eq!(joined("<a> b\n// c\n</a>").unwrap(), "<a> b // c</a>");
        assert_eq!(joined("<a b='c\nd' />"), None);
    }

    #[test]
    fn code_is_read_as_it_is_where_it_comes_from() {
        for code in [
            "await a\n+ b",
            "yield a,\nb",
            "super(a,\nb)",
            "super.a(\n)",
            "yield\n+ await",
            "a.#b\n+ c",
            "new.target\n+ c",
        ] {
            assert!(joined(code).is_some(), "{code}");
        }
        assert_eq!(joined("a\n+ )"), None);
    }

    #[test]
    fn a_division_is_not_taken_for_a_regular_expression() {
        let kept = |code: &str| keep_division(code.to_string(), Path::new("a.ts"));
        assert_eq!(kept("a.default / b"), "a[\"default\"] / b");
        assert_eq!(
            kept("(await a).default /= b.new"),
            "(await a)[\"default\"] /= b.new"
        );
        assert_eq!(kept("a?.default / b"), "a?.[\"default\"] / b");
        assert_eq!(kept("a * -b.new / c.do"), "a * -b[\"new\"] / c.do");
        for code in [
            "a.defaults / b",
            "default_ / /a/",
            "a.default * b",
            "f(a.default) / b",
        ] {
            assert_eq!(kept(code), code);
        }
    }

    #[test]
    fn only_what_holds_together_goes_without_brackets() {
        let needs = |code| needs_brackets(code, Path::new("a.ts"));
        for code in ["a", "a.b", "a?.b()", "a[b + c]", "`a`", "undefined"] {
            assert_eq!(needs(code), Some(false), "{code}");
        }
        for code in ["a + b", "-a", "{}", "1", "await a", "a = b"] {
            assert_eq!(needs(code), Some(true), "{code}");
        }
        for code in ["`", "a; b", "a)(b", "a +", "", "/*", "a, b)"] {
            assert_eq!(needs(code), None, "{code}");
        }
    }
}
