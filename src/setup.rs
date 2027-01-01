//! `chaos setup` offers each step that makes Chaos usable from a client, and does one only
//! on a yes: Claude Code (the plugin, else `claude mcp add`), an entry in the JSON
//! configuration of Claude Desktop and Cursor, and `allowed_folders` in the user's settings.
//! What it did is recorded in `installed.json`, and `chaos uninstall` undoes exactly that,
//! leaving whatever was changed by hand since.

pub mod clients;

use crate::report::in_order;
use crate::update::managed_by;
use clients::{
    Claude, JsonFile, SERVERS, Server, SettingsFile, add_allowed, add_entry, allowed_entries,
    backup, backup_path, cut_entry, entry_text, find_program, has_name, new_file_text, read_json,
    read_settings, remove_allowed, write_atomic,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

/// The layout of `installed.json` that this Chaos writes and reads.
pub const RECORD_VERSION: u32 = 1;
/// The name the server is registered under in every client.
pub const SERVER: &str = "chaos";
pub const MARKETPLACE: &str = "aranea";
pub const MARKETPLACE_SOURCE: &str = "AraneaDev/aranea-marketplace";
pub const PLUGIN: &str = "chaos@aranea";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    MacOs,
}

/// Where setup looks and what it registers. Tests give their own, so they never see the real
/// home folder, `PATH` or binary.
#[derive(Debug, Clone)]
pub struct Context {
    pub home: PathBuf,
    /// `$XDG_CONFIG_HOME`, else `~/.config`.
    pub config_home: PathBuf,
    pub path: Option<OsString>,
    pub os: Os,
    /// This binary, every link followed: what clients run.
    pub binary: PathBuf,
    /// For a folder given as a relative path.
    pub cwd: PathBuf,
}

impl Context {
    pub fn of_this_process() -> Result<Context, String> {
        let home = crate::config::home_folder()
            .filter(|home| home.is_absolute())
            .or_else(crate::config::passwd_home)
            .ok_or_else(|| "cannot find your home folder: HOME is not set".to_string())?;
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|folder| folder.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let binary = std::env::current_exe()
            .and_then(fs::canonicalize)
            .map_err(|error| format!("cannot find this binary: {error}"))?;
        if binary.to_str().is_none() {
            return Err(format!(
                "the path of this binary is not UTF-8, which client configurations need: {}",
                binary.display()
            ));
        }
        let cwd = std::env::current_dir()
            .map_err(|error| format!("cannot find the current folder: {error}"))?;
        Ok(Context {
            home,
            config_home,
            path: std::env::var_os("PATH"),
            os: if cfg!(target_os = "macos") {
                Os::MacOs
            } else {
                Os::Linux
            },
            binary,
            cwd,
        })
    }

    pub fn record_path(&self) -> PathBuf {
        self.config_home.join("chaos/installed.json")
    }

    pub fn settings_path(&self) -> PathBuf {
        self.config_home.join("chaos/config.toml")
    }

    /// Claude Desktop's configuration, when its folder is there.
    pub fn desktop_config(&self) -> Option<PathBuf> {
        let folder = match self.os {
            Os::MacOs => self.home.join("Library/Application Support/Claude"),
            Os::Linux => self.config_home.join("Claude"),
        };
        folder
            .is_dir()
            .then(|| folder.join("claude_desktop_config.json"))
    }

    /// Cursor's configuration, when its folder is there.
    pub fn cursor_config(&self) -> Option<PathBuf> {
        let folder = self.home.join(".cursor");
        folder.is_dir().then(|| folder.join("mcp.json"))
    }

    fn claude(&self) -> Option<Claude> {
        find_program(self.path.as_deref(), "claude").map(|program| Claude {
            program,
            path: self.path.clone(),
            home: self.home.clone(),
        })
    }
}

/// Asks the person at the terminal.
pub trait Ask {
    /// A yes or no; anything but a yes is a no.
    fn yes(&mut self, question: &str) -> bool;
    /// A line of text, or `None` at the end of the input.
    fn line(&mut self, prompt: &str) -> Option<String>;
}

pub enum Answers<'a> {
    /// `--yes`: yes to every step.
    All,
    Ask(&'a mut dyn Ask),
    /// No terminal and no `--yes`: nothing is done, only shown.
    Nobody,
}

/// The terminal, on stdin and stdout.
pub struct Terminal;

impl Ask for Terminal {
    fn yes(&mut self, question: &str) -> bool {
        self.line(question)
            .is_some_and(|answer| matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
    }

    fn line(&mut self, prompt: &str) -> Option<String> {
        let _ = crate::out::print(prompt);
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim_end_matches(['\n', '\r']).to_string()),
        }
    }
}

pub struct SetupOptions {
    /// The folder to write into `allowed_folders`, from `--code-folder`.
    pub code_folder: Option<PathBuf>,
}

/// What is said at the end of a setup or uninstall that gives `Outcome::Left`.
pub const LEFT: &str = "Not everything was done: what was left, and why, is above.";

/// How setup or uninstall ended, when nothing went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// All that was asked for is done, or was so already. `--yes` asks for every step, and a person
    /// for those that they say yes to.
    Done,
    /// Something that was asked for was not done, and the text says what and why.
    Left,
}

/// What setup did, in `installed.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub version: u32,
    pub binary: PathBuf,
    pub steps: Vec<Step>,
    /// Folders setup made for its files, the outermost first. Removed when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created_folders: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// `claude mcp add --scope user <name> -- <binary> mcp`.
    ClaudeCode { name: String },
    /// `claude plugin marketplace add`, done for the plugin. Uninstall leaves it.
    Marketplace { name: String },
    /// `claude plugin install <id>`.
    Plugin { id: String },
    /// `mcpServers.<key> = value` in a client's JSON configuration.
    JsonEntry {
        file: PathBuf,
        key: String,
        value: Value,
        /// Setup made `mcpServers`, so it goes when it is empty again.
        #[serde(default)]
        created_object: bool,
        /// Setup made the file, so it goes when it is `{}` again.
        #[serde(default)]
        created_file: bool,
        /// The text setup put in, so that uninstall can take exactly that out again.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        splice: Option<Splice>,
    },
    /// One folder added to the list `key` in the user's settings file.
    Setting {
        file: PathBuf,
        key: String,
        value: String,
        #[serde(default)]
        created_key: bool,
        #[serde(default)]
        created_file: bool,
    },
}

