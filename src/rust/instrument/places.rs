//! What the tree says about the places where a switch cannot stand right around the change.

use crate::mutant::Span;
use crate::rust::find::has_statics;
use crate::rust::parse::{place_of, span_of};
use std::collections::{HashMap, HashSet};
use syn::parse::ParseStream;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::*;

/// How much code can be written once more for each change in it. Without an end a table of
/// thousands of numbers would be in the file thousands of times.
const MAX_COPY: usize = 10_000;

/// Macros that show the code of their only argument when they fail.
const SHOWS_CODE: [&str; 3] = ["assert", "debug_assert", "ensure"];

pub(super) struct FunctionPlace {
    /// From its first word to the end of its body.
    pub span: Span,
    /// The word `const` in front of it.
    pub constant: Option<Span>,
    /// The function that it is in.
    outer: Option<usize>,
}

/// An `if` with nothing but a `let` in its test.
pub(super) struct IfLet {
    /// From `if` up to and with the `=`.
    pub head: Span,
    pub pattern: Span,
    /// Where the block behind the test starts and ends.
    pub block: Span,
    pub else_word: Option<Span>,
    /// Behind the `else` of another `if`, where only a block or an `if` can stand.
    pub is_else: bool,
}

/// What changes `inside` is written around `around`.
struct Held {
    inside: Span,
    around: Span,
}

#[derive(Default)]
pub(super) struct Places {
    pub has_statics: bool,
    /// In the order of the source.
    pub functions: Vec<FunctionPlace>,
    /// By the start of the test.
    pub if_lets: HashMap<usize, IfLet>,
    /// Where the guards of arms start that have a `let` among their tests.
    pub guards_with_let: HashSet<usize>,
    /// The outermost macros that show their code, in the order of the source.
    asserts: Vec<Span>,
    /// In the order of the source, none in another.
    held: Vec<Held>,
    /// Chains of calls that can give a part of something that they made themselves, and the
    /// expression at whose end that goes away. `None` for a place that would become a copy.
    parts: HashMap<Span, Option<Span>>,
    /// Expressions with nothing behind them where brackets need a sign there.
    needs_sign: HashMap<Span, &'static str>,
}

fn holds(outer: Span, inner: Span) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

/// The last of `all` that starts before `span` ends up in it, when it holds `span` and more.
fn around<T>(all: &[T], place: impl Fn(&T) -> Span, span: Span) -> Option<&T> {
    let next = all.partition_point(|it| place(it).start <= span.start);
    let found = &all[next.checked_sub(1)?];
    holds(place(found), span).then_some(found)
}

impl Places {
    pub fn of(file: &File) -> Places {
        let mut reader = Reader {
            places: Places {
                has_statics: has_statics(file),
                ..Places::default()
            },
            ..Reader::default()
        };
        reader.visit_file(file);
        reader.places
    }

    /// The innermost function that a change is in.
    pub fn function_of(&self, span: Span) -> Option<usize> {
        let next = (self.functions).partition_point(|it| it.span.start <= span.start);
        let mut at = next.checked_sub(1);
        while let Some(index) = at {
            if holds(self.functions[index].span, span) {
                return at;
            }
            at = self.functions[index].outer;
        }
        None
    }

    /// The macro around a change that would show the switch when it fails.
    pub fn assert_around(&self, span: Span) -> Option<Span> {
        let found = *around(&self.asserts, |it| *it, span)?;
        (found != span).then_some(found)
    }

    /// What the switch of an expression goes around. `None` when it would work on a copy.
    pub fn around(&self, span: Span) -> Option<Span> {
        if let Some(held) = around(&self.held, |it| it.inside, span) {
            return Some(held.around);
        }
        self.parts.get(&span).copied().unwrap_or(Some(span))
    }

    /// What has to stand behind the brackets around an expression.
    pub fn sign_behind(&self, span: Span) -> &'static str {
        self.needs_sign.get(&span).copied().unwrap_or_default()
    }
}

