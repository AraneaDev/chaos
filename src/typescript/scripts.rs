//! Reads the scripts of a `package.json`: which runner the `test` script starts, also
//! through other scripts, and the config file it names.
//!
//! This is a help and no more. A shell does far more than is read here, and what is not
//! understood is said to be so, never refused. The text can be anything, so it is read in
//! one pass from start to end, and nothing calls itself.

use super::runner::RunnerKind;
use serde_json::{Map, Value};
use std::collections::HashSet;

/// What was read from a script and the scripts it runs.
#[derive(Debug, Default)]
pub(super) struct Reading {
    pub starts: Vec<Start>,
    /// The runners that stand in a part that was not read, such as `(vitest run)`.
    unread: Vec<RunnerKind>,
    /// More scripts run each other than are read.
    cut_short: bool,
}

/// One command that starts a runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Start {
    pub kind: RunnerKind,
    /// The script that holds the command.
    pub script: String,
    /// The path after `--config`, relative to the package.
    pub config: Option<String>,
    /// Whether the command is understood as far as its config goes.
    pub clear: bool,
}

impl Reading {
    /// Whether everything that says with which config `kind` starts was understood.
    pub fn is_complete(&self, kind: RunnerKind) -> bool {
        let mut starts = self.starts.iter().filter(|start| start.kind == kind);
        let found = starts.clone().next().is_some();
        found && starts.all(|s| s.clear) && !self.unread.contains(&kind) && !self.cut_short
    }
}

/// Far more scripts than run each other in any project. Two that run each other, with more
/// arguments each time, would go on for ever.
const MOST_SCRIPTS: usize = 100;

/// Reads the script `name`.
pub(super) fn read(scripts: &Map<String, Value>, name: &str) -> Reading {
    let mut reading = Reading::default();
    let mut seen: HashSet<(String, Vec<Word>)> = HashSet::new();
    let mut pending = vec![(name.to_string(), vec![])];
    while let Some(next) = pending.pop() {
        if seen.len() == MOST_SCRIPTS {
            reading.cut_short = true;
            break;
        }
        if !seen.insert(next.clone()) {
            continue;
        }
        let (name, arguments) = next;
        let Some(text) = scripts.get(&name).and_then(Value::as_str) else {
            continue;
        };
        let mut commands = split(text);
        // A package manager puts them at the end of the text.
        if let Some(last) = commands.last_mut() {
            last.extend(arguments);
        }
        // Whether the folder is still that of the package.
        let mut moved = false;
        for command in &commands {
            let start = command.iter().position(|word| !word.is_assignment());
            let command = &command[start.unwrap_or(command.len())..];
            let first = command.first().map_or("", |word| word.text.as_str());
            if ["cd", "pushd", "popd"].contains(&first) {
                moved = true;
                continue;
            }
            if first != "echo" {
                let unread = command.iter().filter(|word| word.holds_command());
                let named = |word: &Word| {
                    let kinds = RunnerKind::ALL.into_iter();
                    let named = kinds.filter(|kind| word.text.contains(kind.name()));
                    named.collect::<Vec<_>>()
                };
                reading.unread.extend(unread.flat_map(named));
            }
            let called = called_scripts(command, scripts);
            if let Some(called) = called {
                if !moved {
                    pending.extend(called);
                }
                continue;
            }
            let mut runners = command.iter().enumerate();
            let found = runners.find_map(|(at, word)| Some((at, word.runner()?)));
            if let Some((at, kind)) = found {
                let (config, clear) = named_config(&command[at + 1..], kind);
                let clear = clear && !moved;
                reading.starts.push(Start {
                    kind,
                    script: name.clone(),
                    config: config.filter(|_| clear),
                    clear,
                });
            }
        }
    }
    reading
}

