//! Changes one setting at a time in the text of a settings file, so that comments and order stay.
//! Every change is checked by the rules of reading the file. Nothing is written before `write`.

use super::{
    check_text, check_user_text, home_folder, passwd_home, project_text, read_optional,
    user_config_path,
};
use crate::project::git_root;
use crate::setup::clients::{backup, write_atomic};
use std::path::{Path, PathBuf};
use toml_edit::{Array, DocumentMut, Item, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// `chaos.toml`, which goes with the project.
    Project,
    /// The user's own file, which says what may run.
    User,
}

/// What a value looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    YesNo,
    Number,
    Text,
    /// Typed with commas between them.
    List,
    /// A list, or the word `all`.
    ListOrAll,
}

#[derive(Debug)]
pub struct Key {
    pub name: &'static str,
    pub form: Form,
    /// What it does.
    pub about: &'static str,
    /// What holds without it.
    pub without: &'static str,
}

const fn key(name: &'static str, form: Form, about: &'static str, without: &'static str) -> Key {
    Key {
        name,
        form,
        about,
        without,
    }
}

pub const PROJECT_KEYS: [Key; 12] = [
    key(
        "exclude",
        Form::List,
        "Paths that are not copied and not used as tests.",
        "none",
    ),
    key(
        "tests",
        Form::List,
        "Test files and folders to run, instead of choosing the test files that lead to the audited file.",
        "chosen by Chaos",
    ),
    key("strings", Form::YesNo, "Change text in quotes too.", "no"),
    key(
        "mutations_off",
        Form::List,
        "Kinds of change to skip, such as number or call.",
        "none",
    ),
    key(
        "time_limit",
        Form::Number,
        "Seconds for one whole audit, from its start. From 1 to 86400. What is not tested in time is named in the report.",
        "900",
    ),
    key(
        "workers",
        Form::Number,
        "Only for Rust: at most how many tests of one change run side by side, and how many compilers during the build.",
        "chosen by Chaos",
    ),
    key(
        "memory_limit",
        Form::Number,
        "Only for Rust: megabytes that all workers together may use.",
        "none",
    ),
    key(
        "max_survivors",
        Form::Number,
        "How many places with survivors a report shows. This app always shows all of them.",
        "20",
    ),
    key(
        "runner",
        Form::Text,
        "The test runner: pytest, phpunit, vitest or jest. A name of another language is ignored.",
        "found in the project",
    ),
    key(
        "runner_config",
        Form::Text,
        "The config file of vitest, jest or PHPUnit, relative to chaos.toml.",
        "found by Chaos",
    ),
    key(
        "features",
        Form::ListOrAll,
        "For Rust: features to build with besides the default ones, or the word all.",
        "the default ones",
    ),
    key(
        "python",
        Form::Text,
        "The Python that runs the tests.",
        "found by Chaos",
    ),
];

pub const USER_KEYS: [Key; 6] = [
    key(
        "allowed_folders",
        Form::List,
        "The folders with code that Chaos may copy and test. Absolute paths, or paths that start with ~/.",
        "the project you are in",
    ),
    key(
        "allow_project_commands",
        Form::YesNo,
        "Whether a project may say itself which program runs its tests. Only for projects that you trust.",
        "no",
    ),
    key(
        "node",
        Form::Text,
        "The Node to use. An absolute path, or one that starts with ~/.",
        "found by Chaos",
    ),
    key(
        "php",
        Form::Text,
        "The PHP to use. An absolute path, or one that starts with ~/.",
        "found by Chaos",
    ),
    key(
        "cargo",
        Form::Text,
        "The cargo to use. An absolute path, or one that starts with ~/.",
        "found by Chaos",
    ),
    key(
        "languages_off",
        Form::List,
        "Languages that Chaos leaves alone: python, typescript, php or rust. typescript covers JavaScript too.",
        "none",
    ),
];

/// One settings file with the changes that are not written yet.
#[derive(Debug, Clone)]
pub struct Draft {
    pub scope: Scope,
    pub file: PathBuf,
    /// The folder that relative things of the file are about.
    folder: PathBuf,
    /// The text on the disk when it was read. Nothing when there is no file.
    before: Option<String>,
    now: DocumentMut,
}