/// What setup changed in the text of a JSON file: `before` became `after`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Splice {
    pub before: String,
    pub after: String,
}

/// The entry every JSON client gets.
pub fn entry_value(binary: &Path) -> Value {
    in_order(serde_json::json!({"command": binary.to_string_lossy(), "args": ["mcp"]}))
}

/// The record at `path`, `None` when there is none. One from a newer Chaos, or one that
/// cannot be read, is an error: it is never overwritten.
pub fn load_record(path: &Path) -> Result<Option<Record>, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "the record {} cannot be read: {error}",
                path.display()
            ));
        }
    };
    let unreadable = |detail: String| {
        format!(
            "the record {} cannot be read ({detail}). Chaos leaves it as it is: fix it, or \
             move it aside",
            path.display()
        )
    };
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|error| unreadable(error.to_string()))?;
    if let Some(version) = value.get("version").and_then(Value::as_u64)
        && version > u64::from(RECORD_VERSION)
    {
        return Err(format!(
            "the record {} is from a newer Chaos (layout version {version}, and this Chaos \
             reads version {RECORD_VERSION}). Chaos leaves it as it is: use the newer Chaos",
            path.display()
        ));
    }
    serde_json::from_value(value)
        .map(Some)
        .map_err(|error| unreadable(error.to_string()))
}

/// Whether `output` names `path` as a word of its own, so `/x/chaos2` is not `/x/chaos`.
pub fn mentions_path(output: &str, path: &Path) -> bool {
    let path = path.to_string_lossy();
    let edge = |c: Option<char>| c.is_none_or(char::is_whitespace);
    output.match_indices(&*path).any(|(at, found)| {
        edge(output[..at].chars().next_back()) && edge(output[at + found.len()..].chars().next())
    })
}

/// Why uninstall leaves the binary at `path`, or `None` when it can remove it.
pub fn binary_kept(path: &Path) -> Option<String> {
    if let Some(manager) = managed_by(path) {
        return Some(format!(
            "it is in a folder that {manager} owns, so remove it with {manager}"
        ));
    }
    match path.symlink_metadata() {
        Err(_) => Some("it is not there anymore".to_string()),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => Some(
            "it is no longer the file setup recorded: something else is in its place".to_string(),
        ),
        Ok(_) => None,
    }
}