/// The scripts of this package that a command runs, with the arguments they get. `None` when
/// the command runs none but a program. Empty when it does something else, or something in
/// another package.
fn called_scripts(
    command: &[Word],
    scripts: &Map<String, Value>,
) -> Option<Vec<(String, Vec<Word>)>> {
    const MANAGERS: [&str; 4] = ["npm", "pnpm", "yarn", "bun"];
    const SEVERAL: [&str; 3] = ["npm-run-all", "run-s", "run-p"];
    // These choose another package, wherever they stand.
    const ELSEWHERE: [&str; 12] = [
        "-w",
        "-ws",
        "--workspace",
        "--workspaces",
        "-r",
        "--recursive",
        "--filter",
        "-F",
        "-C",
        "--dir",
        "--cwd",
        "--prefix",
    ];
    // Node runs scripts too.
    if let [node, run, name, rest @ ..] = command
        && (node.text.as_str(), run.text.as_str()) == ("node", "--run")
    {
        return Some(vec![(name.text.clone(), after_dashes(rest))]);
    }
    // Not only in front: `cross-env A=b npm run x`.
    let at = command.iter().position(|word| {
        let text = word.text.as_str();
        MANAGERS.contains(&text) || SEVERAL.contains(&text)
    })?;
    let manager = command[at].text.as_str();
    let words = &command[at + 1..];
    let own = words.iter().take_while(|word| word.text != "--");
    if SEVERAL.contains(&manager) {
        let names = own.filter(|word| !word.is_option());
        let names = names.filter_map(|word| word.text.split_whitespace().next());
        return Some(names.map(|name| (name.to_string(), vec![])).collect());
    }
    let is_npm = manager == "npm";
    let mut named = words
        .iter()
        .enumerate()
        .filter(|(_, word)| !word.is_option());
    let (mut at, mut word) = named.next()?;
    let run = ["run", "run-script"].contains(&word.text.as_str());
    if run {
        (at, word) = named.next()?;
    }
    let mut name = word.text.as_str();
    if !run && ["exec", "x", "dlx", "node"].contains(&name) {
        return None;
    }
    if !run && ["t", "tst"].contains(&name) {
        name = "test";
    }
    if scripts.contains_key(name) && (run || !is_npm || name == "test") {
        // After the name, only npm still takes options for itself.
        let mut before = if is_npm { words } else { &words[..at] }
            .iter()
            .take_while(|word| word.text != "--");
        if before.any(|word| ELSEWHERE.contains(&word.option())) {
            return Some(vec![]);
        }
        let rest = &words[at + 1..];
        let arguments = match rest {
            _ if is_npm => after_dashes(rest),
            [dashes, rest @ ..] if dashes.text == "--" => rest.to_vec(),
            _ => rest.to_vec(),
        };
        return Some(vec![(name.to_string(), arguments)]);
    }
    let installs = ["add", "install", "i", "remove"].contains(&name);
    // All but npm also start a program by its name, with `run` and without.
    if is_npm || (installs && !run) {
        Some(vec![])
    } else {
        None
    }
}

fn after_dashes(words: &[Word]) -> Vec<Word> {
    let words = words.iter().skip_while(|word| word.text != "--");
    words.skip(1).cloned().collect()
}

/// The config that the options of a runner name, and whether they are understood. The last
/// one counts, as it does for the runner.
fn named_config(options: &[Word], kind: RunnerKind) -> (Option<String>, bool) {
    let mut config = None;
    let mut words = options.iter().take_while(|word| word.text != "--");
    while let Some(word) = words.next() {
        let name = word.option();
        let is_root = match kind {
            RunnerKind::Vitest => ["--root", "-r"].contains(&name),
            RunnerKind::Jest => name == "--rootDir",
        };
        if name == "--no-config" {
            return (None, false);
        }
        if !is_root && !["--config", "-c"].contains(&name) {
            continue;
        }
        let (value, plain) = match word.text.split_once('=') {
            Some((_, value)) => (value, word.plain),
            None => match words.next() {
                Some(next) => (next.text.as_str(), next.plain),
                None => return (None, false),
            },
        };
        let is_path = plain && !value.is_empty() && !value.contains(['{', '*', '?', '%']);
        if is_root && ["", "."].contains(&value.trim_end_matches('/')) && is_path {
            continue;
        }
        if is_root || !is_path {
            return (None, false);
        }
        config = Some(value.to_string());
    }
    (config, true)
}

