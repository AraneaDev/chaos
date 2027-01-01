//! The one audit or check that can run, as the screen sees it.

use super::live::{Heard, Live};
use super::text::{Shown, many, shown};
use crate::mutant::Mutator;
use crate::runs::RunId;
use crate::verify::VerifyReport;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// What to audit, and how. Without a wish the settings decide.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wishes {
    pub diff_base: Option<String>,
    pub strings: Option<bool>,
    /// In seconds.
    pub time_limit: Option<u64>,
    pub fresh: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    Audit,
    Verify,
    /// An audit of several files, one after another.
    Several,
}

/// How far one of several files is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Waits,
    /// Since when, and how many changes were done before it.
    Runs {
        since: u64,
        before: usize,
    },
    Done {
        score: Option<u8>,
        /// With the possible weak spots.
        missed: usize,
        possible: usize,
        seconds: u64,
        worst: Option<Worst>,
    },
    Failed(Shown),
    /// There is nothing in it to change.
    Nothing,
}

#[derive(Debug, Clone)]
pub struct FilePart {
    pub name: Shown,
    pub total: usize,
    pub part: Part,
}

/// The worst place of a file, on one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worst {
    pub line: u32,
    pub says: Shown,
}

/// What a file of several has to tell.
#[derive(Debug)]
pub enum News {
    Chosen(Vec<(Shown, usize)>),
    Started(Shown),
    Audited {
        name: Shown,
        score: Option<u8>,
        /// With the possible weak spots.
        missed: usize,
        possible: usize,
        /// Its line and its change, with the new code.
        worst: Option<(u32, Mutator, String)>,
    },
    Nothing(Shown),
    Failed(Shown, Shown),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Its first changes are not being tested yet: the copy is made and the tests run as they are.
    Starting,
    /// Since when changes are tested, for what is left.
    Testing(u64),
    Stopping,
    Stopped,
    Failed(Vec<Shown>),
    Done(Shown),
}

#[derive(Debug, Clone)]
pub struct Job {
    pub task: Task,
    pub file: PathBuf,
    pub name: Shown,
    pub began: u64,
    pub ended: Option<u64>,
    pub done: usize,
    pub total: usize,
    pub phase: Phase,
    /// With several files each of them, in the order they are audited.
    pub parts: Vec<FilePart>,
    /// The part the reader is at, or the first line that shows of a long text.
    pub row: usize,
    /// What there is to know besides the result.
    pub notes: Vec<Shown>,
    /// What the audit of the file that runs has found, once its code is read.
    pub live: Option<Live>,
    /// The score of the audit before this one.
    pub before: Option<u8>,
}

/// Too few changes or too little time say nothing about the speed.
const LEAST_CHANGES: usize = 10;
const LEAST_SECONDS: u64 = 10;

impl Job {
    pub fn new(task: Task, file: PathBuf, name: Shown, now: u64) -> Job {
        Job {
            task,
            file,
            name,
            began: now,
            ended: None,
            done: 0,
            total: 0,
            phase: Phase::Starting,
            parts: Vec::new(),
            row: 0,
            notes: Vec::new(),
            live: None,
            before: None,
        }
    }

    /// What the audit of one file tells. The reader stays at the row they are at.
    pub fn listen(&mut self, heard: Heard) {
        let live = match (heard, &mut self.live) {
            (Heard::Begins(begun), _) => {
                self.live = Some(Live::new(*begun));
                return;
            }
            (_, None) => return,
            (heard, Some(live)) if self.row == 0 || !self.parts.is_empty() => {
                return live.hear(&heard);
            }
            (heard, Some(live)) => {
                let at = live.found().get(self.row).cloned();
                live.hear(&heard);
                if live.is_as_found() {
                    return;
                }
                (live, at)
            }
        };
        let (live, at) = live;
        let found = live.found();
        let same = at.and_then(|at| found.iter().position(|row| row.is_same(&at)));
        self.row = same.unwrap_or(self.row.min(found.len().saturating_sub(1)));
    }

    pub fn hear(&mut self, news: News, now: u64) {
        let done = self.done;
        let (name, part) = match news {
            News::Chosen(files) => {
                self.total = files.iter().map(|(_, total)| total).sum();
                self.name = shown(many(files.len(), "file"));
                self.parts = (files.into_iter())
                    .map(|(name, total)| FilePart {
                        name,
                        total,
                        part: Part::Waits,
                    })
                    .collect();
                return;
            }
            News::Started(name) => {
                self.live = None;
                (
                    name,
                    Part::Runs {
                        since: now,
                        before: done,
                    },
                )
            }
            News::Audited {
                name,
                score,
                missed,
                possible,
                worst,
            } => {
                let since = self.parts.iter().find(|p| p.name == name).map(|p| &p.part);
                let since = match since {
                    Some(Part::Runs { since, .. }) => *since,
                    _ => now,
                };
                let seconds = now.saturating_sub(since);
                let worst = worst.map(|(line, mutator, to)| {
                    let live = self.live.as_ref();
                    let says = live.and_then(|live| live.says(line, mutator, &to));
                    Worst {
                        line,
                        says: says.unwrap_or_else(|| "a mistake here is missed".into()),
                    }
                });
                (
                    name,
                    Part::Done {
                        score,
                        missed,
                        possible,
                        seconds,
                        worst,
                    },
                )
            }
            News::Nothing(name) => (name, Part::Nothing),
            News::Failed(name, reason) => (name, Part::Failed(reason)),
        };
        let at = self.parts.iter().position(|p| p.name == name);
        if let Some(at) = at {
            // The reader goes along with what runs, until they look at another one.
            let is_along = at == 0 || self.row + 1 == at;
            if matches!(part, Part::Runs { .. }) && is_along {
                self.row = at;
            }
            self.parts[at].part = part;
        } else if let Part::Failed(_) = part {
            // Its code could not be read, so it was not chosen.
            self.parts.push(FilePart {
                name,
                total: 0,
                part,
            });
            self.name = shown(many(self.parts.len(), "file"));
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Starting | Phase::Testing(_) | Phase::Stopping
        )
    }

