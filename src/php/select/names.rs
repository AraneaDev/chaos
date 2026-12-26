//! What one PHP file declares and what it names, from its tokens alone. So a file that does not
//! parse still tells what it can, and code nested without end is no danger.
//!
//! It can name more than it loads, which only costs time: the wrong files run and reach nothing.

use mago_database::file::FileId;
use mago_syntax::lexer::Lexer;
use mago_syntax::settings::LexerSettings;
use mago_syntax::token::TokenKind as Kind;
use mago_syntax_core::input::Input;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Names {
    /// Classes, interfaces, traits, enums, functions and constants, by their full names in lower
    /// case.
    pub declares: HashSet<String>,
    /// All that it can mean with the names in it, in the same way.
    pub names: HashSet<String>,
    pub paths: HashSet<Written>,
    /// It has an attribute that makes a test need one of another class.
    pub needs_others: bool,
    /// It was read to its end.
    pub is_whole: bool,
}

/// A path in a text.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) enum Written {
    /// With all that stands before it, such as `__DIR__`.
    Whole(PathBuf),
    /// Only its end.
    End(PathBuf),
}

/// A token without comments and white space around it.
struct Token<'s> {
    kind: Kind,
    text: &'s str,
}

/// `file` is the place of the source, for `__DIR__`.
pub(super) fn names_in(source: &[u8], file: &Path) -> Names {
    let mut lexer = Lexer::new(Input::new(FileId::zero(), source), LexerSettings::default());
    let mut tokens = Vec::new();
    let is_whole = loop {
        match lexer.advance() {
            None => break true,
            Some(Err(_)) => break false,
            Some(Ok(token)) if token.kind == Kind::PartialLiteralString => break false,
            Some(Ok(token)) if token.kind.is_trivia() => {}
            Some(Ok(token)) => tokens.push(Token {
                kind: token.kind,
                // A name in another encoding is none that this finds.
                text: std::str::from_utf8(token.value).unwrap_or(""),
            }),
        }
    };
    let mut reader = Reader {
        tokens: &tokens,
        file,
        namespace: String::new(),
        imports: HashMap::new(),
        found: Names {
            is_whole,
            ..Names::default()
        },
    };
    reader.read();
    reader.found
}

struct Reader<'t> {
    tokens: &'t [Token<'t>],
    file: &'t Path,
    /// In lower case, as all names here.
    namespace: String,
    /// What a short name stands for.
    imports: HashMap<String, String>,
    found: Names,
}

