use super::super::samples::{listing, press, state, type_in, with_files, with_open};
use super::*;

fn control(state: &mut State, c: char) -> Vec<Action> {
    state.update(Event::Key(KeyEvent::new(
        KeyCode::Char(c),
        KeyModifiers::CONTROL,
    )))
}

#[test]
fn leaving_is_one_key_when_nothing_runs() {
    assert_eq!(press(&mut state(), KeyCode::Char('q')), [Action::Leave(0)]);
    assert_eq!(control(&mut state(), 'c'), [Action::Leave(0)]);
    assert_eq!(control(&mut state(), 'z'), [Action::Sleep]);
    assert_eq!(state().update(Event::Leave), [Action::Leave(1)]);
}

#[test]
fn the_help_moves_and_any_other_key_closes_it() {
    let mut state = state();
    press(&mut state, KeyCode::Char('?'));
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Up);
    assert_eq!(state.help, Some(1));
    // Not a quit: it only closes what is open.
    assert_eq!(press(&mut state, KeyCode::Char('q')), []);
    assert_eq!(state.help, None);
}

#[test]
fn a_paste_presses_no_keys() {
    let mut state = state();
    assert_eq!(state.update(Event::Paste("q".into())), []);
    assert_eq!(state.help, None);
}

fn selected(state: &State) -> &str {
    state.row().map_or("", |row| row.name.as_str())
}

#[test]
fn the_app_starts_with_reading_and_does_not_read_twice_at_once() {
    let mut state = state();
    assert_eq!(state.start(), [Action::Order(Order::Read)]);
    assert_eq!(state.update(Event::NewRuns), []);
    let first = listing().rows[0].known.clone().unwrap().run;
    assert_eq!(
        state.update(Event::Listed(listing())),
        [Action::Order(Order::Open(first))]
    );
    assert_eq!(
        press(&mut state, KeyCode::Char('r')),
        [Action::Order(Order::Read)]
    );
}

#[test]
fn moving_fast_reads_only_the_run_where_it_ends() {
    let mut state = state();
    state.start();
    let run = |at: usize| listing().rows[at].known.clone().unwrap().run;
    state.update(Event::Listed(listing()));
    for _ in 0..4 {
        assert_eq!(press(&mut state, KeyCode::Down), []);
    }
    let answer = Event::Opened(run(0), Err("gone".into()));
    assert_eq!(state.update(answer), [Action::Order(Order::Open(run(4)))]);
    assert_eq!(state.update(Event::Opened(run(4), Err("gone".into()))), []);
    assert_eq!(press(&mut state, KeyCode::Home), [], "what was read stays");
}

#[test]
fn the_cursor_stays_in_the_list_and_on_its_file() {
    let mut state = with_files();
    press(&mut state, KeyCode::Up);
    assert_eq!(selected(&state), "src/Cart/Coupon.php");
    press(&mut state, KeyCode::End);
    assert_eq!(selected(&state), "tools/label.py");
    press(&mut state, KeyCode::PageUp);
    press(&mut state, KeyCode::Char('k'));
    assert_eq!(selected(&state), "src/Stock/Reserve.php");
    let mut other = listing();
    other.rows.remove(0);
    state.update(Event::Listed(other));
    assert_eq!(selected(&state), "src/Stock/Reserve.php");
    // Its file is gone, and the list is shorter than where the cursor was.
    let mut other = listing();
    other.rows.truncate(2);
    state.update(Event::Listed(other));
    assert_eq!(selected(&state), "src/Invoice/Round.php");
    state.update(Event::Listed(Listing::default()));
    assert!(state.row().is_none());
    press(&mut state, KeyCode::Enter);
    assert!(state.open.is_none());
}

#[test]
fn searching_and_folders_leave_fewer_files() {
    let mut state = with_files();
    press(&mut state, KeyCode::Char('/'));
    // Letters are text now.
    type_in(&mut state, "Rq");
    assert_eq!(state.rows().len(), 0);
    press(&mut state, KeyCode::Backspace);
    press(&mut state, KeyCode::Backspace);
    state.update(Event::Paste("cart".into()));
    assert_eq!(state.rows().len(), 3);
    press(&mut state, KeyCode::Down);
    assert_eq!(selected(&state), "src/Cart/Discount.php");
    press(&mut state, KeyCode::Enter);
    assert!(!state.files.is_searching && state.open.is_none());
    press(&mut state, KeyCode::Esc);
    assert_eq!(state.rows().len(), listing().rows.len());

    press(&mut state, KeyCode::Tab);
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Down);
    let folder = state.files.folder.as_ref().unwrap();
    assert_eq!(folder.as_str(), "src/Cart");
    assert_eq!(state.rows().len(), 3);
    // A folder that has no files any more.
    let mut other = listing();
    other.rows.truncate(1);
    other.rows[0].folder = "lib".into();
    state.update(Event::Listed(other));
    assert_eq!(state.files.folder, None);
}

#[test]
fn an_open_file_moves_by_its_panels() {
    let mut state = with_open("src/Cart/Discount.php");
    let at = |state: &State| {
        let open = state.open.as_ref().unwrap();
        (open.place, open.change, open.scrolled)
    };
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Tab);
    press(&mut state, KeyCode::End);
    assert_eq!(at(&state), (1, 1, 0));
    press(&mut state, KeyCode::Tab);
    press(&mut state, KeyCode::Down);
    assert_eq!(at(&state), (1, 1, 1));
    press(&mut state, KeyCode::Tab);
    press(&mut state, KeyCode::End);
    assert_eq!(at(&state), (7, 0, 0));
    press(&mut state, KeyCode::Esc);
    assert!(state.open.is_none());
    assert_eq!(selected(&state), "src/Cart/Discount.php");
}

#[test]
fn a_key_without_a_use_says_so() {
    let mut state = with_files();
    press(&mut state, KeyCode::Char('g'));
    assert!(
        state
            .said
            .as_ref()
            .unwrap()
            .text
            .as_str()
            .starts_with("g does nothing here")
    );
    press(&mut state, KeyCode::Down);
    assert_eq!(state.said, None);
}
