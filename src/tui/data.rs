//! What the screens show, read from the project and the saved runs. This runs beside the screen,
//! and everything that comes from outside becomes `Shown` here.

use super::paint::{Line, Tones, paint};
use super::says;
use super::text::{Shown, many, shown};
use crate::audit::has_changes;
use crate::config::{Settings, UserSettings, load_settings};
use crate::fingerprint::{of_bytes, of_text};
use crate::ignored::{Ignored, load_ignored};
use crate::left_out::Named;
use crate::mutant::{self as code, Mutant};
use crate::project::Language;
use crate::python::instrument::decode_source;
use crate::reopen::{Count, Reopened, reopen};
use crate::report::{covered_line, failing, language_of, rank};
use crate::runs::{self, Head, RunId, SavedRun, VERSION};
use crate::triage::{FilesBelow, files_in};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

/// The files of a folder with what their newest runs say.
#[derive(Debug, Clone, Default)]
pub struct Listing {
    pub rows: Vec<Row>,
    /// Why files have no score.
    pub problems: Vec<Shown>,
    pub notes: Vec<Shown>,
    /// How many files are left out of it, such as tests. The notes say why.
    pub left_out: usize,
    /// The runs have not been counted yet, so no row says anything of an audit.
    pub is_early: bool,
    /// Why there is no list.
    pub error: Option<Shown>,
    /// That error is about the settings of the user.
    pub is_refused: bool,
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
    /// The file is not what the run was about.
    pub is_edited: bool,
    /// Why the run cannot be counted.
    pub problem: Option<Shown>,
}

impl Row {
    /// Of the whole file.
    pub fn score(&self) -> Option<u8> {
        self.whole().and_then(|known| known.count.score())
    }

    pub fn whole(&self) -> Option<&Known> {
        let known = self.known.as_ref();
        known.filter(|known| !known.is_part && known.problem.is_none())
    }
}

/// What is remembered between two looks at the folder.
#[derive(Default)]
pub struct Memory {
    /// A run never changes, so its first part is read once.
    heads: HashMap<RunId, Option<Head>>,
    /// The files of the last list with the project of each, and the run that it showed.
    told: HashMap<PathBuf, (PathBuf, Option<RunId>)>,
    /// The size and the time of what is ignored in each project, when it was last read.
    ignored: HashMap<PathBuf, Stamp>,
}

/// Nothing without the file.
type Stamp = Option<(u64, SystemTime)>;

/// Of what is ignored in the project.
fn stamp(root: &Path) -> Stamp {
    let about = root.join(crate::ignored::FILE).metadata().ok()?;
    Some((about.len(), about.modified().ok()?))
}

/// Reads the files of the folder and what their runs say. The first time `events` gets the files
/// before the runs have been counted.
pub fn read_listing(
    folder: &Path,
    user: &UserSettings,
    stop: &CancellationToken,
    memory: &mut Memory,
    early: impl FnOnce(Listing),
) -> Listing {
    let below = match files_in(folder, user, stop) {
        Ok(below) => below,
        Err(error) => {
            return Listing {
                error: Some(shown(error.to_string())),
                ..Listing::default()
            };
        }
    };
    if memory.told.is_empty() {
        early(Listing {
            is_early: true,
            ..listing_of(folder, &below, Vec::new(), |_| None)
        });
    }
    // Before they are read: what is written in between is then seen by the next look.
    let roots = below.files.iter().map(|(_, root)| root);
    let roots: HashSet<&PathBuf> = roots.collect();
    memory.ignored = (roots.into_iter())
        .map(|root| (root.clone(), stamp(root)))
        .collect();
    let heads = runs::below(folder, &mut memory.heads);
    let listing = listing_of(folder, &below, heads, |id| runs::load(id).ok());
    let run_of = |row: &Row| row.known.as_ref().map(|known| known.run.clone());
    let runs = listing.rows.iter().map(|row| (&row.file, run_of(row)));
    let mut runs: HashMap<&PathBuf, Option<RunId>> = runs.collect();
    memory.told = (below.files.into_iter())
        .map(|(file, root)| {
            let run = runs.remove(&file).flatten();
            (file, (root, run))
        })
        .collect();
    listing
}

/// What is new of some files.
#[derive(Debug, Clone, Default)]
pub struct Fresh {
    pub rows: Vec<(PathBuf, Option<Known>, bool)>,
    pub problems: Vec<Shown>,
}

