use super::super::connect::Setup;
use super::super::data::{Detail, Kind, Listing};
use super::super::job::{Ended, News};
use super::super::live::{Heard, Seen};
use super::super::look::{Depth, Look, Mode};
use super::super::paint::Tones;
use super::super::samples::{
    LOOK, begun, detail, listing, press, running, state, with_files, with_open, with_possible,
    with_settings,
};
use super::super::state::Event;
use super::super::text::{many, shown};
use super::*;
use crate::mutant::{Mutant, Mutator};
use crate::setup::Outcome;
use crossterm::event::KeyCode;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

fn drawn(state: &State, (width, height): (u16, u16)) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw(state, frame)).unwrap();
    terminal.backend().buffer().clone()
}

fn rows(buffer: &Buffer) -> Vec<String> {
    let mut rows = Vec::new();
    for y in 0..buffer.area.height {
        let mut row = String::new();
        let mut x = 0;
        while x < buffer.area.width {
            let symbol = buffer[(x, y)].symbol();
            row += symbol;
            // The second cell of a wide character has nothing of its own.
            x += Shown::width(&shown(symbol)).max(1);
        }
        rows.push(row.trim_end().to_string());
    }
    rows
}

/// Compares with the saved drawing. `CHAOS_DRAW=1` saves the new one, for the diff to show.
fn same_as_saved(name: &str, state: &State, size: (u16, u16)) {
    let text = rows(&drawn(state, size)).join("\n") + "\n";
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tui");
    let file = format!("{folder}/{name}-{}x{}.txt", size.0, size.1);
    if std::env::var_os("CHAOS_DRAW").is_some() {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(&file, &text).unwrap();
    }
    let saved = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(text == saved, "{file} is now:\n{text}");
}

const SIZES: [(u16, u16); 5] = [(120, 36), (80, 24), (200, 50), (200, 54), (240, 60)];

#[test]
fn the_help_shows_every_key() {
    let mut state = state();
    state.help = Some(0);
    for size in SIZES {
        same_as_saved("help", &state, size);
    }
    // At the end of the longest list, however far it was scrolled.
    state.help = Some(usize::MAX);
    let last = rows(&drawn(&state, (60, 16)));
    assert!(
        last.iter().any(|row| row.contains("undo what is not")),
        "{last:#?}"
    );
}

#[test]
fn a_small_terminal_says_what_it_needs() {
    for size in [(59, 40), (200, 15), (20, 3), (3, 3)] {
        let text = rows(&drawn(&state(), size)).join(" ");
        assert!(text.starts_with("T"), "{text}");
    }
    assert_eq!(
        rows(&drawn(&state(), (59, 15)))[0],
        "Too small: 59x15. It needs 60x16."
    );
}

#[test]
fn the_files_are_listed_weakest_first() {
    let mut state = with_files();
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Down);
    for size in SIZES {
        same_as_saved("files", &state, size);
    }
}

/// The list of a large project, with the sample files first and then files without an audit.
fn with_many(count: usize) -> State {
    let mut state = with_files();
    let mut listing = listing();
    for at in listing.rows.len()..count {
        let name = format!("src/part{:02}/file{at:04}.ts", at % 40);
        listing.rows.push(super::super::samples::row(&name, None));
    }
    let first = listing.rows[0].known.clone().unwrap().run;
    state.update(Event::Listed(listing));
    state.update(Event::Opened(first, Ok(detail())));
    state
}

#[test]
fn the_selected_file_has_a_panel_where_there_is_room() {
    let at = |state: &State, size: (u16, u16), what: &str| {
        let text = rows(&drawn(state, size));
        let y = text.iter().position(|row| row.contains(what))?;
        let x = text[y].find(what)?;
        Some((shown(&text[y][..x]).width(), y))
    };
    let parts = ["WHAT THE TESTS MISS", "THE FIRST ONE", "WRITE THIS TEST"];
    // Beside a long list, from top to bottom.
    let mut state = with_many(3214);
    let list = at(&state, (200, 54), "WEAKEST").unwrap();
    let places = parts.map(|part| at(&state, (200, 54), part).unwrap());
    assert!(places.iter().all(|(x, _)| *x == places[0].0 && *x > 100));
    assert!(places.is_sorted_by_key(|(_, y)| *y) && places[0].1 > list.1);
    for part in parts {
        assert_eq!(
            at(&state, (170, 54), part),
            None,
            "the list needs the width"
        );
    }
    // It does not move while searching, and goes when there is no file to tell about.
    press(&mut state, KeyCode::Char('/'));
    super::super::samples::type_in(&mut state, "coupon");
    assert_eq!(at(&state, (200, 54), parts[0]), Some(places[0]));
    assert_eq!(at(&state, (200, 54), "opens it"), None);
    super::super::samples::type_in(&mut state, "zzz");
    assert_eq!(at(&state, (200, 54), parts[0]), None);
    // Below a short list, with the code at the right.
    let state = with_files();
    for size in [(120, 60), (200, 54), (240, 60)] {
        let last = at(&state, size, "label.py").unwrap();
        let [list, code, test] = parts.map(|part| at(&state, size, part).unwrap());
        assert!(
            list.1 > last.1 && list.1 == code.1 && code.0 > list.0,
            "{size:?}"
        );
        assert!(test.0 == code.0 && test.1 > code.1, "{size:?}");
    }
    // What is there to say of the other files.
    for (name, text) in [
        ("src/Mail/Send.php", "AN OLDER AUDIT"),
        ("src/index.php", "NO AUDIT YET"),
        ("tools/label.py", "IT CANNOT BE AUDITED"),
    ] {
        let mut state = with_files();
        let row = state
            .rows()
            .iter()
            .position(|row| row.name.as_str() == name);
        state.files.row = row.unwrap();
        assert!(at(&state, (200, 54), text).is_some(), "{name}");
    }
    // What is not open any more is not caught because of that.
    let run = listing().rows[0].known.clone().unwrap().run;
    let whole = ["Your tests catch every mistake", "NOTHING IS MISSED"];
    for (kind, is_edited, is_part, says) in [
        (
            Some(Kind::Gone),
            true,
            false,
            "The file has changed since its audit.",
        ),
        (None, true, false, "The file has changed since its audit."),
        (
            Some(Kind::Gone),
            false,
            false,
            "does not fit the code any more.",
        ),
        (
            Some(Kind::Unknown),
            false,
            false,
            "Some of it cannot be compared any more.",
        ),
        (None, false, true, "Only a part of this file was audited."),
    ] {
        let mut all = listing();
        let known = all.rows[0].known.as_mut().unwrap();
        (known.is_edited, known.is_part) = (is_edited, is_part);
        let mut old = detail();
        let mut place = old.places.remove(0);
        old.places.clear();
        if let Some(kind) = kind {
            place.kind = kind;
            old.places.push(place);
        }
        let mut state = with_files();
        state.update(Event::Listed(all));
        let row = state
            .rows()
            .iter()
            .position(|row| row.known.as_ref().is_some_and(|known| known.run == run));
        state.files.row = row.unwrap();
        state.update(Event::Opened(run.clone(), Ok(old)));
        let title = match kind {
            _ if is_part => "NOTHING IS MISSED IN THIS PART",
            Some(Kind::Unknown) => "NOT ALL OF IT IS KNOWN",
            _ => "THIS RESULT IS OLD",
        };
        assert!(at(&state, (200, 54), says).is_some(), "{kind:?} {says}");
        assert!(at(&state, (200, 54), title).is_some(), "{kind:?} {title}");
        assert_eq!(at(&state, (200, 54), whole[0]), None);
        press(&mut state, KeyCode::Enter);
        let wanted = if kind.is_some() { title } else { says };
        assert!(at(&state, (200, 54), wanted).is_some(), "open: {wanted}");
        assert_eq!(at(&state, (200, 54), whole[0]), None);
        assert!(is_part || at(&state, (200, 54), whole[1]).is_none());
    }
    // Only when there is nothing else is every mistake caught.
    for (kind, is_all) in [(None, true), (Some(Kind::Ignored), false)] {
        let mut state = with_files();
        let mut done = detail();
        done.places.retain(|place| Some(place.kind) == kind);
        assert_eq!(done.places.is_empty(), is_all);
        state.update(Event::Listed(listing()));
        state.update(Event::Opened(run.clone(), Ok(done)));
        assert!(at(&state, (200, 54), "NOTHING IS MISSED").is_some());
        let says = at(&state, (200, 54), "Your tests catch every mistake");
        assert_eq!(says.is_some(), is_all);
    }
    let mut state = with_files();
    state.update(Event::Listed(listing()));
    assert_eq!(at(&state, (200, 54), parts[0]), None, "it is being read");
    assert!(at(&state, (200, 54), "opens it").is_some());
    state.update(Event::Opened(run, Err("It is gone.".into())));
    assert!(at(&state, (200, 54), "It is gone.").is_some());
}

