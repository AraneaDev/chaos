//! What runs, how far it is, and how it ended.

use super::super::canvas::{
    ACCENT, BOLD, Canvas, GOOD, LOOK, QUIET, TEXT, TITLE, WRONG, bold_if, quiet,
};
use super::super::job::{FilePart, Job, Part, Phase, Task, Worst};
use super::super::look::Ground;
use super::super::state::State;
use super::super::text::{Shown, many, shown, took};
use super::{Hints, live, score, scroll, top};
use ratatui::layout::Rect;

pub fn draw(state: &State, c: &mut Canvas) -> Hints {
    let Some(job) = &state.job else {
        return Vec::new();
    };
    let what = match job.task {
        Task::Audit => "audit of ",
        Task::Verify => "verify ",
        Task::Several => "audit of ",
    };
    let time = job.ended.unwrap_or(state.now).saturating_sub(job.began);
    let time = shown(match job.ended {
        None => format!("running for {}", took(time)),
        Some(_) => format!("took {}", took(time)),
    });
    top(
        state,
        c,
        &[shown(format!("{what}{}", job.name.as_str()))],
        &[(time, QUIET)],
    );
    let is_live = matches!(job.phase, Phase::Testing(_) | Phase::Stopping) && job.parts.is_empty();
    match &job.live {
        Some(found) if is_live => live::draw(state, job, found, c),
        _ => {
            bar(state, job, c);
            below(state, job, c);
        }
    }
    match job.is_busy() {
        true if state.leaving.is_some() => Vec::new(),
        true if job.phase == Phase::Stopping => vec![("esc", "look at other files")],
        true => vec![("esc", "look at other files, this goes on"), ("x", "stop")],
        false if !job.parts.is_empty() => {
            vec![("enter", "see this file"), ("↑↓", "move"), ("esc", "back")]
        }
        false => vec![("esc", "back"), ("↑↓", "move"), ("a", "audit again")],
    }
}

fn bar(state: &State, job: &Job, c: &mut Canvas) {
    let area = Rect::new(0, 2, c.area().width, 7);
    let (title, ink) = match &job.phase {
        Phase::Starting => ("Starting", ACCENT),
        Phase::Testing(_) => ("Trying mistakes", ACCENT),
        Phase::Stopping => ("Stopping, and cleaning up", LOOK),
        Phase::Stopped => ("Stopped", LOOK),
        Phase::Failed(_) => ("This audit failed", WRONG),
        Phase::Done(_) => ("Done", GOOD),
    };
    c.panel(area, Ground::Panel, Some(ink));
    let (x, end) = (2, area.right() - 2);
    let mut after = c.put(x, 3, end, title, BOLD);
    if job.total > 0 {
        let tried = format!("{} of {}", job.done, job.total);
        after = c.put(after + 3, 3, end, shown(tried), BOLD);
    }
    if let (Phase::Testing(_), Some(left)) = (&job.phase, job.left(state.now)) {
        let left = shown(format!("about {} left", took(left)));
        c.right(after + 2, 3, end, left, TEXT);
    }
    c.bar(x, 5, end - x, job.done, job.total, ink);
    let runs = job
        .parts
        .iter()
        .position(|p| matches!(p.part, Part::Runs { .. }));
    let file = runs.filter(|_| job.phase != Phase::Stopping).map(|at| {
        let name = job.parts[at].name.as_str();
        shown(format!("file {} of {} · {name}", at + 1, job.parts.len()))
    });
    let says: Shown = match &job.phase {
        Phase::Starting if job.task == Task::Several && job.parts.is_empty() => {
            "Counts the mistakes to try in each file.".into()
        }
        Phase::Starting => "Copies the project and runs the tests once without a mistake.".into(),
        Phase::Testing(_) => {
            "Each mistake is put in the copy, and the tests that get there run.".into()
        }
        Phase::Stopping => "The tests stop, and the copy of the project is deleted.".into(),
        Phase::Stopped => "Nothing runs any more.".into(),
        Phase::Failed(_) => "Nothing in your project was changed.".into(),
        Phase::Done(says) => says.clone(),
    };
    c.put(x, 7, end, file.unwrap_or(says), QUIET);
}

fn below(state: &State, job: &Job, c: &mut Canvas) {
    let end = c.area().width - 2;
    let bottom = c.bottom();
    if !job.parts.is_empty() {
        return parts(state, job, c);
    }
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
        Phase::Done(_) if !job.notes.is_empty() => ("NOTES", job.notes.clone()),
        Phase::Done(_) | Phase::Stopping => return,
        Phase::Starting | Phase::Testing(_) => (
            "YOU CAN GO ON",
            vec![
                "Press esc to look at other files. The audit goes on, and the first row shows how far it is.".into(),
                "Your own files are not touched: all of this happens in a copy.".into(),
            ],
        ),
    };
    text(
        c,
        Rect::new(0, 10, end + 2, bottom - 10),
        title,
        &lines,
        job.row,
        false,
    );
}

