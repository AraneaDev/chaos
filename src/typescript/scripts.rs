//! Reads the scripts of a `package.json`: which runner one starts, also through another
//! script, and with which config file.
//!
//! This is a small part of what a shell does. What it cannot tell, it says, so that nobody
//! gets results of other tests than the ones the script runs.

use super::runner::RunnerKind;
use super::workspace::fits_name;
use serde_json::{Map, Value};

/// One start of a runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Start {
    pub kind: RunnerKind,
    /// The script that holds the command.
    pub script: String,
    pub config: Config,
}

/// What the command says about the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Config {
    /// Nothing, so the runner looks for one itself.
    Found,
    /// This file, relative to the package.
    File(String),
    /// The settings themselves, as JSON.
    Inline,
    /// Something that only a shell can tell, with the reason.
    Unclear(String),
}

/// The runners that the script `name` starts, itself or through the scripts it runs.
pub(super) fn starts(scripts: &Map<String, Value>, name: &str) -> Vec<Start> {
    let mut reader = Reader {
        scripts,
        running: vec![],
        found: vec![],
    };
    reader.script(name, &[]);
    reader.found
}

struct Reader<'a> {
    scripts: &'a Map<String, Value>,
    /// The scripts that run each other up to here. One that is in it runs itself.
    running: Vec<String>,
    found: Vec<Start>,
}

/// What a command of a package manager does.
enum Call {
    /// Runs these scripts of the package, and gives them the words that follow.
    Scripts(Vec<String>, Vec<Word>),
    /// Starts a program, named further on.
    Program,
    /// Nothing that matters here, or something in another package.
    Other,
}