#[test]
fn the_screen_stays_where_it_is_while_searching() {
    // The bare file is not among what is found, and its line goes.
    for (size, count) in [
        ((120, 60), 0),
        ((200, 54), 0),
        ((200, 40), 0),
        ((200, 54), 3214),
    ] {
        let mut state = with_many(count);
        let mut all = listing();
        all.rows[3].is_bare = true;
        // Without these, the line of the bare files is the only one below the list.
        all.notes.clear();
        if count == 0 {
            state.update(Event::Listed(all));
        }
        let run = state.row().unwrap().known.clone().unwrap().run;
        state.update(Event::Opened(run, Ok(detail())));
        let places = |state: &State| {
            let text = rows(&drawn(state, size));
            let y = |what: &str| text.iter().position(|row| row.contains(what));
            (
                y("SCORE"),
                y("WHAT THE TESTS MISS"),
                y("▌  src/Cart/Coupon.php"),
            )
        };
        let before = places(&state);
        press(&mut state, KeyCode::Char('/'));
        for letter in "coupon".chars() {
            press(&mut state, KeyCode::Char(letter));
            assert_eq!(places(&state), before, "{size:?} {letter}");
        }
    }
}

#[test]
fn a_long_reason_goes_on_in_the_next_row() {
    let shows = |state: &State, size: (u16, u16), text: &str| {
        // Not the edge of a panel between two rows.
        let all = rows(&drawn(state, size)).join(" ").replace('▌', " ");
        let all = all.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(all.contains(text), "{size:?}: no {text:?} in {all}");
    };
    let sizes = [(60, 16), (80, 24), (120, 60), (180, 54), (200, 54)];
    // The longest one there is, also with a single file in the list.
    for count in [0, 1, 3214] {
        let mut state = with_many(count);
        if count == 1 {
            let mut one = listing();
            one.rows.drain(..5);
            one.rows.truncate(1);
            state.update(Event::Listed(one));
        }
        state.files.only = super::super::state::Only::Edited;
        state.files.folder = Some(listing().rows[5].folder.clone());
        press(&mut state, KeyCode::Char('/'));
        super::super::samples::type_in(&mut state, "zz");
        let says = "No file changed since its audit in this folder has this in its name. Press esc";
        for size in sizes {
            shows(&state, size, &format!("{says} to clear the search."));
        }
        // The next step says the same of that key.
        shows(
            &state,
            (120, 60),
            "in this list. Press esc to clear the search.",
        );
        press(&mut state, KeyCode::Enter);
        for size in sizes {
            shows(&state, size, &format!("{says} to see all files."));
        }
        shows(
            &state,
            (120, 60),
            "in this list. Press esc to see all files.",
        );
        shows(&state, (120, 60), "esc see all files");
    }
    let mut all = listing();
    let known = all.rows[0].known.as_mut().unwrap();
    known.is_part = true;
    let (run, file) = (known.run.clone(), all.rows[0].name.clone());
    let mut state = with_open(file.as_str());
    state.update(Event::Listed(all));
    state.update(Event::Opened(run, Ok(Detail::default())));
    let says = "No mistake in the audited part has a result. Press a to audit the whole file.";
    for size in sizes {
        shows(&state, size, says);
    }
}

#[test]
fn an_empty_list_says_why_and_how_to_leave() {
    let shows = |state: &State, text: &str| {
        let all = rows(&drawn(state, (120, 36))).join("\n");
        assert!(all.contains(text), "no {text:?} in {all}");
    };
    let mut state = with_files();
    press(&mut state, KeyCode::Char('/'));
    // It is there, and has no audit.
    super::super::samples::type_in(&mut state, "label");
    assert_eq!(state.rows().len(), 1);
    press(&mut state, KeyCode::Enter);
    press(&mut state, KeyCode::Esc);
    press(&mut state, KeyCode::Char('f'));
    press(&mut state, KeyCode::Char('/'));
    super::super::samples::type_in(&mut state, "label");
    shows(&state, "WEAK SPOTS / label");
    shows(
        &state,
        "No file with weak spots has this in its name. Press esc to clear the search.",
    );
    press(&mut state, KeyCode::Enter);
    shows(
        &state,
        "No file with weak spots has this in its name. Press esc to see all files.",
    );
    press(&mut state, KeyCode::Esc);
    assert_eq!(state.rows().len(), listing().rows.len());
}

