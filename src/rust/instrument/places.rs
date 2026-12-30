//! What the tree says about the places where a switch cannot stand right around the change.

use crate::mutant::Span;
use crate::rust::find::{
    MAX_OPERATORS, Matches, Shape, can_be_read_again, gives_a_part_of_a_temporary, has_let,
    holds_a_closure, name_of, only_names, repeated, shows_its_code, thread_locals, whole_if,
    without_brackets,
};
use crate::rust::kept::keeps_something;
use crate::rust::parse::{place_of, span_of};
use quote::ToTokens;
use std::collections::{HashMap, HashSet};
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::*;

/// How much code can be written once more for each change in it. Without an end a table of
/// thousands of numbers would be in the file thousands of times.
pub(super) const MAX_COPY: usize = 10_000;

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
    /// Without its attributes.
    pub whole: Span,
    /// From `if` up to and with the `=`.
    pub head: Span,
    pub pattern: Span,
    /// Where the block behind the test starts and ends.
    pub block: Span,
    pub else_word: Option<Span>,
    /// Behind the `else` of another `if`, where only a block or an `if` can stand.
    pub is_else: bool,
}

/// A pattern with alternatives or a range in it, of an arm, a `let` or a `matches!`.
pub(super) struct Pattern {
    pub span: Span,
    pub shape: Shape,
    /// What it looks at, when that can be read once more.
    pub value: Option<Span>,
    /// Whether that says something else where the names of the pattern count.
    pub is_hidden: bool,
    /// Whether it is in what takes all that it uses with it, a `move` closure.
    pub is_moved: bool,
    /// Its guard, and whether that has a `let` in it.
    pub guard: Option<(Span, bool)>,
    /// From the `let` in front of it to the end of the value.
    pub r#let: Option<Span>,
}

/// Where the switch of an expression goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Around {
    At(Span),
    /// The code that it would have to go around is too long to be there once more.
    TooLong,
    /// It would be around a place, and give a copy of that.
    Copy,
}

/// The outermost expression at whose end goes away what is made in it.
#[derive(Clone, Copy)]
struct Whole {
    span: Span,
    /// The `match`, `if let`, `while let` or `for` in it whose head the walk is in, the outermost.
    /// What a head makes goes away at the end of the whole too, not at the end of the head.
    with_head: Option<Span>,
    /// Whether it is a place that is looked at and not taken.
    is_place: bool,
    /// Its value has a type of its own, so a switch cannot have it on both sides.
    has_closure: bool,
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
    /// By where they start.
    pub patterns: HashMap<usize, Pattern>,
    /// Where the guards of arms start that have a `let` among their tests.
    pub guards_with_let: HashSet<usize>,
    /// The outermost macros that show their code, in the order of the source.
    asserts: Vec<Span>,
    /// In the order of the source, none in another.
    held: Vec<Held>,
    /// Chains of calls that can give a part of something that they made themselves. Their switch
    /// goes around the expression at whose end that goes away.
    parts: HashMap<Span, Around>,
    /// Numbers behind a sign that the compiler refuses some with, as in `a / 0`, and the whole of
    /// that. It only sees it with the switch around both sides.
    operands: HashMap<Span, Span>,
    /// Numbers that are an index, and the code in front of the `[`, which only names something.
    indexes: HashMap<Span, Span>,
    /// What has to stand around brackets that take the place of these expressions.
    signs: HashMap<Span, (&'static str, &'static str)>,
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
                has_statics: keeps_something(file.to_token_stream()),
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

    pub fn around(&self, span: Span) -> Around {
        if let Some(held) = around(&self.held, |it| it.inside, span) {
            return Around::At(held.around);
        }
        if let Some(whole) = self.operands.get(&span) {
            return Around::At(*whole);
        }
        self.parts.get(&span).copied().unwrap_or(Around::At(span))
    }

    /// What this number is an index into, when it does no harm to look there once more.
    pub fn indexed(&self, span: Span) -> Option<Span> {
        self.indexes.get(&span).copied()
    }

    /// Whether this can give a part of something that is gone at the end of a switch around it.
    pub fn can_lose_what_it_gives(&self, span: Span) -> bool {
        self.parts.contains_key(&span)
    }

    /// What has to stand in front of and behind the brackets around an expression.
    pub fn signs_around(&self, span: Span) -> (&'static str, &'static str) {
        self.signs.get(&span).copied().unwrap_or_default()
    }
}