/// Reads what the runs say of these files, or of those that have another run than the last list
/// showed. Nothing when a run is of a file that was not in the list, which has to be read again.
pub fn read_fresh(folder: &Path, files: Option<&[PathBuf]>, memory: &mut Memory) -> Option<Fresh> {
    let before: HashSet<RunId> = memory.heads.keys().cloned().collect();
    let heads = runs::below(folder, &mut memory.heads);
    let mut runs = Runs::of(&heads, |id| runs::load(id).ok());
    if files.is_none() {
        let is_of_no_row = |head: &Head| {
            !before.contains(&head.id)
                && !memory.told.contains_key(&head.file)
                && head.file.exists()
        };
        if heads.iter().any(is_of_no_row) {
            return None;
        }
    }
    let mut others = HashSet::new();
    for (root, then) in &mut memory.ignored {
        let now = stamp(root);
        if now != std::mem::replace(then, now) {
            others.insert(root.clone());
        }
    }
    // What is ignored in a project counts for all its files.
    let is_new = |(file, (root, run)): &(&PathBuf, &(PathBuf, Option<RunId>))| {
        let is_other = || runs.newest(file).map(|head| &head.id) != run.as_ref();
        files.map_or_else(is_other, |files| files.contains(file))
            || run.is_some() && others.contains(root)
    };
    let told = memory.told.iter().filter(is_new);
    let files: Vec<PathBuf> = told.map(|(file, _)| file.clone()).collect();
    let mut fresh = Fresh::default();
    for file in files {
        let (known, is_older) = runs.known(&file);
        if let Some((_, run)) = memory.told.get_mut(&file) {
            *run = known.as_ref().map(|known| known.run.clone());
        }
        fresh.rows.push((file, known, is_older));
    }
    fresh.problems = runs.problems;
    Some(fresh)
}

/// Whether an audit of a file would find nothing to change, which takes no tests to know. It is
/// remembered for as long as the file stays the same.
#[derive(Default)]
pub struct Bare {
    known: HashMap<PathBuf, (u64, Option<SystemTime>, bool)>,
}

impl Bare {
    /// Those of `files` that have nothing to change. Each comes with its project.
    pub fn among(
        &mut self,
        files: impl Iterator<Item = (PathBuf, PathBuf)>,
        stop: &CancellationToken,
    ) -> Vec<PathBuf> {
        let mut settings: HashMap<PathBuf, Option<Settings>> = HashMap::new();
        let mut bare = Vec::new();
        for (file, root) in files {
            if stop.is_cancelled() {
                break;
            }
            if self.is_bare(&file, &root, &mut settings) {
                bare.push(file);
            }
        }
        bare
    }

    /// Only small files are read for it: a list has to come quickly, and larger ones always have
    /// something.
    fn is_bare(
        &mut self,
        file: &Path,
        root: &Path,
        settings: &mut HashMap<PathBuf, Option<Settings>>,
    ) -> bool {
        const SMALL: u64 = 4096;
        let Ok(about) = file.metadata() else {
            return false;
        };
        if about.len() > SMALL {
            return false;
        }
        let at = about.modified().ok();
        if let Some((size, then, is_bare)) = self.known.get(file)
            && (*size, *then) == (about.len(), at)
        {
            return *is_bare;
        }
        let settings = settings
            .entry(root.to_path_buf())
            .or_insert_with(|| load_settings(root).ok());
        let (Some(settings), Some(language)) = (settings, Language::of(file)) else {
            return false;
        };
        let is_bare = has_changes(file, language, settings).is_ok_and(|has| !has);
        let known = (about.len(), at, is_bare);
        self.known.insert(file.to_path_buf(), known);
        is_bare
    }

    /// Other settings can make other changes.
    pub fn forget(&mut self) {
        self.known.clear();
    }
}

impl Memory {
    /// Whether something else has changed what is ignored since it was read.
    pub fn has_other_ignored(&self) -> bool {
        let mut ignored = self.ignored.iter();
        ignored.any(|(root, then)| stamp(root) != *then)
    }

    /// The files that no run says anything of, with their projects.
    pub fn without_a_run(&self) -> Vec<(PathBuf, PathBuf)> {
        let told = self.told.iter().filter(|(_, (_, run))| run.is_none());
        told.map(|(file, (root, _))| (file.clone(), root.clone()))
            .collect()
    }
}

/// The runs of a folder by file, and what is ignored in each project.
struct Runs<'a, Load> {
    by_file: HashMap<&'a Path, Vec<&'a Head>>,
    ignored: HashMap<PathBuf, Result<Ignored, Shown>>,
    load: Load,
    problems: Vec<Shown>,
}