#[test]
fn a_long_list_has_the_rows_and_says_where_it_is() {
    let mut state = with_many(3214);
    for size in SIZES {
        same_as_saved("files-many", &state, size);
    }
    for size in SIZES {
        press(&mut state, KeyCode::Home);
        let mut before = 0;
        for (key, last) in [
            (KeyCode::Home, None),
            (KeyCode::PageDown, None),
            (KeyCode::End, Some(3214)),
            (KeyCode::PageUp, None),
        ] {
            press(&mut state, key);
            let text = rows(&drawn(&state, size));
            let ends = [".ts ", ".php ", ".py "];
            let files = (text.iter()).filter(|row| ends.iter().any(|end| row.contains(end)));
            let is_title = |row: &&String| row.contains(" to ") && row.contains(" of 3,214 ");
            let title = text.iter().find(is_title).unwrap();
            let words: Vec<&str> = title.split_whitespace().collect();
            let at = words.iter().position(|word| *word == "to").unwrap();
            let number = |word: &str| word.replace(',', "").parse::<usize>().unwrap();
            let (from, to) = (number(words[at - 1]), number(words[at + 1]));
            let selected = state.files.row + 1;
            assert!((from..=to).contains(&selected), "{selected} in {title}");
            assert_eq!(to - from + 1, state.files.page.get(), "{title}");
            assert!(files.count() >= to - from, "{title}");
            assert!(last.is_none_or(|last| to == last), "{title}");
            // Nearly all rows are for files.
            assert!(to - from + 1 + 15 >= usize::from(size.1), "{title}");
            assert!(key != KeyCode::PageDown || selected > before + 1);
            before = selected;
        }
    }
    // A page goes on where the last one ended, and a step moves only the cursor.
    let part = |state: &State| {
        let text = rows(&drawn(state, SIZES[3]));
        let title = { text.into_iter() }.find(|row| row.contains("WEAKEST"));
        let title = title.unwrap();
        let end = title.find(" of ").unwrap();
        let words: Vec<&str> = title[..end].split_whitespace().collect();
        words[words.len() - 3..].concat()
    };
    press(&mut state, KeyCode::Home);
    let first = part(&state);
    press(&mut state, KeyCode::PageDown);
    assert_eq!(part(&state), "41to80");
    press(&mut state, KeyCode::Home);
    assert_eq!(part(&state), first);
    press(&mut state, KeyCode::Down);
    assert_eq!((first.as_str(), part(&state)), ("1to40", first.clone()));
    press(&mut state, KeyCode::PageDown);
    assert_eq!(part(&state), "41to80");
    press(&mut state, KeyCode::Down);
    assert_eq!(part(&state), "41to80");
    press(&mut state, KeyCode::PageUp);
    assert_eq!(part(&state), first);
    // While searching the list stays where it is, also when what is left would fit with air.
    let title = |state: &State| {
        let text = rows(&drawn(state, SIZES[3]));
        text.iter().position(|row| row.contains("AUDITED")).unwrap()
    };
    let before = title(&state);
    press(&mut state, KeyCode::Char('/'));
    super::super::samples::type_in(&mut state, "part07 99");
    assert_eq!(title(&state), before);
    let text = rows(&drawn(&state, SIZES[3]));
    let count = many(state.rows().len(), "file");
    assert!(text[before].contains(&count), "{count}: {}", text[before]);
}

/// Everything else in it is caught, and still no screen says that it is finished.
#[test]
fn possible_weak_spots_show_on_every_screen() {
    for size in SIZES {
        let state = with_possible();
        let text = rows(&drawn(&state, size)).join("\n");
        for wanted in ["is not finished: 2 possible weak spots open", "2 possible"] {
            assert!(text.contains(wanted), "no {wanted:?} in {text}");
        }
        assert!(text.contains(", or of 36 with the possible ones"), "{text}");
        assert!(!text.contains("catch every mistake"), "{text}");
        same_as_saved("files-possible", &state, size);
        let mut state = with_possible();
        state.size = size;
        press(&mut state, KeyCode::Enter);
        let text = rows(&drawn(&state, size)).join("\n");
        for wanted in ["WHAT THE TESTS MAY MISS", "POSSIBLE WEAK SPOTS", "? "] {
            assert!(text.contains(wanted), "no {wanted:?} in {text}");
        }
        same_as_saved("file-possible", &state, size);
    }
    let mut state = with_possible();
    press(&mut state, KeyCode::Enter);
    press(&mut state, KeyCode::Char('i'));
    assert!(state.dialog.is_none(), "it cannot be ignored");
    press(&mut state, KeyCode::Char('v'));
    assert!(state.job.is_some(), "it can be tried again");
}

#[test]
fn a_file_shows_its_places_and_the_code() {
    let mut state = with_open("src/Cart/Discount.php");
    for size in SIZES {
        same_as_saved("file", &state, size);
    }
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Right);
    same_as_saved("file-second", &state, SIZES[0]);
    // Here each part is a screen of its own.
    state.size = SIZES[1];
    press(&mut state, KeyCode::Tab);
    same_as_saved("file-code", &state, SIZES[1]);
    press(&mut state, KeyCode::Tab);
    same_as_saved("file-test", &state, SIZES[1]);
    let mut ignored = with_open("src/Cart/Discount.php");
    for _ in 0..5 {
        press(&mut ignored, KeyCode::Down);
    }
    same_as_saved("file-ignored", &ignored, SIZES[0]);
}

#[test]
fn every_state_without_a_result_says_what_to_do() {
    let mut state = state();
    state.start();
    same_as_saved("reading", &state, SIZES[1]);
    let mut none = listing();
    for row in &mut none.rows {
        row.known = None;
        row.is_older = false;
    }
    state.update(Event::Listed(none));
    same_as_saved("no-audit-yet", &state, SIZES[0]);
    let empty = Listing {
        notes: vec!["Skipped folders: tests, vendor.".into()],
        ..Listing::default()
    };
    state.update(Event::Listed(empty));
    same_as_saved("no-files", &state, SIZES[1]);
    let broken = Listing {
        error: Some("/shop is not in `allowed_folders` of your settings.".into()),
        ..Listing::default()
    };
    state.update(Event::Listed(broken));
    let text = rows(&drawn(&state, SIZES[1])).join(" ");
    assert!(text.contains("is not in `allowed_folders`"), "{text}");
}

