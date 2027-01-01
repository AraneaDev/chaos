//! `chaos setup` and `chaos uninstall` as a user runs them, on a copy of the binary in a
//! temporary home with a fake `claude`. No test sees the real home, `~/.claude` or `claude`:
//! the environment is cleared and `PATH` holds only the fake and the system folders.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A `claude` that keeps its state in `$HOME/fake-claude` and logs every call there.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
s="$HOME/fake-claude"
mkdir -p "$s"
printf '%s\n' "$*" >> "$s/log"
case "$1 $2" in
  "mcp add")
    if [ -f "$s/mcp-chaos" ]; then echo "MCP server chaos already exists in user config" >&2; exit 1; fi
    shift 2; printf '%s\n' "$*" > "$s/mcp-chaos"; echo "Added stdio MCP server chaos" ;;
  "mcp get")
    if [ -f "$s/mcp-chaos" ]; then echo "chaos:"; echo "  Command: $(cat "$s/mcp-chaos")"
    else echo "No MCP server named \"$3\". Run \`claude mcp add\` to add one." >&2; exit 1; fi ;;
  "mcp remove") rm -f "$s/mcp-chaos"; echo "Removed MCP server chaos" ;;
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

/// Where Claude Desktop keeps its configuration on this system, in the home folder.
const DESKTOP_FOLDER: &str = if cfg!(target_os = "macos") {
    "Library/Application Support/Claude"
} else {
    ".config/Claude"
};

const DESKTOP: &str = r#"{
  "mcpServers": {
    "other": {
      "command": "/usr/bin/other",
      "args": [
        "serve"
      ]
    }
  },
  "theme": "dark"
}
"#;

struct Machine {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Machine {
    /// A home with Claude Desktop, Cursor and a fake `claude`, and a copy of the binary.
    fn new() -> Machine {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in [".config", ".cursor", DESKTOP_FOLDER] {
            fs::create_dir_all(root.join("home").join(folder)).unwrap();
        }
        for folder in ["fake", "bin", "code"] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        let claude = root.join("fake/claude");
        fs::write(&claude, FAKE_CLAUDE).unwrap();
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
        // A copy, since uninstall removes the binary it runs as.
        fs::copy(env!("CARGO_BIN_EXE_chaos"), root.join("bin/chaos")).unwrap();
        Machine { _dir: dir, root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn binary(&self) -> PathBuf {
        self.root.join("bin/chaos")
    }

    fn env(&self, command: &mut Command) {
        command
            .env_clear()
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.home().join(".config"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("fake").display()),
            )
            .current_dir(self.root.join("code"))
            .stdin(Stdio::null());
    }

    fn run_as(&self, binary: &Path, args: &[&str]) -> (i32, String) {
        let mut command = Command::new(binary);
        command.args(args);
        self.env(&mut command);
        // Another test that writes its fake while this one starts gives "text file busy".
        let mut tries = 0;
        let output = loop {
            match command.output() {
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 50 =>
                {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                result => break result.unwrap(),
            }
        };
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&output.stderr));
        (output.status.code().unwrap_or(-1), text)
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        self.run_as(&self.binary(), args)
    }

