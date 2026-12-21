//! What `setup` changes outside the binary: the `claude` command, the JSON configuration of
//! Claude Desktop and Cursor, and the user's settings file. Every file is written to a
//! temporary file next to it and renamed into place, so a reader never sees half of one.

use serde_json::{Map, Value};
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// The key of the object that holds the servers, in both Claude Desktop and Cursor.
pub const SERVERS: &str = "mcpServers";

/// How long one `claude` call may take. `claude mcp get` starts the server to check it.
const CLAUDE_TIME_LIMIT: Duration = Duration::from_secs(120);

/// The first file called `name` on `path` that can be run.
pub fn find_program(path: Option<&OsStr>, name: &str) -> Option<PathBuf> {
    let path = path?;
    std::env::split_paths(path)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(name))
        .find(|file| {
            fs::metadata(file)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// What a `claude` call printed, and whether it succeeded.
pub struct Ran {
    pub ok: bool,
    pub output: String,
}

/// The `claude` command, run with the `PATH` and `HOME` that setup looks at.
pub struct Claude {
    pub program: PathBuf,
    pub path: Option<std::ffi::OsString>,
    pub home: PathBuf,
}

impl Claude {
    pub fn run(&self, args: &[&str]) -> Ran {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .env("HOME", &self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(path) = &self.path {
            command.env("PATH", path);
        }
        // A file that another thread still has open for writing cannot be started yet.
        let mut spawned = command.spawn();
        for _ in 0..50 {
            match &spawned {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(20));
                    spawned = command.spawn();
                }
                _ => break,
            }
        }
        let child = match spawned {
            Ok(child) => child,
            Err(error) => {
                return Ran {
                    ok: false,
                    output: format!("cannot start {}: {error}", self.program.display()),
                };
            }
        };
        let pid = child.id();
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(child.wait_with_output());
        });
        match receive.recv_timeout(CLAUDE_TIME_LIMIT) {
            Ok(Ok(output)) => {
                let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
                text.push_str(&String::from_utf8_lossy(&output.stderr));
                Ran {
                    ok: output.status.success(),
                    output: text.trim_end().to_string(),
                }
            }
            Ok(Err(error)) => Ran {
                ok: false,
                output: format!("cannot run {}: {error}", self.program.display()),
            },
            Err(_) => {
                // SAFETY: the pid is that of the child started above, which has not been
                // waited for yet, so it cannot have been given to another process.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
                Ran {
                    ok: false,
                    output: format!(
                        "{} gave no answer within {} seconds and was stopped",
                        self.program.display(),
                        CLAUDE_TIME_LIMIT.as_secs()
                    ),
                }
            }
        }
    }
}

/// Whether `text` has `word` in it as a whole name, as `aranea` in a list of marketplaces
/// and not as part of `aranea-marketplace`.
pub fn has_name(text: &str, word: &str) -> bool {
    text.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_' || c == '@' || c == '.'))
        .any(|token| token == word)
}

/// How a JSON file was laid out, so that a rewrite looks the same.
#[derive(Debug, Clone)]
pub struct Layout {
    indent: String,
    newline_at_end: bool,
}

/// A client configuration as setup finds it.
pub enum JsonFile {
    Missing,
    /// Not something setup rewrites: why, in a few words.
    Refused(String),
    Object {
        root: Map<String, Value>,
        layout: Layout,
        bytes: Vec<u8>,
    },
}

pub fn read_json(file: &Path) -> JsonFile {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return JsonFile::Missing,
        Err(error) => return JsonFile::Refused(format!("it cannot be read: {error}")),
    };
    let root = match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(root)) => root,
        Ok(_) => return JsonFile::Refused("it does not hold a JSON object".to_string()),
        Err(error) => {
            return JsonFile::Refused(format!(
                "it is not valid JSON ({error}); comments are not JSON either, and setup never \
                 rewrites a file it cannot read whole"
            ));
        }
    };
    match root.get(SERVERS) {
        None | Some(Value::Object(_)) => {}
        Some(_) => return JsonFile::Refused(format!("its `{SERVERS}` is not an object")),
    }
    let layout = layout_of(&bytes);
    JsonFile::Object {
        root,
        layout,
        bytes,
    }
}

/// The indent of the first indented line, two spaces when there is none.
fn layout_of(bytes: &[u8]) -> Layout {
    let text = String::from_utf8_lossy(bytes);
    let indent = text
        .lines()
        .skip(1)
        .map(|line| &line[..line.len() - line.trim_start().len()])
        .find(|indent| !indent.is_empty())
        .unwrap_or("  ")
        .to_string();
    Layout {
        indent,
        newline_at_end: bytes.ends_with(b"\n") || bytes.is_empty(),
    }
}

pub fn new_layout() -> Layout {
    Layout {
        indent: "  ".to_string(),
        newline_at_end: true,
    }
}

