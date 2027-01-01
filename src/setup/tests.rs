use super::*;
use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;

/// A `claude` that keeps its state in `$HOME/fake-claude` and logs every call there. The
/// plugin is only found once `plugin-published` exists, as after a release. What it prints is from
/// 2.1.358. Like the real one it also knows the servers of the project that it runs in, and the
/// folder of these tests has one.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
s="$HOME/fake-claude"
mkdir -p "$s"
printf '%s\n' "$*" >> "$s/log"
case "$1 $2" in
  "mcp add")
    if [ -f "$s/mcp-chaos" ]; then echo "MCP server chaos already exists in user config" >&2; exit 1; fi
    shift 2; printf '%s\n' "$*" > "$s/mcp-chaos"; echo "Added stdio MCP server chaos" ;;
  "mcp get")
    if [ -f "$s/fail-get" ]; then echo "Error: the user config is locked" >&2; exit 1; fi
    if [ -f "$s/mcp-chaos" ]; then echo "chaos:"; echo "  Command: $(cat "$s/mcp-chaos")"
    elif [ -f .mcp.json ]; then echo "chaos:"; echo "  Scope: Project config"; echo "  Command: /its/own"
    elif [ -f "$s/old-words" ]; then echo "No MCP server found with name: $3" >&2; exit 1
    elif [ -f "$s/new-words" ]; then echo "Nothing is called $3 here." >&2; exit 1
    else echo "No MCP server named \"$3\". Run \`claude mcp add\` to add one." >&2; exit 1; fi ;;
  "mcp remove")
    if [ -f "$s/fail-remove" ]; then echo "cannot write the user config" >&2; exit 1; fi
    rm -f "$s/mcp-chaos"; echo "Removed MCP server chaos" ;;
  "plugin marketplace")
    case "$3" in
      list) cat "$s/marketplaces" 2>/dev/null; true ;;
      add) echo aranea >> "$s/marketplaces"; echo "Successfully added marketplace: aranea" ;;
    esac ;;
  "plugin install")
    if [ -f "$s/plugin-published" ]; then echo "$3" >> "$s/plugins"; echo "Installed $3"
    else echo "Plugin \"chaos\" not found in marketplace \"aranea\"" >&2; exit 1; fi ;;
  "plugin list") cat "$s/plugins" 2>/dev/null; true ;;
  "plugin uninstall")
    grep -vx "$3" "$s/plugins" > "$s/p2"; mv "$s/p2" "$s/plugins"; echo "Uninstalled $3" ;;
esac
"#;

struct Scripted {
    answers: VecDeque<&'static str>,
    asked: Vec<String>,
}

impl Ask for Scripted {
    fn yes(&mut self, question: &str) -> bool {
        self.asked.push(question.to_string());
        let answer = self.answers.pop_front().unwrap_or_else(|| {
            panic!("asked more than the test answers: {question}");
        });
        answer == "y"
    }

    fn line(&mut self, prompt: &str) -> Option<String> {
        self.asked.push(prompt.to_string());
        let answer = self.answers.pop_front().unwrap_or_else(|| {
            panic!("asked more than the test answers: {prompt}");
        });
        Some(answer.to_string())
    }
}

fn scripted(answers: &[&'static str]) -> Scripted {
    Scripted {
        answers: answers.iter().copied().collect(),
        asked: vec![],
    }
}

struct Machine {
    dir: TempDir,
    ctx: Context,
}

impl Machine {
    /// A home with nothing in it, no `claude`, and the binary in `<tmp>/bin`, which is on the
    /// PATH after `<tmp>/fake`, so a bare `chaos` runs this binary.
    fn empty() -> Machine {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(root.join("fake")).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("code")).unwrap();
        let binary = root.join("bin/chaos");
        fs::write(&binary, "the chaos binary\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}:/usr/bin:/bin",
            root.join("fake").display(),
            root.join("bin").display()
        );
        let ctx = Context {
            home: home.clone(),
            config_home: home.join(".config"),
            path: Some(path.into()),
            os: Os::Linux,
            binary,
            cwd: root.clone(),
        };
        Machine { dir, ctx }
    }

    /// With a fake `claude`, Claude Desktop's folder and Cursor's folder.
    fn with_clients() -> Machine {
        let machine = Machine::empty();
        machine.add_claude();
        fs::create_dir_all(machine.ctx.config_home.join("Claude")).unwrap();
        fs::create_dir_all(machine.ctx.home.join(".cursor")).unwrap();
        machine
    }

    fn add_claude(&self) {
        let claude = self.root().join("fake/claude");
        fs::write(&claude, FAKE_CLAUDE).unwrap();
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// Takes the binary's folder off the PATH, so no `chaos` is found there.
    fn without_bin_on_the_path(&mut self) {
        let path = format!("{}:/usr/bin:/bin", self.root().join("fake").display());
        self.ctx.path = Some(path.into());
    }

    /// Puts another `chaos` in `<tmp>/fake`, which comes before the binary's folder.
    fn another_chaos_first(&self) -> PathBuf {
        let other = self.root().join("fake/chaos");
        fs::write(&other, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o755)).unwrap();
        other
    }

    fn code(&self) -> PathBuf {
        self.root().join("code")
    }

    fn claude_log(&self) -> Vec<String> {
        match fs::read_to_string(self.ctx.home.join("fake-claude/log")) {
            Ok(text) => text.lines().map(str::to_string).collect(),
            Err(_) => vec![],
        }
    }

    /// The calls that change something, without the ones that only look.
    fn claude_changes(&self) -> Vec<String> {
        self.claude_log()
            .into_iter()
            .filter(|line| {
                !line.starts_with("mcp get")
                    && !line.starts_with("plugin list")
                    && !line.starts_with("plugin marketplace list")
            })
            .collect()
    }

    fn publish_plugin(&self) {
        fs::create_dir_all(self.ctx.home.join("fake-claude")).unwrap();
        fs::write(self.ctx.home.join("fake-claude/plugin-published"), "").unwrap();
    }

    fn desktop(&self) -> PathBuf {
        self.ctx
            .config_home
            .join("Claude/claude_desktop_config.json")
    }

    fn cursor(&self) -> PathBuf {
        self.ctx.home.join(".cursor/mcp.json")
    }

    fn settings(&self) -> PathBuf {
        self.ctx.config_home.join("chaos/config.toml")
    }

    fn record(&self) -> Option<Record> {
        load_record(&self.ctx.record_path()).unwrap()
    }

    fn setup(&self, answers: &mut Answers, code_folder: Option<PathBuf>) -> String {
        self.setup_ends(answers, code_folder).1
    }

    fn setup_ends(&self, answers: &mut Answers, code_folder: Option<PathBuf>) -> (Outcome, String) {
        let mut out = Vec::new();
        let options = SetupOptions { code_folder };
        let outcome = setup(&self.ctx, &options, answers, &mut out).unwrap();
        (outcome, String::from_utf8(out).unwrap())
    }

    fn uninstall(&self, answers: &mut Answers) -> String {
        self.uninstall_ends(answers).1
    }

    fn uninstall_ends(&self, answers: &mut Answers) -> (Outcome, String) {
        let mut out = Vec::new();
        let outcome = uninstall(&self.ctx, answers, &mut out).unwrap();
        (outcome, String::from_utf8(out).unwrap())
    }
}

fn entry(binary: &Path) -> serde_json::Value {
    serde_json::json!({"args": ["mcp"], "command": binary.to_str().unwrap()})
}

/// Every file below `dir`, with its bytes.
fn tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for item in fs::read_dir(&folder).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                files.push((path.strip_prefix(dir).unwrap().to_path_buf(), b"/".to_vec()));
                stack.push(path);
            } else {
                let bytes = fs::read(&path).unwrap();
                files.push((path.strip_prefix(dir).unwrap().to_path_buf(), bytes));
            }
        }
    }
    files.sort();
    files
}

// Setup

#[test]
fn a_client_that_is_not_there_is_not_offered() {
    let machine = Machine::empty();
    let mut ask = scripted(&[""]);
    let text = machine.setup(&mut Answers::Ask(&mut ask), None);
    // Only the settings step is left, and an empty answer skips it.
    assert_eq!(ask.asked.len(), 1, "{:?}", ask.asked);
    assert!(ask.asked[0].contains("folder"), "{:?}", ask.asked);
    assert!(text.contains("No MCP client found"), "{text}");
    assert!(!text.contains("Claude Desktop:"), "{text}");
    assert!(!text.contains("Cursor:"), "{text}");
    assert!(!text.contains("Claude Code:"), "{text}");
    assert!(machine.record().is_none());
    assert!(!machine.ctx.config_home.exists());
}

