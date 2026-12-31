//! The settings: which file, its keys, and what will be written.

use super::super::canvas::{ACCENT, Canvas, Ink, LOOK, QUIET, TEXT, TITLE, WRONG, bold_if, quiet};
use super::super::look::{Ground, Role};
use super::super::settings::SettingsView;
use super::super::state::State;
use super::super::text::{Shown, many, shown};
use super::{Hints, scroll, top};
use crate::config::edit::{Draft, Form, Key};
use ratatui::layout::Rect;

const NAMES: [&str; 2] = ["This project", "Yours"];
const ABOUT: [&str; 2] = [
    "Those of this project go with the code, so others get them too.",
    "Yours are only for you, on this machine. They say which folders may run.",
];

pub fn draw(state: &State, c: &mut Canvas) -> Hints {
    let Some(view) = &state.settings else {
        return Vec::new();
    };
    let area = c.area();
    let changed = view.draft().map_or(0, |draft| {
        draft
            .keys()
            .iter()
            .filter(|key| draft.is_changed(key.name))
            .count()
    });
    let fact = match changed {
        0 => (Shown::default(), QUIET),
        _ => (
            shown(format!("{} not written yet", many(changed, "change"))),
            LOOK,
        ),
    };
    top(state, c, &["settings".into()], &[fact]);
    let Some(files) = &view.files else {
        c.put(3, 2, area.width, "Reading the settings.", QUIET);
        return vec![("esc", "back")];
    };
    let is_big = area.width >= 94 && area.height >= 29;
    let x = if is_big { 31 } else { 0 };
    let y = if is_big { 5 } else { 3 };
    choice(view, c, is_big);
    let what = match &view.typing {
        Some(_) => "Type the new value and press enter. Nothing is written yet.",
        None if changed > 0 => "Press w to write what you changed, or z to undo it.",
        None => {
            "Choose a setting and press enter to change it. Nothing is written before you say so."
        }
    };
    c.put(
        x + 3,
        if is_big { 3 } else { 2 },
        area.width - 3,
        what,
        QUIET,
    );
    let bottom = c.bottom();
    let draft = match &files[view.file] {
        Ok(draft) => draft,
        Err(error) => {
            c.put(
                x + 3,
                y,
                area.width,
                "THIS FILE CANNOT BE CHANGED HERE",
                TITLE,
            );
            for (y, line) in (y + 2..bottom).zip(error.wrap(area.width - x - 6)) {
                c.put(x + 3, y, area.width - 3, line, WRONG);
            }
            return vec![("tab", "other file"), ("esc", "back")];
        }
    };
    let file = shown(draft.file.to_string_lossy());
    let rows = draft.keys().len() as u16;
    let below = if is_big {
        (bottom - y).saturating_sub(2 + rows + 1).max(10)
    } else {
        (bottom - y).saturating_sub(rows + 2).max(5)
    };
    let table = Rect::new(x, y, area.width - x, bottom - y - below - 1);
    keys(view, draft, c, table, if is_big { 2 } else { 1 });
    let at = Rect::new(x, bottom - below, area.width - x, below);
    let key = &draft.keys()[view.row.min(draft.keys().len() - 1)];
    if is_big {
        let half = at.width / 2;
        about(view, key, c, Rect::new(at.x, at.y, half, at.height));
        new_text(
            draft,
            &file,
            c,
            Rect::new(at.x + half + 1, at.y, at.width - half - 1, at.height),
        );
    } else {
        about(view, key, c, at);
    }
    match &view.typing {
        Some(_) => vec![("enter", "use this value"), ("esc", "cancel")],
        None if changed > 0 => vec![
            ("w", "write the file"),
            ("z", "undo"),
            ("enter", "change"),
            ("esc", "back"),
        ],
        None => vec![
            ("enter", "change this setting"),
            ("d", "default"),
            ("tab", "other file"),
            ("esc", "back"),
        ],
    }
}

/// Which of the two files.
fn choice(view: &SettingsView, c: &mut Canvas, is_big: bool) {
    if !is_big {
        let mut x = 3;
        for (at, name) in NAMES.into_iter().enumerate() {
            let ink = if at == view.file { ACCENT } else { QUIET };
            x = c.put(x, 1, c.area().width, name, Ink(ink.0, at == view.file)) + 3;
        }
        return;
    }
    let bottom = c.bottom();
    c.panel(Rect::new(0, 2, 29, bottom - 2), Ground::Panel, None);
    c.put(3, 3, 26, "WHOSE SETTINGS", TITLE);
    for (at, name) in NAMES.into_iter().enumerate() {
        let y = 5 + at as u16;
        let is_selected = at == view.file;
        if is_selected {
            c.select(Rect::new(0, y, 29, 1), false);
        }
        c.put(3, y, 22, name, bold_if(is_selected));
        if let Some(Ok(draft)) = view.files.as_ref().map(|files| &files[at]) {
            c.number(y, 26, draft.keys().len(), quiet(is_selected));
        }
    }
    let mut y = 9;
    for about in ABOUT {
        for line in shown(about).wrap(23) {
            c.put(3, y, 26, line, QUIET);
            y += 1;
        }
        y += 1;
    }
}