/// Everything that is on the screen at a size, for what has to hold everywhere.
fn states() -> Vec<State> {
    let mut all = vec![state(), with_files()];
    let mut searching = with_files();
    press(&mut searching, KeyCode::Char('/'));
    super::super::samples::type_in(
        &mut searching,
        "a search that is quite long for this row, and that nothing has",
    );
    all.push(searching);
    let mut last = with_files();
    press(&mut last, KeyCode::End);
    all.push(last);
    for place in 0..detail().places.len() {
        let mut state = with_open("src/Cart/Discount.php");
        for _ in 0..place {
            press(&mut state, KeyCode::Down);
        }
        all.push(state);
        // The other panels, that a small terminal shows one at a time.
        for tabs in 1..=2 {
            let mut state = with_open("src/Cart/Discount.php");
            for _ in 0..place {
                press(&mut state, KeyCode::Down);
            }
            for _ in 0..tabs {
                press(&mut state, KeyCode::Tab);
            }
            all.push(state);
        }
    }
    for name in ["src/index.php", "src/Mail/Send.php"] {
        all.push(with_open(name));
    }
    all.extend(jobs());
    all.push(several());
    all.extend(connecting());
    for keys in ["", "\t", "\n", "\t\n"] {
        let (_, mut state) = with_settings();
        for key in keys.chars() {
            press(
                &mut state,
                if key == '\t' {
                    KeyCode::Tab
                } else {
                    KeyCode::Enter
                },
            );
        }
        state.update(Event::Paste("../a".repeat(60)));
        press(&mut state, KeyCode::Enter);
        all.push(state);
    }
    for key in ['A', 'o'] {
        let mut state = with_files();
        press(&mut state, KeyCode::Char(key));
        super::super::samples::type_in(&mut state, &"HEAD".repeat(20));
        all.push(state);
    }
    for keys in [" i", "    i", " u"] {
        let mut state = with_open("src/Cart/Discount.php");
        for key in keys.chars() {
            press(&mut state, KeyCode::Char(key));
            press(&mut state, KeyCode::Down);
        }
        super::super::samples::type_in(&mut state, &"a reason that is quite long ".repeat(9));
        all.push(state);
    }
    // Names and code that are long, wide, empty or dangerous.
    let mut odd = with_files();
    let mut other = listing();
    let long = "乱".repeat(90) + "\u{1b}[31m\u{202e}/" + &"a".repeat(200);
    for row in &mut other.rows {
        row.name = shown(&long);
        row.folder = shown(&long);
        if let Some(known) = &mut row.known {
            known.count.survived = 123_456;
            known.count.not_reached = 99_999;
            known.count.caught = 1_000_000;
        }
    }
    let run = other.rows[0].known.clone().unwrap().run;
    odd.update(Event::Listed(other));
    let mut strange = detail();
    for place in &mut strange.places {
        place.function = shown(&long);
        place.words = vec![shown(&long), shown("word ".repeat(300))];
        place.says = shown(&long);
        for change in &mut place.changes {
            change.number = 1_234_567;
            change.original = shown(&long);
            change.test = shown("word ".repeat(300) + &long);
            change.replacement = shown(&long);
        }
    }
    strange.code = vec![Tones::default().lines(&long).remove(0); 12_000];
    odd.update(Event::Opened(run, Ok(strange)));
    all.push(odd);
    all
}

/// Three empty cells at the left and the right, a row above that has nothing when there is room for
/// it, and then the name of the app.
fn has_edges(rows: &[String], (width, height): (u16, u16)) {
    for row in rows {
        assert!(row.is_empty() || row.starts_with("   "), "{row:?}");
        assert!(shown(row).width() <= width - 3, "{row:?}");
    }
    let above = usize::from(height >= 20);
    assert!(rows[..above].iter().all(String::is_empty));
    // A box can be over it.
    let has_box = rows[above].contains('▌');
    assert!(
        has_box || rows[above].contains("乱 chaos  ›  "),
        "{:?}",
        rows[above]
    );
    if height >= 30 {
        assert_eq!(rows.last().map(String::as_str), Some(""));
    }
}

#[test]
fn nothing_leaves_its_place_at_any_size() {
    let mut states = states();
    let mut empty = with_files();
    let run = listing().rows[0].known.clone().unwrap().run;
    empty.update(Event::Listed(listing()));
    empty.update(Event::Opened(run, Ok(Detail::default())));
    states.push(empty);
    states.push(with_many(3214));
    for state in &mut states {
        for is_open in [false, true] {
            if is_open && state.open.is_none() {
                state.files.is_searching = false;
                press(state, KeyCode::Enter);
            }
            for width in [
                60, 61, 75, 76, 80, 99, 100, 109, 110, 120, 173, 179, 180, 181, 250,
            ] {
                for height in [16, 19, 20, 24, 27, 28, 31, 32, 36, 50, 70] {
                    // The canvas itself stops when a text runs over another one.
                    let buffer = drawn(state, (width, height));
                    for cell in &buffer.content {
                        assert!(!cell.symbol().chars().any(char::is_control));
                    }
                    let rows = rows(&buffer);
                    has_edges(&rows, (width, height));
                    let last = &rows[usize::from(height) - 1 - usize::from(height >= 30)];
                    // A question and a text field have only their own keys.
                    assert!(
                        last.ends_with("? all keys") || state.dialog.is_some() || state.is_typing(),
                        "{width}x{height}: {last}"
                    );
                }
            }
        }
    }
}

#[test]
fn numbers_end_on_the_same_cell() {
    for width in [76, 80, 110, 120, 200] {
        let text = rows(&drawn(&with_files(), (width, 38)));
        let ends = |row: &str, what: &str| {
            let at = row
                .rfind(what)
                .unwrap_or_else(|| panic!("{what} in {row:?}"))
                + what.len();
            shown(&row[..at]).width()
        };
        let head = text.iter().find(|row| row.contains("NOT RUN")).unwrap();
        let row = text.iter().find(|row| row.contains("Round.php ")).unwrap();
        // The bar and the mark are no numbers.
        assert_eq!(ends(head, "SCORE"), ends(row, " 44"), "{width}");
        assert_eq!(ends(head, "MISSED"), ends(row, " 17"), "{width}");
        assert_eq!(ends(head, "NOT RUN"), ends(row, " 4"), "{width}");
    }
}

/// The list with only these rows of the sample.
fn with_rows(at: &[usize], change: impl Fn(&mut Listing)) -> State {
    let mut state = with_files();
    let mut listing = listing();
    listing.rows = at.iter().map(|at| listing.rows[*at].clone()).collect();
    change(&mut listing);
    state.update(Event::Listed(listing));
    state
}