impl Reader<'_> {
    fn script(&mut self, name: &str, more: &[Word]) {
        let Some(text) = self.scripts.get(name).and_then(Value::as_str) else {
            return;
        };
        if self.running.iter().any(|running| running == name) {
            return;
        }
        self.running.push(name.to_string());
        let mut commands = commands(text);
        // A package manager puts them at the end of the text.
        if let Some(last) = commands.last_mut() {
            last.extend_from_slice(more);
        }
        self.commands(&commands);
        self.running.pop();
    }

    fn commands(&mut self, commands: &[Vec<Word>]) {
        let mut moved = false;
        for command in commands {
            let start = command.iter().position(|word| !word.is_assignment());
            let command = &command[start.unwrap_or(command.len())..];
            let Some(first) = command.first() else {
                continue;
            };
            if ["cd", "pushd"].contains(&first.text.as_str()) {
                moved = true;
                continue;
            }
            match self.call(command) {
                // In another folder these are the scripts of another package.
                Call::Scripts(..) if moved => continue,
                Call::Scripts(names, more) => {
                    for name in names {
                        self.script(&name, &more);
                    }
                    continue;
                }
                Call::Other => continue,
                Call::Program => {}
            }
            let runner = command.iter().enumerate();
            let runner = runner.filter_map(|(at, word)| Some((at, word.runner()?)));
            if let Some((at, kind)) = runner.take(1).next() {
                let config = if moved {
                    Config::Unclear(format!("it changes the folder before it starts {kind}"))
                } else {
                    config_of(&command[at + 1..], kind)
                };
                let script = self.running.last().cloned().unwrap_or_default();
                self.found.push(Start {
                    kind,
                    script,
                    config,
                });
                continue;
            }
            // Such as `concurrently "vitest run" "tsc -w"`.
            for word in command.iter().filter(|word| word.text.contains(' ')) {
                self.commands(&self::commands(&word.text));
            }
        }
    }

    fn call(&self, command: &[Word]) -> Call {
        // `cross-env A=b npm run x` starts what follows it.
        let at = command.iter().position(|word| {
            let name = word.text.as_str();
            let managers = [
                "npm",
                "pnpm",
                "yarn",
                "bun",
                "npm-run-all",
                "run-s",
                "run-p",
            ];
            managers.contains(&name) || name == "concurrently"
        });
        let Some(at) = at else {
            // Node runs scripts too.
            let of_node = command.iter().position(|word| word.text == "--run");
            return match of_node.map(|at| (command[0].text.as_str(), &command[at + 1..])) {
                Some(("node", [name, more @ ..])) => {
                    Call::Scripts(vec![name.text.clone()], after_dashes(more))
                }
                _ => Call::Program,
            };
        };
        let manager = command[at].text.as_str();
        let rest = &command[at + 1..];
        match manager {
            "concurrently" => {
                let names = rest
                    .iter()
                    .filter_map(|word| word.text.strip_prefix("npm:"));
                let names: Vec<String> = names.flat_map(|name| self.matching(name)).collect();
                if names.is_empty() {
                    return Call::Program;
                }
                Call::Scripts(names, vec![])
            }
            "npm-run-all" | "run-s" | "run-p" => {
                let names = rest.iter().take_while(|word| word.text != "--");
                let names = names.filter(|word| !word.text.starts_with('-'));
                let first = |text: &str| text.split(' ').next().unwrap_or("").to_string();
                let names = names.flat_map(|word| self.matching(&first(&word.text)));
                Call::Scripts(names.collect(), vec![])
            }
            _ => self.managed(manager, rest),
        }
    }

    fn managed(&self, manager: &str, words: &[Word]) -> Call {
        const ELSEWHERE: [&str; 13] = [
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
            "--workspace-root",
        ];
        let mut words = words;
        let mut run = false;
        while let Some((word, rest)) = words.split_first() {
            words = rest;
            let text = word.text.as_str();
            if text.starts_with('-') {
                if ELSEWHERE.contains(&text.split('=').next().unwrap_or(text)) {
                    return Call::Other;
                }
                continue;
            }
            if !run && ["run", "run-script"].contains(&text) {
                run = true;
                continue;
            }
            if !run && ["exec", "x"].contains(&text) {
                return Call::Program;
            }
            let name = match text {
                "t" | "tst" if !run => "test",
                _ => text,
            };
            let npm = manager == "npm";
            if !run && npm && name != "test" {
                return Call::Other;
            }
            if !run && !npm && !self.scripts.contains_key(name) {
                let installs = ["add", "install", "i", "remove", "workspace", "workspaces"];
                return if installs.contains(&text) {
                    Call::Other
                } else {
                    Call::Program
                };
            }
            let more = if npm {
                after_dashes(rest)
            } else {
                let dashes = rest.first().is_some_and(|word| word.text == "--");
                rest[usize::from(dashes)..].to_vec()
            };
            return Call::Scripts(vec![name.to_string()], more);
        }
        Call::Other
    }

    /// The scripts that a name with `*` stands for.
    fn matching(&self, pattern: &str) -> Vec<String> {
        let names = self.scripts.keys();
        names
            .filter(|name| fits_name(pattern, name))
            .cloned()
            .collect()
    }
}

fn after_dashes(words: &[Word]) -> Vec<Word> {
    let mut words = words.iter().skip_while(|word| word.text != "--");
    words.next();
    words.cloned().collect()
}

/// The config that the options of a runner name, the last one as the runner does.
fn config_of(options: &[Word], kind: RunnerKind) -> Config {
    let mut config = Config::Found;
    let mut options = options.iter().take_while(|word| word.text != "--");
    while let Some(word) = options.next() {
        let (name, value) = match word.text.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (word.text.as_str(), None),
        };
        let moves = match kind {
            RunnerKind::Vitest => ["--root", "-r"].contains(&name),
            RunnerKind::Jest => name == "--rootDir",
        };
        if moves {
            return Config::Unclear(format!("`{name}` starts {kind} in another folder"));
        }
        if name == "--no-config" {
            return Config::Unclear("it switches the config file off".to_string());
        }
        if !["--config", "-c"].contains(&name) {
            continue;
        }
        let (value, fixed) = match value {
            Some(value) => (value, word.fixed),
            None => match options.next() {
                Some(next) => (next.text.clone(), next.fixed),
                None => return Config::Unclear(format!("`{name}` names no file")),
            },
        };
        config = if value.trim_start().starts_with('{') {
            Config::Inline
        } else if !fixed {
            return Config::Unclear(format!("`{value}` holds a variable or a command"));
        } else {
            Config::File(value)
        };
    }
    config
}

