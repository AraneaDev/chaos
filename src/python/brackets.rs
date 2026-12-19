//! Puts a replacement in brackets where it would be read in another way without them.
//!
//! This asks the parser and not the rules of precedence, which differ at every place an
//! expression can stand. It only gives the parser the part of the source that decides how the
//! replacement is read: what is in the same brackets, up to the commas or operators around it,
//! or else the statement without its body. Other brackets in that part are emptied. A whole
//! statement can be a table of thousands of entries, or a sum of as many terms.

use crate::mutant::{Mutant, Mutator, Place};
use ruff_python_ast::comparable::ComparableStmt;
use ruff_python_ast::token::{Token, TokenKind, Tokens};
use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{ArgOrKeyword, ExceptHandler, Expr, ExprContext, Stmt};
use ruff_text_size::{Ranged, TextRange, TextSize};
use std::borrow::Cow;
use std::cmp::Reverse;

/// A replacement with more bytes than this gets brackets without a look. Each operator in
/// brackets in brackets holds the text of all that is in it, and reading them all would take
/// the square of it.
const LONG: usize = 10_000;

/// The replacement is shown as the text that goes into the place of the original, and a
/// switch puts it there in brackets. Typed without them it can be another expression, such as
/// `90 - 1` for the `90` of `90 * 86400`. Then it gets them in the report too.
///
/// Once `time_is_up`, the rest get brackets without a look: that is right everywhere.
pub fn put_in_brackets(
    source: &str,
    suite: &[Stmt],
    tokens: &Tokens,
    mutants: &mut [Mutant],
    time_is_up: &dyn Fn() -> bool,
) {
    let mut typed: Vec<&mut Mutant> = mutants.iter_mut().filter(|m| is_typed(source, m)).collect();
    typed.sort_by_key(|mutant| mutant.span.start);
    let parts = Parts::of(source, suite, tokens);
    let mut rest = parts.iter().peekable();
    // The parts that began before the mutant and have not ended, the inner ones last.
    let mut around: Vec<&Part> = Vec::new();
    for mutant in typed {
        let start = mutant.span.start;
        while let Some(part) = rest.next_if(|part| part.range.start().to_usize() <= start) {
            while around
                .last()
                .is_some_and(|p| p.range.end() <= part.range.start())
            {
                around.pop();
            }
            around.push(part);
        }
        let same = mutant.replacement.len() <= LONG
            && !time_is_up()
            && (around.iter().rev())
                .filter(|part| mutant.span.end <= part.range.end().to_usize())
                .find_map(|part| part.reads_the_same(source, mutant))
                // What is tested cannot be read, so it cannot be said to be the same.
                .unwrap_or(false);
        if !same {
            mutant.replacement = format!("({})", mutant.replacement);
        }
    }
}

/// Whether the replacement is an expression that a person would type over the original.
fn is_typed(source: &str, mutant: &Mutant) -> bool {
    mutant.place == Place::Expression
        && mutant.written.is_none()
        && mutant.mutator != Mutator::Call
        && !(is_a_name(&mutant.replacement) && stands_apart(source, mutant))
}

/// Not as the `2` in `1if 2else 3`, where a name would become one with the word after it.
fn stands_apart(source: &str, mutant: &Mutant) -> bool {
    let is_of_a_word = |c: char| c.is_alphanumeric() || c == '_';
    let (before, after) = (&source[..mutant.span.start], &source[mutant.span.end..]);
    !before.ends_with(is_of_a_word) && !after.starts_with(is_of_a_word)
}

/// A name, or names with dots: it reads the same wherever it stands apart.
fn is_a_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '.')
}

/// A part of the source that reads the same between `before` and `after` as where it stands.
struct Part {
    range: TextRange,
    before: Cow<'static, str>,
    after: Cow<'static, str>,
    /// What stands between the outermost brackets in it, in order. It does not matter for
    /// what is outside of these, and a `0` is valid in each of them.
    brackets: Vec<TextRange>,
}

