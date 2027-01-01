//! The file that is selected in the list, in a panel: what its tests miss, and the first of it in
//! the code. All of it is in the audit that was read already.

use super::*;

/// With fewer rows, code says too little.
const LEAST_CODE: u16 = 5;

/// `is_low` is for a panel that is wide and not high: the code stands beside what is missed then, and
/// not below it.
pub fn draw(state: &State, c: &mut Canvas, area: Rect, is_low: bool) {
    let Some(row) = state.row() else {
        return;
    };
    let inside = panel(c, area, true, None);
    let (x, end) = (inside.x, inside.right());
    // While searching, this key goes to the list.
    let name_end = match state.files.is_searching {
        true => end,
        false => {
            let at = c.put(end - 14, inside.y, end, "enter", KEY);
            c.put(at + 1, inside.y, end, "opens it", QUIET);
            end - 16
        }
    };
    c.path_with(x, inside.y, name_end, &row.name, (QUIET, BOLD));
    let body = Rect {
        y: inside.y + 3,
        height: inside.height.saturating_sub(3),
        ..inside
    };
    let Some(known) = &row.known else {
        return match (&row.off, row.is_older) {
            (Some(why), _) => say(c, body, "IT CANNOT BE AUDITED", why),
            (_, true) => say(
                c,
                body,
                "AN OLDER AUDIT",
                &"Another version of Chaos made it. Press a to audit this file again.".into(),
            ),
            _ => say(
                c,
                body,
                "NO AUDIT YET",
                &"Press a to find out what the tests of this file miss.".into(),
            ),
        };
    };
    facts(state, c, known, Rect::new(x, inside.y + 1, inside.width, 1));
    if let Some(problem) = &known.problem {
        return say(c, body, "NO SCORE", problem);
    }
    let detail = match state.detail(&known.run) {
        // It is there in a moment, and a text that comes and goes with each step is no help.
        None => return,
        Some(Err(error)) => return say(c, body, "THIS AUDIT CANNOT BE SHOWN", error),
        Some(Ok(detail)) => detail,
    };
    // These come first.
    let open = detail.places.iter().take_while(|p| is_open(p)).count();
    let places = &detail.places[..open];
    let Some(first) = places.first() else {
        let (title, text) = match detail.score {
            None => ("NO SCORE", "No mistake in this file has a result."),
            // One that is ignored or has no result is not caught.
            Some(_) if !detail.places.is_empty() => {
                ("NOTHING IS MISSED", "There is nothing to do here.")
            }
            Some(_) => (
                "NOTHING IS MISSED",
                "Your tests catch every mistake here. There is nothing to do.",
            ),
        };
        return say(c, body, title, &text.into());
    };
    if is_low {
        let wide = body.width * 2 / 5;
        let left = Rect {
            width: wide,
            ..body
        };
        missed(state, c, &known.run, places, left);
        let right = Rect::new(x + wide + 8, body.y, body.width - wide - 8, body.height);
        return mistake(c, detail, first, right);
    }
    // The list gets what it needs, as long as the code has more than half.
    let list = missed(
        state,
        c,
        &known.run,
        places,
        Rect {
            height: body.height * 2 / 5,
            ..body
        },
    );
    let y = list + 1;
    let height = body.bottom().saturating_sub(y);
    mistake(c, detail, first, Rect { y, height, ..body });
}

/// A title and a text below it.
fn say(c: &mut Canvas, area: Rect, title: &'static str, text: &Shown) {
    c.put(area.x, area.y, area.right(), title, TITLE);
    for (y, line) in (area.y + 2..area.bottom()).zip(text.wrap(area.width.min(100))) {
        c.put(area.x, y, area.right(), line, TEXT);
    }
}