/// The same file with the same new text.
impl PartialEq for Draft {
    fn eq(&self, other: &Draft) -> bool {
        self.file == other.file && self.now.to_string() == other.now.to_string()
    }
}

impl Eq for Draft {}

impl Draft {
    /// The file for work in `folder`. A file that breaks a rule is refused, with the reason.
    pub fn read(scope: Scope, folder: &Path) -> Result<Draft, String> {
        let (file, folder) = match scope {
            Scope::Project => {
                let root = git_root(folder, None).unwrap_or_else(|| folder.to_path_buf());
                (root.join("chaos.toml"), root)
            }
            Scope::User => {
                let file = user_config_path().ok_or("your home folder is not known")?;
                (file, folder.to_path_buf())
            }
        };
        Draft::read_at(scope, &file, &folder)
    }

    pub(crate) fn read_at(scope: Scope, file: &Path, folder: &Path) -> Result<Draft, String> {
        let before = text_of(scope, file, folder)?;
        let text = before.clone().unwrap_or_default();
        let draft = Draft {
            scope,
            file: file.to_path_buf(),
            folder: folder.to_path_buf(),
            before,
            now: DocumentMut::new(),
        };
        draft.check(&text)?;
        let now = text
            .parse()
            .map_err(|error| format!("{}: {error}", file.display()))?;
        Ok(Draft { now, ..draft })
    }

    fn check(&self, text: &str) -> Result<(), String> {
        let home = home_folder().or_else(passwd_home);
        let result = match self.scope {
            Scope::Project => check_text(&self.file, text).map(|_| ()),
            Scope::User => check_user_text(&self.folder, &self.file, text, home.as_deref()),
        };
        result.map_err(|error| error.to_string())
    }

    pub fn keys(&self) -> &'static [Key] {
        match self.scope {
            Scope::Project => &PROJECT_KEYS,
            Scope::User => &USER_KEYS,
        }
    }

    /// The value as a person types it. Nothing when the file does not have the key.
    pub fn value(&self, key: &str) -> Option<String> {
        value_in(&self.now, key)
    }

    /// Whether the value is not the one on the disk.
    pub fn is_changed(&self, key: &str) -> bool {
        let before = self
            .before
            .as_deref()
            .unwrap_or_default()
            .parse::<DocumentMut>();
        before.is_ok_and(|before| value_in(&before, key) != self.value(key))
    }

    pub fn has_changes(&self) -> bool {
        self.before.as_deref().unwrap_or_default() != self.text()
    }

    /// Changes the value, or says why it cannot be this. `None` goes back to the default.
    pub fn set(&mut self, key: &Key, typed: Option<&str>) -> Result<(), String> {
        let mut now = self.now.clone();
        match typed {
            None => take_out(&mut now, key.name),
            Some(typed) => {
                let typed = typed.trim();
                if value_in(&now, key.name).is_some_and(|now| now.trim() == typed) {
                    return Ok(());
                }
                let mut value = value_of(key.form, typed)?;
                if let (Some(Value::Array(old)), Value::Array(new)) =
                    (now.get(key.name).and_then(Item::as_value), &mut value)
                {
                    if !old.iter().all(can_be_typed) {
                        return Err("An entry of this list has a comma in it or a space at its edge, so it cannot be typed here. Change it in the file itself, or press esc and then d for the default.".to_string());
                    }
                    *new = like(old, new);
                }
                match now.get_mut(key.name) {
                    Some(Item::Value(old)) => {
                        // What stands around the value, such as a comment behind it, stays.
                        *value.decor_mut() = old.decor().clone();
                        *old = value;
                    }
                    _ => _ = now.insert(key.name, Item::Value(value)),
                }
            }
        }
        self.check(&now.to_string())?;
        self.now = now;
        Ok(())
    }

    /// Back to what is on the disk.
    pub fn undo(&mut self) {
        self.now = self
            .before
            .as_deref()
            .unwrap_or_default()
            .parse()
            .unwrap_or_default();
    }

    /// The lines of the new text, each with `-` or `+` when it goes or is new.
    pub fn lines(&self) -> Vec<(char, String)> {
        let before: Vec<&str> = self.before.as_deref().unwrap_or_default().lines().collect();
        let text = self.now.to_string();
        compared(&before, &text.lines().collect::<Vec<_>>())
    }

    /// The new text, with the line ends of the file: toml_edit writes each as `\n`.
    fn text(&self) -> String {
        let before = self.before.as_deref().unwrap_or_default();
        if !before.contains('\r') {
            return self.now.to_string();
        }
        let mut old = before.split_inclusive('\n');
        let mut text = String::new();
        for (sign, line) in self.lines() {
            let kept = if sign == '+' { None } else { old.next() };
            if sign == '-' {
                continue;
            }
            if !text.is_empty() && !text.ends_with('\n') {
                text.push_str("\r\n");
            }
            match kept {
                Some(kept) => text.push_str(kept),
                None => text.extend([line.as_str(), "\r\n"]),
            }
        }
        text
    }

    /// Writes it, unless the file on the disk is another one than was read. Says where the old
    /// one went, when a copy of it was kept.
    pub fn write(&mut self) -> Result<Option<PathBuf>, String> {
        let is_link = self
            .file
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_symlink());
        if is_link && self.scope == Scope::Project {
            return Err(format!(
                "{} is a link to another file. Change it there.",
                self.file.display()
            ));
        }
        if text_of(self.scope, &self.file, &self.folder)? != self.before {
            return Err(format!(
                "{} has changed since it was read. Nothing was written. Press r to read it again.",
                self.file.display()
            ));
        }
        let text = self.text();
        self.check(&text)?;
        let copy = match (&self.before, self.scope) {
            (Some(before), Scope::User) => Some(backup(&self.file, before.as_bytes())?),
            _ => None,
        };
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot make {}: {error}", parent.display()))?;
        }
        write_atomic(&self.file, text.as_bytes())?;
        if self.scope == Scope::Project && self.before.is_none() {
            readable(&self.file)?;
        }
        self.before = Some(text);
        Ok(copy)
    }
}

