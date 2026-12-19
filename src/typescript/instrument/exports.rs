//! The names that Node gives `import { a } from './a.cjs'`. It does not run the file for them: it
//! reads the text with cjs-module-lexer, which knows a few ways to write an export and nothing
//! else. With a switch in it, such an export is written another way.

use oxc_ast::AstKind;
use oxc_ast::ast::*;
use oxc_ast_visit::Visit;
use oxc_span::{GetSpan, Span as Range};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// What the reader of Node finds in a file.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Exports {
    /// As they are written behind `exports`: `.a` or `["a"]`.
    names: BTreeSet<String>,
    /// The files whose names this one has too, as they are written.
    from: Vec<String>,
    /// Names that are also defined in a way that the reader does not trust. It depends on the
    /// version of Node whether those count.
    untrusted: BTreeSet<String>,
    /// The `get` of `{ get a() {} }` and the like, which some versions take for a name.
    words: BTreeSet<String>,
    /// Every `exports` in `Object.defineProperty(exports, "a", ..)` that gives a name. Where the
    /// rest of such a call is something else, the reader takes the name away.
    pub defined_on: Vec<(usize, usize)>,
}

impl Exports {
    pub fn of(source: &str, program: &Program<'_>) -> Self {
        // The reader gives up on a module of the other kind.
        let is_module = (program.body.iter()).any(|s| s.as_module_declaration().is_some());
        if is_module || !source.contains("exports") {
            return Exports::default();
        }
        let mut reader = Reader {
            source,
            is_typed: program.source_type.is_typescript(),
            tokens: tokens(source, program),
            depth: 0,
            imported: HashMap::new(),
            found: Exports::default(),
            defined: Vec::new(),
        };
        reader.read();
        let Reader {
            mut found, defined, ..
        } = reader;
        let taken = &found.untrusted;
        found.defined_on = (defined.into_iter())
            .filter(|(name, _)| !taken.contains(name))
            .map(|(_, place)| place)
            .collect();
        found
    }

    pub fn is_empty(&self) -> bool {
        self.defined_on.is_empty() && self.written().is_none()
    }

    /// An expression that never runs and in which the reader finds all of it.
    pub fn written(&self) -> Option<String> {
        let nothing = self.names.is_empty() && self.from.is_empty();
        if nothing && self.untrusted.is_empty() && self.words.is_empty() {
            return None;
        }
        let mut text = "0&&(".to_string();
        for word in &self.words {
            let value = if word == "set" { "_" } else { "" };
            text.push_str(&format!("module.exports={{{word} _({value}){{}}}},"));
        }
        for name in &self.untrusted {
            text.push_str(&format!("Object.defineProperty(exports,{name},0),"));
        }
        let from: Vec<String> = (self.from.iter())
            .map(|file| format!("...require({file})"))
            .collect();
        // What is put into `module.exports` takes the place of the files before it.
        text.push_str(&format!("module.exports={{{}}}", from.join(",")));
        for (index, name) in self.names.iter().enumerate() {
            let before = if index == 0 { "," } else { "=" };
            text.push_str(&format!("{before}exports{name}"));
        }
        if !self.names.is_empty() {
            text.push_str("=0");
        }
        text.push(')');
        Some(text)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Text,
    /// One character.
    Sign,
    /// A regular expression and the like.
    Other,
}

#[derive(Debug, Clone, Copy)]
struct Token {
    start: usize,
    end: usize,
    kind: Kind,
}

/// The parts of the source in which signs and words mean nothing. Nothing at all is left of
/// those without a kind: they are types, which are gone before Node reads the file.
#[derive(Default)]
struct Closed(BTreeMap<usize, (usize, Option<Kind>)>);

impl Closed {
    fn add(&mut self, range: Range, kind: Kind) {
        self.insert(range, Some(kind));
    }

    fn insert(&mut self, range: Range, kind: Option<Kind>) {
        let (start, end) = (range.start as usize, range.end as usize);
        if end > start {
            self.0.entry(start).or_insert((end, kind));
        }
    }

