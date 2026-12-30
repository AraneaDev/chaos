//! Loops, and what jumps in them: `loop`.

use super::*;

/// What a `break` can go to.
pub(super) struct Around {
    label: Option<String>,
    is_loop: bool,
}

fn name_of_label(label: Option<&Label>) -> Option<String> {
    label.map(|label| label.name.ident.to_string())
}

impl Finder<'_> {
    fn in_a_loop(&mut self, label: Option<&Label>, body: &Block) {
        self.repeated.push(span_of(body));
        self.around.push(Around {
            label: name_of_label(label),
            is_loop: true,
        });
        // The body of a loop gives nothing.
        self.unit_block(body);
        self.visit_block(body);
        self.around.pop();
    }

    pub(super) fn r#while(&mut self, it: &Expr, node: &ExprWhile) {
        self.repeated.push(span_of(&*node.cond));
        self.tested(&node.cond, true, Some(span_of(it)));
        self.in_a_loop(node.label.as_ref(), &node.body);
    }

    pub(super) fn r#for(&mut self, it: &Expr, node: &ExprForLoop) {
        let over = without_brackets(&node.expr);
        let is_empty = matches!(over, Expr::Array(array) if array.elems.is_empty());
        if !is_empty && !self.too_long(Mutator::Loop, place_of(node.for_token.span)) {
            let place = Place::Statement {
                statement: span_of(it),
            };
            self.emit_at(Mutator::Loop, span_of(over), "[]".to_string(), place);
        }
        self.visit_pat(&node.pat);
        self.visit_expr(&node.expr);
        self.in_a_loop(node.label.as_ref(), &node.body);
    }

    pub(super) fn r#loop(&mut self, node: &ExprLoop) {
        self.in_a_loop(node.label.as_ref(), &node.body);
    }

    pub(super) fn block(&mut self, node: &ExprBlock) {
        self.around.push(Around {
            label: name_of_label(node.label.as_ref()),
            is_loop: false,
        });
        self.visit_block(&node.block);
        self.around.pop();
    }

    /// A `break` that gives a value or leaves a block has no `continue` that fits.
    pub(super) fn r#break(&mut self, it: &Expr, node: &ExprBreak) {
        if let Some(value) = &node.expr {
            self.visit_expr(value);
            return;
        }
        let label = node.label.as_ref().map(|label| label.ident.to_string());
        let target = (self.around.iter().rev()).find(|around| match &label {
            Some(label) => around.label.as_ref() == Some(label),
            None => around.is_loop,
        });
        if target.is_some_and(|target| target.is_loop) {
            self.jump(it, place_of(node.break_token.span), "continue");
        }
    }

    pub(super) fn r#continue(&mut self, it: &Expr, node: &ExprContinue) {
        self.jump(it, place_of(node.continue_token.span), "break");
    }

    fn jump(&mut self, it: &Expr, word: Span, to: &str) {
        let range = span_of(it);
        let text = self.splice(range, &[(word, to.to_string())]);
        self.emit(Mutator::Loop, range, text);
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Condition, Loop};

    #[test]
    fn a_loop_never_runs() {
        for (src, change) in [
            ("while let Some(a) = b {}", "1:7 let Some(a) = b -> false"),
            ("'a: while let a = b {}", "1:11 let a = b -> false"),
            ("for a in b.c() {}", "1:10 b.c() -> []"),
            ("for a in (0..9) {}", "1:11 0..9 -> []"),
        ] {
            assert_eq!(made(src, Loop), [change]);
            let statement = Span {
                start: START,
                end: START + src.len(),
            };
            assert_eq!(one(src, change).place, Place::Statement { statement });
        }
        assert!(made("for a in [] {} loop {}", Loop).is_empty());
    }

    #[test]
    fn a_while_becomes_false_once() {
        let src = "while a {}";
        assert!(made(src, Loop).is_empty());
        let options = FindOptions {
            off: vec![Condition],
            ..FindOptions::default()
        };
        assert_eq!(made_with(src, &options, Loop), ["1:7 a -> false"]);
    }

    #[test]
    fn a_jump_becomes_the_other_one() {
        assert_eq!(
            made("loop { if a { break; } else { continue } }", Loop),
            ["1:15 break -> continue", "1:31 continue -> break"]
        );
        assert_eq!(
            made("'a: loop { loop { break 'a; } }", Loop),
            ["1:19 break 'a -> continue 'a"]
        );
        assert_eq!(
            made("loop { 'a: { break } }", Loop),
            ["1:14 break -> continue"]
        );
    }

    #[test]
    fn a_break_that_no_continue_fits_stays() {
        for src in ["loop { 'a: { break 'a; } }", "a = loop { break 1; };"] {
            assert!(made(src, Loop).is_empty(), "{src}");
        }
    }
}
