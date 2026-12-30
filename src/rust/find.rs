//! Finds the places in Rust source where a mutant can be made.
//!
//! The walk is a pre-order walk, so a node emits its own mutants before those of its children, as
//! in `python::find`. Each family of mutators has its own file. A replacement of an expression is
//! shown without brackets around the whole, so whoever writes it into a file puts them there. It
//! is made of the tokens of the source, without comments and always on one line.
//!
//! The span of a change of a method, such as `max` to `min`, can be the whole chain or the
//! comparison around it. It is when the method can give a reference into something temporary, which
//! is gone at the end of a switch around the method alone. A chain that is used as a value is held
//! whole, with the field or the index at its end. One that is used as a place, as in `&a().b` and
//! `a().b = c`, is held up to that field or index, since a switch gives a value. In a comparison
//! all of the comparison is held: what it gives has no reference in it.
//!
//! What `Mutant::place` says here, besides an expression that is replaced where it stands:
//! - `Statement` with a `;` as the replacement: a statement that is left out.
//! - `Statement` with `false`: the span is the whole test of the `if` or `while` in `statement`, and
//!   has a `let` in it.
//! - `Statement` with `[]`: the span is what the `for` in `statement` goes over.
//! - `FunctionBody`: the replacement is a block with one value or none.
//! - `MatchCase`: the span is the pattern of an arm, without its guard.
//! - `Pattern`: the span is an alternative or a range in the pattern of an arm, of a `let` that can
//!   fail or of a `matches!`.

mod calls;
mod conditions;
mod functions;
mod literals;
mod loggers;
mod loops;
mod macros;
mod matches;
mod noted;
mod operators;
mod patterns;
#[cfg(test)]
mod testing;
mod values;

use super::parse::{STACK_BYTES, Token, TokenKind, place_of, read, span_of, tokens_of};
use crate::covered::{Repeated, Test};
use crate::find::{FindError, FindOptions, Found, LineStarts, line_starts, normalise, numbered};
use crate::mutant::{Answer, Mutant, Mutator, Place, Skipped, Span};
use crate::stack::on_stack;
pub(super) use calls::{gives_a_part_of_a_temporary, holds_a_closure};
use conditions::Role;
pub(super) use conditions::{has_let, whole_if};
use loggers::Loggers;
use loops::Around;
pub(super) use macros::{Matches, repeated, shows_its_code, thread_locals};
use patterns::Enums;
pub(super) use patterns::{Shape, can_be_read_again, only_names};
use std::borrow::Cow;
use std::collections::HashSet;
use std::rc::Rc;
use std::result::Result;
use syn::visit::{self, Visit};
use syn::*;

pub fn find_mutants(source: &str, options: &FindOptions) -> Result<Found, FindError> {
    on_stack(STACK_BYTES, || find_in(source, options)).map_err(|_| FindError::NoThread)?
}

fn find_in(source: &str, options: &FindOptions) -> Result<Found, FindError> {
    let parsed = read(source)?;
    let mut finder = Finder::new(source, &parsed.tokens, options);
    finder.loggers = Loggers::of(&parsed.file);
    finder.enums = Rc::new(Enums::of(&parsed.file));
    if !is_test(&parsed.file.attrs) {
        finder.visit_file(&parsed.file);
    }
    Ok(Found {
        mutants: numbered(finder.mutants),
        skipped: finder.skipped,
        tests: finder.tests,
        repeated: Repeated::new(finder.repeated),
    })
}