/// Removes a setting, and leaves the comments that stand above it.
fn take_out(document: &mut DocumentMut, name: &str) {
    let Some(prefix) = document
        .key(name)
        .and_then(|key| key.leaf_decor().prefix()?.as_str().map(str::to_string))
    else {
        document.remove(name);
        return;
    };
    let mut names = document.iter().map(|(name, _)| name.to_string());
    names.by_ref().find(|other| other == name);
    let next = names.next();
    drop(names);
    document.remove(name);
    if !prefix.contains('#') {
        return;
    }
    let joined = |after: Option<&str>| format!("{prefix}{}", after.unwrap_or_default());
    match next.and_then(|next| document.key_mut(&next)) {
        Some(mut key) => {
            let decor = key.leaf_decor_mut();
            let text = joined(decor.prefix().and_then(|text| text.as_str()));
            decor.set_prefix(text);
        }
        None => {
            let text = joined(document.trailing().as_str());
            document.set_trailing(text);
        }
    }
}

/// A new `chaos.toml` goes with the project, so others may read it as they may the rest.
fn readable(file: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::Permissions::from_mode(0o644);
    std::fs::set_permissions(file, mode).map_err(|error| format!("{}: {error}", file.display()))
}

fn text_of(scope: Scope, file: &Path, folder: &Path) -> Result<Option<String>, String> {
    let text = match scope {
        Scope::Project => project_text(folder, file),
        Scope::User => read_optional(file, None),
    };
    text.map_err(|error| error.to_string())
}

fn value_in(document: &DocumentMut, key: &str) -> Option<String> {
    Some(match document.get(key)?.as_value()? {
        Value::String(text) => text.value().clone(),
        Value::Array(list) => {
            let entries = list.iter().map(|entry| match entry.as_str() {
                Some(text) => text.to_string(),
                None => entry.to_string().trim().to_string(),
            });
            entries.collect::<Vec<_>>().join(", ")
        }
        other => other.clone().decorated("", "").to_string(),
    })
}

/// Whether an entry is the same after it has been typed with commas around it.
fn can_be_typed(entry: &Value) -> bool {
    let text = entry.as_str();
    text.is_some_and(|text| !text.is_empty() && text.trim() == text && !text.contains(','))
}

/// Two pieces of what stands between entries, with the comments of both.
fn joined(before: &str, after: &str) -> String {
    let before = match before.contains('#') {
        true => before.trim_end(),
        false => return after.to_string(),
    };
    let starts_a_line = after
        .trim_start_matches([' ', '\t'])
        .starts_with(['\n', '\r']);
    let between = if starts_a_line { "" } else { "\n" };
    format!("{before}{between}{after}")
}