#[test]
fn each_client_that_is_there_is_offered() {
    let machine = Machine::with_clients();
    let mut ask = scripted(&["n", "n", "n", "n", ""]);
    let text = machine.setup(&mut Answers::Ask(&mut ask), None);
    assert_eq!(ask.asked.len(), 5, "{:?}", ask.asked);
    assert!(
        text.contains("claude plugin install chaos@aranea"),
        "{text}"
    );
    assert!(
        text.contains("claude mcp add --scope user chaos --"),
        "{text}"
    );
    assert!(text.contains(machine.desktop().to_str().unwrap()), "{text}");
    assert!(text.contains(machine.cursor().to_str().unwrap()), "{text}");
}

#[test]
fn claude_desktop_on_macos_is_found_in_application_support() {
    let mut machine = Machine::empty();
    machine.ctx.os = Os::MacOs;
    let folder = machine.ctx.home.join("Library/Application Support/Claude");
    fs::create_dir_all(&folder).unwrap();
    // The Linux place is not looked at on macOS.
    fs::create_dir_all(machine.ctx.config_home.join("Claude")).unwrap();
    let mut ask = scripted(&["y", ""]);
    machine.setup(&mut Answers::Ask(&mut ask), None);
    assert_eq!(ask.asked.len(), 2, "{:?}", ask.asked);
    let written = fs::read_to_string(folder.join("claude_desktop_config.json")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&written).unwrap();
    assert_eq!(json["mcpServers"]["chaos"], entry(&machine.ctx.binary));
    assert!(!machine.desktop().exists());
}

#[test]
fn a_no_skips_the_step_and_changes_nothing() {
    let machine = Machine::with_clients();
    let before = tree(&machine.ctx.home);
    let mut ask = scripted(&["n", "n", "n", "n", ""]);
    machine.setup(&mut Answers::Ask(&mut ask), None);
    assert_eq!(machine.claude_changes(), Vec::<String>::new());
    // The fake keeps its log in the home; nothing else in it changed.
    let after: Vec<_> = tree(&machine.ctx.home)
        .into_iter()
        .filter(|(path, _)| !path.starts_with("fake-claude"))
        .collect();
    assert_eq!(after, before);
    assert!(machine.record().is_none());
}

#[test]
fn claude_code_without_the_plugin_is_registered_with_the_full_path() {
    let machine = Machine::with_clients();
    let mut ask = scripted(&["n", "y", "n", "n", ""]);
    let text = machine.setup(&mut Answers::Ask(&mut ask), None);
    let binary = machine.ctx.binary.display().to_string();
    assert_eq!(
        machine.claude_changes(),
        [format!("mcp add --scope user chaos -- {binary} mcp")]
    );
    assert!(
        text.contains(&format!(
            "claude mcp add --scope user chaos -- {binary} mcp"
        )),
        "{text}"
    );
    let record = machine.record().unwrap();
    assert_eq!(
        record.steps,
        [Step::ClaudeCode {
            name: "chaos".to_string()
        }]
    );
}

#[test]
fn the_plugin_step_adds_the_marketplace_and_installs_the_plugin() {
    let machine = Machine::with_clients();
    machine.publish_plugin();
    let mut ask = scripted(&["y", "n", "n", ""]);
    let text = machine.setup(&mut Answers::Ask(&mut ask), None);
    assert_eq!(
        machine.claude_changes(),
        [
            "plugin marketplace add AraneaDev/aranea-marketplace",
            "plugin install chaos@aranea"
        ],
        "{text}"
    );
    // The plugin registers the server, so `claude mcp add` is not offered as well.
    assert!(!text.contains("claude mcp add"), "{text}");
    let record = machine.record().unwrap();
    assert_eq!(
        record.steps,
        [
            Step::Marketplace {
                name: "aranea".to_string()
            },
            Step::Plugin {
                id: "chaos@aranea".to_string()
            }
        ]
    );
}

#[test]
fn a_marketplace_that_is_there_is_not_added_again() {
    let machine = Machine::with_clients();
    machine.publish_plugin();
    fs::write(
        machine.ctx.home.join("fake-claude/marketplaces"),
        "Configured marketplaces:\n  ❯ aranea\n    Source: GitHub (AraneaDev/aranea-marketplace)\n",
    )
    .unwrap();
    let mut ask = scripted(&["y", "n", "n", ""]);
    machine.setup(&mut Answers::Ask(&mut ask), None);
    assert_eq!(machine.claude_changes(), ["plugin install chaos@aranea"]);
    let record = machine.record().unwrap();
    assert_eq!(
        record.steps,
        [Step::Plugin {
            id: "chaos@aranea".to_string()
        }]
    );
}

#[test]
fn a_plugin_that_cannot_be_installed_is_reported_and_not_recorded() {
    let machine = Machine::with_clients();
    let mut ask = scripted(&["y", "n", "n", "n", ""]);
    let text = machine.setup(&mut Answers::Ask(&mut ask), None);
    assert!(text.contains("may not be published yet"), "{text}");
    assert!(text.contains("not found in marketplace"), "{text}");
    // The direct registration is offered in its place.
    let failure = text.find("may not be published yet").unwrap();
    assert!(
        text[failure..].contains("claude mcp add --scope user chaos"),
        "{text}"
    );
    let record = machine.record().unwrap();
    assert_eq!(
        record.steps,
        [Step::Marketplace {
            name: "aranea".to_string()
        }]
    );
}

const DESKTOP: &str = r#"{
  "globalShortcut": "Ctrl+Space",
  "mcpServers": {
    "other": {
      "command": "/usr/bin/other",
      "args": [
        "serve",
        "--port",
        "4000"
      ],
      "env": {
        "Z_LAST": "1",
        "A_FIRST": "é"
      }
    }
  },
  "zoom": 1.5
}
"#;

#[test]
fn a_json_entry_is_added_with_every_other_key_kept_and_a_backup() {
    let machine = Machine::with_clients();
    fs::write(machine.desktop(), DESKTOP).unwrap();
    let mut ask = scripted(&["n", "n", "y", "n", ""]);
    machine.setup(&mut Answers::Ask(&mut ask), None);
    let written = fs::read_to_string(machine.desktop()).unwrap();
    let json: serde_json::Value = serde_json::from_str(&written).unwrap();
    assert_eq!(json["mcpServers"]["chaos"], entry(&machine.ctx.binary));
    // The entry goes in after the last server, at its indent; nothing else changes.
    let at = DESKTOP.find("\n    }\n  },").unwrap() + "\n    }".len();
    let inserted = format!(
        ",\n    \"chaos\": {{\n      \"args\": [\n        \"mcp\"\n      ],\n      \"command\": \"{}\"\n    }}",
        machine.ctx.binary.display()
    );
    assert_eq!(
        written,
        format!("{}{inserted}{}", &DESKTOP[..at], &DESKTOP[at..])
    );
    // The other entry is the same text, line for line.
    let other = &DESKTOP[DESKTOP.find("    \"other\"").unwrap()..DESKTOP.find("\n    }").unwrap()];
    assert!(written.contains(other), "{written}");
    assert!(written.contains("\"zoom\": 1.5"), "{written}");
    let backup = machine
        .desktop()
        .with_file_name("claude_desktop_config.json.bak");
    assert_eq!(fs::read_to_string(backup).unwrap(), DESKTOP);
    let record = machine.record().unwrap();
    assert_eq!(
        record.steps,
        [Step::JsonEntry {
            file: machine.desktop(),
            key: "chaos".to_string(),
            value: entry(&machine.ctx.binary),
            created_object: false,
            created_file: false,
            splice: Some(Splice {
                before: String::new(),
                after: inserted,
            }),
        }]
    );
}

#[test]
fn a_backup_never_replaces_a_file_that_is_there() {
    let machine = Machine::with_clients();
    fs::write(machine.cursor(), "{}\n").unwrap();
    let mine = machine.ctx.home.join(".cursor/mcp.json.bak");
    fs::write(&mine, "my own backup").unwrap();
    let mut ask = scripted(&["n", "n", "n", "y", ""]);
    machine.setup(&mut Answers::Ask(&mut ask), None);
    assert_eq!(fs::read_to_string(&mine).unwrap(), "my own backup");
    let second = machine.ctx.home.join(".cursor/mcp.json.bak.2");
    assert_eq!(fs::read_to_string(second).unwrap(), "{}\n");
}

