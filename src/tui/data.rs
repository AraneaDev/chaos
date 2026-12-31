//! What the screens show, read from the project and the saved runs. This runs beside the screen,
//! and everything that comes from outside becomes `Shown` here.

use super::text::{Shown, many, shown};
use crate::audit::{AuditRequest, list};
use crate::config::UserSettings;
use crate::ignored::{Ignored, load_ignored};
use crate::mutant::Mutant;
use crate::reopen::{Count, Reopened, reopen};
use crate::report::name;
use crate::runs::{self, Head, RunId, SavedRun, VERSION};
use crate::triage::{FilesBelow, files_in};
use crate::verify::not_reached_hint;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use tokio_util::sync::CancellationToken;

/// The files of a folder with what their newest runs say.
#[derive(Debug, Clone, Default)]
pub struct Listing {
    pub rows: Vec<Row>,
    pub notes: Vec<Shown>,
    /// Why there is no list.
    pub error: Option<Shown>,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub file: PathBuf,
    /// Relative to the folder of the app.
    pub name: Shown,
    /// Empty for the folder of the app itself.
    pub folder: Shown,
    pub known: Option<Known>,
    /// There are only runs of another version of Chaos.
    pub is_older: bool,
    /// Why it cannot be audited.
    pub off: Option<Shown>,
    /// There is nothing in it to change, so it needs no audit.
    pub is_bare: bool,
}

/// The run that the row is about.
#[derive(Debug, Clone)]
pub struct Known {
    pub run: RunId,
    pub saved_at: u64,
    pub count: Count,
    /// Only some lines were audited.
    pub is_part: bool,
    /// The file is newer than the run.
    pub is_edited: bool,
}

impl Row {
    /// Of the whole file.
    pub fn score(&self) -> Option<u8> {
        self.whole().and_then(|known| known.count.score())
    }

    pub fn whole(&self) -> Option<&Known> {
        self.known.as_ref().filter(|known| !known.is_part)
    }
}

/// Reads all of it. `earlier` is the last list: a run never changes, so its numbers are only
/// counted again when what is ignored has changed.
pub fn read_listing(folder: &Path, user: &UserSettings, stop: &CancellationToken) -> Listing {
    let below = match files_in(folder, user, stop) {
        Ok(below) => below,
        Err(error) => {
            return Listing {
                error: Some(shown(error.to_string())),
                ..Listing::default()
            };
        }
    };
    let is_bare = |file: &Path| !stop.is_cancelled() && is_bare(file, user);
    listing_of(
        folder,
        below,
        runs::below(folder),
        |id| runs::load(id).ok(),
        is_bare,
    )
}

/// Whether an audit would find nothing to change, which takes no tests to know. Only small files
/// are read for it: a list has to come quickly, and larger ones always have something.
fn is_bare(file: &Path, user: &UserSettings) -> bool {
    const SMALL: u64 = 4096;
    if !file.metadata().is_ok_and(|about| about.len() <= SMALL) {
        return false;
    }
    let request = AuditRequest {
        file: file.to_path_buf(),
        lines: None,
        diff_base: None,
        strings: None,
        max_survivors: None,
        time_limit: None,
        fresh: false,
    };
    list(&request, user).is_ok_and(|l| l.mutants.is_empty() && l.ignored.is_empty())
}