/// A panel with a title and lines, as high as `area` or only as high as it needs.
fn text(
    c: &mut Canvas,
    area: Rect,
    title: &'static str,
    lines: &[Shown],
    moved: usize,
    is_full: bool,
) {
    let (x, end) = (area.x + 2, area.right() - 2);
    let lines = lines.iter().flat_map(|line| line.wrap((end - x).min(100)));
    let lines: Vec<Shown> = lines.collect();
    let height = match is_full {
        true => area.height,
        false => (lines.len() + 4).min(area.height.into()) as u16,
    };
    let area = Rect::new(area.x, area.y, area.width, height);
    c.panel(area, Ground::Panel, None);
    c.put(x, area.y + 1, end, title, TITLE);
    let room = usize::from(area.height.saturating_sub(4));
    let from = moved.min(lines.len().saturating_sub(room));
    if lines.len() > room {
        let part = format!(
            "{} to {} of {}   ↑↓",
            from + 1,
            from + room,
            many(lines.len(), "line")
        );
        c.right(x + 20, area.y + 1, end, shown(part), QUIET);
    }
    let lines = lines.into_iter().skip(from);
    for (y, line) in (area.y + 3..area.bottom().saturating_sub(1)).zip(lines) {
        c.put(x, y, end, line, TEXT);
    }
}

/// The files that are done with their worst places, the weakest first.
fn worst(job: &Job, c: &mut Canvas, area: Rect) {
    c.panel(area, Ground::Panel, None);
    let (x, end) = (area.x + 2, area.right() - 2);
    let mut done: Vec<(u8, &Shown, &Worst)> = Vec::new();
    for part in &job.parts {
        if let Part::Done {
            score: Some(score),
            worst: Some(worst),
            ..
        } = &part.part
        {
            done.push((*score, &part.name, worst));
        }
    }
    done.sort_by_key(|(score, ..)| *score);
    let so_far = missed_now(job);
    let title = match job.is_busy() {
        true => "WORST SO FAR",
        false => "WORST PLACES",
    };
    c.put(x, area.y + 1, end, title, TITLE);
    let mut rows: Vec<(&Shown, &Worst)> = Vec::new();
    rows.extend(so_far.as_ref().map(|(name, worst)| (*name, worst)));
    rows.extend(done.into_iter().map(|(_, name, worst)| (name, worst)));
    if rows.is_empty() {
        c.put(x, area.y + 3, end, "Nothing was missed yet.", QUIET);
    }
    let name_end = x + (end - x) / 3;
    for (y, (name, worst)) in (area.y + 3..area.bottom() - 1).zip(rows) {
        c.path(x, y, name_end, name, false);
        c.number(y, name_end + 6, worst.line as usize, QUIET);
        c.put(name_end + 9, y, end, worst.says.clone(), TEXT);
    }
}

/// What the tests missed last in the file that they are at.
fn missed_now(job: &Job) -> Option<(&Shown, Worst)> {
    let runs = |part: &&FilePart| matches!(part.part, Part::Runs { .. });
    let name = &job.parts.iter().find(runs)?.name;
    let first = job.live.as_ref()?.found().first()?;
    let worst = Worst {
        line: first.line,
        says: first.says.clone(),
    };
    Some((name, worst))
}

