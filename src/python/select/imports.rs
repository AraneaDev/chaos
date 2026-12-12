//! What one Python file asks for: its imports, and the strings that name a module. Only
//! what is written in the file is recorded. Finding the files is `resolve.rs`.

use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, Stmt};
use ruff_python_parser::parse_module;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Ref {
    /// `import a.b`, or `from . import x` (level 1, no module, names `x`).
    Import {
        level: u32,
        module: String,
        names: Vec<String>,
    },
    /// A string that may name a module: `"shop.cart.now"`, `"shop.cli:main"`. With `top`
    /// set a name of one part counts as well, which a bare string does not: `"-m", "shop"`.
    Dotted { text: String, top: bool },
    /// A string that is a script name from `[project.scripts]`, first in a list.
    Script(String),
}

/// What is known about the project before its files are read, so strings that cannot name
/// anything in it are dropped as soon as they are seen.
pub(super) struct Known<'a> {
    /// The names of all files (without `.py`) and folders.
    pub first_parts: &'a HashSet<String>,
    pub scripts: &'a HashSet<String>,
}

/// The references in `source`, sorted and without doubles. `None` when it does not parse.
pub(super) fn references(source: &str, known: &Known) -> Option<Vec<Ref>> {
    let parsed = parse_module(source).ok()?;
    let mut collector = Collector {
        known,
        refs: Vec::new(),
    };
    for stmt in &parsed.syntax().body {
        collector.visit_stmt(stmt);
    }
    let mut refs = collector.refs;
    refs.sort();
    refs.dedup();
    Some(refs)
}

struct Collector<'k, 'n> {
    known: &'k Known<'n>,
    refs: Vec<Ref>,
}

fn text_of(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::StringLiteral(s) => Some(s.value.to_str()),
        _ => None,
    }
}

impl Collector<'_, '_> {
    fn text(&mut self, text: &str, top: bool) {
        // Module names only: a sentence, a path or a URL never is one.
        let name_chars = text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | ':'));
        if text.is_empty() || text.len() > 255 || !name_chars {
            return;
        }
        let first = text.split(['.', ':']).next().unwrap_or(text);
        if first.is_empty() || !self.known.first_parts.contains(first) {
            return;
        }
        if !top && !text.contains(['.', ':']) {
            return;
        }
        self.refs.push(Ref::Dotted {
            text: text.to_string(),
            top,
        });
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
                self.text(module, true);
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
                    self.text(text, true);
                }
            }
        }
    }
}

fn is_plugins_name(target: &Expr) -> bool {
    matches!(target, Expr::Name(name) if name.id.as_str() == "pytest_plugins")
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
                        .filter(|name| name != "*")
                        .collect(),
                });
            }
            Stmt::Assign(assign) if assign.targets.iter().any(is_plugins_name) => {
                self.plugins(&assign.value);
            }
            Stmt::AnnAssign(assign) if is_plugins_name(&assign.target) => {
                if let Some(value) = &assign.value {
                    self.plugins(value);
                }
            }
            _ => {}
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::StringLiteral(s) => self.text(s.value.to_str(), false),
            Expr::List(list) => self.sequence(&list.elts),
            Expr::Tuple(tuple) => self.sequence(&tuple.elts),
            Expr::Call(call) => {
                self.sequence(&call.arguments.args);
                let name = match &*call.func {
                    Expr::Name(name) => Some(name.id.as_str()),
                    Expr::Attribute(attribute) => Some(attribute.attr.as_str()),
                    _ => None,
                };
                if matches!(name, Some("import_module" | "__import__"))
                    && let Some(module) = call.arguments.args.first().and_then(text_of)
                {
                    self.text(module, true);
                }
            }
            _ => {}
        }
        walk_expr(self, expr);
    }
}