#[test]
fn a_missing_file_is_created_with_only_the_entry() {
    let machine = Machine::with_clients();
    let mut ask = scripted(&["n", "n", "n", "y", ""]);
    machine.setup(&mut Answers::Ask(&mut ask), None);
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(machine.cursor()).unwrap()).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"mcpServers": {"chaos": entry(&machine.ctx.binary)}})
    );
    let record = machine.record().unwrap();
    assert!(matches!(
        &record.steps[..],
        [Step::JsonEntry {
            created_object: true,
            created_file: true,
            ..
        }]
    ));
}

#[test]
fn a_file_with_comments_or_invalid_json_is_not_touched() {
    for text in [
        "{\n  // my servers\n  \"mcpServers\": {}\n}\n",
        "{\n  \"mcpServers\": {},\n}\n",
        "[1, 2]\n",
        "{\"mcpServers\": [1]}\n",
        "",
    ] {
        let machine = Machine::with_clients();
        fs::write(machine.cursor(), text).unwrap();
        let mut ask = scripted(&["n", "n", "n", ""]);
        let out = machine.setup(&mut Answers::Ask(&mut ask), None);
        // Not even asked: there is nothing setup would write.
        assert_eq!(ask.asked.len(), 4, "{text}: {:?}", ask.asked);
        assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), text);
        assert!(!machine.ctx.home.join(".cursor/mcp.json.bak").exists());
        assert!(out.contains("Add this by hand"), "{out}");
        assert!(out.contains("\"chaos\": {"), "{out}");
        assert!(out.contains(machine.ctx.binary.to_str().unwrap()), "{out}");
    }
}

#[test]
fn an_entry_chaos_that_setup_did_not_write_is_left() {
    let machine = Machine::with_clients();
    let theirs = "{\n  \"mcpServers\": {\n    \"chaos\": {\n      \"command\": \"/opt/chaos\"\n    }\n  }\n}\n";
    fs::write(machine.cursor(), theirs).unwrap();
    let mut ask = scripted(&["n", "n", "n", ""]);
    let out = machine.setup(&mut Answers::Ask(&mut ask), None);
    assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), theirs);
    assert!(out.contains("already has an entry `chaos`"), "{out}");
}

#[test]
fn the_settings_step_writes_allowed_folders_and_keeps_the_rest() {
    let machine = Machine::empty();
    let settings = machine.settings();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let before = "# my settings\nallow_project_commands = true   # yes, really\n\nlanguages_off = [\"typescript\"]\n";
    fs::write(&settings, before).unwrap();
    let code = machine.code();
    let mut ask = scripted(&[code.to_str().unwrap().to_string().leak(), "y"]);
    let text = machine.setup(&mut Answers::Ask(&mut ask), None);
    assert!(text.contains(settings.to_str().unwrap()), "{text}");
    let after = fs::read_to_string(&settings).unwrap();
    assert!(after.starts_with(before), "{after}");
    let added = &after[before.len()..];
    assert_eq!(
        added,
        format!("allowed_folders = [\"{}\"]\n", code.display()),
        "{text}"
    );
    let loaded =
        crate::config::load_user_settings_at(&machine.ctx.cwd, &settings, Some(&machine.ctx.home))
            .unwrap();
    assert_eq!(loaded.allowed_folders, std::slice::from_ref(&code));
    assert_eq!(
        fs::read_to_string(settings.with_extension("toml.bak")).unwrap(),
        before
    );
    let record = machine.record().unwrap();
    assert_eq!(
        record.steps,
        [Step::Setting {
            file: settings,
            key: "allowed_folders".to_string(),
            value: code.display().to_string(),
            created_key: true,
            created_file: false,
        }]
    );
}

#[test]
fn the_settings_step_adds_to_an_allowed_folders_list_that_is_there() {
    let machine = Machine::empty();
    let settings = machine.settings();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let other = machine.root().join("other");
    fs::create_dir_all(&other).unwrap();
    let before = format!(
        "allowed_folders = [\n  \"{}\", # the old one\n]\n",
        other.display()
    );
    fs::write(&settings, &before).unwrap();
    let code = machine.code();
    let options = Some(code.clone());
    let mut ask = scripted(&["y"]);
    machine.setup(&mut Answers::Ask(&mut ask), options);
    let after = fs::read_to_string(&settings).unwrap();
    assert!(after.contains("# the old one"), "{after}");
    let loaded =
        crate::config::load_user_settings_at(&machine.ctx.cwd, &settings, Some(&machine.ctx.home))
            .unwrap();
    assert_eq!(loaded.allowed_folders, [other, code]);
}

#[test]
fn the_settings_step_refuses_the_home_folder_and_asks_again() {
    let machine = Machine::empty();
    let home = machine.ctx.home.to_str().unwrap().to_string().leak();
    let mut ask = scripted(&[home, "/", ""]);
    let text = machine.setup(&mut Answers::Ask(&mut ask), None);
    assert!(
        text.contains("your home folder or a folder above it"),
        "{text}"
    );
    assert!(text.contains("it is /"), "{text}");
    assert!(!machine.settings().exists());
    assert!(machine.record().is_none());
}

#[test]
fn a_new_settings_file_and_its_folders_are_created_and_recorded() {
    let machine = Machine::empty();
    let mut ask = scripted(&["y"]);
    machine.setup(&mut Answers::Ask(&mut ask), Some(machine.code()));
    assert_eq!(
        fs::read_to_string(machine.settings()).unwrap(),
        format!("allowed_folders = [\"{}\"]\n", machine.code().display())
    );
    let record = machine.record().unwrap();
    assert_eq!(
        record.created_folders,
        [
            machine.ctx.config_home.clone(),
            machine.ctx.config_home.join("chaos")
        ]
    );
}

#[test]
fn with_yes_and_no_code_folder_the_settings_step_says_how_to_run_it_later() {
    let machine = Machine::empty();
    let text = machine.setup(&mut Answers::All, None);
    assert!(text.contains("chaos setup --code-folder"), "{text}");
    assert!(!machine.settings().exists());
}

#[test]
fn yes_to_all_does_every_step_and_the_record_lists_exactly_that() {
    let machine = Machine::with_clients();
    let text = machine.setup(&mut Answers::All, Some(machine.code()));
    let record = machine.record().unwrap();
    assert_eq!(record.version, 1);
    assert_eq!(record.binary, machine.ctx.binary);
    let kinds: Vec<&str> = record
        .steps
        .iter()
        .map(|step| match step {
            Step::ClaudeCode { .. } => "claude code",
            Step::Marketplace { .. } => "marketplace",
            Step::Plugin { .. } => "plugin",
            Step::JsonEntry { file, .. } if *file == machine.desktop() => "desktop",
            Step::JsonEntry { .. } => "cursor",
            Step::Setting { .. } => "setting",
        })
        .collect();
    // The plugin is not published, so its install fails and Claude Code gets `mcp add`.
    assert_eq!(
        kinds,
        ["marketplace", "claude code", "desktop", "cursor", "setting"],
        "{text}"
    );
}

#[test]
fn without_a_terminal_and_without_yes_nothing_changes() {
    let machine = Machine::with_clients();
    let before = tree(&machine.root());
    let text = machine.setup(&mut Answers::Nobody, Some(machine.code()));
    assert!(text.contains("no terminal"), "{text}");
    assert!(text.contains("Nothing changed"), "{text}");
    assert_eq!(machine.claude_changes(), Vec::<String>::new());
    let after: Vec<_> = tree(&machine.root())
        .into_iter()
        .filter(|(path, _)| !path.starts_with("home/fake-claude"))
        .collect();
    assert_eq!(after, before);
}

#[test]
fn a_rerun_adds_no_second_entry() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, Some(machine.code()));
    let record = machine.record().unwrap();
    let files = [
        fs::read(machine.desktop()).unwrap(),
        fs::read(machine.cursor()).unwrap(),
        fs::read(machine.settings()).unwrap(),
    ];
    let changes = machine.claude_changes();
    let text = machine.setup(&mut Answers::All, Some(machine.code()));
    assert_eq!(machine.record().unwrap(), record, "{text}");
    assert_eq!(
        [
            fs::read(machine.desktop()).unwrap(),
            fs::read(machine.cursor()).unwrap(),
            fs::read(machine.settings()).unwrap(),
        ],
        files
    );
    assert_eq!(machine.claude_changes(), changes);
    assert!(text.contains("already"), "{text}");
}