impl<'a, Load: Fn(&RunId) -> Option<SavedRun>> Runs<'a, Load> {
    fn of(heads: &'a [Head], load: Load) -> Runs<'a, Load> {
        let mut by_file: HashMap<&Path, Vec<&Head>> = HashMap::new();
        for head in heads {
            by_file.entry(&head.file).or_default().push(head);
        }
        Runs {
            by_file,
            ignored: HashMap::new(),
            load,
            problems: Vec::new(),
        }
    }

    /// The newest of the whole file, or else of a part of it.
    fn newest(&self, file: &Path) -> Option<&'a Head> {
        let heads = self.by_file.get(file).into_iter().flatten().copied();
        let mut of_now = heads.filter(|head| head.version == VERSION);
        of_now.clone().find(|h| h.is_whole()).or(of_now.next())
    }

    /// What is known of the file, or whether there is only a run of another version.
    fn known(&mut self, file: &Path) -> (Option<Known>, bool) {
        let Some(head) = self.newest(file) else {
            return (None, self.by_file.contains_key(file));
        };
        let Some(run) = (self.load)(&head.id) else {
            return (None, false);
        };
        let ignored = self.ignored.entry(run.root.clone()).or_insert_with(|| {
            load_ignored(&run.root).map_err(|error| {
                let error = shown(error.to_string());
                self.problems.push(error.clone());
                error
            })
        });
        let name = crate::audit::shown_name(file, &run.root);
        let (count, problem) = match ignored {
            Ok(ignored) => (Count::of(&run, &ignored.of_file(&name)), None),
            Err(error) => (Count::default(), Some(error.clone())),
        };
        let known = Known {
            run: head.id.clone(),
            saved_at: head.saved_at,
            count,
            is_part: !head.is_whole(),
            is_edited: is_edited(file, head),
            problem,
        };
        (Some(known), false)
    }
}

/// Whether the file is not what was audited. A run without a hash only says when it was saved.
fn is_edited(file: &Path, head: &Head) -> bool {
    match &head.source {
        Some(source) => std::fs::read(file).is_ok_and(|now| {
            let is_same = decode_source(&now).is_ok_and(|now| of_text(&now) == *source);
            !is_same && of_bytes(&now) != *source
        }),
        None => edited_at(file).is_some_and(|at| at > head.saved_at),
    }
}

fn listing_of(
    folder: &Path,
    below: &FilesBelow,
    heads: Vec<Head>,
    load: impl Fn(&RunId) -> Option<SavedRun>,
) -> Listing {
    let mut runs = Runs::of(&heads, load);
    let files = below.files.iter().map(|(file, _)| (file, None));
    let failed = (below.failed.iter()).map(|(file, reason)| (file, Some(shown(reason))));
    let mut rows: Vec<Row> = (files.chain(failed))
        .map(|(file, off)| {
            let (known, is_older) = runs.known(file);
            let below = file.strip_prefix(folder).unwrap_or(file);
            let parent = below.parent().unwrap_or(Path::new(""));
            Row {
                name: shown(below.to_string_lossy()),
                folder: shown(parent.to_string_lossy()),
                is_bare: false,
                known,
                is_older,
                off,
                file: file.clone(),
            }
        })
        .collect();
    weakest_first(&mut rows);
    Listing {
        rows,
        problems: runs.problems,
        notes: below.notes.iter().map(shown).collect(),
        left_out: below.left_out,
        ..Listing::default()
    }
}