impl Part {
    /// Whether this is the same with the replacement typed over the span as with it in
    /// brackets. `None` when it is not valid Python in brackets.
    fn reads_the_same(&self, source: &str, mutant: &Mutant) -> Option<bool> {
        let span = TextRange::new(
            TextSize::try_from(mutant.span.start).ok()?,
            TextSize::try_from(mutant.span.end).ok()?,
        );
        let left = self.emptied(source, TextRange::new(self.range.start(), span.start()));
        let right = self.emptied(source, TextRange::new(span.end(), self.range.end()));
        let put = |open: &str, close: &str| {
            let (before, after) = (&*self.before, &*self.after);
            let text = [
                before,
                &left,
                open,
                &mutant.replacement,
                close,
                &right,
                after,
            ];
            crate::python::parse::parse(&text.concat()).ok()
        };
        let tested = put("(", ")")?;
        let Some(typed) = put("", "") else {
            return Some(false);
        };
        let (typed, tested) = (typed.suite(), tested.suite());
        let same = |(a, b)| ComparableStmt::from(a) == ComparableStmt::from(b);
        Some(typed.len() == tested.len() && typed.iter().zip(tested).all(same))
    }

    /// The source in `range`, with a `0` between the brackets that are in it as a whole.
    fn emptied(&self, source: &str, range: TextRange) -> String {
        let mut text = String::new();
        let mut from = range.start();
        let first = self.brackets.partition_point(|b| b.start() < range.start());
        let whole = self.brackets[first..].iter();
        for brackets in whole.take_while(|b| b.end() <= range.end()) {
            text.push_str(&source[TextRange::new(from, brackets.start())]);
            text.push('0');
            from = brackets.end();
        }
        text.push_str(&source[TextRange::new(from, range.end())]);
        text
    }
}

/// Collects the parts of a file. Two of them lie in one another or apart.
struct Parts<'a> {
    source: &'a str,
    tokens: &'a Tokens,
    found: Vec<Part>,
    /// What stands between brackets, for all of them.
    brackets: Vec<TextRange>,
    /// The outermost brackets of the file, in order, also those around an expression.
    outermost: Vec<TextRange>,
    /// Whether what has no brackets of its own can be taken out. In an f-string it cannot:
    /// a `{` or `:` next to it means something else there than in another place.
    bare: bool,
}

impl<'a> Parts<'a> {
    /// In the order of their start, the outer ones first.
    fn of(source: &'a str, suite: &'a [Stmt], tokens: &'a Tokens) -> Vec<Part> {
        let mut parts = Parts {
            source,
            tokens,
            found: Vec::new(),
            brackets: Vec::new(),
            outermost: outermost(tokens),
            bare: true,
        };
        parts.visit_body(suite);
        let Parts {
            mut found,
            mut brackets,
            ..
        } = parts;
        found.sort_by_key(|part| (part.range.start(), Reverse(part.range.end())));
        brackets.sort_by_key(|range| range.start());
        // Each belongs to the innermost part that has the brackets themselves too.
        let mut next = 0;
        let mut around: Vec<usize> = Vec::new();
        for range in brackets {
            while next < found.len() && found[next].range.start() < range.start() {
                let start = found[next].range.start();
                while around
                    .last()
                    .is_some_and(|&p| found[p].range.end() <= start)
                {
                    around.pop();
                }
                around.push(next);
                next += 1;
            }
            let inner = around
                .iter()
                .rev()
                .find(|&&p| range.end() < found[p].range.end());
            if let Some(&part) = inner {
                found[part].brackets.push(range);
            }
        }
        found
    }

    fn add(
        &mut self,
        range: TextRange,
        before: impl Into<Cow<'static, str>>,
        after: impl Into<Cow<'static, str>>,
    ) {
        self.found.push(Part {
            range,
            before: before.into(),
            after: after.into(),
            brackets: Vec::new(),
        });
    }

    /// What stands between brackets, `inside`, which hold `items`. With more than one, each of
    /// them is a part, with `other` for the rest.
    fn add_brackets(
        &mut self,
        inside: TextRange,
        items: impl Iterator<Item = TextRange>,
        (open, other, close): (&'static str, &'static str, &'static str),
    ) {
        let items: Vec<TextRange> = items.collect();
        self.brackets.push(inside);
        if items.len() < 2 {
            self.add(inside, open, close);
            return;
        }
        let mut start = inside.start();
        for item in items {
            let end = self.comma_after(item.end(), inside.end());
            let until = end.map_or(inside.end(), |comma| comma.start());
            self.add(TextRange::new(start, until), other, close);
            start = end.map_or(inside.end(), |comma| comma.end());
        }
    }

    /// What was just added are the names that get a value, where a `0` is not valid.
    fn keep_targets(&mut self, context: ExprContext) {
        if !context.is_load() {
            self.brackets.pop();
        }
    }

    /// The comma after an item that ends at `at`.
    fn comma_after(&self, at: TextSize, limit: TextSize) -> Option<TextRange> {
        let next = self.token_after(at)?;
        (next.kind() == TokenKind::Comma && next.start() < limit).then(|| next.range())
    }

    /// The token after an expression that ends at `at`, behind the brackets around it and the
    /// comments that can still follow it.
    fn token_after(&self, at: TextSize) -> Option<&'a Token> {
        let mut next = self.tokens.after(at).iter();
        next.find(|token| !token.kind().is_trivia() && token.kind() != TokenKind::Rpar)
    }