impl Reader<'_> {
    fn kind(&self, at: usize) -> Option<Kind> {
        self.tokens.get(at).map(|token| token.kind)
    }

    fn read(&mut self) {
        // For each open brace whether it is that of a class.
        let mut braces: Vec<bool> = Vec::new();
        let mut brackets = 0;
        // A class was announced, and its brace comes at this depth of brackets.
        let mut class_at = None;
        let mut at = 0;
        while let Some(token) = self.tokens.get(at) {
            let before = at.checked_sub(1).and_then(|before| self.kind(before));
            let in_class = braces.last() == Some(&true);
            let is_member = matches!(
                before,
                Some(Kind::MinusGreaterThan | Kind::QuestionMinusGreaterThan | Kind::ColonColon)
            );
            match token.kind {
                _ if is_member => {}
                Kind::LeftParenthesis => brackets += 1,
                Kind::RightParenthesis => brackets -= 1,
                Kind::LeftBrace | Kind::DollarLeftBrace => {
                    let is_class = class_at == Some(brackets);
                    if is_class {
                        class_at = None;
                    }
                    braces.push(is_class);
                }
                Kind::RightBrace => {
                    braces.pop();
                }
                Kind::Namespace if self.kind(at + 1) != Some(Kind::NamespaceSeparator) => {
                    let name = self.tokens.get(at + 1);
                    let name = name.filter(|name| is_name(name.kind));
                    self.namespace = name.map_or(String::new(), |name| lower(name.text));
                    self.imports.clear();
                    at += usize::from(name.is_some());
                }
                Kind::Use if !in_class && self.kind(at + 1) != Some(Kind::LeftParenthesis) => {
                    at = self.import(at + 1);
                }
                Kind::Class | Kind::Interface | Kind::Trait | Kind::Enum => {
                    let is_named = self.kind(at + 1).is_some_and(is_name);
                    if is_named {
                        self.declare(at + 1);
                        at += 1;
                    }
                    if is_named || before == Some(Kind::New) || token.kind == Kind::Class {
                        class_at = Some(brackets);
                    }
                }
                Kind::Function => {
                    let is_reference = self.kind(at + 1) == Some(Kind::Ampersand);
                    let name = at + 1 + usize::from(is_reference);
                    if self.kind(name) != Some(Kind::LeftParenthesis) {
                        if !in_class {
                            self.declare(name);
                        }
                        at = name;
                    }
                }
                Kind::Const if !in_class => {
                    self.declare(at + 1);
                    at += 1;
                }
                Kind::LiteralString => self.text(at),
                Kind::StringPart => self.path(at, token.text),
                kind if is_name(kind) => {
                    let name = lower(token.text);
                    let last = name.rsplit('\\').next().unwrap_or(&name);
                    self.found.needs_others |=
                        last.starts_with("dependsexternal") || last.starts_with("dependsonclass");
                    self.name(&name);
                }
                _ => {}
            }
            at += 1;
        }
    }

    fn declare(&mut self, at: usize) {
        if let Some(name) = self.tokens.get(at) {
            let name = self.in_namespace(&lower(name.text));
            self.found.declares.insert(name);
        }
    }

    fn in_namespace(&self, name: &str) -> String {
        if self.namespace.is_empty() {
            name.to_string()
        } else {
            format!("{}\\{name}", self.namespace)
        }
    }

    fn name(&mut self, name: &str) {
        if let Some(full) = name.strip_prefix('\\') {
            self.found.names.insert(full.to_string());
            return;
        }
        let (first, rest) = name
            .split_once('\\')
            .map_or((name, None), |(first, rest)| (first, Some(rest)));
        if let (Some(rest), "namespace") = (rest, first) {
            self.found.names.insert(self.in_namespace(rest));
            return;
        }
        if let Some(import) = self.imports.get(first) {
            let full = rest.map_or(import.clone(), |rest| format!("{import}\\{rest}"));
            self.found.names.insert(full);
        }
        self.found.names.insert(self.in_namespace(name));
        // A function or a constant that the namespace does not have.
        if rest.is_none() {
            self.found.names.insert(name.to_string());
        }
    }

    /// The names of a `use` that begins at `at`. Gives the place of its end.
    fn import(&mut self, mut at: usize) -> usize {
        let mut group = String::new();
        let mut name: Option<String> = None;
        let mut short: Option<String> = None;
        while let Some(token) = self.tokens.get(at) {
            match token.kind {
                Kind::Function | Kind::Const | Kind::NamespaceSeparator => {}
                Kind::As => {
                    short = self.tokens.get(at + 1).map(|token| lower(token.text));
                    at += 1;
                }
                Kind::LeftBrace => {
                    let before = name.take().unwrap_or_default();
                    group = format!("{}\\", before.trim_end_matches('\\'));
                }
                Kind::Comma | Kind::RightBrace | Kind::Semicolon | Kind::CloseTag => {
                    if let Some(name) = name.take() {
                        let last = name.rsplit('\\').next().unwrap_or(&name).to_string();
                        self.found.names.insert(name.clone());
                        self.imports.insert(short.take().unwrap_or(last), name);
                    }
                    if matches!(token.kind, Kind::Semicolon | Kind::CloseTag) {
                        break;
                    }
                }
                kind if is_name(kind) => {
                    let text = lower(token.text);
                    name = Some(format!("{group}{}", text.trim_start_matches('\\')));
                }
                // Something that this does not know. It may not take the rest of the file along.
                _ => break,
            }
            at += 1;
        }
        at
    }

    /// A text can be a path, or the name of a class or function for whoever makes objects or
    /// calls by name.
    fn text(&mut self, at: usize) {
        let text = self.tokens[at].text;
        let text = text.get(1..text.len().max(2) - 1).unwrap_or("");
        let is_define = at >= 2
            && self.kind(at - 1) == Some(Kind::LeftParenthesis)
            && lower(self.tokens[at - 2].text) == "define";
        let name = lower(&text.replace("\\\\", "\\"));
        let name = name.split("::").next().unwrap_or(&name);
        let name = name.trim_start_matches('\\');
        if is_define {
            self.found.declares.insert(name.to_string());
        } else if !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '\\')
        {
            self.found.names.insert(name.to_string());
        } else {
            self.path(at, text);
        }
    }

    fn path(&mut self, at: usize, text: &str) {
        let path = Path::new(text);
        if path.extension().is_none() || text.contains('\n') {
            return;
        }
        let base = (at >= 2 && self.kind(at - 1) == Some(Kind::Dot))
            .then(|| self.folder_before(at - 1))
            .flatten();
        self.found.paths.insert(match base {
            Some(base) => Written::Whole(without_dots(&base.join(text.trim_start_matches('/')))),
            None => Written::End(end_of(path)),
        });
    }

    /// The value of what stands before `end`, when that is `__DIR__` or a `dirname` of it.
    fn folder_before(&self, end: usize) -> Option<PathBuf> {
        let mut begin = end.checked_sub(1)?;
        if self.kind(begin)? == Kind::RightParenthesis {
            let mut open = 0;
            loop {
                match self.kind(begin)? {
                    Kind::RightParenthesis => open += 1,
                    Kind::LeftParenthesis => open -= 1,
                    _ => {}
                }
                begin = begin.checked_sub(1)?;
                if open == 0 {
                    break;
                }
            }
        }
        self.value(begin, end)
    }

    /// The value of the tokens from `begin` up to `end`.
    fn value(&self, begin: usize, end: usize) -> Option<PathBuf> {
        let tokens = self.tokens.get(begin..end)?;
        match tokens {
            [one] if one.kind == Kind::DirConstant => self.file.parent().map(Path::to_path_buf),
            [one] if one.kind == Kind::FileConstant => Some(self.file.to_path_buf()),
            [name, open, .., close]
                if lower(name.text).trim_start_matches('\\') == "dirname"
                    && open.kind == Kind::LeftParenthesis
                    && close.kind == Kind::RightParenthesis =>
            {
                let (inner, levels) = match &tokens[..tokens.len() - 1] {
                    [.., comma, count]
                        if comma.kind == Kind::Comma && count.kind == Kind::LiteralInteger =>
                    {
                        (end - 3, count.text.parse().ok()?)
                    }
                    _ => (end - 1, 1),
                };
                let path = self.value(begin + 2, inner)?;
                path.ancestors().nth(levels).map(Path::to_path_buf)
            }
            _ => None,
        }
    }
}

