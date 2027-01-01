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

/// What `claude mcp get` tells about a server.
pub enum Server {
    /// With what it printed.
    There(String),
    Gone,
    /// It failed in another way, with what it printed.
    Unclear(String),
}

/// How `claude` says that it has no such server: `No MCP server named "chaos".` in 2.1.358, and
/// `No MCP server found with name: chaos` before.
const NO_SERVER: &str = "No MCP server";

/// The `claude` command, run with the `PATH` and `HOME` that setup looks at.
pub struct Claude {
    pub program: PathBuf,
    pub path: Option<std::ffi::OsString>,
    pub home: PathBuf,
}

impl Claude {
    /// Looks for the server `name` of the user.
    pub fn server(&self, name: &str) -> Server {
        let ran = self.run(&["mcp", "get", name]);
        if ran.ok {
            Server::There(ran.output)
        } else if ran.output.contains(NO_SERVER) || self.says_it_of_any(name, &ran.output) {
            Server::Gone
        } else {
            Server::Unclear(ran.output)
        }
    }

    /// Whether `said` about `name` is also what it says about a server that nobody has, in case a
    /// later `claude` has other words for that. A failure of another kind does not tell the name.
    fn says_it_of_any(&self, name: &str, said: &str) -> bool {
        if !said.contains(name) {
            return false;
        }
        let nobody = format!("{name}-that-nobody-has");
        let ran = self.run(&["mcp", "get", &nobody]);
        !ran.ok && ran.output.contains(&nobody) && ran.output.replace(&nobody, name) == said
    }

    /// Runs it in `/`, since in a project it also tells about the servers and plugins of that.
    pub fn run(&self, args: &[&str]) -> Ran {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .env("HOME", &self.home)
            .current_dir("/")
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

/// A client configuration as setup finds it.
pub enum JsonFile {
    Missing,
    /// Not something setup rewrites: why, in a few words.
    Refused(String),
    Object {
        root: Map<String, Value>,
        text: String,
    },
}

pub fn read_json(file: &Path) -> JsonFile {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return JsonFile::Missing,
        Err(error) => return JsonFile::Refused(format!("it cannot be read: {error}")),
    };
    let not_json = |detail: String| {
        JsonFile::Refused(format!(
            "it is not valid JSON ({detail}); comments are not JSON either, and setup never \
             rewrites a file it cannot read whole"
        ))
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => return not_json("it is not UTF-8".to_string()),
    };
    let root = match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(root)) => root,
        Ok(_) => return JsonFile::Refused("it does not hold a JSON object".to_string()),
        Err(error) => return not_json(error.to_string()),
    };
    match root.get(SERVERS) {
        None | Some(Value::Object(_)) => {}
        Some(_) => return JsonFile::Refused(format!("its `{SERVERS}` is not an object")),
    }
    JsonFile::Object { root, text }
}

/// A new file that holds only `mcpServers.<key>`.
pub fn new_file_text(key: &str, value: &Value) -> String {
    let root = serde_json::json!({ SERVERS: { key: value } });
    serde_json::to_string_pretty(&root).unwrap_or_default() + "\n"
}

/// One `"key": value` of an object, by byte offsets into the text.
#[derive(Debug)]
pub struct Member {
    pub key: String,
    pub key_start: usize,
    pub value_start: usize,
    pub value_end: usize,
}

/// An object in the text: its braces and its members.
#[derive(Debug)]
pub struct Object {
    pub open: usize,
    pub close: usize,
    pub members: Vec<Member>,
}

/// Replace `start..end` of the text with `new`. `old` is what was there.
#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub new: String,
}

impl Edit {
    pub fn apply(&self, text: &str) -> String {
        format!("{}{}{}", &text[..self.start], self.new, &text[self.end..])
    }
}

const BAD: &str = "the JSON text could not be followed";