/// A comment behind an entry that went must not stand behind the one before it.
fn on_its_own_line(gap: &str, line: Option<&str>) -> String {
    let is_behind = gap.split('\n').next().is_some_and(|row| row.contains('#'));
    match is_behind {
        true => line.unwrap_or("\n").to_string() + gap.trim_start(),
        false => gap.to_string(),
    }
}

/// `new` laid out as `old`, with every comment of it. What stood before an entry goes along with
/// it, and a comment behind an entry stays behind it.
fn like(old: &Array, new: &Array) -> Array {
    let raw = |text: Option<&toml_edit::RawString>, without: &str| {
        let text = text.and_then(|text| text.as_str());
        text.unwrap_or(without).to_string()
    };
    // What stands before each entry, and at last what stands behind them all.
    let mut gaps: Vec<String> = Vec::new();
    let mut behind = String::new();
    for (at, entry) in old.iter().enumerate() {
        let decor = entry.decor();
        let before = raw(decor.prefix(), if at == 0 { "" } else { " " });
        gaps.push(behind.clone() + &before);
        behind = raw(decor.suffix(), "");
    }
    gaps.push(behind + &raw(Some(old.trailing()), ""));
    let first = gaps[0].clone();
    let is_plain = |gap: &str| gap.trim_matches([' ', '\t']).is_empty();
    let second = gaps[1..old.len().max(1)].first();
    let between = second.filter(|gap| is_plain(gap));
    let between = between.cloned().unwrap_or(" ".to_string());
    let lines = gaps[..old.len()]
        .iter()
        .find_map(|gap| gap.rsplit_once('\n'));
    let line = lines.map(|(_, indent)| format!("\n{indent}"));

    let (before, after): (Vec<&str>, Vec<&str>) = (
        old.iter().filter_map(Value::as_str).collect(),
        new.iter().filter_map(Value::as_str).collect(),
    );
    let mut list = Array::new();
    // The comments of what went, for what comes next.
    let mut kept = String::new();
    let mut at = 0;
    let mut is_replaced = false;
    for (sign, text) in compared(&before, &after) {
        let mut gap = match sign {
            '-' => {
                if gaps[at].contains('#') {
                    kept = joined(&kept, &gaps[at]);
                }
                at += 1;
                is_replaced = true;
                continue;
            }
            '+' => {
                let none = if list.is_empty() { "" } else { &between };
                let new_line = line.as_deref();
                // With an entry before this one, a comment behind that is about that one. In the
                // place of an entry, this one takes its comment over.
                if !std::mem::take(&mut is_replaced)
                    && kept.is_empty()
                    && let Some((behind, rest)) = gaps[at].split_once('\n')
                    && behind.contains('#')
                {
                    kept = behind.to_string();
                    gaps[at] = format!("\n{rest}");
                }
                joined(&kept, new_line.unwrap_or(none))
            }
            _ => {
                at += 1;
                if std::mem::take(&mut is_replaced) {
                    gaps[at - 1] = on_its_own_line(&gaps[at - 1], line.as_deref());
                }
                if !list.is_empty() && at == 1 && is_plain(&gaps[0]) {
                    gaps[0].clone_from(&between);
                }
                joined(&kept, &gaps[at - 1])
            }
        };
        kept.clear();
        if list.is_empty() && is_plain(&gap) && !first.contains('#') {
            gap.clone_from(&first);
        }
        list.push_formatted(Value::from(text).decorated(gap, ""));
    }
    if is_replaced {
        gaps[at] = on_its_own_line(&gaps[at], line.as_deref());
    }
    list.set_trailing(joined(&kept, &gaps[at]));
    list.set_trailing_comma(old.trailing_comma() && !list.is_empty());
    list
}

fn value_of(form: Form, typed: &str) -> Result<Value, String> {
    let list = || {
        let entries = typed
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty());
        Value::Array(entries.collect::<Array>())
    };
    Ok(match form {
        Form::YesNo => match typed {
            "yes" | "true" => true.into(),
            "no" | "false" => false.into(),
            _ => return Err(format!("`{typed}` is not yes or no")),
        },
        Form::Number => (typed.parse::<i64>())
            .map_err(|_| format!("`{typed}` is not a whole number"))?
            .into(),
        Form::Text if typed.is_empty() => {
            return Err("Type a value, or press esc and then d for the default.".to_string());
        }
        Form::Text => typed.into(),
        Form::ListOrAll if typed == "all" => typed.into(),
        Form::List | Form::ListOrAll => list(),
    })
}

