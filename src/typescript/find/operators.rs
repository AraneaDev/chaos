//! Operators: `arithmetic`, `boundary`, `equality`, `logic`, `assignment` and `sign`.

use super::conditions::is_constant;
use super::*;

/// The operators that take each other's place.
const GROUPS: [&[BinaryOperator]; 2] = [
    &[
        BinaryOperator::Addition,
        BinaryOperator::Subtraction,
        BinaryOperator::Multiplication,
        BinaryOperator::Division,
        BinaryOperator::Remainder,
        BinaryOperator::Exponential,
    ],
    &[
        BinaryOperator::BitwiseAnd,
        BinaryOperator::BitwiseOR,
        BinaryOperator::BitwiseXOR,
        BinaryOperator::ShiftLeft,
        BinaryOperator::ShiftRight,
        BinaryOperator::ShiftRightZeroFill,
    ],
];

const ASSIGNMENTS: [&[&str]; 3] = [
    &["+=", "-=", "*=", "/=", "%=", "**="],
    &["&=", "|=", "^=", "<<=", ">>=", ">>>="],
    &["&&=", "||=", "??="],
];

/// How tightly the loosest operator of an operand binds when it has no brackets of its own.
/// The numbers only count next to each other.
fn expr_binds(expr: &Expression<'_>) -> u8 {
    match expr {
        Expression::LogicalExpression(node) => logical_binds(node.operator),
        Expression::BinaryExpression(node) => binds(node.operator),
        Expression::PrivateInExpression(_)
        | Expression::TSAsExpression(_)
        | Expression::TSSatisfiesExpression(_) => binds(BinaryOperator::LessThan),
        Expression::UnaryExpression(_)
        | Expression::AwaitExpression(_)
        | Expression::TSTypeAssertion(_) => SIGN_BINDS,
        Expression::ConditionalExpression(_)
        | Expression::AssignmentExpression(_)
        | Expression::ArrowFunctionExpression(_)
        | Expression::YieldExpression(_)
        | Expression::SequenceExpression(_) => LOOSE_BINDS,
        _ => ATOM_BINDS,
    }
}

/// What never is an operand without brackets.
const LOOSE_BINDS: u8 = 0;
const SIGN_BINDS: u8 = 12;
const ATOM_BINDS: u8 = 13;

fn logical_binds(op: LogicalOperator) -> u8 {
    match op {
        LogicalOperator::Coalesce | LogicalOperator::Or => 1,
        LogicalOperator::And => 2,
    }
}

fn binds(op: BinaryOperator) -> u8 {
    match op {
        BinaryOperator::BitwiseOR => 3,
        BinaryOperator::BitwiseXOR => 4,
        BinaryOperator::BitwiseAnd => 5,
        BinaryOperator::Equality
        | BinaryOperator::Inequality
        | BinaryOperator::StrictEquality
        | BinaryOperator::StrictInequality => 6,
        BinaryOperator::LessThan
        | BinaryOperator::LessEqualThan
        | BinaryOperator::GreaterThan
        | BinaryOperator::GreaterEqualThan
        | BinaryOperator::In
        | BinaryOperator::Instanceof => 7,
        BinaryOperator::ShiftLeft
        | BinaryOperator::ShiftRight
        | BinaryOperator::ShiftRightZeroFill => 8,
        BinaryOperator::Addition | BinaryOperator::Subtraction => 9,
        BinaryOperator::Multiplication | BinaryOperator::Division | BinaryOperator::Remainder => 10,
        BinaryOperator::Exponential => 11,
    }
}

/// Whether an operand ends in a type or in a `<`, so that some operators after it would be
/// read as part of a type: `a as T & b`, `a < b > (c)`.
fn can_run_into_type(left: &Expression<'_>) -> bool {
    match left {
        Expression::TSAsExpression(_) | Expression::TSSatisfiesExpression(_) => true,
        Expression::BinaryExpression(node) => {
            node.operator == BinaryOperator::LessThan || can_run_into_type(&node.right)
        }
        Expression::LogicalExpression(node) => can_run_into_type(&node.right),
        _ => false,
    }
}

fn can_be_in_type(op: BinaryOperator) -> bool {
    matches!(
        op,
        BinaryOperator::LessThan
            | BinaryOperator::GreaterThan
            | BinaryOperator::BitwiseAnd
            | BinaryOperator::BitwiseOR
    )
}