    /// The operands of operators. What is around an operator binds less than it does, so a
    /// replacement that reads the same next to it does so further on as well.
    fn add_operands(&mut self, expr: &'a Expr) {
        // Only in brackets can a line end anywhere.
        let (open, close) = if self.is_in_brackets(expr.start()) {
            ("x = (", ")\n")
        } else {
            ("x = ", "\n")
        };
        match expr {
            Expr::BinOp(of) => {
                if let Some(operator) = self.token_after(of.left.end()) {
                    let sign = of.op.as_str();
                    let left = TextRange::new(of.start(), operator.start());
                    self.add(left, open, format!(" {sign} 0{close}"));
                    let right = TextRange::new(operator.end(), of.end());
                    self.add(right, format!("{open}0 {sign} "), close);
                }
            }
            Expr::BoolOp(of) => {
                let sign = of.op.as_str();
                let mut start = of.start();
                for value in &of.values {
                    let operator = self.token_after(value.end());
                    let operator = operator.filter(|token| token.start() < of.end());
                    let end = operator.map_or(of.end(), Ranged::start);
                    let (before, after) = (format!("{open}0 {sign} "), format!(" {sign} 0{close}"));
                    self.add(TextRange::new(start, end), before, after);
                    start = operator.map_or(of.end(), Ranged::end);
                }
            }
            Expr::UnaryOp(of) => {
                if let Some(operator) = self.tokens.after(of.start()).first() {
                    let operand = TextRange::new(operator.end(), of.end());
                    self.add(operand, format!("{open}{} ", of.op.as_str()), close);
                }
            }
            _ => {}
        }
    }

    fn is_in_brackets(&self, at: TextSize) -> bool {
        let before = self.outermost.partition_point(|b| b.start() < at);
        before > 0 && at < self.outermost[before - 1].end()
    }

    /// The white space before `at` on its line, `None` when something else stands there.
    fn indentation(&self, at: TextSize) -> Option<&'a str> {
        let before = &self.source[..at.to_usize()];
        let line = &before[before.rfind(['\n', '\r']).map_or(0, |end| end + 1)..];
        line.chars().all(char::is_whitespace).then_some(line)
    }

    /// What makes a line with the indentation that it has at `at` valid.
    fn block(&self, at: TextSize) -> String {
        match self.indentation(at) {
            Some(spaces) if !spaces.is_empty() => format!("if 1:\n{spaces}"),
            _ => String::new(),
        }
    }

    /// A statement or clause up to its body, for which a `0` stands.
    fn add_header(&mut self, start: TextSize, body: &[Stmt], before: String) {
        if let Some(first) = body.first() {
            self.add(TextRange::new(start, first.start()), before, "0\n");
        }
    }
}

fn outermost(tokens: &Tokens) -> Vec<TextRange> {
    let mut found = Vec::new();
    let (mut depth, mut start) = (0_usize, TextSize::new(0));
    for token in tokens {
        match token.kind() {
            TokenKind::Lpar | TokenKind::Lsqb | TokenKind::Lbrace => {
                if depth == 0 {
                    start = token.start();
                }
                depth += 1;
            }
            TokenKind::Rpar | TokenKind::Rsqb | TokenKind::Rbrace => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    found.push(TextRange::new(start, token.end()));
                }
            }
            _ => {}
        }
    }
    found
}

/// Without the bracket at each end.
fn inside(range: TextRange) -> TextRange {
    let one = TextSize::new(1);
    TextRange::new(range.start() + one, range.end() - one)
}