#[derive(Default)]
struct Reader {
    places: Places,
    /// The functions around, the innermost last.
    functions: Vec<usize>,
    /// The outermost expression at whose end goes away what is made where the walk is.
    whole: Option<Span>,
    /// Set just before the walk goes to what a method, a field or a `?` is on.
    is_base: bool,
    /// Set just before the walk goes to what stands behind an `else`.
    is_else: bool,
    /// Whether the walk is in one of `held`.
    is_held: bool,
    /// Whether the walk is in one of `asserts`.
    is_shown: bool,
}

fn without_brackets(mut it: &Expr) -> &Expr {
    loop {
        it = match it {
            Expr::Paren(node) => &node.expr,
            Expr::Group(node) => &node.expr,
            _ => return it,
        };
    }
}

fn last_name(path: &Path) -> String {
    (path.segments.last()).map_or_else(String::new, |last| last.ident.to_string())
}

/// `A`, `a::B` or `None`: a constant, or a variant.
fn names_a_constant(it: &Expr) -> bool {
    matches!(it, Expr::Path(node) if last_name(&node.path).starts_with(char::is_uppercase))
}

/// Whether the compiler can put this into the program itself, so that `&` in front of it gives a
/// reference that stays. A switch in it would end that.
fn is_constant(it: &Expr) -> bool {
    match it {
        Expr::Lit(_) => true,
        Expr::Path(_) => names_a_constant(it),
        Expr::Paren(node) => is_constant(&node.expr),
        Expr::Group(node) => is_constant(&node.expr),
        Expr::Reference(node) => node.mutability.is_none() && is_constant(&node.expr),
        Expr::Unary(node) => !matches!(node.op, UnOp::Deref(_)) && is_constant(&node.expr),
        Expr::Cast(node) => is_constant(&node.expr),
        Expr::Array(node) => node.elems.iter().all(is_constant),
        Expr::Tuple(node) => node.elems.iter().all(is_constant),
        Expr::Repeat(node) => is_constant(&node.expr),
        Expr::Call(node) => names_a_constant(&node.func) && node.args.iter().all(is_constant),
        Expr::Struct(node) => {
            node.rest.is_none() && node.fields.iter().all(|field| is_constant(&field.expr))
        }
        Expr::Binary(node) => {
            let plain = matches!(
                node.op,
                BinOp::Add(_)
                    | BinOp::Sub(_)
                    | BinOp::Mul(_)
                    | BinOp::BitAnd(_)
                    | BinOp::BitOr(_)
                    | BinOp::BitXor(_)
            );
            plain && is_constant(&node.left) && is_constant(&node.right)
        }
        _ => false,
    }
}

/// The number that gets its type from the `as` behind it. Inside of an `if` it would be an `i32`,
/// and `3_000_000_000 as u64` another number without any error.
fn typed_by_cast(it: &Expr) -> Option<Span> {
    let last = |block: &Block| match block.stmts.last() {
        Some(Stmt::Expr(value, None)) => typed_by_cast(value),
        _ => None,
    };
    match without_brackets(it) {
        it @ Expr::Lit(_) => Some(span_of(it)),
        it @ Expr::Unary(node) => typed_by_cast(&node.expr).map(|_| span_of(it)),
        Expr::Block(node) => last(&node.block),
        Expr::Unsafe(node) => last(&node.block),
        _ => None,
    }
}

/// Whether one of the tests in a row of `&&` is a `let`.
fn has_let(mut it: &Expr) -> bool {
    while let Expr::Binary(node) = it {
        if matches!(*node.right, Expr::Let(_)) {
            return true;
        }
        it = &node.left;
    }
    matches!(it, Expr::Let(_))
}

/// What a link of a chain is on.
fn base_of(it: &Expr) -> Option<&Expr> {
    match it {
        Expr::MethodCall(node) => Some(&node.receiver),
        Expr::Field(node) => Some(&node.base),
        Expr::Index(node) => Some(&node.expr),
        Expr::Await(node) => Some(&node.base),
        Expr::Try(node) => Some(&node.expr),
        _ => None,
    }
}