/// A text as it is written, also when it is a template.
fn is_text(expr: &Expression<'_>) -> bool {
    matches!(
        expr.without_parentheses(),
        Expression::StringLiteral(_) | Expression::TemplateLiteral(_)
    )
}

/// Whether a `+` puts texts together: one of them stands right next to it.
fn joins_text(node: &BinaryExpression<'_>) -> bool {
    let before = match node.left.without_parentheses() {
        Expression::BinaryExpression(left) => &left.right,
        _ => &node.left,
    };
    is_text(before) || is_text(&node.right)
}

/// A value of a primitive type as it is written, so that a comparison with and without a
/// change of type mostly say the same.
pub(super) fn is_primitive(expr: &Expression<'_>) -> bool {
    match expr.without_parentheses() {
        Expression::UnaryExpression(node) => {
            matches!(
                node.operator,
                UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus
            ) && is_primitive(&node.argument)
        }
        Expression::BooleanLiteral(_)
        | Expression::NumericLiteral(_)
        | Expression::BigIntLiteral(_) => true,
        other => is_text(other),
    }
}

/// `null` or `undefined`.
fn is_nothing(expr: &Expression<'_>) -> bool {
    match expr.without_parentheses() {
        Expression::NullLiteral(_) => true,
        Expression::Identifier(name) => name.name == "undefined",
        _ => false,
    }
}

/// Whether this is a row of `&&` or `||` itself, the one that a side with this role is in.
fn is_row(expr: &Expression<'_>, role: Role) -> bool {
    matches!(expr.without_parentheses(), Expression::LogicalExpression(node)
        if side_role(node.operator) == role && role != Role::Value)
}

/// The sides of a row such as `a && b && c`, with or without brackets in it.
fn row_of<'e, 'a>(expr: &'e Expression<'a>, role: Role, all: &mut Vec<&'e Expression<'a>>) {
    match expr.without_parentheses() {
        Expression::LogicalExpression(node) if is_row(expr, role) => {
            row_of(&node.left, role, all);
            row_of(&node.right, role, all);
        }
        _ => all.push(expr),
    }
}

/// What the sides of this operator are for.
pub(super) fn side_role(op: LogicalOperator) -> Role {
    match op {
        LogicalOperator::Or => Role::OrSide,
        LogicalOperator::And => Role::AndSide,
        LogicalOperator::Coalesce => Role::Value,
    }
}

fn is_order(op: &str) -> bool {
    op.starts_with(['<', '>'])
}

/// What takes the place of `op`, the changes that tell most first, as in `python::find`.
fn comparisons_for(
    op: &str,
    left: &Expression<'_>,
    right: &Expression<'_>,
) -> Option<Vec<&'static str>> {
    let all = match op {
        "<" => ["<=", "!=", "==", ">", ">=", "!==", "==="],
        "<=" => ["<", "==", "!=", ">", ">=", "===", "!=="],
        ">" => [">=", "!=", "==", "<", "<=", "!==", "==="],
        ">=" => [">", "==", "!=", "<", "<=", "===", "!=="],
        "==" => ["!=", ">=", "<=", ">", "<", "===", "!=="],
        "!=" => ["==", "<", ">", "<=", ">=", "!==", "==="],
        "===" => ["!==", ">=", "<=", ">", "<", "==", "!="],
        "!==" => ["===", "<", ">", "<=", ">=", "!=", "=="],
        _ => return None,
    };
    let primitive = is_primitive(left) || is_primitive(right);
    // `null` and `undefined` have no order, but `==` does not tell them apart.
    let nothing = is_nothing(left) || is_nothing(right);
    let left_out = |to: &str| {
        let loose = matches!(to, "==" | "!=");
        let strict = matches!(to, "===" | "!==");
        let other_type = if matches!(op, "==" | "!=") {
            strict
        } else {
            loose
        };
        primitive && other_type || nothing && !is_order(op) && is_order(to)
    };
    Some(all.into_iter().filter(|to| !left_out(to)).collect())
}