/// The order of a triage. Files without a score come last, unless they have possible weak spots.
pub fn weakest_first(rows: &mut [Row]) {
    rows.sort_by_cached_key(|row| {
        let count = row.whole().map(|known| known.count).unwrap_or_default();
        (
            row.is_bare,
            row.score().is_none() && count.possible == 0,
            row.whole().and(count.lowest_score()),
            Reverse(count.missed()),
            Reverse(count.possible),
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
    /// What was missed comes first, by function: see `by_function`. The others follow in the
    /// order of `Kind`.
    pub places: Vec<Place>,
    /// The code of now, and its lines as they are drawn.
    pub source: String,
    pub tones: Tones,
    pub code: Vec<Line>,
    /// Which lines the run is about, when it is not the whole file.
    pub limit: Option<Shown>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Survived,
    NotReached,
    /// Only a test that was left out could notice it: a possible weak spot.
    Possible,
    Ignored,
    /// Its code is still there, but this change is not made in it any more.
    Unknown,
    Gone,
    Note,
}

/// What is wrong on one line without a test that notices it, with every change that does it, or a
/// note of the run.
#[derive(Debug, Clone)]
pub struct Place {
    pub kind: Kind,
    /// 0 for a note.
    pub line: u32,
    pub function: Shown,
    /// What the changes do, in plain words.
    pub says: Shown,
    pub changes: Vec<ChangeRow>,
    /// Why it is ignored or has no result, or the note.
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
    /// The test that is missing.
    pub test: Shown,
}

/// What a change does to the lines of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    /// The first and the last line that change, from 1.
    pub from: usize,
    pub to: usize,
    pub span: Range<usize>,
    pub replacement: String,
    pub tones: Tones,
}

impl Detail {
    /// Gives the code and every change in it their colours.
    pub fn paint(&mut self, file: &Path) {
        let changes = self.places.iter_mut().flat_map(|place| &mut place.changes);
        let mut edits: Vec<_> = changes.filter_map(|change| change.edit.as_mut()).collect();
        let pieces: Vec<&str> = edits.iter().map(|edit| edit.replacement.as_str()).collect();
        let (tones, of_pieces) = paint(file, &self.source, &pieces);
        for (edit, of_piece) in edits.iter_mut().zip(of_pieces) {
            edit.tones = of_piece;
        }
        self.code = tones.lines(&self.source);
        self.tones = tones;
    }
}

impl Edit {
    /// The lines as they are with the change. Made when they are drawn: kept for each change
    /// they would take the square of a long line.
    pub fn after(&self, source: &str, tones: &Tones) -> Vec<Line> {
        tones.lines_with(source, &self.span, &self.replacement, &self.tones)
    }
}

pub fn read_detail(id: &RunId, user: &UserSettings) -> Result<Detail, Shown> {
    let run = runs::load(id).map_err(|error| shown(error.to_string()))?;
    let again = reopen(&run, user).map_err(|error| shown(error.to_string()))?;
    Ok(detail_of(&again))
}

pub fn detail_of(again: &Reopened) -> Detail {
    let report = &again.report;
    let language = language_of(&report.file);
    let around = says::Around {
        source: &again.source,
        language,
    };
    let row = |number: u32, original: &str, replacement: &str| {
        let mutant = again.mutants.get(&number);
        ChangeRow {
            number,
            original: one_line(original),
            replacement: one_line(replacement),
            tests_run: again.tests_run.get(&number).copied(),
            edit: mutant.map(|mutant| edit_of(&again.source, mutant)),
            test: Shown::default(),
        }
    };
    let mut places = by_function(again, language);
    let mut add = |place: Place| {
        let same = places.last_mut().filter(|p| {
            let what = |p: &Place| (p.kind, p.line, p.function.clone(), p.words.clone());
            p.says == place.says && what(p) == what(&place)
        });
        match same {
            Some(same) => same.changes.extend(place.changes),
            None => places.push(place),
        }
    };
    for spot in &report.possible_weak_spots {
        let mutant = again.mutants.get(&spot.number);
        let says = mutant.map(|mutant| shown(says::mistake(mutant, around)));
        let mut change = row(spot.number, &spot.original, &spot.replacement);
        let tests = Named {
            names: spot.left_out_tests.clone(),
            more: spot.left_out_tests_more,
        };
        change.test = shown(format!("Repair {} first.", tests.shown()));
        add(Place {
            kind: Kind::Possible,
            line: spot.line,
            function: shown(&spot.function),
            says: says.unwrap_or_else(|| plainly(&change)),
            changes: vec![change],
            words: vec![one_line(&spot.why)],
        });
    }
    for i in &report.ignored_mutants {
        let mutant = again.mutants.get(&i.number);
        let change = row(i.number, &i.original, &i.replacement);
        let says = mutant.map(|mutant| shown(says::mistake(mutant, around)));
        add(Place {
            kind: Kind::Ignored,
            line: i.line,
            function: shown(&i.function),
            says: says.unwrap_or_else(|| plainly(&change)),
            changes: vec![change],
            words: vec![shown(&i.reason)],
        });
    }
    for u in &again.unknown {
        let change = row(u.change.number, &u.change.original, &u.change.replacement);
        add(Place {
            kind: Kind::Unknown,
            line: u.change.line,
            function: shown(&u.change.function),
            says: plainly(&change),
            changes: vec![change],
            words: vec![one_line(&format!("{}.", u.reason))],
        });
    }
    for g in &again.gone {
        let change = row(g.number, &g.original, &g.replacement);
        add(Place {
            kind: Kind::Gone,
            line: g.line,
            function: shown(&g.function),
            says: plainly(&change),
            changes: vec![change],
            words: vec!["This code is gone or written otherwise since the audit.".into()],
        });
    }
    let not_scored = report.not_scored.reasons.iter();
    let not_scored =
        not_scored.map(|r| format!("{} {}: {}", many(r.count, "mistake"), r.kind, r.reason));
    let covered = (report.covered > 0).then(|| covered_line(report.covered));
    let failing = (!report.failing_tests.is_empty()).then(|| failing(&report.failing_tests));
    for note in (failing.into_iter())
        .chain(not_scored)
        .chain(covered)
        .chain(report.notes.iter().cloned())
    {
        places.push(Place {
            kind: Kind::Note,
            line: 0,
            function: Shown::default(),
            says: Shown::default(),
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
    let mut detail = Detail {
        count: Count {
            caught: report.killed,
            timed_out: report.timed_out,
            survived: report.survived,
            not_reached: report.not_reached,
            possible: report.possible,
            ignored: report.not_scored.ignored,
            no_result: report.not_scored.total - report.not_scored.ignored,
            not_started: report.not_started(),
        },
        score: report.score,
        places,
        source: again.source.clone(),
        limit,
        ..Detail::default()
    };
    detail.paint(Path::new(&report.file));
    detail
}

/// For a change that is not made any more: only its code is known.
fn plainly(change: &ChangeRow) -> Shown {
    let text = |code: &Shown| code.cut(30).as_str().to_string();
    shown(match change.replacement.is_empty() {
        true => format!("{} can be left out", text(&change.original)),
        false => format!(
            "{} can be {}",
            text(&change.original),
            text(&change.replacement)
        ),
    })
}

/// What was missed: a function with tests before the top of the file, and those last that no test
/// gets to. The one with the most comes first, and in it the line with the worst.
fn by_function(again: &Reopened, language: Language) -> Vec<Place> {
    let report = &again.report;
    let around = says::Around {
        source: &again.source,
        language,
    };
    let missed: HashSet<u32> = (report.survivors.iter())
        .flat_map(|survivor| survivor.numbers.iter().copied())
        .collect();
    let not_run: HashSet<u32> = report
        .not_reached_mutants
        .iter()
        .map(|u| u.number)
        .collect();
    let ignored: HashSet<u32> = report.ignored_mutants.iter().map(|i| i.number).collect();
    let mut functions: HashMap<&str, Vec<&Mutant>> = HashMap::new();
    // The ones with a test that noticed something in them.
    let mut has_tests: HashSet<&str> = HashSet::new();
    for (number, mutant) in &again.mutants {
        if missed.contains(number) || not_run.contains(number) {
            functions.entry(&mutant.function).or_default().push(mutant);
        }
        if !not_run.contains(number) && !ignored.contains(number) {
            has_tests.insert(&mutant.function);
        }
    }
    let mut functions: Vec<(&str, Vec<&Mutant>)> = functions.into_iter().collect();
    functions.sort_by_cached_key(|(name, mutants)| {
        let count = mutants.iter().filter(|m| missed.contains(&m.id)).count();
        let part = match has_tests.contains(name) {
            true => usize::from(says::called(name).is_none()),
            false => 2,
        };
        let first = mutants.iter().map(|m| m.line).min();
        (
            part,
            Reverse((count, mutants.len())),
            first,
            name.to_string(),
        )
    });
    let places = functions.into_iter().flat_map(|(name, mut mutants)| {
        let is_missed = |mutant: &Mutant| missed.contains(&mutant.id);
        let mut worst: HashMap<u32, usize> = HashMap::new();
        for mutant in mutants.iter().filter(|m| is_missed(m)) {
            let rank = rank(mutant.mutator);
            let worst = worst.entry(mutant.line).or_insert(rank);
            *worst = rank.min(*worst);
        }
        mutants.sort_by_key(|m| {
            let of_line = is_missed(m).then(|| (worst[&m.line], m.line, rank(m.mutator)));
            (!is_missed(m), of_line, m.line, m.column, m.id)
        });
        let is_whole = !has_tests.contains(name);
        // Only a body that no test runs says that nothing calls it.
        let is_uncalled = is_whole
            && (mutants.iter()).any(|m| {
                matches!(m.place, code::Place::FunctionBody { .. }) && says::is_own_body(m, around)
            });
        let mut places: Vec<Place> = Vec::new();
        for mutant in mutants {
            let (kind, says, test) = match is_missed(mutant) {
                true => (
                    Kind::Survived,
                    shown(says::mistake(mutant, around)),
                    says::test(mutant, around),
                ),
                false => {
                    let says = match is_uncalled {
                        true => "no test calls this function",
                        false => "no test gets here",
                    };
                    let test = says::first_test(mutant, is_uncalled, around);
                    (Kind::NotReached, says.into(), test)
                }
            };
            let change = ChangeRow {
                number: mutant.id,
                original: one_line(&mutant.original),
                replacement: one_line(&mutant.replacement),
                tests_run: again.tests_run.get(&mutant.id).copied(),
                edit: Some(edit_of(&again.source, mutant)),
                test: shown(test),
            };
            let same = places.iter_mut().find(|place| {
                let is_near = place.line == mutant.line || is_whole;
                place.kind == kind && is_near && place.says == says
            });
            match same {
                Some(place) => place.changes.push(change),
                None => places.push(Place {
                    kind,
                    line: mutant.line,
                    function: shown(name),
                    says,
                    changes: vec![change],
                    words: Vec::new(),
                }),
            }
        }
        places
    });
    places.collect()
}

/// Text that can have line ends, on one line.
fn one_line(text: &str) -> Shown {
    shown(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn edit_of(source: &str, mutant: &Mutant) -> Edit {
    let (start, end) = (mutant.span.start, mutant.span.end);
    let first = source[..start].matches('\n').count() + 1;
    Edit {
        from: first,
        to: first + source[start..end].matches('\n').count(),
        span: start..end,
        replacement: mutant.replacement.clone(),
        tones: Tones::default(),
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
            files: files.map(|file| (file, folder.clone())).to_vec(),
            failed: vec![(folder.join("off.php"), "PHP is off".into())],
            notes: vec!["A note.".into()],
            left_out: 0,
        };
        let listing = listing_of(&folder, &below, heads, load);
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
        assert_eq!(row("lib/new.py").folder.as_str(), "lib");
        assert_eq!(row("off.php").off, Some("PHP is off".into()));
        assert!(row("part.py").score().is_none() && row("whole.py").score().is_some());
        assert_eq!(listing.notes, ["A note.".into()]);
    }

    #[test]
    fn a_file_without_a_change_is_bare() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().canonicalize().unwrap();
        // One memory for all: a file with another size or date is read again.
        let mut bare = Bare::default();
        let mut is_bare = |text: &str| {
            let file = folder.join("a.py");
            std::fs::write(&file, text).unwrap();
            let files = vec![(file, folder.clone())];
            !bare
                .among(files.into_iter(), &CancellationToken::new())
                .is_empty()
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
                answer: None,
                default_value: false,
                compared: None,
                written: None,
            }
        };
        let edit = edit_of(source, &mutant("a >\n    2", "a >= 2"));
        assert_eq!((edit.from, edit.to), (2, 3));
        assert_eq!(
            edit.after(source, &Tones::default())[0].text(),
            "if (a >= 2):"
        );
        let edit = edit_of(source, &mutant("1", "2\n+ 3"));
        assert_eq!(
            (
                edit.from,
                edit.to,
                edit.after(source, &Tones::default()).len()
            ),
            (1, 1, 2)
        );
    }

    #[test]
    fn a_broken_ignore_file_leaves_no_score() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().canonicalize().unwrap();
        let file = folder.join("whole.py");
        std::fs::write(&file, "a = 1\n").unwrap();
        std::fs::create_dir(folder.join(".chaos")).unwrap();
        std::fs::write(folder.join(".chaos/ignored.json"), "{").unwrap();
        let below = FilesBelow {
            files: vec![(file.clone(), folder.clone())],
            failed: Vec::new(),
            notes: Vec::new(),
            left_out: 0,
        };
        let heads = vec![head("aaaaa1", &file, 9, VERSION, false)];
        let load = |id: &RunId| Some(crate::reopen::tests::run_of(&folder, id));
        let listing = listing_of(&folder, &below, heads, load);
        assert_eq!(listing.rows[0].score(), None);
        assert_eq!(listing.problems.len(), 1);
        assert!(listing.problems[0].as_str().contains("ignored.json"));
    }
}
