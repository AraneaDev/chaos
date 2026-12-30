//! Operators: `arithmetic`, `boundary`, `equality`, `logic`, `assignment`, `sign` and `cast`, and
//! the dot that puts texts together.

use super::conditions::{acts, is_boolean, number_of};
use super::walk::Spot;
use super::*;

const SUMS: [&str; 6] = ["+", "-", "*", "/", "%", "**"];
const BITS: [&str; 5] = ["&", "|", "^", "<<", ">>"];

/// How tightly an operator binds, from loose to tight. The numbers only count next to each other.
fn binds(op: &str) -> u8 {
    match op {
        "or" => 1,
        "xor" => 2,
        "and" => 3,
        "=" => GREEDY,
        "??" => 6,
        "||" => 7,
        "&&" => 8,
        "|" => 9,
        "^" => 10,
        "&" => 11,
        "==" | "!=" | "<>" | "===" | "!==" | "<=>" => EQUALITY,
        "<" | "<=" | ">" | ">=" => 13,
        "|>" => 14,
        "." => 15,
        "<<" | ">>" => 16,
        "+" | "-" => 17,
        "*" | "/" | "%" => 18,
        "!" => 19,
        "instanceof" => 20,
        "**" => 22,
        _ => ATOM,
    }
}

/// What takes all that follows it, such as `yield` and an arrow function.
const GREEDY: u8 = 4;
const EQUALITY: u8 = 12;
const SIGN: u8 = 21;
const ATOM: u8 = 23;

fn operator_of<'a>(node: &Binary<'a>) -> &'a str {
    match node.operator {
        BinaryOperator::LowAnd(_) => "and",
        BinaryOperator::LowOr(_) => "or",
        BinaryOperator::LowXor(_) => "xor",
        BinaryOperator::Instanceof(_) => "instanceof",
        _ => std::str::from_utf8(node.operator.as_bytes()).unwrap_or_default(),
    }
}

/// The same for the loosest operator of an operand that has no brackets of its own.
fn expr_binds(expr: &Expression<'_>) -> u8 {
    match expr {
        Expression::Binary(node) => binds(operator_of(node)),
        Expression::Pipe(_) => binds("|>"),
        Expression::UnaryPrefix(node) if node.operator.is_not() => binds("!"),
        Expression::UnaryPrefix(_) => SIGN,
        Expression::Conditional(_) => GREEDY + 1,
        Expression::Assignment(_)
        | Expression::Yield(_)
        | Expression::Throw(_)
        | Expression::ArrowFunction(_) => GREEDY,
        Expression::Construct(
            Construct::Print(_)
            | Construct::Include(_)
            | Construct::IncludeOnce(_)
            | Construct::Require(_)
            | Construct::RequireOnce(_),
        ) => GREEDY,
        _ => ATOM,
    }
}

/// A value of a simple type as it is written, so that a comparison with and without a change of
/// type mostly say the same.
fn is_simple(expr: &Expression<'_>) -> bool {
    match expr.unparenthesized() {
        Expression::UnaryPrefix(node) => {
            matches!(
                node.operator,
                UnaryPrefixOperator::Negation(_) | UnaryPrefixOperator::Plus(_)
            ) && is_simple(node.operand)
        }
        Expression::Literal(literal) => !matches!(literal, Literal::Null(_)),
        Expression::CompositeString(_) => true,
        _ => false,
    }
}

fn is_null(expr: &Expression<'_>) -> bool {
    matches!(
        expr.unparenthesized(),
        Expression::Literal(Literal::Null(_))
    )
}

/// Whether this gives a value that is not null, or none at all, as far as the text shows.
fn is_never_null(expr: &Expression<'_>) -> bool {
    match expr.unparenthesized() {
        Expression::Binary(node) => match node.operator {
            BinaryOperator::NullCoalesce(_) => is_never_null(node.rhs),
            _ => true,
        },
        Expression::UnaryPrefix(node) => match node.operator {
            UnaryPrefixOperator::ErrorControl(_) => is_never_null(node.operand),
            UnaryPrefixOperator::PreIncrement(_)
            | UnaryPrefixOperator::PreDecrement(_)
            | UnaryPrefixOperator::UnsetCast(..)
            | UnaryPrefixOperator::VoidCast(..) => false,
            _ => true,
        },
        Expression::ConstantAccess(node) => {
            let name = node.name.value();
            let name = name.strip_prefix(b"\\").unwrap_or(name);
            name.eq_ignore_ascii_case(b"true") || name.eq_ignore_ascii_case(b"false")
        }
        Expression::Access(Access::ClassConstant(node)) => {
            matches!(&node.constant, ClassLikeConstantSelector::Identifier(name)
                if name.value.eq_ignore_ascii_case(b"class"))
        }
        Expression::Construct(construct) => matches!(
            construct,
            Construct::Isset(_)
                | Construct::Empty(_)
                | Construct::Print(_)
                | Construct::Exit(_)
                | Construct::Die(_)
        ),
        Expression::Literal(literal) => !matches!(literal, Literal::Null(_)),
        Expression::CompositeString(text) => !matches!(text, CompositeString::ShellExecute(_)),
        Expression::Array(_)
        | Expression::LegacyArray(_)
        | Expression::MagicConstant(_)
        | Expression::Instantiation(_)
        | Expression::AnonymousClass(_)
        | Expression::Closure(_)
        | Expression::ArrowFunction(_)
        | Expression::PartialApplication(_)
        | Expression::Clone(_)
        | Expression::Throw(_) => true,
        _ => false,
    }
}

