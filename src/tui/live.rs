//! What a running audit has found so far. The saved run says how it was in the end: until then an
//! outcome can still change, and then it changes here too.

use super::data::Kind;
use super::says;
use super::text::{Shown, shown};
use crate::listen;
use crate::mutant::{Mutant, Mutator, Outcome, Place};
use crate::project::Language;
use crate::reopen::Count;
use crate::schedule::reason;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

/// What the audit tells, as the screen gets it.
#[derive(Debug, Clone)]
pub enum Heard {
    Begins(Box<Begun>),
    StartsOver,
    Outcome(u32, Seen),
    /// No test got to these so far.
    Unreached(Vec<u32>),
    Trying(u32),
}

#[derive(Debug, Clone)]
pub struct Begun {
    pub source: String,
    pub language: Language,
    pub mutants: Vec<Mutant>,
    pub known: Vec<(u32, Seen)>,
}

/// An outcome, without what the screen has no use for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Caught,
    TimedOut,
    Missed,
    NotReached,
    /// A possible weak spot: only a test that was left out could notice it.
    Possible,
    /// It has no result.
    Nothing,
    /// It has no result, because nothing could be started for it.
    NoStart,
}

impl From<&Outcome> for Seen {
    fn from(outcome: &Outcome) -> Seen {
        match outcome {
            Outcome::Killed { .. } => Seen::Caught,
            Outcome::TimedOut => Seen::TimedOut,
            Outcome::Survived { .. } => Seen::Missed,
            Outcome::NotReached => Seen::NotReached,
            Outcome::Possible { .. } => Seen::Possible,
            Outcome::NotMeasured { reason } if reason::is_no_start(reason) => Seen::NoStart,
            Outcome::NotMeasured { .. } | Outcome::NotRun { .. } => Seen::Nothing,
        }
    }
}

