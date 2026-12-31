//! What a running audit has found so far. The saved run says how it was in the end: until then an
//! outcome can still change, and then it changes here too.

use super::says;
use super::text::{Shown, shown};
use crate::listen;
use crate::mutant::{Mutant, Mutator, Outcome, Place};
use crate::project::Language;
use crate::reopen::Count;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};

/// What the audit tells, as the screen gets it.
#[derive(Debug, Clone)]
pub enum Heard {
    Begins(Box<Begun>),
    StartsOver,
    Outcome(u32, Seen),
    Trying(u32),
}

#[derive(Debug, Clone)]
pub struct Begun {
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
    /// It has no result.
    Nothing,
}

impl From<&Outcome> for Seen {
    fn from(outcome: &Outcome) -> Seen {
        match outcome {
            Outcome::Killed { .. } => Seen::Caught,
            Outcome::TimedOut => Seen::TimedOut,
            Outcome::Survived { .. } => Seen::Missed,
            Outcome::NotReached => Seen::NotReached,
            Outcome::NotMeasured { .. } | Outcome::NotRun { .. } => Seen::Nothing,
        }
    }
}

impl From<&listen::Begun<'_>> for Begun {
    fn from(begun: &listen::Begun<'_>) -> Begun {
        let known = begun.known.iter();
        Begun {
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
    now: Option<u32>,
}

#[derive(Debug, Clone)]
struct Change {
    line: u32,
    mutator: Mutator,
    replacement: String,
    function: String,
    says: Shown,
    /// `20 -> 21`
    text: Shown,
    is_whole_body: bool,
}

/// One row of what was found: every mistake on a line that comes to the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub is_missed: bool,
    pub line: u32,
    /// As `shipping()`.
    pub function: Shown,
    pub says: Shown,
    pub count: usize,
}

impl Found {
    pub fn is_same(&self, other: &Found) -> bool {
        self.is_missed == other.is_missed
            && self.line == other.line
            && self.function == other.function
            && self.says == other.says
    }
}

impl Live {
    pub fn new(begun: Begun) -> Live {
        let language = begun.language;
        let change = |mutant: &Mutant| Change {
            line: mutant.line,
            mutator: mutant.mutator,
            replacement: mutant.replacement.clone(),
            function: mutant.function.clone(),
            says: shown(says::mistake(mutant, language)),
            text: shown(says::change(mutant)),
            is_whole_body: matches!(mutant.place, Place::FunctionBody { .. }),
        };
        let mutants = begun.mutants.iter();
        let mut live = Live {
            changes: mutants.map(|m| (m.id, change(m))).collect(),
            known: begun.known,
            outcomes: BTreeMap::new(),
            heard: 0,
            now: None,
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
    }

    /// `Begins` makes another `Live`, so it does nothing here.
    pub fn hear(&mut self, heard: &Heard) {
        match heard {
            Heard::Begins(_) => {}
            Heard::StartsOver => self.start_over(),
            Heard::Trying(id) => self.now = Some(*id),
            Heard::Outcome(id, seen) if self.changes.contains_key(id) => {
                self.heard += 1;
                let is_same = self.outcomes.get(id).is_some_and(|(old, _)| old == seen);
                if !is_same {
                    self.outcomes.insert(*id, (*seen, self.heard));
                }
            }
            Heard::Outcome(..) => {}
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
                Seen::Nothing => &mut count.no_result,
            } += 1;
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

    /// Where the tests are now, and the change they run with.
    pub fn now(&self) -> Option<(Shown, Shown)> {
        let change = self.changes.get(&self.now?)?;
        let place = match says::called(&change.function) {
            Some(function) => format!("line {}, {function}", change.line),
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

    /// What the tests missed, the newest first, and then what they do not get to, the most first.
    pub fn found(&self) -> Vec<Found> {
        let mut missed: Vec<(usize, Found)> = Vec::new();
        let mut not_reached: Vec<Found> = Vec::new();
        let functions = self.not_run();
        for (id, (seen, order)) in &self.outcomes {
            let change = &self.changes[id];
            let function = match change.function.as_str() {
                "<module>" => "top of the file".to_string(),
                name => says::called(name).unwrap_or_else(|| name.to_string()),
            };
            let mut found = Found {
                is_missed: *seen == Seen::Missed,
                line: change.line,
                function: shown(function),
                says: change.says.clone(),
                count: 1,
            };
            match seen {
                Seen::Missed => {
                    let same = missed.iter_mut().find(|(_, row)| row.is_same(&found));
                    match same {
                        Some((newest, row)) => {
                            *newest = (*newest).max(*order);
                            row.count += 1;
                        }
                        None => missed.push((*order, found)),
                    }
                }
                Seen::NotReached => {
                    let whole = functions.get(change.function.as_str());
                    found.says = match whole {
                        Some((_, true)) => "no test calls this function",
                        _ => "no test gets here",
                    }
                    .into();
                    found.line = whole.map_or(found.line, |(first, _)| *first);
                    match not_reached.iter_mut().find(|row| row.is_same(&found)) {
                        Some(row) => row.count += 1,
                        None => not_reached.push(found),
                    }
                }
                Seen::Caught | Seen::TimedOut | Seen::Nothing => {}
            }
        }
        missed.sort_by_key(|(order, row)| (Reverse(*order), row.line));
        not_reached.sort_by_key(|row| (Reverse(row.count), row.line));
        let missed = missed.into_iter().map(|(_, row)| row);
        missed.chain(not_reached).collect()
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
