//! What to do next, for the file that is selected. The first key below says the same.

use super::super::canvas::{ACCENT, BOLD, Canvas, Ink, KEY, QUIET, TEXT};
use super::super::data::Row;
use super::super::job::{Phase, Task};
use super::super::look::Ground;
use super::super::state::{Only, State};
use super::super::text::{Shown, many, shown};
use super::Hint;
use super::files::Sum;
use super::score::sign;
use ratatui::layout::Rect;

/// How many rows it takes with air.
pub const HIGH: u16 = 4;

pub struct Next {
    title: &'static str,
    /// The file that it is about, and what there is to say of it.
    name: Shown,
    says: Shown,
    /// What to press, in parts that have a key or not.
    how: Vec<(&'static str, bool)>,
    pub hint: Option<Hint>,
}

impl Next {
    fn new(name: &Shown, says: impl Into<Shown>, how: &'static [&'static str], hint: Hint) -> Next {
        // Every second part is a key.
        let how = how.iter().enumerate();
        Next {
            title: "NEXT",
            name: name.clone(),
            says: says.into(),
            how: how.map(|(at, part)| (*part, at % 2 == 1)).collect(),
            hint: Some(hint),
        }
    }
}

const SEE: Hint = ("enter", "see what the tests miss");
const RESULT: Hint = ("enter", "see its result");
const REPAIR: Hint = ("enter", "see which tests to repair");
const AUDIT: Hint = ("a", "audit this file");

pub fn of(state: &State, sum: &Sum) -> Next {
    let nobody = Shown::default();
    if let Some(job) = state.job.as_ref().filter(|job| job.is_busy()) {
        let what = match job.task {
            Task::Audit | Task::Several => "An audit of ",
            Task::Verify => "A second try of ",
        };
        let says = match job.phase {
            Phase::Stopping => "stops, and cleans up.".to_string(),
            _ if job.total == 0 => "starts.".to_string(),
            _ => format!("runs: {} of {} mistakes tried.", job.done, job.total),
        };
        let how = &[
            "Press ",
            "p",
            " to see what it finds. You can look around meanwhile.",
        ];
        let says = shown(format!("{what}{} {says}", job.name.as_str()));
        let mut next = Next::new(&nobody, says, how, ("p", "see how far the audit is"));
        next.title = "NOW";
        return next;
    }
    let Some(row) = state.row() else {
        // While typing, this key clears only what is typed.
        let (hint, how) = match state.files.is_searching {
            true => (
                "clear the search",
                &["Press ", "esc", " to clear the search."],
            ),
            false => ("see all files", &["Press ", "esc", " to see all files."]),
        };
        return Next::new(
            &nobody,
            "There is no file in this list.",
            how,
            ("esc", hint),
        );
    };
    if state.listing.as_ref().is_some_and(|l| l.is_early) {
        let how = &["This takes a moment."];
        return Next::new(
            &nobody,
            "The results of earlier audits are being read.",
            how,
            AUDIT,
        );
    }
    if sum.with > 0 && sum.count.open() + sum.without + sum.edited == 0 && row.whole().is_some() {
        let says = "Your tests catch every mistake that has a result.";
        let how = &[
            "Nothing to do. Audit a file again with ",
            "a",
            " when its code has changed.",
        ];
        return Next::new(&nobody, says, how, RESULT);
    }
    of_row(state, sum, row)
}

