//! Patterns: one alternative of an `A | B` is left out, or the first or the last value of a range.
//!
//! Then less fits, and nothing else changes. What no longer fits has to go somewhere, so there is
//! an arm for all other values, or a pattern that may fail anyway. For another literal nothing is
//! made: where it is one of the alternatives, leaving that out says the same, and where it fills an
//! arm the arm never matches already.

use super::matches::parts_of_arm;
use super::*;
use crate::mutant::Gone;
use quote::ToTokens;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

/// Where the alternatives and the ranges of a pattern are, for whoever writes the switches.
#[derive(Debug, Default)]
pub(in crate::rust) struct Shape {
    pub rows: Vec<Row>,
    pub ranges: Vec<Ends>,
    /// The edits after which it gives nothing a name.
    pub unnamed: Vec<(Span, String)>,
    /// The names that it gives, and those that it may give.
    names: Vec<String>,
    /// The name in front of the `@` around all of it, when that is the value itself.
    of_all: Option<String>,
}

/// An `A | B`.
#[derive(Debug)]
pub(in crate::rust) struct Row {
    pub span: Span,
    pub cases: Vec<Span>,
}

impl Row {
    /// The alternative that this is in.
    pub fn case_with(&self, inside: Span) -> Option<Span> {
        let mut cases = self.cases.iter();
        cases.find(|case| holds(**case, inside)).copied()
    }
}

#[derive(Debug)]
pub(in crate::rust) struct Ends {
    pub span: Span,
    pub first: Option<Span>,
    pub last: Option<Span>,
}

impl Shape {
    /// `None` when there is nothing in it that can be left out.
    pub fn of(pattern: &Pat) -> Option<Shape> {
        let walk = Walk::of(pattern);
        if walk.rows.is_empty() && walk.ranges.is_empty() {
            return None;
        }
        let rows = walk.rows.iter().map(|row| Row {
            span: span_of(*row),
            cases: row.cases.iter().map(span_of).collect(),
        });
        let end = |it: &Option<Box<Expr>>| it.as_ref().map(|it| span_of(&**it));
        let ranges = walk.ranges.iter().map(|range| Ends {
            span: span_of(*range),
            first: end(&range.start),
            last: end(&range.end),
        });
        Some(Shape {
            rows: rows.collect(),
            ranges: ranges.collect(),
            unnamed: walk.unnamed,
            names: (walk.names.into_iter().map(|(_, name)| name))
                .chain(walk.capitals)
                .collect(),
            of_all: match pattern {
                Pat::Ident(it) if it.by_ref.is_none() => Some(it.ident.to_string()),
                _ => None,
            },
        })
    }

    /// Whether a name in this value is something else in the guard, where the names of the pattern
    /// count already. In `match a { a @ (1 | 2) .. }` it is the same.
    pub fn hides(&self, value: &Expr) -> bool {
        struct Words<'s>(&'s [String], bool);
        impl<'e> Visit<'e> for Words<'_> {
            fn visit_expr_path(&mut self, it: &'e ExprPath) {
                self.1 |=
                    (it.path.get_ident()).is_some_and(|word| self.0.iter().any(|it| word == it));
            }
        }
        if let (Expr::Path(it), Some(name)) = (without_brackets(value), &self.of_all)
            && it.path.is_ident(name)
        {
            return false;
        }
        let mut words = Words(&self.names, false);
        words.visit_expr(value);
        words.1
    }
}

/// What there is in a pattern.
#[derive(Default)]
struct Walk<'p> {
    /// The outer ones first.
    rows: Vec<&'p PatOr>,
    ranges: Vec<&'p PatRange>,
    unnamed: Vec<(Span, String)>,
    names: Vec<(Span, String)>,
    /// What is taken for constants, but can be names as well.
    capitals: Vec<String>,
    borrows_mut: bool,
    /// A macro, or something that the parser does not know.
    is_unread: bool,
}

