//! An audit of one file while it runs: the score so far, where the tests are, and what they missed.

use super::super::canvas::{ACCENT, BOLD, Canvas, LOOK, QUIET, TEXT, TITLE, WRONG, bold_if, quiet};
use super::super::data::Kind;
use super::super::job::{Job, Phase};
use super::super::live::{Found, Live};
use super::super::look::Ground;
use super::super::state::State;
use super::super::text::{Shown, many, shown, took};
use super::{score, scroll, short_says};
use ratatui::layout::Rect;

/// How wide the block with the score is.
const LEFT: u16 = 30;

/// The room between the edge of a panel and its text.
fn edge(c: &Canvas) -> u16 {
    if c.area().width >= 100 { 3 } else { 2 }
}

pub fn draw(state: &State, job: &Job, live: &Live, c: &mut Canvas) {
    let area = c.area();
    how_far(state, job, live, c);
    let top = 10;
    let room = c.bottom().saturating_sub(top);
    let is_wide = area.width >= 100 && room >= 14;
    let left = if is_wide { LEFT + 2 } else { 0 };
    if is_wide {
        so_far(job, live, c, Rect::new(0, top, LEFT, room));
    }
    found(job, live, c, Rect::new(left, top, area.width - left, room));
}

/// The block at the top: a bar with every outcome so far and what is still to go.
fn how_far(state: &State, job: &Job, live: &Live, c: &mut Canvas) {
    let area = Rect::new(0, 2, c.area().width, 7);
    let is_stopping = job.phase == Phase::Stopping;
    let ink = if is_stopping { LOOK } else { ACCENT };
    c.panel(area, Ground::Panel, Some(ink));
    let (x, end) = (edge(c), area.right() - edge(c));
    let (count, to_go) = (live.count(), live.to_go());
    let title = match is_stopping {
        true => "Stopping, and cleaning up",
        false => "Trying mistakes",
    };
    let after = c.put(x, 3, end, title, BOLD);
    let tried = format!("{} of {}", live.total() - to_go, live.total());
    let after = c.put(after + 3, 3, end, shown(tried), BOLD);
    let again = job.total.saturating_sub(job.done);
    let right = match (&job.phase, job.left(state.now)) {
        (Phase::Stopping, _) => "nothing of this audit is saved".to_string(),
        _ if to_go == 0 && live.is_unsure() => "the last tests run".to_string(),
        _ if to_go == 0 && again > 0 => format!("looks once more at {again}"),
        (_, Some(left)) => format!("about {} left", took(left)),
        _ => String::new(),
    };
    c.right(after + 2, 3, end, shown(right), TEXT);
    score::bar(c, x, 5, end - x, &count, to_go);
    let to_go = (to_go > 0).then_some((to_go, "to go", TEXT));
    score::numbers(c, x, 7, &count, to_go.as_slice());
}

fn was(job: &Job) -> Option<Shown> {
    let before = job.before?;
    Some(shown(format!("was {before} in the last audit")))
}

fn so_far(job: &Job, live: &Live, c: &mut Canvas, area: Rect) {
    c.panel(area, Ground::Panel, None);
    let (x, end) = (area.x + edge(c), area.right() - 1);
    c.put(x, area.y + 1, end, "SCORE SO FAR", TITLE);
    let count = live.count();
    match count.score() {
        Some(score) => _ = score::large(c, x, area.y + 3, score, count.possible),
        None => _ = c.put(x, area.y + 3, end, "nothing yet", QUIET),
    }
    if let Some(was) = was(job) {
        c.put(x, area.y + 7, end, was, QUIET);
    }
    if let Some((place, change)) = live.now().filter(|_| job.phase != Phase::Stopping) {
        c.put(x, area.y + 10, end, "NOW", TITLE);
        c.put(x, area.y + 12, end, place, TEXT);
        c.put(x, area.y + 13, end, change, QUIET);
    }
    let promise: Shown = "Your files are not touched: this happens in a copy.".into();
    let promise = promise.wrap(end - x - 2);
    let first = area.bottom().saturating_sub(promise.len() as u16 + 3);
    if first > area.y + 14 {
        for (y, line) in (first..).zip(promise) {
            c.put(x, y, end, line, QUIET);
        }
    }
}