/// A word of a command, without its quotes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Word {
    text: String,
    /// Whether the text is what the program gets, with no variable or command in it.
    fixed: bool,
}

impl Word {
    /// `NAME=value`, before a command or after `cross-env`.
    fn is_assignment(&self) -> bool {
        self.text.split_once('=').is_some_and(|(name, _)| {
            let letters = |c: char| c.is_ascii_alphanumeric() || c == '_';
            !name.is_empty() && name.chars().all(letters)
        })
    }

    /// The runner that this word starts: `jest`, `jest@30`, `node_modules/.bin/jest` or
    /// `node_modules/jest/bin/jest.js`, but no `test/jest`.
    fn runner(&self) -> Option<RunnerKind> {
        let name = self.text.rsplit('/').next()?;
        let is_path = name.len() != self.text.len();
        if is_path
            && !["node_modules/", "bin/", "bin)/"]
                .iter()
                .any(|p| self.text.contains(p))
        {
            return None;
        }
        let name = name.split('@').next()?;
        let stem = [".mjs", ".js"].iter().find_map(|e| name.strip_suffix(e));
        let name = stem.unwrap_or(name);
        (RunnerKind::ALL.into_iter()).find(|kind| kind.name() == name)
    }
}

/// Splits a script into its commands, and those into words, as a shell does.
fn commands(script: &str) -> Vec<Vec<Word>> {
    let mut all = vec![vec![]];
    let mut word: Option<Word> = None;
    let mut chars = script.chars().peekable();
    let fresh = || Word {
        text: String::new(),
        fixed: true,
    };
    while let Some(c) = chars.next() {
        // `2>&1` and `&>file` are no end of a command.
        let redirects = c == '&'
            && (chars.peek() == Some(&'>')
                || word.as_ref().is_some_and(|word| word.text.ends_with('>')));
        let ends = !redirects && "&|;()\n".contains(c);
        if ends || c.is_whitespace() {
            let last = all.len() - 1;
            all[last].extend(word.take());
            if ends && !all[last].is_empty() {
                all.push(vec![]);
            }
            continue;
        }
        let word = word.get_or_insert_with(fresh);
        match c {
            '\'' => word.text.extend(chars.by_ref().take_while(|c| *c != '\'')),
            '"' => {
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' if chars.peek().is_some_and(|c| "\"\\$`".contains(*c)) => {
                            word.text.extend(chars.next());
                        }
                        c => {
                            word.fixed &= !"$`".contains(c);
                            word.text.push(c);
                        }
                    }
                }
            }
            '\\' => word.text.extend(chars.next()),
            '$' | '`' => {
                word.fixed = false;
                word.text.push(c);
                let close = match (c, chars.peek()) {
                    ('`', _) => '`',
                    (_, Some('(')) => ')',
                    _ => continue,
                };
                for c in chars.by_ref() {
                    word.text.push(c);
                    if c == close {
                        break;
                    }
                }
            }
            c => word.text.push(c),
        }
    }
    let last = all.len() - 1;
    all[last].extend(word);
    all.retain(|command| !command.is_empty());
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `test` starts, as `script kind config`, with these scripts.
    fn started(scripts: &[(&str, &str)]) -> Vec<String> {
        let scripts = scripts
            .iter()
            .map(|(name, text)| (name.to_string(), Value::from(*text)))
            .collect();
        let starts = starts(&scripts, "test").into_iter();
        starts
            .map(|start| {
                let config = match start.config {
                    Config::Found => "-".to_string(),
                    Config::File(file) => file,
                    Config::Inline => "{}".to_string(),
                    Config::Unclear(why) => format!("? {why}"),
                };
                format!("{} {} {config}", start.script, start.kind)
            })
            .collect()
    }

    #[test]
    fn a_command_names_its_runner_and_config() {
        for (script, expected) in [
            ("vitest", "test vitest -"),
            ("vitest run test/jest", "test vitest -"),
            ("eslint test/jest && vitest run", "test vitest -"),
            ("CI=1 npx jest@30 -c a.js", "test jest a.js"),
            (
                "cross-env A=b vitest --config=a.ts --run",
                "test vitest a.ts",
            ),
            ("tsc -c x&&jest --config a.js&&echo", "test jest a.js"),
            ("jest -c a.js;echo", "test jest a.js"),
            ("jest -c a.js|cat", "test jest a.js"),
            ("jest -c a.js >log 2>&1", "test jest a.js"),
            ("jest 2>&1 -c a.js", "test jest a.js"),
            ("jest -c 'a b.js'", "test jest a b.js"),
            ("jest -c \"a b.js\"", "test jest a b.js"),
            ("jest -c a\\ b.js", "test jest a b.js"),
            ("(jest -c a.js)", "test jest a.js"),
            (
                "node --inspect node_modules/jest/bin/jest.js",
                "test jest -",
            ),
            ("$(npm bin)/jest", "test jest -"),
            ("sh -c 'vitest -c a.ts'", "test vitest a.ts"),
            ("jest --config '{\"a\": 1}'", "test jest {}"),
            ("pnpm exec vitest", "test vitest -"),
            ("yarn vitest -c a.ts", "test vitest a.ts"),
        ] {
            assert_eq!(started(&[("test", script)]), [expected], "{script}");
        }
        for script in [
            "npm install jest",
            "pnpm -r vitest",
            "rm -rf .vitest",
            "",
            "\"",
            "$(",
        ] {
            assert!(started(&[("test", script)]).is_empty(), "{script}");
        }
    }

    #[test]
    fn what_only_a_shell_can_tell_is_unclear() {
        for (script, why) in [
            ("vitest --config=$CFG", "`$CFG` holds a variable"),
            ("vitest -c \"${CFG:-a.ts}\"", "holds a variable"),
            ("vitest -c `which x`", "holds a variable"),
            ("cd sub && vitest", "changes the folder"),
            ("cd sub&&vitest -c a.ts", "changes the folder"),
            ("vitest --root sub", "in another folder"),
            ("vitest -r=sub", "in another folder"),
            ("jest --rootDir=sub", "in another folder"),
            ("vitest -c", "names no file"),
        ] {
            let found = started(&[("test", script)]);
            assert!(
                found.len() == 1 && found[0].contains(why),
                "{script}: {found:?}"
            );
        }
        // Single quotes keep a variable from being one.
        assert_eq!(started(&[("test", "jest -c '$a.js'")]), ["test jest $a.js"]);
    }

    #[test]
    fn a_script_is_followed_into_the_scripts_it_runs() {
        let unit = ("unit", "vitest run -c unit.ts");
        for call in [
            "npm run unit",
            "npm run -s unit",
            "npm -s run unit",
            "npm run-script unit",
            "pnpm unit",
            "pnpm run unit",
            "yarn unit",
            "yarn run -s unit",
            "bun run unit",
            "node --run unit",
            "run-s unit",
            "npm-run-all lint 'un*'",
            "concurrently npm:unit npm:lint",
            "tsc && CI=1 npm run unit",
            "npm run middle",
        ] {
            let scripts = [
                ("test", call),
                unit,
                ("lint", "eslint"),
                ("middle", "pnpm unit"),
                ("e2e", "vitest run -c e2e.ts"),
            ];
            assert_eq!(started(&scripts), ["unit vitest unit.ts"], "{call}");
        }
        for (call, config) in [
            ("npm run v -- -c a.ts", "a.ts"),
            ("pnpm v -c a.ts", "a.ts"),
            ("yarn v -- -c a.ts", "a.ts"),
            ("npm run v -c a.ts", "-"),
        ] {
            let found = started(&[("test", call), ("v", "vitest run")]);
            assert_eq!(found, [format!("v vitest {config}")], "{call}");
        }
        for call in [
            "pnpm -r unit",
            "npm run -w b unit",
            "pnpm --filter=b unit",
            "cd b && npm run unit",
            "npm run gone",
        ] {
            assert!(started(&[("test", call), unit]).is_empty(), "{call}");
        }
    }

    #[test]
    fn scripts_that_run_each_other_end() {
        let found = started(&[
            ("test", "npm test; npm run a"),
            ("a", "npm run b; vitest"),
            ("b", "npm run a; npm run test"),
        ]);
        assert_eq!(found, ["a vitest -"]);
    }
}