impl<'p> Walk<'p> {
    fn of(pattern: &'p Pat) -> Walk<'p> {
        let mut walk = Walk::default();
        walk.visit_pat(pattern);
        walk
    }
}

/// `None` and `LIMIT`: for the parser such a name alone is one that is given.
fn is_name_of_constant(it: &PatIdent) -> bool {
    let is_plain = it.by_ref.is_none() && it.mutability.is_none() && it.subpat.is_none();
    is_plain && it.ident.to_string().starts_with(char::is_uppercase)
}

impl<'p> Visit<'p> for Walk<'p> {
    fn visit_attribute(&mut self, _: &'p Attribute) {}
    fn visit_path(&mut self, _: &'p Path) {}
    fn visit_expr(&mut self, _: &'p Expr) {}
    fn visit_expr_const(&mut self, _: &'p ExprConst) {}

    fn visit_pat(&mut self, it: &'p Pat) {
        match it {
            Pat::Macro(_) | Pat::Verbatim(_) => self.is_unread = true,
            Pat::Range(range) => self.ranges.push(range),
            _ => visit::visit_pat(self, it),
        }
    }

    fn visit_pat_or(&mut self, it: &'p PatOr) {
        self.rows.push(it);
        let before = self.names.len();
        let mut of_each = Vec::new();
        for case in &it.cases {
            let start = self.names.len();
            self.visit_pat(case);
            let names = self.names[start..].iter().map(|(_, name)| name.clone());
            of_each.push(names.collect::<BTreeSet<_>>());
        }
        // Each alternative gives the same names, so any other word is that of a constant.
        let is_given = |name: &String| of_each.iter().all(|names| names.contains(name));
        let words = self.names.split_off(before);
        let (given, constants): (Vec<_>, Vec<_>) =
            words.into_iter().partition(|(_, name)| is_given(name));
        self.names.extend(given);
        (self.unnamed).retain(|(at, _)| constants.iter().all(|(constant, _)| constant != at));
    }

    fn visit_field_pat(&mut self, it: &'p FieldPat) {
        let before = self.unnamed.len();
        visit::visit_field_pat(self, it);
        // In `A { b }` it is the name of the field too.
        if let (None, Member::Named(field)) = (&it.colon_token, &it.member) {
            self.unnamed.truncate(before);
            self.unnamed
                .push((span_of(&*it.pat), format!("{field}: _")));
        }
    }

    fn visit_pat_ident(&mut self, it: &'p PatIdent) {
        if is_name_of_constant(it) {
            self.capitals.push(it.ident.to_string());
            return;
        }
        let whole = span_of(it);
        self.borrows_mut |= it.by_ref.is_some() && it.mutability.is_some();
        self.names.push((whole, it.ident.to_string()));
        if let Some((_, inner)) = &it.subpat {
            let name = Span {
                start: whole.start,
                end: span_of(&**inner).start,
            };
            self.unnamed.push((name, String::new()));
            self.visit_pat(inner);
        } else {
            self.unnamed.push((whole, "_".to_string()));
        }
    }
}

fn holds(outer: Span, inner: Span) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

/// Whether looking at it once more does nothing and gives the same thing. A constant is made anew
/// each time, and goes away again.
pub(in crate::rust) fn can_be_read_again(value: &Expr) -> bool {
    let mut it = without_brackets(value);
    loop {
        it = without_brackets(match it {
            Expr::Field(node) => &node.base,
            Expr::Index(node) => &node.expr,
            Expr::Unary(node) => &node.expr,
            Expr::Path(node) => {
                let is_constant = name_of(&node.path).starts_with(char::is_uppercase);
                return !is_constant && only_names(value);
            }
            _ => return false,
        });
    }
}

/// Whether this names something without doing anything, also when it is there twice.
pub(in crate::rust) fn only_names(it: &Expr) -> bool {
    match without_brackets(it) {
        Expr::Path(_) => true,
        Expr::Field(node) => only_names(&node.base),
        Expr::Index(node) => {
            only_names(&node.expr)
                && matches!(without_brackets(&node.index), Expr::Path(_) | Expr::Lit(_))
        }
        Expr::Unary(node) => matches!(node.op, UnOp::Deref(_)) && only_names(&node.expr),
        _ => false,
    }
}

/// Whether what is looked at can surely be changed through the names in a pattern. A switch reads
/// it while they hold it.
fn is_lent_mut(value: &Expr) -> bool {
    match without_brackets(value) {
        Expr::Reference(node) => node.mutability.is_some(),
        Expr::MethodCall(node) => node.method.to_string().ends_with("_mut"),
        _ => false,
    }
}

fn number(it: &Expr) -> Option<i128> {
    match it {
        Expr::Lit(node) => match &node.lit {
            // The largest one stands for no end at all, and an `u128` goes further.
            Lit::Int(value) => (value.base10_parse().ok()).filter(|value| *value < i128::MAX),
            Lit::Char(value) => Some(u32::from(value.value()).into()),
            Lit::Byte(value) => Some(value.value().into()),
            _ => None,
        },
        Expr::Unary(node) if matches!(node.op, UnOp::Neg(_)) => Some(-number(&node.expr)?),
        _ => None,
    }
}

/// The value after this one, as it is written in a pattern.
fn next_value(it: &Expr) -> Option<String> {
    use proc_macro2::Literal;
    match it {
        Expr::Lit(ExprLit { lit, .. }) => match lit {
            Lit::Char(value) => {
                let next = (value.value()..=char::MAX).nth(1)?;
                Some(Literal::character(next).to_string())
            }
            Lit::Byte(value) => {
                let next = value.value().checked_add(1)?;
                Some(Literal::byte_character(next).to_string())
            }
            Lit::Int(value) => {
                let next = value.base10_parse::<i128>().ok()?.checked_add(1)?;
                let is_in_type = match value.suffix() {
                    "i8" => i8::try_from(next).is_ok(),
                    "i16" => i16::try_from(next).is_ok(),
                    "i32" => i32::try_from(next).is_ok(),
                    "i64" | "isize" => i64::try_from(next).is_ok(),
                    "u8" => u8::try_from(next).is_ok(),
                    "u16" => u16::try_from(next).is_ok(),
                    "u32" => u32::try_from(next).is_ok(),
                    "u64" | "usize" => u64::try_from(next).is_ok(),
                    _ => true,
                };
                is_in_type.then(|| format!("{next}{}", value.suffix()))
            }
            _ => None,
        },
        Expr::Unary(node) => match &*node.expr {
            Expr::Lit(ExprLit {
                lit: Lit::Int(value),
                ..
            }) => Some(format!("{}{}", number(it)? + 1, value.suffix())),
            _ => None,
        },
        _ => None,
    }
}

/// Whether both ends are written the same way, as in `i128::MAX..=i128::MAX`.
fn is_one_value(range: &PatRange) -> bool {
    matches!((&range.start, &range.end), (Some(a), Some(b)) if is_same_text(a, b))
}

/// The first and the last value.
fn ends_of(range: &PatRange) -> Option<(i128, i128)> {
    let end = |it: &Option<Box<Expr>>, open: i128| match it {
        Some(it) => number(it),
        None => Some(open),
    };
    let last = end(&range.end, i128::MAX)?;
    let is_open = range.end.is_some() && matches!(range.limits, RangeLimits::HalfOpen(_));
    let last = if is_open { last.checked_sub(1)? } else { last };
    Some((end(&range.start, i128::MIN)?, last))
}

/// The variants of each `enum` in a file.
#[derive(Default)]
pub(super) struct Enums(HashMap<String, BTreeSet<String>>);

impl Enums {
    pub fn of(file: &syn::File) -> Enums {
        let mut all = Enums::default();
        all.visit_file(file);
        all
    }
}

impl<'f> Visit<'f> for Enums {
    fn visit_item_enum(&mut self, it: &'f ItemEnum) {
        let names = it.variants.iter().map(|variant| variant.ident.to_string());
        let all = self.0.entry(it.ident.to_string()).or_default();
        // Of two with one name, only what both have.
        if all.is_empty() {
            all.extend(names);
        } else {
            let names: BTreeSet<_> = names.collect();
            all.retain(|name| names.contains(name));
        }
    }
}

/// What a pattern says by a name.
struct Named {
    name: String,
    /// Whether it has brackets behind it, as only a variant or a `struct` has.
    has_brackets: bool,
    /// The type in front of it, when there is nothing else.
    of_type: Option<String>,
    /// Whether it is surely a variant. A name without brackets can be that of a constant, and one
    /// without a type in front another word for the same `struct`, as after `type A = B;`.
    is_variant: bool,
}

fn named(it: &Pat) -> Option<Named> {
    let of_path =
        |path: &syn::Path, has_brackets| {
            let name = name_of(path);
            let known = ["Some", "None", "Ok", "Err"].contains(&&*name);
            let in_a_type =
                path.segments.iter().rev().nth(1).is_some_and(|segment| {
                    segment.ident.to_string().starts_with(char::is_uppercase)
                });
            Some(Named {
                name,
                has_brackets,
                of_type: (path.segments.len() == 2).then(|| path.segments[0].ident.to_string()),
                is_variant: known || in_a_type && has_brackets,
            })
        };
    match it {
        Pat::Path(node) => of_path(&node.path, false),
        Pat::Ident(node) if is_name_of_constant(node) => of_path(&node.ident.clone().into(), false),
        Pat::TupleStruct(node) => of_path(&node.path, true),
        Pat::Struct(node) => of_path(&node.path, true),
        _ => None,
    }
}

/// Without brackets and names.
fn bare_pattern(mut it: &Pat) -> &Pat {
    loop {
        it = match it {
            Pat::Paren(node) => &node.pat,
            Pat::Ident(PatIdent {
                subpat: Some((_, inner)),
                ..
            }) => inner,
            _ => return it,
        };
    }
}

/// When two different names are taken for two values.
#[derive(Default, Clone, Copy)]
enum Apart {
    /// Unless one of them can be a constant by how it is written.
    #[default]
    Likely,
    /// Only when they can be nothing else. For what is left out in silence.
    Surely,
    /// Also when both are written as variants, `Kind::Close`: the compiler warns about a constant
    /// with such a name. It only decides whether the report names what no test uses. If two are
    /// constants with the same value after all, it names one too many, and without this it would name
    /// hardly any variant of an `enum` in another file.
    ByConvention,
}

/// The values that a change takes out of a pattern.
#[derive(Default)]
struct Out<'p> {
    /// The alternative that they are in, of each row around them.
    path: Vec<(&'p PatOr, &'p Pat)>,
    /// The end of this range, `None` when its number is not known.
    end: Option<(&'p PatRange, Option<i128>)>,
    apart: Apart,
    enums: Rc<Enums>,
    /// What `Self` is.
    own: Option<String>,
}

impl Out<'_> {
    /// Whether it is certain that none of them fits both. Outside of the pattern that they are taken
    /// out of, this is so for all values.
    fn is_apart(&self, a: &Pat, b: &Pat) -> bool {
        let (a, b) = (bare_pattern(a), bare_pattern(b));
        match (a, b) {
            (Pat::Or(row), other) | (other, Pat::Or(row)) => {
                let mut path = self.path.iter();
                return match path.find(|(it, _)| std::ptr::eq(*it, row)) {
                    Some((_, case)) => self.is_apart(case, other),
                    None => row.cases.iter().all(|case| self.is_apart(case, other)),
                };
            }
            (Pat::Reference(a), Pat::Reference(b)) => return self.is_apart(&a.pat, &b.pat),
            (Pat::Tuple(a), Pat::Tuple(b)) => return self.some_apart(&a.elems, &b.elems),
            (Pat::Slice(a), Pat::Slice(b)) => {
                let has_rest = a.elems.iter().chain(&b.elems).any(is_rest);
                return !has_rest && a.elems.len() != b.elems.len()
                    || self.some_apart(&a.elems, &b.elems);
            }
            (Pat::Lit(a), Pat::Lit(b)) => match (&a.lit, &b.lit) {
                (Lit::Str(a), Lit::Str(b)) => return a.value() != b.value(),
                (Lit::ByteStr(a), Lit::ByteStr(b)) => return a.value() != b.value(),
                (Lit::Bool(a), Lit::Bool(b)) => return a.value != b.value,
                _ => {}
            },
            _ => {}
        }
        if let (Some(a), Some(b)) = (self.numbers(a), self.numbers(b)) {
            return a.1 < b.0 || b.1 < a.0;
        }
        let (Some(one), Some(other)) = (named(a), named(b)) else {
            return false;
        };
        if one.name != other.name {
            // Two constants can have the same value, and that of a variant.
            let is_apart = |it: &Named| {
                let has_small = it.name.contains(char::is_lowercase);
                match self.apart {
                    Apart::Likely => it.has_brackets || has_small,
                    Apart::Surely => it.is_variant,
                    Apart::ByConvention => {
                        it.is_variant || has_small && it.name.starts_with(char::is_uppercase)
                    }
                }
            };
            if is_apart(&one) && is_apart(&other) || self.are_of_one_enum(&one, &other) {
                return true;
            }
        }
        match (a, b) {
            (Pat::TupleStruct(a), Pat::TupleStruct(b)) => self.some_apart(&a.elems, &b.elems),
            (Pat::Struct(a), Pat::Struct(b)) => a.fields.iter().any(|a| {
                let mut same = b.fields.iter().filter(|b| a.member == b.member);
                same.any(|b| self.is_apart(&a.pat, &b.pat))
            }),
            _ => false,
        }
    }

    /// The same for what stands beside each other. Behind a `..` nobody knows what that is.
    fn some_apart(
        &self,
        a: &punctuated::Punctuated<Pat, Token![,]>,
        b: &punctuated::Punctuated<Pat, Token![,]>,
    ) -> bool {
        let known = a
            .iter()
            .zip(b)
            .take_while(|(a, b)| !is_rest(a) && !is_rest(b));
        known.into_iter().any(|(a, b)| self.is_apart(a, b))
    }

    /// Whether these are variants of an `enum` in this file.
    fn are_of_one_enum(&self, one: &Named, other: &Named) -> bool {
        let type_of = |it: &Named| match it.of_type.as_deref() {
            Some("Self") => self.own.clone(),
            _ => it.of_type.clone(),
        };
        let (Some(name), Some(same)) = (type_of(one), type_of(other)) else {
            return false;
        };
        name == same
            && (self.enums.0.get(&name))
                .is_some_and(|all| all.contains(&one.name) && all.contains(&other.name))
    }

    /// Whether it is certain that all of `narrow` that goes fits `wide`. In what gives no name every
    /// word is a constant, and only `_` takes all.
    fn covers(&self, wide: &Pat, narrow: &Pat) -> bool {
        let (wide, narrow) = (bare_pattern(wide), bare_pattern(narrow));
        if matches!(wide, Pat::Wild(_)) {
            return true;
        }
        match (wide, narrow) {
            (_, Pat::Or(row)) => {
                let mut path = self.path.iter();
                return match path.find(|(it, _)| std::ptr::eq(*it, row)) {
                    Some((_, case)) => self.covers(wide, case),
                    None => row.cases.iter().all(|case| self.covers(wide, case)),
                };
            }
            (Pat::Or(row), _) => return row.cases.iter().any(|case| self.covers(case, narrow)),
            (Pat::Reference(a), Pat::Reference(b)) => return self.covers(&a.pat, &b.pat),
            (Pat::Tuple(a), Pat::Tuple(b)) => return self.all_covered(&a.elems, &b.elems),
            (Pat::Slice(a), Pat::Slice(b)) => return self.all_covered(&a.elems, &b.elems),
            (Pat::TupleStruct(a), Pat::TupleStruct(b)) => {
                return is_same_text(&a.path, &b.path) && self.all_covered(&a.elems, &b.elems);
            }
            (Pat::Struct(a), Pat::Struct(b)) => {
                let mut fields = a.fields.iter().chain(&b.fields);
                // With an attribute a field may not be there.
                return is_same_text(&a.path, &b.path)
                    && fields.all(|field| field.attrs.is_empty())
                    && a.fields.iter().all(|a| {
                        let mut same = b.fields.iter().filter(|b| a.member == b.member);
                        match same.next() {
                            Some(b) => self.covers(&a.pat, &b.pat),
                            None => matches!(bare_pattern(&a.pat), Pat::Wild(_)),
                        }
                    });
            }
            (Pat::Path(_), Pat::Path(_)) | (Pat::Ident(_), Pat::Ident(_)) => {
                return is_same_text(wide, narrow);
            }
            (Pat::Lit(a), Pat::Lit(b)) => match (&a.lit, &b.lit) {
                (Lit::Str(a), Lit::Str(b)) => return a.value() == b.value(),
                (Lit::ByteStr(a), Lit::ByteStr(b)) => return a.value() == b.value(),
                (Lit::Bool(a), Lit::Bool(b)) => return a.value == b.value,
                _ => {}
            },
            _ => {}
        }
        let numbers = (self.numbers(wide), self.numbers(narrow));
        matches!(numbers, (Some(a), Some(b)) if a.0 <= b.0 && b.1 <= a.1)
    }

    /// The same for what stands beside each other. A `..` is only known when it is the last one.
    fn all_covered(
        &self,
        wide: &punctuated::Punctuated<Pat, Token![,]>,
        narrow: &punctuated::Punctuated<Pat, Token![,]>,
    ) -> bool {
        let mut narrow = narrow.iter();
        for (index, one) in wide.iter().enumerate() {
            if is_rest(one) {
                return index + 1 == wide.len();
            }
            let fits = |other: &Pat| !is_rest(other) && self.covers(one, other);
            if !narrow.next().is_some_and(fits) {
                return false;
            }
        }
        narrow.next().is_none()
    }

    /// Several of them can take the numbers together.
    fn is_covered_by_ranges<'a>(&self, it: &Pat, others: impl Iterator<Item = &'a Pat>) -> bool {
        let Some((mut first, last)) = self.numbers(bare_pattern(it)) else {
            return false;
        };
        let mut ranges = Vec::new();
        let mut left: Vec<&Pat> = others.collect();
        while let Some(other) = left.pop() {
            match bare_pattern(other) {
                Pat::Or(row) => left.extend(&row.cases),
                other => ranges.extend(self.numbers(other)),
            }
        }
        ranges.sort_unstable();
        for (from, to) in ranges {
            if from > first {
                return false;
            }
            if to >= last {
                return true;
            }
            first = first.max(to.saturating_add(1));
        }
        false
    }

    fn numbers(&self, it: &Pat) -> Option<(i128, i128)> {
        match it {
            Pat::Lit(node) => {
                let value = number(&Expr::Lit(node.clone()))?;
                Some((value, value))
            }
            Pat::Range(range) => match self.end {
                Some((own, value)) if std::ptr::eq(own, range) => Some((value?, value?)),
                _ => ends_of(range),
            },
            _ => None,
        }
    }
}

fn is_rest(it: &Pat) -> bool {
    matches!(bare_pattern(it), Pat::Rest(_))
}

/// Where a pattern stands.
pub(super) struct Around<'p> {
    /// What it looks at.
    pub value: &'p Expr,
    /// Its arm and the ones behind that. None when it is not in a `match`.
    pub arms: &'p [&'p Arm],
    /// Why nothing can be left out here.
    pub cannot: Option<&'static str>,
}

