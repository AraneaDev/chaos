//! What only writes something down. It never changes: the crates `log` and `tracing`, and macros with
//! names such as theirs.

use super::*;

/// The two crates, and what can stand right behind their name.
const CRATES: [(&str, &[&str]); 2] = [
    (
        "log",
        &[
            "Level",
            "LevelFilter",
            "Metadata",
            "MetadataBuilder",
            "Record",
            "RecordBuilder",
            "__private_api",
            "kv",
            "logger",
            "max_level",
            "set_boxed_logger",
            "set_logger",
            "set_logger_racy",
            "set_max_level",
            "set_max_level_racy",
        ],
    ),
    (
        "tracing",
        &[
            "Dispatch",
            "Event",
            "Level",
            "Metadata",
            "Span",
            "callsite",
            "dispatcher",
            "event",
            "field",
            "instrument",
            "level_filters",
            "span",
            "subscriber",
        ],
    ),
];

/// Macros that only write something down, by their short names.
const MACROS: [&str; 17] = [
    "debug",
    "debug_span",
    "enabled",
    "error",
    "error_span",
    "event",
    "event_enabled",
    "info",
    "info_span",
    "log",
    "log_enabled",
    "span",
    "span_enabled",
    "trace",
    "trace_span",
    "warn",
    "warn_span",
];

pub(super) fn is_log_macro(name: &str) -> bool {
    MACROS.contains(&name)
}

/// Which of the names in `CRATES` mean something else in this file.
#[derive(Default)]
pub(super) struct Loggers {
    others: HashSet<String>,
}

impl Loggers {
    pub fn of(file: &File) -> Loggers {
        let mut found = Loggers::default();
        found.visit_file(file);
        found
    }

    /// `log::logger` and `tracing::span::b`.
    fn has(&self, path: &Path) -> bool {
        let names = &path.segments;
        CRATES.iter().any(|(name, inside)| {
            names.len() > 1
                && names[0].ident == name
                && inside.iter().any(|inside| names[1].ident == inside)
                && !self.others.contains(*name)
        })
    }

    /// `log::logger()`, and everything behind it in `tracing::field::a().b(1)?.c`.
    pub fn has_made(&self, mut it: &Expr) -> bool {
        loop {
            it = match without_brackets(it) {
                Expr::MethodCall(node) => &node.receiver,
                Expr::Field(node) => &node.base,
                Expr::Await(node) => &node.base,
                Expr::Try(node) => &node.expr,
                Expr::Index(node) => &node.expr,
                Expr::Call(node) => match without_brackets(&node.func) {
                    Expr::Path(path) => return self.has(&path.path),
                    other => other,
                },
                _ => return false,
            };
        }
    }

    /// Notes the names that a `use` gives to what is not in one of the crates. `path` is what stands
    /// in front of `tree`.
    fn note(&mut self, path: &[&Ident], tree: &UseTree) {
        let (from, name) = match tree {
            UseTree::Path(node) => {
                return self.note(&[path, &[&node.ident]].concat(), &node.tree);
            }
            UseTree::Group(node) => {
                return node.items.iter().for_each(|tree| self.note(path, tree));
            }
            UseTree::Name(node) if node.ident == "self" => match path.last() {
                Some(last) => (path[0], *last),
                None => return,
            },
            UseTree::Name(node) => (*path.first().unwrap_or(&&node.ident), &node.ident),
            UseTree::Rename(node) => (*path.first().unwrap_or(&&node.ident), &node.rename),
            UseTree::Glob(_) => return,
        };
        if !CRATES.iter().any(|(name, _)| from == name) {
            self.others.insert(name.to_string());
        }
    }
}

impl<'ast> Visit<'ast> for Loggers {
    fn visit_item_mod(&mut self, it: &'ast ItemMod) {
        self.others.insert(it.ident.to_string());
        visit::visit_item_mod(self, it);
    }

    fn visit_item_use(&mut self, it: &'ast ItemUse) {
        self.note(&[], &it.tree);
    }
}