#[test]
fn the_next_step_fits_the_file_that_is_selected() {
    let known = |listing: &mut Listing, change: fn(&mut super::super::data::Known)| {
        change(listing.rows[0].known.as_mut().unwrap());
    };
    let cases: [(State, &str, &str); 11] = [
        (
            with_files(),
            "Coupon.php is the weakest file: none of its 14 mistakes is caught.",
            "enter see what the tests miss",
        ),
        (
            with_rows(&[9], |_| ()),
            "Level.php is the weakest file: 30 of 33 mistakes are caught.",
            "enter see what the tests miss",
        ),
        (
            with_rows(&[5], |_| ()),
            "Total.php has changed since its audit, so its result is old.",
            "a audit it again",
        ),
        (
            with_rows(&[10], |_| ()),
            "Your tests catch every mistake that has a result.",
            "enter see its result",
        ),
        (
            with_rows(&[10, 12], |_| ()),
            "check.ts is fine: all 21 mistakes are caught.",
            "A audit all files",
        ),
        (
            with_rows(&[12, 13], |_| ()),
            "index.php has no audit yet.",
            "a audit this file",
        ),
        (
            with_rows(&[11], |_| ()),
            "Send.php was audited by another version of Chaos.",
            "a audit this file",
        ),
        (
            with_rows(&[14], |_| ()),
            "label.py cannot be audited: Python cannot be tested here",
            "m see what this machine can run",
        ),
        (
            with_rows(&[2], |listing| known(listing, |known| known.is_part = true)),
            "Discount.php is audited for a part: 34 of 43 mistakes are caught there.",
            "enter see its result",
        ),
        (
            with_rows(&[2], |listing| {
                known(listing, |known| {
                    known.problem = Some("ignored.json: not JSON.".into())
                })
            }),
            "Discount.php ignored.json: not JSON.",
            "r read it again",
        ),
        (
            jobs().remove(1),
            "An audit of src/Cart/Coupon.php runs: 29 of 48 mistakes tried.",
            "p see how far the audit is",
        ),
    ];
    for (mut state, says, key) in cases {
        state.shows_job = false;
        for size in SIZES {
            let text = rows(&drawn(&state, size)).join("\n");
            let (name, what) = says.split_once(' ').unwrap();
            assert!(text.contains(name) && text.contains(what), "{says}\n{text}");
            assert!(text.contains(&format!("  {key}  ")), "{key}\n{text}");
        }
    }
}

#[test]
fn files_without_code_and_files_left_out_are_a_line_each() {
    let mut state = with_rows(&[1, 2, 12, 13], |listing| {
        listing.rows[2].is_bare = true;
        listing.rows[3].is_bare = true;
        listing.notes = vec!["Not audited: 2 files skipped as tests.".into()];
        listing.left_out = 2;
    });
    for size in SIZES {
        let text = rows(&drawn(&state, size)).join("\n");
        for part in [
            "2 more files have no code to test",
            "2 files are left out",
            "  n why",
        ] {
            assert!(text.contains(part), "{part}:\n{text}");
        }
        assert!(!text.contains("index.php"), "{text}");
    }
    press(&mut state, KeyCode::Char('n'));
    let text = rows(&drawn(&state, SIZES[1])).join("\n");
    assert!(
        text.contains("Not audited: 2 files skipped as tests."),
        "{text}"
    );
}

#[test]
fn few_colours_and_plain_characters_still_tell_everything() {
    let mut state = with_open("src/Cart/Discount.php");
    state.look.depth = Depth::None;
    state.look.ascii = true;
    let buffer = drawn(&state, SIZES[0]);
    let text = rows(&buffer);
    assert!(text.iter().all(|row| row.is_ascii()), "{text:#?}");
    assert!(text[1].starts_with("   chaos  >  shop"), "{}", text[1]);
    let has = |sign: &str| text.iter().any(|row| row.contains(&format!("23  {sign} ")));
    assert!(has("-"), "{text:#?}");
    let colours = buffer.content.iter().flat_map(|cell| [cell.fg, cell.bg]);
    assert!(
        colours
            .into_iter()
            .all(|c| c == ratatui::style::Color::Reset)
    );
    // A light terminal with all colours has its own set.
    state.look = LOOK;
    let dark = drawn(&state, SIZES[0]);
    state.look.mode = Mode::Light;
    assert_ne!(dark[(3, 1)].fg, drawn(&state, SIZES[0])[(3, 1)].fg);
}

/// A job in each of its states.
fn jobs() -> Vec<State> {
    let start = || {
        let mut state = with_files();
        press(&mut state, KeyCode::Char('a'));
        state
    };
    let mut testing = start();
    testing.update(Event::Progress { done: 1, total: 48 });
    testing.tick(testing.now + 60);
    testing.update(Event::Progress {
        done: 29,
        total: 48,
    });
    let mut asking = start();
    press(&mut asking, KeyCode::Char('q'));
    let mut leaving = start();
    leaving.update(Event::Progress {
        done: 29,
        total: 48,
    });
    leaving.update(Event::Leave);
    let mut stopped = start();
    stopped.update(Event::Ended(Ended::Stopped));
    let mut failed = start();
    let why = "These tests fail without any change to the code: tests/CartTest.php::testTotal";
    failed.update(Event::Ended(Ended::Failed(vec![
        why.into(),
        "Fix them first.".into(),
    ])));
    vec![start(), testing, asking, leaving, stopped, failed]
}

#[test]
fn a_job_shows_how_far_it_is_and_how_it_ended() {
    let names = [
        "starting", "testing", "quit", "leaving", "stopped", "failed",
    ];
    for (name, state) in names.into_iter().zip(jobs()) {
        same_as_saved(&format!("job-{name}"), &state, SIZES[1]);
    }
    let mut state = jobs().remove(1);
    same_as_saved("job-testing", &state, SIZES[0]);
    // The other screens go on, and show how far it is.
    press(&mut state, KeyCode::Esc);
    for size in SIZES {
        assert!(rows(&drawn(&state, size))[1].contains("29 of 48 mistakes tried (p)"));
    }
}

#[test]
fn a_running_audit_shows_what_it_finds() {
    let mut state = running();
    for size in SIZES {
        same_as_saved("running", &state, size);
    }
    press(&mut state, KeyCode::Down);
    let at = |state: &State| {
        let job = state.job.as_ref().unwrap();
        job.live.as_ref().unwrap().found()[job.row].clone()
    };
    let before = at(&state);
    // Another one is found, and the reader stays where they are.
    let caught = begun()
        .mutants
        .into_iter()
        .find(|m| m.replacement == "true")
        .unwrap();
    state.update(Event::Heard(Heard::Outcome(caught.id, Seen::Caught)));
    state.update(Event::Heard(Heard::Outcome(caught.id, Seen::Missed)));
    assert!(at(&state).is_same(&before));
    press(&mut state, KeyCode::Char('x'));
    same_as_saved("running-stopping", &state, SIZES[1]);
}

#[test]
fn ignoring_asks_why_and_bringing_back_says_why() {
    let mut state = with_open("src/Cart/Discount.php");
    press(&mut state, KeyCode::Char('i'));
    super::super::samples::type_in(&mut state, "Nobody is exactly 65");
    same_as_saved("ignore", &state, SIZES[0]);
    same_as_saved("ignore", &state, SIZES[1]);
    press(&mut state, KeyCode::Esc);
    for _ in 0..5 {
        press(&mut state, KeyCode::Down);
    }
    press(&mut state, KeyCode::Char('u'));
    same_as_saved("bring-back", &state, SIZES[1]);
}

fn worst(line: u32, mutator: Mutator, replacement: &str) -> (u32, Mutator, String) {
    (line, mutator, replacement.to_string())
}

