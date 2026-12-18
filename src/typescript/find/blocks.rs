//! What runs and what does not: `block` and `branch`.

use super::*;

/// What a `break` or a `continue` can leave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Around {
    Loop,
    Switch,
    /// The label of a loop. Other labels say nothing about a `continue`.
    LoopLabel(String),
}

/// Whether the body of this constructor has to start with a call of `super`: its class gives
/// values to fields, and a call of `super` inside an `if` is then not allowed. Emptying the
/// body needs one around it.
fn has_to_call_super(constructor: &Function<'_>, class_gives_values: bool) -> bool {
    let parameter_fields = (constructor.params.items.iter())
        .any(|p| p.accessibility.is_some() || p.readonly || p.r#override);
    (class_gives_values || parameter_fields) && calls_super(constructor)
}

pub(super) fn calls_super(constructor: &Function<'_>) -> bool {
    let mut search = SuperCall(false);
    if let Some(body) = &constructor.body {
        search.visit_function_body(body);
    }
    search.0
}

/// Whether a class gives a value to a field outside its constructor. A private field does not
/// count, as for Stryker.
pub(super) fn gives_values(class: &Class<'_>) -> bool {
    class.body.body.iter().any(|element| {
        matches!(element, ClassElement::PropertyDefinition(field)
            if field.value.is_some() && !field.key.is_private_identifier())
    })
}

struct SuperCall(bool);

impl<'a> Visit<'a> for SuperCall {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        self.0 |= it.callee.is_super();
        walk::walk_call_expression(self, it);
    }
}

fn is_loop(statement: &Statement<'_>) -> bool {
    match statement {
        Statement::LabeledStatement(inner) => is_loop(&inner.body),
        _ => statement.is_iteration_statement(),
    }
}

