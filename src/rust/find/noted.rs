//! What `covered` has to know of the tests: what they compare, and what else they do.

use super::conditions::has_let;
use super::operators::{is_equality, is_order, sign_of};
use super::*;
use crate::covered::{Kind, Side, Test, Values};
use crate::mutant::Answer;

/// Methods that only give an answer, whatever they are called on. A name that a project would also
/// give to something with an effect is not here, such as `get`, `contains` or `exists`. Neither is
/// one that can panic on some value, such as `abs` in a debug build.
const METHODS: [&str; 39] = [
    "as_bytes",
    "as_deref",
    "as_path",
    "as_ref",
    "as_slice",
    "as_str",
    "bytes",
    "chars",
    "ends_with",
    "eq_ignore_ascii_case",
    "is_absolute",
    "is_alphabetic",
    "is_alphanumeric",
    "is_ascii",
    "is_ascii_alphabetic",
    "is_ascii_alphanumeric",
    "is_ascii_digit",
    "is_ascii_hexdigit",
    "is_ascii_punctuation",
    "is_ascii_uppercase",
    "is_ascii_whitespace",
    "is_empty",
    "is_err",
    "is_finite",
    "is_nan",
    "is_none",
    "is_numeric",
    "is_ok",
    "is_some",
    "is_whitespace",
    "iter",
    "len",
    "starts_with",
    "to_ascii_lowercase",
    "to_lowercase",
    "to_uppercase",
    "trim",
    "trim_end",
    "trim_start",
];

/// These also take a function, which they call.
const TAKE_A_FUNCTION: [&str; 2] = ["ends_with", "starts_with"];

/// These take from an iterator, so it has to be made right there. What they call as well.
const OF_ITERATORS: [&str; 2] = ["all", "any"];
const ITERATORS: [&str; 3] = ["bytes", "chars", "iter"];

/// Whether something in an expression can do more than give an answer, or panic.
#[derive(Default)]
struct Harm(bool);

impl<'ast> Visit<'ast> for Harm {
    fn visit_expr(&mut self, it: &'ast Expr) {
        self.0 |= match it {
            Expr::Assign(_)
            | Expr::Await(_)
            | Expr::Break(_)
            | Expr::Continue(_)
            | Expr::Index(_)
            | Expr::Return(_)
            | Expr::Try(_)
            | Expr::TryBlock(_)
            | Expr::Verbatim(_)
            | Expr::Yield(_) => true,
            // All others assign, or can go past what the type holds.
            Expr::Binary(node) => {
                let sign = sign_of(&node.op);
                let is_answer = is_order(sign) || is_equality(sign);
                !is_answer && !matches!(sign, "&&" | "||" | "&" | "|" | "^")
            }
            Expr::Unary(node) if matches!(node.op, UnOp::Neg(_)) => !is_known(it),
            Expr::Call(node) => {
                !matches!(&*node.func, Expr::Path(path) if is_type(&name_of(&path.path)))
            }
            Expr::MethodCall(node) => !is_harmless(node),
            _ => false,
        };
        if !self.0 {
            visit::visit_expr(self, it);
        }
    }

    fn visit_macro(&mut self, it: &'ast Macro) {
        let parts = (name_of(&it.path) == "matches").then(|| it.parse_body::<Matches>());
        let Some(Ok(parts)) = parts else {
            self.0 = true;
            return;
        };
        let mut inside = Harm::default();
        inside.visit_expr(&parts.value);
        if let Some(guard) = &parts.guard {
            inside.visit_expr(guard);
        }
        self.0 |= inside.0;
    }
}

/// `Some` or a type of the project. A name in capitals alone can be a function in a constant.
fn is_type(name: &str) -> bool {
    name.starts_with(char::is_uppercase) && name.contains(char::is_lowercase)
}