const LONG_CHAIN: &str = "one of more than 200 operators or calls in a row";
const CONSTANT: &str = "a constant cannot hold a switch";
const PATTERN: &str = "a literal in a pattern cannot get another value";
const MACRO_IN_PATTERN: &str = "a pattern with a macro in it cannot be read";
const NO_REST: &str = "no arm takes all other values, so each of these is needed";
const LET_ELSE: &str = "a `let` with an `else` cannot hold a switch";
const LENT_MUT: &str = "a switch cannot read what the pattern borrows as `&mut`";
const TWO_FIT: &str = "a value can fit two of these, and a name in them is another part of it then";
const SAME_TYPE: &str = "a later arm does the same, unless two names here can be the same";
const COVERED: &str = "another alternative takes the same";
const NO_NEXT: &str = "the value after the first one of this range is not known";
const NO_LAST: &str = "a range with `..` does not name its last value";
const UNSAFE: &str = "code that is marked unsafe as a whole";
const DECLARATION: &str = "a declaration cannot hold a switch";
const LET: &str = "a `let` cannot be a side of `||`";
const LET_GUARD: &str = "a `let` in the guard of an arm";
const NO_VALUE: &str = "no value can be made up for this type";
const CALLS_ITSELF: &str = "`Default::default()` would call itself here";
const MANY_VALUES: &str = "one of more than 64 values for this type";
const ADDS_TEXT: &str = "a text can only be added";
const MATCHED: &str = "what a `matches!` looks at";
const UNKNOWN_MACRO: &str = "the arguments of a macro that Chaos does not read";
const UNREAD_MACRO: &str = "the arguments of this macro cannot be read";
const NO_FIRST: &str = "an iterator has a `last` and no `first`";
const BYTES: &str = "an empty text of bytes has another type";

/// How many operators and calls around another one still let it have mutants. Each mutant
/// holds the whole text of its operator, which adds up in a long chain.
pub(super) const MAX_OPERATORS: usize = 200;

/// A byte order mark is no part of the first line.
const BOM: &str = "\u{feff}";

struct Finder<'t> {
    source: &'t str,
    tokens: &'t [Token],
    options: &'t FindOptions,
    lines: LineStarts,
    loggers: Loggers,
    enums: Rc<Enums>,
    /// The line and the offset of the last mutant, and the characters before it on that line. A
    /// line can hold a whole file, so they are not counted anew for each mutant.
    column: (u32, usize, usize),
    scope: Vec<String>,
    /// How many operators and calls the walk is inside of, brackets or not.
    operators: usize,
    /// Set just before the walk goes to an expression.
    role: Role,
    /// Set just before the walk goes to what a method, a field or a `?` is on: the whole chain.
    chain: Option<Span>,
    /// Set just before the walk goes to something that is not moved or copied there, such as `a` in
    /// `&a` and `a = b`. A switch gives a value, so it cannot stand there.
    is_place: bool,
    /// The loops and named blocks around, the nearest last.
    around: Vec<Around>,
    /// What can take the place of a value that is given back here. Nothing when the type is not
    /// known, as in most closures.
    instead: Vec<String>,
    /// Whether the walk is in the body of a function.
    in_function: bool,
    /// Whether the walk is in an `impl Default`.
    in_default: bool,
    /// Why nothing can change where the walk is. What would have changed is noted.
    blocked: Option<&'static str>,
    /// Whether that is only because it is worked out for a `const` or a `static`. A closure in there
    /// runs later, like any other code.
    in_initializer: bool,
    noted: HashSet<(Span, Mutator)>,
    /// Where the blocks start whose last value was left out already.
    unit_blocks: HashSet<usize>,
    /// As in `Mutant`, for the comparison at hand.
    compared: Option<(&'static str, &'static str)>,
    /// As in `Mutant`, for the next one.
    answer: Option<Answer>,
    tests: Vec<Test>,
    /// The code that one call can run more than once.
    repeated: Vec<Span>,
    mutants: Vec<Mutant>,
    skipped: Vec<Skipped>,
}

impl<'t> Finder<'t> {
    fn new(source: &'t str, tokens: &'t [Token], options: &'t FindOptions) -> Self {
        Finder {
            source,
            tokens,
            options,
            lines: line_starts(source),
            loggers: Loggers::default(),
            enums: Rc::default(),
            column: (0, 0, 0),
            scope: Vec::new(),
            operators: 0,
            role: Role::Value,
            chain: None,
            is_place: false,
            around: Vec::new(),
            instead: Vec::new(),
            in_function: false,
            in_default: false,
            blocked: None,
            in_initializer: false,
            noted: HashSet::new(),
            unit_blocks: HashSet::new(),
            compared: None,
            answer: None,
            tests: Vec::new(),
            repeated: Vec::new(),
            mutants: Vec::new(),
            skipped: Vec::new(),
        }
    }

    // Source helpers.