    /// What stands behind the value in `a as B`.
    fn type_after(&mut self, value: &Expression<'_>, whole: Range) {
        self.insert(Range::new(value.span().end, whole.end), None);
    }
}

fn is_cast(expr: &Expression<'_>) -> bool {
    matches!(
        expr,
        Expression::TSAsExpression(_)
            | Expression::TSSatisfiesExpression(_)
            | Expression::TSNonNullExpression(_)
            | Expression::TSTypeAssertion(_)
    )
}

impl<'a> Visit<'a> for Closed {
    fn enter_node(&mut self, kind: AstKind<'a>) {
        match kind {
            AstKind::StringLiteral(node) => self.add(node.span, Kind::Text),
            AstKind::Directive(node) => self.add(node.expression.span(), Kind::Text),
            AstKind::RegExpLiteral(node) => self.add(node.span, Kind::Other),
            AstKind::TemplateElement(node) => self.add(node.span, Kind::Other),
            AstKind::JSXText(node) => self.add(node.span, Kind::Other),
            AstKind::TSTypeAnnotation(node) => self.insert(node.span, None),
            AstKind::TSTypeParameterDeclaration(node) => self.insert(node.span, None),
            AstKind::TSTypeParameterInstantiation(node) => self.insert(node.span, None),
            AstKind::TSInterfaceDeclaration(node) => self.insert(node.span, None),
            AstKind::TSTypeAliasDeclaration(node) => self.insert(node.span, None),
            AstKind::TSAsExpression(node) => self.type_after(&node.expression, node.span),
            AstKind::TSSatisfiesExpression(node) => self.type_after(&node.expression, node.span),
            AstKind::TSNonNullExpression(node) => self.type_after(&node.expression, node.span),
            // The brackets of `(a as B)` go along with the type.
            AstKind::ParenthesizedExpression(node) if is_cast(&node.expression) => {
                let inner = node.expression.span();
                self.insert(Range::new(node.span.start, inner.start), None);
                self.insert(Range::new(inner.end, node.span.end), None);
            }
            AstKind::TSTypeAssertion(node) => {
                let before = Range::new(node.span.start, node.expression.span().start);
                self.insert(before, None);
            }
            _ => {}
        }
    }
}

fn is_in_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'\\') || b >= 0x80
}

fn tokens(source: &str, program: &Program<'_>) -> Vec<Token> {
    let mut closed = Closed::default();
    closed.visit_program(program);
    let comments: HashMap<usize, usize> = (program.comments.iter())
        .map(|c| (c.span.start as usize, c.span.end as usize))
        .collect();
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut at = program.hashbang.as_ref().map_or(0, |h| h.span.end as usize);
    while at < bytes.len() {
        if let Some(&end) = comments.get(&at) {
            at = end;
            continue;
        }
        let (end, kind) = match closed.0.get(&at) {
            Some(&(end, Some(kind))) => (end, kind),
            Some(&(end, None)) => {
                at = end;
                continue;
            }
            None if is_in_word(bytes[at]) => {
                let length = bytes[at..].iter().take_while(|b| is_in_word(**b)).count();
                (at + length, Kind::Word)
            }
            None => (at + 1, Kind::Sign),
        };
        if !bytes[at].is_ascii_whitespace() || kind != Kind::Sign {
            tokens.push(Token {
                start: at,
                end,
                kind,
            });
        }
        at = end;
    }
    tokens
}

struct Reader<'a> {
    source: &'a str,
    is_typed: bool,
    tokens: Vec<Token>,
    /// Round brackets and braces around the current token.
    depth: usize,
    /// The file that a variable holds, as it is written.
    imported: HashMap<&'a str, &'a str>,
    found: Exports,
    defined: Vec<(String, (usize, usize))>,
}