/// Whether this is a row of `&&` or `||` itself, the one that a side with this role is in.
fn is_row(expr: &Expression<'_>, role: Role) -> bool {
    matches!(expr.unparenthesized(), Expression::Binary(node)
    if match node.operator {
        BinaryOperator::And(_) | BinaryOperator::LowAnd(_) => role == Role::AndSide,
        BinaryOperator::Or(_) | BinaryOperator::LowOr(_) => role == Role::OrSide,
        _ => false,
    })
}

/// The sides of a row such as `a && b && c`, with or without brackets in it.
fn row_of<'e, 'a>(expr: &'e Expression<'a>, role: Role, all: &mut Vec<&'e Expression<'a>>) {
    match expr.unparenthesized() {
        Expression::Binary(node) if is_row(expr, role) => {
            row_of(node.lhs, role, all);
            row_of(node.rhs, role, all);
        }
        _ => all.push(expr),
    }
}

/// `true`, `$a === false` and what gives nothing. `boolean` turns the first two around, and
/// Infection leaves them as they are as well when it turns all sides around.
fn gives_a_boolean(expr: &Expression<'_>) -> bool {
    let is_constant = |expr: &Expression<'_>| match expr.unparenthesized() {
        Expression::Literal(Literal::True(_) | Literal::False(_)) => true,
        Expression::ConstantAccess(node) => is_boolean(node),
        _ => false,
    };
    match expr.unparenthesized() {
        Expression::Binary(node) => {
            matches!(
                node.operator,
                BinaryOperator::Identical(_) | BinaryOperator::NotIdentical(_)
            ) && (is_constant(node.lhs) || is_constant(node.rhs))
        }
        Expression::Literal(_)
        | Expression::Throw(_)
        | Expression::Construct(Construct::Exit(_) | Construct::Die(_)) => true,
        _ => is_constant(expr),
    }
}

fn is_zero(expr: &Expression<'_>) -> bool {
    matches!(expr.unparenthesized(), Expression::Literal(number)
        if number_of(number) == Some(0.0))
}

pub(super) fn is_array(expr: &Expression<'_>) -> bool {
    matches!(
        expr.unparenthesized(),
        Expression::Array(_) | Expression::LegacyArray(_)
    )
}

pub(super) fn is_order(op: &str) -> bool {
    matches!(op, "<" | "<=" | ">" | ">=")
}

/// The operator of a comparison. The names that the report compares by are those of the other
/// languages, so `<>` is `!=`.
pub(super) fn known_comparison(node: &Binary<'_>) -> Option<&'static str> {
    let op = match operator_of(node) {
        "<>" => "!=",
        op => op,
    };
    ["<", "<=", ">", ">=", "==", "!=", "===", "!=="]
        .into_iter()
        .find(|known| *known == op)
}

/// What takes the place of `op`, the changes that tell most first, as in `typescript::find`.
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
        "!=" | "<>" => ["==", "<", ">", "<=", ">=", "!==", "==="],
        "===" => ["!==", ">=", "<=", ">", "<", "==", "!="],
        "!==" => ["===", "<", ">", "<=", ">=", "!=", "=="],
        _ => return None,
    };
    let simple = is_simple(left) || is_simple(right);
    // `null` has no order, but `==` does not tell it from what is empty.
    let null = is_null(left) || is_null(right);
    let left_out = |to: &str| {
        let loose = matches!(to, "==" | "!=");
        let strict = matches!(to, "===" | "!==");
        let other_type = if matches!(op, "==" | "!=" | "<>") {
            strict
        } else {
            loose
        };
        simple && other_type || null && !is_order(op) && is_order(to)
    };
    Some(all.into_iter().filter(|to| !left_out(to)).collect())
}

/// What a compound assignment becomes.
fn assignments_for(op: &str, value: &Expression<'_>) -> Vec<String> {
    let Some(plain) = op.strip_suffix('=').filter(|plain| !plain.is_empty()) else {
        return Vec::new();
    };
    let group = [&SUMS[..], &BITS]
        .into_iter()
        .find(|group| group.contains(&plain))
        // Arrays can only be added.
        .filter(|_| !(plain == "+" && is_array(value)))
        .unwrap_or_default();
    (group.iter())
        .filter(|other| **other != plain)
        .map(|other| format!("{other}="))
        .chain(["=".to_string()])
        .collect()
}

/// A constant, also one of a class. It can be null, but is hardly ever meant to be.
fn is_constant(it: &Expression<'_>) -> bool {
    match it.unparenthesized() {
        Expression::ConstantAccess(_) => true,
        Expression::Access(Access::ClassConstant(node)) => {
            matches!(node.constant, ClassLikeConstantSelector::Identifier(_)) && !acts(node.class)
        }
        _ => false,
    }
}

