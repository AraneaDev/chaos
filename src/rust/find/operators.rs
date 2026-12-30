//! Operators: `arithmetic`, `boundary`, `equality`, `logic`, `sign` and compound assignments.

use super::conditions::has_let;
use super::*;
use crate::mutant::Answer;
use syn::spanned::Spanned;

/// Each of these can take the place of the others of its group.
const GROUPS: [&[&str]; 3] = [&["+", "-", "*", "/", "%"], &["&", "|", "^"], &["<<", ">>"]];

pub(super) fn sign_of(op: &BinOp) -> &'static str {
    match op {
        BinOp::Add(_) => "+",
        BinOp::Sub(_) => "-",
        BinOp::Mul(_) => "*",
        BinOp::Div(_) => "/",
        BinOp::Rem(_) => "%",
        BinOp::And(_) => "&&",
        BinOp::Or(_) => "||",
        BinOp::BitXor(_) => "^",
        BinOp::BitAnd(_) => "&",
        BinOp::BitOr(_) => "|",
        BinOp::Shl(_) => "<<",
        BinOp::Shr(_) => ">>",
        BinOp::Eq(_) => "==",
        BinOp::Lt(_) => "<",
        BinOp::Le(_) => "<=",
        BinOp::Ne(_) => "!=",
        BinOp::Ge(_) => ">=",
        BinOp::Gt(_) => ">",
        BinOp::AddAssign(_) => "+=",
        BinOp::SubAssign(_) => "-=",
        BinOp::MulAssign(_) => "*=",
        BinOp::DivAssign(_) => "/=",
        BinOp::RemAssign(_) => "%=",
        BinOp::BitXorAssign(_) => "^=",
        BinOp::BitAndAssign(_) => "&=",
        BinOp::BitOrAssign(_) => "|=",
        BinOp::ShlAssign(_) => "<<=",
        BinOp::ShrAssign(_) => ">>=",
        _ => "",
    }
}

pub(super) fn is_order(sign: &str) -> bool {
    matches!(sign, "<" | "<=" | ">" | ">=")
}

pub(super) fn is_equality(sign: &str) -> bool {
    matches!(sign, "==" | "!=")
}

/// What takes the place of a comparison, the changes that tell most first, as in `python::find`.
fn comparisons_for(sign: &str) -> &'static [&'static str] {
    match sign {
        "<" => &["<=", "==", ">", ">="],
        "<=" => &["<", "==", ">", ">="],
        ">" => &[">=", "==", "<", "<="],
        ">=" => &[">", "==", "<", "<="],
        "==" => &["!="],
        "!=" => &["=="],
        _ => &[],
    }
}

fn is_text(it: &Expr) -> bool {
    matches!(without_brackets(it), Expr::Lit(node) if matches!(node.lit, Lit::Str(_)))
}

/// Whether a `+` puts texts together: one of them stands right next to it.
fn joins_text(node: &ExprBinary) -> bool {
    let before = match without_brackets(&node.left) {
        Expr::Binary(left) => &left.right,
        _ => &node.left,
    };
    is_text(before) || is_text(&node.right)
}

/// What the sides of this operator are for.
fn side_role(op: &BinOp) -> Role {
    match op {
        BinOp::Or(_) => Role::OrSide,
        _ => Role::AndSide,
    }
}

/// Whether this is a row of `&&` or `||` itself, the one that a side with this role is in.
fn is_row(it: &Expr, role: Role) -> bool {
    matches!(without_brackets(it), Expr::Binary(node)
        if matches!(node.op, BinOp::And(_) | BinOp::Or(_)) && side_role(&node.op) == role)
}

/// The sides of a row such as `a && b && c`, with or without brackets in it.
fn row_of<'e>(it: &'e Expr, role: Role, all: &mut Vec<&'e Expr>) {
    match without_brackets(it) {
        Expr::Binary(node) if is_row(it, role) => {
            row_of(&node.left, role, all);
            row_of(&node.right, role, all);
        }
        _ => all.push(it),
    }
}