fn keys(view: &SettingsView, draft: &Draft, c: &mut Canvas, area: Rect, gap: u16) {
    let end = area.right() - 3;
    let (name, from) = (area.x + 3, end - 17);
    let value = name + 24;
    c.put(name, area.y, value, "SETTING", TITLE);
    c.put(value, area.y, from, "VALUE", TITLE);
    c.right(from, area.y, end, "FROM", TITLE);
    let room = usize::from(area.height.saturating_sub(gap));
    let first = scroll(view.row, draft.keys().len(), room);
    for (index, key) in draft.keys().iter().enumerate().skip(first).take(room) {
        let y = area.y + gap + (index - first) as u16;
        let is_selected = index == view.row;
        if is_selected {
            c.select(Rect::new(area.x, y, area.width, 1), true);
        } else if (index - first) % 2 == 1 {
            c.fill(Rect::new(area.x, y, area.width, 1), Ground::Stripe);
        }
        c.put(name, y, value - 1, key.name, bold_if(is_selected));
        let has = draft.value(key.name);
        match (&view.typing, is_selected) {
            (Some(field), true) => {
                c.parts(value, y, from - 1, &field.parts_in(from - 1 - value));
            }
            _ => {
                let ink = if has.is_some() {
                    bold_if(is_selected)
                } else {
                    quiet(is_selected)
                };
                c.put(value, y, from - 1, said(key, has.as_deref()), ink);
            }
        }
        let (text, ink) = match (draft.is_changed(key.name), has) {
            (true, _) => ("not written yet", LOOK),
            (false, Some(_)) => ("this file", quiet(is_selected)),
            (false, None) => ("default", quiet(is_selected)),
        };
        c.right(from, y, end, text, ink);
    }
}

/// A value as a person says it.
fn said(key: &Key, value: Option<&str>) -> Shown {
    match value {
        None => key.without.into(),
        Some("true") if key.form == Form::YesNo => "yes".into(),
        Some("false") if key.form == Form::YesNo => "no".into(),
        Some("") => "an empty list".into(),
        Some(value) => shown(value),
    }
}

fn about(view: &SettingsView, key: &Key, c: &mut Canvas, area: Rect) {
    c.panel(area, Ground::Panel, None);
    let pad = u16::from(area.height > 8);
    let area = Rect::new(area.x, area.y + pad, area.width, area.height - 2 * pad);
    let (x, end) = (area.x + 3, area.right() - 3);
    c.put(
        x,
        area.y,
        end,
        shown(key.name.replace('_', " ").to_uppercase()),
        TITLE,
    );
    let mut lines: Vec<(Shown, Ink)> = Vec::new();
    let mut add =
        |text: Shown, ink| lines.extend(text.wrap(end - x).into_iter().map(|line| (line, ink)));
    if let Some(error) = &view.error {
        add(error.clone(), WRONG);
    }
    add(key.about.into(), TEXT);
    let how = match key.form {
        Form::List | Form::ListOrAll if view.typing.is_some() => "Put a comma between them.",
        _ => "",
    };
    if !how.is_empty() {
        add(how.into(), QUIET);
    }
    add(
        shown(format!("Without this setting: {}.", key.without)),
        QUIET,
    );
    let first = area.y + pad + 1;
    for (y, (line, ink)) in (first..area.bottom()).zip(lines) {
        c.put(x, y, end, line, ink);
    }
}

/// The new text of the file, with what goes and what comes.
fn new_text(draft: &Draft, file: &Shown, c: &mut Canvas, area: Rect) {
    let (x, end) = (area.x + 3, area.right() - 3);
    let has_changes = draft.has_changes();
    c.panel(area, Ground::Panel, has_changes.then_some(LOOK));
    let title = if has_changes {
        "WHAT WILL BE WRITTEN"
    } else {
        "THE FILE"
    };
    let after = c.put(x, area.y + 1, end, title, TITLE) + 2;
    c.right(after, area.y + 1, end, file.cut_path(end - after), QUIET);
    let lines = draft.lines();
    if lines.is_empty() {
        c.put(x, area.y + 3, end, "There is no such file yet.", QUIET);
        return;
    }
    let room = usize::from(area.height.saturating_sub(4));
    let first = lines.iter().position(|(sign, _)| *sign != ' ').unwrap_or(0);
    let from = scroll(first, lines.len(), room);
    for (y, (sign, line)) in (area.y + 3..area.bottom() - 1).zip(lines.iter().skip(from)) {
        let (ground, ink) = match sign {
            '-' => (Some(Ground::Removed), Ink(Role::RemovedText, false)),
            '+' => (Some(Ground::Added), Ink(Role::AddedText, false)),
            _ => (None, QUIET),
        };
        if let Some(ground) = ground {
            c.fill(Rect::new(area.x + 1, y, area.width - 1, 1), ground);
        }
        c.put(x, y, end, shown(format!("{sign} {line}")), ink);
    }
}