/// A word of a command, without its quotes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Word {
    text: String,
    /// Whether the program gets this very text: there is no variable, command or group in it.
    plain: bool,
}

impl Word {
    fn is_option(&self) -> bool {
        self.text.starts_with('-')
    }

    /// The name of an option, without a value after `=`.
    fn option(&self) -> &str {
        self.text.split('=').next().unwrap_or("")
    }

    /// `NAME=value`.
    fn is_assignment(&self) -> bool {
        self.text.split_once('=').is_some_and(|(name, _)| {
            let letters = |c: char| c.is_ascii_alphanumeric() || c == '_';
            !name.is_empty() && name.chars().all(letters)
        })
    }

    /// Whether this can be a whole command, as a group and as what `sh -c` gets.
    fn holds_command(&self) -> bool {
        let is_place = self.text.starts_with("$(") || self.text.starts_with('`');
        !is_place && !self.is_option() && self.text.contains(char::is_whitespace)
    }

    /// The runner that this word starts: `jest`, `jest@30`, `node_modules/.bin/jest`,
    /// `node_modules/jest/bin/jest.js` or `$(yarn bin jest)`, but no `test/jest`.
    fn runner(&self) -> Option<RunnerKind> {
        let text = self.text.as_str();
        let place = ["bin", "root", "node_modules"]
            .iter()
            .any(|p| text.contains(p));
        let name = if self.plain {
            match text.rsplit_once('/') {
                Some((_, name)) if place => name,
                Some(_) => return None,
                None => text,
            }
        } else {
            let end = text.trim_end_matches([')', '`']);
            place.then(|| end.rsplit(['/', ' ']).next())??
        };
        let name = name.split('@').next()?;
        let stem = [".mjs", ".js"].iter().find_map(|e| name.strip_suffix(e));
        let name = stem.unwrap_or(name);
        (RunnerKind::ALL.into_iter()).find(|kind| kind.name() == name)
    }
}

/// Splits a script into its commands, and those into words. What stands in quotes, in
/// backticks, in `$(...)` or in a group is taken as it is, and belongs to one word.
fn split(script: &str) -> Vec<Vec<Word>> {
    let mut commands: Vec<Vec<Word>> = vec![];
    let mut command = vec![];
    let mut word: Option<Word> = None;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        // `2>&1` and `&>file` do not end a command.
        let redirects = c == '&'
            && (chars.peek() == Some(&'>')
                || word.as_ref().is_some_and(|word| word.text.ends_with('>')));
        let ends = "&|;\n".contains(c) && !redirects;
        if ends || c.is_whitespace() {
            command.extend(word.take());
            if ends && !command.is_empty() {
                commands.push(std::mem::take(&mut command));
            }
            continue;
        }
        if c == '#' && word.is_none() {
            while chars.next_if(|c| *c != '\n').is_some() {}
            continue;
        }
        let word = word.get_or_insert_with(|| Word {
            text: String::new(),
            plain: true,
        });
        match c {
            '\\' => word.text.extend(chars.next()),
            '\'' => word.text.extend(chars.by_ref().take_while(|c| *c != '\'')),
            '"' => {
                while let Some(c) = chars.next().filter(|c| *c != '"') {
                    let escapes = c == '\\' && chars.peek().is_some_and(|c| "\"\\$`".contains(*c));
                    word.plain &= !"$`".contains(c);
                    word.text
                        .extend(if escapes { chars.next() } else { Some(c) });
                }
            }
            '`' => {
                word.plain = false;
                word.text.push(c);
                word.text.extend(chars.by_ref().take_while(|c| *c != '`'));
                word.text.push(c);
            }
            '$' => {
                word.plain = false;
                word.text.push(c);
            }
            '(' => {
                word.plain = false;
                word.text.push(c);
                let mut open = 1;
                while open > 0
                    && let Some(c) = chars.next()
                {
                    open += i32::from(c == '(') - i32::from(c == ')');
                    word.text.push(c);
                }
            }
            c => word.text.push(c),
        }
    }
    command.extend(word);
    commands.push(command);
    commands.retain(|command| !command.is_empty());
    commands
}

#[cfg(test)]
mod tests;