impl<'a> Visitor<'a> for Parts<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        let start = stmt.start();
        match stmt {
            Stmt::FunctionDef(def) => self.add_header(start, &def.body, self.block(start)),
            Stmt::ClassDef(def) => self.add_header(start, &def.body, self.block(start)),
            Stmt::For(of) => self.add_header(start, &of.body, String::new()),
            Stmt::While(of) => self.add_header(start, &of.body, String::new()),
            Stmt::With(of) => self.add_header(start, &of.body, String::new()),
            Stmt::If(of) => {
                self.add_header(start, &of.body, String::new());
                for clause in of.elif_else_clauses.iter().filter(|c| c.test.is_some()) {
                    // An `elif` without its first two letters is an `if`.
                    let start = clause.start() + TextSize::new(2);
                    self.add_header(start, &clause.body, String::new());
                }
            }
            Stmt::Match(of) => {
                if let Some(first) = of.cases.first() {
                    let subject = TextRange::new(start, first.start());
                    self.add(subject, "", "case _: 0\n");
                }
                for case in &of.cases {
                    let spaces = self.indentation(case.start()).unwrap_or(" ");
                    let before = format!("match 0:\n{spaces}");
                    self.add_header(case.start(), &case.body, before);
                }
            }
            Stmt::Try(of) => {
                for ExceptHandler::ExceptHandler(handler) in &of.handlers {
                    let start = handler.start();
                    let spaces = self.indentation(start).unwrap_or_default();
                    let before = format!("{}try: 0\n{spaces}", self.block(start));
                    self.add_header(start, &handler.body, before);
                }
            }
            _ => self.add(stmt.range(), "", "\n"),
        }
        visitor::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        let bare = self.bare;
        let ranges = |items: &[Expr]| -> Vec<TextRange> { items.iter().map(Expr::range).collect() };
        match expr {
            Expr::List(of) => {
                let items = ranges(&of.elts).into_iter();
                self.add_brackets(inside(of.range), items, ("[", "[0, ", "]"));
                self.keep_targets(of.ctx);
            }
            Expr::Set(of) => {
                let items = ranges(&of.elts).into_iter();
                self.add_brackets(inside(of.range), items, ("{", "{0, ", "}"));
            }
            Expr::Dict(of) => {
                let items = of.items.iter().map(Ranged::range);
                self.add_brackets(inside(of.range), items, ("{", "{0: 0, ", "}"));
            }
            Expr::Tuple(of) if of.parenthesized => {
                let items = ranges(&of.elts).into_iter();
                self.add_brackets(inside(of.range), items, ("(", "(0, ", ")"));
                self.keep_targets(of.ctx);
            }
            Expr::Tuple(of) if bare => {
                let items = ranges(&of.elts).into_iter();
                self.add_brackets(of.range, items, ("x = ", "x = 0, ", "\n"));
                // It has none of its own.
                self.brackets.pop();
            }
            Expr::Call(of) => {
                let items = of
                    .arguments
                    .iter_source_order()
                    .map(|argument| match argument {
                        ArgOrKeyword::Arg(value) => value.range(),
                        ArgOrKeyword::Keyword(keyword) => keyword.range(),
                    });
                self.add_brackets(inside(of.arguments.range), items, ("f(", "f(0, ", ")"));
            }
            Expr::Subscript(of) => {
                let next = self.tokens.after(of.value.end()).iter();
                let open = next.take_while(|token| token.end() < of.end());
                if let Some(open) = open.into_iter().find(|t| t.kind() == TokenKind::Lsqb) {
                    let inside = TextRange::new(open.end(), of.end() - TextSize::new(1));
                    let items = match &*of.slice {
                        Expr::Tuple(tuple) if !tuple.parenthesized => ranges(&tuple.elts),
                        _ => Vec::new(),
                    };
                    self.add_brackets(inside, items.into_iter(), ("x[", "x[0, ", "]"));
                }
                // The tuple in it is taken care of.
                self.bare = false;
            }
            Expr::ListComp(of) => {
                self.add_brackets(inside(of.range), std::iter::empty(), ("[", "", "]"));
            }
            Expr::SetComp(of) => {
                self.add_brackets(inside(of.range), std::iter::empty(), ("{", "", "}"));
            }
            Expr::DictComp(of) => {
                self.add_brackets(inside(of.range), std::iter::empty(), ("{", "", "}"));
            }
            Expr::FString(_) | Expr::TString(_) => self.bare = false,
            _ if bare => self.add_operands(expr),
            _ => {}
        }
        visitor::walk_expr(self, expr);
        self.bare = bare;
    }
}

#[cfg(test)]
mod tests {
    use super::put_in_brackets;
    use crate::mutant::{Mutant, Mutator, Place};
    use crate::python::find::{FindOptions, find_mutants, find_mutants_until};
    use ruff_python_ast::comparable::ComparableStmt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn found(source: &str) -> Vec<Mutant> {
        let options = FindOptions {
            strings: true,
            ..FindOptions::default()
        };
        find_mutants(source, &options).map_or_else(|_| Vec::new(), |found| found.mutants)
    }