#[test]
fn a_record_from_a_newer_chaos_or_one_that_cannot_be_read_is_not_overwritten() {
    for (text, why) in [
        (
            "{\"version\": 2, \"binary\": \"/x\", \"steps\": []}",
            "newer",
        ),
        ("{not json", "cannot be read"),
    ] {
        let machine = Machine::with_clients();
        let path = machine.ctx.record_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        let mut out = Vec::new();
        let options = SetupOptions {
            code_folder: Some(machine.code()),
        };
        let error = setup(&machine.ctx, &options, &mut Answers::All, &mut out).unwrap_err();
        assert!(error.contains(why), "{error}");
        assert!(error.contains(path.to_str().unwrap()), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert_eq!(machine.claude_changes(), Vec::<String>::new());
        assert!(!machine.cursor().exists());
    }
}

#[test]
fn a_record_for_another_binary_is_refused() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, None);
    let mut moved = Machine::empty();
    moved.ctx = Context {
        binary: machine.root().join("elsewhere/chaos"),
        ..machine.ctx.clone()
    };
    let mut out = Vec::new();
    let options = SetupOptions { code_folder: None };
    let error = setup(&moved.ctx, &options, &mut Answers::All, &mut out).unwrap_err();
    assert!(error.contains("chaos uninstall"), "{error}");
}

#[test]
fn a_binary_whose_folder_is_not_on_the_path_gets_the_line_to_add() {
    let mut machine = Machine::empty();
    machine.without_bin_on_the_path();
    let text = machine.setup(&mut Answers::All, None);
    let folder = machine.ctx.binary.parent().unwrap().display().to_string();
    assert!(
        text.contains(&format!("export PATH=\"{folder}:$PATH\"")),
        "{text}"
    );
}

#[test]
fn another_chaos_first_on_the_path_is_named() {
    let mut machine = Machine::empty();
    let other = machine.root().join("fake/chaos");
    fs::write(&other, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&other, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}:/usr/bin:/bin",
        machine.root().join("fake").display(),
        machine.root().join("bin").display()
    );
    machine.ctx.path = Some(path.into());
    let text = machine.setup(&mut Answers::All, None);
    assert!(text.contains(other.to_str().unwrap()), "{text}");
    assert!(text.contains("comes first"), "{text}");
}

#[test]
fn the_binary_on_the_path_gets_no_note() {
    let mut machine = Machine::empty();
    let path = format!("{}:/usr/bin:/bin", machine.root().join("bin").display());
    machine.ctx.path = Some(path.into());
    let text = machine.setup(&mut Answers::All, None);
    assert!(!text.contains("export PATH"), "{text}");
}

#[test]
fn another_chaos_first_on_the_path_gets_the_full_path_in_claude_code_not_the_plugin() {
    let machine = Machine::with_clients();
    machine.publish_plugin();
    let other = machine.another_chaos_first();
    let text = machine.setup(&mut Answers::All, None);
    let binary = machine.ctx.binary.display().to_string();
    // Only the direct registration with the full path: no plugin, so no second server.
    let claude_code: Vec<_> = machine.claude_changes().into_iter().take(1).collect();
    assert_eq!(
        claude_code,
        [format!("mcp add --scope user chaos -- {binary} mcp")],
        "{text}"
    );
    assert!(
        !machine
            .claude_changes()
            .iter()
            .any(|line| line.starts_with("plugin")),
        "{text}"
    );
    assert!(text.contains("the Chaos plugin is not offered"), "{text}");
    assert!(
        text.contains(&format!("that is {}, not {binary}", other.display())),
        "{text}"
    );
    assert!(
        !text.contains("so they run this one either way.\n"),
        "{text}"
    );
    assert!(
        text.contains("The Chaos plugin for Claude Code does not"),
        "{text}"
    );
    let record = machine.record().unwrap();
    assert!(record.steps.contains(&Step::ClaudeCode {
        name: "chaos".to_string()
    }));
    assert!(
        !record
            .steps
            .iter()
            .any(|step| matches!(step, Step::Plugin { .. }))
    );
}

#[test]
fn no_chaos_on_the_path_gets_the_full_path_in_claude_code_not_the_plugin() {
    let mut machine = Machine::with_clients();
    machine.publish_plugin();
    machine.without_bin_on_the_path();
    let mut ask = scripted(&["y", "n", "n", ""]);
    let text = machine.setup(&mut Answers::Ask(&mut ask), None);
    assert!(
        !ask.asked.iter().any(|question| question.contains("plugin")),
        "{:?}",
        ask.asked
    );
    let binary = machine.ctx.binary.display().to_string();
    assert_eq!(
        machine.claude_changes(),
        [format!("mcp add --scope user chaos -- {binary} mcp")],
        "{text}"
    );
    assert!(text.contains("there is none on your PATH"), "{text}");
}

#[test]
fn an_installed_plugin_with_another_chaos_first_gets_no_second_server() {
    let machine = Machine::with_clients();
    machine.another_chaos_first();
    fs::create_dir_all(machine.ctx.home.join("fake-claude")).unwrap();
    fs::write(
        machine.ctx.home.join("fake-claude/plugins"),
        "chaos@aranea\n",
    )
    .unwrap();
    let text = machine.setup(&mut Answers::All, None);
    assert!(
        !machine
            .claude_changes()
            .iter()
            .any(|line| line.starts_with("mcp add")),
        "{text}"
    );
    assert!(text.contains("does not register a second server"), "{text}");
    assert!(
        text.contains("claude plugin uninstall chaos@aranea"),
        "{text}"
    );
}

#[test]
fn this_binary_first_on_the_path_keeps_the_plugin_offer() {
    let machine = Machine::with_clients();
    machine.publish_plugin();
    let text = machine.setup(&mut Answers::All, None);
    assert_eq!(
        machine.claude_changes()[..2],
        [
            "plugin marketplace add AraneaDev/aranea-marketplace",
            "plugin install chaos@aranea"
        ],
        "{text}"
    );
    assert!(!text.contains("not offered"), "{text}");
}

// Uninstall

#[test]
fn uninstall_undoes_each_step_and_removes_the_record_and_the_binary() {
    let machine = Machine::with_clients();
    machine.publish_plugin();
    fs::write(machine.desktop(), DESKTOP).unwrap();
    let before = tree(&machine.root());
    machine.setup(&mut Answers::All, Some(machine.code()));
    let text = machine.uninstall(&mut Answers::All);
    assert!(!machine.ctx.binary.exists(), "{text}");
    assert!(!machine.ctx.record_path().exists(), "{text}");
    let changes = machine.claude_changes();
    assert_eq!(
        changes[changes.len() - 1],
        "plugin uninstall chaos@aranea",
        "{changes:?}"
    );
    assert!(
        text.contains("claude plugin marketplace remove aranea"),
        "{text}"
    );
    // Apart from backups, the fake's log and the binary, everything is as it was.
    let after: Vec<_> = tree(&machine.root())
        .into_iter()
        .filter(|(path, _)| !path.starts_with("home/fake-claude"))
        .filter(|(path, _)| !path.to_str().unwrap().contains(".bak"))
        .collect();
    let before: Vec<_> = before
        .into_iter()
        .filter(|(path, _)| !path.starts_with("home/fake-claude"))
        .filter(|(path, _)| *path != Path::new("bin/chaos"))
        .collect();
    assert_eq!(after, before);
}

#[test]
fn uninstall_removes_the_claude_code_entry_it_added() {
    let machine = Machine::with_clients();
    let mut ask = scripted(&["n", "y", "n", "n", ""]);
    machine.setup(&mut Answers::Ask(&mut ask), None);
    let text = machine.uninstall(&mut Answers::All);
    let changes = machine.claude_changes();
    assert_eq!(
        changes.last().map(String::as_str),
        Some("mcp remove --scope user chaos"),
        "{text}"
    );
}

#[test]
fn uninstall_asks_for_each_step_and_keeps_what_was_declined() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, Some(machine.code()));
    let steps = machine.record().unwrap().steps.len();
    let mut ask = scripted(&["n"; 10]);
    let text = machine.uninstall(&mut Answers::Ask(&mut ask));
    assert!(machine.ctx.binary.exists(), "{text}");
    assert_eq!(machine.record().unwrap().steps.len(), steps);
    // The marketplace is not asked about: it is left, with the command to remove it. Nor is
    // the binary, while steps are left that a next uninstall has to run.
    assert_eq!(ask.asked.len(), steps - 1, "{:?}", ask.asked);
}