impl Finder<'_> {
    pub(super) fn binary(&mut self, node: &BinaryExpression<'_>) {
        let op = node.operator;
        if let Some(group) = GROUPS.iter().find(|group| group.contains(&op)) {
            if op == BinaryOperator::Addition && joins_text(node) {
                return;
            }
            if self.too_long(Mutator::Arithmetic, node.span) {
                return;
            }
            for new in group.iter().filter(|new| **new != op) {
                // `**` goes from right to left, and takes no sign in front of it.
                let (left, right) = if *new == BinaryOperator::Exponential {
                    (ATOM_BINDS, binds(*new))
                } else {
                    (binds(*new), binds(*new) + 1)
                };
                let loose = [
                    expr_binds(&node.left) < left
                        || can_be_in_type(*new) && can_run_into_type(&node.left),
                    expr_binds(&node.right) < right,
                ];
                let sides = [node.left.span(), node.right.span()];
                if let Some(text) = self.typed(node.span, sides, op.as_str(), new.as_str(), loose) {
                    self.emit(Mutator::Arithmetic, node.span, text);
                }
            }
            return;
        }
        let op = op.as_str();
        let Some(swaps) = comparisons_for(op, &node.left, &node.right) else {
            return;
        };
        let mutator = if is_order(op) {
            Mutator::Boundary
        } else {
            Mutator::Equality
        };
        if self.too_long(mutator, node.span) {
            return;
        }
        for swap in swaps {
            let new = if is_order(swap) {
                binds(BinaryOperator::LessThan)
            } else {
                binds(BinaryOperator::Equality)
            };
            let in_type = matches!(swap, "<" | ">") && can_run_into_type(&node.left);
            let loose = [
                expr_binds(&node.left) < new || in_type,
                expr_binds(&node.right) <= new,
            ];
            let sides = [node.left.span(), node.right.span()];
            if let Some(text) = self.typed(node.span, sides, op, swap, loose) {
                self.compared = Some((op, swap));
                self.emit(mutator, node.span, text);
                self.compared = None;
            }
        }
    }

    pub(super) fn logical(&mut self, node: &LogicalExpression<'_>) {
        if self.too_long(Mutator::Logic, node.span) {
            return;
        }
        let all = [
            LogicalOperator::Or,
            LogicalOperator::And,
            LogicalOperator::Coalesce,
        ];
        for new in all.into_iter().filter(|new| *new != node.operator) {
            let loose = |operand: &Expression<'_>, least: u8| {
                // `??` next to another one is not allowed without brackets.
                let mixed = matches!(operand, Expression::LogicalExpression(inner)
                    if inner.operator.is_coalesce() != new.is_coalesce());
                mixed || expr_binds(operand) < least
            };
            let least = logical_binds(new);
            let loose = [loose(&node.left, least), loose(&node.right, least + 1)];
            let sides = [node.left.span(), node.right.span()];
            let (op, new) = (node.operator.as_str(), new.as_str());
            if let Some(text) = self.typed(node.span, sides, op, new, loose) {
                self.answer = (![op, new].contains(&"??")).then_some(Answer::OtherRow);
                self.emit(Mutator::Logic, node.span, text);
            }
        }
    }

    /// A `!` in front of the whole of a row of `&&` or of `||`, of each side and of all sides.
    /// When the value is `unused`, that of what comes last is not used either.
    pub(super) fn sides_turned_around(
        &mut self,
        it: &Expression<'_>,
        node: &LogicalExpression<'_>,
        role: Role,
        unused: bool,
    ) {
        if node.operator.is_coalesce() {
            return;
        }
        let side_role = side_role(node.operator);
        for side in [&node.left, &node.right]
            .into_iter()
            .take(if unused { 1 } else { 2 })
        {
            if !is_row(side, side_role) {
                self.turned_around(side);
            }
        }
        if role == side_role {
            return;
        }
        if role == Role::Value && !unused {
            self.turned_around(it);
        }
        let mut row = Vec::new();
        row_of(it, side_role, &mut row);
        if unused {
            row.pop();
        }
        let edits: Vec<(Range, String)> = (row.into_iter())
            .filter(|side| !is_constant(side))
            .map(|side| (side.span(), self.opposite(side)))
            .collect();
        // With one of them it is that side alone.
        if edits.len() > 1 && self.operators <= MAX_OPERATORS {
            let text = self.splice(node.span, &edits);
            self.emit_as(Answer::SidesNot, Mutator::Condition, node.span, text);
        }
    }

    /// `!x`, or `x` when it is that already. What a `!` stands in front of needs no brackets.
    fn opposite(&self, side: &Expression<'_>) -> String {
        match side.without_parentheses() {
            Expression::UnaryExpression(node) if node.operator.is_not() => {
                self.splice(node.argument.span(), &[])
            }
            other => self.negation(other),
        }
    }

    pub(super) fn negation(&self, it: &Expression<'_>) -> String {
        let text = self.splice(it.span(), &[]);
        if expr_binds(it) < SIGN_BINDS {
            format!("!({text})")
        } else {
            format!("!{text}")
        }
    }

    /// The text of `range` with `to` in the place of the operator `from`, and brackets around
    /// the sides that the new one would pull apart.
    fn typed(
        &self,
        range: Range,
        [left, right]: [Range; 2],
        from: &str,
        to: &str,
        loose: [bool; 2],
    ) -> Option<String> {
        let at = self.word_after(left.end, from)?;
        let mut edits = vec![(at, self.apart_from(at, to))];
        for (side, _) in [left, right]
            .into_iter()
            .zip(loose)
            .filter(|(_, loose)| *loose)
        {
            edits.push((Range::empty(side.start), "(".to_string()));
            edits.push((Range::empty(side.end), ")".to_string()));
        }
        Some(self.splice(range, &edits))
    }

    /// `to` in the place of `at`, with a space where it would join what stands around it:
    /// `a+-b` becomes `a- -b`, and `a!<b` becomes `a! ==b`. In a script `<!--` is a comment.
    fn apart_from(&self, at: Range, to: &str) -> String {
        let before = &self.source[..at.start as usize];
        let after = &self.source[at.end as usize..];
        let joins_before = before.ends_with('!') && to.starts_with('=');
        let joins_after = after.starts_with(['+', '-', '/', '*'])
            || to == "<" && (after.starts_with('<') || after.starts_with("!--"));
        let space = |joins: bool| if joins { " " } else { "" };
        format!("{}{to}{}", space(joins_before), space(joins_after))
    }

    pub(super) fn assignment(&mut self, node: &AssignmentExpression<'_>) {
        let op = node.operator.as_str();
        let Some(group) = ASSIGNMENTS.iter().find(|group| group.contains(&op)) else {
            return;
        };
        if op == "+=" && is_text(&node.right) {
            return;
        }
        // The tree has no node for the brackets around what gets the value, as in `(a as T) += b`.
        let mut end = node.left.span().end;
        while let Some(bracket) = self.word_after(end, ")") {
            end = bracket.end;
        }
        let Some(at) = self.word_after(end, op) else {
            return;
        };
        for new in group.iter().filter(|new| **new != op) {
            let text = self.splice(node.span, &[(at, new.to_string())]);
            self.emit(Mutator::Assignment, node.span, text);
        }
    }

    /// `++` and `--`, each into the other.
    pub(super) fn update(&mut self, node: &UpdateExpression<'_>) {
        let to = match node.operator {
            UpdateOperator::Increment => "--",
            UpdateOperator::Decrement => "++",
        };
        let at = if node.prefix {
            Range::sized(node.span.start, 2)
        } else {
            Range::new(node.span.end - 2, node.span.end)
        };
        let text = self.splice(node.span, &[(at, to.to_string())]);
        self.emit(Mutator::Assignment, node.span, text);
    }

    /// `!x` to `x`, and each sign into the other two and into nothing.
    pub(super) fn unary(&mut self, node: &UnaryExpression<'_>) {
        let (mutator, sign) = match node.operator {
            UnaryOperator::LogicalNot => (Mutator::Logic, "!"),
            UnaryOperator::UnaryPlus => (Mutator::Sign, "+"),
            UnaryOperator::UnaryNegation => (Mutator::Sign, "-"),
            UnaryOperator::BitwiseNot => (Mutator::Sign, "~"),
            _ => return,
        };
        if self.too_long(mutator, node.span) {
            return;
        }
        let bare = self.splice(node.argument.without_parentheses().span(), &[]);
        if mutator == Mutator::Logic {
            self.emit_as(Answer::Not, mutator, node.span, bare);
            return;
        }
        let Expression::NumericLiteral(number) = node.argument.without_parentheses() else {
            for new in ["+", "-", "~"].into_iter().filter(|new| *new != sign) {
                self.sign_becomes(node, new);
            }
            self.emit(Mutator::Sign, node.span, bare);
            return;
        };
        // `+5` is `5`, so only one of them is made, and `~5` is `-(5 + 1)`, which `number`
        // makes.
        let by_number = !self.options.off.contains(&Mutator::Number) && number.value.fract() == 0.0;
        match sign {
            "+" => {
                self.sign_becomes(node, "-");
                self.sign_becomes(node, "~");
            }
            "-" => {
                self.sign_becomes(node, "+");
                if !by_number {
                    self.sign_becomes(node, "~");
                }
            }
            _ => {
                self.sign_becomes(node, "-");
                self.emit(Mutator::Sign, node.span, bare);
            }
        }
    }

    fn sign_becomes(&mut self, node: &UnaryExpression<'_>, new: &str) {
        let at = Range::sized(node.span.start, 1);
        let text = self.splice(node.span, &[(at, self.apart_from(at, new))]);
        self.emit(Mutator::Sign, node.span, text);
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Arithmetic, Assignment, Boundary, Equality, Logic, Sign};

    fn becomes(op: &str, others: &[&str], mutator: Mutator) {
        let expected: Vec<String> = (others.iter().filter(|other| **other != op))
            .map(|other| format!("1:5 a {op} b -> a {other} b"))
            .collect();
        assert_eq!(made(&format!("x = a {op} b;\n"), mutator), expected, "{op}");
    }

    #[test]
    fn every_operator_becomes_each_of_the_others_in_its_group() {
        let sums = ["+", "-", "*", "/", "%", "**"];
        let bits = ["&", "|", "^", "<<", ">>", ">>>"];
        for op in sums {
            becomes(op, &sums, Arithmetic);
        }
        for op in bits {
            becomes(op, &bits, Arithmetic);
        }
    }

    #[test]
    fn a_plus_next_to_a_text_is_left_alone() {
        for src in [
            "a + 'b'",
            "`b` + a",
            "a + ('b')",
            "a + 'b' + c",
            "a - 'b' + c",
        ] {
            assert!(
                !made(src, Arithmetic)
                    .iter()
                    .any(|m| m.starts_with(&format!("1:1 {src} "))),
                "{src}"
            );
        }
        has(
            "x = 'a' + b + c",
            Arithmetic,
            &["1:5 'a' + b + c -> 'a' + b - c"],
        );
        has("x = 'a' * b", Arithmetic, &["1:5 'a' * b -> 'a' / b"]);
    }

    #[test]
    fn an_operator_keeps_its_operands() {
        has(
            "x = a + b * c;",
            Arithmetic,
            &[
                "1:5 a + b * c -> a * (b * c)",
                "1:5 a + b * c -> a ** (b * c)",
                "1:5 a + b * c -> a - b * c",
                "1:9 b * c -> b + c",
            ],
        );
        has(
            "x = a * b + c;",
            Arithmetic,
            &["1:5 a * b + c -> (a * b) ** c"],
        );
        has("x = -a * b;", Arithmetic, &["1:5 -a * b -> (-a) ** b"]);
        has("x = a * -b;", Arithmetic, &["1:5 a * -b -> a ** -b"]);
        has(
            "x = a ** b ** c;",
            Arithmetic,
            &["1:5 a ** b ** c -> a * b ** c"],
        );
        has(
            "x = a - (b - c);",
            Arithmetic,
            &["1:5 a - (b - c) -> a * (b - c)"],
        );
        has(
            "x = a | b & c;",
            Arithmetic,
            &["1:5 a | b & c -> a << (b & c)"],
        );
        has(
            "x = a === b < c;",
            Equality,
            &["1:5 a === b < c -> a < (b < c)"],
        );
        has(
            "x = a as number < c;",
            Boundary,
            &["1:5 a as number < c -> a as number >= c"],
        );
    }

    #[test]
    fn a_new_operator_does_not_join_what_follows() {
        has("x = a+-b;", Arithmetic, &["1:5 a+-b -> a- -b"]);
        has("x = a-+b;", Arithmetic, &["1:5 a-+b -> a+ +b"]);
        has("x = a%/b/.c;", Arithmetic, &["1:5 a%/b/.c -> a/ /b/.c"]);
        has("x = - -a;", Sign, &["1:5 - -a -> + -a"]);
        has("x = +-a;", Sign, &["1:5 +-a -> - -a"]);
    }

    #[test]
    fn comments_around_an_operator_go_away() {
        has(
            "x = a /* + */ + /* b */ b;",
            Arithmetic,
            &["1:5 a /* + */ + /* b */ b -> a  -  b"],
        );
        has(
            "x = a // +\n + b;",
            Arithmetic,
            &["1:5 a // + + b -> a \n - b"],
        );
        has(
            "x = typeof/**/a+b;",
            Arithmetic,
            &["1:5 typeof/**/a+b -> typeof a-b"],
        );
    }

    #[test]
    fn every_comparison_becomes_each_of_the_others() {
        let all = ["<", "<=", ">", ">=", "==", "!=", "===", "!=="];
        for op in all {
            let mutator = if is_order(op) { Boundary } else { Equality };
            let mut got = made(&format!("x = a {op} b"), mutator);
            let mut expected: Vec<String> = (all.iter().filter(|other| **other != op))
                .map(|other| format!("1:5 a {op} b -> a {other} b"))
                .collect();
            got.sort();
            expected.sort();
            assert_eq!(got, expected, "{op}");
        }
        // Those that Stryker makes tell most, so they come first or last of the orders.
        let first = made("x = a < b", Boundary).remove(0);
        assert_eq!(first, "1:5 a < b -> a <= b");
        assert!(made("x = a in b || a instanceof b", Equality).is_empty());
    }

    #[test]
    fn next_to_a_literal_the_type_makes_no_difference() {
        for literal in ["5", "-5", "'a'", "`a`", "true", "5n", "('a')"] {
            let got = made(&format!("x = a == {literal}"), Equality);
            assert!(got.iter().all(|m| !m.contains("= =")), "{got:?}");
            assert_eq!(got.len(), 5, "{got:?}");
            assert!(got[0].ends_with(&format!("a != {literal}")), "{got:?}");
            let got = made(&format!("x = {literal} !== a"), Equality);
            assert_eq!(got.len(), 5, "{got:?}");
            assert_eq!(made(&format!("x = a < {literal}"), Boundary).len(), 5);
        }
    }

    #[test]
    fn null_and_undefined_have_no_order_but_differ_for_a_strict_comparison() {
        assert_eq!(
            made("x = a === null", Equality),
            [
                "1:5 a === null -> a !== null",
                "1:5 a === null -> a == null",
                "1:5 a === null -> a != null",
            ]
        );
        assert_eq!(made("x = undefined != a", Equality).len(), 3);
    }

    #[test]
    fn and_or_and_coalesce_become_each_other() {
        assert_eq!(
            made("x = a && b", Logic),
            ["1:5 a && b -> a || b", "1:5 a && b -> a ?? b"]
        );
        assert_eq!(
            made("x = a || b", Logic),
            ["1:5 a || b -> a && b", "1:5 a || b -> a ?? b"]
        );
        assert_eq!(
            made("x = a ?? b", Logic),
            ["1:5 a ?? b -> a || b", "1:5 a ?? b -> a && b"]
        );
    }

    #[test]
    fn a_chain_changes_one_operator_at_a_time() {
        assert_eq!(
            made("x = a && b && c", Logic),
            [
                "1:5 a && b && c -> a && b || c",
                "1:5 a && b && c -> (a && b) ?? c",
                "1:5 a && b -> a || b",
                "1:5 a && b -> a ?? b",
            ]
        );
        has(
            "x = a || b && c",
            Logic,
            &[
                "1:5 a || b && c -> a && (b && c)",
                "1:5 a || b && c -> a ?? (b && c)",
                "1:10 b && c -> b || c",
            ],
        );
        has(
            "x = a ?? b ?? c",
            Logic,
            &["1:5 a ?? b ?? c -> (a ?? b) || c"],
        );
    }

    #[test]
    fn a_not_goes_away() {
        assert_eq!(made("x = !a", Logic), ["1:5 !a -> a"]);
        assert_eq!(made("x = !(a, b)", Logic), ["1:5 !(a, b) -> a, b"]);
        assert_eq!(made("x = !!a", Logic), ["1:5 !!a -> !a", "1:6 !a -> a"]);
        assert!(made("x = typeof a; void a; delete a.b;", Logic).is_empty());
    }

    #[test]
    fn compound_assignments_become_each_other() {
        for group in ASSIGNMENTS {
            for op in group {
                let expected: Vec<String> = (group.iter().filter(|other| *other != op))
                    .map(|other| format!("1:1 a.b {op} c -> a.b {other} c"))
                    .collect();
                assert_eq!(made(&format!("a.b {op} c;"), Assignment), expected);
            }
        }
        assert!(made("a = b; a += 'c'; a += `c`;", Assignment).is_empty());
        assert_eq!(made("a ||= 'c'", Assignment).len(), 2);
    }

    /// The tree does not say that there are brackets around what gets the value.
    #[test]
    fn a_compound_assignment_to_something_in_brackets_changes_too() {
        for target in [
            "(a)",
            "((a.b))",
            "( ( a[0] ) )",
            "(a as number)",
            "((a.b as any) as number)",
            "(a satisfies number)",
            "(a!)",
            "(a)!",
            "(<number>a.b)",
            "(a\n)",
        ] {
            for (op, others) in [("+=", 5), (">>>=", 5), ("||=", 2)] {
                let changed = made(&format!("{target} {op} c;"), Assignment);
                assert_eq!(changed.len(), others, "{target} {op}");
            }
        }
        assert_eq!(
            made("((a /* ) */) // )\n) /* += */ &&= c;", Assignment),
            [
                "1:1 ((a /* ) */) // ) ) /* += */ &&= c -> ((a ) \n)  ||= c",
                "1:1 ((a /* ) */) // ) ) /* += */ &&= c -> ((a ) \n)  ??= c",
            ]
        );
    }

    #[test]
    fn increments_become_decrements() {
        assert_eq!(
            made("a++; ++a; b.c--; --b[0];", Assignment),
            [
                "1:1 a++ -> a--",
                "1:6 ++a -> --a",
                "1:11 b.c-- -> b.c++",
                "1:18 --b[0] -> ++b[0]",
            ]
        );
    }

    #[test]
    fn a_sign_becomes_the_others_and_nothing() {
        assert_eq!(
            made("x = -a", Sign),
            ["1:5 -a -> +a", "1:5 -a -> ~a", "1:5 -a -> a"]
        );
        assert_eq!(
            made("x = +a", Sign),
            ["1:5 +a -> -a", "1:5 +a -> ~a", "1:5 +a -> a"]
        );
        assert_eq!(
            made("x = ~a", Sign),
            ["1:5 ~a -> +a", "1:5 ~a -> -a", "1:5 ~a -> a"]
        );
    }

    #[test]
    fn before_a_number_a_sign_leaves_out_what_is_the_same() {
        assert_eq!(made("x = -5", Sign), ["1:5 -5 -> +5"]);
        assert_eq!(made("x = -.5", Sign), ["1:5 -.5 -> +.5", "1:5 -.5 -> ~.5"]);
        assert_eq!(made("x = +5", Sign), ["1:5 +5 -> -5", "1:5 +5 -> ~5"]);
        assert_eq!(made("x = ~5", Sign), ["1:5 ~5 -> -5", "1:5 ~5 -> 5"]);
        let off = FindOptions {
            off: vec![Mutator::Number],
            ..FindOptions::default()
        };
        assert_eq!(made_with("x = -5", "a.ts", &off, Sign).len(), 2);
    }

    #[test]
    fn a_long_chain_is_changed_up_to_a_limit() {
        let src = format!("x = a{};", " + a".repeat(500));
        let found = find_mutants(&src, Path::new("a.ts"), &FindOptions::default()).unwrap();
        let changed = (found.mutants.iter()).filter(|m| m.mutator == Arithmetic);
        assert_eq!(changed.count(), 5 * (MAX_OPERATORS + 1));
        // One note for each operator, not for each change.
        assert_eq!(found.skipped.len(), 500 - MAX_OPERATORS - 1);
        assert_eq!(found.skipped[0].reason, LONG_CHAIN);
    }

    /// The operator of an expression and the text of what it works on, without brackets
    /// around that.
    type Shape = (String, Vec<String>);

    /// The shape of the last statement of `src`, if it is `x = ..` or an assignment itself.
    fn shape(src: &str, path: &str) -> Option<Shape> {
        let allocator = Allocator::default();
        let program = parse(&allocator, src, Path::new(path)).ok()?;
        // With a comment in it something else is read than what was meant.
        if !program.comments.is_empty() || program.body.len() != 1 {
            return None;
        }
        let Statement::ExpressionStatement(statement) = &program.body[0] else {
            return None;
        };
        let text = |range: Range| src[range.start as usize..range.end as usize].to_string();
        let side = |expr: &Expression<'_>| text(expr.without_parentheses().span());
        match statement.expression.without_parentheses() {
            Expression::AssignmentExpression(node) if node.operator.as_str() != "=" => Some((
                node.operator.as_str().into(),
                vec![text(node.left.span()), side(&node.right)],
            )),
            Expression::BinaryExpression(node) => Some((
                node.operator.as_str().into(),
                vec![side(&node.left), side(&node.right)],
            )),
            Expression::LogicalExpression(node) => Some((
                node.operator.as_str().into(),
                vec![side(&node.left), side(&node.right)],
            )),
            Expression::UnaryExpression(node) => {
                Some((node.operator.as_str().into(), vec![side(&node.argument)]))
            }
            _ => None,
        }
    }

    /// Checks that each change of the outer operator of `src` is read as the operator that
    /// was meant, on the same operands. False when `src` is not `op` on `sides`.
    fn reads_as_meant(src: &str, path: &str, op: &str, sides: &[&str], group: &[&str]) -> bool {
        let sides: Vec<String> = sides.iter().map(|side| side.to_string()).collect();
        if shape(src, path) != Some((op.to_string(), sides.clone())) {
            return false;
        }
        let found = find_mutants(src, Path::new(path), &FindOptions::default()).unwrap();
        let kinds = [Arithmetic, Assignment, Boundary, Equality, Logic, Sign];
        let mut read = Vec::new();
        for m in &found.mutants {
            let whole = m.span.start == 0 && m.span.end == src.len();
            if !whole || !kinds.contains(&m.mutator) {
                continue;
            }
            // Without its sign.
            if m.replacement == sides[0] && sides.len() == 1 {
                continue;
            }
            let shape = shape(&format!("({})", m.replacement), path);
            let Some((new, operands)) = shape else {
                panic!("{path}: {} is not read as one operator", shown(m));
            };
            assert_eq!(operands, sides, "{path}: {}", shown(m));
            if let Some((_, to)) = m.compared {
                assert_eq!(new, to, "{path}: {}", shown(m));
            }
            read.push(new);
        }
        let mut meant: Vec<String> = (group.iter().filter(|other| **other != op))
            .map(|other| other.to_string())
            .collect();
        meant.sort();
        read.sort();
        assert_eq!(read, meant, "{path}: {src}");
        true
    }

    #[test]
    fn every_change_without_spaces_is_read_as_the_operator_that_was_meant() {
        let groups: [&[&str]; 4] = [
            &["+", "-", "*", "/", "%", "**"],
            &["&", "|", "^", "<<", ">>", ">>>"],
            &["<", "<=", ">", ">=", "==", "!=", "===", "!=="],
            &["&&", "||", "??"],
        ];
        let lefts = [
            "a",
            "a!",
            "a++",
            "a--",
            "/r/",
            "a.b!",
            "a as T",
            "a satisfies T",
            "!a",
            "a<c",
            "c&a<d",
            "c^a<d",
            "c&a as T",
            "c^a as T",
            "c<a as T",
            "await a",
            "(a,b)",
            "a<c!",
        ];
        let rights = [
            "b", "-b", "+b", "--b", "++b", "!b", "!--b", "~b", "/r/", "<T>b", "<b/>", "(b)",
            "c>(d)", "(c>d)", "c+b", "c*b", "c as T", "a!", "await b", "!!b",
        ];
        let mut checked = 0;
        for path in ["a.ts", "a.tsx", "a.cjs"] {
            for group in groups {
                for op in group {
                    for left in lefts {
                        for right in rights {
                            let bare = |side: &str| {
                                let inner =
                                    side.strip_prefix('(').and_then(|s| s.strip_suffix(')'));
                                inner.unwrap_or(side).to_string()
                            };
                            let sides = [bare(left), bare(right)];
                            let sides = [sides[0].as_str(), sides[1].as_str()];
                            let src = format!("{left}{op}{right}");
                            checked += reads_as_meant(&src, path, op, &sides, group) as usize;
                        }
                    }
                }
            }
            for group in ASSIGNMENTS {
                for op in group {
                    for left in ["a", "a!", "a.b!", "a[0]"] {
                        for right in rights.iter().filter(|right| !right.contains('(')) {
                            let src = format!("{left}{op}{right}");
                            checked +=
                                reads_as_meant(&src, path, op, &[left, right], group) as usize;
                        }
                    }
                }
            }
            for op in ["+", "-", "~"] {
                for side in rights.iter().filter(|side| !side.contains('(')) {
                    let src = format!("{op}{side}");
                    checked += reads_as_meant(&src, path, op, &[side], &["+", "-", "~"]) as usize;
                }
            }
        }
        assert!(checked > 5_000, "{checked}");
    }

    #[test]
    fn an_operator_does_not_join_what_stands_around_it() {
        has(
            "x = a!<b",
            Boundary,
            &["1:5 a!<b -> a! ===b", "1:5 a!<b -> a!<=b"],
        );
        has("x = a<=<T>b", Boundary, &["1:5 a<=<T>b -> a< <T>b"]);
        let script = made_with("x = a<=!--b", "a.cjs", &FindOptions::default(), Boundary);
        assert_eq!(script[0], "1:5 a<=!--b -> a< !--b");
    }
}