    fn claude_log(&self) -> Vec<String> {
        fs::read_to_string(self.home().join("fake-claude/log"))
            .map(|text| text.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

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

    fn desktop(&self) -> PathBuf {
        self.home()
            .join(DESKTOP_FOLDER)
            .join("claude_desktop_config.json")
    }

    fn cursor(&self) -> PathBuf {
        self.home().join(".cursor/mcp.json")
    }

    fn record(&self) -> PathBuf {
        self.home().join(".config/chaos/installed.json")
    }
}

/// Every file and folder below `dir`, with its bytes.
fn tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for item in fs::read_dir(&folder).unwrap() {
            let path = item.unwrap().path();
            let name = path.strip_prefix(dir).unwrap().to_path_buf();
            if path.is_dir() {
                files.push((name, b"/".to_vec()));
                stack.push(path);
            } else {
                files.push((name, fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

fn without_logs_and_backups(files: Vec<(PathBuf, Vec<u8>)>) -> Vec<(PathBuf, Vec<u8>)> {
    files
        .into_iter()
        .filter(|(path, _)| !path.starts_with("fake-claude"))
        .filter(|(path, _)| !path.to_string_lossy().contains(".bak"))
        .collect()
}

#[test]
fn the_tests_find_only_the_fake_claude() {
    let machine = Machine::new();
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "command -v claude"]);
    machine.env(&mut command);
    let output = command.output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        machine.root.join("fake/claude").to_str().unwrap()
    );
}

#[test]
fn setup_with_yes_and_uninstall_leave_the_home_as_it_was() {
    let machine = Machine::new();
    fs::write(machine.desktop(), DESKTOP).unwrap();
    let before = tree(&machine.home());
    let code = machine.root.join("code");
    let (status, text) = machine.run(&["setup", "--yes", "--code-folder", code.to_str().unwrap()]);
    assert_eq!(status, 0, "{text}");
    let binary = machine.binary().display().to_string();
    // The binary's folder is not on the PATH, so the plugin, whose server runs a bare
    // `chaos`, is not offered: Claude Code gets the full path.
    assert_eq!(
        machine.claude_changes(),
        [format!("mcp add --scope user chaos -- {binary} mcp")],
        "{text}"
    );
    assert!(text.contains("the Chaos plugin is not offered"), "{text}");
    let desktop: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(machine.desktop()).unwrap()).unwrap();
    assert_eq!(desktop["mcpServers"]["chaos"]["command"], binary.as_str());
    assert_eq!(desktop["theme"], "dark");
    let cursor = fs::read_to_string(machine.cursor()).unwrap();
    assert!(cursor.contains(&binary), "{cursor}");
    let settings = fs::read_to_string(machine.home().join(".config/chaos/config.toml")).unwrap();
    assert_eq!(
        settings,
        format!("allowed_folders = [\"{}\"]\n", code.display())
    );
    let record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(machine.record()).unwrap()).unwrap();
    assert_eq!(record["version"], 1);
    assert_eq!(record["binary"], binary.as_str());
    assert_eq!(record["steps"].as_array().unwrap().len(), 4, "{record}");

    let (status, text) = machine.run(&["uninstall", "--yes"]);
    assert_eq!(status, 0, "{text}");
    assert!(!machine.binary().exists(), "{text}");
    assert_eq!(
        machine.claude_changes().last().map(String::as_str),
        Some("mcp remove --scope user chaos")
    );
    assert_eq!(
        without_logs_and_backups(tree(&machine.home())),
        without_logs_and_backups(before),
        "{text}"
    );
    // The Desktop file as it was is kept next to it.
    let backup = machine
        .desktop()
        .with_file_name("claude_desktop_config.json.bak");
    assert_eq!(fs::read_to_string(backup).unwrap(), DESKTOP);
}

#[test]
fn without_a_terminal_and_without_yes_nothing_changes() {
    let machine = Machine::new();
    let before = tree(&machine.root);
    let (status, text) = machine.run(&["setup"]);
    assert_eq!(status, 0, "{text}");
    assert!(text.contains("no terminal"), "{text}");
    assert!(text.contains("Nothing changed"), "{text}");
    assert_eq!(machine.claude_changes(), Vec::<String>::new());
    let after: Vec<_> = tree(&machine.root)
        .into_iter()
        .filter(|(path, _)| !path.starts_with("home/fake-claude"))
        .collect();
    assert_eq!(after, before);
    let (status, text) = machine.run(&["uninstall"]);
    assert_eq!(status, 0, "{text}");
    assert!(machine.binary().exists(), "{text}");
}

/// The name of a folder can hold what a terminal acts on.
#[test]
fn setup_and_uninstall_print_nothing_that_steers_the_terminal() {
    let machine = Machine::new();
    let folder = machine.root.join("code\u{1b}[2Jé");
    fs::create_dir(&folder).unwrap();
    let folder = folder.to_str().unwrap();
    for args in [
        &["setup", "--code-folder", folder][..],
        &["setup", "--yes", "--code-folder", folder],
        &["uninstall"],
        &["uninstall", "--yes"],
    ] {
        let (status, text) = machine.run(args);
        assert_eq!(status, 0, "{text}");
        assert!(text.contains("code·[2Jé"), "{args:?}: {text:?}");
        assert!(!text.contains('\u{1b}'), "{args:?}: {text:?}");
    }
}

#[test]
fn a_rerun_of_setup_adds_no_second_entry() {
    let machine = Machine::new();
    machine.run(&["setup", "--yes"]);
    let cursor = fs::read(machine.cursor()).unwrap();
    let record = fs::read(machine.record()).unwrap();
    let (status, text) = machine.run(&["setup", "--yes"]);
    assert_eq!(status, 0, "{text}");
    assert_eq!(fs::read(machine.cursor()).unwrap(), cursor);
    assert_eq!(fs::read(machine.record()).unwrap(), record);
    let adds = machine
        .claude_changes()
        .iter()
        .filter(|line| line.starts_with("mcp add"))
        .count();
    assert_eq!(adds, 1);
}

#[test]
fn setup_registers_the_real_path_of_a_binary_run_through_a_link() {
    let machine = Machine::new();
    let link = machine.root.join("link");
    fs::create_dir_all(&link).unwrap();
    std::os::unix::fs::symlink(machine.binary(), link.join("chaos")).unwrap();
    let (status, text) = machine.run_as(&link.join("chaos"), &["setup", "--yes"]);
    assert_eq!(status, 0, "{text}");
    let binary = machine.binary().display().to_string();
    assert!(
        machine
            .claude_changes()
            .contains(&format!("mcp add --scope user chaos -- {binary} mcp")),
        "{text}"
    );
    // Neither folder is on the PATH, so the answer gives the line to add.
    assert!(
        text.contains(&format!(
            "export PATH=\"{}:$PATH\"",
            machine.root.join("bin").display()
        )),
        "{text}"
    );
}

#[test]
fn a_record_from_a_newer_chaos_stops_setup_and_uninstall() {
    let machine = Machine::new();
    fs::create_dir_all(machine.record().parent().unwrap()).unwrap();
    let newer = "{\"version\": 2, \"binary\": \"/x\", \"steps\": []}\n";
    fs::write(machine.record(), newer).unwrap();
    for args in [&["setup", "--yes"][..], &["uninstall", "--yes"][..]] {
        let (status, text) = machine.run(args);
        assert_eq!(status, 1, "{text}");
        assert!(text.contains("newer Chaos"), "{text}");
    }
    assert_eq!(fs::read_to_string(machine.record()).unwrap(), newer);
    assert!(machine.binary().exists());
    assert_eq!(machine.claude_changes(), Vec::<String>::new());
}

/// The exit code when something that was asked for was not done.
const LEFT: i32 = 2;

#[test]
fn setup_that_leaves_a_file_alone_has_an_exit_code_of_its_own() {
    let entry = r#"{"mcpServers": {"chaos": {"command": "/my/own", "args": ["mcp"]}}}"#;
    for (file, told) in [
        (entry, "already has an entry `chaos` that runs something"),
        ("{ // mine\n}", "is left as it is, because"),
    ] {
        let machine = Machine::new();
        fs::write(machine.desktop(), file).unwrap();
        // Also the second time, when everything else is there already.
        for _ in 0..2 {
            let (status, text) = machine.run(&["setup", "--yes"]);
            assert_eq!(status, LEFT, "{text}");
            assert!(text.contains(told), "{text}");
            assert!(text.contains("Not everything was done"), "{text}");
            assert_eq!(fs::read_to_string(machine.desktop()).unwrap(), file);
        }
        // Without a yes nothing was asked for.
        let (status, text) = machine.run(&["setup"]);
        assert_eq!(status, 0, "{text}");
        assert!(!text.contains("Not everything was done"), "{text}");
        fs::write(machine.desktop(), "{}").unwrap();
        for _ in 0..2 {
            let (status, text) = machine.run(&["setup", "--yes"]);
            assert_eq!(status, 0, "{text}");
            assert!(!text.contains("Not everything was done"), "{text}");
        }
    }
}

#[test]
fn setup_that_refuses_the_folder_it_was_given_has_that_exit_code_too() {
    let machine = Machine::new();
    let (status, text) = machine.run(&["setup", "--yes", "--code-folder", "/"]);
    assert_eq!(status, LEFT, "{text}");
    assert!(text.contains("/ cannot be allowed"), "{text}");
}

#[test]
fn uninstall_that_leaves_an_entry_has_that_exit_code_too() {
    for (from, to, told) in [
        ("\"mcp\"", "\"mcp\", \"--mine\"", "was changed since setup"),
        ("{", "{ // mine", "is left as it is, because"),
    ] {
        let machine = Machine::new();
        let (status, text) = machine.run(&["setup", "--yes"]);
        assert_eq!(status, 0, "{text}");
        let changed = (fs::read_to_string(machine.cursor()).unwrap()).replacen(from, to, 1);
        fs::write(machine.cursor(), &changed).unwrap();
        let (status, text) = machine.run(&["uninstall", "--yes"]);
        assert_eq!(status, LEFT, "{text}");
        assert!(text.contains(told), "{text}");
        assert!(text.contains("Not everything was done"), "{text}");
        assert_eq!(fs::read_to_string(machine.cursor()).unwrap(), changed);
    }
}

#[test]
fn uninstall_of_what_is_gone_already_has_nothing_to_do() {
    let machine = Machine::new();
    let (status, text) = machine.run(&["setup", "--yes"]);
    assert_eq!(status, 0, "{text}");
    fs::remove_file(machine.cursor()).unwrap();
    let (status, text) = machine.run(&["uninstall", "--yes"]);
    assert_eq!(status, 0, "{text}");
}