/// Methods that `find` changes and that can give a part of what they are on.
fn gives_a_part(name: &str) -> bool {
    name.starts_with("trim")
        || matches!(
            name,
            "first" | "last" | "find" | "rfind" | "min" | "max" | "min_by_key" | "max_by_key"
        )
}

/// Methods whose result is never a part of what they are on.
fn gives_its_own(name: &str) -> bool {
    name.starts_with("is_")
        || matches!(
            name,
            "contains"
                | "count"
                | "ends_with"
                | "eq"
                | "into_owned"
                | "len"
                | "ne"
                | "parse"
                | "replace"
                | "starts_with"
                | "to_ascii_lowercase"
                | "to_ascii_uppercase"
                | "to_lowercase"
                | "to_owned"
                | "to_string"
                | "to_uppercase"
                | "to_vec"
        )
}

/// Whether all of this stays after the expression that it is in.
fn stays(mut it: &Expr) -> bool {
    loop {
        it = match without_brackets(it) {
            Expr::Path(_) | Expr::Lit(_) => return true,
            Expr::Field(node) => &node.base,
            Expr::Index(node) => &node.expr,
            Expr::Reference(node) => &node.expr,
            Expr::Unary(node) if matches!(node.op, UnOp::Deref(_)) => &node.expr,
            _ => return false,
        };
    }
}

/// Whether the value of a whole chain can be a part of something that the chain made itself.
fn can_borrow_from_itself(chain: &Expr) -> bool {
    let mut it = chain;
    loop {
        if let Expr::MethodCall(node) = it {
            let name = node.method.to_string();
            if gives_its_own(&name) {
                return false;
            }
            if gives_a_part(&name) && !stays(&node.receiver) {
                return true;
            }
        }
        match base_of(it) {
            Some(base) => it = without_brackets(base),
            None => return false,
        }
    }
}

/// Whether nobody has to write a comma behind this in an arm.
fn is_like_a_block(it: &Expr) -> bool {
    matches!(
        it,
        Expr::Block(_)
            | Expr::Const(_)
            | Expr::ForLoop(_)
            | Expr::If(_)
            | Expr::Loop(_)
            | Expr::Match(_)
            | Expr::TryBlock(_)
            | Expr::Unsafe(_)
            | Expr::While(_)
    )
}

impl Reader {
    fn function(&mut self, signature: &Signature, body: &Block, walk: impl FnOnce(&mut Self)) {
        let constant = (signature.constness.as_ref()).map(|word| place_of(word.span));
        self.places.functions.push(FunctionPlace {
            span: Span {
                start: span_of(signature).start,
                end: place_of(body.brace_token.span.close()).end,
            },
            constant,
            outer: self.functions.last().copied(),
        });
        self.functions.push(self.places.functions.len() - 1);
        self.apart(walk);
        self.functions.pop();
    }

    /// Goes to something that ends what is made in it.
    fn apart(&mut self, walk: impl FnOnce(&mut Self)) {
        let whole = self.whole.take();
        walk(self);
        self.whole = whole;
    }

    fn value(&mut self, it: &Expr) {
        self.apart(|this| this.visit_expr(it));
    }

    fn held(&mut self, it: &Expr) {
        let whole = |it: &Expr| {
            let span = span_of(it);
            (span.end - span.start <= MAX_COPY).then_some(span)
        };
        let found = match it {
            Expr::Reference(_) if is_constant(it) => whole(it).map(|span| (span, span)),
            Expr::Cast(node) if is_constant(&node.expr) => whole(it).map(|span| (span, span)),
            Expr::Cast(node) => typed_by_cast(&node.expr).zip(whole(it)),
            _ => None,
        };
        if let Some((inside, around)) = found {
            self.places.held.push(Held { inside, around });
        }
    }