/// Several files, each with how far it is.
fn parts(state: &State, job: &Job, c: &mut Canvas) {
    let width = c.area().width;
    let (end, bottom) = (width - 2, c.bottom());
    let is_wide = width >= 140;
    // Names keep what most of them need, and the rest goes to the bar.
    let (time, missed) = (end, end - 9);
    let score = is_wide.then_some(missed - 14);
    let count = score.map_or(missed - 13, |score| score - 9);
    let names = job.parts.iter().map(|part| part.name.width()).max();
    let most = match is_wide {
        true => (count - 10).saturating_sub(4 + names.unwrap_or(0).clamp(30, 70) + 3),
        false => 40,
    };
    let bar = most.min(if is_wide { 90 } else { width / 5 }).max(8);
    let name = count - 10 - bar;
    let selected = &job.parts[job.row.min(job.parts.len() - 1)];
    let (title, about): (&'static str, Vec<Shown>) = match &selected.part {
        Part::Failed(reason) => ("WHY IT FAILED", vec![reason.clone()]),
        // Before any file, so none of them has a reason of its own.
        _ if matches!(job.phase, Phase::Failed(_)) => match &job.phase {
            Phase::Failed(lines) => ("WHY IT FAILED", lines.clone()),
            _ => return,
        },
        _ if job.phase == Phase::Stopped => (
            "WHAT IS LEFT OF IT",
            vec!["Files that were done keep their result. The rest has none of this audit.".into()],
        ),
        _ if state.leaving.is_some() => {
            ("LEAVING", vec!["The app closes as soon as this is done.".into()])
        }
        _ if job.is_busy() => (
            "YOU CAN GO ON",
            vec![
                "Press esc to look at other files. The audit goes on, and the first row shows how far it is.".into(),
                "Press x to stop. Files that are done keep their result.".into(),
            ],
        ),
        _ => ("GO ON", vec!["Press enter on a file to see its places.".into()]),
    };
    let is_big = width >= 100 && c.area().height >= 32;
    let end_of_list = if is_big {
        // The list takes what it needs, with air when that fits, and the panels have the rest.
        let least = (c.area().height / 3).clamp(11, 16);
        let list = u16::try_from(job.parts.len() * 2 + 13).unwrap_or(u16::MAX);
        let left = bottom.checked_sub(list).filter(|left| *left >= 11);
        let height = left.unwrap_or(least);
        let below = Rect::new(0, bottom - height, width, height);
        let runs = |part: &&FilePart| matches!(part.part, Part::Runs { .. });
        let running = job
            .parts
            .iter()
            .find(runs)
            .filter(|_| is_wide && job.is_busy());
        let found = running.zip(job.live.as_ref());
        let left = match found {
            Some((part, live)) => {
                let (from, left) = (width * 3 / 8 + 1, width * 3 / 4);
                let middle = Rect::new(from, below.y, left - from - 1, height);
                live::newest(&part.name, live, c, middle);
                worst(job, c, Rect::new(0, below.y, from - 1, height));
                left
            }
            None => {
                let left = width * 5 / 8;
                worst(job, c, Rect::new(0, below.y, left - 1, height));
                left
            }
        };
        let right = Rect::new(left, below.y, width - left, height);
        text(c, right, title, &about, 0, true);
        below.y - 1
    } else {
        let has_news = !matches!(title, "YOU CAN GO ON" | "GO ON");
        let about = about.iter().filter(|_| has_news);
        let about: Vec<Shown> = about.flat_map(|line| line.wrap(end - 2)).take(3).collect();
        let first = bottom - about.len() as u16;
        for (y, line) in (first..).zip(&about) {
            c.put(2, y, end, line.clone(), TEXT);
        }
        first - u16::from(!about.is_empty())
    };
    c.put(4, 10, name, "FILE", TITLE);
    if bar >= 16 {
        c.put(name, 10, count - 6, "TRIED", TITLE);
    }
    c.right(4, 10, count, "DONE", TITLE);
    if let Some(score) = score {
        c.right(4, 10, score, "SCORE", TITLE);
    }
    c.right(4, 10, missed, "NOT CAUGHT", TITLE);
    c.right(4, 10, time, "TIME", TITLE);
    let rows = usize::from(end_of_list.saturating_sub(12));
    let step = 1 + usize::from(is_big && job.parts.len() * 2 <= rows + 1);
    let room = rows.div_ceil(step);
    let from = scroll(job.row, job.parts.len(), room);
    for (index, part) in job.parts.iter().enumerate().skip(from).take(room) {
        let y = 12 + ((index - from) * step) as u16;
        let is_selected = index == job.row;
        if is_selected {
            c.select(Rect::new(0, y, width, 1), true);
        } else if step == 1 && (index - from) % 2 == 1 {
            c.fill(Rect::new(0, y, width, 1), Ground::Stripe);
        }
        let quiet = quiet(is_selected);
        let is_waiting = matches!(part.part, Part::Waits | Part::Nothing);
        match is_waiting {
            true => _ = c.put(4, y, name - 1, part.name.cut_path(name - 5), quiet),
            false => c.path(4, y, name - 1, &part.name, is_selected),
        }
        let (sign, ink, done) = match &part.part {
            Part::Waits => ("·", quiet, 0),
            Part::Nothing => ("·", quiet, part.total),
            Part::Runs { before, .. } => (
                "▸",
                ACCENT,
                job.done.saturating_sub(*before).min(part.total),
            ),
            Part::Done {
                score, possible, ..
            } => {
                let sign = |score| score::sign(score, *possible);
                let (sign, ink) = score.map_or(("·", quiet), sign);
                (sign, ink, part.total)
            }
            Part::Failed(_) => ("✕", WRONG, 0),
        };
        c.put(2, y, 4, sign, ink);
        match &part.part {
            Part::Failed(_) => c.right(name, y, missed, "failed", WRONG),
            Part::Nothing => c.right(name, y, missed, "no code to test", quiet),
            _ => {
                c.bar(name, y, bar, done, part.total, ink);
                c.right(
                    name + bar,
                    y,
                    count,
                    shown(format!("{done}/{}", part.total)),
                    quiet,
                );
            }
        }
        match &part.part {
            Part::Done {
                score: of,
                missed: number,
                seconds,
                ..
            } => {
                if let (Some(end), Some(of)) = (score, of) {
                    c.number(y, end, (*of).into(), bold_if(is_selected));
                }
                c.number(y, missed, *number, bold_if(is_selected));
                c.right(missed, y, time, shown(took(*seconds)), quiet);
            }
            Part::Runs { since, .. } if job.is_busy() => {
                if let Some(live) = &job.live {
                    c.number(y, missed, live.count().open(), bold_if(is_selected));
                }
                c.right(
                    missed,
                    y,
                    time,
                    shown(took(state.now.saturating_sub(*since))),
                    quiet,
                );
            }
            _ => {}
        }
    }
}