pub fn json_text(root: &Map<String, Value>, layout: &Layout) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(layout.indent.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    serde::Serialize::serialize(root, &mut serializer)
        .map_err(|error| format!("cannot write JSON: {error}"))?;
    if layout.newline_at_end {
        out.push(b'\n');
    }
    Ok(out)
}

/// The entry as a user would paste it inside `mcpServers`.
pub fn entry_text(key: &str, value: &Value) -> String {
    let body = serde_json::to_string_pretty(value).unwrap_or_default();
    let body = body.replace('\n', "\n  ");
    format!("  \"{key}\": {body}")
}

/// A free name for a backup of `file`: `<file>.bak`, else `<file>.bak.2` and on.
pub fn backup_path(file: &Path) -> PathBuf {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let first = file.with_file_name(format!("{name}.bak"));
    if first.symlink_metadata().is_err() {
        return first;
    }
    (2..)
        .map(|n| file.with_file_name(format!("{name}.bak.{n}")))
        .find(|path| path.symlink_metadata().is_err())
        .unwrap_or(first)
}

/// Writes `bytes` next to `file` and renames it into place, keeping the mode of the file
/// that is there. A new file is readable by its owner only. A link, as a dotfiles folder
/// makes, stays a link: the file it points to is the one replaced.
pub fn write_atomic(file: &Path, bytes: &[u8]) -> Result<(), String> {
    let real = fs::canonicalize(file).ok();
    let file = real.as_deref().unwrap_or(file);
    let folder = file
        .parent()
        .ok_or_else(|| format!("{} has no folder", file.display()))?;
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let temp = folder.join(format!(".{name}.chaos-{}", std::process::id()));
    let mode = fs::metadata(file).map_or(0o600, |meta| meta.permissions().mode() & 0o7777);
    let result = (|| {
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temp)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        fs::set_permissions(&temp, fs::Permissions::from_mode(mode))?;
        fs::rename(&temp, file)
    })();
    result.map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("cannot write {}: {error}", file.display())
    })
}

/// Copies `file` to a free backup name, and says which.
pub fn backup(file: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let path = backup_path(file);
    let mode = fs::metadata(file).map_or(0o600, |meta| meta.permissions().mode() & 0o7777);
    let result = (|| {
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&path)?;
        out.write_all(bytes)?;
        out.sync_all()
    })();
    result.map_err(|error| format!("cannot write the backup {}: {error}", path.display()))?;
    Ok(path)
}

/// The user's settings file as setup finds it, for `allowed_folders`.
pub enum SettingsFile {
    Missing,
    Refused(String),
    Document {
        doc: toml_edit::DocumentMut,
        bytes: Vec<u8>,
    },
}

pub fn read_settings(file: &Path) -> SettingsFile {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return SettingsFile::Missing,
        Err(error) => return SettingsFile::Refused(format!("it cannot be read: {error}")),
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return SettingsFile::Refused("it is not UTF-8 text".to_string());
    };
    match text.parse::<toml_edit::DocumentMut>() {
        Ok(doc) => match doc.get("allowed_folders") {
            None => SettingsFile::Document { doc, bytes },
            Some(item)
                if item
                    .as_array()
                    .is_some_and(|a| a.iter().all(|v| v.is_str())) =>
            {
                SettingsFile::Document { doc, bytes }
            }
            Some(_) => {
                SettingsFile::Refused("its `allowed_folders` is not a list of folders".to_string())
            }
        },
        Err(error) => SettingsFile::Refused(format!(
            "it is not valid TOML: {}",
            error.to_string().trim_end()
        )),
    }
}

/// The entries of `allowed_folders`, as written.
pub fn allowed_entries(doc: &toml_edit::DocumentMut) -> Vec<String> {
    doc.get("allowed_folders")
        .and_then(toml_edit::Item::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Adds `folder` to `allowed_folders`, and says whether the key is new.
pub fn add_allowed(doc: &mut toml_edit::DocumentMut, folder: &str) -> bool {
    match doc
        .get_mut("allowed_folders")
        .and_then(toml_edit::Item::as_array_mut)
    {
        Some(array) => {
            array.push(folder);
            false
        }
        None => {
            let mut array = toml_edit::Array::new();
            array.push(folder);
            doc.insert("allowed_folders", toml_edit::value(array));
            true
        }
    }
}

/// Takes `folder` out of `allowed_folders`, and the key with it when setup made it and it is
/// empty now. False when the folder is not in the list.
pub fn remove_allowed(doc: &mut toml_edit::DocumentMut, folder: &str, created_key: bool) -> bool {
    let Some(array) = doc
        .get_mut("allowed_folders")
        .and_then(toml_edit::Item::as_array_mut)
    else {
        return false;
    };
    let Some(index) = array.iter().position(|v| v.as_str() == Some(folder)) else {
        return false;
    };
    array.remove(index);
    if array.is_empty() {
        if created_key {
            doc.remove("allowed_folders");
        } else {
            // What is left is `[]`, without the line breaks of the entry that went.
            array.set_trailing("");
            array.set_trailing_comma(false);
        }
    }
    true
}