/// An audit of several files with one in each state.
fn several() -> State {
    let mut state = with_files();
    press(&mut state, KeyCode::Char('A'));
    press(&mut state, KeyCode::Char('y'));
    let names = [
        "web/table/sort.ts",
        "src/Tax/Rates.php",
        "src/Mail/Send.php",
        "src/index.php",
        "src/Cart/Discount.php",
        "src/Cart/Coupon.php",
    ];
    let totals = [57, 27, 20, 9, 48, 14];
    let chosen = names
        .iter()
        .zip(totals)
        .map(|(name, total)| (shown(name), total));
    state.update(Event::News(News::Chosen(chosen.collect())));
    let mut done = 0;
    for (at, name) in names.iter().enumerate().take(5) {
        let name = shown(name);
        state.update(Event::News(News::Started(name.clone())));
        state.update(Event::Heard(Heard::Begins(Box::new(begun()))));
        state.update(Event::Progress {
            done: done + 5,
            total: 175,
        });
        state.tick(state.now + 41);
        let news = match at {
            0 => News::Audited {
                name,
                score: Some(78),
                missed: 12,
                possible: 0,
                worst: Some(worst(88, Mutator::Condition, "false")),
            },
            1 => News::Audited {
                name,
                score: Some(85),
                missed: 4,
                possible: 0,
                worst: Some(worst(6, Mutator::Boundary, "$age >= 65")),
            },
            2 => News::Failed(name, "No test loads this file.".into()),
            3 => News::Nothing(name),
            _ => break,
        };
        state.update(Event::News(news));
        done += totals[at];
        state.update(Event::Progress { done, total: 175 });
    }
    state.update(Event::Progress {
        done: done + 29,
        total: 175,
    });
    state
}

#[test]
fn the_file_that_runs_shows_what_it_misses_before_it_is_done() {
    let mut state = with_files();
    press(&mut state, KeyCode::Char('A'));
    press(&mut state, KeyCode::Char('y'));
    let name = shown("src/Cart/Discount.php");
    state.update(Event::News(News::Chosen(vec![(name.clone(), 48)])));
    state.update(Event::News(News::Started(name)));
    let begun = begun();
    let first = begun.mutants[0].id;
    state.update(Event::Heard(Heard::Begins(Box::new(begun))));
    let has = |state: &State, words: &str| {
        let rows = rows(&drawn(state, SIZES[0]));
        rows.iter().any(|row| row.contains(words))
    };
    assert!(has(&state, "Nothing was missed yet."));
    state.update(Event::Heard(Heard::Outcome(first, Seen::Missed)));
    assert!(!has(&state, "Nothing was missed yet."));
    let job = state.job.as_ref().unwrap();
    let says = job.live.as_ref().unwrap().found()[0].says.clone();
    assert!(has(&state, says.as_str()));
}

#[test]
fn more_rows_than_a_terminal_can_count_are_drawn() {
    let mut state = running();
    let mut begun = begun();
    let one = begun.mutants[0].clone();
    begun.mutants = (0..40_000)
        .map(|id| Mutant {
            id,
            line: id,
            ..one.clone()
        })
        .collect();
    state.update(Event::Heard(Heard::Begins(Box::new(begun))));
    for id in 0..40_000 {
        state.update(Event::Heard(Heard::Outcome(id, Seen::Missed)));
    }
    for size in SIZES {
        let rows = rows(&drawn(&state, size));
        assert!(rows.iter().any(|row| row.contains("39999")), "{rows:#?}");
    }
}

#[test]
fn several_files_show_each_how_far_it_is() {
    let mut state = several();
    for size in SIZES {
        same_as_saved("several", &state, size);
    }
    press(&mut state, KeyCode::Char('x'));
    state.update(Event::Ended(Ended::Stopped));
    same_as_saved("several-stopped", &state, SIZES[1]);
}

#[test]
fn the_other_questions() {
    for (key, name) in [('A', "audit-all"), ('o', "options")] {
        let mut state = with_files();
        press(&mut state, KeyCode::Char(key));
        same_as_saved(name, &state, SIZES[1]);
    }
}

#[test]
fn settings_show_what_will_be_written() {
    let (_tmp, mut state) = with_settings();
    for _ in 0..4 {
        press(&mut state, KeyCode::Down);
    }
    press(&mut state, KeyCode::Enter);
    state.update(Event::Paste("0".into()));
    press(&mut state, KeyCode::Enter);
    let text = rows(&drawn(&state, SIZES[0])).join("\n");
    for part in [
        "1 change not written yet",
        "- time_limit = 900",
        "+ time_limit = 9000",
        "exclude = [",
        "FROM",
    ] {
        assert!(text.contains(part), "{part}:\n{text}");
    }
    let small = rows(&drawn(&state, SIZES[1])).join("\n");
    assert!(
        small.contains("max_survivors") && small.contains("9000"),
        "{small}"
    );
    press(&mut state, KeyCode::Char('z'));
    press(&mut state, KeyCode::Tab);
    let text = rows(&drawn(&state, SIZES[0])).join("\n");
    assert!(
        text.contains("There is no such file yet.") && text.contains("allowed_folders"),
        "{text}"
    );
}

#[test]
fn every_chosen_change_can_be_seen_before_it_is_ignored() {
    let mut state = with_open("src/Cart/Discount.php");
    for _ in 0..5 {
        press(&mut state, KeyCode::Char(' '));
        press(&mut state, KeyCode::Down);
    }
    press(&mut state, KeyCode::Char('i'));
    let mut seen = String::new();
    for _ in 0..12 {
        seen += &rows(&drawn(&state, (80, 24))).join("\n");
        press(&mut state, KeyCode::Down);
    }
    for number in [17, 21, 22, 30, 31, 40, 41, 42] {
        assert!(seen.contains(&format!("#{number}  ")), "{number}: {seen}");
    }
}

#[test]
fn notes_show_beside_the_files() {
    let mut state = with_files();
    let mut listing = listing();
    listing.problems = vec!["/shop/.chaos/ignored.json: not JSON.".into()];
    state.update(Event::Listed(listing));
    for size in SIZES {
        let text = rows(&drawn(&state, size)).join("\n");
        assert!(text.contains("ignored.json: not JSON"), "{text}");
    }
    // Only there: the other screens have their own text on that row.
    state.connect = Some(super::super::connect::ConnectView::default());
    for size in SIZES {
        let text = rows(&drawn(&state, size)).join("\n");
        assert!(!text.contains("ignored.json: not JSON"), "{text}");
    }
}

#[test]
fn a_change_far_on_a_long_line_is_on_the_screen() {
    let mut state = with_open("src/Cart/Discount.php");
    let run = state.row().unwrap().known.clone().unwrap().run;
    let line = format!("return some({}a > b, 'x')", "value, ".repeat(60));
    let mut detail = detail();
    detail.set_line(23, &line, "a > b", "a >= b");
    state.update(Event::Opened(run, Ok(detail)));
    // In a small terminal the code is a step further.
    for size in [SIZES[0], SIZES[2], SIZES[1]] {
        if size == SIZES[1] {
            press(&mut state, KeyCode::Enter);
        }
        let text = rows(&drawn(&state, size));
        let has = |what: &str| text.iter().any(|row| row.contains(what));
        assert!(has("a > b, 'x')") && has("a >= b, 'x')"), "{text:#?}");
    }
}