    fn text(&self, range: Span) -> &'t str {
        &self.source[range.start..range.end]
    }

    fn splice(&self, range: Span, edits: &[(Span, String)]) -> String {
        splice(self.source, self.tokens, range, edits)
    }

    /// The text of an expression without the brackets around it.
    fn bare(&self, it: &Expr) -> String {
        self.splice(span_of(without_brackets(it)), &[])
    }

    // Recording.

    fn is_long(&self) -> bool {
        self.operators > MAX_OPERATORS
    }

    /// Whether a chain is too long for mutants at this place, which is then noted. `sign` is only
    /// a part of what would change: to ask for all of it at each link takes too long.
    fn too_long(&mut self, mutator: Mutator, sign: Span) -> bool {
        let long = self.is_long();
        if long && self.wanted(mutator) {
            self.skip(mutator, sign, LONG_CHAIN);
        }
        long
    }

    fn wanted(&self, mutator: Mutator) -> bool {
        !self.options.off.contains(&mutator) && (mutator != Mutator::String || self.options.strings)
    }

    /// Once for each place and kind.
    fn skip(&mut self, mutator: Mutator, span: Span, reason: &'static str) {
        if self.wanted(mutator) && self.noted.insert((span, mutator)) {
            self.skipped.push(Skipped {
                line: self.lines.line_of(span.start),
                span,
                mutator,
                reason,
            });
        }
    }

    /// The column of an offset on this line, from 1.
    fn column_of(&mut self, at: usize, line: u32) -> u32 {
        let mut line_start = self.lines.start_of(line);
        if line_start == 0 && self.source.starts_with(BOM) {
            line_start = BOM.len().min(at);
        }
        let count = |from: usize, to: usize| self.source[from..to].chars().count();
        let (last_line, last, before) = self.column;
        let before = if last_line != line || (at < last && at - line_start < last - at) {
            count(line_start, at)
        } else if at < last {
            before - count(at, last)
        } else {
            before + count(last, at)
        };
        self.column = (line, at, before);
        before as u32 + 1
    }

    fn emit(&mut self, mutator: Mutator, range: Span, replacement: String) {
        self.emit_at(mutator, range, replacement, Place::Expression);
    }

    fn emit_at(&mut self, mutator: Mutator, range: Span, replacement: String, place: Place) {
        if replacement != self.text(range) {
            let original = normalise(self.text(range));
            self.emit_full(mutator, range, original, replacement, place);
        }
    }

    fn emit_full(
        &mut self,
        mutator: Mutator,
        range: Span,
        original: String,
        replacement: String,
        place: Place,
    ) {
        if !self.wanted(mutator) {
            return;
        }
        if let Some(reason) = self.blocked {
            return self.skip(mutator, range, reason);
        }
        let line = self.lines.line_of(range.start);
        let column = self.column_of(range.start, line);
        self.mutants.push(Mutant {
            id: 0,
            mutator,
            line,
            column,
            function: if self.scope.is_empty() {
                "<module>".to_string()
            } else {
                self.scope.join("::")
            },
            original,
            replacement,
            span: range,
            place,
            default_value: false,
            compared: self.compared,
            answer: self.answer,
            written: None,
        });
    }

    /// Goes somewhere nothing can change, for this reason.
    fn apart(&mut self, reason: &'static str, walk: impl FnOnce(&mut Self)) {
        let before = self.blocked.replace(reason);
        let in_initializer = std::mem::take(&mut self.in_initializer);
        walk(self);
        self.in_initializer = in_initializer;
        self.blocked = before;
    }

    /// Goes to a `const` or a `static`.
    fn constant(&mut self, walk: impl FnOnce(&mut Self)) {
        self.apart(CONSTANT, |this| {
            this.in_initializer = true;
            walk(this);
        });
    }

    /// Goes to what a chain is on.
    fn link(&mut self, whole: Option<Span>, on: &Expr) {
        self.chain = whole;
        self.visit_expr(on);
        self.chain = None;
    }

    /// Goes to something that is used where it is. `whole` is what can be a value around it.
    fn in_place(&mut self, whole: Option<Span>, on: &Expr) {
        // The end of a chain looks for this, and here that is not `on`.
        if whole.is_some() && self.loggers.has_made(on) {
            return;
        }
        self.is_place = true;
        self.link(whole, on);
    }

    fn named(&mut self, name: String, walk: impl FnOnce(&mut Self)) {
        self.scope.push(name);
        walk(self);
        self.scope.pop();
    }
}