#[test]
fn an_entry_changed_by_hand_is_left_and_the_answer_says_so() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, Some(machine.code()));
    let changed = "{\n  \"mcpServers\": {\n    \"chaos\": {\n      \"command\": \"/opt/chaos\",\n      \"args\": [\"mcp\"]\n    }\n  }\n}\n";
    fs::write(machine.cursor(), changed).unwrap();
    let settings = machine.settings();
    fs::write(&settings, "allowed_folders = []\n").unwrap();
    let text = machine.uninstall(&mut Answers::All);
    assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), changed);
    assert!(text.contains("changed since setup"), "{text}");
    assert!(text.contains(machine.cursor().to_str().unwrap()), "{text}");
    assert_eq!(
        fs::read_to_string(&settings).unwrap(),
        "allowed_folders = []\n"
    );
    // The Desktop entry was still as written, so it went, with the file setup made.
    assert!(!machine.desktop().exists(), "{text}");
}

#[test]
fn an_entry_in_a_file_that_is_no_longer_valid_json_is_left() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, None);
    let broken = "{ // now with a comment\n}\n";
    fs::write(machine.cursor(), broken).unwrap();
    let text = machine.uninstall(&mut Answers::All);
    assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), broken);
    assert!(text.contains("not valid JSON"), "{text}");
}

/// Whether the record still holds a JSON step for `file`.
fn record_has_json_step(machine: &Machine, file: &Path) -> bool {
    machine.record().is_some_and(|record| {
        record
            .steps
            .iter()
            .any(|step| matches!(step, Step::JsonEntry { file: f, .. } if f == file))
    })
}

#[test]
fn a_client_file_with_comments_keeps_the_step_and_the_binary() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, None);
    let broken = "{ // now with a comment\n  \"mcpServers\": {}\n}\n";
    fs::write(machine.cursor(), broken).unwrap();
    let text = machine.uninstall(&mut Answers::All);
    assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), broken);
    assert!(text.contains("stays in the record"), "{text}");
    assert!(record_has_json_step(&machine, &machine.cursor()), "{text}");
    assert!(machine.ctx.binary.exists(), "{text}");
}

#[test]
fn an_unreadable_client_file_keeps_the_step_and_the_binary() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, None);
    // A folder in the file's place cannot be read as a file.
    fs::remove_file(machine.cursor()).unwrap();
    fs::create_dir(machine.cursor()).unwrap();
    let text = machine.uninstall(&mut Answers::All);
    assert!(text.contains("cannot be read"), "{text}");
    assert!(record_has_json_step(&machine, &machine.cursor()), "{text}");
    assert!(machine.ctx.binary.exists(), "{text}");
}

#[test]
fn an_entry_that_cannot_be_cut_out_keeps_the_step_and_the_binary() {
    let machine = Machine::with_clients();
    // A file that was there, so uninstall does not remove it as its own.
    fs::write(machine.cursor(), "{\"theme\": \"dark\"}\n").unwrap();
    machine.setup(&mut Answers::All, None);
    let entry = serde_json::to_string(&entry(&machine.ctx.binary)).unwrap();
    // The same key twice: taking one out leaves the other, so no cut gives the file back.
    let twice = format!(
        "{{\"theme\": \"dark\", \"mcpServers\": {{\"chaos\": {entry}, \"chaos\": {entry}}}}}\n"
    );
    fs::write(machine.cursor(), &twice).unwrap();
    let text = machine.uninstall(&mut Answers::All);
    assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), twice);
    assert!(text.contains("cannot be taken out"), "{text}");
    assert!(record_has_json_step(&machine, &machine.cursor()), "{text}");
    assert!(machine.ctx.binary.exists(), "{text}");
}

#[test]
fn a_failing_claude_mcp_get_keeps_the_step_and_the_binary_until_a_yes() {
    let machine = Machine::with_clients();
    let mut ask = scripted(&["n", "y", "n", "n", ""]);
    machine.setup(&mut Answers::Ask(&mut ask), None);
    fs::write(machine.ctx.home.join("fake-claude/fail-get"), "").unwrap();
    let mut ask = scripted(&["n"]);
    let text = machine.uninstall(&mut Answers::Ask(&mut ask));
    assert!(
        !machine
            .claude_changes()
            .iter()
            .any(|c| c.starts_with("mcp remove")),
        "{text}"
    );
    assert!(text.contains("cannot tell whether the server"), "{text}");
    assert!(text.contains("the user config is locked"), "{text}");
    let record = machine.record().unwrap();
    assert!(
        record.steps.contains(&Step::ClaudeCode {
            name: "chaos".to_string()
        }),
        "{text}"
    );
    assert!(machine.ctx.binary.exists(), "{text}");

    // It can finish without an answer, and then says what to do by hand.
    let (outcome, text) = machine.uninstall_ends(&mut Answers::All);
    assert_eq!(outcome, Outcome::Left, "{text}");
    let by_hand = "claude mcp remove --scope user chaos";
    assert!(text.contains(by_hand), "{text}");
    assert!(!machine.claude_changes().contains(&by_hand[7..].to_string()));
    assert!(!machine.ctx.binary.exists(), "{text}");
    assert!(!machine.ctx.record_path().exists(), "{text}");
}

/// Whoever has the server with the full path can still add the plugin for its skill.
#[test]
fn a_plugin_added_by_hand_beside_a_server_that_is_right_needs_nothing() {
    let machine = Machine::with_clients();
    machine.another_chaos_first();
    machine.setup(&mut Answers::All, None);
    fs::write(
        machine.ctx.home.join("fake-claude/plugins"),
        "chaos@aranea\n",
    )
    .unwrap();
    let (outcome, text) = machine.setup_ends(&mut Answers::All, None);
    assert_eq!(outcome, Outcome::Done, "{text}");
    assert!(text.contains("it runs this binary"), "{text}");
}

#[test]
fn without_claude_on_the_path_setup_and_a_yes_to_uninstall_say_what_is_left() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, None);
    fs::remove_file(machine.root().join("fake/claude")).unwrap();
    let (outcome, text) = machine.setup_ends(&mut Answers::All, None);
    assert_eq!(outcome, Outcome::Left, "{text}");
    assert!(text.contains("`claude` is not on the PATH"), "{text}");
    for (answer, expected) in [("n", Outcome::Done), ("y", Outcome::Left)] {
        let mut ask = scripted(&[answer, answer]);
        let (outcome, text) = machine.uninstall_ends(&mut Answers::Ask(&mut ask));
        assert_eq!(outcome, expected, "{answer}: {text}");
        assert!(machine.ctx.binary.exists(), "{text}");
    }
}

#[test]
fn a_claude_code_server_that_is_not_found_is_done() {
    // As claude says it now, as it did once, and as it has never said it.
    for words in ["real-words", "old-words", "new-words"] {
        let machine = Machine::with_clients();
        let state = machine.ctx.home.join("fake-claude");
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join(words), "").unwrap();
        // Without a record and without a server there is nothing to say about it.
        let (outcome, text) = machine.uninstall_ends(&mut Answers::All);
        assert_eq!(outcome, Outcome::Done, "{words}: {text}");
        assert!(!text.contains("mcp get"), "{words}: {text}");

        machine.setup(&mut Answers::All, None);
        fs::remove_file(state.join("mcp-chaos")).unwrap();
        let (outcome, text) = machine.setup_ends(&mut Answers::All, None);
        assert_eq!(outcome, Outcome::Done, "{words}: {text}");
        assert!(state.join("mcp-chaos").exists(), "{words}: {text}");

        fs::remove_file(state.join("mcp-chaos")).unwrap();
        let (outcome, text) = machine.uninstall_ends(&mut Answers::All);
        assert_eq!(outcome, Outcome::Done, "{words}: {text}");
        assert!(text.contains("has no server `chaos` anymore"), "{text}");
        assert!(!machine.ctx.binary.exists(), "{words}: {text}");
    }
}

#[test]
fn removing_an_entry_keeps_an_mcp_servers_object_that_was_there() {
    let machine = Machine::with_clients();
    fs::write(machine.cursor(), "{\n  \"mcpServers\": {}\n}\n").unwrap();
    machine.setup(&mut Answers::All, None);
    machine.uninstall(&mut Answers::All);
    assert_eq!(
        fs::read_to_string(machine.cursor()).unwrap(),
        "{\n  \"mcpServers\": {}\n}\n"
    );
}

#[test]
fn a_file_setup_made_stays_when_something_else_was_added_since() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, None);
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(machine.cursor()).unwrap()).unwrap();
    json["mcpServers"]["mine"] = serde_json::json!({"command": "/x"});
    fs::write(
        machine.cursor(),
        serde_json::to_string_pretty(&json).unwrap(),
    )
    .unwrap();
    machine.uninstall(&mut Answers::All);
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(machine.cursor()).unwrap()).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"mcpServers": {"mine": {"command": "/x"}}})
    );
}