    fn shown(source: &str, original: &str) -> Vec<String> {
        let found = found(source).into_iter();
        let of = found.filter(|m| m.original == original && m.mutator != Mutator::Call);
        of.map(|m| m.replacement).collect()
    }

    #[test]
    fn a_line_break_that_loses_its_brackets_gets_them_back() {
        for (source, original, replacement) in [
            ("y = a and not (b <\n    c)\n", "not (b < c)", "b <\n    c"),
            ("y = a + ~(b +\n    c)\n", "~(b + c)", "b +\n    c"),
            ("y = 1 - -(b +\n    c)\n", "-(b + c)", "b +\n    c"),
        ] {
            let shown = shown(source, original);
            let with = format!("({replacement})");
            assert!(shown.contains(&with), "{source}: {shown:?}");
            assert!(!shown.iter().any(|s| s == replacement), "{shown:?}");
        }
        // In brackets that stay, the break needs no others.
        let shown = shown("y = (a and not (b <\n    c))\n", "not (b < c)");
        assert!(shown.iter().any(|s| s == "b <\n    c"), "{shown:?}");
    }

    #[test]
    fn a_name_does_not_grow_together_with_the_word_next_to_it() {
        for (source, original) in [
            ("x = 1if 2else 3\n", "2"),
            ("if a:\n    x = 1if 2else 3\n", "2"),
        ] {
            let shown = shown(source, original);
            assert!(shown.contains(&"(True)".to_string()), "{shown:?}");
            assert!(!shown.contains(&"True".to_string()), "{shown:?}");
        }
        assert!(shown("x = 1 if 2 else 3\n", "2").contains(&"True".to_string()));
    }

    /// Whether the whole file is the same program with `text` typed over the span as with it
    /// in brackets. `None` when it is no program in brackets.
    fn reads_the_same(source: &str, m: &Mutant, text: &str) -> Option<bool> {
        let put = |text: &str| {
            let (before, after) = (&source[..m.span.start], &source[m.span.end..]);
            ruff_python_parser::parse_module(&format!("{before}{text}{after}"))
        };
        let tested = put(&format!("({text})")).ok()?;
        let Ok(typed) = put(text) else {
            return Some(false);
        };
        let same = typed.suite().len() == tested.suite().len()
            && (typed.suite().iter().zip(tested.suite()))
                .all(|(a, b)| ComparableStmt::from(a) == ComparableStmt::from(b));
        Some(same)
    }

    /// The text without the brackets that were put around all of it, if they were.
    fn bare(text: &str) -> Option<&str> {
        let inner = text.strip_prefix('(')?.strip_suffix(')')?;
        let mut depth = 1;
        for c in inner.chars() {
            depth += i32::from(c == '(') - i32::from(c == ')');
            if depth == 0 {
                return None;
            }
        }
        Some(inner)
    }

    /// Checks every expression that is typed: what is shown is what is tested, and it has no
    /// brackets that do nothing. Gives how many there were.
    fn check(name: &str, source: &str) -> usize {
        let mut count = 0;
        for m in &found(source) {
            if m.place != Place::Expression || m.written.is_some() || m.mutator == Mutator::Call {
                continue;
            }
            count += 1;
            let at = format!(
                "{name}:{}:{} {} -> {}",
                m.line, m.column, m.original, m.replacement
            );
            assert_eq!(
                reads_the_same(source, m, &m.replacement),
                Some(true),
                "{at}"
            );
            // What was in brackets in the source keeps them.
            if let Some(inner) = bare(&m.replacement)
                && !m.original.starts_with('(')
            {
                assert_ne!(reads_the_same(source, m, inner), Some(true), "{at}");
            }
        }
        count
    }