fn is_harmless(node: &ExprMethodCall) -> bool {
    let has = |names: &[&str], call: &ExprMethodCall| names.iter().any(|name| call.method == name);
    let on = without_brackets(&node.receiver);
    if has(&OF_ITERATORS, node) {
        let is_written = matches!(node.args.first(), Some(Expr::Closure(_)));
        return is_written && matches!(on, Expr::MethodCall(made) if has(&ITERATORS, made));
    }
    if node.method == "contains" {
        return matches!(on, Expr::Array(_) | Expr::Range(_) | Expr::Lit(_));
    }
    has(&METHODS, node) && (!has(&TAKE_A_FUNCTION, node) || node.args.iter().all(is_text))
}

/// Whether it is certain that this is a text, a character or a list of them, and not a function.
fn is_text(it: &Expr) -> bool {
    match without_brackets(it) {
        Expr::Lit(_) | Expr::Array(_) => true,
        Expr::Reference(node) => is_text(&node.expr),
        Expr::MethodCall(node) => node.method == "as_str",
        _ => false,
    }
}

/// A number or a text as it is written, or what `len` gives. All that compares with one has an order
/// and an `==` that belong together.
fn is_known(it: &Expr) -> bool {
    match without_brackets(it) {
        Expr::Lit(_) => true,
        Expr::Unary(node) if matches!(node.op, UnOp::Neg(_)) => {
            matches!(without_brackets(&node.expr), Expr::Lit(_))
        }
        Expr::MethodCall(node) => node.method == "len" && node.args.is_empty(),
        _ => false,
    }
}

/// The place of a whole number, with its sign.
fn whole_number(it: &Expr) -> Option<Span> {
    let it = without_brackets(it);
    let number = match it {
        Expr::Unary(node) if matches!(node.op, UnOp::Neg(_)) => without_brackets(&node.expr),
        other => other,
    };
    matches!(
        number,
        Expr::Lit(ExprLit {
            lit: Lit::Int(_),
            ..
        })
    )
    .then(|| span_of(it))
}

impl Finder<'_> {
    /// Notes a test, or a comparison or a row that is a value, and what is in it of which only the
    /// truth counts.
    pub(super) fn note_tests(&mut self, it: &Expr) {
        if !self.is_long() {
            self.note(it, None, MAX_OPERATORS - self.operators);
        }
    }

    /// `more` is how many rows in rows are still looked at.
    fn note(&mut self, it: &Expr, side_of: Option<Side>, more: usize) {
        let it = without_brackets(it);
        let kind = match it {
            // Nothing makes a row with a `let` in it true or false.
            Expr::Binary(node) if has_let(it) => {
                if more > 0 {
                    self.note(&node.left, None, more - 1);
                    self.note(&node.right, None, more - 1);
                }
                return;
            }
            Expr::Let(_) => return,
            Expr::Binary(node) => match sign_of(&node.op) {
                "&&" => Kind::And,
                "||" => Kind::Or,
                sign if is_order(sign) || is_equality(sign) => {
                    let sides = [&*node.left, &*node.right];
                    Kind::Comparison {
                        operator: sign,
                        values: if sides.iter().any(|side| is_known(side)) {
                            Values::RustLiteral
                        } else {
                            Values::Rust
                        },
                        numbers: sides.map(whole_number),
                    }
                }
                _ => Kind::Other,
            },
            _ => Kind::Other,
        };
        let is_row = matches!(kind, Kind::And | Kind::Or);
        let mut harm = Harm::default();
        harm.visit_expr(it);
        let row = self.tests.len();
        self.tests.push(Test {
            span: span_of(it),
            kind,
            side_of,
            is_boolean: true,
            is_harmless: !harm.0,
        });
        if let Expr::Binary(node) = it
            && is_row
            && more > 0
        {
            for (side, is_last) in [(&node.left, false), (&node.right, true)] {
                self.note(side, Some(Side { row, is_last }), more - 1);
            }
        }
    }

    /// As `emit`, for a change that does this to a test.
    pub(super) fn emit_as(&mut self, answer: Answer, kind: Mutator, range: Span, text: String) {
        self.answer = Some(answer);
        self.emit(kind, range, text);
        self.answer = None;
    }
}