#[test]
fn without_a_record_only_what_matches_what_setup_writes_is_removed() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, Some(machine.code()));
    fs::remove_file(machine.ctx.record_path()).unwrap();
    // Cursor's entry was changed since; Desktop's is still what setup writes.
    fs::write(
        machine.cursor(),
        "{\"mcpServers\": {\"chaos\": {\"command\": \"/opt/chaos\", \"args\": [\"mcp\"]}}}\n",
    )
    .unwrap();
    let settings = fs::read_to_string(machine.settings()).unwrap();
    let text = machine.uninstall(&mut Answers::All);
    assert!(text.contains("No record"), "{text}");
    let desktop: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(machine.desktop()).unwrap()).unwrap();
    assert_eq!(desktop, serde_json::json!({"mcpServers": {}}));
    assert!(
        fs::read_to_string(machine.cursor())
            .unwrap()
            .contains("/opt/chaos")
    );
    assert_eq!(fs::read_to_string(machine.settings()).unwrap(), settings);
    assert!(machine.ctx.binary.exists(), "{text}");
    assert_eq!(
        machine.claude_changes().last().map(String::as_str),
        Some("mcp remove --scope user chaos")
    );
    for left in [
        "left",
        machine.settings().to_str().unwrap(),
        machine.ctx.binary.to_str().unwrap(),
    ] {
        assert!(text.contains(left), "{left}: {text}");
    }
}

#[test]
fn a_claude_code_entry_for_another_binary_is_left() {
    let machine = Machine::with_clients();
    let mut ask = scripted(&["n", "y", "n", "n", ""]);
    machine.setup(&mut Answers::Ask(&mut ask), None);
    fs::write(
        machine.ctx.home.join("fake-claude/mcp-chaos"),
        "--scope user chaos -- /opt/chaos mcp\n",
    )
    .unwrap();
    let text = machine.uninstall(&mut Answers::All);
    assert!(
        !machine
            .claude_changes()
            .iter()
            .any(|c| c.starts_with("mcp remove"))
    );
    assert!(text.contains("changed since setup"), "{text}");
}

#[test]
fn a_binary_that_is_no_longer_the_recorded_file_is_left() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, None);
    let binary = &machine.ctx.binary;
    fs::remove_file(binary).unwrap();
    std::os::unix::fs::symlink("/bin/sh", binary).unwrap();
    let text = machine.uninstall(&mut Answers::All);
    assert!(binary.symlink_metadata().is_ok(), "{text}");
    assert!(text.contains(binary.to_str().unwrap()), "{text}");
}

#[test]
fn a_binary_in_a_package_manager_folder_is_never_removed() {
    let why = binary_kept(Path::new("/usr/bin/chaos")).unwrap();
    assert!(why.contains("the system package manager"), "{why}");
    let why = binary_kept(Path::new("/opt/homebrew/bin/chaos")).unwrap();
    assert!(why.contains("Homebrew"), "{why}");
}

#[test]
fn a_path_counts_only_as_a_whole_word_in_what_claude_prints() {
    let path = Path::new("/x/bin/chaos");
    assert!(mentions_path(
        "chaos:\n  Command: /x/bin/chaos\n  Args: mcp",
        path
    ));
    assert!(mentions_path("/x/bin/chaos mcp", path));
    assert!(!mentions_path("  Command: /x/bin/chaos2\n", path));
    assert!(!mentions_path("  Command: /y/x/bin/chaos\n", path));
}

#[test]
fn an_entry_added_again_after_it_was_removed_by_hand_is_recorded_once() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, None);
    fs::write(machine.cursor(), "{\n  \"mcpServers\": {}\n}\n").unwrap();
    machine.setup(&mut Answers::All, None);
    let record = machine.record().unwrap();
    let cursor: Vec<&Step> = record
        .steps
        .iter()
        .filter(|s| matches!(s, Step::JsonEntry { file, .. } if *file == machine.cursor()))
        .collect();
    assert!(
        matches!(
            cursor[..],
            [Step::JsonEntry {
                created_file: true,
                created_object: true,
                ..
            }]
        ),
        "{cursor:?}"
    );
}

/// Values serde_json would write back differently: a float with a trailing zero, an escape,
/// an integer beyond 64 bits, odd spacing and a key given twice.
const ODD: &str = "{ \"x\" : 1.10,\t\"y\":\"\\u00e9\",\n \"big\": 123456789012345678901234567890 ,\n\n   \"mcpServers\" :{\n      \"other\":{\"command\":\"/o\"}\n   } , \"x\": 2.50e0 }";

#[test]
fn an_entry_is_spliced_in_and_out_leaving_every_other_byte() {
    let machine = Machine::with_clients();
    fs::write(machine.cursor(), ODD).unwrap();
    machine.setup(&mut Answers::All, None);
    let written = fs::read_to_string(machine.cursor()).unwrap();
    let json: serde_json::Value = serde_json::from_str(&written).unwrap();
    assert_eq!(json["mcpServers"]["chaos"], entry(&machine.ctx.binary));
    // Taking out what was added gives the file back.
    let start = written.find(",\n      \"chaos\"").unwrap();
    let end = start + written[start..].find("\n      }").unwrap() + "\n      }".len();
    assert_eq!(format!("{}{}", &written[..start], &written[end..]), ODD);
    machine.uninstall(&mut Answers::All);
    assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), ODD);
}

#[test]
fn an_entry_moved_by_hand_is_still_cut_out_alone() {
    let machine = Machine::with_clients();
    fs::write(machine.cursor(), ODD).unwrap();
    machine.setup(&mut Answers::All, None);
    // Someone moves the entry to the front and adds a server after setup.
    let entry_text = serde_json::to_string(&entry(&machine.ctx.binary)).unwrap();
    let moved = format!(
        "{{\"mcpServers\": {{\"chaos\": {entry_text}, \"other\": {{\"command\": \"/o\"}}, \"new\": 1}}, \"y\": \"\\u00e9\"}}\n"
    );
    fs::write(machine.cursor(), &moved).unwrap();
    machine.uninstall(&mut Answers::All);
    assert_eq!(
        fs::read_to_string(machine.cursor()).unwrap(),
        "{\"mcpServers\": {\"other\": {\"command\": \"/o\"}, \"new\": 1}, \"y\": \"\\u00e9\"}\n"
    );
}

#[test]
fn a_one_line_file_gets_the_entry_on_the_same_line() {
    let machine = Machine::with_clients();
    let text = "{\"mcpServers\": {\"a\": {\"command\": \"/a\"}}, \"x\": 1}\n";
    fs::write(machine.cursor(), text).unwrap();
    machine.setup(&mut Answers::All, None);
    let entry_text = serde_json::to_string(&entry(&machine.ctx.binary)).unwrap();
    assert_eq!(
        fs::read_to_string(machine.cursor()).unwrap(),
        format!(
            "{{\"mcpServers\": {{\"a\": {{\"command\": \"/a\"}}, \"chaos\": {entry_text}}}, \"x\": 1}}\n"
        )
    );
    machine.uninstall(&mut Answers::All);
    assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), text);
}

#[test]
fn a_missing_mcp_servers_is_added_at_the_end_and_taken_out_again() {
    let machine = Machine::with_clients();
    let text = "{\n\t\"theme\": \"dark\"\n}\n";
    fs::write(machine.cursor(), text).unwrap();
    machine.setup(&mut Answers::All, None);
    let written = fs::read_to_string(machine.cursor()).unwrap();
    assert!(
        written.starts_with(
            "{\n\t\"theme\": \"dark\",\n\t\"mcpServers\": {\n\t\t\"chaos\": {\n\t\t\t\"args\""
        ),
        "{written}"
    );
    machine.uninstall(&mut Answers::All);
    assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), text);
}

#[test]
fn the_test_machines_find_only_the_fake_claude() {
    let machine = Machine::empty();
    assert_eq!(find_program(machine.ctx.path.as_deref(), "claude"), None);
    let machine = Machine::with_clients();
    assert_eq!(
        find_program(machine.ctx.path.as_deref(), "claude"),
        Some(machine.root().join("fake/claude"))
    );
}