fn listing_of(
    folder: &Path,
    below: FilesBelow,
    heads: Vec<Head>,
    load: impl Fn(&RunId) -> Option<SavedRun>,
    is_bare: impl Fn(&Path) -> bool,
) -> Listing {
    let mut by_file: HashMap<&Path, Vec<&Head>> = HashMap::new();
    for head in &heads {
        by_file.entry(&head.file).or_default().push(head);
    }
    let mut ignored: HashMap<PathBuf, Ignored> = HashMap::new();
    let mut notes: Vec<Shown> = below.notes.iter().map(shown).collect();
    let mut known_of = |file: &Path| {
        let mut heads = by_file.get(file).into_iter().flatten();
        let mut of_now = heads.clone().filter(|head| head.version == VERSION);
        let newest = of_now.clone().find(|h| h.is_whole()).or(of_now.next());
        let Some(head) = newest else {
            return (None, heads.next().is_some());
        };
        let Some(run) = load(&head.id) else {
            return (None, false);
        };
        let ignored = ignored.entry(run.root.clone()).or_insert_with(|| {
            load_ignored(&run.root).unwrap_or_else(|error| {
                notes.push(shown(error.to_string()));
                Ignored::default()
            })
        });
        let name = crate::audit::shown_name(file, &run.root);
        let known = Known {
            run: head.id.clone(),
            saved_at: head.saved_at,
            count: Count::of(&run, &ignored.of_file(&name)),
            is_part: !head.is_whole(),
            is_edited: edited_at(file).is_some_and(|at| at > head.saved_at),
        };
        (Some(known), false)
    };
    let files = below.files.into_iter().map(|file| (file, None));
    let failed = (below.failed.into_iter()).map(|(file, reason)| (file, Some(shown(reason))));
    let mut rows: Vec<Row> = (files.chain(failed))
        .map(|(file, off)| {
            let (known, is_older) = known_of(&file);
            let below = file.strip_prefix(folder).unwrap_or(&file);
            let parent = below.parent().unwrap_or(Path::new(""));
            Row {
                name: shown(below.to_string_lossy()),
                folder: shown(parent.to_string_lossy()),
                is_bare: known.is_none() && off.is_none() && is_bare(&file),
                known,
                is_older,
                off,
                file,
            }
        })
        .collect();
    weakest_first(&mut rows);
    Listing {
        rows,
        notes,
        error: None,
    }
}

/// The order of a triage. Files without a score come last.
fn weakest_first(rows: &mut [Row]) {
    rows.sort_by_cached_key(|row| {
        let missed = row.whole().map_or(0, |known| known.count.missed());
        (
            row.is_bare,
            row.score().is_none(),
            row.score(),
            std::cmp::Reverse(missed),
            row.name.as_str().to_string(),
        )
    });
}