fn is_name(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Identifier | Kind::QualifiedIdentifier | Kind::FullyQualifiedIdentifier
    )
}

/// PHP takes a name of a class or function in capitals too.
fn lower(name: &str) -> String {
    name.to_lowercase()
}

fn without_dots(path: &Path) -> PathBuf {
    crate::typescript::runner::without_dots(path)
}

/// What is left of a path of which the begin is not known.
fn end_of(path: &Path) -> PathBuf {
    let parts = path.components();
    parts
        .skip_while(|part| !matches!(part, Component::Normal(_)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(source: &str) -> Names {
        names_in(source.as_bytes(), Path::new("/p/tests/unit/ATest.php"))
    }

    fn set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn declarations_have_their_namespace() {
        let found = read(
            r"<?php
namespace App\Shop;
const RATE = 1;
abstract class Price { const NO = 1; public function method() { $f = function () { return 1; }; } }
interface Has {} trait Can {} enum Kind: string { case A = 'a'; }
function &total() { return new class (function () { }) extends Price { function inner() {} }; }
define('App\GLOBAL_ONE', 1);
namespace Other;
class Second {}
",
        );
        let all = [
            "app\\shop\\rate",
            "app\\shop\\price",
            "app\\shop\\has",
            "app\\shop\\can",
            "app\\shop\\kind",
            "app\\shop\\total",
            "app\\global_one",
            "other\\second",
        ];
        assert_eq!(found.declares, set(&all));
        assert!(found.is_whole && !found.needs_others);
    }

    #[test]
    fn a_name_stands_for_what_php_makes_of_it() {
        let found = read(
            r"<?php
namespace Tests;
use App\Price;
use App\{Cart as Basket, Deep\Tax};
use function App\total, App\net as n;
use const App\RATE;
class A extends Base implements \Root\Has { use Shared; }
#[Covers(Tax::class)] $x = new Basket\Line(); n(); namespace\near(); $x->method(); X::STATIC;
",
        );
        for name in [
            "app\\price",
            "app\\cart",
            "app\\cart\\line",
            "app\\deep\\tax",
            "app\\total",
            "app\\net",
            "app\\rate",
            "tests\\base",
            "root\\has",
            "tests\\shared",
            "tests\\near",
        ] {
            assert!(found.names.contains(name), "{name}: {found:#?}");
        }
        assert!(!found.names.contains("method") && !found.names.contains("static"));
    }

    #[test]
    fn a_text_can_be_a_name_or_a_path() {
        let found = read(
            r#"<?php
$a->get('App\\Price'); call_user_func("App\Cart::make"); $b = 'just words, no name';
require __DIR__ . '/../../src/a.php';
require dirname(__DIR__, 2) . '/src/b.php';
require \dirname(dirname(__FILE__)) . '/c.php';
require ROOT . '/src/d.php';
require "$root/src/e.php";
"#,
        );
        assert!(found.names.contains("app\\price") && found.names.contains("app\\cart"));
        let whole = |path: &str| Written::Whole(PathBuf::from(path));
        let end = |path: &str| Written::End(PathBuf::from(path));
        let paths = HashSet::from([
            whole("/p/src/a.php"),
            whole("/p/src/b.php"),
            whole("/p/tests/c.php"),
            end("src/d.php"),
            end("src/e.php"),
        ]);
        assert_eq!(found.paths, paths);
    }

    #[test]
    fn a_test_can_need_one_of_another_class() {
        for attribute in ["DependsExternal", "DependsOnClassUsingDeepClone"] {
            let source =
                format!("<?php class A {{ #[{attribute}(B::class, 'x')] function t() {{}} }}");
            assert!(read(&source).needs_others, "{attribute}");
        }
        assert!(!read("<?php class A { #[Depends('x')] function t() {} }").needs_others);
    }

    #[test]
    fn half_a_file_tells_what_it_can() {
        let found = read("<?php use App\\Price; new Price; $a = 'never ends");
        assert!(found.names.contains("app\\price"));
    }
}
