//! The one audit or check that can run, as the screen sees it.

use super::text::{Shown, shown};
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
        self.phase = phase;
        self.ended = Some(now);
    }

    /// How many seconds it will still take at the speed so far.
    pub fn left(&self, now: u64) -> Option<u64> {
        let Phase::Testing(since) = self.phase else {
            return None;
        };
        let spent = now.saturating_sub(since);
        if self.done < LEAST_CHANGES || spent < LEAST_SECONDS || self.done >= self.total {
            return None;
        }
        Some(spent * (self.total - self.done) as u64 / self.done as u64)
    }
}

/// How a job came to its end.
#[derive(Debug)]
pub enum Ended {
    /// The run is absent when there was nothing to test, or when it could not be saved.
    Audited {
        run: Option<RunId>,
        says: Shown,
    },
    Verified(Box<VerifyReport>),
    Stopped,
    Failed(Vec<Shown>),
}

/// What a check has said about a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    Caught,
    Missed,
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
    let gone = report.gone.iter().map(|c| (c.number, Checked::Gone));
    let unknown = report.unknown.iter();
    let unknown = unknown.map(|c| (c.change.number, Checked::Unknown(shown(&c.reason))));
    caught.chain(missed).chain(gone).chain(unknown).collect()
}

/// `3 now caught, 2 still missed`, with the words of the command.
pub fn verified(report: &VerifyReport) -> Shown {
    let parts = [
        (report.now_caught.len(), "now caught"),
        (report.still_missed.len(), "still missed"),
        (report.gone.len(), "gone"),
        (report.unknown.len(), "unknown"),
        (report.not_checked, "not checked"),
    ];
    let parts = parts.into_iter().enumerate();
    let parts = parts.filter(|(at, (count, _))| *at < 2 || *count > 0);
    let parts: Vec<String> = parts
        .map(|(_, (count, what))| format!("{count} {what}"))
        .collect();
    shown(format!("Verified: {}.", parts.join(", ")))
}

#[cfg(test)]
mod tests {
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
}