fn found(job: &Job, live: &Live, c: &mut Canvas, area: Rect) {
    c.panel(area, Ground::Panel, None);
    let (x, end) = (area.x + edge(c), area.right() - edge(c));
    let is_alone = area.x == 0;
    let title = c.put(x, area.y + 1, end, "FOUND SO FAR", TITLE);
    let all = live.found();
    let right = match (live.count().score(), job.before) {
        (Some(score), Some(before)) if is_alone => format!("score so far {score}, was {before}"),
        (Some(score), None) if is_alone => format!("score so far {score}"),
        _ if all.is_empty() => String::new(),
        _ => "newest first".to_string(),
    };
    c.right(title + 2, area.y + 1, end, shown(right), QUIET);
    // Where there is no block for it, the last row says where the tests are.
    let is_stopping = job.phase == Phase::Stopping;
    let now = live
        .now()
        .filter(|_| is_alone && !is_stopping && area.height > 6);
    let mut bottom = area.bottom() - 1;
    if let Some((place, change)) = now {
        let place = shown(format!("now {}", place.as_str()));
        let after = c.put(x, bottom, end, place, QUIET);
        c.put(after + 3, bottom, end, change, QUIET);
        bottom -= 1;
    }
    let first = area.y + 3;
    if all.is_empty() {
        let says = match live.count().score() {
            Some(_) => "The tests caught every mistake so far.",
            None => "No mistake has a result yet.",
        };
        c.put(x, first, end, says, QUIET);
        return;
    }
    let room = bottom.saturating_sub(first);
    let step = if all.len() * 2 <= usize::from(room) + 1 {
        2
    } else {
        1
    };
    let widest = all.iter().map(|row| row.function.width()).max();
    let function = widest.unwrap_or(0).min((end - x) / 4);
    let selected = job.row.min(all.len() - 1);
    let from = scroll(selected, all.len(), usize::from(room.div_ceil(step)));
    let rows = (first..bottom).step_by(step.into());
    for (y, (at, row)) in rows.zip(all.iter().enumerate().skip(from)) {
        let is_selected = at == selected;
        if is_selected {
            c.select(Rect::new(area.x, y, area.width, 1), true);
        }
        one(c, y, (x, end), function, row, is_selected);
    }
}

/// What is found in the file of this name, where several are audited.
pub fn newest(name: &Shown, live: &Live, c: &mut Canvas, area: Rect) {
    c.panel(area, Ground::Panel, None);
    let (x, end) = (area.x + 2, area.right() - 2);
    let after = c.put(x, area.y + 1, end, "FOUND IN", TITLE) + 1;
    let after = c.put(after, area.y + 1, end, name.cut_path(end - after), BOLD);
    if after + 14 <= end {
        c.right(after, area.y + 1, end, "newest first", QUIET);
    }
    let found = live.found();
    if found.is_empty() {
        let says = "Nothing was missed in it yet.";
        c.put(x, area.y + 3, end, says, QUIET);
    }
    for (y, row) in (area.y + 3..area.bottom() - 1).zip(found) {
        one(c, y, (x, end), 0, row, false);
    }
}

fn one(c: &mut Canvas, y: u16, (x, end): (u16, u16), function: u16, row: &Found, is: bool) {
    let (sign, ink) = match row.kind {
        Kind::Survived => (score::MISSED, WRONG),
        Kind::Possible => (score::POSSIBLE, LOOK),
        _ => (score::NOT_RUN, LOOK),
    };
    c.put(x, y, x + 1, sign, ink);
    c.number(y, x + 7, row.line as usize, quiet(is));
    let mut says = x + 10;
    if function > 0 {
        c.put(says, y, says + function, row.function.clone(), quiet(is));
        says += function + 4;
    }
    let count = shown(many(row.count, "mistake"));
    let mut to = end;
    if row.count > 1 && end - says > count.width() + 24 {
        c.right(says, y, end, count.clone(), quiet(is));
        to = end - count.width() - 2;
    }
    c.put(says, y, to, short_says(&row.says, to - says), bold_if(is));
}