#[test]
fn a_configuration_that_is_a_link_stays_a_link() {
    let machine = Machine::with_clients();
    let dotfiles = machine.root().join("dotfiles");
    fs::create_dir_all(&dotfiles).unwrap();
    fs::write(dotfiles.join("mcp.json"), "{\n  \"mcpServers\": {}\n}\n").unwrap();
    std::os::unix::fs::symlink(dotfiles.join("mcp.json"), machine.cursor()).unwrap();
    machine.setup(&mut Answers::All, None);
    assert!(
        machine
            .cursor()
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dotfiles.join("mcp.json")).unwrap()).unwrap();
    assert_eq!(json["mcpServers"]["chaos"], entry(&machine.ctx.binary));
    machine.uninstall(&mut Answers::All);
    assert!(
        machine
            .cursor()
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(dotfiles.join("mcp.json")).unwrap(),
        "{\n  \"mcpServers\": {}\n}\n"
    );
}

#[test]
fn a_step_whose_command_fails_keeps_the_binary_and_its_record() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, Some(machine.code()));
    fs::write(machine.ctx.home.join("fake-claude/fail-remove"), "").unwrap();
    let text = machine.uninstall(&mut Answers::All);
    assert!(text.contains("cannot write the user config"), "{text}");
    assert!(machine.ctx.binary.exists(), "{text}");
    let record = machine.record().unwrap();
    assert!(
        record.steps.contains(&Step::ClaudeCode {
            name: "chaos".to_string()
        }),
        "{record:?}"
    );
    // The rest was undone.
    assert!(!machine.cursor().exists(), "{text}");
    assert!(text.contains("chaos uninstall"), "{text}");
    // A next run, once the command works, finishes the job.
    fs::remove_file(machine.ctx.home.join("fake-claude/fail-remove")).unwrap();
    let text = machine.uninstall(&mut Answers::All);
    assert!(!machine.ctx.binary.exists(), "{text}");
    assert!(machine.record().is_none(), "{text}");
}

#[test]
fn a_declined_step_keeps_the_binary() {
    let machine = Machine::with_clients();
    let mut ask = scripted(&["n", "n", "n", "y", ""]);
    machine.setup(&mut Answers::Ask(&mut ask), None);
    // No to the Cursor entry; there is no binary question while a step is left.
    let mut ask = scripted(&["n"]);
    let text = machine.uninstall(&mut Answers::Ask(&mut ask));
    assert!(machine.ctx.binary.exists(), "{text}");
    assert_eq!(machine.record().unwrap().steps.len(), 1);
}

#[test]
fn without_claude_on_the_path_its_steps_stay_in_the_record() {
    for published in [false, true] {
        let machine = Machine::with_clients();
        if published {
            machine.publish_plugin();
        }
        machine.setup(&mut Answers::All, None);
        let before = machine.record().unwrap();
        fs::remove_file(machine.root().join("fake/claude")).unwrap();
        let text = machine.uninstall(&mut Answers::All);
        assert!(text.contains("`claude` is not on the PATH"), "{text}");
        let after = machine.record().unwrap();
        let claude_steps = |record: &Record| -> Vec<Step> {
            record
                .steps
                .iter()
                .filter(|s| !matches!(s, Step::JsonEntry { .. }))
                .cloned()
                .collect()
        };
        assert_eq!(claude_steps(&after), claude_steps(&before), "{text}");
        assert!(machine.ctx.binary.exists(), "{text}");
    }
}

// Another program writes while a question is open

/// Says yes to everything. While `question` is open, `file` gets `text`, or goes.
struct Meanwhile {
    question: &'static str,
    file: PathBuf,
    text: Option<&'static str>,
    folder: String,
}

impl Ask for Meanwhile {
    fn yes(&mut self, question: &str) -> bool {
        if question.starts_with(self.question) {
            match self.text {
                Some(text) => fs::write(&self.file, text).unwrap(),
                None => fs::remove_file(&self.file).unwrap(),
            }
        }
        true
    }

    fn line(&mut self, _: &str) -> Option<String> {
        Some(self.folder.clone())
    }
}

/// A home with only Cursor in it.
fn only_cursor() -> Machine {
    let machine = Machine::empty();
    fs::create_dir_all(machine.ctx.home.join(".cursor")).unwrap();
    machine
}

fn meanwhile(question: &'static str, file: PathBuf, text: Option<&'static str>) -> Meanwhile {
    Meanwhile {
        question,
        file,
        text,
        folder: String::new(),
    }
}

const ANOTHER_SERVER: &str = r#"{"mcpServers": {"new": {"command": "new"}}}"#;

#[test]
fn a_client_file_that_changed_while_setup_asked_is_left_as_it_is() {
    for before in [Some(r#"{"mcpServers": {}}"#), None] {
        let machine = only_cursor();
        if let Some(text) = before {
            fs::write(machine.cursor(), text).unwrap();
        }
        let mut ask = meanwhile("Add it?", machine.cursor(), Some(ANOTHER_SERVER));
        let text = machine.setup(&mut Answers::Ask(&mut ask), None);
        assert_eq!(
            fs::read_to_string(machine.cursor()).unwrap(),
            ANOTHER_SERVER
        );
        assert!(text.contains("has changed while"), "{text}");
        assert!(text.contains("nothing was written"), "{text}");
        assert!(!text.contains("Added."), "{text}");
        assert!(!backup_path(&machine.cursor()).exists());
        assert!(machine.record().is_none());
        // Asked again, it is about the file as it is now.
        machine.setup(&mut Answers::All, None);
        let now = fs::read_to_string(machine.cursor()).unwrap();
        assert!(
            now.contains("\"new\"") && now.contains("\"chaos\""),
            "{now}"
        );
    }
}

#[test]
fn a_client_file_that_went_while_setup_asked_is_not_made_again() {
    let machine = only_cursor();
    fs::write(machine.cursor(), "{}").unwrap();
    let mut ask = meanwhile("Add it?", machine.cursor(), None);
    let text = machine.setup(&mut Answers::Ask(&mut ask), None);
    assert!(text.contains("nothing was written"), "{text}");
    assert!(!machine.cursor().exists());
}

#[test]
fn settings_that_changed_while_setup_asked_are_left_as_they_are() {
    let theirs = "node = \"/opt/node\"\n";
    for before in [Some("php = \"/opt/php\"\n"), None] {
        let machine = Machine::empty();
        fs::create_dir_all(machine.settings().parent().unwrap()).unwrap();
        if let Some(text) = before {
            fs::write(machine.settings(), text).unwrap();
        }
        let mut ask = meanwhile("Add it?", machine.settings(), Some(theirs));
        ask.folder = machine.code().display().to_string();
        let text = machine.setup(&mut Answers::Ask(&mut ask), None);
        assert_eq!(fs::read_to_string(machine.settings()).unwrap(), theirs);
        assert!(text.contains("nothing was written"), "{text}");
        assert!(!backup_path(&machine.settings()).exists());
        assert!(machine.record().is_none());
    }
}

#[test]
fn files_that_changed_while_uninstall_asked_are_left_and_stay_in_the_record() {
    // Setup made each file, so uninstall would delete it.
    let machine = only_cursor();
    machine.setup(&mut Answers::All, None);
    let written = fs::read_to_string(machine.cursor()).unwrap();
    let changed = written.replacen('{', "{\"theirs\": 1, ", 1);
    let changed: &'static str = changed.leak();
    let mut ask = meanwhile("Remove it?", machine.cursor(), Some(changed));
    let text = machine.uninstall(&mut Answers::Ask(&mut ask));
    assert!(text.contains("nothing was removed"), "{text}");
    assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), changed);
    assert_eq!(machine.record().unwrap().steps.len(), 1);

    let machine = Machine::empty();
    machine.setup(&mut Answers::All, Some(machine.code()));
    let written = fs::read_to_string(machine.settings()).unwrap();
    let changed: &'static str = format!("{written}node = \"/opt/node\"\n").leak();
    let mut ask = meanwhile("Remove it?", machine.settings(), Some(changed));
    let text = machine.uninstall(&mut Answers::Ask(&mut ask));
    assert!(text.contains("nothing was removed"), "{text}");
    assert_eq!(fs::read_to_string(machine.settings()).unwrap(), changed);
    assert_eq!(machine.record().unwrap().steps.len(), 1);
}

// How it ended

#[test]
fn a_no_is_not_something_that_was_left() {
    let machine = Machine::with_clients();
    let mut ask = scripted(&["n", "n", "n", "n", ""]);
    let (outcome, text) = machine.setup_ends(&mut Answers::Ask(&mut ask), None);
    assert_eq!(outcome, Outcome::Done, "{text}");
    machine.setup(&mut Answers::All, None);
    let mut ask = scripted(&["n", "n", "n"]);
    let (outcome, text) = machine.uninstall_ends(&mut Answers::Ask(&mut ask));
    assert_eq!(outcome, Outcome::Done, "{text}");
}

