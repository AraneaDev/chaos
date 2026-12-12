//! What one Python file asks for: its imports, and the strings that name a module. Only
//! what is written in the file is recorded. Finding the files is `resolve.rs`.

use crate::python::parse::parse;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, FStringPartRef, InterpolatedStringElement, Stmt};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Ref {
    /// `import a.b`, or `from . import x` (level 1, no module, names `x`). A name of `*`
    /// is `from a import *`.
    Import {
        level: u32,
        module: String,
        names: Vec<String>,
    },
    /// A string that may name a module: `"shop.cart.now"`, `"shop.cli:main"`. With `top`
    /// set a name of one part counts as well, which a bare string does not: `"-m", "shop"`.
    Dotted { text: String, top: bool },
    /// The module after `-m`, which also runs the `__main__.py` of a package.
    RunModule(String),
    /// A string that is a script name from `[project.scripts]`, first in a list.
    Script(String),
    /// A string that is the path of a Python file, such as `"scripts/run.py"`.
    Path(String),
}

/// What `__all__` is in a file, which decides what `from the_file import *` brings in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum All {
    Missing,
    List(Vec<String>),
    /// Built in a way that is not a list of strings.
    Unreadable,
}

pub(super) struct Parsed {
    pub refs: Vec<Ref>,
    pub all: All,
}

/// What is known about the project before its files are read, so strings that cannot name
/// anything in it are dropped as soon as they are seen.
pub(super) struct Known<'a> {
    /// The names of all files (without `.py`) and folders.
    pub first_parts: &'a HashSet<String>,
    pub scripts: &'a HashSet<String>,
}

/// The references in `source`, sorted and without doubles. `None` when it does not parse.
pub(super) fn references(source: &str, known: &Known) -> Option<Parsed> {
    let parsed = parse(source).ok()?;
    let mut collector = Collector {
        known,
        refs: Vec::new(),
        all: All::Missing,
    };
    for stmt in &parsed.syntax().body {
        collector.visit_stmt(stmt);
    }
    let mut refs = collector.refs;
    refs.sort();
    refs.dedup();
    Some(Parsed {
        refs,
        all: collector.all,
    })
}

struct Collector<'k, 'n> {
    known: &'k Known<'n>,
    refs: Vec<Ref>,
    all: All,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// A string anywhere: needs a `.` or `:` after the name.
    Plain,
    /// A string that is known to name a module.
    Top,
    /// After `-m`.
    Main,
}

fn text_of(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::StringLiteral(s) => Some(s.value.to_str()),
        _ => None,
    }
}

/// The start of an f-string that is plain text, up to the first `{`.
fn leading_literal(expr: &Expr) -> Option<String> {
    let Expr::FString(f) = expr else { return None };
    let mut text = String::new();
    for part in &f.value {
        match part {
            FStringPartRef::Literal(literal) => text.push_str(&literal.value),
            FStringPartRef::FString(f) => {
                for element in &f.elements {
                    match element {
                        InterpolatedStringElement::Literal(l) => text.push_str(&l.value),
                        InterpolatedStringElement::Interpolation(_) => return Some(text),
                    }
                }
            }
        }
    }
    Some(text)
}

fn plain_strings(expr: &Expr) -> Option<Vec<String>> {
    let items = match expr {
        Expr::List(list) => &list.elts,
        Expr::Tuple(tuple) => &tuple.elts,
        _ => return None,
    };
    items
        .iter()
        .map(|e| text_of(e).map(str::to_string))
        .collect()
}

impl Collector<'_, '_> {
    fn name(&mut self, text: &str, mode: Mode) {
        // Module names only. What follows the name, as the `()` in `"shop.cart:make()"`
        // or the words of a sentence, is not looked at.
        let end = text
            .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | ':')))
            .unwrap_or(text.len());
        let name = &text[..end];
        if name.is_empty() || name.len() > 255 {
            return;
        }
        let first = name.split(['.', ':']).next().unwrap_or(name);
        if first.is_empty() || !self.known.first_parts.contains(first) {
            return;
        }
        if mode == Mode::Plain && !name.contains(['.', ':']) {
            return;
        }
        self.refs.push(match mode {
            Mode::Main => Ref::RunModule(name.to_string()),
            _ => Ref::Dotted {
                text: name.to_string(),
                top: mode != Mode::Plain,
            },
        });
    }

    /// A string that may be a path: `scripts/run.py` from the root or the folder of the file.
    fn path(&mut self, text: &str) {
        let stem = text
            .strip_suffix(".py")
            .and_then(|t| t.rsplit('/').next())
            .unwrap_or("");
        if text.len() <= 255
            && !stem.is_empty()
            && !text.starts_with('/')
            && !text.contains(['\n', '\0'])
            && self.known.first_parts.contains(stem)
        {
            self.refs.push(Ref::Path(text.to_string()));
        }
    }

    /// Strings that stand next to each other in a list or a call.
    fn sequence(&mut self, items: &[Expr]) {
        if let Some(first) = items.first().and_then(text_of)
            && self.known.scripts.contains(first)
        {
            self.refs.push(Ref::Script(first.to_string()));
        }
        for pair in items.windows(2) {
            if text_of(&pair[0]) == Some("-m")
                && let Some(module) = text_of(&pair[1])
            {
                self.name(module, Mode::Main);
            }
        }
    }

    /// The module names in the value of `pytest_plugins`, a string or a list of them.
    fn plugins(&mut self, value: &Expr) {
        match value {
            Expr::List(list) => list.elts.iter().for_each(|e| self.plugins(e)),
            Expr::Tuple(tuple) => tuple.elts.iter().for_each(|e| self.plugins(e)),
            other => {
                if let Some(text) = text_of(other) {
                    self.name(text, Mode::Top);
                }
            }
        }
    }

    /// `importlib.import_module(name, package)`.
    fn import_module(&mut self, args: &[Expr], package: Option<&Expr>) {
        let Some(name) = args.first().and_then(text_of) else {
            return;
        };
        let level = name.chars().take_while(|c| *c == '.').count();
        if level == 0 {
            self.name(name, Mode::Top);
            return;
        }
        let rest = &name[level..];
        match package.and_then(text_of) {
            Some(package) => {
                let mut parts: Vec<&str> = package.split('.').collect();
                parts.truncate(parts.len().saturating_sub(level - 1));
                if !rest.is_empty() {
                    parts.push(rest);
                }
                self.name(&parts.join("."), Mode::Top);
            }
            // `__package__`, `__name__` or anything else: the package of this file.
            None => self.refs.push(Ref::Import {
                level: u32::try_from(level).unwrap_or(1),
                module: rest.to_string(),
                names: Vec::new(),
            }),
        }
    }

    fn set_all(&mut self, value: &Expr, add: bool) {
        match (plain_strings(value), &mut self.all) {
            (Some(names), All::List(list)) if add => list.extend(names),
            (Some(names), all) if add && *all == All::Missing => *all = All::List(names),
            (Some(names), all) if !add => *all = All::List(names),
            _ => self.all = All::Unreadable,
        }
    }
}