    pub fn progress(&mut self, done: usize, total: usize, now: u64) {
        (self.done, self.total) = (done, total);
        if self.phase == Phase::Starting && done > 0 {
            self.phase = Phase::Testing(now);
        }
    }

    pub fn end(&mut self, phase: Phase, now: u64) {
        if self.parts.is_empty() {
            self.row = 0;
        }
        self.phase = phase;
        self.ended = Some(now);
    }

    /// How many changes were tried, and how many are still to go. What takes no time is not
    /// counted as tried, as it says nothing about the speed.
    fn tried(&self) -> (usize, usize) {
        match &self.live {
            Some(live) if self.parts.is_empty() => (live.tried(), live.to_go()),
            _ => (self.done, self.total.saturating_sub(self.done)),
        }
    }

    /// How many seconds it will still take at the speed so far.
    pub fn left(&self, now: u64) -> Option<u64> {
        let Phase::Testing(since) = self.phase else {
            return None;
        };
        let spent = now.saturating_sub(since);
        let (done, to_go) = self.tried();
        if done < LEAST_CHANGES || spent < LEAST_SECONDS || to_go == 0 {
            return None;
        }
        Some(spent * to_go as u64 / done as u64)
    }
}

/// How a job came to its end.
#[derive(Debug)]
pub enum Ended {
    /// The run is absent when there was nothing to test, or when it could not be saved.
    Audited {
        run: Option<RunId>,
        says: Shown,
        notes: Vec<Shown>,
    },
    Verified(Box<VerifyReport>),
    Triaged(Shown),
    Stopped,
    Failed(Vec<Shown>),
}

/// What a check has said about a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    Caught,
    Missed,
    /// Still a possible weak spot.
    Possible,
    Gone,
    Unknown(Shown),
}

pub fn checked(report: &VerifyReport) -> BTreeMap<u32, Checked> {
    let caught = report
        .now_caught
        .iter()
        .map(|c| (c.number, Checked::Caught));
    let missed = report
        .still_missed
        .iter()
        .map(|c| (c.number, Checked::Missed));
    let possible = report.still_possible.iter();
    let possible = possible.map(|c| (c.number, Checked::Possible));
    let gone = report.gone.iter().map(|c| (c.number, Checked::Gone));
    let unknown = report.unknown.iter();
    let unknown = unknown.map(|c| (c.change.number, Checked::Unknown(shown(&c.reason))));
    let open = missed.chain(possible);
    caught.chain(open).chain(gone).chain(unknown).collect()
}

/// `3 now caught, 2 still missed`, with the words of the command.
pub fn verified(report: &VerifyReport) -> Shown {
    let parts = [
        (report.now_caught.len(), "now caught"),
        (report.still_missed.len(), "still missed"),
        (report.still_possible.len(), "still possible weak spots"),
        (report.gone.len(), "gone"),
        (report.unknown.len(), "unknown"),
        (report.not_checked, "not checked"),
    ];
    let parts = parts.into_iter().enumerate();
    let parts = parts.filter(|(at, (count, _))| *at < 2 || *count > 0);
    let parts: Vec<String> = parts
        .map(|(_, (count, what))| format!("{count} {what}"))
        .collect();
    let mut says = format!("Verified: {}.", parts.join(", "));
    if report.partial {
        says += " It stopped before every result was in.";
    }
    shown(says)
}

#[cfg(test)]
mod tests {
    use super::super::live::Seen;
    use super::*;

    #[test]
    fn what_is_left_is_only_told_when_the_speed_is_known() {
        let mut job = Job::new(Task::Audit, "/a.py".into(), "a.py".into(), 100);
        assert_eq!(job.left(500), None);
        job.progress(0, 40, 105);
        assert_eq!(job.phase, Phase::Starting);
        job.progress(5, 40, 110);
        assert_eq!(job.left(200), None, "five changes say nothing");
        job.progress(20, 40, 115);
        assert_eq!(job.left(115), None, "nor do five seconds");
        assert_eq!(job.left(150), Some(40));
        job.progress(40, 40, 160);
        assert_eq!(job.left(170), None);
        job.phase = Phase::Stopping;
        assert_eq!((job.left(170), job.is_busy()), (None, true));
        job.end(Phase::Stopped, 180);
        assert!(!job.is_busy());
    }

    #[test]
    fn what_no_test_gets_to_does_not_count_for_the_speed() {
        let begun = super::super::samples::begun();
        let ids: Vec<u32> = begun.mutants.iter().map(|m| m.id).collect();
        let (run, rest) = ids.split_at(10);
        let (never, to_go) = rest.split_at(rest.len() - 5);
        let mut job = Job::new(Task::Audit, "/a.php".into(), "a.php".into(), 100);
        job.live = Some(Live::new(begun));
        job.progress(1, ids.len(), 100);
        let live = job.live.as_mut().unwrap();
        live.hear(&Heard::Unreached(never.to_vec()));
        for id in run {
            live.hear(&Heard::Outcome(*id, Seen::Caught));
        }
        assert_eq!(live.to_go(), to_go.len());
        assert_eq!(job.left(140), Some(20), "ten in 40 seconds, and five to go");
    }
}