#[test]
fn a_plugin_that_fails_counts_only_without_the_registration_in_its_place() {
    for (register, expected) in [("y", Outcome::Done), ("n", Outcome::Left)] {
        let machine = Machine::with_clients();
        let mut ask = scripted(&["y", register, "n", "n", ""]);
        let (outcome, text) = machine.setup_ends(&mut Answers::Ask(&mut ask), None);
        assert_eq!(outcome, expected, "{register}: {text}");
    }
}

#[test]
fn a_server_of_claude_code_that_was_there_counts_when_it_runs_something_else() {
    let machine = Machine::with_clients();
    let state = machine.ctx.home.join("fake-claude");
    fs::create_dir_all(&state).unwrap();
    let ours = format!("{} mcp", machine.ctx.binary.display());
    for (runs, expected) in [(ours.as_str(), Outcome::Done), ("/my/own", Outcome::Left)] {
        fs::write(state.join("mcp-chaos"), format!("chaos -- {runs}\n")).unwrap();
        let (outcome, text) = machine.setup_ends(&mut Answers::All, None);
        assert_eq!(outcome, expected, "{text}");
    }
}

#[test]
fn settings_that_cannot_be_read_count_only_when_a_folder_was_asked_for() {
    let machine = only_cursor();
    let settings = machine.ctx.settings_path();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, "not toml").unwrap();
    for (folder, expected) in [(None, Outcome::Done), (Some(machine.code()), Outcome::Left)] {
        let (outcome, text) = machine.setup_ends(&mut Answers::All, folder);
        assert_eq!(outcome, expected, "{text}");
        assert!(text.contains("is left as it is, because"), "{text}");
    }
}

#[test]
fn a_change_while_the_question_is_open_is_something_that_was_left() {
    let machine = only_cursor();
    let mut ask = meanwhile("Add it?", machine.cursor(), Some("{}"));
    let (outcome, text) = machine.setup_ends(&mut Answers::Ask(&mut ask), None);
    assert_eq!(outcome, Outcome::Left, "{text}");
    machine.setup(&mut Answers::All, None);
    let mut ask = meanwhile("Remove it?", machine.cursor(), Some("{\"a\": 1}"));
    let (outcome, text) = machine.uninstall_ends(&mut Answers::Ask(&mut ask));
    assert_eq!(outcome, Outcome::Left, "{text}");
}

#[test]
fn what_uninstall_cannot_undo_is_something_that_was_left() {
    let setup = || {
        let machine = Machine::with_clients();
        machine.setup(&mut Answers::All, None);
        machine
    };
    let ends = |machine: &Machine, expected| {
        let (outcome, text) = machine.uninstall_ends(&mut Answers::All);
        assert_eq!(outcome, expected, "{text}");
    };
    // Setup has added the marketplace, which uninstall leaves each time.
    ends(&setup(), Outcome::Done);
    let machine = setup();
    fs::write(machine.ctx.home.join("fake-claude/fail-remove"), "").unwrap();
    ends(&machine, Outcome::Left);
    let machine = setup();
    fs::remove_file(machine.root().join("fake/claude")).unwrap();
    ends(&machine, Outcome::Left);
    let machine = setup();
    fs::remove_file(&machine.ctx.binary).unwrap();
    ends(&machine, Outcome::Done);
    let machine = setup();
    fs::remove_file(&machine.ctx.binary).unwrap();
    std::os::unix::fs::symlink("/bin/sh", &machine.ctx.binary).unwrap();
    ends(&machine, Outcome::Left);
}

/// Setup that looked only at its record would say that there is nothing to do.
#[test]
fn a_server_of_the_record_that_is_gone_or_changed_is_noticed() {
    for published in [false, true] {
        let machine = Machine::with_clients();
        if published {
            machine.publish_plugin();
        }
        let state = |name: &str| machine.ctx.home.join("fake-claude").join(name);
        machine.setup(&mut Answers::All, None);
        let record = machine.record().unwrap();
        let before = machine.claude_changes().len();
        let (outcome, text) = machine.setup_ends(&mut Answers::All, None);
        assert_eq!(outcome, Outcome::Done, "{text}");
        assert_eq!(machine.claude_changes().len(), before, "{text}");

        // Gone: it comes back, and the record has it once.
        let there = state(if published { "plugins" } else { "mcp-chaos" });
        let was = fs::read(&there).unwrap();
        fs::remove_file(&there).unwrap();
        let (outcome, text) = machine.setup_ends(&mut Answers::All, None);
        assert_eq!(outcome, Outcome::Done, "{text}");
        assert_eq!(fs::read(&there).unwrap(), was, "{text}");
        let mut steps = machine.record().unwrap().steps;
        assert_eq!(steps.len(), record.steps.len(), "{text}");
        steps.retain(|step| !record.steps.contains(step));
        assert_eq!(steps, [], "{text}");

        // It runs something else.
        if published {
            machine.another_chaos_first();
        } else {
            fs::write(&there, "chaos -- /my/own mcp\n").unwrap();
        }
        let before = machine.claude_changes().len();
        let (outcome, text) = machine.setup_ends(&mut Answers::All, None);
        assert_eq!(outcome, Outcome::Left, "{text}");
        assert!(!text.contains("that setup did not add"), "{text}");
        assert_eq!(machine.claude_changes().len(), before, "{text}");
    }
}

#[test]
fn a_recorded_server_that_claude_does_not_tell_about_is_left() {
    let machine = Machine::with_clients();
    machine.setup(&mut Answers::All, None);
    fs::write(machine.ctx.home.join("fake-claude/fail-get"), "").unwrap();
    let before = machine.claude_changes().len();
    let (outcome, text) = machine.setup_ends(&mut Answers::All, None);
    assert_eq!(outcome, Outcome::Left, "{text}");
    assert!(text.contains("the user config is locked"), "{text}");
    assert_eq!(machine.claude_changes().len(), before, "{text}");
}

#[test]
fn without_a_record_uninstall_names_what_it_cannot_read() {
    let machine = only_cursor();
    let entry = new_file_text(SERVER, &entry_value(&machine.ctx.binary));
    let text = format!("// mine\n{entry}");
    fs::write(machine.cursor(), &text).unwrap();
    let (outcome, said) = machine.uninstall_ends(&mut Answers::All);
    assert_eq!(outcome, Outcome::Left, "{said}");
    assert!(said.contains(machine.cursor().to_str().unwrap()), "{said}");
    assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), text);

    let machine = Machine::empty();
    machine.add_claude();
    let (outcome, said) = machine.uninstall_ends(&mut Answers::All);
    assert_eq!(outcome, Outcome::Done, "{said}");
    fs::create_dir_all(machine.ctx.home.join("fake-claude")).unwrap();
    fs::write(machine.ctx.home.join("fake-claude/fail-get"), "").unwrap();
    let (outcome, said) = machine.uninstall_ends(&mut Answers::All);
    assert_eq!(outcome, Outcome::Left, "{said}");
    assert!(said.contains("the user config is locked"), "{said}");
}

#[test]
fn on_a_terminal_only_a_yes_or_a_given_folder_asks_for_something() {
    let own = r#"{"mcpServers": {"chaos": {"command": "/my/own"}}}"#;
    let machine = Machine::with_clients();
    fs::write(machine.desktop(), own).unwrap();
    fs::write(machine.cursor(), "{ // mine\n}").unwrap();
    fs::create_dir_all(machine.ctx.home.join("fake-claude")).unwrap();
    fs::write(machine.ctx.home.join("fake-claude/mcp-chaos"), "/my/own\n").unwrap();
    fs::create_dir_all(machine.settings().parent().unwrap()).unwrap();
    fs::write(machine.settings(), "not toml").unwrap();
    for (folder, expected) in [(None, Outcome::Done), (Some(machine.code()), Outcome::Left)] {
        let mut ask = scripted(&[]);
        let (outcome, text) = machine.setup_ends(&mut Answers::Ask(&mut ask), folder);
        assert_eq!(outcome, expected, "{text}");
        assert!(text.contains("that runs something else"), "{text}");
        assert!(text.contains("is left as it is, because"), "{text}");
    }
    let (outcome, text) = machine.setup_ends(&mut Answers::All, None);
    assert_eq!(outcome, Outcome::Left, "{text}");

    let machine = only_cursor();
    machine.setup(&mut Answers::All, None);
    fs::write(machine.cursor(), own).unwrap();
    let mut ask = scripted(&["n"]);
    let (outcome, text) = machine.uninstall_ends(&mut Answers::Ask(&mut ask));
    assert_eq!(outcome, Outcome::Done, "{text}");
    assert!(text.contains("was changed since setup"), "{text}");
}