    fn chain(&mut self, it: &Expr) {
        if can_borrow_from_itself(it) {
            let is_place = matches!(it, Expr::Field(_) | Expr::Index(_));
            let span = span_of(it);
            let whole = self.whole.filter(|whole| *whole != span);
            let around = match whole {
                Some(whole) if whole.end - whole.start <= MAX_COPY => Some(whole),
                // All that is wrong then is that it does not compile.
                _ => (!is_place).then_some(span),
            };
            self.places.parts.insert(span, around);
        }
    }

    fn r#if(&mut self, node: &ExprIf) {
        let is_else = std::mem::take(&mut self.is_else);
        if let Expr::Let(test) = &*node.cond {
            let start = place_of(node.if_token.span).start;
            self.places.if_lets.insert(
                span_of(&*node.cond).start,
                IfLet {
                    head: Span {
                        start,
                        end: place_of(test.eq_token.span).end,
                    },
                    pattern: span_of(&*test.pat),
                    block: place_of(node.then_branch.brace_token.span.join()),
                    else_word: (node.else_branch.as_ref()).map(|(word, _)| place_of(word.span)),
                    is_else,
                },
            );
        }
        self.value(&node.cond);
        self.visit_block(&node.then_branch);
        if let Some((_, other)) = &node.else_branch {
            self.is_else = matches!(&**other, Expr::If(_));
            self.value(other);
            self.is_else = false;
        }
    }

    /// `is_closed` says that nothing has to stand behind it.
    fn read_macro(&mut self, mac: &Macro, whole: Span, is_closed: bool) {
        let list = Punctuated::<Expr, Token![,]>::parse_terminated;
        if let Ok(values) = mac.parse_body_with(list) {
            let shows = values.len() == 1 && SHOWS_CODE.contains(&last_name(&mac.path).as_str());
            let is_first = shows && !self.is_shown;
            if is_first {
                self.places.asserts.push(whole);
                self.is_shown = true;
            }
            if is_closed {
                self.places.needs_sign.insert(whole, ";");
            }
            values.iter().for_each(|value| self.visit_expr(value));
            if is_first {
                self.is_shown = false;
            }
            return;
        }
        // `a; b` of a `vec!`, and `a, pattern if b` of a `matches!`.
        let others = mac.parse_body_with(|input: ParseStream<'_>| {
            let value: Expr = input.parse()?;
            if input.parse::<Option<Token![;]>>()?.is_some() {
                return Ok([Some(value), Some(input.parse()?)]);
            }
            input.parse::<Token![,]>()?;
            Pat::parse_multi_with_leading_vert(input)?;
            let guard = match input.parse::<Option<Token![if]>>()? {
                Some(_) => Some(input.parse()?),
                None => None,
            };
            input.parse::<Option<Token![,]>>()?;
            Ok([None, guard])
        });
        let is_vec = last_name(&mac.path) == "vec";
        for value in others.into_iter().flatten().flatten() {
            if is_vec {
                self.visit_expr(&value);
            } else {
                self.value(&value);
            }
        }
    }
}

impl<'ast> Visit<'ast> for Reader {
    // What has no changes in it.