fn of_row(state: &State, sum: &Sum, row: &Row) -> Next {
    let name = &row.name;
    if let Some(reason) = &row.off {
        let says = shown(format!("cannot be audited: {}", reason.as_str()));
        let how = &["Press ", "m", " to see what this machine can run."];
        return Next::new(name, says, how, ("m", "see what this machine can run"));
    }
    let Some(known) = &row.known else {
        if row.is_older {
            let how = &["Press ", "a", " to audit it again."];
            return Next::new(name, "was audited by another version of Chaos.", how, AUDIT);
        }
        return match sum.with + sum.without {
            0 | 1 => {
                let how = &["Press ", "a", " to find out what its tests miss."];
                Next::new(name, "has no audit yet.", how, AUDIT)
            }
            _ => {
                let how = &[
                    "Press ",
                    "a",
                    " to find out what its tests miss, or ",
                    "A",
                    " to do that for all files.",
                ];
                Next::new(name, "has no audit yet.", how, AUDIT)
            }
        };
    };
    if let Some(problem) = &known.problem {
        let how = &["Repair that file, and press ", "r", " to read it again."];
        return Next::new(name, problem.clone(), how, ("r", "read it again"));
    }
    let count = &known.count;
    let caught = count.caught + count.timed_out;
    if known.is_edited {
        let says = "has changed since its audit, so its result is old.";
        let how = &[
            "Press ",
            "a",
            " to audit it again, or ",
            "enter",
            " to see the old result.",
        ];
        return Next::new(name, says, how, ("a", "audit it again"));
    }
    if known.is_part {
        let says = shown(format!(
            "is audited for a part: {caught} of {} mistakes are caught there.",
            count.scored()
        ));
        let how = &[
            "Press ",
            "enter",
            " to see it, or ",
            "a",
            " to audit the whole file.",
        ];
        return Next::new(name, says, how, RESULT);
    }
    if count.missed() == 0 && count.possible > 0 {
        let spots = many(count.possible, "possible weak spot");
        let says = shown(format!("is not finished: {spots} open."));
        let how = &[
            "Press ",
            "enter",
            " to see which tests to repair. Until then nobody knows.",
        ];
        return Next::new(name, says, how, REPAIR);
    }
    let Some(score) = count.score() else {
        let how = &["Press ", "enter", " to see why."];
        return Next::new(
            name,
            "was audited, but no mistake has a result.",
            how,
            RESULT,
        );
    };
    if count.missed() == 0 {
        let says = shown(match count.no_result {
            0 => format!("is fine: all {} are caught.", many(caught, "mistake")),
            none => format!("has nothing missed, but {} no result.", many_have(none)),
        });
        return match sum.without {
            0 => Next::new(name, says, &["Nothing to do in this file."], RESULT),
            _ => {
                let how = &["Press ", "A", " to audit the files that have no audit yet."];
                Next::new(name, says, how, ("A", "audit all files"))
            }
        };
    }
    let is_by_score = matches!(state.files.only, Only::All | Only::Weak);
    let is_weakest = is_by_score && state.files.row == 0 && state.files.search.is_empty();
    let only = match sign(score, 0).0 {
        super::score::MISSED => "only ",
        _ => "",
    };
    let caught = match caught {
        0 => format!("none of its {} is caught.", many(count.scored(), "mistake")),
        _ => format!("{only}{caught} of {} mistakes are caught.", count.scored()),
    };
    let says = shown(match (is_weakest, &state.files.folder) {
        (true, None) => format!("is the weakest file: {caught}"),
        (true, Some(_)) => format!("is the weakest file here: {caught}"),
        (false, _) => format!("can do better: {caught}"),
    });
    let how = &[
        "Press ",
        "enter",
        " to see what its tests miss, and what to test.",
    ];
    Next::new(name, says, how, SEE)
}

fn many_have(count: usize) -> String {
    match count {
        1 => "1 mistake has".to_string(),
        _ => format!("{count} mistakes have"),
    }
}

/// With a row of air in it, or without. Returns the row after it.
pub fn draw(c: &mut Canvas, y: u16, has_air: bool, next: &Next) -> u16 {
    let width = c.area().width;
    let is_big = super::is_big(c.area());
    let pad = u16::from(has_air);
    let area = Rect::new(0, y, width, 2 + 2 * pad);
    c.panel(area, Ground::Panel, Some(ACCENT));
    let (x, end) = (if is_big { 14 } else { 9 }, width - 3);
    let y = y + pad;
    c.put(3, y, x, next.title, KEY);
    let how: Vec<(Shown, Ink)> = (next.how.iter())
        .map(|(part, is_key)| ((*part).into(), if *is_key { ACCENT } else { QUIET }))
        .collect();
    if !is_big && !next.name.is_empty() {
        // Both do not fit in one row, and the last row of the screen has the key.
        c.put(x, y, end, next.name.cut_path(end - x), BOLD);
        c.put(x, y + 1, end, next.says.clone(), TEXT);
        return area.bottom();
    }
    // The name can be long, and what is wrong is worth more.
    let room = (end - x).saturating_sub(next.says.width() + 1).max(20);
    let mut from = x;
    if !next.name.is_empty() {
        from = c.put(x, y, end, next.name.cut_path(room), BOLD) + 1;
    }
    c.put(from, y, end, next.says.clone(), TEXT);
    c.parts(x, y + 1, end, &how);
    area.bottom()
}