impl Finder<'_> {
    pub(super) fn constructor(&mut self, method: &MethodDefinition<'_>) {
        if method.kind.is_constructor() && has_to_call_super(&method.value, self.class_gives_values)
        {
            self.kept_body = method.value.body.as_ref().map(|body| body.span);
        }
    }

    pub(super) fn function_body(&mut self, body: &FunctionBody<'_>) {
        if self.kept_body == Some(body.span) {
            return;
        }
        if let Some(first) = body.statements.first() {
            let insert_at = first.span().start as usize;
            let place = Place::FunctionBody { insert_at };
            self.emptied(body.span, &body.statements, place);
        }
    }

    pub(super) fn block(&mut self, block: &BlockStatement<'_>) {
        let statement = span_of(block.span);
        self.emptied(block.span, &block.body, Place::Statement { statement });
    }

    pub(super) fn static_block(&mut self, block: &StaticBlock<'_>) {
        // Its span starts at the word `static`.
        if let Some(open) = self.word_after(block.span.start + "static".len() as u32, "{") {
            let range = Range::new(open.start, block.span.end);
            let statement = span_of(range);
            self.emptied(range, &block.body, Place::Statement { statement });
        }
    }

    fn emptied(&mut self, range: Range, body: &[Statement<'_>], place: Place) {
        if body.is_empty() {
            return;
        }
        let original = if self.text(range).contains('\n') {
            format!("{{ {} }}", self.first_of(body))
        } else {
            normalise(self.text(range))
        };
        self.emit_full(Mutator::Block, range, original, "{}".to_string(), place);
    }

    /// The first line of some statements, which says which ones they are. All of them would be
    /// all that is nested in them as well.
    fn first_of(&self, body: &[Statement<'_>]) -> String {
        let first = body.first().map_or("", |first| self.text(first.span()));
        let line = normalise(first.lines().next().unwrap_or_default());
        if body.len() > 1 || first.contains('\n') {
            format!("{line} ...")
        } else {
            line
        }
    }

    /// A `case` with statements loses them, so that it goes on with the next one.
    pub(super) fn case(&mut self, case: &SwitchCase<'_>) {
        if case.consequent.is_empty() {
            return;
        }
        let after = (case.test.as_ref()).map_or(case.span.start + "default".len() as u32, |test| {
            test.span().end
        });
        let Some(colon) = self.word_after(after, ":") else {
            return;
        };
        let header = Range::new(case.span.start, colon.end);
        let original = if self.text(case.span).contains('\n') {
            let header = normalise(self.text(header));
            format!("{header} {}", self.first_of(&case.consequent))
        } else {
            normalise(self.text(case.span))
        };
        self.emit_full(
            Mutator::Branch,
            case.span,
            original,
            self.splice(header, &[]),
            Place::MatchCase {
                guard: None,
                colon: colon.start as usize,
            },
        );
    }

    /// `break` and `continue`, each into the other, where both belong to a loop.
    pub(super) fn jump(
        &mut self,
        statement: Range,
        label: Option<&LabelIdentifier<'_>>,
        from: &str,
    ) {
        let allowed = match label {
            // `continue label` is always about a loop.
            Some(label) => {
                from == "continue"
                    || (self.around.iter()).any(|a| *a == Around::LoopLabel(label.name.to_string()))
            }
            None => from == "continue" || self.around.last() == Some(&Around::Loop),
        };
        if !allowed {
            return;
        }
        let to = if from == "break" { "continue" } else { "break" };
        let word = Range::sized(statement.start, from.len() as u32);
        let range = Range::new(
            statement.start,
            label.map_or(word.end, |label| label.span.end),
        );
        self.emit_full(
            Mutator::Branch,
            range,
            normalise(self.text(range)),
            self.splice(range, &[(word, to.to_string())]),
            Place::Statement {
                statement: span_of(statement),
            },
        );
    }

    /// Walks the body of a loop or a switch.
    pub(super) fn inside(&mut self, what: Around, walk: impl FnOnce(&mut Self)) {
        self.around.push(what);
        walk(self);
        self.around.pop();
    }

    pub(super) fn labeled<'a>(&mut self, node: &LabeledStatement<'a>) {
        if is_loop(&node.body) {
            // The loop itself comes last again, so a `break` without a label is its own.
            let label = Around::LoopLabel(node.label.name.to_string());
            self.inside(label, |this| this.visit_statement(&node.body));
        } else {
            self.visit_statement(&node.body);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Block, Branch};

    #[test]
    fn every_filled_block_is_emptied() {
        for src in [
            "function f() { a; }",
            "x = function () { a; };",
            "x = () => { a; };",
            "x = { f() { a; } };",
            "class A { get f() { a; } }",
            "if (b) { a; }",
            "while (b) { a; }",
            "for (;;) { a; }",
            "{ a; }",
            "class A { constructor() { a; } }",
        ] {
            let at = src.find("{ a;").unwrap() + 1;
            assert_eq!(
                made(src, Block),
                [format!("1:{at} {{ a; }} -> {{}}")],
                "{src}"
            );
        }
        assert_eq!(
            made("try { a; } catch { b; } finally { c; }", Block).len(),
            3
        );
        assert_eq!(made("if (a) { b; } else { c; }", Block).len(), 2);
        assert_eq!(
            made("class A { static { a; } }", Block),
            ["1:18 { a; } -> {}"]
        );
    }

    #[test]
    fn an_empty_block_stays() {
        assert!(made("function f() { /* a */ } if (a) {} x = {};", Block).is_empty());
        assert!(made("function f() { 'use strict'; }", Block).is_empty());
    }

    #[test]
    fn a_long_block_is_shown_by_its_first_line() {
        assert_eq!(
            made(
                "function f() {\n  // b\n  if (a) {\n    b;\n  }\n  return c;\n}",
                Block
            ),
            ["1:14 { if (a) { ... } -> {}", "3:10 { b; } -> {}"]
        );
    }

    #[test]
    fn a_constructor_that_has_to_call_super_first_keeps_its_body() {
        for class in [
            "constructor(private a) { super(); }",
            "constructor(readonly a) { super(); }",
            "b = 1; constructor() { super(); }",
            "static b = 1; constructor() { if (a) { super(); } }",
        ] {
            let got = made(&format!("class A extends B {{ {class} }}"), Block);
            assert!(!got.iter().any(|m| m.starts_with("1:4")), "{got:?}");
            assert_eq!(got.len(), usize::from(class.contains("if")), "{got:?}");
        }
        for class in [
            "constructor(a) { super(); }",
            "b; constructor() { super(); }",
            "#b = 1; constructor() { super(); }",
            "b = 1; constructor() { super.c(); }",
            "b = 1; c() { d; }",
        ] {
            let got = made(&format!("class A extends B {{ {class} }}"), Block);
            assert_eq!(got.len(), 1, "{class}");
        }
        let src = "class A extends B { b = 1; constructor(c = () => { d; }) { super(); } }";
        assert_eq!(made(src, Block), ["1:50 { d; } -> {}"]);
        // What stands inside the constructor has nothing to do with it.
        let src = "class A extends B { b = 1; constructor() { super(() => { c; }); } }";
        assert_eq!(made(src, Block), ["1:56 { c; } -> {}"]);
    }

    #[test]
    fn a_switch_case_is_emptied() {
        assert_eq!(
            made(
                "switch (a) { case 1: case (2): b; break; default: { c; } }",
                Branch
            ),
            [
                "1:22 case (2): b; break; -> case (2):",
                "1:42 default: { c; } -> default:",
            ]
        );
        assert_eq!(
            made("switch (a) {\n  case 1 /* : */ : b;\n    c;\n}", Branch),
            ["2:3 case 1 /* : */ : b; ... -> case 1  :"]
        );
    }

    #[test]
    fn break_and_continue_become_each_other_in_a_loop() {
        assert_eq!(
            made("while (a) { if (b) break; continue; }", Branch),
            ["1:20 break -> continue", "1:27 continue -> break"]
        );
        // This one leaves the switch, not the loop.
        assert_eq!(
            made("for (;;) switch (a) { case 1: break; }", Branch),
            ["1:23 case 1: break; -> case 1:"]
        );
        has(
            "for (;;) switch (a) { case 1: continue; }",
            Branch,
            &["1:31 continue -> break"],
        );
        assert_eq!(
            made("a: for (;;) for (;;) { break a; continue a; }", Branch),
            ["1:24 break a -> continue a", "1:33 continue a -> break a"]
        );
        assert!(made("a: { break a; }", Branch).is_empty());
        assert!(made("for (;;) { a: { break a; } }", Branch).is_empty());
        // A function in a loop is not in that loop.
        let src = "for (;;) { f(() => { a: { break a; } switch (b) { default: break; } }); }";
        assert_eq!(made(src, Branch).len(), 1);
    }
}