    fn visit_attribute(&mut self, _: &'ast Attribute) {}
    fn visit_type(&mut self, _: &'ast Type) {}
    fn visit_pat(&mut self, _: &'ast Pat) {}
    fn visit_item_macro(&mut self, it: &'ast ItemMacro) {
        if it.ident.is_none() {
            self.read_macro(&it.mac, span_of(&it.mac), false);
        }
    }

    fn visit_item_fn(&mut self, it: &'ast ItemFn) {
        self.function(&it.sig, &it.block, |this| visit::visit_item_fn(this, it));
    }

    fn visit_impl_item_fn(&mut self, it: &'ast ImplItemFn) {
        self.function(&it.sig, &it.block, |this| {
            visit::visit_impl_item_fn(this, it);
        });
    }

    fn visit_trait_item_fn(&mut self, it: &'ast TraitItemFn) {
        if let Some(body) = &it.default {
            self.function(&it.sig, body, |this| visit::visit_trait_item_fn(this, it));
        }
    }

    fn visit_block(&mut self, it: &'ast Block) {
        self.apart(|this| visit::visit_block(this, it));
    }

    fn visit_local(&mut self, it: &'ast Local) {
        if let Some(init) = &it.init {
            match &*init.expr {
                // What is made behind this `&` stays for the rest of the block.
                Expr::Reference(node)
                    if !is_constant(&init.expr) && base_of(&node.expr).is_none() =>
                {
                    self.value(&node.expr);
                }
                other => self.value(other),
            }
            if let Some((_, other)) = &init.diverge {
                self.value(other);
            }
        }
    }

    fn visit_stmt(&mut self, it: &'ast Stmt) {
        self.apart(|this| match it {
            Stmt::Macro(node) => {
                let whole = span_of(&node.mac);
                this.whole = Some(whole);
                let is_closed = node.semi_token.is_none()
                    && matches!(node.mac.delimiter, MacroDelimiter::Brace(_));
                this.read_macro(&node.mac, whole, is_closed);
            }
            _ => visit::visit_stmt(this, it),
        });
    }

    fn visit_arm(&mut self, it: &'ast Arm) {
        if let Pat::Guard(node) = &it.pat {
            if has_let(&node.guard) {
                (self.places.guards_with_let).insert(span_of(&*node.guard).start);
            }
            self.value(&node.guard);
        }
        if it.comma.is_none() && is_like_a_block(&it.body) {
            self.places.needs_sign.insert(span_of(&*it.body), ",");
        }
        self.value(&it.body);
    }

    fn visit_expr(&mut self, it: &'ast Expr) {
        let is_base = std::mem::take(&mut self.is_base);
        if self.whole.is_none() {
            self.whole = Some(span_of(it));
        }
        let was_held = self.is_held;
        if !was_held {
            let before = self.places.held.len();
            self.held(it);
            self.is_held = self.places.held.len() > before;
        }
        if !is_base && base_of(it).is_some() {
            self.chain(it);
        }
        match it {
            Expr::Paren(node) => {
                self.is_base = is_base;
                self.visit_expr(&node.expr);
            }
            Expr::Group(node) => {
                self.is_base = is_base;
                self.visit_expr(&node.expr);
            }
            Expr::MethodCall(node) => {
                self.is_base = true;
                self.visit_expr(&node.receiver);
                self.is_base = false;
                node.args.iter().for_each(|value| self.visit_expr(value));
            }
            Expr::Index(node) => {
                self.is_base = true;
                self.visit_expr(&node.expr);
                self.is_base = false;
                self.visit_expr(&node.index);
            }
            Expr::Field(_) | Expr::Await(_) | Expr::Try(_) => {
                self.is_base = true;
                base_of(it).into_iter().for_each(|on| self.visit_expr(on));
                self.is_base = false;
            }
            Expr::Binary(node) if matches!(node.op, BinOp::And(_) | BinOp::Or(_)) => {
                self.value(&node.left);
                self.value(&node.right);
            }
            Expr::Assign(node) => {
                self.visit_expr(&node.left);
                self.value(&node.right);
            }
            Expr::If(node) => self.r#if(node),
            Expr::Let(node) => self.value(&node.expr),
            Expr::Match(node) => {
                self.value(&node.expr);
                self.apart(|this| node.arms.iter().for_each(|arm| this.visit_arm(arm)));
            }
            Expr::ForLoop(node) => {
                self.value(&node.expr);
                self.visit_block(&node.body);
            }
            Expr::While(node) => {
                self.value(&node.cond);
                self.visit_block(&node.body);
            }
            Expr::Closure(node) => self.value(&node.body),
            Expr::Return(ExprReturn { expr, .. }) | Expr::Break(ExprBreak { expr, .. }) => {
                expr.iter().for_each(|value| self.value(value));
            }
            Expr::Macro(node) => self.read_macro(&node.mac, span_of(&node.mac), false),
            _ => visit::visit_expr(self, it),
        }
        self.is_held = was_held;
    }
}