/// Setup before it runs, with a question, with a line to type, and at its end.
fn connecting() -> Vec<State> {
    let start = || {
        let mut state = with_files();
        press(&mut state, KeyCode::Char('m'));
        let check = [
            "Python: on, Python 3.14.2 at /usr/bin/python3.",
            "TypeScript and JavaScript: on, Node 24.11.0 at /usr/bin/node.",
            "PHP: off. There is no `php` on your path.",
        ];
        state.update(Event::Checked(check.map(Shown::from).to_vec()));
        state
    };
    let mut asks = start();
    press(&mut asks, KeyCode::Enter);
    let says = "Claude Code: the plugin is there already. Nothing to do.\n\nCursor: add the MCP server `chaos` to /home/sam/.cursor/mcp.json under \"mcpServers\":\n  \"chaos\": {\n    \"args\": [\n      \"mcp\"\n    ],\n    \"command\": \"/home/sam/.local/bin/chaos\"\n  }\nEvery other byte of the file stays as it is, and the file as it was is kept in /home/sam/.cursor/mcp.json.bak.\n";
    asks.update(Event::Setup(Setup::Says(says.into())));
    asks.update(Event::Setup(Setup::AsksYes("Add it? [y/N] ".into())));
    let mut line = start();
    press(&mut line, KeyCode::Enter);
    line.update(Event::Setup(Setup::Says(says.repeat(20))));
    line.update(Event::Setup(Setup::AsksLine(
        "The folder that holds your code (Enter to skip): ".into(),
    )));
    let mut failed = start();
    press(&mut failed, KeyCode::Enter);
    failed.update(Event::Setup(Setup::Ended(Err(
        "the record cannot be written".into(),
    ))));
    vec![start(), asks, line, failed]
}

#[test]
fn setup_is_on_the_screen() {
    for (name, state) in ["ready", "asks", "line", "failed"]
        .into_iter()
        .zip(connecting())
    {
        same_as_saved(&format!("connect-{name}"), &state, SIZES[1]);
    }
    same_as_saved("connect-asks", &connecting()[1], SIZES[0]);
}

#[test]
fn the_end_of_setup_is_told_as_it_was() {
    let left = "Not everything was done: what was left, and why, is above.";
    for (outcome, text, other) in [
        (Outcome::Done, "Setup is done.", left),
        (Outcome::Left, left, "Setup is done."),
    ] {
        let mut state = with_files();
        press(&mut state, KeyCode::Char('m'));
        press(&mut state, KeyCode::Enter);
        state.update(Event::Setup(Setup::Ended(Ok(outcome))));
        let screen = rows(&drawn(&state, SIZES[1])).join("\n");
        assert!(screen.contains(text), "{screen}");
        assert!(!screen.contains(other), "{screen}");
    }
}

/// How far two colours are apart, as WCAG counts it: 1 is the same, 21 is black on white.
fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let light = |(r, g, b): (u8, u8, u8)| {
        let part = |value: u8| {
            let value = f64::from(value) / 255.0;
            match value <= 0.03928 {
                true => value / 12.92,
                false => ((value + 0.055) / 1.055).powf(2.4),
            }
        };
        0.2126 * part(r) + 0.7152 * part(g) + 0.0722 * part(b)
    };
    let (a, b) = (light(a) + 0.05, light(b) + 0.05);
    a.max(b) / a.min(b)
}

/// Each screen says the same in every look. What differs is only how it is said.
#[test]
fn every_screen_can_be_read_in_every_look() {
    let words = |buffer: &Buffer| {
        let rows = rows(buffer).join(" ");
        let words = rows.split(|c: char| !c.is_alphanumeric());
        words
            .filter(|word| !word.is_empty())
            .map(String::from)
            .collect::<Vec<_>>()
    };
    for mut state in states() {
        let is_open = state.open.is_some();
        for size in SIZES {
            state.look = LOOK;
            let as_usual = words(&drawn(&state, size));
            for mode in [Mode::Dark, Mode::Light] {
                for depth in [Depth::Full, Depth::Indexed, Depth::Basic, Depth::None] {
                    for ascii in [false, true] {
                        state.look = Look { mode, depth, ascii };
                        let buffer = drawn(&state, size);
                        let what = format!("{:?} {size:?} open: {is_open}", state.look);
                        if ascii {
                            let all = rows(&buffer).join("\n");
                            assert!(all.is_ascii(), "{what}:\n{all}");
                        } else {
                            assert_eq!(words(&buffer), as_usual, "{what}");
                        }
                        for cell in &buffer.content {
                            is_fit(cell, state.look, &what);
                        }
                    }
                }
            }
        }
    }
}

/// The colour as xterm shows it.
fn on_screen(colour: ratatui::style::Color) -> Option<(u8, u8, u8)> {
    use ratatui::style::Color;
    Some(match colour {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Indexed(at @ 232..) => {
            let grey = 8 + 10 * (at - 232);
            (grey, grey, grey)
        }
        Color::Indexed(at @ 16..) => {
            let part = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
            let at = at - 16;
            (part(at / 36), part(at / 6 % 6), part(at % 6))
        }
        Color::Red => (205, 0, 0),
        Color::Green => (0, 205, 0),
        Color::Yellow => (205, 205, 0),
        Color::Blue => (0, 0, 238),
        Color::Magenta => (205, 0, 205),
        Color::DarkGray => (127, 127, 127),
        Color::LightRed => (255, 0, 0),
        Color::LightGreen => (0, 255, 0),
        Color::LightMagenta => (255, 0, 255),
        _ => return None,
    })
}

fn is_fit(cell: &ratatui::buffer::Cell, look: Look, what: &str) {
    use ratatui::style::Color;
    for colour in [cell.fg, cell.bg] {
        let is_right = match (look.depth, colour) {
            (_, Color::Reset) => true,
            (Depth::Full, Color::Rgb(..)) => true,
            (Depth::Indexed, Color::Indexed(_)) => true,
            (Depth::Basic, Color::Indexed(at)) => at < 16,
            (Depth::Basic, Color::Rgb(..)) => false,
            (Depth::Basic, _) => true,
            _ => false,
        };
        assert!(is_right, "{colour:?} in {what}");
    }
    let is_word = cell.symbol().chars().all(char::is_alphanumeric);
    if let (true, Some(ink)) = (is_word, on_screen(cell.fg)) {
        let ground = on_screen(cell.bg).unwrap_or(match look.mode {
            // The ground of the terminal itself.
            Mode::Dark => (20, 20, 20),
            Mode::Light => (250, 250, 250),
        });
        let apart = contrast(ink, ground);
        assert!(
            apart >= 3.0,
            "{:?} on {ground:?} is {apart:.1}, {} in {what}",
            cell.fg,
            cell.symbol()
        );
    }
}