impl<'t> Finder<'t> {
    pub(super) fn binary(&mut self, it: &'t Expression<'t>, node: &'t Binary<'t>, role: Role) {
        let range = span_of(node);
        let op = operator_of(node);
        let row = self.tests.len().wrapping_sub(1);
        let mut sides = [Role::Value; 2];
        let still_runs = || acts(node.lhs) || acts(node.rhs);
        match op {
            "??" => self.coalesce(range, node, role),
            "&&" | "and" | "||" | "or" | "xor" => {
                self.logical(range, node, op);
                if op != "xor" && role == Role::Unused && acts(node.lhs) {
                    self.only_first(range, node);
                } else {
                    self.constants(range, role, still_runs);
                }
                match op {
                    "&&" | "and" => sides = [Role::AndSide; 2],
                    "||" | "or" => sides = [Role::OrSide; 2],
                    _ => {}
                }
                if op != "xor" {
                    self.sides_turned_around(it, node, role, sides[0]);
                    if role == Role::Unused {
                        sides[1] = Role::Unused;
                    }
                }
            }
            "." => self.joined(range, node),
            "<=>" => {
                if role != Role::Zero && !self.too_long(Mutator::Boundary, range) {
                    let least = EQUALITY + 1;
                    let (left, right) = (self.side(node.lhs, least), self.side(node.rhs, least));
                    self.emit(Mutator::Boundary, range, format!("{right} <=> {left}"));
                }
            }
            "instanceof" => {
                self.constants(range, role, still_runs);
                if matches!(role, Role::Value | Role::Zero) {
                    self.turned_around(it);
                }
            }
            _ if SUMS.contains(&op) || BITS.contains(&op) => self.arithmetic(range, node, op),
            _ => {
                self.comparison(range, node, op);
                self.constants(range, role, still_runs);
                // Which of the two comes first makes no difference for being the same.
                if !is_order(op) {
                    sides = [node.rhs, node.lhs].map(|other| {
                        if is_zero(other) {
                            Role::Zero
                        } else {
                            Role::Value
                        }
                    });
                }
            }
        }
        let [left, right] = sides;
        let side_of = |is_last: bool| {
            let is_row = matches!(op, "&&" | "and" | "||" | "or");
            is_row.then_some(Side { row, is_last })
        };
        self.operand(|this| {
            if op == "??" {
                this.variable(node.lhs, Spot::Quiet);
            } else {
                this.role = left;
                this.side = side_of(false);
                this.expression(node.lhs);
            }
        });
        self.operand(|this| {
            if op == "instanceof" {
                this.variable(node.rhs, Spot::Fixed);
            } else {
                this.role = right;
                this.side = side_of(true);
                this.expression(node.rhs);
            }
        });
    }

    fn arithmetic(&mut self, range: Span, node: &Binary<'_>, op: &str) {
        // Arrays can only be added.
        let of_arrays = op == "+" && (is_array(node.lhs) || is_array(node.rhs));
        if of_arrays || self.too_long(Mutator::Arithmetic, range) {
            return;
        }
        let group = if SUMS.contains(&op) { &SUMS[..] } else { &BITS };
        for new in group.iter().filter(|new| **new != op) {
            // `**` goes from right to left, and takes no sign in front of it.
            let (left, right) = if *new == "**" {
                (ATOM, SIGN)
            } else {
                (binds(new), binds(new) + 1)
            };
            let loose = [expr_binds(node.lhs) < left, expr_binds(node.rhs) < right];
            let text = self.typed(node, new, loose);
            self.emit(Mutator::Arithmetic, range, text);
        }
    }

    fn comparison(&mut self, range: Span, node: &Binary<'_>, op: &'t str) {
        let Some(swaps) = comparisons_for(op, node.lhs, node.rhs) else {
            return;
        };
        let mutator = if is_order(op) {
            Mutator::Boundary
        } else {
            Mutator::Equality
        };
        if self.too_long(mutator, range) {
            return;
        }
        for swap in swaps {
            // None of them can stand next to another one that binds as tightly.
            let new = binds(swap);
            let loose = [node.lhs, node.rhs].map(|side| expr_binds(side) <= new);
            let text = self.typed(node, swap, loose);
            self.compared = known_comparison(node).map(|named| (named, swap));
            self.emit(mutator, range, text);
            self.compared = None;
        }
        // PHP does not compile a file that gives one of these a value.
        if op == "=="
            && matches!(node.lhs, Expression::Variable(_))
            && !matches!(self.text(span_of(node.lhs)), "$this" | "$GLOBALS")
        {
            let text = self.typed(node, "=", [false; 2]);
            self.emit(Mutator::Equality, range, text);
        }
    }

    fn logical(&mut self, range: Span, node: &Binary<'_>, op: &str) {
        if self.too_long(Mutator::Logic, range) {
            return;
        }
        // `and` is `&&` and `or` is `||`, but for how tightly they bind.
        let others = match op {
            "&&" => ["||", "xor"],
            "||" => ["&&", "xor"],
            "and" => ["or", "xor"],
            "or" => ["and", "xor"],
            _ => ["and", "or"],
        };
        for new in others {
            let least = binds(new);
            let loose = [expr_binds(node.lhs) < least, expr_binds(node.rhs) <= least];
            let text = self.typed(node, new, loose);
            self.answer = match (op, new) {
                ("xor", _) => None,
                (_, "xor") => Some(Answer::Xor),
                _ => Some(Answer::OtherRow),
            };
            self.emit(Mutator::Logic, range, text);
        }
    }

    /// A `!` in front of the whole of a row of `&&` or of `||`, of each side and of all sides.
    fn sides_turned_around(
        &mut self,
        it: &Expression<'_>,
        node: &Binary<'_>,
        role: Role,
        side_role: Role,
    ) {
        // The value of what comes last is not used either.
        let unused = role == Role::Unused;
        for side in [node.lhs, node.rhs]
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
        if matches!(role, Role::Value | Role::Zero) {
            self.turned_around(it);
        }
        let mut row = Vec::new();
        row_of(it, side_role, &mut row);
        if unused {
            row.pop();
        }
        let edits: Vec<(Span, String)> = (row.into_iter())
            .filter(|side| !gives_a_boolean(side))
            .map(|side| (span_of(side), self.opposite(side, operator_of(node))))
            .collect();
        // With one of them it is that side alone.
        if edits.len() > 1 && self.operators <= MAX_OPERATORS {
            let text = self.splice(span_of(node), &edits);
            self.emit_as(Answer::SidesNot, Mutator::Condition, span_of(node), text);
        }
    }