/// The code in `range` on one line and without comments, with `edits` in the place of what
/// they cover. There is a space where the source has any, except where a line that was broken
/// up comes together again.
pub(super) fn splice(
    source: &str,
    tokens: &[Token],
    range: Span,
    edits: &[(Span, String)],
) -> String {
    let mut out = String::new();
    let mut end = range.start;
    let first = (tokens).partition_point(|token| token.span.start < range.start);
    let inside = (tokens[first..].iter()).take_while(|token| token.span.end <= range.end);
    for Token { span, kind } in inside {
        let edit =
            (edits.iter()).find(|(edit, _)| edit.start <= span.start && span.end <= edit.end);
        let text = match edit {
            Some((edit, _)) if edit.start != span.start => {
                end = span.end;
                continue;
            }
            Some((_, text)) => Cow::Borrowed(text.as_str()),
            None if *kind == TokenKind::Literal => {
                literals::on_one_line(&source[span.start..span.end])
            }
            None => Cow::Borrowed(&source[span.start..span.end]),
        };
        let between = &source[end..span.start];
        let joins = between.contains('\n')
            && (out.ends_with(['(', '['])
                || text.starts_with([')', ']', ',', ';', '?'])
                || text.starts_with('.') && !out.ends_with(','));
        if !out.is_empty() && !between.is_empty() && !joins {
            out.push(' ');
        }
        out.push_str(&text);
        end = span.end;
    }
    out
}

/// A part of a file as `splice` writes it.
pub(crate) fn on_one_line(code: &str) -> String {
    let tokens = (code.parse().ok()).and_then(|stream| tokens_of(stream, code).ok());
    let end = code.len();
    tokens.map_or_else(
        || normalise(code),
        |tokens| splice(code, &tokens, Span { start: 0, end }, &[]),
    )
}

/// The last name of a path, without the types behind it.
pub(super) fn name_of(path: &Path) -> String {
    (path.segments.last()).map_or_else(String::new, |last| last.ident.to_string())
}

pub(super) fn without_brackets(mut it: &Expr) -> &Expr {
    loop {
        it = match it {
            Expr::Paren(node) => &node.expr,
            Expr::Group(node) => &node.expr,
            _ => return it,
        };
    }
}

/// Whether a `cfg` only holds in a build of the tests.
fn needs_test(meta: &Meta) -> bool {
    let Meta::List(list) = meta else {
        return meta.path().is_ident("test");
    };
    let parts = list.parse_args_with(punctuated::Punctuated::<Meta, Token![,]>::parse_terminated);
    let Ok(parts) = parts else {
        return false;
    };
    if list.path.is_ident("all") {
        parts.iter().any(needs_test)
    } else {
        list.path.is_ident("any") && !parts.is_empty() && parts.iter().all(needs_test)
    }
}

/// `#[cfg(test)]`, `#[test]` and what is named like it, such as `#[tokio::test]`.
pub(super) fn is_test(attributes: &[Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        if attribute.path().is_ident("cfg") {
            return attribute.parse_args().is_ok_and(|meta| needs_test(&meta));
        }
        name_of(attribute.path()).ends_with("test")
    })
}

fn attributes_of_item(it: &Item) -> &[Attribute] {
    match it {
        Item::Const(node) => &node.attrs,
        Item::Enum(node) => &node.attrs,
        Item::Fn(node) => &node.attrs,
        Item::Impl(node) => &node.attrs,
        Item::Macro(node) => &node.attrs,
        Item::Mod(node) => &node.attrs,
        Item::Static(node) => &node.attrs,
        Item::Struct(node) => &node.attrs,
        Item::Trait(node) => &node.attrs,
        Item::Type(node) => &node.attrs,
        Item::Union(node) => &node.attrs,
        _ => &[],
    }
}