#[derive(Default)]
struct Reader {
    places: Places,
    /// The functions around, the innermost last.
    functions: Vec<usize>,
    /// Around where the walk is. None where one begins.
    whole: Option<Whole>,
    /// Set just before the walk goes to what a method, a field or a `?` is on.
    is_base: bool,
    /// Set just before the walk goes to something that is changed, or that a pattern looks at.
    is_used: bool,
    /// How many calls of the same chain are behind that.
    calls: usize,
    /// Whether what the walk was last in can give a part of something that it made itself.
    gives_a_part: bool,
    /// Set just before the walk goes to what stands behind an `else`.
    is_else: bool,
    /// Whether the walk is in one of `held`.
    is_held: bool,
    /// Whether the walk is in one of `asserts`.
    is_shown: bool,
    /// Whether the walk is in a `move` closure, or an `async move`.
    is_moved: bool,
}

/// `A`, `a::B` or `None`: a constant, or a variant.
fn names_a_constant(it: &Expr) -> bool {
    matches!(it, Expr::Path(node) if name_of(&node.path).starts_with(char::is_uppercase))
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

/// Whether this names something that is there, so that a pattern looks at that and not at a copy.
fn is_place(it: &Expr) -> bool {
    match without_brackets(it) {
        Expr::Field(_) | Expr::Index(_) => true,
        Expr::Unary(node) => matches!(node.op, UnOp::Deref(_)),
        _ => false,
    }
}

/// A whole number as it is written, and its value.
fn whole_number(it: &Expr) -> Option<(Span, u128)> {
    let Expr::Lit(ExprLit { lit, .. }) = without_brackets(it) else {
        return None;
    };
    let Lit::Int(number) = lit else { return None };
    Some((span_of(lit), number.base10_parse().ok()?))
}

/// Whether the compiler can refuse this with a number on the right that is one more or one less.
fn can_be_refused(op: &BinOp, right: u128) -> bool {
    match op {
        BinOp::Div(_) | BinOp::Rem(_) | BinOp::DivAssign(_) | BinOp::RemAssign(_) => right == 1,
        BinOp::Shl(_) | BinOp::Shr(_) | BinOp::ShlAssign(_) | BinOp::ShrAssign(_) => {
            [7, 15, 31, 63, 127].contains(&right)
        }
        _ => false,
    }
}

fn is_assignment(op: &BinOp) -> bool {
    matches!(
        op,
        BinOp::AddAssign(_)
            | BinOp::SubAssign(_)
            | BinOp::MulAssign(_)
            | BinOp::DivAssign(_)
            | BinOp::RemAssign(_)
            | BinOp::BitXorAssign(_)
            | BinOp::BitAndAssign(_)
            | BinOp::BitOrAssign(_)
            | BinOp::ShlAssign(_)
            | BinOp::ShrAssign(_)
    )
}

fn can_be_copied(span: Span) -> bool {
    span.end - span.start <= MAX_COPY
}

impl Whole {
    fn of(it: &Expr) -> Whole {
        Whole {
            span: span_of(it),
            with_head: None,
            is_place: false,
            has_closure: matches!(
                without_brackets(it), Expr::MethodCall(node) if holds_a_closure(node)
            ),
        }
    }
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

    /// Goes to what `it` looks at, such as the `a` of `match a {}`.
    fn head(&mut self, it: &Expr, head: &Expr) {
        let whole = self.whole;
        if let Some(whole) = &mut self.whole {
            whole.with_head.get_or_insert_with(|| span_of(it));
        }
        self.is_used = true;
        self.visit_expr(head);
        self.is_used = false;
        self.whole = whole;
    }

    /// Goes to a test. When there is a `let` in it, that is a head of `it`.
    fn test(&mut self, it: &Expr, test: &Expr) {
        if has_let(test) {
            self.head(it, test);
        } else {
            self.value(test);
        }
    }

    /// Goes to what this link of a chain is on, and says whether that can give a part of something
    /// that it made itself.
    fn base(&mut self, on: &Expr, calls: usize) -> bool {
        (self.is_base, self.calls) = (true, calls);
        self.visit_expr(on);
        self.is_base = false;
        std::mem::take(&mut self.gives_a_part)
    }

    fn held(&mut self, it: &Expr) {
        let whole = |it: &Expr| {
            let span = span_of(it);
            can_be_copied(span).then_some(span)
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

    /// Notes the numbers in this whose change the compiler can refuse by a lint, which does not look
    /// through a switch.
    fn refusable(&mut self, it: &Expr, is_used: bool) {
        match it {
            Expr::Binary(node) => {
                if let Some((number, value)) = whole_number(&node.right)
                    && can_be_refused(&node.op, value)
                    && can_be_copied(span_of(it))
                {
                    self.places.operands.insert(number, span_of(it));
                }
            }
            Expr::Index(node) if !is_used && only_names(&node.expr) => {
                if let Some((number, _)) = whole_number(&node.index) {
                    self.places.indexes.insert(number, span_of(&*node.expr));
                }
            }
            _ => {}
        }
    }

    /// Notes where the switch goes for something that can give a part of what it made itself.
    fn part(&mut self, span: Span) {
        let Some(whole) = self.whole else { return };
        let can_be_whole = !whole.has_closure && can_be_copied(whole.span);
        let around = match whole.with_head {
            _ if whole.span == span => Around::At(span),
            _ if whole.is_place => Around::Copy,
            _ if can_be_whole => Around::At(whole.span),
            Some(with_head) if can_be_copied(with_head) => Around::At(with_head),
            Some(_) => Around::TooLong,
            // It can still be a part of something else, and then it compiles.
            None => Around::At(span),
        };
        self.places.parts.insert(span, around);
    }

    fn r#if(&mut self, it: &Expr, node: &ExprIf) {
        let is_else = std::mem::take(&mut self.is_else);
        if let Expr::Let(test) = &*node.cond {
            let whole = whole_if(node);
            self.places.if_lets.insert(
                span_of(&*node.cond).start,
                IfLet {
                    whole,
                    head: Span {
                        start: whole.start,
                        end: place_of(test.eq_token.span).end,
                    },
                    pattern: span_of(&*test.pat),
                    block: place_of(node.then_branch.brace_token.span.join()),
                    else_word: (node.else_branch.as_ref()).map(|(word, _)| place_of(word.span)),
                    is_else,
                },
            );
        }
        self.test(it, &node.cond);
        self.visit_block(&node.then_branch);
        if let Some((_, other)) = &node.else_branch {
            self.is_else = matches!(&**other, Expr::If(_));
            if self.is_else {
                self.places.signs.insert(span_of(&**other), ("{", "}"));
            }
            self.value(other);
            self.is_else = false;
        }
    }

    fn pattern(&mut self, it: &Pat, value: &Expr, guard: Option<&Expr>, r#let: Option<Span>) {
        let Some(shape) = Shape::of(it) else { return };
        let pattern = Pattern {
            span: span_of(it),
            is_hidden: shape.hides(value),
            is_moved: self.is_moved,
            shape,
            value: can_be_read_again(value).then(|| span_of(value)),
            guard: guard.map(|guard| (span_of(guard), has_let(guard))),
            r#let,
        };
        self.places.patterns.insert(pattern.span.start, pattern);
    }

    /// `is_closed` says that nothing has to stand behind it.
    fn read_macro(&mut self, mac: &Macro, whole: Span, is_closed: bool) {
        if name_of(&mac.path) == "matches" {
            // Its pattern can also be read as a value.
            if let Ok(Matches {
                value,
                pattern,
                guard,
            }) = mac.parse_body()
            {
                self.pattern(&pattern, &value, guard.as_ref(), None);
                guard.iter().for_each(|value| self.value(value));
            }
            return;
        }
        let list = Punctuated::<Expr, Token![,]>::parse_terminated;
        if let Ok(values) = mac.parse_body_with(list) {
            let shows = values.len() == 1 && shows_its_code(&name_of(&mac.path));
            let is_first = shows && !self.is_shown;
            if is_first {
                self.places.asserts.push(whole);
                self.is_shown = true;
            }
            if is_closed {
                self.places.signs.insert(whole, ("", ";"));
            }
            values.iter().for_each(|value| self.visit_expr(value));
            if is_first {
                self.is_shown = false;
            }
            return;
        }
        if let Some(parts) = repeated(mac) {
            parts.iter().for_each(|value| self.visit_expr(value));
        } else if let Some(all) = thread_locals(mac) {
            all.iter().for_each(|one| self.value(&one.value));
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
        if let Some((_, before)) = it.stmts.split_last() {
            for statement in before {
                // Such as a `match`. Behind brackets the next one could be read as a part of it.
                if let Stmt::Expr(value, None) = statement {
                    self.places.signs.insert(span_of(value), ("", ";"));
                }
            }
        }
        self.apart(|this| visit::visit_block(this, it));
    }

    fn visit_local(&mut self, it: &'ast Local) {
        if let Some(init) = &it.init {
            let name = match &it.pat {
                Pat::Type(typed) => &*typed.pat,
                other => other,
            };
            let takes = matches!(name, Pat::Ident(name) if name.by_ref.is_none());
            match &*init.expr {
                other if !takes && is_place(other) => self.apart(|this| {
                    this.whole = Some(Whole {
                        is_place: true,
                        ..Whole::of(other)
                    });
                    this.is_used = true;
                    this.visit_expr(other);
                }),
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
                this.whole = Some(Whole {
                    span: whole,
                    with_head: None,
                    is_place: false,
                    has_closure: false,
                });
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
            self.places.signs.insert(span_of(&*it.body), ("", ","));
        }
        self.value(&it.body);
    }

    fn visit_expr(&mut self, it: &'ast Expr) {
        let is_base = std::mem::take(&mut self.is_base);
        let is_used = std::mem::take(&mut self.is_used) || is_base;
        let calls = if is_base { self.calls } else { 0 };
        // Nothing can be around a `let`, as in the guard of an arm.
        if self.whole.is_none() && !has_let(it) {
            self.whole = Some(Whole::of(it));
        }
        let mut gives_a_part = false;
        let was_held = self.is_held;
        if !was_held {
            let before = self.places.held.len();
            self.held(it);
            self.is_held = self.places.held.len() > before;
        }
        self.refusable(it, is_used);
        match it {
            Expr::Paren(node) => gives_a_part = self.base(&node.expr, calls),
            Expr::Group(node) => gives_a_part = self.base(&node.expr, calls),
            Expr::Reference(node) => gives_a_part = self.base(&node.expr, calls),
            Expr::Unary(node) if matches!(node.op, UnOp::Deref(_)) => {
                gives_a_part = self.base(&node.expr, calls);
            }
            Expr::MethodCall(node) => {
                let name = node.method.to_string();
                gives_a_part = self.base(&node.receiver, calls + 1) && !gives_its_own(&name)
                    || gives_a_part_of_a_temporary(&name, node);
                node.args.iter().for_each(|value| self.visit_expr(value));
            }
            Expr::Index(node) => {
                gives_a_part = self.base(&node.expr, calls);
                self.visit_expr(&node.index);
            }
            Expr::Field(ExprField { base, .. })
            | Expr::Await(ExprAwait { base, .. })
            | Expr::Try(ExprTry { expr: base, .. }) => gives_a_part = self.base(base, calls),
            Expr::Binary(node) if matches!(node.op, BinOp::And(_) | BinOp::Or(_)) => {
                for side in [&node.left, &node.right] {
                    if has_let(side) {
                        self.visit_expr(side);
                    } else {
                        self.value(side);
                    }
                }
            }
            Expr::Binary(node) if is_assignment(&node.op) => {
                self.is_used = true;
                self.visit_expr(&node.left);
                self.visit_expr(&node.right);
            }
            Expr::Assign(node) => {
                self.is_used = true;
                self.visit_expr(&node.left);
                self.value(&node.right);
            }
            Expr::If(node) => self.r#if(it, node),
            Expr::Let(node) => {
                self.pattern(&node.pat, &node.expr, None, Some(span_of(node)));
                self.is_used = true;
                self.visit_expr(&node.expr);
            }
            Expr::Match(node) => {
                self.head(it, &node.expr);
                for arm in &node.arms {
                    match &arm.pat {
                        Pat::Guard(own) => {
                            self.pattern(&own.pat, &node.expr, Some(&own.guard), None);
                        }
                        pattern => self.pattern(pattern, &node.expr, None, None),
                    }
                }
                self.apart(|this| node.arms.iter().for_each(|arm| this.visit_arm(arm)));
            }
            Expr::ForLoop(node) => {
                self.head(it, &node.expr);
                self.visit_block(&node.body);
            }
            Expr::While(node) => {
                // Each round ends what is made in it.
                self.apart(|this| {
                    this.whole = Some(Whole::of(it));
                    this.test(it, &node.cond);
                });
                self.visit_block(&node.body);
            }
            Expr::Closure(node) => {
                let was_moved = self.is_moved;
                self.is_moved |= node.capture.is_some();
                self.value(&node.body);
                self.is_moved = was_moved;
            }
            Expr::Async(node) => {
                let was_moved = self.is_moved;
                self.is_moved |= node.capture.is_some();
                self.visit_block(&node.block);
                self.is_moved = was_moved;
            }
            Expr::Return(ExprReturn { expr, .. }) | Expr::Break(ExprBreak { expr, .. }) => {
                expr.iter().for_each(|value| self.value(value));
            }
            Expr::Macro(node) => self.read_macro(&node.mac, span_of(&node.mac), false),
            _ => visit::visit_expr(self, it),
        }
        self.is_held = was_held;
        // `find` changes nothing behind more calls than that.
        if gives_a_part && calls <= MAX_OPERATORS && !matches!(it, Expr::Paren(_) | Expr::Group(_))
        {
            self.part(span_of(it));
        }
        self.gives_a_part = gives_a_part;
    }
}