    /// `!x`, or `x` when it is that already, as a side of `op`.
    fn opposite(&self, side: &Expression<'_>, op: &str) -> String {
        match side.unparenthesized() {
            Expression::UnaryPrefix(node) if node.operator.is_not() => {
                self.side(node.operand, binds(op) + 1)
            }
            other => self.negation(other),
        }
    }

    pub(super) fn negation(&self, it: &Expression<'_>) -> String {
        format!("!{}", self.side(it, binds("!")))
    }

    /// `a ? b : a` for `a ?: b`.
    pub(super) fn other_side(&self, node: &Conditional<'_>) -> String {
        let least = GREEDY + 2;
        let test = self.side(node.condition, least);
        format!("{test} ? {} : {test}", self.side(node.r#else, least))
    }

    /// A row that nothing uses, without its last side. What is in front of that still runs.
    fn only_first(&mut self, range: Span, node: &Binary<'_>) {
        if !self.too_long(Mutator::Condition, range) {
            let text = self.bare(node.lhs);
            self.compared = Some(("row", FIRST_SIDE));
            self.emit(Mutator::Condition, range, text);
            self.compared = None;
        }
    }

    fn coalesce(&mut self, range: Span, node: &Binary<'_>, role: Role) {
        if self.too_long(Mutator::Logic, range) {
            return;
        }
        for side in [node.lhs, node.rhs] {
            // An `empty` says nothing of what is missing. With a switch around it PHP does.
            let can_miss = matches!(
                side.unparenthesized(),
                Expression::Variable(_) | Expression::ArrayAccess(_) | Expression::Access(_)
            );
            if role == Role::Quiet && can_miss {
                continue;
            }
            let text = self.bare(side);
            self.emit(Mutator::Logic, range, text);
        }
        if let Some(text) = self.swapped(node) {
            self.emit(Mutator::Logic, range, text);
        }
    }

    /// `b ?? a`, and `b ?? a ?? c` for `a ?? b ?? c`. Nothing when that is what one of the
    /// sides gives, or the same as before.
    fn swapped(&self, node: &Binary<'_>) -> Option<String> {
        let (second, rest) = match node.rhs.unparenthesized() {
            Expression::Binary(inner) if operator_of(inner) == "??" => (inner.lhs, Some(inner.rhs)),
            _ => (node.rhs, None),
        };
        if is_null(node.lhs) || is_null(second) || is_never_null(second) || is_constant(second) {
            return None;
        }
        let least = binds("??");
        let (first, second) = (self.side(node.lhs, least + 1), self.side(second, least + 1));
        if first == second {
            return None;
        }
        // What is last can bind as loosely as it did.
        Some(match rest {
            Some(rest) => format!("{second} ?? {first} ?? {}", self.side(rest, least)),
            None => format!("{second} ?? {first}"),
        })
    }

    /// Texts that a dot puts together: one of the two, and the two the other way around.
    fn joined(&mut self, range: Span, node: &Binary<'_>) {
        if self.too_long(Mutator::Collection, range) {
            return;
        }
        for side in [node.rhs, node.lhs] {
            let text = self.bare(side);
            self.emit(Mutator::Collection, range, text);
        }
        let least = binds(".");
        let last = self.side(node.rhs, least + 1);
        // In a row the last two change places.
        let text = match node.lhs {
            Expression::Binary(before) if operator_of(before) == "." => {
                let first = self.side(before.lhs, least);
                let second = self.side(before.rhs, least + 1);
                format!("{first} . {last} . {second}")
            }
            first => format!("{last} . {}", self.side(first, least + 1)),
        };
        self.emit(Mutator::Collection, range, text);
    }

    /// The text of an operand, in brackets when it binds looser than `least`.
    pub(super) fn side(&self, expr: &Expression<'_>, least: u8) -> String {
        let text = self.splice(span_of(expr), &[]);
        if expr_binds(expr) < least {
            format!("({text})")
        } else {
            text
        }
    }

    /// `left > right`, which takes the place of `left => right`.
    pub(super) fn greater(&self, left: &Expression<'_>, right: &Expression<'_>) -> String {
        let least = binds(">") + 1;
        format!("{} > {}", self.side(left, least), self.side(right, least))
    }

    /// The text of `node` with `to` as its operator, and brackets around the sides that this one
    /// would pull apart.
    fn typed(&self, node: &Binary<'_>, to: &str, loose: [bool; 2]) -> String {
        let at = span_of(&node.operator);
        let mut edits = vec![(at, self.apart_from(at, to))];
        for (side, _) in [node.lhs, node.rhs]
            .into_iter()
            .zip(loose)
            .filter(|(_, loose)| *loose)
        {
            let Span { start, end } = span_of(side);
            let empty = |at| Span { start: at, end: at };
            edits.push((empty(start), "(".to_string()));
            edits.push((empty(end), ")".to_string()));
        }
        self.splice(span_of(node), &edits)
    }

    /// `to` in the place of `at`, with a space where it would join what stands around it:
    /// `$a+-$b` becomes `$a- -$b`, and `$a||$b` becomes `$a xor $b`.
    fn apart_from(&self, at: Span, to: &str) -> String {
        let before = &self.source[..at.start];
        let after = &self.source[at.end..];
        let is_word = to.starts_with(|c: char| c.is_ascii_alphabetic());
        let joins_before = is_word && !before.ends_with(char::is_whitespace);
        let joins_after = is_word && !after.starts_with(char::is_whitespace)
            || after.starts_with(['+', '-', '/', '*', '&', '='])
            || to.ends_with('<') && after.starts_with('<');
        let space = |joins: bool| if joins { " " } else { "" };
        format!("{}{to}{}", space(joins_before), space(joins_after))
    }

    pub(super) fn assignment(&mut self, node: &Assignment<'_>) {
        let range = span_of(node);
        let at = span_of(&node.operator);
        for new in assignments_for(node.operator.as_str(), node.rhs) {
            let text = self.splice(range, &[(at, self.apart_from(at, &new))]);
            self.emit(Mutator::Assignment, range, text);
        }
    }

    /// `++` and `--`, each into the other.
    pub(super) fn update(&mut self, range: Span, at: Span, op: &str) {
        let to = if op == "++" { "--" } else { "++" };
        let text = self.splice(range, &[(at, to.to_string())]);
        self.emit(Mutator::Assignment, range, text);
    }

    /// `!x` and a cast to `x`, and each sign into the other two and into nothing.
    pub(super) fn unary(&mut self, node: &UnaryPrefix<'_>) {
        let range = span_of(node);
        let sign = match node.operator {
            UnaryPrefixOperator::Not(_) => {
                self.not(node);
                self.answer = Some(Answer::Not);
                self.without(Mutator::Logic, range, node.operand);
                // Where the row is too long there was no change to take it.
                self.answer = None;
                return;
            }
            UnaryPrefixOperator::Plus(_) => "+",
            UnaryPrefixOperator::Negation(_) => "-",
            UnaryPrefixOperator::BitwiseNot(_) => "~",
            UnaryPrefixOperator::VoidCast(..) | UnaryPrefixOperator::UnsetCast(..) => return,
            _ if node.operator.is_cast() => {
                return self.without(Mutator::Cast, range, node.operand);
            }
            _ => return,
        };
        if self.too_long(Mutator::Sign, range) {
            return;
        }
        let bare = self.bare(node.operand);
        let number = match node.operand.unparenthesized() {
            Expression::Literal(literal) => number_of(literal),
            _ => None,
        };
        let Some(number) = number else {
            for new in ["+", "-", "~"].into_iter().filter(|new| *new != sign) {
                self.sign_becomes(node, new);
            }
            return self.emit(Mutator::Sign, range, bare);
        };
        // `+5` is `5`, so only one of them is made, and `~5` is `-(5 + 1)`, which `number`
        // makes.
        let by_number = self.wanted(Mutator::Number) && number.fract() == 0.0;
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
                self.emit(Mutator::Sign, range, bare);
            }
        }
    }