fn skip_space(b: &[u8], mut i: usize) -> usize {
    while matches!(b.get(i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        i += 1;
    }
    i
}

/// The end of the string that starts at `i`, after its closing quote.
fn string_end(b: &[u8], i: usize) -> Result<usize, String> {
    let mut j = i + 1;
    while let Some(&c) = b.get(j) {
        match c {
            b'\\' => j += 2,
            b'"' => return Ok(j + 1),
            _ => j += 1,
        }
    }
    Err(BAD.to_string())
}

/// The end of the value that starts at `i`.
fn value_end(b: &[u8], i: usize) -> Result<usize, String> {
    match b.get(i) {
        Some(b'"') => string_end(b, i),
        Some(b'{' | b'[') => {
            let mut depth = 0usize;
            let mut j = i;
            while let Some(&c) = b.get(j) {
                match c {
                    b'"' => {
                        j = string_end(b, j)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Ok(j + 1);
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            Err(BAD.to_string())
        }
        Some(_) => {
            let mut j = i;
            while b
                .get(j)
                .is_some_and(|c| !matches!(c, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'))
            {
                j += 1;
            }
            Ok(j)
        }
        None => Err(BAD.to_string()),
    }
}

/// The object whose `{` is at `open`. The text must be valid JSON.
pub fn object_at(text: &str, open: usize) -> Result<Object, String> {
    let b = text.as_bytes();
    if b.get(open) != Some(&b'{') {
        return Err(BAD.to_string());
    }
    let mut members = vec![];
    let mut i = skip_space(b, open + 1);
    if b.get(i) == Some(&b'}') {
        return Ok(Object {
            open,
            close: i,
            members,
        });
    }
    loop {
        let key_end = string_end(b, i)?;
        let key: String = serde_json::from_str(&text[i..key_end]).map_err(|_| BAD.to_string())?;
        let colon = skip_space(b, key_end);
        if b.get(colon) != Some(&b':') {
            return Err(BAD.to_string());
        }
        let value_start = skip_space(b, colon + 1);
        let end = value_end(b, value_start)?;
        members.push(Member {
            key,
            key_start: i,
            value_start,
            value_end: end,
        });
        let next = skip_space(b, end);
        match b.get(next) {
            Some(b',') => i = skip_space(b, next + 1),
            Some(b'}') => {
                return Ok(Object {
                    open,
                    close: next,
                    members,
                });
            }
            _ => return Err(BAD.to_string()),
        }
    }
}

pub fn root_object(text: &str) -> Result<Object, String> {
    object_at(text, skip_space(text.as_bytes(), 0))
}

/// The spaces and tabs that start the line `at` is on.
fn line_indent(text: &str, at: usize) -> &str {
    let start = text[..at].rfind('\n').map_or(0, |n| n + 1);
    let line = &text[start..at];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// The indent step of the file: the first indented line's, else two spaces.
fn indent_unit(text: &str) -> &str {
    text.lines()
        .skip(1)
        .map(|line| &line[..line.len() - line.trim_start_matches([' ', '\t']).len()])
        .find(|indent| !indent.is_empty())
        .unwrap_or("  ")
}

/// `value` laid out with `unit` per level, its later lines starting at `indent`.
fn value_text(value: &Value, unit: &str, indent: &str) -> String {
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(unit.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    let _ = serde::Serialize::serialize(value, &mut serializer);
    String::from_utf8_lossy(&out).replace('\n', &format!("\n{indent}"))
}

/// The edit that adds `"key": value` as the last member of `object`, laid out like the
/// members that are there: one per line at their indent, or on one line.
pub fn insert_member(text: &str, object: &Object, key: &str, value: &Value) -> Edit {
    let unit = indent_unit(text);
    let name = serde_json::to_string(key).unwrap_or_default();
    match (object.members.first(), object.members.last()) {
        (Some(first), Some(last)) => {
            let new = if text[object.open + 1..first.key_start].contains('\n') {
                let indent = line_indent(text, first.key_start);
                format!(",\n{indent}{name}: {}", value_text(value, unit, indent))
            } else {
                let compact = serde_json::to_string(value).unwrap_or_default();
                format!(", {name}: {compact}")
            };
            Edit {
                start: last.value_end,
                end: last.value_end,
                new,
            }
        }
        _ => {
            let outer = line_indent(text, object.open);
            let indent = format!("{outer}{unit}");
            Edit {
                start: object.open + 1,
                end: object.close,
                new: format!(
                    "\n{indent}{name}: {}\n{outer}",
                    value_text(value, unit, &indent)
                ),
            }
        }
    }
}

/// The edit that takes member `index` out of `object`, with one comma next to it.
pub fn remove_member(object: &Object, index: usize) -> Edit {
    let members = &object.members;
    let (start, end) = if index > 0 {
        (members[index - 1].value_end, members[index].value_end)
    } else if members.len() > 1 {
        (members[0].key_start, members[1].key_start)
    } else {
        (object.open + 1, object.close)
    };
    Edit {
        start,
        end,
        new: String::new(),
    }
}

/// The edit that adds `mcpServers.<key> = value` to `text`, leaving every other byte as it
/// is. `None` when the text could not be followed.
pub fn add_entry(text: &str, key: &str, value: &Value) -> Option<Edit> {
    let root = root_object(text).ok()?;
    match root.members.iter().rev().find(|m| m.key == SERVERS) {
        Some(servers) => {
            let servers = object_at(text, servers.value_start).ok()?;
            Some(insert_member(text, &servers, key, value))
        }
        None => {
            let servers = serde_json::json!({ key: value });
            Some(insert_member(text, &root, SERVERS, &servers))
        }
    }
}

/// The edit that takes `mcpServers.<key>` out of `text`, and `mcpServers` with it when
/// `drop_servers` and it holds nothing else. Every other byte stays.
pub fn cut_entry(text: &str, key: &str, drop_servers: bool) -> Option<Edit> {
    let root = root_object(text).ok()?;
    let (at, servers) = root
        .members
        .iter()
        .enumerate()
        .rev()
        .find(|(_, m)| m.key == SERVERS)?;
    let servers = object_at(text, servers.value_start).ok()?;
    let index = servers.members.iter().rposition(|m| m.key == key)?;
    if drop_servers && servers.members.len() == 1 {
        Some(remove_member(&root, at))
    } else {
        Some(remove_member(&servers, index))
    }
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