    const PLACES: [&str; 28] = [
        "x = [1 * 2, 3, -a ** 4, (5), (6 + 7) * 8, *b | c, (9, 10)]\n",
        "x = {1, 2 * 3, (4), *a, (b := 5), }\n",
        "x = {1: 2 * 3, 'a': 4 ** 5, **d, (6): (7), a if b else c: 8,  # why, not\n 9: 10}\n",
        "f(1, 2 * 3, *a, k=4 * 5, l=(6), **d)\nf(x * 2 for x in y if x > 1)\nf(k=1 * 2)\n",
        "(f)(1 * 2, 3)\n(a[0])[1 * 2, 3:4 * 5, ::6, *b, *c | d]\na[1, 2]\na[1 * 2]\na[1 * 2:3]\n",
        "x = 1, 2 * 3, (4), -5 ** 6\nx = (1), 2\nx = 1 * 2,\n",
        "def f():\n    return 1, 2 * 3\ndef g():\n    x = yield 1, 2 * 3\n    yield (4, 5)\n",
        "for i in 1, 2 * 3, a if b else c:\n    pass\nelse:\n    x = 4 * 5\n",
        "if a == 1 * 2: x = 3\nelif a == 4 * 5 or b:\n    pass\nelif not c: pass\nelse:\n    y = 6\n",
        "def f():\n  if a:\n    if a == 1 * 2:  # why\n\n      x = 3\n    elif a == 4 * 5: pass\n",
        "try: x = 1 * 2\nexcept (A, B[1 * 2]): pass\nexcept C if a > 1 else D:\n    pass\n",
        "def f():\n  try:\n    pass\n  except A[1 * 2, 3]:\n    raise\n  finally: x = 4 * 5\n",
        "match a * 2, b:\n    case 1 if b > 2 * 3:\n        pass\n    case [x] if x: y = 4 * 5\n",
        "@d(1 * 2)\n@e[3]\ndef f(a=4 * 5, *b, c: int = 6, **d) -> 7 * 8: return 9\n",
        "class A(B[1 * 2], k=3 * 4):\n    @d(5 * 6, 7)\n    class C: x = 8 * 9, 10\n",
        "x = f'{1, 2 * 3}' f'{a[4, 5]!r}' f'{ {6, 7} }{[8, 9 * 10]:>{11 + 12}}' f'{(a, b)}'\n",
        "x = f'{a * 2 = }' + f'{a if b else c}' + f'{f(1, k=2 * 3)}' + rf\"\"\"{\n(4,\n 5)}\"\"\"\n",
        "x = lambda a, b=1 * 2: (a, b * 3)\ny = [lambda a, b: a * 4, 5]\nz = {lambda a, b: a, 6}\n",
        "x = [i * 2 for i in (1, 2 * 3) if i > 4 and i < 5]\ny = {a: b * 6 for a, b in c}\n",
        "x = [1,  # one, [two\n  2 * 3  # (three\n  , 4\n]\n",
        "x = (1 * 2, [3, {4: 5, 6: (7, 8 ** 9)}], f(10)(11, 12 * 13)[14, 15])\n",
        "x = 1 * 2; y = 3, 4 * 5; z[6, 7 * 8] = a \\\n  * 9\nassert a < 10, (11, 12)\n",
        "while (a, 1 * 2) != b: a += 3 * 4\nwith a[1, 2] as b, c(3 * 4): x = not a, 5\n",
        "x = [1 + 2 * [3 - 4, [5 ** 6] * 7][8 % 9] + (10 - 11)] * f(12)[13:14] ** {15: 16}[15]\n",
        "x = -(a, b)[0] * [i for i in c][1] + {i for i in c}.d(*e, **f) / {i: 2 for i in c}[3]\n",
        "for (a, b) in c(d):\n    (a, [b, c]), x[1] = d * 2\nwith a * 2 as (b, c): del (b, c)\n",
        "[(a, b) for (a, b) in c * 2 if a]\n",
        "x = a or b or not c, a < b < c, a is not b\nprint(not a, a and b or c, -(-a), end='')\n",
    ];

    #[test]
    fn what_is_shown_is_what_is_tested_in_every_kind_of_place() {
        for source in PLACES {
            assert!(ruff_python_parser::parse_module(source).is_ok(), "{source}");
            assert!(check(source, source) > 0, "{source}");
        }
    }