/// The numbers, also those that the list has no column for.
fn facts(state: &State, c: &mut Canvas, known: &Known, at: Rect) {
    let count = &known.count;
    let numbers = [
        (count.survived, "missed", WRONG),
        (count.not_reached, "not run", LOOK),
        (count.possible, "possible", LOOK),
        (count.caught + count.timed_out, "caught", GOOD),
        (count.ignored, "ignored", QUIET),
        (count.no_result, "without a result", QUIET),
    ];
    let mut facts = Vec::new();
    for (number, what, ink) in numbers {
        if number > 0 {
            facts.push((shown(grouped(number)), ink));
            facts.push((shown(format!(" {what}")), QUIET));
        }
    }
    if known.is_part {
        facts.push(("only a part".into(), LOOK));
    }
    if known.is_edited {
        facts.push(("edited since".into(), LOOK));
    }
    let ago = ago(state.now.saturating_sub(known.saved_at));
    facts.push((shown(format!("audited {ago}")), QUIET));
    let mut x = at.x;
    for (text, ink) in facts {
        // What a number is about belongs to it.
        let gap = match text.as_str().starts_with(' ') || x == at.x {
            true => 0,
            false => 3,
        };
        if x + gap + text.width() > at.right() {
            return;
        }
        x = c.put(x + gap, at.y, at.right(), text, ink);
    }
}

/// The places by function, as many as fit. Returns the row after them.
fn missed(state: &State, c: &mut Canvas, run: &RunId, places: &[Place], area: Rect) -> u16 {
    let (x, end) = (area.x, area.right());
    let title = match is_missed(&places[0]) {
        true => "WHAT THE TESTS MISS",
        false => "WHAT THE TESTS MAY MISS",
    };
    c.put(x, area.y, end, title, TITLE);
    let y = area.y + 2;
    let room = usize::from(area.bottom().saturating_sub(y));
    let mut all = lines(places, true);
    if all.len() > room {
        all = lines(places, false);
    }
    let fits = match all.len() > room {
        // The last row says how many more there are.
        true => room.saturating_sub(1),
        false => all.len(),
    };
    let none = BTreeSet::new();
    let mut shows = 0;
    for (y, line) in (y..).zip(&all[..fits]) {
        match line {
            Line::Blank => {}
            Line::Title(title, count, ink) => {
                c.put(x, y, end - 5, title.clone(), *ink);
                c.number(y, end, *count, QUIET);
            }
            Line::Place(at) => {
                shows += 1;
                let at_row = Rect::new(x, y, area.width, 1);
                place(state, (Some(run), &none), c, &places[*at], at_row, false);
            }
        }
    }
    let y = y + fits as u16;
    if fits == all.len() || y >= area.bottom() {
        return y;
    }
    let more = many(places.len() - shows, "more place");
    c.put(x, y, end, shown(format!("and {more}")), QUIET);
    y + 1
}

/// The first change of a place in the code, and the test that is missing.
fn mistake(c: &mut Canvas, detail: &Detail, place: &Place, area: Rect) {
    let (x, end) = (area.x, area.right());
    let change = place.changes.first();
    let edit = change.and_then(|change| change.edit.as_ref());
    let line = edit.map_or(place.line as usize, |edit| edit.from);
    let text = |text: Shown, ink: Ink| {
        let lines = text.wrap(area.width.min(90)).into_iter();
        lines.map(|line| (line, ink)).collect::<Vec<_>>()
    };
    let ran = ran(place, change).map_or_else(Vec::new, |ran| text(ran, QUIET));
    let title = match place.kind {
        Kind::Possible => "REPAIR THE TEST THAT WAS LEFT OUT",
        _ => "WRITE THIS TEST",
    };
    let test = change.map_or_else(Vec::new, |change| text(change.test.clone(), TEXT));
    // What is below the code goes when there is no room for it, the test last.
    let mut below: Vec<Vec<(Shown, Ink)>> = vec![ran];
    below.push(std::iter::once((title.into(), KEY)).chain(test).collect());
    below.retain(|part| part.len() > usize::from(part.first().is_some_and(|l| l.1 == KEY)));
    let rows = |below: &[Vec<_>]| below.iter().map(|part| 1 + part.len() as u16).sum::<u16>();
    while !below.is_empty() && 2 + LEAST_CODE + rows(&below) > area.height {
        below.remove(0);
    }
    let Some(height) = area.height.checked_sub(2 + rows(&below)) else {
        return;
    };
    if height < LEAST_CODE {
        return;
    }
    let after = c.put(x, area.y, end, "THE FIRST ONE", TITLE) + 2;
    c.right(after, area.y, end, code::where_is(line, place), QUIET);
    let at = Rect::new(x, area.y + 2, area.width, height);
    let mut y = at.y + code::draw(c, detail, place, 0, 0, at);
    for part in below {
        y += 1;
        for (line, ink) in part {
            c.put(x, y, end, line, ink);
            y += 1;
        }
    }
}