impl Finder<'_> {
    pub(super) fn binary(&mut self, it: &Expr, node: &ExprBinary, role: Role) {
        let sign = sign_of(&node.op);
        let is_logical = matches!(sign, "&&" | "||");
        let is_comparison = is_order(sign) || is_equality(sign);
        // Anywhere else it is a part of what is noted already.
        if (is_logical || is_comparison) && matches!(role, Role::Value | Role::Negated) {
            self.note_tests(it);
        }
        if is_logical {
            self.logical(it, node, sign, role);
        } else if is_comparison {
            self.comparison(it, node, sign, role);
        } else {
            self.calculation(it, node, sign);
        }
        // What a comparison gives holds on to nothing.
        let whole = (is_comparison && !self.is_long()).then(|| span_of(it));
        self.operators += 1;
        for side in [&node.left, &node.right] {
            if is_logical {
                self.role = side_role(&node.op);
            }
            if is_comparison {
                self.in_place(whole, side);
            } else {
                // The left of `a += b`. For a calculation it makes no difference: what it takes
                // is copied or a value of its own.
                self.is_place =
                    !is_logical && sign.ends_with('=') && std::ptr::eq(side, &node.left);
                self.visit_expr(side);
            }
        }
        self.operators -= 1;
    }

    /// Both sides get brackets, so that the new operator is on what the old one was on.
    fn typed(&self, node: &ExprBinary, sign: &str) -> String {
        let [left, right] = [&node.left, &node.right].map(|side| self.bare(side));
        format!("({left}) {sign} ({right})")
    }

    fn calculation(&mut self, it: &Expr, node: &ExprBinary, sign: &str) {
        let at = place_of(node.op.span());
        // `&&` and `||` do not come here.
        let (kind, op) = match sign.strip_suffix('=') {
            Some(op) => (Mutator::Assignment, op),
            None => (Mutator::Arithmetic, sign),
        };
        let Some(group) = GROUPS.iter().find(|group| group.contains(&op)) else {
            return;
        };
        if op == "+" && joins_text(node) {
            return self.skip(kind, at, ADDS_TEXT);
        }
        if self.too_long(kind, at) {
            return;
        }
        let range = span_of(it);
        for new in group.iter().filter(|new| **new != op) {
            let text = if kind == Mutator::Assignment {
                self.splice(range, &[(at, format!("{new}="))])
            } else {
                self.typed(node, new)
            };
            self.emit(kind, range, text);
        }
    }

    fn comparison(&mut self, it: &Expr, node: &ExprBinary, sign: &'static str, role: Role) {
        let at = place_of(node.op.span());
        let kind = if is_order(sign) {
            Mutator::Boundary
        } else {
            Mutator::Equality
        };
        let long = self.too_long(kind, at);
        if self.too_long(Mutator::Condition, at) || long {
            return;
        }
        let range = span_of(it);
        for new in comparisons_for(sign) {
            self.compared = Some((sign, new));
            let text = self.typed(node, new);
            self.emit(kind, range, text);
            self.compared = None;
        }
        self.constants(range, role);
    }

    fn logical(&mut self, it: &Expr, node: &ExprBinary, sign: &str, role: Role) {
        let at = place_of(node.op.span());
        let long = self.too_long(Mutator::Logic, at);
        if self.too_long(Mutator::Condition, at) || long {
            return;
        }
        let side_role = side_role(&node.op);
        let new = if sign == "&&" { "||" } else { "&&" };
        let with_let = has_let(it);
        if with_let {
            self.skip(Mutator::Logic, at, LET);
        } else {
            let range = span_of(it);
            let text = self.typed(node, new);
            self.emit_as(Answer::OtherRow, Mutator::Logic, range, text);
            if role != side_role {
                let mut row = Vec::new();
                row_of(it, side_role, &mut row);
                let sides: Vec<_> = (row.iter())
                    .map(|side| format!("({})", self.bare(side)))
                    .collect();
                // With two of them this is the change above.
                let text = sides.join(&format!(" {new} "));
                self.emit_as(Answer::OtherRow, Mutator::Logic, range, text);
            }
            self.constants(range, role);
            self.sides_turned_around(it, range, role, side_role);
        }
        for side in [&node.left, &node.right] {
            if !is_row(side, side_role) {
                self.turned_around(side);
            }
        }
    }

    /// A `!` in front of the whole of a row of `&&` or of `||`, and of all of its sides.
    fn sides_turned_around(&mut self, it: &Expr, range: Span, role: Role, side_role: Role) {
        if role == side_role {
            return;
        }
        if role == Role::Value {
            self.turned_around(it);
        }
        let mut row = Vec::new();
        row_of(it, side_role, &mut row);
        let edits: Vec<(Span, String)> = (row.into_iter())
            .filter(|side| !matches!(without_brackets(side), Expr::Lit(_)))
            .map(|side| (span_of(side), self.opposite(side)))
            .collect();
        // With one of them it is that side alone.
        if edits.len() > 1 {
            let text = self.splice(range, &edits);
            self.emit_as(Answer::SidesNot, Mutator::Condition, range, text);
        }
    }

    /// `!x`, or `x` when it is that already.
    fn opposite(&self, side: &Expr) -> String {
        match without_brackets(side) {
            // What stands behind a `!` needs no brackets it does not have.
            Expr::Unary(node) if matches!(node.op, UnOp::Not(_)) => {
                self.splice(span_of(&*node.expr), &[])
            }
            other => self.negation(other),
        }
    }

    pub(super) fn unary(&mut self, it: &Expr, node: &ExprUnary) {
        let (kind, at) = match &node.op {
            UnOp::Not(sign) => (Mutator::Logic, place_of(sign.span())),
            UnOp::Neg(sign) => (Mutator::Sign, place_of(sign.span())),
            _ => {
                self.visit_expr(&node.expr);
                return;
            }
        };
        let number = match without_brackets(&node.expr) {
            Expr::Lit(literal) if kind == Mutator::Sign => Some(&literal.lit),
            _ => None,
        };
        // A whole zero is the same with and without a sign. `-0.0` has other bits than `0.0`.
        let is_zero = number.is_some_and(literals::is_whole_zero);
        if !is_zero && !self.too_long(kind, at) {
            let text = self.bare(&node.expr);
            self.answer = (kind == Mutator::Logic).then_some(Answer::Not);
            self.emit(kind, span_of(it), text);
            self.answer = None;
        }
        if let Some(number) = number {
            // The sign and the number are one number.
            if !self.too_long(Mutator::Number, at) {
                self.number(span_of(it), number, true);
            }
            return;
        }
        self.operators += 1;
        if kind == Mutator::Logic {
            // Two of them are none.
            self.role = Role::Negated;
        }
        self.visit_expr(&node.expr);
        self.operators -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Arithmetic, Assignment, Boundary, Equality, Logic, Sign};

    #[test]
    fn a_calculation_becomes_every_other_one_of_its_group() {
        for group in GROUPS {
            for op in group {
                let expected: Vec<_> = (group.iter().filter(|new| *new != op))
                    .map(|new| format!("1:5 a {op} b -> (a) {new} (b)"))
                    .collect();
                assert_eq!(made(&format!("x = a {op} b;"), Arithmetic), expected);
            }
        }
    }

    #[test]
    fn operands_keep_their_order() {
        let changes = made("x = a + b * c;", Arithmetic);
        assert!(changes.contains(&"1:5 a + b * c -> (a) * (b * c)".to_string()));
        assert!(changes.contains(&"1:9 b * c -> (b) + (c)".to_string()));
        assert_eq!(
            made("x = (a | b) as u8 & !c;", Arithmetic)[0],
            "1:5 (a | b) as u8 & !c -> ((a | b) as u8) | (!c)"
        );
    }

    #[test]
    fn a_text_is_only_added() {
        for src in [
            "x = a + \"b\";",
            "x = \"a\".to_string() + \"b\" + c;",
            "x += \"b\";",
        ] {
            assert!(made(src, Arithmetic).is_empty(), "{src}");
            assert!(made(src, Assignment).len() < 2, "{src}");
            let noted = skipped(src);
            assert!(
                !noted.is_empty() && noted.iter().all(|s| s.3 == ADDS_TEXT),
                "{noted:?}"
            );
        }
    }

    #[test]
    fn a_comparison_becomes_the_other_ones() {
        for (op, others) in [
            ("<", ["<=", "==", ">", ">="]),
            ("<=", ["<", "==", ">", ">="]),
            (">", [">=", "==", "<", "<="]),
            (">=", [">", "==", "<", "<="]),
        ] {
            let expected = others.map(|new| format!("1:5 a {op} b -> (a) {new} (b)"));
            assert_eq!(made(&format!("x = a {op} b;"), Boundary), expected);
        }
        assert_eq!(made("x = a == b;", Equality), ["1:5 a == b -> (a) != (b)"]);
        assert_eq!(made("x = a != b;", Equality), ["1:5 a != b -> (a) == (b)"]);
        let m = one("x = a < b;", "1:5 a < b -> (a) <= (b)");
        assert_eq!(m.compared, Some(("<", "<=")));
        assert_eq!(one("x = a + b;", "1:5 a + b -> (a) - (b)").compared, None);
    }

    #[test]
    fn logic_changes_one_at_a_time_and_all() {
        assert_eq!(made("x = a && b;", Logic), ["1:5 a && b -> (a) || (b)"]);
        assert_eq!(
            made("x = a || b || (c || d);", Logic),
            [
                "1:5 a || b || (c || d) -> (a || b) && (c || d)",
                "1:5 a || b || (c || d) -> (a) && (b) && (c) && (d)",
                "1:5 a || b -> (a) && (b)",
                "1:16 c || d -> (c) && (d)",
            ]
        );
        assert_eq!(
            made("x = a && b || c;", Logic),
            [
                "1:5 a && b || c -> (a && b) && (c)",
                "1:5 a && b -> (a) || (b)",
            ]
        );
    }

    #[test]
    fn logic_with_a_let_is_noted() {
        let src = "if a && b && let Some(c) = d {}";
        assert_eq!(made(src, Logic), ["1:4 a && b -> (a) || (b)"]);
        assert_eq!(skipped(src), [(1, "&&".to_string(), Logic, LET)]);
    }

    #[test]
    fn a_not_goes_away() {
        assert_eq!(made("x = !a;", Logic), ["1:5 !a -> a"]);
        assert_eq!(made("x = !(a + b);", Logic), ["1:5 !(a + b) -> a + b"]);
        assert_eq!(made("x = !!a;", Logic), ["1:5 !!a -> !a", "1:6 !a -> a"]);
    }

    #[test]
    fn a_minus_goes_away() {
        assert_eq!(made("x = -a;", Sign), ["1:5 -a -> a"]);
        assert_eq!(made("x = -(a + 1);", Sign), ["1:5 -(a + 1) -> a + 1"]);
        assert_eq!(made("x = -1;", Sign), ["1:5 -1 -> 1"]);
        assert!(made("x = -0; x = -0u8; x = *a; x = a - b;", Sign).is_empty());
        // A floating zero has a sign of its own.
        assert_eq!(made("x = -0.0;", Sign), ["1:5 -0.0 -> 0.0"]);
        assert_eq!(made("x = -(0f64);", Sign), ["1:5 -(0f64) -> 0f64"]);
    }

    #[test]
    fn a_compound_assignment_becomes_every_other_one_of_its_group() {
        for group in GROUPS {
            for op in group {
                let expected: Vec<_> = (group.iter().filter(|new| *new != op))
                    .map(|new| format!("1:1 a.b {op}= c + 1 -> a.b {new}= c + 1"))
                    .collect();
                assert_eq!(made(&format!("a.b {op}= c + 1;"), Assignment), expected);
            }
        }
    }

    #[test]
    fn a_long_row_says_what_is_left_out() {
        let src = format!("x = a{};", " + b".repeat(250));
        assert_eq!(made(&src, Arithmetic).len(), 201 * 4);
        let skipped = skipped(&src);
        assert_eq!(skipped.len(), 49);
        assert_eq!(skipped[0], (1, "+".to_string(), Arithmetic, LONG_CHAIN));
    }
}