fn own_attributes(it: &Expr) -> &[Attribute] {
    match it {
        Expr::Array(node) => &node.attrs,
        Expr::Assign(node) => &node.attrs,
        Expr::Async(node) => &node.attrs,
        Expr::Await(node) => &node.attrs,
        Expr::Binary(node) => &node.attrs,
        Expr::Block(node) => &node.attrs,
        Expr::Break(node) => &node.attrs,
        Expr::Call(node) => &node.attrs,
        Expr::Cast(node) => &node.attrs,
        Expr::Closure(node) => &node.attrs,
        Expr::Const(node) => &node.attrs,
        Expr::Continue(node) => &node.attrs,
        Expr::Field(node) => &node.attrs,
        Expr::ForLoop(node) => &node.attrs,
        Expr::Group(node) => &node.attrs,
        Expr::If(node) => &node.attrs,
        Expr::Index(node) => &node.attrs,
        Expr::Infer(node) => &node.attrs,
        Expr::Let(node) => &node.attrs,
        Expr::Lit(node) => &node.attrs,
        Expr::Loop(node) => &node.attrs,
        Expr::Macro(node) => &node.attrs,
        Expr::Match(node) => &node.attrs,
        Expr::MethodCall(node) => &node.attrs,
        Expr::Paren(node) => &node.attrs,
        Expr::Path(node) => &node.attrs,
        Expr::Range(node) => &node.attrs,
        Expr::RawAddr(node) => &node.attrs,
        Expr::Reference(node) => &node.attrs,
        Expr::Repeat(node) => &node.attrs,
        Expr::Return(node) => &node.attrs,
        Expr::Struct(node) => &node.attrs,
        Expr::Try(node) => &node.attrs,
        Expr::TryBlock(node) => &node.attrs,
        Expr::Tuple(node) => &node.attrs,
        Expr::Unary(node) => &node.attrs,
        Expr::Unsafe(node) => &node.attrs,
        Expr::While(node) => &node.attrs,
        Expr::Yield(node) => &node.attrs,
        _ => &[],
    }
}

/// The attributes of an expression that is a statement. The parser puts them on the first operand
/// in it: in `#[a] b = c` they are those of `b`.
fn attributes_of(mut it: &Expr) -> &[Attribute] {
    loop {
        it = match it {
            Expr::Assign(node) => &node.left,
            Expr::Binary(node) => &node.left,
            Expr::Cast(node) => &node.expr,
            _ => return own_attributes(it),
        };
    }
}

fn is_test_statement(it: &Stmt) -> bool {
    is_test(match it {
        Stmt::Local(node) => &node.attrs,
        Stmt::Item(node) => attributes_of_item(node),
        Stmt::Expr(value, _) => attributes_of(value),
        Stmt::Macro(node) => &node.attrs,
    })
}