/// The loops with which compilers give everything of another file. `$a` is that file, `$k` the
/// name, `EXPORTS` either way to write it, and what is between `[` and `]` can be missing.
const LOOP_STARTS: &str = "Object . keys ( $a ) . forEach ( function ( $k ) { ";
const LOOP_TESTS: [&str; 5] = [
    "if ( $k = = = 'default' | | $k = = = '__esModule' ) return ;? ",
    "if ( $k = = = 'default' | | $k = = = '__esModule' ) return ;? \
     if ( $k in EXPORTS & & EXPORTS [ $k ] = = = $a [ $k ] ) return ;? ",
    "if ( $k = = = 'default' | | $k = = = '__esModule' ) return ;? if ( HAS ) return ;? ",
    "if ( $k = = = 'default' | | $k = = = '__esModule' ) return ;? if ( HAS ) return ;? \
     if ( $k in EXPORTS & & EXPORTS [ $k ] = = = $a [ $k ] ) return ;? ",
    "if ( $k ! = = 'default' ) ",
];
const LOOP_NOT_OWN: [&str; 2] = [
    "if ( $k ! = = 'default' & & ! HAS ) ",
    "if ( $k ! = = 'default' & & ! $_ . hasOwnProperty ( $k ) ) ",
];
const LOOP_GIVES: [&str; 3] = [
    "EXPORTS [ $k ] = $a [ $k ] ;? } )",
    "Object . defineProperty ( EXPORTS , $k , { enumerable : true , \
     get : function NAME? ( ) { return $a [ $k ] ;? } ,? } ) ;? } )",
    "Object . defineProperty ( EXPORTS , $k , { enumerable : true , \
     get ( ) { return $a [ $k ] ;? } ,? } ) ;? } )",
];
/// What stands behind `Object.defineProperty(exports, "a",` when the reader trusts it.
const TRUSTED: [&str; 2] = ["{ value :", "{ enumerable : true , value :"];
const GETTER_STARTS: [&str; 4] = [
    "{ get : function NAME? ( ) { return $a ",
    "{ get ( ) { return $a ",
    "{ enumerable : true , get : function NAME? ( ) { return $a ",
    "{ enumerable : true , get ( ) { return $a ",
];
const GETTER_ENDS: [&str; 3] = [";? } ,? } )", ". $_ ;? } ,? } )", "[ TEXT ] ;? } ,? } )"];

/// What can stand before the name of a method.
const MODIFIERS: [&str; 3] = ["async", "get", "set"];