/// A path in a shell command line, quoted when it needs it.
fn shell_word(text: &str) -> String {
    if !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%=,".contains(c))
    {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// The text of a path inside double quotes in a shell line.
fn in_double_quotes(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if matches!(c, '"' | '\\' | '$' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// What a command printed, under a line about it.
fn printed(output: &str) -> String {
    if output.is_empty() {
        "    (it printed nothing)".to_string()
    } else {
        indented(output)
    }
}

fn indented(text: &str) -> String {
    text.lines()
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What became of one step of the record at uninstall.
enum Undone {
    /// Done, or nothing left to do: out of the record.
    Gone,
    /// Declined or failed: stays in the record for the next uninstall.
    Kept,
}

struct Session<'a, 'b> {
    ctx: &'a Context,
    answers: &'a mut Answers<'b>,
    out: &'a mut dyn Write,
    record: Record,
    /// Something was left that is not as it was asked for.
    has_left: bool,
    /// Uninstall could not undo a step, and it stays in the record. That was asked for when no
    /// question got a no.
    is_stuck: bool,
    has_declined: bool,
}

impl Session<'_, '_> {
    fn say(&mut self, text: &str) {
        let _ = writeln!(self.out, "{text}");
    }

    /// Something is left without a question about it, which only `--yes` has asked for.
    fn leave(&mut self) {
        self.has_left |= matches!(self.answers, Answers::All);
    }

    /// The same, and says why.
    fn say_left(&mut self, text: &str) {
        self.leave();
        self.say(text);
    }

    /// Says why uninstall keeps a step that it did not ask about.
    fn say_stuck(&mut self, text: &str) {
        self.is_stuck = true;
        self.say(text);
    }

    fn outcome(&self) -> Outcome {
        let has_left = self.has_left || (self.is_stuck && !self.has_declined);
        if has_left && !self.nobody() {
            Outcome::Left
        } else {
            Outcome::Done
        }
    }

    fn nobody(&self) -> bool {
        matches!(self.answers, Answers::Nobody)
    }

    /// Asks after the change itself was shown.
    fn confirm(&mut self, question: &str) -> bool {
        match self.answers {
            Answers::All => {
                let _ = writeln!(self.out, "{question} yes (--yes)");
                true
            }
            Answers::Ask(ask) => {
                let _ = self.out.flush();
                let is_yes = ask.yes(&format!("{question} [y/N] "));
                self.has_declined |= !is_yes;
                is_yes
            }
            Answers::Nobody => false,
        }
    }

    /// Whether `file` still is what the question was about. Another program can write it while
    /// the question is open, and what it wrote is not lost to an old copy.
    fn is_as_shown(&mut self, file: &Path, shown: Option<&[u8]>, done: &str, again: &str) -> bool {
        let is_same = match (fs::read(file), shown) {
            (Ok(now), Some(shown)) => now == shown,
            (Err(error), None) => error.kind() == std::io::ErrorKind::NotFound,
            _ => false,
        };
        if !is_same {
            self.has_left = true;
            self.say(&format!(
                "{} has changed while this question was open, so nothing was {done}. Run `chaos \
                 {again}` again to be asked about the file as it is now.",
                file.display()
            ));
        }
        is_same
    }

    fn claude_add_line(&self) -> String {
        format!(
            "claude mcp add --scope user {SERVER} -- {} mcp",
            shell_word(&self.ctx.binary.to_string_lossy())
        )
    }

    /// Makes the folders up to `folder` that are missing, and records them.
    fn make_folder(&mut self, folder: &Path) -> Result<(), String> {
        let mut missing = vec![];
        let mut at = Some(folder);
        while let Some(path) = at {
            if path.exists() {
                break;
            }
            missing.push(path.to_path_buf());
            at = path.parent();
        }
        for path in missing.into_iter().rev() {
            fs::create_dir(&path)
                .map_err(|error| format!("cannot make the folder {}: {error}", path.display()))?;
            if !self.record.created_folders.contains(&path) {
                self.record.created_folders.push(path);
            }
        }
        Ok(())
    }

    fn save(&mut self) -> Result<(), String> {
        let path = self.ctx.record_path();
        if let Some(folder) = path.parent() {
            self.make_folder(folder)?;
        }
        let mut text = serde_json::to_vec_pretty(&self.record)
            .map_err(|error| format!("cannot write the record: {error}"))?;
        text.push(b'\n');
        write_atomic(&path, &text)
    }

    /// Records a step as soon as it is done, so an interrupted setup still knows it.
    /// The same change done again replaces its first record, keeping what setup made then.
    fn done(&mut self, mut step: Step) -> Result<(), String> {
        let same = self.record.steps.iter().position(|old| match (old, &step) {
            (
                Step::JsonEntry {
                    file: a, key: k, ..
                },
                Step::JsonEntry {
                    file: b, key: l, ..
                },
            ) => a == b && k == l,
            (
                Step::Setting {
                    file: a,
                    key: k,
                    value: v,
                    ..
                },
                Step::Setting {
                    file: b,
                    key: l,
                    value: w,
                    ..
                },
            ) => a == b && k == l && v == w,
            (old, new) => old == new,
        });
        if let Some(index) = same {
            let old = self.record.steps.remove(index);
            match (&old, &mut step) {
                (
                    Step::JsonEntry {
                        created_object: o,
                        created_file: f,
                        ..
                    },
                    Step::JsonEntry {
                        created_object,
                        created_file,
                        ..
                    },
                ) => {
                    *created_object |= *o;
                    *created_file |= *f;
                }
                (
                    Step::Setting {
                        created_key: k,
                        created_file: f,
                        ..
                    },
                    Step::Setting {
                        created_key,
                        created_file,
                        ..
                    },
                ) => {
                    *created_key |= *k;
                    *created_file |= *f;
                }
                _ => {}
            }
            self.record.steps.insert(index, step);
        } else {
            self.record.steps.push(step);
        }
        self.save()
    }

    fn has_step(&self, wanted: impl Fn(&Step) -> bool) -> bool {
        self.record.steps.iter().any(wanted)
    }

    fn failed(&mut self, command: &str, output: &str, why: &str) {
        let output = printed(output);
        self.say(&format!(
            "`{command}` failed, so nothing was recorded for it.{why} What it printed:\n{output}"
        ));
    }

    // Setup

    /// `None` when the first `chaos` on the PATH is this binary, else that first one, if any.
    fn other_chaos(&self) -> Option<Option<PathBuf>> {
        let first = find_program(self.ctx.path.as_deref(), "chaos");
        let ours = first
            .as_ref()
            .and_then(|path| path.canonicalize().ok())
            .is_some_and(|path| path == self.ctx.binary);
        (!ours).then_some(first)
    }

    /// What a bare `chaos` on the PATH runs instead of this binary.
    fn bare_chaos_runs(&self, first: Option<&Path>) -> String {
        match first {
            Some(other) => format!(
                "that is {}, not {}",
                other.display(),
                self.ctx.binary.display()
            ),
            None => "there is none on your PATH".to_string(),
        }
    }

    fn path_notes(&mut self) {
        let binary = self.ctx.binary.clone();
        let Some(first) = self.other_chaos() else {
            return;
        };
        let folder = binary.parent().unwrap_or(Path::new("/")).to_path_buf();
        let line = format!(
            "export PATH=\"{}:$PATH\"",
            in_double_quotes(&folder.to_string_lossy())
        );
        let text = match first {
            None => format!(
                "The folder {} is not on your PATH, so a shell does not find `chaos`. Add \
                 this line to your shell profile (~/.profile, ~/.bashrc or ~/.zshrc):\n    {line}",
                folder.display()
            ),
            Some(other) => format!(
                "Another `chaos` comes first on your PATH: {}. A shell runs that one, not \
                 {}. To run this one, add this line to your shell profile (~/.profile, \
                 ~/.bashrc or ~/.zshrc):\n    {line}",
                other.display(),
                binary.display()
            ),
        };
        self.say(&text);
        self.say(&format!(
            "Claude Desktop, Cursor and `claude mcp add` get the full path {}, so they run this \
             one either way. The Chaos plugin for Claude Code does not: its server runs the \
             `chaos` it finds on the PATH, so setup does not offer it for the server.\n",
            binary.display()
        ));
    }

    fn claude_code(&mut self, claude: &Claude) -> Result<(), String> {
        let had_plugin = self.has_step(|s| matches!(s, Step::Plugin { .. }));
        let had_server = self.has_step(|s| matches!(s, Step::ClaudeCode { .. }));
        let server = claude.server(SERVER);
        if let Server::There(output) = &server
            && mentions_path(output, &self.ctx.binary)
        {
            self.say(&format!(
                "Claude Code already has the MCP server `{SERVER}`, and it runs this binary. \
                 Nothing to do.\n"
            ));
            return Ok(());
        }
        let other = self.other_chaos();
        let plugins = claude.run(&["plugin", "list"]);
        if had_plugin && !plugins.ok {
            self.cannot_tell("claude plugin list", &plugins.output);
            return Ok(());
        }
        if plugins.ok && has_name(&plugins.output, PLUGIN) {
            if let Some(first) = other {
                let runs = self.bare_chaos_runs(first.as_deref());
                self.say_left(&format!(
                    "Claude Code: the plugin {PLUGIN} is already installed, but its MCP server \
                     runs the `chaos` it finds on the PATH, and {runs}. Setup does not register \
                     a second server `{SERVER}` next to it. Put this binary first on the PATH \
                     (the line above), or remove the plugin with `claude plugin uninstall \
                     {PLUGIN}` and run `chaos setup` again.\n"
                ));
                return Ok(());
            }
            self.say(&format!(
                "Claude Code: the plugin {PLUGIN} is already installed, and it registers the \
                 MCP server. Nothing to do.\n"
            ));
            return Ok(());
        }
        match server {
            Server::There(output) => {
                self.say_left(&format!(
                    "Claude Code already has an MCP server `{SERVER}` that runs something else, so \
                     it is left as it is:\n{}\nTo point it at this binary, run `claude mcp remove \
                     --scope user {SERVER}` and then `chaos setup` again.\n",
                    indented(&output)
                ));
                return Ok(());
            }
            Server::Unclear(output) if had_server => {
                self.cannot_tell(&format!("claude mcp get {SERVER}"), &output);
                return Ok(());
            }
            Server::Unclear(_) | Server::Gone => {}
        }
        // What the record has is gone. It is recorded anew when it is there again.
        (self.record.steps).retain(|s| !matches!(s, Step::Plugin { .. } | Step::ClaudeCode { .. }));
        // The registration below is as good as the plugin.
        let mut has_failed = false;
        if let Some(first) = other {
            let runs = self.bare_chaos_runs(first.as_deref());
            self.say(&format!(
                "Claude Code: the Chaos plugin is not offered, because its MCP server runs the \
                 `chaos` it finds on the PATH, and {runs}. Setup registers the full path \
                 instead. You can still install the plugin by hand for its skill, but its \
                 server would then run that other `chaos`, next to this one under the same \
                 name `{SERVER}`."
            ));
        } else {
            self.say(&format!(
                "Claude Code: install the Chaos plugin, which registers the MCP server. This \
                 runs:\n    claude plugin marketplace add {MARKETPLACE_SOURCE}   (only when the \
                 marketplace {MARKETPLACE} is not added yet)\n    claude plugin install {PLUGIN}"
            ));
            if self.confirm("Install the plugin?") {
                if self.install_plugin(claude)? {
                    self.say("");
                    return Ok(());
                }
                has_failed = true;
            }
        }
        let line = self.claude_add_line();
        self.say(&format!(
            "Claude Code: register the MCP server `{SERVER}` for your user. This runs:\n    {line}"
        ));
        if self.confirm("Register it?") {
            let binary = self.ctx.binary.to_string_lossy().into_owned();
            let ran = claude.run(&[
                "mcp", "add", "--scope", "user", SERVER, "--", &binary, "mcp",
            ]);
            if ran.ok {
                self.done(Step::ClaudeCode {
                    name: SERVER.to_string(),
                })?;
                self.say("Registered.");
                has_failed = false;
            } else {
                self.failed(&line, &ran.output, "");
                has_failed = true;
            }
        }
        self.has_left |= has_failed;
        self.say("");
        Ok(())
    }

    fn cannot_tell(&mut self, command: &str, output: &str) {
        self.say_left(&format!(
            "Claude Code: `{command}` failed, so setup cannot tell whether what it added before is \
             still there. Nothing was changed. What it printed:\n{}\n",
            printed(output)
        ));
    }

    /// True when the plugin is installed.
    fn install_plugin(&mut self, claude: &Claude) -> Result<bool, String> {
        let list = claude.run(&["plugin", "marketplace", "list"]);
        if !list.ok {
            self.failed("claude plugin marketplace list", &list.output, "");
            return Ok(false);
        }
        if !has_name(&list.output, MARKETPLACE) {
            let added = claude.run(&["plugin", "marketplace", "add", MARKETPLACE_SOURCE]);
            if !added.ok {
                let command = format!("claude plugin marketplace add {MARKETPLACE_SOURCE}");
                self.failed(&command, &added.output, "");
                return Ok(false);
            }
            self.done(Step::Marketplace {
                name: MARKETPLACE.to_string(),
            })?;
            self.say(&format!("Added the marketplace {MARKETPLACE}."));
        }
        let installed = claude.run(&["plugin", "install", PLUGIN]);
        if !installed.ok {
            let command = format!("claude plugin install {PLUGIN}");
            let why = " The plugin may not be published yet: it is listed in the marketplace \
                       from the first release on.";
            self.failed(&command, &installed.output, why);
            return Ok(false);
        }
        self.done(Step::Plugin {
            id: PLUGIN.to_string(),
        })?;
        self.say(&format!(
            "Installed the plugin {PLUGIN}. Claude Code starts the server from the next session."
        ));
        Ok(true)
    }

    fn json_client(&mut self, name: &str, file: &Path) -> Result<(), String> {
        let value = entry_value(&self.ctx.binary);
        let by_hand = format!(
            "Add this by hand inside \"{SERVERS}\":\n{}",
            entry_text(SERVER, &value)
        );
        let refused = |why: &str| {
            format!(
                "{name}: {} is left as it is, because {why}. {by_hand}\n",
                file.display()
            )
        };
        let (root, text) = match read_json(file) {
            JsonFile::Refused(why) => {
                self.say_left(&refused(&why));
                return Ok(());
            }
            JsonFile::Missing => (Map::new(), None),
            JsonFile::Object { root, text } => (root, Some(text)),
        };
        if let Some(current) = root.get(SERVERS).and_then(|servers| servers.get(SERVER)) {
            let text = if *current == value {
                format!(
                    "{name}: {} already has this entry `{SERVER}`. Nothing to do.",
                    file.display()
                )
            } else {
                self.leave();
                format!(
                    "{name}: {} already has an entry `{SERVER}` that runs something else, so it \
                     is left as it is. To run this binary, change it to:\n{}",
                    file.display(),
                    entry_text(SERVER, &value)
                )
            };
            self.say(&(text + "\n"));
            return Ok(());
        }
        // What the file becomes: the entry spliced in, every other byte as it was.
        let (new_text, splice) = match &text {
            None => (new_file_text(SERVER, &value), None),
            Some(text) => {
                let mut expected = root.clone();
                if let Value::Object(servers) = expected
                    .entry(SERVERS)
                    .or_insert_with(|| Value::Object(Map::new()))
                {
                    servers.insert(SERVER.to_string(), value.clone());
                }
                let edit = add_entry(text, SERVER, &value);
                let new_text = edit.as_ref().map(|edit| edit.apply(text));
                let checked = new_text
                    .as_deref()
                    .and_then(|t| serde_json::from_str::<Value>(t).ok());
                match (edit, new_text) {
                    (Some(edit), Some(new_text)) if checked == Some(Value::Object(expected)) => {
                        let splice = Splice {
                            before: text[edit.start..edit.end].to_string(),
                            after: edit.new,
                        };
                        (new_text, Some(splice))
                    }
                    _ => {
                        self.say_left(&refused(
                            "setup could not add the entry without changing other parts of it",
                        ));
                        return Ok(());
                    }
                }
            }
        };
        let after = match &text {
            Some(_) => format!(
                "Every other byte of the file stays as it is, and the file as it was is kept in {}.",
                backup_path(file).display()
            ),
            None => "The file is new.".to_string(),
        };
        self.say(&format!(
            "{name}: add the MCP server `{SERVER}` to {} under \"{SERVERS}\":\n{}\n{after}",
            file.display(),
            entry_text(SERVER, &value)
        ));
        if !self.confirm("Add it?") {
            self.say("");
            return Ok(());
        }
        if !self.is_as_shown(file, text.as_deref().map(str::as_bytes), "written", "setup") {
            self.say("");
            return Ok(());
        }
        if let Some(text) = &text {
            backup(file, text.as_bytes())?;
        }
        write_atomic(file, new_text.as_bytes())?;
        self.done(Step::JsonEntry {
            file: file.to_path_buf(),
            key: SERVER.to_string(),
            value,
            created_object: !root.contains_key(SERVERS),
            created_file: text.is_none(),
            splice,
        })?;
        self.say("Added.\n");
        Ok(())
    }

    /// The folder to allow, from `--code-folder` or asked for. `None` skips the step.
    fn folder_to_allow(&mut self, given: Option<&Path>) -> Option<String> {
        let later = "Run it later with `chaos setup --code-folder DIR`.";
        let check = |ctx: &Context, entry: &str| -> Result<String, String> {
            let entry = if entry.starts_with('~') || Path::new(entry).is_absolute() {
                entry.to_string()
            } else {
                ctx.cwd.join(entry).to_string_lossy().into_owned()
            };
            let real = crate::config::folder_to_allow(&entry, &ctx.home)?;
            real.to_str()
                .map(str::to_string)
                .ok_or_else(|| "its path is not UTF-8, which the settings file needs".to_string())
        };
        if let Some(given) = given {
            let entry = given.to_string_lossy();
            return match check(self.ctx, &entry) {
                Ok(folder) => Some(folder),
                Err(why) => {
                    self.has_left = true;
                    self.say(&format!("{entry} cannot be allowed: {why}."));
                    None
                }
            };
        }
        match self.answers {
            Answers::All => {
                self.say(&format!(
                    "No --code-folder was given, so this step is skipped. {later}"
                ));
                None
            }
            Answers::Nobody => {
                self.say(&format!("Setup would ask for that folder. {later}"));
                None
            }
            Answers::Ask(_) => loop {
                let _ = self.out.flush();
                let Answers::Ask(ask) = self.answers else {
                    return None;
                };
                let line = ask.line("The folder that holds your code (Enter to skip): ");
                let line = line.as_deref().map(str::trim).unwrap_or_default();
                if line.is_empty() {
                    self.say(&format!("Skipped. {later}"));
                    return None;
                }
                match check(self.ctx, line) {
                    Ok(folder) => return Some(folder),
                    Err(why) => self.say(&format!("{line} cannot be allowed: {why}.")),
                }
            },
        }
    }

    fn settings(&mut self, given: Option<&Path>) -> Result<(), String> {
        let file = self.ctx.settings_path();
        self.say(&format!(
            "Settings: the MCP server audits only files in the folders that `allowed_folders` \
             in {} names. Without that key it allows only the repository it starts in.",
            file.display()
        ));
        let (mut doc, bytes) = match read_settings(&file) {
            SettingsFile::Refused(why) => {
                // Nothing else asks for a folder before the question about it.
                self.has_left |= given.is_some();
                self.say(&format!(
                    "{} is left as it is, because {why}. To allow a folder, add it by hand:\n    \
                     allowed_folders = [\"/path/to/your/code\"]",
                    file.display()
                ));
                return Ok(());
            }
            SettingsFile::Missing => (toml_edit::DocumentMut::new(), None),
            SettingsFile::Document { doc, bytes } => (doc, Some(bytes)),
        };
        let Some(folder) = self.folder_to_allow(given) else {
            return Ok(());
        };
        let home = Some(self.ctx.home.as_path());
        let already = allowed_entries(&doc).iter().any(|entry| {
            *entry == folder
                || crate::config::allowed_folder(entry, home).is_ok_and(|p| p == Path::new(&folder))
        });
        if already {
            self.say(&format!(
                "{folder} is already in allowed_folders in {}. Nothing to do.",
                file.display()
            ));
            return Ok(());
        }
        let after = match &bytes {
            Some(_) => format!(
                "The rest of the file stays as it is, and the file as it was is kept in {}.",
                backup_path(&file).display()
            ),
            None => "The file is new.".to_string(),
        };
        self.say(&format!(
            "This adds \"{folder}\" to allowed_folders in {}. {after}",
            file.display()
        ));
        if !self.confirm("Add it?") {
            return Ok(());
        }
        if !self.is_as_shown(&file, bytes.as_deref(), "written", "setup") {
            return Ok(());
        }
        if let Some(parent) = file.parent() {
            self.make_folder(parent)?;
        }
        let created_key = add_allowed(&mut doc, &folder);
        if let Some(bytes) = &bytes {
            backup(&file, bytes)?;
        }
        write_atomic(&file, doc.to_string().as_bytes())?;
        self.done(Step::Setting {
            file,
            key: "allowed_folders".to_string(),
            value: folder,
            created_key,
            created_file: bytes.is_none(),
        })?;
        self.say("Added.");
        Ok(())
    }

    // Uninstall

    fn undo(&mut self, step: &Step, binary: &Path) -> Result<Undone, String> {
        match step {
            Step::ClaudeCode { name } => Ok(self.undo_claude_code(name, Some(binary))),
            Step::Marketplace { name } => {
                self.say(&format!(
                    "Claude Code: the marketplace {name}, which setup added, stays: other plugins \
                     may come from it. To remove it: claude plugin marketplace remove {name}"
                ));
                Ok(Undone::Kept)
            }
            Step::Plugin { id } => Ok(self.undo_plugin(id)),
            Step::JsonEntry {
                file,
                key,
                value,
                created_object,
                created_file,
                splice,
            } => self.undo_json(
                file,
                key,
                Some(value),
                (*created_object, *created_file),
                splice.as_ref(),
            ),
            Step::Setting {
                file,
                key: _,
                value,
                created_key,
                created_file,
            } => self.undo_setting(file, value, *created_key, *created_file),
        }
    }

    /// For a step that `claude` tells nothing about, which it may never do. Without a way past it
    /// uninstall could not finish.
    fn go_on_without(&mut self) -> Undone {
        if self.confirm("Take it out of the record, so that uninstall can finish?") {
            self.has_left = true;
            Undone::Gone
        } else {
            Undone::Kept
        }
    }

    /// With `binary` `None`, the entry is removed only when it runs this binary.
    fn undo_claude_code(&mut self, name: &str, binary: Option<&Path>) -> Undone {
        let binary = binary.unwrap_or(&self.ctx.binary).to_path_buf();
        let remove = format!("claude mcp remove --scope user {name}");
        let Some(claude) = self.ctx.claude() else {
            self.say_stuck(&format!(
                "Claude Code: `claude` is not on the PATH, so its server `{name}` is left, and \
                 stays in the record. Run `chaos uninstall` again where `claude` is found, or \
                 remove it with: {remove}"
            ));
            return Undone::Kept;
        };
        let server = match claude.server(name) {
            Server::There(output) => output,
            Server::Gone => {
                self.say(&format!(
                    "Claude Code has no server `{name}` anymore. Nothing to do."
                ));
                return Undone::Gone;
            }
            Server::Unclear(output) => {
                self.say(&format!(
                    "Claude Code: `claude mcp get {name}` failed, so uninstall cannot tell whether \
                     the server `{name}` is still there. It is left. If it is there, remove it \
                     with: {remove}\nWhat it printed:\n{}",
                    printed(&output)
                ));
                return self.go_on_without();
            }
        };
        if !mentions_path(&server, &binary) {
            self.say_left(&format!(
                "Claude Code: the server `{name}` was changed since setup (it no longer runs {}), \
                 so it is left as it is:\n{}",
                binary.display(),
                indented(&server)
            ));
            return Undone::Gone;
        }
        self.say(&format!(
            "Claude Code: remove the server `{name}`. This runs:\n    {remove}"
        ));
        if !self.confirm("Remove it?") {
            return Undone::Kept;
        }
        let ran = claude.run(&["mcp", "remove", "--scope", "user", name]);
        if ran.ok {
            self.say("Removed.");
            Undone::Gone
        } else {
            self.has_left = true;
            self.failed(&remove, &ran.output, "");
            Undone::Kept
        }
    }

    fn undo_plugin(&mut self, id: &str) -> Undone {
        let remove = format!("claude plugin uninstall {id}");
        let Some(claude) = self.ctx.claude() else {
            self.say_stuck(&format!(
                "Claude Code: `claude` is not on the PATH, so the plugin {id} is left, and stays \
                 in the record. Run `chaos uninstall` again where `claude` is found, or remove \
                 it with: {remove}"
            ));
            return Undone::Kept;
        };
        let list = claude.run(&["plugin", "list"]);
        if !list.ok {
            self.say(&format!(
                "Claude Code: `claude plugin list` failed, so uninstall cannot tell whether the \
                 plugin {id} is still installed. It is left. If it is there, remove it with: \
                 {remove}\nWhat it printed:\n{}",
                printed(&list.output)
            ));
            return self.go_on_without();
        }
        if !has_name(&list.output, id) {
            self.say(&format!(
                "Claude Code: the plugin {id} is not installed anymore. Nothing to do."
            ));
            return Undone::Gone;
        }
        self.say(&format!(
            "Claude Code: remove the plugin {id}. This runs:\n    {remove}"
        ));
        if !self.confirm("Remove it?") {
            return Undone::Kept;
        }
        let ran = claude.run(&["plugin", "uninstall", id]);
        if ran.ok {
            self.say("Removed.");
            Undone::Gone
        } else {
            self.has_left = true;
            self.failed(&remove, &ran.output, "");
            Undone::Kept
        }
    }

    /// With `value` `None`, the entry is removed only when it is what setup writes now.
    fn undo_json(
        &mut self,
        file: &Path,
        key: &str,
        value: Option<&Value>,
        created: (bool, bool),
        splice: Option<&Splice>,
    ) -> Result<Undone, String> {
        let (created_object, created_file) = created;
        let expected = value
            .cloned()
            .unwrap_or_else(|| entry_value(&self.ctx.binary));
        let (mut root, text) = match read_json(file) {
            JsonFile::Missing => {
                self.say(&format!(
                    "{} is not there anymore. Nothing to do.",
                    file.display()
                ));
                return Ok(Undone::Gone);
            }
            JsonFile::Refused(why) => {
                self.say_stuck(&format!(
                    "{} is left as it is, because {why}. The entry `{key}` stays in the record: \
                     remove it by hand if it is still there, or fix the file and run `chaos \
                     uninstall` again.",
                    file.display()
                ));
                return Ok(Undone::Kept);
            }
            JsonFile::Object { root, text } => (root, text),
        };
        match root.get(SERVERS).and_then(|servers| servers.get(key)) {
            None => {
                self.say(&format!(
                    "{} has no entry `{key}` anymore. Nothing to do.",
                    file.display()
                ));
                return Ok(Undone::Gone);
            }
            Some(current) if *current != expected => {
                self.say_left(&format!(
                    "The entry `{key}` in {} was changed since setup, so it is left as it is.",
                    file.display()
                ));
                return Ok(Undone::Gone);
            }
            Some(_) => {}
        }
        // What is left once the entry is gone, as a value, to check the new text against.
        let mut drop_servers = false;
        if let Some(Value::Object(servers)) = root.get_mut(SERVERS) {
            servers.remove(key);
            drop_servers = created_object && servers.is_empty();
        }
        if drop_servers {
            root.remove(SERVERS);
        }
        let delete = created_file && root.is_empty();
        let left = Value::Object(root);
        let fits =
            |candidate: &str| serde_json::from_str::<Value>(candidate).ok().as_ref() == Some(&left);
        // The text setup put in, taken out again, gives the file back byte for byte; else
        // the entry is cut out where it is now.
        let undone = splice
            .filter(|splice| !splice.after.is_empty() && text.matches(&splice.after).count() == 1)
            .map(|splice| text.replacen(&splice.after, &splice.before, 1))
            .filter(|candidate| fits(candidate));
        let new_text = undone.or_else(|| {
            cut_entry(&text, key, drop_servers)
                .map(|edit| edit.apply(&text))
                .filter(|candidate| fits(candidate))
        });
        let Some(new_text) = new_text.filter(|_| !delete).or(delete.then(String::new)) else {
            self.say_stuck(&format!(
                "The entry `{key}` in {} cannot be taken out without changing other parts of the \
                 file, so it is left, and stays in the record. Remove it by hand.",
                file.display()
            ));
            return Ok(Undone::Kept);
        };
        let what = if delete {
            ", and the file, which setup made and which holds nothing else now"
        } else {
            ""
        };
        self.say(&format!(
            "Remove the entry `{key}` from {}{what}.",
            file.display()
        ));
        if !self.confirm("Remove it?") {
            return Ok(Undone::Kept);
        }
        if !self.is_as_shown(file, Some(text.as_bytes()), "removed", "uninstall") {
            return Ok(Undone::Kept);
        }
        if delete {
            fs::remove_file(file)
                .map_err(|error| format!("cannot remove {}: {error}", file.display()))?;
        } else {
            write_atomic(file, new_text.as_bytes())?;
        }
        self.say("Removed.");
        Ok(Undone::Gone)
    }

    fn undo_setting(
        &mut self,
        file: &Path,
        value: &str,
        created_key: bool,
        created_file: bool,
    ) -> Result<Undone, String> {
        let (mut doc, bytes) = match read_settings(file) {
            SettingsFile::Missing => {
                self.say(&format!(
                    "{} is not there anymore. Nothing to do.",
                    file.display()
                ));
                return Ok(Undone::Gone);
            }
            SettingsFile::Refused(why) => {
                self.say_left(&format!(
                    "{} is left as it is, because {why}. Remove \"{value}\" from \
                     allowed_folders by hand if it is still there.",
                    file.display()
                ));
                return Ok(Undone::Gone);
            }
            SettingsFile::Document { doc, bytes } => (doc, bytes),
        };
        if !remove_allowed(&mut doc, value, created_key) {
            self.say(&format!(
                "allowed_folders in {} no longer holds \"{value}\". Nothing to do.",
                file.display()
            ));
            return Ok(Undone::Gone);
        }
        let text = doc.to_string();
        let delete = created_file && text.trim().is_empty();
        let what = if delete {
            ", and the file, which setup made and which holds nothing else now"
        } else {
            ""
        };
        self.say(&format!(
            "Remove \"{value}\" from allowed_folders in {}{what}.",
            file.display()
        ));
        if !self.confirm("Remove it?") {
            return Ok(Undone::Kept);
        }
        if !self.is_as_shown(file, Some(&bytes), "removed", "uninstall") {
            return Ok(Undone::Kept);
        }
        if delete {
            fs::remove_file(file)
                .map_err(|error| format!("cannot remove {}: {error}", file.display()))?;
        } else {
            write_atomic(file, text.as_bytes())?;
        }
        self.say("Removed.");
        Ok(Undone::Gone)
    }

    /// True when nothing is left to do for the binary.
    fn remove_binary(&mut self, binary: &Path) -> Result<bool, String> {
        if let Some(why) = binary_kept(binary) {
            // The manager of its folder removes it, and one that is gone needs nothing.
            if managed_by(binary).is_none() && binary.symlink_metadata().is_ok() {
                self.leave();
            }
            self.say(&format!("The binary {} is left: {why}.", binary.display()));
            return Ok(true);
        }
        self.say(&format!("Remove the binary {}.", binary.display()));
        if !self.confirm("Remove it?") {
            return Ok(false);
        }
        fs::remove_file(binary)
            .map_err(|error| format!("cannot remove {}: {error}", binary.display()))?;
        self.say("Removed.");
        Ok(true)
    }

    fn uninstall_without_record(&mut self) -> Result<(), String> {
        let binary = self.ctx.binary.clone();
        self.say(&format!(
            "No record of an earlier setup in {}, so uninstall removes only what still matches \
             what setup writes for {}, and leaves the rest.\n",
            self.ctx.record_path().display(),
            binary.display()
        ));
        if let Some(claude) = self.ctx.claude() {
            match claude.server(SERVER) {
                Server::There(_) => {
                    self.undo_claude_code(SERVER, None);
                }
                Server::Gone => {}
                Server::Unclear(output) => self.say_left(&format!(
                    "Claude Code: `claude mcp get {SERVER}` failed, so uninstall cannot tell \
                     whether there is a server `{SERVER}`. If there is, remove it with: claude mcp \
                     remove --scope user {SERVER}\nWhat it printed:\n{}",
                    printed(&output)
                )),
            }
            let plugins = claude.run(&["plugin", "list"]);
            if plugins.ok && has_name(&plugins.output, PLUGIN) {
                self.say(&format!(
                    "Claude Code: the plugin {PLUGIN} is left, since no record says setup \
                     installed it. To remove it: claude plugin uninstall {PLUGIN}"
                ));
            }
        }
        for file in [self.ctx.desktop_config(), self.ctx.cursor_config()]
            .into_iter()
            .flatten()
        {
            match read_json(&file) {
                JsonFile::Object { root, .. }
                    if root.get(SERVERS).and_then(|s| s.get(SERVER)).is_some() =>
                {
                    self.undo_json(&file, SERVER, None, (false, false), None)?;
                }
                JsonFile::Refused(why) => self.say_left(&format!(
                    "{} is left as it is, because {why}. If it has an entry `{SERVER}`, remove it \
                     by hand.",
                    file.display()
                )),
                JsonFile::Object { .. } | JsonFile::Missing => {}
            }
        }
        let settings = self.ctx.settings_path();
        if settings.exists() {
            self.say(&format!(
                "{} is left as it is: without the record, uninstall cannot tell which entry of \
                 allowed_folders setup added.",
                settings.display()
            ));
        }
        self.say(&format!(
            "The binary {} is left: no record names it. To remove it: rm {}",
            binary.display(),
            shell_word(&binary.to_string_lossy())
        ));
        Ok(())
    }
}

/// Offers each step and does it on a yes, recording what was done.
pub fn setup(
    ctx: &Context,
    options: &SetupOptions,
    answers: &mut Answers,
    out: &mut dyn Write,
) -> Result<Outcome, String> {
    let record = match load_record(&ctx.record_path())? {
        Some(record) if record.binary != ctx.binary => {
            return Err(format!(
                "the record {} is for the Chaos at {}, and this one is {}. Run `chaos \
                 uninstall` with that one first, or set up from that one",
                ctx.record_path().display(),
                record.binary.display(),
                ctx.binary.display()
            ));
        }
        Some(record) => record,
        None => Record {
            version: RECORD_VERSION,
            binary: ctx.binary.clone(),
            steps: vec![],
            created_folders: vec![],
        },
    };
    let mut session = Session {
        ctx,
        answers,
        out,
        record,
        has_left: false,
        is_stuck: false,
        has_declined: false,
    };
    if session.nobody() {
        session.say(
            "There is no terminal to ask on, and no --yes, so setup only shows what it would \
             offer.\n",
        );
    }
    session.path_notes();
    let mut clients = 0;
    if let Some(claude) = ctx.claude() {
        clients += 1;
        session.claude_code(&claude)?;
    } else if session.has_step(|s| matches!(s, Step::Plugin { .. } | Step::ClaudeCode { .. })) {
        clients += 1;
        session.say_left(
            "Claude Code: `claude` is not on the PATH, so setup cannot look at what it added \
             there before. Run `chaos setup` again where `claude` is found.\n",
        );
    }
    for (name, file) in [
        ("Claude Desktop", ctx.desktop_config()),
        ("Cursor", ctx.cursor_config()),
    ] {
        if let Some(file) = file {
            clients += 1;
            session.json_client(name, &file)?;
        }
    }
    if clients == 0 {
        session.say(
            "No MCP client found: no `claude` on the PATH, and no folder of Claude Desktop or \
             Cursor. Run `chaos setup` again after you install one.\n",
        );
    }
    session.settings(options.code_folder.as_deref())?;
    if session.nobody() {
        session.say(
            "\nNothing changed. Run `chaos setup` in a terminal to be asked, or `chaos setup \
             --yes` to do every step.",
        );
    } else if !session.record.steps.is_empty() {
        let path = ctx.record_path();
        session.say(&format!(
            "\nWhat setup did is recorded in {}. `chaos uninstall` undoes it.",
            path.display()
        ));
    }
    Ok(session.outcome())
}

/// Undoes what the record says setup did, each step on a yes, and removes the binary last.
pub fn uninstall(
    ctx: &Context,
    answers: &mut Answers,
    out: &mut dyn Write,
) -> Result<Outcome, String> {
    let record = load_record(&ctx.record_path())?;
    let mut session = Session {
        ctx,
        answers,
        out,
        record: record.clone().unwrap_or(Record {
            version: RECORD_VERSION,
            binary: ctx.binary.clone(),
            steps: vec![],
            created_folders: vec![],
        }),
        has_left: false,
        is_stuck: false,
        has_declined: false,
    };
    if session.nobody() {
        session.say(
            "There is no terminal to ask on, and no --yes, so uninstall only shows what it \
             would do.\n",
        );
    }
    let Some(record) = record else {
        session.uninstall_without_record()?;
        if session.nobody() {
            session.say("\nNothing changed. Run `chaos uninstall --yes` to do it.");
        }
        return Ok(session.outcome());
    };
    let mut kept = vec![];
    for step in record.steps.iter().rev() {
        if let Undone::Kept = session.undo(step, &record.binary)? {
            kept.push(step.clone());
        }
    }
    kept.reverse();
    let only_marketplace = kept.iter().all(|s| matches!(s, Step::Marketplace { .. }));
    // The binary is what runs the next uninstall, so it stays while there is one to run.
    let binary_done = if only_marketplace {
        session.remove_binary(&record.binary)?
    } else {
        session.say(&format!(
            "The binary {} stays while steps above are still to undo. Run `chaos uninstall` \
             again to finish.",
            record.binary.display()
        ));
        false
    };
    if session.nobody() {
        session.say("\nNothing changed. Run `chaos uninstall --yes` to do it.");
        return Ok(session.outcome());
    }
    let path = ctx.record_path();
    if only_marketplace && binary_done {
        fs::remove_file(&path)
            .map_err(|error| format!("cannot remove {}: {error}", path.display()))?;
        for folder in record.created_folders.iter().rev() {
            // Only an empty folder goes.
            let _ = fs::remove_dir(folder);
        }
        session.say(&format!("\nRemoved the record {}.", path.display()));
    } else if kept != record.steps {
        session.record.steps = kept;
        session.save()?;
        session.say(&format!(
            "\nWhat is still to undo stays in {}.",
            path.display()
        ));
    }
    Ok(session.outcome())
}

#[cfg(test)]
mod tests;
