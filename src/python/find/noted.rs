//! What `covered` has to know of the tests: what they compare, and what else they do.

use super::*;
use crate::covered::{Kind, Side, Values};

/// Built-in functions that only give an answer. Not `any`, `list`, `max` or `sum`: those use up an
/// iterator, and what comes after them finds it empty.
const HARMLESS: [&str; 18] = [
    "abs",
    "bool",
    "callable",
    "chr",
    "float",
    "getattr",
    "hasattr",
    "hash",
    "id",
    "int",
    "isinstance",
    "issubclass",
    "len",
    "ord",
    "repr",
    "round",
    "str",
    "type",
];

/// Methods of a text that only give an answer. A name that a project would also give to something
/// with an effect is not here: `cache.get`, `api.keys`, `path.exists`.
const METHODS: [&str; 15] = [
    "casefold",
    "endswith",
    "isalnum",
    "isalpha",
    "isdecimal",
    "isdigit",
    "isidentifier",
    "isnumeric",
    "isspace",
    "lower",
    "lstrip",
    "rstrip",
    "startswith",
    "strip",
    "upper",
];

struct Collector<'f, 'a> {
    finder: &'f Finder<'a>,
    found: Vec<Span>,
    repeated: Vec<Span>,
    /// How many functions are around this place.
    functions: usize,
}

impl<'a> Visitor<'a> for Collector<'_, 'a> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        let is_harmful = match expr {
            Expr::Call(call) => !self.finder.is_harmless(&call.func),
            Expr::Compare(node) => asks(node),
            Expr::Await(_) | Expr::Yield(_) | Expr::YieldFrom(_) | Expr::Named(_) => true,
            _ => false,
        };
        if is_harmful {
            self.found.push(span_of(expr.range()));
        }
        if matches!(
            expr,
            Expr::Lambda(_)
                | Expr::ListComp(_)
                | Expr::SetComp(_)
                | Expr::DictComp(_)
                | Expr::Generator(_)
        ) {
            self.repeated.push(span_of(expr.range()));
        }
        visitor::walk_expr(self, expr);
    }

    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        let function = usize::from(matches!(stmt, Stmt::FunctionDef(_)));
        match stmt {
            Stmt::FunctionDef(_) if self.functions > 0 => {
                self.repeated.push(span_of(stmt.range()));
            }
            Stmt::For(node) => {
                self.repeated
                    .extend(node.body.iter().map(|it| span_of(it.range())));
            }
            Stmt::While(node) => {
                self.repeated.push(span_of(node.test.range()));
                self.repeated
                    .extend(node.body.iter().map(|it| span_of(it.range())));
            }
            _ => {}
        }
        self.functions += function;
        visitor::walk_stmt(self, stmt);
        self.functions -= function;
    }
}

/// Whether an `in` can do more than answer: it uses up an iterator, and a mock counts it. Not where
/// what it looks in is written out.
fn asks(node: &ast::ExprCompare) -> bool {
    (node.ops.iter().zip(&node.operands[1..])).any(|(op, right)| {
        let is_written = matches!(
            right,
            Expr::Tuple(_)
                | Expr::List(_)
                | Expr::Set(_)
                | Expr::StringLiteral(_)
                | Expr::BytesLiteral(_)
        );
        matches!(op, CmpOp::In | CmpOp::NotIn) && !is_written
    })
}

impl<'a> Finder<'a> {
    /// The code that does more than give a value. Another operator, a key or a property is not
    /// in it, though a class can give those an effect. With it comes the code that one call can run
    /// more than once.
    pub(super) fn harmful_in(&self, suite: &'a [Stmt]) -> (Harmful, Repeated) {
        let mut collector = Collector {
            finder: self,
            found: Vec::new(),
            repeated: Vec::new(),
            functions: 0,
        };
        collector.visit_body(suite);
        (
            Harmful::new(collector.found),
            Repeated::new(collector.repeated),
        )
    }

    fn is_harmless(&self, function: &Expr) -> bool {
        match function {
            Expr::Name(name) => HARMLESS.contains(&name.id.as_str()) && !self.bound.has(&name.id),
            Expr::Attribute(method) => METHODS.contains(&method.attr.as_str()),
            _ => false,
        }
    }

    /// Notes a test and what is in it of which only the truth counts. A comparison anywhere else
    /// can give any object, so nothing is noted there.
    pub(super) fn note_tests(&mut self, test: &Expr, side_of: Option<Side>) {
        let kind = match test {
            Expr::BoolOp(node) if node.op == BoolOp::And => Kind::And,
            Expr::BoolOp(_) => Kind::Or,
            Expr::Compare(node) => match comparison(node, &self.bound) {
                Some(kind) => kind,
                None => return,
            },
            _ => Kind::Other,
        };
        let span = span_of(test.range());
        let row = self.tests.len();
        self.tests.push(Test {
            span,
            kind,
            side_of,
            is_boolean: true,
            is_harmless: !self.harmful.is_in(span),
        });
        match test {
            Expr::BoolOp(node) => {
                for (index, value) in node.values.iter().enumerate() {
                    let is_last = index + 1 == node.values.len();
                    self.note_tests(value, Some(Side { row, is_last }));
                }
            }
            Expr::UnaryOp(node) if node.op == UnaryOp::Not => self.note_tests(&node.operand, None),
            _ => {}
        }
    }

    /// What a `not` typed in front of this test does. In front of `a and b` it goes with `a`, and
    /// in front of `a and b or c` with a side of a side.
    pub(super) fn answer_with_not(&self, test: &Expr) -> Option<Answer> {
        let is_open = |expr: &Expr| !self.parenthesized(expr.range());
        match test {
            Expr::BoolOp(node) if is_open(test) => {
                let first = &node.values[0];
                (!first.is_bool_op_expr() || !is_open(first)).then_some(Answer::SidesNot)
            }
            Expr::If(_) if is_open(test) => None,
            _ => Some(Answer::Not),
        }
    }
}

/// None for an order beside `None`, which always raises: that covers nothing and nothing covers it.
fn comparison(node: &ast::ExprCompare, bound: &Bindings) -> Option<Kind> {
    let ([op], [left, right]) = (&*node.ops, &*node.operands) else {
        return Some(Kind::Other);
    };
    let is_order = matches!(op, CmpOp::Lt | CmpOp::LtE | CmpOp::Gt | CmpOp::GtE);
    let has = |is: fn(&Expr) -> bool| is(left) || is(right);
    if is_order && has(Expr::is_none_literal_expr) {
        return None;
    }
    let is_known = |side: &Expr| match side {
        Expr::StringLiteral(_) | Expr::BytesLiteral(_) => true,
        // Python itself makes sure that this is a number.
        Expr::Call(call) => is_named(&call.func, "len") && !bound.has("len"),
        _ => is_signed_number(side),
    };
    let values = if is_known(left) || is_known(right) {
        Values::PythonLiteral
    } else if has(is_constant) {
        Values::PythonConstant
    } else {
        Values::Python
    };
    let number = |side: &Expr| match side {
        Expr::NumberLiteral(number) if number.value.is_int() => Some(span_of(side.range())),
        _ => None,
    };
    Some(match op {
        // The one is `not` the other.
        CmpOp::In | CmpOp::NotIn => Kind::Other,
        _ => Kind::Comparison {
            operator: op.as_str(),
            values,
            numbers: [number(left), number(right)],
        },
    })
}