/// One change of a pattern.
struct Narrowed<'p> {
    /// The alternative or the range.
    span: Span,
    gone: Gone,
    /// What goes, as it is written.
    text: Span,
    /// The edit by hand.
    edit: Span,
    code: String,
    out: Out<'p>,
}

impl Finder<'_> {
    pub(super) fn pattern(&mut self, pattern: &Pat, around: &Around<'_>) {
        let walk = Walk::of(pattern);
        if (walk.rows.is_empty() && walk.ranges.is_empty()) || !self.wanted(Mutator::Match) {
            return;
        }
        let cannot = around.cannot.or_else(|| {
            let lends = walk.borrows_mut || !walk.names.is_empty() && is_lent_mut(around.value);
            if walk.is_unread {
                Some(MACRO_IN_PATTERN)
            } else {
                lends.then_some(LENT_MUT)
            }
        });
        for mut change in self.narrowed(&walk) {
            if let Some(reason) = cannot {
                self.skip(Mutator::Match, change.span, reason);
            } else if is_covered(&change.out) && !gives_another(&walk, &change.out) {
                self.skip(Mutator::Match, change.span, COVERED);
            } else if self.does_the_same(pattern, &change.out, around.arms) {
                change.out.apart = Apart::Surely;
                if !self.does_the_same(pattern, &change.out, around.arms) {
                    self.skip(Mutator::Match, change.span, SAME_TYPE);
                }
            } else {
                if gives_another(&walk, &change.out) {
                    self.skip(Mutator::Match, change.span, TWO_FIT);
                    continue;
                }
                let place = Place::Pattern {
                    whole: span_of(pattern),
                    edit: change.edit,
                    gone: change.gone,
                    overlaps: overlaps(&mut change.out),
                };
                let text = format!("without {}", self.splice(change.text, &[]));
                let count = self.mutants.len();
                let original = self.splice(change.span, &[]);
                self.emit_full(Mutator::Match, change.span, original, text, place);
                if let Some(made) = self.mutants.get_mut(count) {
                    made.written = Some(change.code);
                }
            }
        }
    }

    fn narrowed<'p>(&mut self, walk: &Walk<'p>) -> Vec<Narrowed<'p>> {
        let enums = self.enums.clone();
        let mut types = self.scope.iter().rev();
        let own = types.find(|name| name.starts_with(char::is_uppercase));
        let own = own.cloned();
        let path_to = |span: Span| -> Vec<(&'p PatOr, &'p Pat)> {
            let rows = walk.rows.iter();
            rows.filter_map(|row| {
                let mut cases = row.cases.iter();
                Some((*row, cases.find(|case| holds(span_of(*case), span))?))
            })
            .collect()
        };
        let mut all = Vec::new();
        for row in &walk.rows {
            let mut before = None;
            for case in row.cases.pairs() {
                let sign = case.punct().map(|sign| place_of(sign.span));
                let span = span_of(*case.value());
                // With the `|` behind it, or in front of the last one.
                let edit = match (sign, before) {
                    (Some(sign), _) => Span {
                        start: span.start,
                        end: sign.end,
                    },
                    (None, Some(Span { start, .. })) => Span {
                        start,
                        end: span.end,
                    },
                    // Only a `|` in front of one pattern.
                    (None, None) => continue,
                };
                before = sign;
                all.push(Narrowed {
                    span,
                    gone: Gone::Alternative,
                    text: span,
                    edit,
                    code: String::new(),
                    out: Out {
                        path: path_to(span),
                        enums: enums.clone(),
                        own: own.clone(),
                        ..Out::default()
                    },
                });
            }
        }
        for range in &walk.ranges {
            let span = span_of(*range);
            let ends = ends_of(range);
            // Without its only value it would take nothing.
            if ends.is_some_and(|(first, last)| first >= last) || is_one_value(range) {
                continue;
            }
            let out = |value| Out {
                path: path_to(span),
                end: Some((*range, value)),
                enums: enums.clone(),
                own: own.clone(),
                apart: Apart::default(),
            };
            if let Some(first) = &range.start {
                let text = span_of(&**first);
                match next_value(first) {
                    Some(code) => all.push(Narrowed {
                        span,
                        gone: Gone::First,
                        text,
                        edit: text,
                        code,
                        out: out(ends.map(|ends| ends.0).or_else(|| number(first))),
                    }),
                    None => self.skip(Mutator::Match, span, NO_NEXT),
                }
            }
            if let (Some(_), RangeLimits::HalfOpen(_)) = (&range.end, &range.limits) {
                self.skip(Mutator::Match, span, NO_LAST);
            }
            if let (Some(last), RangeLimits::Closed(sign)) = (&range.end, &range.limits) {
                let signs = sign.spans.map(place_of);
                all.push(Narrowed {
                    span,
                    gone: Gone::Last,
                    text: span_of(&**last),
                    edit: Span {
                        start: signs[0].start,
                        end: signs[2].end,
                    },
                    code: "..".to_string(),
                    out: out(number(last)),
                });
            }
        }
        all
    }

    /// Whether what goes out of the first of these arms comes to the same code in a later one.
    fn does_the_same(&self, pattern: &Pat, out: &Out<'_>, arms: &[&Arm]) -> bool {
        let Some((own, later)) = arms.split_first() else {
            return false;
        };
        let mut is_taken = false;
        for arm in later {
            let (other, guard) = parts_of_arm(arm);
            if out.is_apart(pattern, other) {
                continue;
            }
            if guard.is_some() || !self.is_same_code(own, arm) {
                return false;
            }
            is_taken = true;
            // Nothing gets behind a `_`, unless it is for another system. A name can be that of a
            // constant, so what comes after it counts.
            if matches!(other, Pat::Wild(_)) && arm.attrs.is_empty() {
                break;
            }
        }
        is_taken
    }

    /// A name of the pattern in it can be something else in the other arm, also in a text to print.
    fn is_same_code(&self, one: &Arm, other: &Arm) -> bool {
        let code = |arm: &Arm| {
            let span = span_of(&*arm.body);
            let first = (self.tokens).partition_point(|token| token.span.start < span.start);
            let inside = self.tokens[first..].iter();
            inside
                .take_while(move |token| token.span.end <= span.end)
                .map(|token| self.text(token.span))
        };
        if !code(one).eq(code(other)) {
            return false;
        }
        let names = |arm: &Arm| Walk::of(parts_of_arm(arm).0).names;
        let mut names = names(one).into_iter().chain(names(other));
        !names.any(|(_, name)| {
            let mut words =
                code(one).flat_map(|text| text.split(|c: char| !c.is_alphanumeric() && c != '_'));
            words.any(|word| word == name)
        })
    }
}