impl<'ast> Visit<'ast> for Finder<'_> {
    // What never runs as it is written here.

    fn visit_attribute(&mut self, _: &'ast Attribute) {}

    fn visit_macro(&mut self, it: &'ast Macro) {
        self.read_macro(it);
    }

    /// `macro_rules!` has a name, and says what a macro is.
    fn visit_item_macro(&mut self, it: &'ast ItemMacro) {
        if it.ident.is_none() {
            self.read_macro(&it.mac);
        }
    }

    fn visit_impl_item_macro(&mut self, it: &'ast ImplItemMacro) {
        if !is_test(&it.attrs) {
            self.read_macro(&it.mac);
        }
    }

    fn visit_trait_item_macro(&mut self, it: &'ast TraitItemMacro) {
        if !is_test(&it.attrs) {
            self.read_macro(&it.mac);
        }
    }

    fn visit_item_use(&mut self, _: &'ast ItemUse) {}

    fn visit_type(&mut self, it: &'ast Type) {
        self.apart(CONSTANT, |this| visit::visit_type(this, it));
    }

    fn visit_angle_bracketed_generic_arguments(
        &mut self,
        it: &'ast AngleBracketedGenericArguments,
    ) {
        self.apart(CONSTANT, |this| {
            visit::visit_angle_bracketed_generic_arguments(this, it);
        });
    }

    fn visit_const_param(&mut self, it: &'ast ConstParam) {
        self.apart(CONSTANT, |this| visit::visit_const_param(this, it));
    }

    fn visit_item_const(&mut self, it: &'ast ItemConst) {
        self.constant(|this| visit::visit_item_const(this, it));
    }

    fn visit_item_static(&mut self, it: &'ast ItemStatic) {
        self.constant(|this| visit::visit_item_static(this, it));
    }

    fn visit_impl_item_const(&mut self, it: &'ast ImplItemConst) {
        if !is_test(&it.attrs) {
            self.constant(|this| visit::visit_impl_item_const(this, it));
        }
    }

    fn visit_trait_item_const(&mut self, it: &'ast TraitItemConst) {
        if !is_test(&it.attrs) {
            self.constant(|this| visit::visit_trait_item_const(this, it));
        }
    }

    fn visit_expr_const(&mut self, it: &'ast ExprConst) {
        self.apart(CONSTANT, |this| visit::visit_expr_const(this, it));
    }

    fn visit_variant(&mut self, it: &'ast Variant) {
        if !is_test(&it.attrs) {
            self.apart(CONSTANT, |this| visit::visit_variant(this, it));
        }
    }

    fn visit_field(&mut self, it: &'ast Field) {
        if !is_test(&it.attrs) {
            visit::visit_field(self, it);
        }
    }

    fn visit_pat(&mut self, it: &'ast Pat) {
        self.apart(PATTERN, |this| visit::visit_pat(this, it));
    }

    // Test code.

    fn visit_item(&mut self, it: &'ast Item) {
        if !is_test(attributes_of_item(it)) {
            visit::visit_item(self, it);
        }
    }

    fn visit_field_value(&mut self, it: &'ast FieldValue) {
        if !is_test(&it.attrs) {
            self.visit_expr(&it.expr);
        }
    }

    // Names.

    fn visit_item_mod(&mut self, it: &'ast ItemMod) {
        self.named(it.ident.to_string(), |this| visit::visit_item_mod(this, it));
    }

    fn visit_item_trait(&mut self, it: &'ast ItemTrait) {
        self.named(it.ident.to_string(), |this| {
            visit::visit_item_trait(this, it);
        });
    }

    fn visit_item_impl(&mut self, it: &'ast ItemImpl) {
        let name = match &*it.self_ty {
            Type::Path(path) => name_of(&path.path),
            other => self.splice(span_of(other), &[]),
        };
        let is_default = (it.trait_.as_ref()).is_some_and(|(path, _)| name_of(path) == "Default");
        let before = std::mem::replace(&mut self.in_default, is_default);
        self.named(name, |this| visit::visit_item_impl(this, it));
        self.in_default = before;
    }

    fn visit_item_fn(&mut self, it: &'ast ItemFn) {
        self.function(&it.attrs, Some(&it.vis), &it.sig, &it.block);
    }

    fn visit_impl_item_fn(&mut self, it: &'ast ImplItemFn) {
        self.function(&it.attrs, Some(&it.vis), &it.sig, &it.block);
    }

    fn visit_trait_item_fn(&mut self, it: &'ast TraitItemFn) {
        match &it.default {
            Some(body) => self.function(&it.attrs, None, &it.sig, body),
            None if is_test(&it.attrs) => {}
            None => self.visit_signature(&it.sig),
        }
    }

    // What runs.

    fn visit_stmt(&mut self, it: &'ast Stmt) {
        if !is_test_statement(it) {
            self.statement(it);
            visit::visit_stmt(self, it);
        }
    }

    fn visit_local(&mut self, it: &'ast Local) {
        self.visit_pat(&it.pat);
        let Some(init) = &it.init else {
            return;
        };
        let name = match &it.pat {
            Pat::Type(typed) => &*typed.pat,
            other => other,
        };
        // Only a name takes the value. The others look at it, or take a part.
        self.is_place = !matches!(name, Pat::Ident(name) if name.by_ref.is_none());
        self.visit_expr(&init.expr);
        if let Some((_, other)) = &init.diverge {
            self.pattern(
                &it.pat,
                &patterns::Around {
                    value: &init.expr,
                    arms: &[],
                    cannot: Some(LET_ELSE),
                },
            );
            self.visit_expr(other);
        }
    }

    fn visit_block(&mut self, it: &'ast Block) {
        // All but the last can only give `()` when there is no `;` behind them.
        if let Some((_, before)) = it.stmts.split_last() {
            for statement in before {
                if let Stmt::Expr(value, None) = statement
                    && !is_test(attributes_of(value))
                {
                    self.unit_value(value);
                }
            }
        }
        visit::visit_block(self, it);
    }

    fn visit_expr_lit(&mut self, it: &'ast ExprLit) {
        self.literal(&it.lit);
    }

    fn visit_expr_repeat(&mut self, it: &'ast ExprRepeat) {
        self.visit_expr(&it.expr);
        self.apart(CONSTANT, |this| this.visit_expr(&it.len));
    }

    fn visit_expr_async(&mut self, it: &'ast ExprAsync) {
        self.body_of_its_own(Vec::new(), |this| this.visit_block(&it.block));
    }

    fn visit_expr_struct(&mut self, it: &'ast ExprStruct) {
        self.fields_left_out(it);
        visit::visit_expr_struct(self, it);
    }

    fn visit_expr_return(&mut self, it: &'ast ExprReturn) {
        if let Some(value) = &it.expr {
            self.given_back(value);
            self.visit_expr(value);
        }
    }

    fn visit_expr(&mut self, it: &'ast Expr) {
        let role = std::mem::take(&mut self.role);
        let chain = self.chain.take();
        let is_place = std::mem::take(&mut self.is_place) && chain.is_none();
        // The end of a chain knows this for all of it.
        if is_test(own_attributes(it)) || chain.is_none() && self.loggers.has_made(it) {
            return;
        }
        // The whole chain, for what this one is on. In a place that is only what comes before.
        let whole =
            |this: &Self| chain.or_else(|| (!is_place && !this.is_long()).then(|| span_of(it)));
        match it {
            Expr::Paren(node) => {
                (self.role, self.chain, self.is_place) = (role, chain, is_place);
                self.visit_expr(&node.expr);
            }
            Expr::Group(node) => {
                (self.role, self.chain, self.is_place) = (role, chain, is_place);
                self.visit_expr(&node.expr);
            }
            Expr::Field(node) => {
                self.is_place = is_place;
                self.link(whole(self), &node.base);
            }
            Expr::Unary(node) if matches!(node.op, UnOp::Deref(_)) => {
                self.in_place(whole(self), &node.expr);
            }
            Expr::Reference(node) => self.in_place(chain, &node.expr),
            Expr::RawAddr(node) => self.in_place(None, &node.expr),
            Expr::Assign(node) => {
                self.in_place(None, &node.left);
                self.visit_expr(&node.right);
            }
            Expr::Let(node) => {
                self.pattern(
                    &node.pat,
                    &patterns::Around {
                        value: &node.expr,
                        arms: &[],
                        cannot: None,
                    },
                );
                self.visit_pat(&node.pat);
                self.in_place(None, &node.expr);
            }
            Expr::Await(node) => self.link(whole(self), &node.base),
            Expr::Try(node) => self.link(whole(self), &node.expr),
            Expr::Index(node) => {
                self.is_place = is_place;
                self.link(whole(self), &node.expr);
                self.visit_expr(&node.index);
            }
            Expr::Binary(node) => self.binary(it, node, role),
            Expr::Unary(node) => self.unary(it, node),
            Expr::MethodCall(node) => self.method_call(it, node, role, chain),
            Expr::Call(node) => self.call(it, node),
            Expr::Closure(node) => self.closure(node),
            Expr::Macro(node) => {
                self.filled_vec(node);
                self.visit_macro(&node.mac);
            }
            Expr::If(node) => self.r#if(node),
            Expr::Match(node) => self.r#match(node),
            Expr::While(node) => self.r#while(it, node),
            Expr::ForLoop(node) => self.r#for(it, node),
            Expr::Loop(node) => self.r#loop(node),
            Expr::Block(node) => self.block(node),
            Expr::Break(node) => self.r#break(it, node),
            Expr::Continue(node) => self.r#continue(it, node),
            _ => visit::visit_expr(self, it),
        }
    }
}

#[cfg(test)]
mod tests;