#[test]
fn an_audit_that_cannot_be_counted_is_not_a_missing_one() {
    let mut state = with_files();
    let mut listing = listing();
    listing.rows.truncate(1);
    let known = listing.rows[0].known.as_mut().unwrap();
    known.problem = Some("/shop/.chaos/ignored.json: not JSON.".into());
    state.update(Event::Listed(listing));
    let text = rows(&drawn(&state, (120, 36))).join("\n");
    assert!(
        text.contains("The results of the audits cannot be read."),
        "{text}"
    );
    assert!(!text.contains("no audit yet"), "{text}");
}

#[test]
fn several_files_that_fail_together_say_why() {
    let mut state = several();
    let why = vec!["The folder for its files is too long.".into()];
    state.update(Event::Ended(Ended::Failed(why)));
    for size in SIZES {
        let text = rows(&drawn(&state, size)).join("\n");
        assert!(text.contains("folder for its files"), "{text}");
    }
}

#[test]
fn every_reason_shows_before_a_change_comes_back() {
    let mut state = with_open("src/Cart/Discount.php");
    let run = state.row().unwrap().known.clone().unwrap().run;
    let mut detail = detail();
    let at = detail.places.iter().position(|p| p.kind == Kind::Ignored);
    let ignored = detail.places[at.unwrap()].clone();
    for (number, reason) in [(51, "Reason two."), (52, "Reason three.")] {
        let mut place = ignored.clone();
        place.changes[0].number = number;
        place.words = vec![reason.into()];
        detail.places.insert(at.unwrap() + 1, place);
    }
    state.update(Event::Opened(run, Ok(detail)));
    for _ in 0..5 {
        press(&mut state, KeyCode::Down);
    }
    for _ in 0..3 {
        press(&mut state, KeyCode::Char(' '));
        press(&mut state, KeyCode::Down);
    }
    press(&mut state, KeyCode::Char('u'));
    for size in SIZES {
        let text = rows(&drawn(&state, size)).join("\n");
        for part in [
            "#25",
            "#51",
            "#52",
            "only read by people",
            "Reason two.",
            "Reason three.",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }
}

#[test]
fn a_file_that_failed_before_the_first_audit_is_in_the_list() {
    let mut state = several();
    let failed = News::Failed("src/Broken.php".into(), "Syntax error on line 3.".into());
    state.update(Event::News(failed));
    state.update(Event::Ended(Ended::Triaged("Audited 4 files.".into())));
    press(&mut state, KeyCode::End);
    for size in SIZES {
        let text = rows(&drawn(&state, size)).join("\n");
        for part in [
            "audit of 7 files",
            "src/Broken.php",
            "failed",
            "Syntax error on line 3.",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }
}

#[test]
fn a_step_of_setup_that_did_not_work_is_not_green() {
    let text = |says: &str, end: Result<Outcome, String>| {
        let mut state = connecting().swap_remove(1);
        press(&mut state, KeyCode::Char('y'));
        state.update(Event::Setup(Setup::Says(says.into())));
        state.update(Event::Setup(Setup::Ended(end)));
        let rows = rows(&drawn(&state, SIZES[0]));
        rows.into_iter()
            .find(|row| row.contains("Cursor  "))
            .unwrap()
    };
    let error = "cannot write /home/sam/.cursor/mcp.json: no access";
    assert!(text("", Err(error.into())).contains("not done"));
    let changed = "/home/sam/.cursor/mcp.json has changed while this question was open.\n";
    assert!(text(changed, Ok(Outcome::Left)).contains("not done"));
    assert!(text("Added.\n", Ok(Outcome::Done)).contains("you said yes"));
}

#[test]
fn setup_that_has_said_nothing_yet_says_what_it_does() {
    let mut state = connecting().swap_remove(0);
    press(&mut state, KeyCode::Enter);
    for size in SIZES {
        let text = rows(&drawn(&state, size)).join("\n");
        assert!(text.contains("Looks which clients are here"), "{text}");
    }
}

#[test]
fn a_later_step_of_setup_does_not_make_an_earlier_one_green() {
    // What the first step says after the yes, how the next one starts, and its answer and end.
    let changed = "/home/sam/claude_desktop_config.json has changed while this question was open, so nothing was written.\n\n";
    let failed = "`claude mcp add` failed, so nothing was recorded for it. What it printed:\n    no access\n\n";
    let cursor = "Cursor: add the MCP server `chaos` to /home/sam/.cursor/mcp.json:\n";
    let there =
        "Cursor: /home/sam/.cursor/mcp.json already has this entry `chaos`. Nothing to do.\n";
    let mut wrong = Vec::new();
    for (step, says) in [("Claude Desktop", changed), ("Claude Code", failed)] {
        for (next, is_asked) in [(cursor, true), (there, false)] {
            let mut state = connecting().swap_remove(0);
            press(&mut state, KeyCode::Enter);
            let says_it = |state: &mut State, text: &str| {
                state.update(Event::Setup(Setup::Says(text.into())));
            };
            says_it(
                &mut state,
                &format!("{step}: add the MCP server `chaos`.\n"),
            );
            state.update(Event::Setup(Setup::AsksYes("Add it? [y/N] ".into())));
            press(&mut state, KeyCode::Char('y'));
            says_it(&mut state, says);
            says_it(&mut state, next);
            if is_asked {
                state.update(Event::Setup(Setup::AsksYes("Add it? [y/N] ".into())));
                press(&mut state, KeyCode::Char('y'));
                says_it(&mut state, "Added.\n");
            }
            state.update(Event::Setup(Setup::Ended(Ok(Outcome::Done))));
            let rows = rows(&drawn(&state, SIZES[0]));
            let row = |name: &str| {
                let name = format!("{name}  ");
                rows.iter().find(|row| row.contains(&name)).unwrap()
            };
            if !row(step).contains("not done") {
                wrong.push((step, is_asked));
            }
            let after = if is_asked {
                "you said yes"
            } else {
                "nothing to ask"
            };
            assert!(row("Cursor").contains(after), "{rows:#?}");
        }
    }
    assert_eq!(wrong, []);
}

#[test]
fn a_long_sentence_keeps_its_end() {
    let says = |text: &'static str, room| short_says(&text.into(), room).as_str().to_string();
    let long = "item.tags?.join(', ') ?? 'none' can be true";
    assert_eq!(says(long, 60), long);
    assert_eq!(says(long, 33), "item.tags?.join(', '… can be true");
    assert_eq!(
        says("exactly MEMBER_YEARS goes unnoticed", 33),
        "exactly MEMBER_YE… goes unnoticed"
    );
    assert_eq!(says(long, 14), "item.tags?.jo…");
}