fn edited_at(file: &Path) -> Option<u64> {
    let at = file.metadata().ok()?.modified().ok()?;
    Some(at.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

/// One run with the code of now, ready to draw.
#[derive(Debug, Clone, Default)]
pub struct Detail {
    pub count: Count,
    pub score: Option<u8>,
    /// Worst first within each kind, and the kinds in the order of `Kind`.
    pub places: Vec<Place>,
    pub code: Vec<Shown>,
    /// Which lines the run is about, when it is not the whole file.
    pub limit: Option<Shown>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Survived,
    NotReached,
    Ignored,
    Gone,
    Note,
}

/// One place in the code with every change there that came out the same, or a note of the run.
#[derive(Debug, Clone)]
pub struct Place {
    pub kind: Kind,
    /// 0 for a note.
    pub line: u32,
    pub mutator: Shown,
    pub function: Shown,
    pub changes: Vec<ChangeRow>,
    /// What the tests miss, why it is ignored, or the note.
    pub words: Vec<Shown>,
}

#[derive(Debug, Clone)]
pub struct ChangeRow {
    pub number: u32,
    pub original: Shown,
    pub replacement: Shown,
    /// How many tests ran with it.
    pub tests_run: Option<usize>,
    pub edit: Option<Edit>,
}

/// What a change does to the lines of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    /// The first and the last line that change, from 1.
    pub from: usize,
    pub to: usize,
    pub after: Vec<Shown>,
}

pub fn read_detail(id: &RunId, user: &UserSettings) -> Result<Detail, Shown> {
    let run = runs::load(id).map_err(|error| shown(error.to_string()))?;
    let again = reopen(&run, user).map_err(|error| shown(error.to_string()))?;
    Ok(detail_of(&again))
}

pub fn detail_of(again: &Reopened) -> Detail {
    let report = &again.report;
    let change = |number: u32, original: &str, replacement: &str| {
        let mutant = again.mutants.get(&number);
        ChangeRow {
            number,
            original: one_line(original),
            replacement: one_line(replacement),
            tests_run: again.tests_run.get(&number).copied(),
            edit: mutant.map(|mutant| edit_of(&again.source, mutant)),
        }
    };
    let mut places: Vec<Place> = Vec::new();
    for s in &report.survivors {
        let changes = s.numbers.iter().zip(&s.replacements);
        places.push(Place {
            kind: Kind::Survived,
            line: s.line,
            mutator: name(s.mutator).into(),
            function: shown(&s.function),
            changes: changes.map(|(n, to)| change(*n, &s.original, to)).collect(),
            words: s.hints.iter().map(shown).collect(),
        });
    }
    // One entry per place, as the survivors have it.
    let mut add = |kind, line, mutator, function: &str, row: ChangeRow, words: Shown| {
        let mutator: Shown = name(mutator).into();
        let function = shown(function);
        let same = places.last_mut().filter(|p| {
            (p.kind, p.line, &p.mutator, &p.function) == (kind, line, &mutator, &function)
                && p.changes[0].original == row.original
                && p.words[0] == words
        });
        match same {
            Some(place) => place.changes.push(row),
            None => places.push(Place {
                kind,
                line,
                mutator,
                function,
                changes: vec![row],
                words: vec![words],
            }),
        }
    };
    for u in &report.not_reached_mutants {
        let hint = again.mutants.get(&u.number).map_or("", not_reached_hint);
        let row = change(u.number, &u.original, &u.replacement);
        add(
            Kind::NotReached,
            u.line,
            u.mutator,
            &u.function,
            row,
            hint.into(),
        );
    }
    for i in &report.ignored_mutants {
        let row = change(i.number, &i.original, &i.replacement);
        add(
            Kind::Ignored,
            i.line,
            i.mutator,
            &i.function,
            row,
            shown(&i.reason),
        );
    }
    for g in &again.gone {
        let row = change(g.number, &g.original, &g.replacement);
        let words = "This code is gone or written otherwise since the audit.".into();
        add(Kind::Gone, g.line, g.mutator, &g.function, row, words);
    }
    let not_scored = report.not_scored.reasons.iter();
    let not_scored =
        not_scored.map(|r| format!("{} {}: {}", many(r.count, "change"), r.kind, r.reason));
    for note in not_scored.chain(report.notes.iter().cloned()) {
        places.push(Place {
            kind: Kind::Note,
            line: 0,
            mutator: Shown::default(),
            function: Shown::default(),
            changes: Vec::new(),
            words: vec![one_line(&note)],
        });
    }
    let lines = report.lines.as_ref().or(report.changed_lines.as_ref());
    let is_part = report.lines.is_some() || report.diff_base.is_some();
    let limit = is_part.then(|| {
        let lines = lines.into_iter().flatten().map(|l| match l.from == l.to {
            true => l.from.to_string(),
            false => format!("{}-{}", l.from, l.to),
        });
        let lines: Vec<String> = lines.collect();
        shown(match lines.is_empty() {
            true => "only what changed".to_string(),
            false => format!("only lines {}", lines.join(", ")),
        })
    });
    Detail {
        count: Count {
            caught: report.killed,
            timed_out: report.timed_out,
            survived: report.survived,
            not_reached: report.not_reached,
            ignored: report.not_scored.ignored,
            no_result: report.not_scored.total - report.not_scored.ignored,
        },
        score: report.score,
        places,
        code: again.source.lines().map(shown).collect(),
        limit,
    }
}

/// Text that can have line ends, on one line.
fn one_line(text: &str) -> Shown {
    shown(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn edit_of(source: &str, mutant: &Mutant) -> Edit {
    let (start, end) = (mutant.span.start, mutant.span.end);
    let line_start = source[..start].rfind('\n').map_or(0, |at| at + 1);
    let line_end = source[end..].find('\n').map_or(source.len(), |at| end + at);
    let first = source[..start].matches('\n').count() + 1;
    let after = [
        &source[line_start..start],
        &mutant.replacement,
        &source[end..line_end],
    ]
    .concat();
    Edit {
        from: first,
        to: first + source[start..end].matches('\n').count(),
        after: after.lines().map(shown).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The first part of a run of `file`, of some lines when `is_part`.
    fn head(id: &str, file: &Path, saved_at: u64, version: u32, is_part: bool) -> Head {
        let lines = is_part.then(|| json!([{"from": 1, "to": 2}]));
        let head = json!({
            "version": version, "id": id, "saved_at": saved_at, "file": file,
            "limit": {"lines": lines, "diff_base": null, "changed_lines": null},
        });
        serde_json::from_value(head).unwrap()
    }

    #[test]
    fn each_file_has_its_newest_whole_run() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().canonicalize().unwrap();
        let names = ["whole.py", "part.py", "older.py", "never.py", "lib/new.py"];
        let files = names.map(|name| folder.join(name));
        std::fs::create_dir(folder.join("lib")).unwrap();
        for file in &files {
            std::fs::write(file, "a = 1\n").unwrap();
        }
        let now = edited_at(&files[0]).unwrap();
        // The newest first, as `runs::below` gives them.
        let heads = vec![
            head("aaaaa1", &files[0], now + 9, VERSION, true),
            head("aaaaa2", &files[0], now + 5, VERSION, false),
            head("aaaaa3", &files[0], now + 1, VERSION, false),
            head("aaaaa4", &files[1], now + 1, VERSION, true),
            head("aaaaa5", &files[2], now + 1, VERSION - 1, false),
            head("aaaaa6", &files[4], now - 60, VERSION, false),
        ];
        let load = |id: &RunId| {
            let whole = crate::reopen::tests::run_of(&folder, id);
            Some(whole)
        };
        let below = FilesBelow {
            files: files.to_vec(),
            failed: vec![(folder.join("off.php"), "PHP is off".into())],
            notes: vec!["A note.".into()],
        };
        let bare = |file: &Path| file.ends_with("never.py") || file.ends_with("whole.py");
        let listing = listing_of(&folder, below, heads, load, bare);
        let row = |name: &str| {
            let mut rows = listing.rows.iter();
            rows.find(|row| row.name.as_str() == name).unwrap()
        };
        let known = |name: &str| {
            let known = row(name).known.as_ref();
            known.map(|k| (k.run.to_string(), k.is_part, k.is_edited))
        };
        assert_eq!(known("whole.py"), Some(("aaaaa2".into(), false, false)));
        assert_eq!(known("part.py"), Some(("aaaaa4".into(), true, false)));
        assert_eq!(known("lib/new.py"), Some(("aaaaa6".into(), false, true)));
        assert_eq!((known("older.py"), row("older.py").is_older), (None, true));
        assert_eq!((known("never.py"), row("never.py").is_older), (None, false));
        // One with a run has something, whatever the file has now.
        assert!(row("never.py").is_bare && !row("whole.py").is_bare);
        assert_eq!(listing.rows.last().unwrap().name.as_str(), "never.py");
        assert_eq!(row("lib/new.py").folder.as_str(), "lib");
        assert_eq!(row("off.php").off, Some("PHP is off".into()));
        assert!(row("part.py").score().is_none() && row("whole.py").score().is_some());
        assert_eq!(listing.notes, ["A note.".into()]);
    }

    #[test]
    fn a_file_without_a_change_is_bare() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().canonicalize().unwrap();
        let is_bare = |text: &str| {
            let file = folder.join("a.py");
            std::fs::write(&file, text).unwrap();
            let user = UserSettings {
                allowed_folders: vec![folder.clone()],
                allow_project_commands: false,
                languages_off: Vec::new(),
                host: crate::host::HostCheck::default(),
            };
            super::is_bare(&file, &user)
        };
        assert!(is_bare("") && is_bare("import os\n"));
        assert!(!is_bare("a = 1 + b\n"));
        assert!(
            !is_bare("def f(:\n"),
            "an audit tells what is wrong with it"
        );
        assert!(
            !is_bare(&"# long\n".repeat(700)),
            "only small files are read"
        );
    }

    #[test]
    fn a_change_is_shown_in_its_lines() {
        let source = "a = 1\nif (a >\n    2):\n    b()\n";
        let mutant = |original: &str, replacement: &str| {
            let start = source.find(original).unwrap();
            Mutant {
                id: 1,
                mutator: crate::mutant::Mutator::Boundary,
                line: 2,
                column: 1,
                function: "f".into(),
                original: original.into(),
                replacement: replacement.into(),
                span: crate::mutant::Span {
                    start,
                    end: start + original.len(),
                },
                place: crate::mutant::Place::Expression,
                default_value: false,
                compared: None,
                written: None,
            }
        };
        let edit = edit_of(source, &mutant("a >\n    2", "a >= 2"));
        assert_eq!((edit.from, edit.to), (2, 3));
        assert_eq!(edit.after, ["if (a >= 2):".into()]);
        let edit = edit_of(source, &mutant("1", "2\n+ 3"));
        assert_eq!((edit.from, edit.to, edit.after.len()), (1, 1, 2));
    }
}