/// The other alternatives beside this one.
fn others<'p>(row: &'p PatOr, case: &'p Pat) -> impl Iterator<Item = &'p Pat> {
    row.cases.iter().filter(move |it| !std::ptr::eq(*it, case))
}

/// Whether a value that goes can fit another alternative as well, or two names can be the same.
fn overlaps(out: &mut Out<'_>) -> bool {
    out.apart = Apart::ByConvention;
    let mut path = out.path.iter();
    path.any(|(row, case)| others(row, case).any(|other| !out.is_apart(case, other)))
}

/// The same where a name gets another part of it. A switch lets such a value through, with the names
/// as they were.
fn gives_another(walk: &Walk<'_>, out: &Out<'_>) -> bool {
    out.path.iter().any(|(row, case)| {
        let span = span_of(*case);
        let has_names = walk.names.iter().any(|(name, _)| holds(span, *name));
        has_names && others(row, case).any(|other| !out.is_apart(case, other))
    })
}

/// Whether it is certain that other alternatives take all that goes.
fn is_covered(out: &Out<'_>) -> bool {
    out.path.iter().any(|(row, case)| {
        others(row, case).any(|other| out.covers(other, case))
            || out.is_covered_by_ranges(case, others(row, case))
    })
}

fn is_same_text(a: &impl ToTokens, b: &impl ToTokens) -> bool {
    a.to_token_stream().to_string() == b.to_token_stream().to_string()
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::Match;

    /// Only the changes in patterns, without where they are.
    fn left_out(src: &str) -> Vec<String> {
        let all = made(src, Match).into_iter();
        all.filter(|it| it.contains("-> without "))
            .map(|it| it.split_once(' ').unwrap().1.to_string())
            .collect()
    }

    /// The code after each change, as somebody would write it.
    fn edited(src: &str) -> Vec<String> {
        let file = format!("fn f() {{ {src} }}");
        let found = found_in(&file, &FindOptions::default());
        let edits = found.mutants.iter().filter_map(|m| match m.place {
            Place::Pattern { edit, .. } => {
                let (before, after) = (&file[..edit.start], &file[edit.end..]);
                let made = format!("{before}{}{after}", m.code());
                Some(made[9..made.len() - 2].to_string())
            }
            _ => None,
        });
        edits.collect()
    }

    fn reasons(src: &str) -> Vec<(String, &'static str)> {
        let skipped = skipped(src).into_iter().filter(|it| it.2 == Match);
        skipped.map(|it| (it.1, it.3)).collect()
    }

    #[test]
    fn each_alternative_is_left_out() {
        let src = "match a { \"b\" | \"c\" => d, _ => e }";
        assert_eq!(
            left_out(src),
            ["\"b\" -> without \"b\"", "\"c\" -> without \"c\""]
        );
        assert_eq!(
            edited(src),
            [
                "match a {  \"c\" => d, _ => e }",
                "match a { \"b\"  => d, _ => e }"
            ]
        );
        let src = "if let B(1 | 2) | C { d: 3 | 4 | 5, .. } = a {}";
        assert_eq!(left_out(src).len(), 7);
        assert_eq!(edited(src)[3], "if let B(1 | 2)  = a {}");
        assert_eq!(
            edited(src)[5],
            "if let B(1 | 2) | C { d: 3 |  5, .. } = a {}"
        );
        for (src, count) in [
            ("while let 1 | 2 = a {}", 2),
            ("x = matches!(a, 1 | 2 | 3);", 3),
            ("x = matches!(a, 1 | 2 if b);", 2),
            ("match a { | b::C | b::D => c, _ => d }", 2),
            ("match a { | B => c, _ => d }", 0),
            ("let (1 | _) = a;", 0),
        ] {
            assert_eq!(left_out(src).len(), count, "{src}");
        }
    }

    #[test]
    fn a_range_loses_its_first_and_its_last_value() {
        for (range, expected) in [
            ("1..=5", vec!["2..=5", "1..5"]),
            ("-1..=5", vec!["0..=5", "-1..5"]),
            ("0x1fu8..=99", vec!["32u8..=99", "0x1fu8..99"]),
            ("'a'..='z'", vec!["'b'..='z'", "'a'..'z'"]),
            ("'\\u{d7ff}'..", vec!["'\\u{e000}'.."]),
            ("b'0'..=b'9'", vec!["b'1'..=b'9'", "b'0'..b'9'"]),
            ("..=5", vec!["..5"]),
            ("5..", vec!["6.."]),
            ("1..5", vec!["2..5"]),
            ("..5", vec![]),
            ("5..=5", vec![]),
            // A single value too, whatever it is.
            ("i128::MAX..=i128::MAX", vec![]),
            (
                "170141183460469231731687303715884105727..=170141183460469231731687303715884105727",
                vec![],
            ),
            ("A..=A", vec![]),
            // At the edge of a type there is no next value.
            ("255u8..", vec![]),
            ("254u8..", vec!["255u8.."]),
            ("127i8..=B", vec!["127i8..B"]),
            ("18446744073709551615u64..", vec![]),
            ("170141183460469231731687303715884105727..", vec![]),
            (
                "-170141183460469231731687303715884105728..",
                vec!["-170141183460469231731687303715884105727.."],
            ),
            ("5..6", vec![]),
        ] {
            let src = format!("match a {{ {range} => b, _ => c }}");
            let expected: Vec<_> = (expected.iter())
                .map(|to| format!("match a {{ {to} => b, _ => c }}"))
                .collect();
            assert_eq!(edited(&src), expected);
        }
        let src = "match a { 1..=3 | 7 => b, _ => c }";
        assert_eq!(
            left_out(src),
            [
                "1..=3 -> without 1..=3",
                "1..=3 -> without 1",
                "1..=3 -> without 3",
                "7 -> without 7"
            ]
        );
        // What comes after it is not known.
        let src = "match a { B..=C => b, _ => c }";
        assert_eq!(edited(src), ["match a { B..C => b, _ => c }"]);
        assert_eq!(reasons(src), [("B..=C".to_string(), NO_NEXT)]);
    }

    #[test]
    fn all_changes_of_a_pattern_have_its_place() {
        let src = "fn f() { match a { (1 | 2, 3..=4) if b => c, _ => d } }";
        let found = found_in(src, &FindOptions::default());
        let mut places = Vec::new();
        for m in &found.mutants {
            if let Place::Pattern { whole, .. } = m.place {
                places.push(&src[whole.start..whole.end]);
            }
        }
        assert_eq!(places, ["(1 | 2, 3..=4)"; 4]);
    }

    #[test]
    fn a_value_needs_a_place_to_go_to() {
        for src in [
            "match a { 1 | 2 => b, c => d }",
            "match a { 1 | 2 => b, mut c => d }",
            "match a { 1 | 2 => b, _ => d }",
        ] {
            assert_eq!(left_out(src).len(), 2, "{src}");
        }
        for rest in ["_ if c => d", "C => d", "Some(_) => d", "c @ 5 => d"] {
            let src = format!("match a {{ 1 | 2 => b, {rest} }}");
            assert!(left_out(&src).is_empty(), "{src}");
            let noted = ["1", "2"].map(|it| (it.to_string(), NO_REST));
            assert_eq!(reasons(&src), noted);
        }
        let src = "let (1 | 2) = a else { return };";
        assert!(left_out(src).is_empty());
        assert_eq!(reasons(src).len(), 2);
        assert_eq!(reasons(src)[0].1, LET_ELSE);
        assert_eq!(
            reasons("const { match a { 1 | 2 => b, _ => c } }")[0].1,
            CONSTANT
        );
        assert_eq!(
            reasons("match a { b!() | 2 => b, _ => c }")[0].1,
            MACRO_IN_PATTERN
        );
    }

    #[test]
    fn what_is_borrowed_to_change_it_stays() {
        for src in [
            "match a { B(ref mut c) | D(ref mut c) => c, _ => d }",
            "match &mut a { B(c) | D(c) => c, _ => d }",
            "if let Some(B(c) | D(c)) = a.last_mut() {}",
        ] {
            assert!(left_out(src).is_empty(), "{src}");
            assert_eq!(reasons(src)[0].1, LENT_MUT, "{src}");
        }
        for src in [
            "match a { B(ref c) | D(ref c) => c, _ => d }",
            "match &mut a { B(_) | D(..) => c, _ => d }",
        ] {
            assert_eq!(left_out(src).len(), 2, "{src}");
        }
    }

    #[test]
    fn nothing_changes_when_the_same_code_comes_after_it() {
        for (arms, count) in [
            ("1 | 2 => b(), _ => b()", 0),
            ("1 | 2 => b(), _ => { b() }", 2),
            ("1 | 2 => b(), 1 => c(), _ => b()", 1),
            ("1 | 2 => b(), 3 => c(), _ => b()", 0),
            ("1 | 2 => b(), _ if d => b(), _ => b()", 2),
            ("1 | 2 => b(), 2 if d => b(), _ => b()", 1),
            ("1..=5 => b(), 5 => c(), _ => b()", 1),
            ("(1 | 2, 3 | 4) => b(), (1, 3) => c(), _ => b()", 2),
            ("E::Go | E::No => b(), E::No => c(), _ => b()", 1),
            // Two constants can be the same.
            ("E::ON | E::OFF => b(), E::OFF => c(), _ => b()", 2),
            ("F(1) | F(2) => b(), F(2) => c(), _ => b()", 1),
            ("[1] | [1, 2] => b(), [_] => c(), _ => b()", 1),
            ("[1, ..] | [2] => b(), [.., 3] => c(), _ => b()", 2),
            ("true | false => b(), true => c(), _ => b()", 1),
            ("&(1 | 2) => b(), &1 => c(), _ => b()", 1),
            // The same word can be something else.
            ("(c, 1 | 2) => c, c => c", 2),
            ("(c, 1 | 2) => e(\"{c}\"), c => e(\"{c}\")", 2),
            ("(c, 1 | 2) => b(), c => b()", 0),
            // Nothing gets behind a `_`. A name can be that of a constant, unless it is the last.
            ("1 | 2 => b(), _ => b(), _ => h()", 0),
            ("1 | 2 => b(), low => b(), _ => d()", 2),
            ("1 | 2 => b(), low => b(), _ => b()", 0),
        ] {
            let src = format!("match a {{ {arms} }}");
            assert_eq!(left_out(&src).len(), count, "{src}");
        }
    }

    #[test]
    fn what_another_alternative_takes_for_certain_is_counted() {
        for (pattern, expected, count) in [
            ("1..=5 | 3..=9", vec!["1..=5", "1", "3..=9", "9"], 2),
            ("3 | 1..=5", vec!["1..=5", "1", "5"], 1),
            ("1 | 1..=4", vec!["1..=4", "4"], 2),
            // Two of them take it together. A place is counted once for all that is gone there.
            ("1..=6 | 1..=3 | 4..=9", vec!["4..=9", "9"], 3),
            ("'b' | 'a'..='c'", vec!["'a'..='c'", "'a'", "'c'"], 1),
            ("\"b\" | \"b\"", vec![], 2),
            ("Some(1) | Some(_)", vec!["Some(_)"], 1),
            (
                "Some(1 | 2) | Some(2) | None",
                vec!["Some(1 | 2)", "1", "None"],
                2,
            ),
            ("(1, 2) | (1, ..)", vec!["(1, ..)"], 1),
            ("[1, 2] | [1, ..]", vec!["[1, ..]"], 1),
            ("[1, ..] | [1, 2]", vec!["[1, ..]"], 1),
            ("[1, .., 2] | [1, 2]", vec!["[1, .., 2]", "[1, 2]"], 0),
            ("(1..=5, 2) | (5, _)", vec!["(1..=5, 2)", "1", "(5, _)"], 1),
            (
                "B { c: 1, d: 2 } | B { c: 1, .. }",
                vec!["B { c: 1, .. }"],
                1,
            ),
            (
                "B { c: 1, .. } | B { c: 1, d: 2 }",
                vec!["B { c: 1, .. }"],
                1,
            ),
            // Not certain.
            ("1..=X | 3", vec!["1..=X", "1", "X", "3"], 0),
            ("X | 3", vec!["X", "3"], 0),
            ("B(1) | C(_)", vec!["B(1)", "C(_)"], 0),
            // Words that not every alternative has are constants.
            ("_SC_A | _SC_B", vec!["_SC_A", "_SC_B"], 0),
            ("low | 3", vec!["low", "3"], 0),
            ("Some(low) | Some(3)", vec!["Some(low)", "Some(3)"], 0),
            ("(low, 1) | (3, 1)", vec!["(low, 1)", "(3, 1)"], 0),
            (
                "B { low } | B { low: 3 }",
                vec!["B { low }", "B { low: 3 }"],
                0,
            ),
            // The field may not be there.
            (
                "B { #[cfg(x)] c: 1, .. } | B { c: 1, .. }",
                vec!["B { #[cfg(x)] c: 1, .. }", "B { c: 1, .. }"],
                0,
            ),
            // More than the largest number that is known here.
            (
                "0..=170141183460469231731687303715884105727 | 5..",
                vec![
                    "0..=170141183460469231731687303715884105727",
                    "0",
                    "170141183460469231731687303715884105727",
                    "5..",
                    "5",
                ],
                0,
            ),
        ] {
            let src = format!("match a {{ {pattern} => b(), _ => h() }}");
            let expected: Vec<String> = expected.iter().map(|it| format!("without {it}")).collect();
            let made = left_out(&src);
            let made: Vec<&str> = made
                .iter()
                .map(|it| it.split_once(" -> ").unwrap().1)
                .collect();
            assert_eq!(made, expected, "{pattern}");
            let reasons = reasons(&src);
            assert_eq!(reasons.len(), count, "{pattern}");
            let expected = COVERED;
            assert!(reasons.iter().all(|it| it.1 == expected), "{reasons:?}");
        }
    }

    #[test]
    fn only_what_is_surely_another_value_does_not_overlap() {
        let file = |pattern: &str| {
            format!(
                "enum Kind {{ Add(u8), Sub, D }}
                 impl Kind {{ fn f(self) {{ match self {{ {pattern} => b(), _ => h() }} }} }}"
            )
        };
        let mut wrong = Vec::new();
        for (pattern, expected) in [
            ("\"/\" | \"c:/\"", false),
            ("None | Some(1)", false),
            ("Kind::Sub | Kind::D", false),
            ("Self::Sub | Self::Add(_)", false),
            ("Self::Sub | Kind::D", false),
            ("Other::Add(_) | Other::Sub(_)", false),
            // By how they are written.
            ("Other::Add | Other::Sub", false),
            ("Add | Sub", false),
            ("Other::Esc | Other::Char('n')", false),
            ("m::Aa(1) | m::Bb(1)", false),
            // These can be constants, or two names of one type.
            ("Other::A | Other::B", true),
            ("Other::Add | Other::B", true),
            ("_SC_A | _SC_B", true),
            ("Kind::Sub | Kind::LAST", true),
            ("m::kFirst | m::kVoid", true),
            ("m::A(1) | m::B(1)", true),
            ("E::ON | E::OFF", true),
            ("low | 3", true),
        ] {
            let found = found_in(&file(pattern), &FindOptions::default());
            let all: Vec<bool> = (found.mutants.iter())
                .filter_map(|m| match m.place {
                    Place::Pattern { overlaps, .. } => Some(overlaps),
                    _ => None,
                })
                .collect();
            if all != [expected; 2] {
                wrong.push((pattern, all));
            }
        }
        assert_eq!(wrong, []);
    }

    #[test]
    fn a_later_constant_can_be_the_same_as_a_variant() {
        let src = "match a { E::Up | E::Go => b(), E::No => c(), _ => b() }";
        assert!(left_out(src).is_empty());
        assert_eq!(reasons(src).last().unwrap().1, SAME_TYPE);
    }

    #[test]
    fn two_that_can_fit_with_a_name_are_skipped_and_counted() {
        let src = "match a { (low, 1) | (3, low) => b(low), _ => h() }";
        assert!(left_out(src).is_empty());
        let noted = ["(low, 1)", "(3, low)"].map(|it| (it.to_string(), TWO_FIT));
        assert_eq!(reasons(src), noted);
    }

    #[test]
    fn the_end_that_a_range_does_not_name_is_counted() {
        for (range, count) in [
            ("1..9", 1),
            ("..9", 1),
            ("1..=9", 0),
            ("1..", 0),
            ("1..2", 0),
        ] {
            let src = format!("match a {{ {range} => b, _ => c }}");
            let noted = vec![(range.to_string(), NO_LAST); count];
            assert_eq!(reasons(&src), noted, "{src}");
        }
    }

    #[test]
    fn the_original_is_code_on_one_line() {
        let src = "match a { \"b\" // B.\n | \"c\nd\" /* C. */ | (1, // D.\n 2) => b, _ => c }";
        assert_eq!(
            made(src, Match),
            [
                "1:11 \"b\" | \"c\\nd\" | (1, 2) -> never matches",
                "1:11 \"b\" -> without \"b\"",
                "2:4 \"c\\nd\" -> without \"c\\nd\"",
                "3:15 (1, 2) -> without (1, 2)"
            ]
        );
    }

    #[test]
    fn two_names_can_be_of_one_type() {
        for (arms, count) in [
            ("P { a: 1 | 2 } => b(), Q { a: 1 } => c(), _ => b()", 1),
            ("P { a: 1 | 2 } => b(), Self { a: 1 } => c(), _ => b()", 1),
            ("P(1 | 2) => b(), m::Q(2) => c(), _ => b()", 1),
            ("P { a: 1 | 2 } => b(), Q { a: 1 } => b(), _ => b()", 0),
            ("E::P(1 | 2) => b(), E::Q(1) => c(), _ => b()", 0),
            ("Some(1 | 2) => b(), None => c(), _ => b()", 0),
        ] {
            let src = format!("match a {{ {arms} }}");
            assert_eq!(left_out(&src), [""; 0], "{src}");
            let reasons = reasons(&src).into_iter();
            assert_eq!(
                reasons.filter(|it| it.1 == SAME_TYPE).count(),
                count,
                "{src}"
            );
        }
    }

    #[test]
    fn a_name_keeps_what_it_is_given() {
        for (pattern, count) in [
            ("B(c) | D(c)", 2),
            ("(c, 1) | (2, c)", 0),
            ("(1, c) | (2, c)", 2),
            ("(_, 1) | (2, _)", 2),
            // The 1 is in both, so only the other two make a difference.
            ("c @ (1 | 1..=2)", 2),
            ("(c, 1 | X)", 2),
            ("(c, 1 | 2) | (3, c)", 0),
        ] {
            let src = format!("match a {{ {pattern} => b(), _ => h() }}");
            assert_eq!(left_out(&src).len(), count, "{src}");
            assert_eq!(count == 0, reasons(&src).iter().any(|it| it.1 == TWO_FIT));
        }
    }
}