/// The longest rows that both have stay, the rest goes or is new. A settings file is short.
fn compared(before: &[&str], after: &[&str]) -> Vec<(char, String)> {
    let mut same = vec![vec![0; after.len() + 1]; before.len() + 1];
    for (a, old) in before.iter().enumerate().rev() {
        for (b, new) in after.iter().enumerate().rev() {
            same[a][b] = match old == new {
                true => same[a + 1][b + 1] + 1,
                false => same[a + 1][b].max(same[a][b + 1]),
            };
        }
    }
    let (mut a, mut b, mut lines) = (0, 0, Vec::new());
    while a < before.len() || b < after.len() {
        if a < before.len() && b < after.len() && before[a] == after[b] {
            lines.push((' ', before[a].to_string()));
            (a, b) = (a + 1, b + 1);
        } else if b == after.len() || a < before.len() && same[a + 1][b] >= same[a][b + 1] {
            lines.push(('-', before[a].to_string()));
            a += 1;
        } else {
            lines.push(('+', after[b].to_string()));
            b += 1;
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const TEXT: &str = "# Tests that need the shop\nexclude = [\"build\", \"docs\"]\n\n# CI is slow\ntime_limit = 900 # a quarter\n";

    fn draft(scope: Scope, text: Option<&str>) -> (tempfile::TempDir, Draft) {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().canonicalize().unwrap();
        let file = folder.join("some.toml");
        if let Some(text) = text {
            fs::write(&file, text).unwrap();
        }
        let draft = Draft::read_at(scope, &file, &folder).unwrap();
        (tmp, draft)
    }

    fn key(draft: &Draft, name: &str) -> &'static Key {
        draft.keys().iter().find(|key| key.name == name).unwrap()
    }

    #[test]
    fn every_setting_has_a_key_and_only_those() {
        // An unknown key and a wrong type are both refused, so each of these is one the file has.
        for (scope, keys) in [
            (Scope::Project, &PROJECT_KEYS[..]),
            (Scope::User, &USER_KEYS[..]),
        ] {
            let (_tmp, mut draft) = draft(scope, None);
            for key in keys {
                let value = match (key.form, key.name) {
                    (Form::YesNo, _) => "yes",
                    (Form::Number, _) => "7",
                    (Form::ListOrAll, _) => "all",
                    (_, "allowed_folders") => "/",
                    (_, "languages_off") => "php, rust",
                    (_, "mutations_off") => "number",
                    (_, "runner") => "jest",
                    (_, "node" | "php" | "cargo") => "/usr/bin/one",
                    _ => "one",
                };
                draft.set(key, Some(value)).unwrap();
                assert_eq!(
                    draft.value(key.name).as_deref(),
                    Some(value).map(|v| if v == "yes" { "true" } else { v })
                );
            }
        }
        assert_eq!(USER_KEYS.map(|key| key.name), super::super::USER_ONLY_KEYS);
    }

    #[test]
    fn a_change_leaves_the_rest_of_the_file_alone() {
        let (_tmp, mut draft) = draft(Scope::Project, Some(TEXT));
        assert!(!draft.has_changes());
        let limit = key(&draft, "time_limit");
        draft.set(limit, Some("1800")).unwrap();
        draft.set(key(&draft, "strings"), Some("yes")).unwrap();
        assert!(draft.is_changed("time_limit") && !draft.is_changed("exclude"));
        let lines = draft.lines();
        let changed: Vec<_> = lines.iter().filter(|(sign, _)| *sign != ' ').collect();
        let expected = [
            ('-', "time_limit = 900 # a quarter".to_string()),
            ('+', "time_limit = 1800 # a quarter".to_string()),
            ('+', "strings = true".to_string()),
        ];
        assert_eq!(changed, expected.iter().collect::<Vec<_>>());
        assert_eq!(draft.write(), Ok(None));
        let text = fs::read_to_string(&draft.file).unwrap();
        assert_eq!(text, TEXT.replace("900", "1800") + "strings = true\n");
        assert!(!draft.has_changes());
        draft.set(limit, None).unwrap();
        assert_eq!(draft.value("time_limit"), None);
        draft.undo();
        assert_eq!(draft.value("time_limit").as_deref(), Some("1800"));
    }

    #[test]
    fn line_ends_and_spaces_stay_as_they_were() {
        let before = "# one\r\n\r\n  time_limit=900\t# a\r\nstrings  =  false\r\n# last";
        let (_tmp, mut draft) = draft(Scope::Project, Some(before));
        draft.set(key(&draft, "time_limit"), Some("60")).unwrap();
        draft.write().unwrap();
        let text = fs::read_to_string(&draft.file).unwrap();
        assert_eq!(text, before.replace("900", "60"));
    }

    #[test]
    fn comments_stay_when_a_setting_goes() {
        let text = format!("{TEXT}\n# Last\nstrings = true\n");
        let (_tmp, mut draft) = draft(Scope::Project, Some(&text));
        draft.set(key(&draft, "exclude"), None).unwrap();
        draft.set(key(&draft, "strings"), None).unwrap();
        draft.write().unwrap();
        assert_eq!(
            fs::read_to_string(&draft.file).unwrap(),
            "# Tests that need the shop\n\n# CI is slow\ntime_limit = 900 # a quarter\n\n# Last\n"
        );
    }

    #[test]
    fn a_wrong_value_changes_nothing() {
        let (_tmp, mut draft) = draft(Scope::Project, Some(TEXT));
        for (name, typed) in [
            ("time_limit", "0"),
            ("time_limit", "soon"),
            ("exclude", "../other"),
            ("runner", "mocha"),
            ("runner", ""),
            ("mutations_off", "everything"),
            ("strings", "perhaps"),
        ] {
            let key = key(&draft, name);
            assert!(draft.set(key, Some(typed)).is_err(), "{name} {typed}");
        }
        assert!(!draft.has_changes());
        let (_tmp, mut draft) = super::tests::draft(Scope::User, None);
        for (name, typed) in [
            ("allowed_folders", "/no/such/folder"),
            ("node", "node"),
            ("languages_off", "cobol"),
        ] {
            let key = key(&draft, name);
            assert!(draft.set(key, Some(typed)).is_err(), "{name} {typed}");
        }
    }

    #[test]
    fn what_someone_else_has_written_stays() {
        let (_tmp, mut draft) = draft(Scope::Project, Some(TEXT));
        draft.set(key(&draft, "time_limit"), Some("60")).unwrap();
        fs::write(&draft.file, "strings = true\n").unwrap();
        assert!(draft.write().unwrap_err().contains("has changed since"));
        assert_eq!(fs::read_to_string(&draft.file).unwrap(), "strings = true\n");
        fs::remove_file(&draft.file).unwrap();
        assert!(draft.write().is_err());
        assert!(!draft.file.exists());
    }

    #[test]
    fn a_link_in_a_project_is_not_followed() {
        let (tmp, _) = draft(Scope::Project, Some(TEXT));
        let folder = tmp.path().canonicalize().unwrap();
        let link = folder.join("link.toml");
        std::os::unix::fs::symlink(folder.join("some.toml"), &link).unwrap();
        let mut draft = Draft::read_at(Scope::Project, &link, &folder).unwrap();
        draft.set(key(&draft, "strings"), Some("yes")).unwrap();
        assert!(draft.write().unwrap_err().contains("is a link"));
        assert_eq!(fs::read_to_string(folder.join("some.toml")).unwrap(), TEXT);
    }

    #[test]
    fn your_own_file_keeps_a_copy_of_the_old_one() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, mut own) = draft(Scope::User, Some("allow_project_commands = false\n"));
        own.set(key(&own, "allow_project_commands"), Some("yes"))
            .unwrap();
        let copy = own.write().unwrap().unwrap();
        assert_eq!(
            fs::read_to_string(copy).unwrap(),
            "allow_project_commands = false\n"
        );
        let (_tmp, mut new) = draft(Scope::Project, None);
        new.set(key(&new, "strings"), Some("yes")).unwrap();
        assert_eq!(new.write(), Ok(None));
        let mode = fs::metadata(&new.file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
    }

    /// The text of the file after `exclude` has become `typed`.
    fn excluding(text: &str, typed: &str) -> String {
        let (_tmp, mut draft) = draft(Scope::Project, Some(text));
        draft.set(key(&draft, "exclude"), Some(typed)).unwrap();
        assert_eq!(draft.value("exclude").as_deref(), Some(typed));
        draft.write().unwrap();
        fs::read_to_string(&draft.file).unwrap()
    }

    const LONG: &str = "exclude = [\n    # Made by the build\n    \"a\",\n    \"b\", # why b\n    # Others\n    \"c\", # why c\n]\nstrings = true\n";

    #[test]
    fn comments_in_a_list_stay_with_their_entries() {
        let changed = |from: &str, to: &str| LONG.replacen(from, to, 1);
        assert_eq!(excluding(LONG, "a, b, c"), LONG);
        assert_eq!(
            excluding(LONG, "a, b, c, d"),
            changed("# why c\n", "# why c\n    \"d\",\n")
        );
        assert_eq!(
            excluding(LONG, "a, b, d, c"),
            changed("# why b\n", "# why b\n    \"d\",\n")
        );
        assert_eq!(
            excluding(LONG, "a, b2, c"),
            changed("\"b\", # why b", "\"b2\", # why b")
        );
        // The comment of what goes stays, as with a whole setting.
        assert_eq!(excluding(LONG, "b, c"), changed("    \"a\",\n", ""));
        assert_eq!(
            excluding(LONG, "a, c"),
            changed("    \"b\", # why b\n", "    # why b\n")
        );
        for typed in ["", "x", "c", "c, b, a", "x, a, y, c, z"] {
            let (_tmp, mut draft) = draft(Scope::Project, Some(LONG));
            draft.set(key(&draft, "exclude"), Some(typed)).unwrap();
            assert_eq!(draft.value("exclude").as_deref(), Some(typed));
            let text = draft.now.to_string();
            for comment in ["# Made by", "# why b", "# Others", "# why c", "strings"] {
                assert_eq!(text.matches(comment).count(), 1, "{typed}: {text}");
            }
        }
    }

    #[test]
    fn a_list_on_one_line_stays_on_it() {
        let text = "exclude = [\"a\", \"b\"] # both\n";
        assert_eq!(
            excluding(text, "a, b, c"),
            "exclude = [\"a\", \"b\", \"c\"] # both\n"
        );
        assert_eq!(excluding(text, "b"), "exclude = [\"b\"] # both\n");
        assert_eq!(excluding(text, "a"), "exclude = [\"a\"] # both\n");
        assert_eq!(excluding(text, "c, a"), "exclude = [\"c\", \"a\"] # both\n");
        assert_eq!(
            excluding("exclude = [\n  \"a\" # why\n]\n", "a, b"),
            "exclude = [\n  \"a\", # why\n  \"b\"\n]\n"
        );
        assert_eq!(
            excluding(&LONG.replace('\n', "\r\n"), "a, b, c, d"),
            LONG.replacen("# why c\n", "# why c\n    \"d\",\n", 1)
                .replace('\n', "\r\n")
        );
        // Twice before it is written.
        let (_tmp, mut draft) = draft(Scope::Project, Some(text));
        draft.set(key(&draft, "exclude"), Some("x, y")).unwrap();
        draft.set(key(&draft, "exclude"), Some("x, y, z")).unwrap();
        assert_eq!(
            draft.now.to_string(),
            "exclude = [\"x\", \"y\", \"z\"] # both\n"
        );
    }

    #[test]
    fn a_list_that_cannot_be_typed_is_not_changed() {
        for entry in ["a,b.py", " a"] {
            let text = format!("exclude = [\"{entry}\", \"c\"]\n");
            let (_tmp, mut draft) = draft(Scope::Project, Some(&text));
            let shown = draft.value("exclude").unwrap();
            let error = draft
                .set(key(&draft, "exclude"), Some(&format!("{shown}, d")))
                .unwrap_err();
            assert!(error.contains("in the file itself"), "{error}");
            assert!(!draft.has_changes());
            // Without a change nothing is lost, and it can still go as a whole.
            draft.set(key(&draft, "exclude"), Some(&shown)).unwrap();
            assert!(!draft.has_changes());
            draft.set(key(&draft, "exclude"), None).unwrap();
            assert_eq!(draft.value("exclude"), None);
        }
    }
}
