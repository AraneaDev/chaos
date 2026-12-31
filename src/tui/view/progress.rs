//! What runs, how far it is, and how it ended.

use super::super::canvas::{ACCENT, BOLD, Canvas, GOOD, LOOK, QUIET, TEXT, TITLE, WRONG};
use super::super::job::{Job, Phase, Task};
use super::super::look::Ground;
use super::super::state::State;
use super::super::text::{Shown, shown, took};
use super::{Hint, top};
use ratatui::layout::Rect;

pub fn draw(state: &State, c: &mut Canvas) -> &'static [Hint] {
    let Some(job) = &state.job else {
        return &[];
    };
    let what = match job.task {
        Task::Audit => "audit of ",
        Task::Verify => "verify ",
    };
    let time = job.ended.unwrap_or(state.now).saturating_sub(job.began);
    let time = shown(match job.ended {
        None => format!("running for {}", took(time)),
        Some(_) => format!("took {}", took(time)),
    });
    top(
        c,
        &[(what.into(), QUIET), (job.name.clone(), BOLD)],
        &[(time, QUIET)],
    );
    bar(state, job, c);
    below(state, job, c);
    match job.is_busy() {
        true if state.leaving.is_some() => &[],
        true => &[("esc", "back, it goes on"), ("x", "stop")],
        false => &[("esc", "back"), ("a", "audit again")],
    }
}

fn bar(state: &State, job: &Job, c: &mut Canvas) {
    let area = Rect::new(0, 2, c.area().width, 7);
    let (title, ink) = match &job.phase {
        Phase::Starting => ("STARTING", ACCENT),
        Phase::Testing(_) => ("TESTING CHANGES", ACCENT),
        Phase::Stopping => ("STOPPING, CLEANING UP", LOOK),
        Phase::Stopped => ("STOPPED", LOOK),
        Phase::Failed(_) => ("THIS AUDIT FAILED", WRONG),
        Phase::Done(_) => ("DONE", GOOD),
    };
    c.panel(area, Ground::Panel, Some(ink));
    let (x, end) = (2, area.right() - 2);
    let after = c.put(x, 3, end, title, TITLE);
    if job.total > 0 {
        c.right(
            after + 2,
            3,
            end,
            shown(format!("{} of {}", job.done, job.total)),
            BOLD,
        );
    }
    c.bar(x, 5, end - x, job.done, job.total, ink);
    let (left, right): (Shown, Shown) = match &job.phase {
        Phase::Starting => (
            "Copies the project and runs the tests once without a change.".into(),
            Shown::default(),
        ),
        Phase::Testing(_) => (
            "Each change is put in the copy, and the tests that reach it run.".into(),
            match job.left(state.now) {
                Some(left) => shown(format!("about {} left", took(left))),
                None => Shown::default(),
            },
        ),
        Phase::Stopping => (
            "The tests stop, and the copy of the project is deleted.".into(),
            Shown::default(),
        ),
        Phase::Stopped => ("Stopped.".into(), Shown::default()),
        Phase::Failed(_) => (
            "Nothing in your project was changed.".into(),
            Shown::default(),
        ),
        Phase::Done(says) => (says.clone(), Shown::default()),
    };
    let from = end - right.width();
    c.put(x, 7, from.saturating_sub(2), left, QUIET);
    c.put(from, 7, end, right, QUIET);
}

fn below(state: &State, job: &Job, c: &mut Canvas) {
    let end = c.area().width - 2;
    let bottom = c.area().height - 2;
    let (title, lines): (&'static str, Vec<Shown>) = match &job.phase {
        Phase::Failed(lines) => ("WHY", lines.clone()),
        Phase::Stopped => (
            "WHAT IS LEFT OF IT",
            vec![
                "Nothing of this audit was saved, and its copy of the project is gone.".into(),
                "Results of earlier audits are as they were.".into(),
            ],
        ),
        Phase::Stopping if state.leaving.is_some() => {
            ("LEAVING", vec!["The app closes as soon as this is done.".into()])
        }
        Phase::Done(_) | Phase::Stopping => return,
        Phase::Starting | Phase::Testing(_) => (
            "YOU CAN GO ON",
            vec![
                "Press esc to look at other files. The audit goes on, and the first row shows how far it is.".into(),
                "Your own files are not touched: all of this happens in a copy.".into(),
            ],
        ),
    };
    c.put(2, 11, end, title, TITLE);
    let lines = lines.iter().flat_map(|line| line.wrap((end - 2).min(100)));
    for (y, line) in (13..bottom).zip(lines) {
        c.put(2, y, end, line, TEXT);
    }
}