impl<'a> Reader<'a> {
    fn text(&self, at: usize) -> &'a str {
        (self.tokens.get(at)).map_or("", |token| &self.source[token.start..token.end])
    }

    fn is(&self, at: usize, kind: Kind) -> bool {
        self.tokens.get(at).is_some_and(|token| token.kind == kind)
    }

    /// A name, or a word such as `null` that looks like one.
    fn is_name(&self, at: usize) -> bool {
        self.is(at, Kind::Word) && !self.text(at).starts_with(|c: char| c.is_ascii_digit())
    }

    /// Whether nothing stands between this token and the next. What takes types out writes the
    /// code anew, without a space before a comma.
    fn touches_next(&self, at: usize) -> bool {
        if self.is_typed {
            return true;
        }
        let next = self.tokens.get(at + 1);
        next.is_some_and(|next| next.start == self.tokens[at].end)
    }

    /// Where `pattern` ends when it stands at `at`. Its parts are tokens with a space between
    /// them. A `?` behind one means that it can be missing.
    fn after(&self, mut at: usize, pattern: &str, known: &mut [&'a str; 2]) -> Option<usize> {
        for part in pattern.split_ascii_whitespace() {
            let (part, optional) = match part.strip_suffix('?') {
                Some(part) if !part.is_empty() => (part, true),
                _ => (part, false),
            };
            let holds = |names: &mut [&'a str; 2], index: usize| {
                let name = self.text(at);
                if names[index].is_empty() && self.is_name(at) {
                    names[index] = name;
                }
                !name.is_empty() && names[index] == name
            };
            let found = match part {
                "$a" => holds(known, 0).then_some(at + 1),
                "$k" => holds(known, 1).then_some(at + 1),
                "$_" | "NAME" => self.is_name(at).then_some(at + 1),
                "TEXT" => self.is(at, Kind::Text).then_some(at + 1),
                "EXPORTS" => self.after_exports(at),
                "HAS" => ["", "prototype . "].iter().find_map(|middle| {
                    let call = format!("Object . {middle}hasOwnProperty . call ( $_ , $k )");
                    self.after(at, &call, known)
                }),
                _ => {
                    let text = self.text(at);
                    let same = match part.strip_prefix('\'') {
                        Some(part) => {
                            self.is(at, Kind::Text)
                                && text[1..text.len() - 1] == part[..part.len() - 1]
                        }
                        None => text == part,
                    };
                    same.then_some(at + 1)
                }
            };
            match found {
                Some(next) => at = next,
                None if optional => {}
                None => return None,
            }
        }
        Some(at)
    }

    fn after_exports(&self, at: usize) -> Option<usize> {
        match self.text(at) {
            "exports" => Some(at + 1),
            "module" if self.text(at + 1) == "." && self.text(at + 2) == "exports" => Some(at + 3),
            _ => None,
        }
    }

    /// The file in `require("..")`, and what comes after it.
    fn required(&self, at: usize) -> Option<(&'a str, usize)> {
        let end = self.after(at, "require ( TEXT )", &mut Default::default())?;
        Some((self.text(at + 2), end))
    }

    fn read(&mut self) {
        for at in 0..self.tokens.len() {
            let token = self.tokens[at];
            match (token.kind, self.text(at)) {
                (Kind::Sign, "(" | "{") => self.depth += 1,
                (Kind::Sign, ")" | "}") => self.depth = self.depth.saturating_sub(1),
                (Kind::Word, word) => {
                    let of_something = self.source[..token.start].ends_with('.');
                    match word {
                        "__export" | "__exportStar" if self.depth == 0 => self.star(at),
                        _ if of_something => {}
                        "exports" => self.assigned(at + 1, false),
                        "module" => {
                            if let Some(next) = self.after_exports(at) {
                                self.assigned(next, true);
                            }
                        }
                        "Object" => self.object(at),
                        "require" | "_interopRequireWildcard" if self.depth == 0 => {
                            self.variable(at);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    fn name(&mut self, at: usize) {
        let raw = self.text(at);
        self.found.names.insert(match self.tokens[at].kind {
            Kind::Text => format!("[{raw}]"),
            _ => format!(".{raw}"),
        });
    }

    fn give(&mut self, file: &str) {
        if !self.found.from.iter().any(|known| known == file) {
            self.found.from.push(file.to_string());
        }
    }

    /// What can stand behind `exports`. Only `module.exports` can be `whole`.
    fn assigned(&mut self, at: usize, whole: bool) {
        match self.text(at) {
            "." if self.is_name(at + 1) && self.text(at + 2) == "=" => self.name(at + 1),
            "[" if self.is(at + 1, Kind::Text)
                && self.text(at + 2) == "]"
                && self.text(at + 3) == "=" =>
            {
                self.name(at + 1);
            }
            "=" if whole => {
                self.found.from.clear();
                if self.text(at + 1) == "{" {
                    self.members(at + 2);
                } else if let Some((file, _)) = self.required(at + 1) {
                    self.give(file);
                }
            }
            _ => {}
        }
    }

    /// The members of an object, up to the first one that is more than a name.
    fn members(&mut self, mut at: usize) {
        loop {
            let is_text = self.is(at, Kind::Text);
            if is_text || self.is_name(at) {
                let key = at;
                at += 1;
                if self.text(at) == ":" {
                    if !self.is_name(at + 1) {
                        return;
                    }
                    self.name(key);
                    if !self.touches_next(at + 1) {
                        return;
                    }
                    at += 2;
                } else if is_text {
                    return;
                } else if !matches!(self.text(at), "," | "}" | "(") {
                    if MODIFIERS.contains(&self.text(key)) {
                        self.found.words.insert(self.text(key).to_string());
                    }
                    return;
                } else {
                    self.name(key);
                }
            } else if (0..3).all(|next| self.text(at + next) == ".") {
                at += 3;
                if let Some((file, next)) = self.required(at) {
                    self.give(file);
                    at = next;
                } else if self.is_name(at) {
                    at += 1;
                } else {
                    return;
                }
            } else {
                return;
            }
            if self.text(at) != "," {
                return;
            }
            at += 1;
        }
    }

    fn star(&mut self, at: usize) {
        if self.touches_next(at)
            && self.text(at + 1) == "("
            && self.touches_next(at + 1)
            && let Some((file, _)) = self.required(at + 2)
        {
            self.give(file);
        }
    }

    /// `var a = require("a")`, on which a loop can follow.
    fn variable(&mut self, at: usize) {
        let call = match self.text(at) {
            "require" => at,
            _ if self.touches_next(at) && self.text(at + 1) == "(" => at + 2,
            _ => return,
        };
        let Some((file, _)) = self.required(call) else {
            return;
        };
        if at >= 3
            && self.text(at - 1) == "="
            && self.is_name(at - 2)
            && matches!(self.text(at - 3), "var" | "let" | "const")
        {
            self.imported.insert(self.text(at - 2), file);
        }
    }

    fn object(&mut self, at: usize) {
        let none = || [""; 2];
        let start = "Object . defineProperty ( EXPORTS , TEXT ,";
        if let Some(object) = self.after(at, start, &mut none()) {
            let getter = || {
                GETTER_STARTS.iter().any(|start| {
                    let ends = |next| {
                        (GETTER_ENDS.iter()).any(|end| self.after(next, end, &mut none()).is_some())
                    };
                    self.after(object, start, &mut none()).is_some_and(ends)
                })
            };
            let trusted = (TRUSTED.iter())
                .any(|start| self.after(object, start, &mut none()).is_some())
                || getter();
            let key = object - 2;
            let name = self.text(key).to_string();
            if trusted {
                self.name(key);
            } else {
                self.found.untrusted.insert(name.clone());
            }
            let place = (self.tokens[at + 4].start, self.tokens[key - 2].end);
            self.defined.push((name, place));
            return;
        }
        if self.depth > 0 {
            return;
        }
        let mut known = none();
        let Some(tests) = self.after(at, LOOP_STARTS, &mut known) else {
            return;
        };
        let ends = LOOP_TESTS.iter().chain(&LOOP_NOT_OWN).any(|test| {
            let gives = |next| {
                (LOOP_GIVES.iter()).any(|end| self.after(next, end, &mut known.clone()).is_some())
            };
            (self.after(tests, test, &mut known.clone())).is_some_and(gives)
        });
        if ends && let Some(file) = self.imported.get(known[0]) {
            self.give(file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Names, frame_that_reads, opening, parse, written};
    use super::*;
    use oxc_allocator::Allocator;
    use std::path::Path;

    #[test]
    fn names_that_break_the_file_are_left_out_with_a_note() {
        let source = "module.exports = { a: 1 };";
        let allocator = Allocator::default();
        let path = Path::new("a.cjs");
        let program = parse(&allocator, source, path).unwrap();
        let reads = |text: &str| parse(&Allocator::default(), text, path).is_ok();
        let names = Names::not_in(source);
        let make = |exports: &Exports| {
            let opening = opening(&names, "t", 1);
            let made = frame_that_reads(source, &program, &opening, &names, exports, &reads);
            let (frame, notes) = made.unwrap();
            (written(source, frame.edits), notes)
        };
        let broken = Exports {
            words: BTreeSet::from(["a b".to_string()]),
            ..Exports::default()
        };
        assert!(!reads(&broken.written().unwrap()));
        let (text, notes) = make(&broken);
        assert!(reads(&text) && notes.len() == 1, "{text}: {notes:?}");
        assert_eq!((text, vec![]), make(&Exports::default()));
        assert_eq!(make(&Exports::of(source, &program)).1, Vec::<String>::new());
    }
}