    fn sign_becomes(&mut self, node: &UnaryPrefix<'_>, new: &str) {
        let range = span_of(node);
        let at = Span {
            start: range.start,
            end: range.start + 1,
        };
        let text = self.splice(range, &[(at, self.apart_from(at, new))]);
        self.emit(Mutator::Sign, range, text);
    }

    /// Something in front of an operand goes away.
    pub(super) fn without(&mut self, mutator: Mutator, range: Span, operand: &Expression<'_>) {
        if !self.too_long(mutator, range) {
            let text = self.bare(operand);
            self.emit(mutator, range, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Arithmetic, Assignment, Boundary, Cast, Collection, Equality, Logic};

    fn becomes(op: &str, others: &[&str], mutator: Mutator) {
        let expected: Vec<String> = (others.iter().filter(|other| **other != op))
            .map(|other| format!("1:6 $a {op} $b -> $a {other} $b"))
            .collect();
        let made = made(&format!("$x = $a {op} $b;\n"), mutator);
        assert_eq!(made, expected, "{op}");
    }

    #[test]
    fn every_operator_becomes_each_of_the_others_in_its_group() {
        for op in SUMS {
            becomes(op, &SUMS, Arithmetic);
        }
        for op in BITS {
            becomes(op, &BITS, Arithmetic);
        }
    }

    #[test]
    fn an_array_can_only_be_added() {
        assert!(
            made(
                "$x = $a + ['b' => 1]; $x = array() + $a; $x += [1];",
                Arithmetic
            )
            .is_empty()
        );
        assert_eq!(made("$x = $a * [1];", Arithmetic).len(), 5);
        assert_eq!(
            made("$x += [1];", Assignment),
            ["1:1 $x += [1] -> $x = [1]"]
        );
    }

    #[test]
    fn an_operator_keeps_its_operands() {
        has(
            "$x = $a + $b * $c;",
            Arithmetic,
            &[
                "1:6 $a + $b * $c -> $a * ($b * $c)",
                "1:6 $a + $b * $c -> $a - $b * $c",
                "1:11 $b * $c -> $b + $c",
            ],
        );
        has(
            "$x = -$a * $b;",
            Arithmetic,
            &["1:6 -$a * $b -> (-$a) ** $b", "1:6 -$a * $b -> -$a + $b"],
        );
        has("$x = $a * -$b;", Arithmetic, &["1:6 $a * -$b -> $a ** -$b"]);
        has(
            "$x = $a ** $b ** $c;",
            Arithmetic,
            &["1:6 $a ** $b ** $c -> $a * $b ** $c"],
        );
        has(
            "$x = $a | $b & $c;",
            Arithmetic,
            &["1:6 $a | $b & $c -> $a << ($b & $c)"],
        );
        has(
            "$x = $a === $b < $c;",
            Equality,
            &["1:6 $a === $b < $c -> $a < ($b < $c)"],
        );
        has(
            "$x = $a * (int) $b;",
            Arithmetic,
            &["1:6 $a * (int) $b -> $a / (int) $b"],
        );
        has(
            "$x = $a && $b = c();",
            Logic,
            &["1:6 $a && $b = c() -> $a || ($b = c())"],
        );
    }

    #[test]
    fn what_php_keeps_for_itself_gets_no_value() {
        let src = "class A { function b($c) { return $this == $c || $GLOBALS == $c; } }";
        let made = made(src, Equality);
        assert!(!made.iter().any(|m| m.contains(" = $c")), "{made:?}");
        has("$x = $a == $b;", Equality, &["1:6 $a == $b -> $a = $b"]);
        let found = found_in(&format!("<?php\n{src}"), &FindOptions::default());
        let refused = refused_by_php(&format!("<?php\n{src}"), &found.mutants);
        assert!(refused.is_empty(), "{refused:#?}");
    }

    #[test]
    fn a_new_operator_does_not_join_what_stands_around_it() {
        has("$x = $a+-$b;", Arithmetic, &["1:6 $a+-$b -> $a- -$b"]);
        has("$x = $a-+$b;", Arithmetic, &["1:6 $a-+$b -> $a+ +$b"]);
        has("$x = $a||$b;", Logic, &["1:6 $a||$b -> $a xor $b"]);
        has(
            "$x = $a><<<B\n1\nB;",
            Boundary,
            &["1:6 $a><<<B 1 B -> $a< <<<B\n1\nB"],
        );
        has("$x = - -$a;", Mutator::Sign, &["1:6 - -$a -> + -$a"]);
        has("$x = +-$a;", Mutator::Sign, &["1:6 +-$a -> - -$a"]);
    }

    #[test]
    fn comments_around_an_operator_go_away() {
        has(
            "$x = $a /* + */ + /* b */ $b;",
            Arithmetic,
            &["1:6 $a /* + */ + /* b */ $b -> $a  -  $b"],
        );
        has(
            "$x = $a // +\n # c\n + $b;",
            Arithmetic,
            &["1:6 $a // + # c + $b -> $a \n \n - $b"],
        );
    }

    #[test]
    fn every_comparison_becomes_each_of_the_others() {
        let all = ["<", "<=", ">", ">=", "==", "!=", "===", "!=="];
        for op in all {
            let mutator = if is_order(op) { Boundary } else { Equality };
            let mut got = made(&format!("$x = $a->c {op} $b;"), mutator);
            let mut expected: Vec<String> = (all.iter().filter(|other| **other != op))
                .map(|other| format!("1:6 $a->c {op} $b -> $a->c {other} $b"))
                .collect();
            got.sort();
            expected.sort();
            assert_eq!(got, expected, "{op}");
        }
        assert_eq!(made("$x = $a <> $b;", Equality).len(), 7);
        let first = made("$x = $a < $b;", Boundary).remove(0);
        assert_eq!(first, "1:6 $a < $b -> $a <= $b");
        assert!(made("$x = $a instanceof B;", Equality).is_empty());
    }

    #[test]
    fn a_comparison_with_a_variable_becomes_an_assignment() {
        has("$x = $a == 5;", Equality, &["1:6 $a == 5 -> $a = 5"]);
        for src in ["$x = 5 == $a;", "$x = $a->b == 5;", "$x = $a === 5;"] {
            assert!(!made(src, Equality).iter().any(|m| m.contains(" = ")));
        }
    }

    #[test]
    fn next_to_a_literal_the_type_makes_no_difference() {
        for literal in ["5", "-5", "'a'", "\"a$b\"", "true", "('a')"] {
            let got = made(&format!("$x = {literal} == $a;"), Equality);
            assert!(got.iter().all(|m| !m.contains("= =")), "{got:?}");
            assert_eq!(got.len(), 5, "{got:?}");
            let got = made(&format!("$x = $a !== {literal};"), Equality);
            assert_eq!(got.len(), 5, "{got:?}");
            assert_eq!(made(&format!("$x = $a < {literal};"), Boundary).len(), 5);
        }
    }

    #[test]
    fn null_has_no_order_but_differs_for_a_strict_comparison() {
        assert_eq!(
            made("$x = $a === null;", Equality),
            [
                "1:6 $a === null -> $a !== null",
                "1:6 $a === null -> $a == null",
                "1:6 $a === null -> $a != null",
            ]
        );
        assert_eq!(made("$x = NULL != $a;", Equality).len(), 3);
    }

    #[test]
    fn a_spaceship_swaps_its_sides() {
        assert_eq!(
            made("$x = $a->b <=> ($b ?? 1);", Boundary),
            ["1:6 $a->b <=> ($b ?? 1) -> ($b ?? 1) <=> $a->b"]
        );
        has(
            "$x = $a & $b <=> $c;",
            Boundary,
            &["1:11 $b <=> $c -> $c <=> $b"],
        );
        // Both ways around are the same, or not.
        for src in ["$x = ($a <=> $b) === 0;", "$x = 0 == ($a <=> $b);"] {
            assert!(made(src, Boundary).is_empty(), "{src}");
        }
        assert_eq!(made("$x = ($a <=> $b) === 1;", Boundary).len(), 1);
    }

    #[test]
    fn and_or_and_xor_become_each_other() {
        for (op, others) in [
            ("&&", ["||", "xor"]),
            ("||", ["&&", "xor"]),
            ("and", ["or", "xor"]),
            ("or", ["and", "xor"]),
            ("xor", ["and", "or"]),
        ] {
            assert_eq!(
                made(&format!("f($a {op} $b);"), Logic),
                others.map(|other| format!("1:3 $a {op} $b -> $a {other} $b"))
            );
        }
        assert_eq!(made("f($a AND $b);", Logic)[0], "1:3 $a AND $b -> $a or $b");
    }

    #[test]
    fn a_chain_changes_one_operator_at_a_time() {
        assert_eq!(
            made("$x = $a && $b && $c;", Logic),
            [
                "1:6 $a && $b && $c -> $a && $b || $c",
                "1:6 $a && $b && $c -> $a && $b xor $c",
                "1:6 $a && $b -> $a || $b",
                "1:6 $a && $b -> $a xor $b",
            ]
        );
        has(
            "$x = $a || $b && $c;",
            Logic,
            &["1:6 $a || $b && $c -> $a && ($b && $c)"],
        );
    }

    #[test]
    fn a_coalesce_becomes_one_of_its_sides() {
        assert_eq!(
            made("$x = $a['b'] ?? (c() ?? $d);", Logic),
            [
                "1:6 $a['b'] ?? (c() ?? $d) -> $a['b']",
                "1:6 $a['b'] ?? (c() ?? $d) -> c() ?? $d",
                "1:6 $a['b'] ?? (c() ?? $d) -> c() ?? $a['b'] ?? $d",
                "1:18 c() ?? $d -> c()",
                "1:18 c() ?? $d -> $d",
                "1:18 c() ?? $d -> $d ?? c()",
            ]
        );
    }

    fn swapped(src: &str) -> Vec<String> {
        (made(src, Logic).into_iter())
            .filter_map(|m| Some(m.split_once(" -> ")?.1.to_string()))
            .filter(|to| to.contains("??"))
            .collect()
    }

    #[test]
    fn the_sides_of_a_coalesce_change_places() {
        for (src, expected) in [
            ("$a ?? $b", "$b ?? $a"),
            ("$a['b'] /* c */ ?? A::$b", "A::$b ?? $a['b']"),
            ("$a ?? ($b = 1)", "($b = 1) ?? $a"),
            ("$a ?? $b = c()", "($b = c()) ?? $a"),
            ("$a ?? ($b ? 1 : null)", "($b ? 1 : null) ?? $a"),
            ("$a ?? $b?->c()", "$b?->c() ?? $a"),
        ] {
            assert_eq!(swapped(&format!("$x = {src};")), [expected], "{src}");
        }
        // The first two of a chain, each time.
        assert_eq!(
            swapped("$x = $a ?? $b ?? $c;"),
            ["$b ?? $c", "$b ?? $a ?? $c", "$c ?? $b"]
        );
        assert_eq!(swapped("$x = $a ?? $b ?? 1;"), ["$b ?? 1", "$b ?? $a ?? 1"]);
    }

    /// PHP says nothing of what is missing there, and with a switch around it it would.
    #[test]
    fn what_can_be_missing_does_not_stand_alone_in_an_empty() {
        for (src, expected) in [
            ("empty($a['z'] ?? 0)", vec!["$a['z'] ?? 0 -> 0"]),
            ("empty(($a->z ?? $b))", vec!["$a->z ?? $b -> $b ?? $a->z"]),
            ("empty(a() ?? 0)", vec!["a() ?? 0 -> a()", "a() ?? 0 -> 0"]),
        ] {
            let made = made(&format!("$x = {src};"), Logic);
            let made: Vec<_> = made.iter().map(|m| m.split_once(' ').unwrap().1).collect();
            assert_eq!(made, expected, "{src}");
        }
    }

    /// What is as good as never null hides the other side, which is the change to that side alone, and null
    /// itself hides nothing.
    #[test]
    fn sides_that_give_no_other_value_do_not_change_places() {
        for right in [
            "null",
            "1",
            "-1",
            "'b'",
            "\"b$c\"",
            "[]",
            "array()",
            "true",
            "\\FALSE",
            "$b . $c",
            "$b + 1",
            "$b > 1",
            "!$b",
            "(int) $b",
            "new A",
            "clone $b",
            "A::class",
            // These can be null, but hardly ever are.
            "B",
            "\\A\\B",
            "A::B",
            "static::B",
            "(self::B)",
            "fn () => 1",
            "function () {}",
            "throw $b",
            "throw new A",
            "exit",
            "isset($b)",
            "$a",
            "__LINE__",
        ] {
            let src = format!("$x = $a ?? {right};");
            assert!(swapped(&src).is_empty(), "{src}");
        }
        assert!(swapped("$x = null ?? $a;").is_empty());
        assert!(made("$a ??= $b;", Logic).is_empty());
    }

    /// Before `??` and in `isset` a variable can be missing, but not when anything is around it.
    #[test]
    fn a_variable_that_can_be_missing_stays_whole() {
        for src in [
            "$x = $a[1 + 2]?->b ?? null;",
            "$x = isset($a[1 + 2]->b);",
            "$x = empty($a[1 + 2]->b);",
            "unset($a[1 + 2]->b);",
            "$a[1 + 2]->b = null;",
            "[$a[1 + 2]->b, 'c' => $d] = $e;",
            "foreach ($e as $a[1 + 2]->b) {}",
            "$x = &$a[1 + 2]->b;",
        ] {
            let found = found_in(&format!("<?php\n{src}"), &FindOptions::default());
            let inside = 6 + src.find("[1 + 2]").unwrap();
            assert_eq!(made(src, Arithmetic).len(), 5, "{src}");
            for m in &found.mutants {
                let around = m.span.start < inside && m.span.end > inside && m.span.start > 6;
                assert!(!around || m.original.contains("??"), "{src}: {m:?}");
            }
        }
    }

    #[test]
    fn a_not_goes_away() {
        assert_eq!(made("$x = !$a;", Logic), ["1:6 !$a -> $a"]);
        assert_eq!(
            made("$x = !($a = $b);", Logic),
            ["1:6 !($a = $b) -> $a = $b"]
        );
        assert_eq!(
            made("$x = !!$a;", Logic),
            ["1:6 !!$a -> !$a", "1:7 !$a -> $a"]
        );
    }

    #[test]
    fn compound_assignments_become_each_other_and_a_plain_one() {
        for group in [&SUMS[..], &BITS] {
            for op in group {
                let others = (group.iter().filter(|other| *other != op)).chain([&""]);
                let expected: Vec<String> = others
                    .map(|other| format!("1:1 $a->b {op}= $c -> $a->b {other}= $c"))
                    .collect();
                assert_eq!(made(&format!("$a->b {op}= $c;"), Assignment), expected);
            }
        }
        assert_eq!(
            made("$a ??= $b; $a .= 'c'; $a = $b;", Assignment),
            ["1:1 $a ??= $b -> $a = $b", "1:12 $a .= 'c' -> $a = 'c'"]
        );
    }

    #[test]
    fn increments_become_decrements() {
        assert_eq!(
            made("$a++; ++$a; $b->c--; --$b[0];", Assignment),
            [
                "1:1 $a++ -> $a--",
                "1:7 ++$a -> --$a",
                "1:13 $b->c-- -> $b->c++",
                "1:22 --$b[0] -> ++$b[0]",
            ]
        );
    }

    #[test]
    fn a_sign_becomes_the_others_and_nothing() {
        for (sign, others) in [("+", ["-", "~"]), ("-", ["+", "~"]), ("~", ["+", "-"])] {
            let mut expected = others
                .map(|new| format!("1:6 {sign}$a -> {new}$a"))
                .to_vec();
            expected.push(format!("1:6 {sign}$a -> $a"));
            assert_eq!(made(&format!("$x = {sign}$a;"), Mutator::Sign), expected);
        }
    }

    #[test]
    fn before_a_number_a_sign_leaves_out_what_is_the_same() {
        let sign = |src| made(src, Mutator::Sign);
        assert_eq!(sign("$x = -5;"), ["1:6 -5 -> +5"]);
        assert_eq!(sign("$x = -.5;"), ["1:6 -.5 -> +.5", "1:6 -.5 -> ~.5"]);
        assert_eq!(sign("$x = +5;"), ["1:6 +5 -> -5", "1:6 +5 -> ~5"]);
        assert_eq!(sign("$x = ~5;"), ["1:6 ~5 -> -5", "1:6 ~5 -> 5"]);
    }

    #[test]
    fn a_cast_goes_away() {
        for cast in ["int", "string", "bool", "float", "array", "object", "INT"] {
            assert_eq!(
                made(&format!("$x = ({cast}) ($a + $b);"), Cast),
                [format!("1:6 ({cast}) ($a + $b) -> $a + $b")]
            );
        }
        assert!(made("$x = @$a;", Cast).is_empty());
    }

    #[test]
    fn a_dot_loses_a_side_or_swaps_them() {
        assert_eq!(
            made("$x = 'a' . $b;", Collection),
            [
                "1:6 'a' . $b -> $b",
                "1:6 'a' . $b -> 'a'",
                "1:6 'a' . $b -> $b . 'a'",
            ]
        );
        assert_eq!(
            made("$x = 'a' . $b . ($c ?: $d);", Collection)[..3],
            [
                "1:6 'a' . $b . ($c ?: $d) -> $c ?: $d",
                "1:6 'a' . $b . ($c ?: $d) -> 'a' . $b",
                "1:6 'a' . $b . ($c ?: $d) -> 'a' . ($c ?: $d) . $b",
            ]
        );
        has(
            "$x = 'a' . $b + $c;",
            Collection,
            &["1:6 'a' . $b + $c -> $b + $c . 'a'"],
        );
        // The same on both sides.
        assert_eq!(made("$x = $a . $a;", Collection).len(), 1);
    }

    #[test]
    fn a_long_chain_is_changed_up_to_a_limit() {
        let src = format!("<?php\n$x = 0{};\n", " + 1".repeat(MAX_OPERATORS + 10));
        let found = found_in(&src, &FindOptions::default());
        let sums = found.mutants.iter().filter(|m| m.mutator == Arithmetic);
        assert_eq!(sums.count(), 5 * (MAX_OPERATORS + 1));
        assert_eq!(found.skipped.len(), 9);
        assert!(found.skipped.iter().all(|s| s.reason == LONG_CHAIN));
    }
}