    /// Numbers that look random and are the same in every run.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, sides: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % sides as u64) as usize
        }
    }

    /// An expression in which `@` stands for other ones, up to `depth` in one another.
    fn any_expression(dice: &mut Dice, depth: usize) -> String {
        const SHAPES: [&str; 40] = [
            "a",
            "7",
            "'s'",
            "@ + @",
            "@ - @",
            "@ * @",
            "@ ** @",
            "@ | @",
            "@ << @",
            "@ // @",
            "@ and @",
            "@ or @",
            "@ and @ and @",
            "not @",
            "-@",
            "~@",
            "@ < @",
            "@ == @ != @",
            "@ if @ else @",
            "lambda: @",
            "lambda a, b=@: @",
            "(@)",
            "(@, @)",
            "[@, @]",
            "[@]",
            "{@: @, **@}",
            "{@, @}",
            "f(@)",
            "f(@, k=@)",
            "a[@]",
            "a[@, @:@]",
            "(@).b",
            "(yield @)",
            "[@ for a in @ if @]",
            "(a := @)",
            "await @",
            "f'{@}'",
            "f'{@ + @:>5}'",
            "(@) * (@)",
            "@ in @",
        ];
        let shape = SHAPES[dice.roll(if depth == 0 { 3 } else { SHAPES.len() })];
        let mut text = String::new();
        for part in shape.split_inclusive('@') {
            text.push_str(part.trim_end_matches('@'));
            if part.ends_with('@') {
                text.push_str(&any_expression(dice, depth - 1));
            }
        }
        text
    }

    #[test]
    fn any_expression_in_the_place_of_any_other_is_shown_as_it_is_tested() {
        let mut dice = Dice(2026);
        let (mut bracketed, mut plain) = (0, 0);
        while bracketed + plain < 20_000 {
            let place = [
                "x = @\n",
                "x = @, 1\n",
                "return @\n",
                "@\n",
                "if @: pass\n",
                "f(@, 2)\n",
                "for (a, b) in @: c\n",
                "(a, b), [c] = @\n",
            ];
            let source = place[dice.roll(place.len())].replace('@', &any_expression(&mut dice, 4));
            let Ok(parsed) = ruff_python_parser::parse_module(&source) else {
                continue;
            };
            // Any change will do for the place, and any text for the replacement.
            let mut mutants = found(&source);
            mutants.retain(|m| m.place == Place::Expression && m.written.is_none());
            for mutant in &mut mutants {
                mutant.mutator = Mutator::Number;
                mutant.replacement = any_expression(&mut dice, 2);
            }
            let before: Vec<String> = mutants.iter().map(|m| m.replacement.clone()).collect();
            put_in_brackets(
                &source,
                parsed.suite(),
                parsed.tokens(),
                &mut mutants,
                &|| false,
            );
            for (mutant, text) in mutants.iter().zip(&before) {
                // No mutant has a replacement that is no expression.
                let Some(same) = reads_the_same(&source, mutant, text) else {
                    continue;
                };
                let shown = &mutant.replacement;
                assert_eq!(shown == text, same, "{source}{} -> {text}", mutant.original);
                *if same { &mut plain } else { &mut bracketed } += 1;
            }
        }
        assert!(bracketed > 2000 && plain > 2000, "{bracketed} {plain}");
    }

    /// The same code with tabs for the first spaces of each line.
    fn with_tabs(source: &str) -> String {
        let lines = source.split_inclusive('\n').map(|line| {
            let text = line.trim_start_matches(' ');
            let width = line.len() - text.len();
            format!("{}{}{text}", "\t".repeat(width / 2), " ".repeat(width % 2))
        });
        lines.collect()
    }

    #[test]
    fn tabs_change_nothing() {
        let source = "class A:\n\tdef f(a):\n\t\tif a > 90 * 2:\n\t\t\tpass\n\t\telif a:\n\t\t\tpass\n\
                      \t\telse:\n\t\t\tpass\n\t@d(1 * 2)\n\tdef g(): pass\n";
        assert!(check("tabs", source) > 0);
        for source in PLACES {
            check(source, &with_tabs(source));
        }
    }

    fn python_files(folder: &Path, skip: &[&str], files: &mut Vec<PathBuf>) {
        let mut entries: Vec<PathBuf> = (std::fs::read_dir(folder).into_iter().flatten())
            .filter_map(|entry| Some(entry.ok()?.path()))
            .collect();
        entries.sort();
        for path in entries {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if skip.contains(&&*name) {
                continue;
            }
            if path.is_dir() {
                python_files(&path, skip, files);
            } else if name.ends_with(".py") {
                files.push(path);
            }
        }
    }

    /// Each change parses the whole file up to four times, so only files of this size.
    const SMALL: usize = 6000;

    #[test]
    fn what_is_shown_is_what_is_tested_in_the_files_of_the_tests() {
        let mut files = Vec::new();
        for folder in ["tests", "bench", "src/python"] {
            let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join(folder);
            python_files(&folder, &[], &mut files);
        }
        assert!(files.len() > 20, "{}", files.len());
        for file in files {
            let source = std::fs::read_to_string(&file).unwrap_or_default();
            if source.len() <= SMALL {
                check(&file.display().to_string(), &source);
                check(&file.display().to_string(), &with_tabs(&source));
            }
        }
    }

    /// The folder of the standard library of the Python that the tests use.
    fn standard_library() -> PathBuf {
        let python = std::env::var_os("CHAOS_TEST_PYTHON").map(PathBuf::from);
        let local = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".cache/chaos-dev/py3.14/bin/python"))
            .filter(|local| local.exists());
        let python = python.or(local).unwrap_or_else(|| "python3".into());
        let code = "import sysconfig; print(sysconfig.get_path('stdlib'))";
        let output = std::process::Command::new(python)
            .args(["-I", "-c", code])
            .output()
            .unwrap();
        PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
    }

    #[test]
    fn what_is_shown_is_what_is_tested_in_the_standard_library() {
        let mut files = Vec::new();
        let skip = ["test", "tests", "idle_test", "site-packages"];
        python_files(&standard_library(), &skip, &mut files);
        let mut checked = 0;
        for file in files {
            let source = std::fs::read_to_string(&file).unwrap_or_default();
            if (1000..SMALL).contains(&source.len()) && checked < 80 {
                let name = file.display().to_string();
                checked += usize::from(check(&name, &source) > 0);
                check(&name, &with_tabs(&source));
            }
        }
        assert!(checked >= 60, "{checked}");
    }

    #[test]
    fn what_was_not_looked_at_has_brackets() {
        let source = "X = [90, 80]\n";
        let looked = || {
            static ASKED: AtomicUsize = AtomicUsize::new(0);
            ASKED.fetch_add(1, Ordering::Relaxed) > 0
        };
        let found = find_mutants_until(source, &FindOptions::default(), &looked).unwrap();
        let numbers = found
            .mutants
            .iter()
            .filter(|m| m.mutator == Mutator::Number);
        let shown: Vec<&str> = numbers.map(|m| m.replacement.as_str()).collect();
        assert_eq!(shown.len(), 4);
        assert!(
            shown[1..].iter().all(|text| bare(text).is_some()),
            "{shown:?}"
        );
    }

    #[test]
    fn what_cannot_be_read_in_brackets_has_them() {
        let source = "X = [90, 80]\n";
        let mut mutants = found(source);
        mutants.retain(|m| m.mutator == Mutator::Number);
        mutants[0].replacement = "90 +".to_string();
        let parsed = ruff_python_parser::parse_module(source).unwrap();
        put_in_brackets(
            source,
            parsed.suite(),
            parsed.tokens(),
            &mut mutants,
            &|| false,
        );
        assert_eq!(mutants[0].replacement, "(90 +)");
        assert_eq!(mutants[1].replacement, "90 - 1");
    }

    /// `count` numbers, one on each line.
    fn table(start: &str, count: usize, end: &str) -> String {
        let rows: String = (0..count).map(|n| format!("    {n},\n")).collect();
        format!("{start}{rows}{end}")
    }

    #[test]
    fn the_time_grows_with_the_file_and_not_with_its_square() {
        const COUNT: usize = 6000;
        let dict: String = (0..COUNT).map(|n| format!("    'k{n}': {n},\n")).collect();
        let line: Vec<String> = (0..COUNT).map(|n| n.to_string()).collect();
        let ladder: String = (1..COUNT / 4)
            .map(|n| format!("elif a == {n}:\n    b = {n}\n"))
            .collect();
        for (name, source) in [
            ("dict", format!("X = {{\n{dict}}}\n")),
            ("list", table("X = [\n", COUNT, "]\n")),
            ("call", table("f(\n", COUNT, ")\n")),
            ("tuple", format!("X = {}\n", line.join(", "))),
            ("index", format!("a[{}]\n", line.join(", "))),
            ("sum", format!("X = {}\n", line.join(" + "))),
            ("or", format!("X = {}\n", line.join(" or "))),
            ("ladder", format!("if a == 0:\n    b = 0\n{ladder}")),
            (
                "nested",
                format!(
                    "x = {}1{}\n",
                    format!("[{}", "1+".repeat(20)).repeat(100),
                    "]".repeat(100)
                ),
            ),
            (
                "body",
                format!("if a == 0:\n{}", "    b = 1\n".repeat(COUNT)),
            ),
        ] {
            let began = Instant::now();
            let count = found(&source).len();
            let took = began.elapsed();
            assert!(count >= COUNT / 4, "{name}: {count}");
            // A debug build on a busy machine. The square took more than a minute.
            assert!(took < Duration::from_secs(60), "{name}: {took:?}");
        }
    }
}