impl From<&listen::Begun<'_>> for Begun {
    fn from(begun: &listen::Begun<'_>) -> Begun {
        let known = begun.known.iter();
        Begun {
            source: begun.source.to_string(),
            language: begun.language,
            mutants: begun.mutants.iter().map(|&m| m.clone()).collect(),
            known: known.map(|(id, outcome)| (*id, outcome.into())).collect(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Live {
    changes: BTreeMap<u32, Change>,
    known: Vec<(u32, Seen)>,
    /// Each with a number that says which one is newer.
    outcomes: BTreeMap<u32, (Seen, usize)>,
    heard: usize,
    /// What the first run did not get to, and has no outcome of its own yet.
    unsure: BTreeSet<u32>,
    /// The tests run with a change that has an outcome already.
    is_again: bool,
    now: Option<u32>,
    /// What `found` gives, until an outcome changes it.
    found: OnceLock<Vec<Found>>,
}

#[derive(Debug, Clone)]
struct Change {
    line: u32,
    mutator: Mutator,
    replacement: String,
    function: String,
    /// The same as `shipping()`.
    called: Shown,
    says: Shown,
    /// `20 -> 21`
    text: Shown,
    is_whole_body: bool,
}

/// One row of what was found: every mistake on a line that comes to the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub kind: Kind,
    pub line: u32,
    /// As `shipping()`.
    pub function: Shown,
    pub says: Shown,
    pub count: usize,
}

impl Found {
    pub fn is_same(&self, other: &Found) -> bool {
        self.kind == other.kind
            && self.line == other.line
            && self.function == other.function
            && self.says == other.says
    }
}

/// Rows with the newest outcome in each. The same one twice is one row that counts two.
#[derive(Default)]
struct Rows<'a> {
    all: Vec<(usize, Found)>,
    places: HashMap<(u32, &'a str, &'a str), usize>,
}

impl<'a> Rows<'a> {
    fn add(&mut self, change: &'a Change, line: u32, says: &'a str, order: usize) {
        let place = *(self.places)
            .entry((line, change.called.as_str(), says))
            .or_insert(self.all.len());
        if let Some((newest, row)) = self.all.get_mut(place) {
            *newest = order.max(*newest);
            row.count += 1;
            return;
        }
        let row = Found {
            kind: Kind::NotReached,
            line,
            function: change.called.clone(),
            says: shown(says),
            count: 1,
        };
        self.all.push((order, row));
    }
}

impl Live {
    pub fn new(begun: Begun) -> Live {
        let around = says::Around {
            source: &begun.source,
            language: begun.language,
        };
        let functions = begun.mutants.iter().map(|m| m.function.as_str()).collect();
        let change = |mutant: &Mutant| Change {
            line: mutant.line,
            mutator: mutant.mutator,
            replacement: mutant.replacement.clone(),
            function: mutant.function.clone(),
            called: shown(match mutant.function.as_str() {
                "<module>" => "top of the file".to_string(),
                name => says::called_among(name, &functions).unwrap_or_else(|| name.to_string()),
            }),
            says: shown(says::mistake(mutant, around)),
            text: shown(says::change(mutant)),
            is_whole_body: matches!(mutant.place, Place::FunctionBody { .. })
                && says::is_own_body(mutant, around),
        };
        let mutants = begun.mutants.iter();
        let mut live = Live {
            changes: mutants.map(|m| (m.id, change(m))).collect(),
            known: begun.known,
            outcomes: BTreeMap::new(),
            heard: 0,
            unsure: BTreeSet::new(),
            is_again: false,
            now: None,
            found: OnceLock::new(),
        };
        live.start_over();
        live
    }

    fn start_over(&mut self) {
        self.outcomes = (self.known.iter())
            .filter(|(id, _)| self.changes.contains_key(id))
            .map(|(id, seen)| (*id, (*seen, 0)))
            .collect();
        self.now = None;
        self.unsure.clear();
        self.is_again = false;
        self.found = OnceLock::new();
    }

    /// `Begins` makes another `Live`, so it does nothing here.
    pub fn hear(&mut self, heard: &Heard) {
        match heard {
            Heard::Begins(_) => {}
            Heard::StartsOver => self.start_over(),
            Heard::Trying(id) => {
                self.now = Some(*id);
                self.is_again = self.outcomes.contains_key(id);
            }
            Heard::Outcome(id, seen) if self.changes.contains_key(id) => {
                self.unsure.remove(id);
                self.heard += 1;
                self.see(*id, *seen);
            }
            Heard::Unreached(ids) => {
                self.heard += 1;
                for id in ids {
                    if self.changes.contains_key(id) && !self.outcomes.contains_key(id) {
                        self.see(*id, Seen::NotReached);
                        self.unsure.insert(*id);
                    }
                }
            }
            Heard::Outcome(..) => {}
        }
    }

    fn see(&mut self, id: u32, seen: Seen) {
        let old = self.outcomes.get(&id).map(|(old, _)| *old);
        if old == Some(seen) {
            return;
        }
        self.outcomes.insert(id, (seen, self.heard));
        let is_found = |seen| matches!(seen, Seen::Missed | Seen::NotReached | Seen::Possible);
        if is_found(seen) || old.is_some_and(is_found) {
            self.found = OnceLock::new();
        }
    }

    pub fn count(&self) -> Count {
        let mut count = Count::default();
        for (seen, _) in self.outcomes.values() {
            *match seen {
                Seen::Caught => &mut count.caught,
                Seen::TimedOut => &mut count.timed_out,
                Seen::Missed => &mut count.survived,
                Seen::NotReached => &mut count.not_reached,
                Seen::Possible => &mut count.possible,
                Seen::Nothing | Seen::NoStart => &mut count.no_result,
            } += 1;
            count.not_started += usize::from(*seen == Seen::NoStart);
        }
        count
    }

    pub fn total(&self) -> usize {
        self.changes.len()
    }

    /// How many have no outcome yet.
    pub fn to_go(&self) -> usize {
        self.changes.len() - self.outcomes.len()
    }

    /// Whether tests can still change an outcome: those of a later file, or a doc test in Rust.
    pub fn is_unsure(&self) -> bool {
        self.is_again || !self.unsure.is_empty()
    }

    /// How many the tests ran with in this audit: not what no test gets to, nor what was known.
    pub fn tried(&self) -> usize {
        let is_tried = |(seen, heard): &&(Seen, usize)| *heard > 0 && *seen != Seen::NotReached;
        self.outcomes.values().filter(is_tried).count()
    }

    /// Where the tests are now, and the change they run with.
    pub fn now(&self) -> Option<(Shown, Shown)> {
        let change = self.changes.get(&self.now?)?;
        let place = match says::called(&change.function) {
            Some(_) => format!("line {}, {}", change.line, change.called.as_str()),
            None => format!("line {}", change.line),
        };
        Some((shown(place), change.text.clone()))
    }

    /// What this change of a report does, in plain words.
    pub fn says(&self, line: u32, mutator: Mutator, replacement: &str) -> Option<Shown> {
        let mut all = self.changes.values();
        let same = all.find(|change| {
            change.line == line
                && change.mutator == mutator
                && change.replacement.trim() == replacement.trim()
        });
        same.map(|change| change.says.clone())
    }

    /// What the tests missed, the newest first, then what they do not get to, the most first, and
    /// then the possible weak spots by line.
    pub fn found(&self) -> &[Found] {
        self.found.get_or_init(|| self.rows())
    }

    /// Whether nothing changed since the last `found`.
    pub fn is_as_found(&self) -> bool {
        self.found.get().is_some()
    }

    fn rows(&self) -> Vec<Found> {
        let mut missed = Rows::default();
        let mut not_reached = Rows::default();
        let mut possible = Rows::default();
        let functions = self.not_run();
        for (id, (seen, order)) in &self.outcomes {
            let change = &self.changes[id];
            match seen {
                Seen::Missed => missed.add(change, change.line, change.says.as_str(), *order),
                Seen::NotReached => {
                    let whole = functions.get(change.function.as_str());
                    let says = match whole {
                        Some((_, true)) => "no test calls this function",
                        _ => "no test gets here",
                    };
                    let line = whole.map_or(change.line, |(first, _)| *first);
                    not_reached.add(change, line, says, 0);
                }
                Seen::Possible => possible.add(change, change.line, change.says.as_str(), *order),
                Seen::Caught | Seen::TimedOut | Seen::Nothing | Seen::NoStart => {}
            }
        }
        let mut missed = missed.all;
        missed.sort_by_key(|(order, row)| (Reverse(*order), row.line));
        let mut not_reached = not_reached.all;
        not_reached.sort_by_key(|(_, row)| (Reverse(row.count), row.line));
        for (_, row) in &mut missed {
            row.kind = Kind::Survived;
        }
        let mut possible = possible.all;
        possible.sort_by_key(|(_, row)| row.line);
        for (_, row) in &mut possible {
            row.kind = Kind::Possible;
        }
        let all = missed.into_iter().chain(not_reached).chain(possible);
        all.map(|(_, row)| row).collect()
    }

    /// The functions that no test gets to at all, with their first line, and whether a change of the
    /// whole body says that nothing calls them.
    fn not_run(&self) -> HashMap<&str, (u32, bool)> {
        let mut functions: HashMap<&str, (u32, bool)> = HashMap::new();
        for change in self.changes.values() {
            let function = functions.entry(&change.function);
            let (first, has_body) = function.or_insert((change.line, false));
            *first = change.line.min(*first);
            *has_body |= change.is_whole_body;
        }
        for (id, change) in &self.changes {
            let is_not_run = matches!(self.outcomes.get(id), Some((Seen::NotReached, _)));
            if !is_not_run || says::called(&change.function).is_none() {
                functions.remove(change.function.as_str());
            }
        }
        functions
    }
}

#[cfg(test)]
mod tests;