fn is_name(target: &Expr, wanted: &str) -> bool {
    matches!(target, Expr::Name(name) if name.id.as_str() == wanted)
}

impl<'a> Visitor<'a> for Collector<'_, '_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Import(import) => {
                for alias in &import.names {
                    self.refs.push(Ref::Import {
                        level: 0,
                        module: alias.name.as_str().to_string(),
                        names: Vec::new(),
                    });
                }
            }
            Stmt::ImportFrom(import) => {
                self.refs.push(Ref::Import {
                    level: import.level,
                    module: import
                        .module
                        .as_ref()
                        .map_or_else(String::new, |m| m.as_str().to_string()),
                    names: import
                        .names
                        .iter()
                        .map(|alias| alias.name.as_str().to_string())
                        .collect(),
                });
            }
            Stmt::Assign(assign) => {
                if assign.targets.iter().any(|t| is_name(t, "pytest_plugins")) {
                    self.plugins(&assign.value);
                }
                if assign.targets.iter().any(|t| is_name(t, "__all__")) {
                    self.set_all(&assign.value, false);
                }
            }
            Stmt::AnnAssign(assign) => {
                if let Some(value) = &assign.value {
                    if is_name(&assign.target, "pytest_plugins") {
                        self.plugins(value);
                    }
                    if is_name(&assign.target, "__all__") {
                        self.set_all(value, false);
                    }
                }
            }
            Stmt::AugAssign(assign) if is_name(&assign.target, "__all__") => {
                self.set_all(&assign.value, true);
            }
            _ => {}
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::StringLiteral(s) => {
                self.name(s.value.to_str(), Mode::Plain);
                self.path(s.value.to_str());
            }
            Expr::FString(_) => {
                if let Some(start) = leading_literal(expr) {
                    self.name(&start, Mode::Plain);
                }
            }
            Expr::List(list) => self.sequence(&list.elts),
            Expr::Tuple(tuple) => self.sequence(&tuple.elts),
            Expr::Call(call) => {
                self.sequence(&call.arguments.args);
                let (name, object) = match &*call.func {
                    Expr::Name(name) => (Some(name.id.as_str()), None),
                    Expr::Attribute(a) => (Some(a.attr.as_str()), Some(&*a.value)),
                    _ => (None, None),
                };
                match name {
                    Some("import_module") => {
                        let package = call.arguments.args.get(1).or_else(|| {
                            call.arguments
                                .keywords
                                .iter()
                                .find(|k| k.arg.as_ref().is_some_and(|a| a.as_str() == "package"))
                                .map(|k| &k.value)
                        });
                        self.import_module(&call.arguments.args, package);
                    }
                    Some("__import__" | "importorskip") => {
                        if let Some(module) = call.arguments.args.first().and_then(text_of) {
                            self.name(module, Mode::Top);
                        }
                    }
                    Some(
                        method @ ("extend" | "append" | "insert" | "remove" | "pop" | "clear"),
                    ) if object.is_some_and(|o| is_name(o, "__all__")) => {
                        match (method, call.arguments.args.first()) {
                            ("append", Some(arg)) if text_of(arg).is_some() => {
                                let item = text_of(arg).unwrap_or_default().to_string();
                                match &mut self.all {
                                    All::List(list) => list.push(item),
                                    all @ All::Missing => *all = All::List(vec![item]),
                                    All::Unreadable => {}
                                }
                            }
                            ("extend", Some(arg)) => self.set_all(arg, true),
                            _ => self.all = All::Unreadable,
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        walk_expr(self, expr);
    }
}
