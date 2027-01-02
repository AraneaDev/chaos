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
    // What was saved since it began is not in it, so it is read once more after that.
    assert_eq!(state.update(Event::NewRuns), []);
    let first = listing().rows[0].known.clone().unwrap().run;
    assert_eq!(
        state.update(Event::Listed(listing())),
        [
            Action::Order(Order::Read),
            Action::Order(Order::Open(first))
        ]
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
    press(&mut state, KeyCode::Tab);
    press(&mut state, KeyCode::Down);
    let folder = state.files.folder.as_ref().unwrap();
    assert_eq!(folder.as_str(), "src/Cart");
    assert_eq!(state.rows().len(), 3);
    assert_eq!(selected(&state), "src/Cart/Discount.php");
    for _ in 0..2 {
        press(&mut state, KeyCode::BackTab);
    }
    assert_eq!(state.files.folder, None);
    // Before all of them stands the last one.
    press(&mut state, KeyCode::BackTab);
    assert!(state.files.folder.is_some());
    press(&mut state, KeyCode::Tab);
    assert_eq!(state.files.folder, None);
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
    press(&mut state, KeyCode::Right);
    press(&mut state, KeyCode::Right);
    assert_eq!(at(&state), (1, Some(1), 0));
    press(&mut state, KeyCode::Left);
    assert_eq!(at(&state), (1, Some(0), 0));
    press(&mut state, KeyCode::Tab);
    press(&mut state, KeyCode::Down);
    assert_eq!(at(&state), (1, Some(0), 1));
    press(&mut state, KeyCode::Tab);
    press(&mut state, KeyCode::End);
    assert_eq!(at(&state), (7, None, 0));
    press(&mut state, KeyCode::Right);
    assert!(said(&state).contains("only one"));
    press(&mut state, KeyCode::Esc);
    assert!(state.open.is_none());
    assert_eq!(selected(&state), "src/Cart/Discount.php");
}

/// As right after something else has changed what is ignored.
#[test]
fn a_key_that_comes_while_the_audit_is_read_again_says_so_and_moves_nothing() {
    let mut state = with_open("src/Cart/Discount.php");
    press(&mut state, KeyCode::Down);
    let at = |state: &State| state.open.as_ref().unwrap().place;
    assert_eq!(at(&state), 1);
    let details = std::mem::take(&mut state.details);
    for key in [
        KeyCode::Char('i'),
        KeyCode::Char('u'),
        KeyCode::Home,
        KeyCode::Down,
    ] {
        press(&mut state, key);
        assert_eq!(said(&state), STILL_READING, "{key:?}");
        assert!(state.dialog.is_none(), "{key:?}");
        assert_eq!(at(&state), 1, "{key:?}");
    }
    state.details = details;
    press(&mut state, KeyCode::Char('i'));
    assert!(matches!(state.dialog, Some(Dialog::Ignore(_))));
    press(&mut state, KeyCode::Esc);
    state.details.clear();
    press(&mut state, KeyCode::Esc);
    assert!(state.open.is_none(), "it can always be left");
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

fn run_of(at: usize) -> RunId {
    listing().rows[at].known.clone().unwrap().run
}

fn file(name: &str) -> PathBuf {
    std::path::Path::new("/shop").join(name)
}

/// With an audit of the first file under way.
fn auditing() -> State {
    let mut state = with_files();
    let actions = press(&mut state, KeyCode::Char('a'));
    let order = Order::Audit(file("src/Cart/Coupon.php"), Wishes::default());
    assert_eq!(actions, [Action::Order(order)]);
    assert!(state.shows_job && state.is_busy());
    state
}

fn done() -> Event {
    Event::Ended(Ended::Audited {
        run: Some("abcdef".parse().unwrap()),
        says: "Audited: score 90.".into(),
        notes: Vec::new(),
    })
}

fn said(state: &State) -> &str {
    state.said.as_ref().map_or("", |said| said.text.as_str())
}

#[test]
fn an_audit_shows_its_result_when_it_is_done() {
    let mut state = auditing();
    state.update(Event::Progress { done: 3, total: 9 });
    let job = state.job.as_ref().unwrap();
    assert_eq!((job.done, job.total), (3, 9));
    // The file is read again, because the run is new.
    let files = vec![file("src/Cart/Coupon.php")];
    assert_eq!(state.update(done()), [Action::Order(Order::Refresh(files))]);
    assert!(!state.shows_job && !state.is_busy());
    assert_eq!(
        state.open.as_ref().unwrap().file,
        file("src/Cart/Coupon.php")
    );
    assert_eq!(said(&state), "Audited: score 90.");
}

#[test]
fn a_reader_who_went_on_is_not_moved() {
    let mut state = auditing();
    press(&mut state, KeyCode::Esc);
    press(&mut state, KeyCode::Down);
    assert!(!state.shows_job && state.is_busy());
    state.update(done());
    assert!(state.open.is_none());
    assert_eq!(selected(&state), "src/Invoice/Round.php");
    assert_eq!(said(&state), "Audited: score 90.");

    let mut state = auditing();
    press(&mut state, KeyCode::Char('p'));
    state.update(Event::Ended(Ended::Failed(vec!["No test.".into()])));
    assert!(said(&state).contains("Press p to see why"));
    press(&mut state, KeyCode::Char('p'));
    assert!(state.shows_job);
}

#[test]
fn there_is_one_job_at_a_time() {
    let mut state = auditing();
    for key in ['a', 'v'] {
        assert_eq!(press(&mut state, KeyCode::Char(key)), []);
        assert!(said(&state).contains("runs already"), "{key}");
    }
    assert_eq!(control(&mut state, 'z'), []);
    assert!(said(&state).starts_with("Not while an audit runs"));
    assert_eq!(
        press(&mut state, KeyCode::Char('x')),
        [Action::Order(Order::Stop)]
    );
    assert!(state.is_busy(), "it cleans up first");
    state.update(Event::Ended(Ended::Stopped));
    assert!(
        !state.is_busy() && state.shows_job,
        "what is left of it stays on the screen"
    );
    press(&mut state, KeyCode::Char('x'));
    assert_eq!(said(&state), "Nothing runs now.");
    assert_eq!(press(&mut state, KeyCode::Char('q')), [Action::Leave(0)]);
}

#[test]
fn quitting_with_a_job_asks_and_then_cleans_up() {
    let mut state = auditing();
    assert_eq!(press(&mut state, KeyCode::Char('q')), []);
    assert_eq!(press(&mut state, KeyCode::Enter), [], "only y is a yes");
    press(&mut state, KeyCode::Char('n'));
    assert!(state.dialog.is_none() && state.is_busy());
    press(&mut state, KeyCode::Char('q'));
    assert_eq!(
        press(&mut state, KeyCode::Char('y')),
        [Action::Order(Order::Stop)]
    );
    assert!(state.leaving.is_some() && state.shows_job);
    assert_eq!(press(&mut state, KeyCode::Char('a')), []);
    assert_eq!(
        state.update(Event::Ended(Ended::Stopped)),
        [Action::Leave(0)]
    );
}

#[test]
fn ctrl_c_and_a_signal_clean_up_first() {
    let mut state = auditing();
    press(&mut state, KeyCode::Char('?'));
    assert_eq!(control(&mut state, 'c'), [Action::Order(Order::Stop)]);
    assert!(state.help.is_none() && state.shows_job);
    assert_eq!(state.job.as_ref().unwrap().phase, Phase::Stopping);
    // The first one decides how it ends.
    state.update(Event::Leave);
    // It was done just before it could be stopped.
    assert_eq!(state.update(done()), [Action::Leave(0)]);
    assert_eq!(
        auditing().update(Event::Leave),
        [Action::Order(Order::Stop)]
    );
}

#[test]
fn verify_marks_what_it_has_said() {
    let mut state = with_open("src/Cart/Discount.php");
    let run = run_of(2);
    let order = Action::Order(Order::Verify(run.clone()));
    assert_eq!(press(&mut state, KeyCode::Char('v')), [order]);
    let change = |number| crate::verify::Change {
        number,
        line: 1,
        function: "f".into(),
        mutator: crate::mutant::Mutator::Number,
        original: "1".into(),
        replacement: "2".into(),
        hint: None,
    };
    let report = crate::verify::VerifyReport {
        file: "src/Cart/Discount.php".into(),
        run: run.to_string(),
        seconds: 1,
        now_caught: vec![change(17)],
        still_possible: Vec::new(),
        failing_tests: Vec::new(),
        still_missed: vec![change(21)],
        gone: vec![change(22)],
        unknown: vec![],
        ignored: 0,
        not_checked: 0,
        partial: false,
        notes: vec![],
    };
    state.update(Event::Ended(Ended::Verified(Box::new(report))));
    assert_eq!(
        said(&state),
        "Verified: 1 now caught, 1 still missed, 1 gone."
    );
    assert_eq!(state.checked(&run, 17), Some(&Checked::Caught));
    assert_eq!(state.checked(&run, 21), Some(&Checked::Missed));
    assert_eq!(state.checked(&run, 30), None);
    assert!(state.open.is_some() && !state.shows_job);
}

#[test]
fn what_cannot_be_tested_says_why() {
    let mut state = with_files();
    press(&mut state, KeyCode::End);
    assert_eq!(press(&mut state, KeyCode::Char('a')), []);
    assert!(said(&state).starts_with("Python cannot be tested here"));
    let mut state = with_open("src/index.php");
    assert_eq!(press(&mut state, KeyCode::Char('v')), []);
    assert!(said(&state).starts_with("This file has no audit yet"));
    let mut state = with_open("web/forms/check.ts");
    assert_eq!(press(&mut state, KeyCode::Char('v')), []);
    assert!(said(&state).starts_with("Every mistake in this file is caught"));
}

fn asked(state: &State) -> Vec<u32> {
    match &state.dialog {
        Some(Dialog::Ignore(a) | Dialog::BringBack(a)) => {
            a.changes.iter().map(|c| c.number).collect()
        }
        _ => Vec::new(),
    }
}

#[test]
fn a_change_is_ignored_with_a_reason() {
    let mut state = with_open("src/Cart/Discount.php");
    press(&mut state, KeyCode::Char('i'));
    assert_eq!(asked(&state), [17]);
    assert_eq!(press(&mut state, KeyCode::Enter), [], "it needs a reason");
    // Every letter is text here, also those that are keys elsewhere.
    type_in(&mut state, "quit? ");
    state.update(Event::Paste("no\n".into()));
    let order = |reason: &str| {
        Action::Order(Order::Ignore {
            run: run_of(2),
            numbers: vec![17],
            reason: Some(reason.into()),
            seen: Vec::new(),
        })
    };
    assert_eq!(press(&mut state, KeyCode::Enter), [order("quit? no")]);
    assert_eq!(press(&mut state, KeyCode::Enter), [], "once is enough");
    state.update(Event::Ignored(Err("The file is read-only.".into())));
    assert!(matches!(&state.dialog, Some(Dialog::Ignore(a)) if a.error.is_some()));
    assert_eq!(press(&mut state, KeyCode::Enter), [order("quit? no")]);
    let read = state.update(Event::Ignored(Ok(("Ignored 1 change.".into(), Vec::new()))));
    let files = vec![file("src/Cart/Discount.php")];
    assert_eq!(read, [Action::Order(Order::Refresh(files))]);
    assert!(state.dialog.is_none());
}

#[test]
fn several_changes_go_at_once() {
    let mut state = with_open("src/Cart/Discount.php");
    press(&mut state, KeyCode::Char(' '));
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Right);
    // Who went to one of them means that one, and otherwise it is the whole row.
    press(&mut state, KeyCode::Char(' '));
    press(&mut state, KeyCode::Char('i'));
    assert_eq!(asked(&state), [17, 22]);
    press(&mut state, KeyCode::Esc);
    press(&mut state, KeyCode::Up);
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Char(' '));
    press(&mut state, KeyCode::Char('i'));
    assert_eq!(asked(&state), [17, 21, 22]);
    press(&mut state, KeyCode::Esc);
    press(&mut state, KeyCode::Char(' '));
    press(&mut state, KeyCode::Char('i'));
    assert_eq!(asked(&state), [17]);
    press(&mut state, KeyCode::Esc);
    press(&mut state, KeyCode::Esc);
    assert!(state.open.as_ref().unwrap().picked.is_empty());
    press(&mut state, KeyCode::Esc);
    assert!(state.open.is_none());
}

#[test]
fn only_what_is_ignored_comes_back() {
    let mut state = with_open("src/Cart/Discount.php");
    press(&mut state, KeyCode::Char('u'));
    assert!(state.dialog.is_none() && said(&state).starts_with("This is not ignored"));
    for _ in 0..5 {
        press(&mut state, KeyCode::Down);
    }
    press(&mut state, KeyCode::Char('i'));
    assert!(state.dialog.is_none() && said(&state).starts_with("Only a mistake that"));
    press(&mut state, KeyCode::Char('u'));
    assert_eq!(asked(&state), [25]);
    assert_eq!(press(&mut state, KeyCode::Enter), []);
    let order = Order::Ignore {
        run: run_of(2),
        numbers: vec![25],
        reason: None,
        seen: vec![(25, "The price list is only read by people.".into())],
    };
    assert_eq!(
        press(&mut state, KeyCode::Char('y')),
        [Action::Order(order)]
    );
    // What is gone or a note cannot be chosen.
    state.update(Event::Ignored(Ok(("Done.".into(), Vec::new()))));
    let mut state = with_open("src/Cart/Discount.php");
    press(&mut state, KeyCode::End);
    press(&mut state, KeyCode::Char(' '));
    assert!(said(&state).starts_with("This cannot be chosen"));
}

#[test]
fn all_files_in_the_list_go_after_a_yes() {
    let mut state = with_files();
    press(&mut state, KeyCode::Char('/'));
    type_in(&mut state, "web/");
    press(&mut state, KeyCode::Enter);
    press(&mut state, KeyCode::Char('A'));
    assert!(matches!(&state.dialog, Some(Dialog::AuditAll(files, 0)) if files.len() == 4));
    assert_eq!(press(&mut state, KeyCode::Enter), []);
    let actions = press(&mut state, KeyCode::Char('y'));
    let [Action::Order(Order::AuditAll(files))] = &actions[..] else {
        panic!("{actions:?}");
    };
    // The one without an audit goes first.
    assert!(files[0].ends_with("columns.ts"), "{files:?}");
    let (sort, check) = (
        Shown::from("web/table/sort.ts"),
        Shown::from("web/forms/check.ts"),
    );
    let chosen = vec![(sort.clone(), 30), (check.clone(), 10)];
    state.update(Event::News(News::Chosen(chosen)));
    state.update(Event::News(News::Started(sort.clone())));
    state.update(Event::Progress {
        done: 30,
        total: 40,
    });
    press(&mut state, KeyCode::Enter);
    assert!(state.shows_job, "it has no result yet");
    let row = News::Audited {
        name: sort,
        score: Some(60),
        missed: 12,
        possible: 0,
        worst: None,
    };
    state.update(Event::News(row));
    state.update(Event::News(News::Started(check.clone())));
    let job = state.job.as_ref().unwrap();
    assert_eq!((job.row, job.total), (1, 40), "the reader goes along");
    assert_eq!(
        job.parts[1].part,
        Part::Runs {
            since: state.now,
            before: 30
        }
    );
    press(&mut state, KeyCode::Up);
    state.update(Event::News(News::Failed(check, "No test.".into())));
    press(&mut state, KeyCode::Enter);
    assert_eq!(state.open.as_ref().unwrap().file, file("web/table/sort.ts"));
}

#[test]
fn no_more_files_go_at_once_than_a_triage_takes() {
    let mut state = with_files();
    let mut many = listing();
    let one = many.rows[0].clone();
    for at in 0..40 {
        let mut row = one.clone();
        row.file = file(&format!("{at}.php"));
        many.rows.push(row);
    }
    let left = many.rows.iter().filter(|row| row.off.is_none()).count() - MAX_FILES;
    state.update(Event::Listed(many));
    press(&mut state, KeyCode::Char('A'));
    let Some(Dialog::AuditAll(files, left_out)) = &state.dialog else {
        panic!("no question");
    };
    assert_eq!((files.len(), *left_out), (MAX_FILES, left));
}

#[test]
fn an_audit_can_have_options() {
    let mut state = with_files();
    press(&mut state, KeyCode::Char('o'));
    type_in(&mut state, "main");
    let wishes = Wishes {
        diff_base: Some("main".into()),
        ..Wishes::default()
    };
    let order = Order::Audit(file("src/Cart/Coupon.php"), wishes);
    assert_eq!(press(&mut state, KeyCode::Enter), [Action::Order(order)]);
    let mut state = auditing();
    press(&mut state, KeyCode::Char('o'));
    assert!(state.dialog.is_none() && said(&state).contains("runs already"));
}

use super::super::samples::with_settings;

#[test]
fn settings_are_changed_and_then_written() {
    let (_tmp, mut state) = with_settings();
    for _ in 0..4 {
        press(&mut state, KeyCode::Down);
    }
    press(&mut state, KeyCode::Enter);
    // The keys are text now.
    press(&mut state, KeyCode::Backspace);
    type_in(&mut state, "q");
    press(&mut state, KeyCode::Enter);
    assert!(state.settings.as_ref().unwrap().error.is_some());
    press(&mut state, KeyCode::Backspace);
    press(&mut state, KeyCode::Enter);
    let draft = |state: &State| state.settings.as_ref().unwrap().draft().unwrap().clone();
    assert_eq!(draft(&state).value("time_limit").as_deref(), Some("90"));
    // Neither leaving nor quitting loses it without a question.
    press(&mut state, KeyCode::Esc);
    assert!(matches!(
        state.dialog,
        Some(Dialog::Unwritten { quits: false })
    ));
    press(&mut state, KeyCode::Char('n'));
    assert_eq!(press(&mut state, KeyCode::Char('q')), []);
    press(&mut state, KeyCode::Char('n'));
    // Nothing is written before a yes.
    assert_eq!(press(&mut state, KeyCode::Char('w')), []);
    assert_eq!(press(&mut state, KeyCode::Enter), []);
    press(&mut state, KeyCode::Char('n'));
    assert!(state.dialog.is_none() && state.settings.as_ref().unwrap().has_changes());
    press(&mut state, KeyCode::Char('w'));
    let actions = press(&mut state, KeyCode::Char('y'));
    let written = Box::new(draft(&state));
    assert_eq!(actions, [Action::Order(Order::Write(written.clone()))]);
    assert_eq!(press(&mut state, KeyCode::Char('w')), [], "once is enough");
    let mut on_disk = written;
    on_disk.write().unwrap();
    let done = Event::Written(Scope::Project, Ok((on_disk, None)));
    assert_eq!(state.update(done), []);
    assert!(said(&state).ends_with("chaos.toml is written."));
    press(&mut state, KeyCode::Esc);
    assert!(state.settings.is_none() && state.dialog.is_none());
}

#[test]
fn what_may_run_asks_once_more_and_is_read_again() {
    let (_tmp, mut state) = with_settings();
    press(&mut state, KeyCode::Tab);
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Enter);
    assert_eq!(press(&mut state, KeyCode::Char('w')), []);
    assert_eq!(press(&mut state, KeyCode::Enter), []);
    let actions = press(&mut state, KeyCode::Char('y'));
    let [Action::Order(Order::Write(draft))] = &actions[..] else {
        panic!("{actions:?}");
    };
    assert_eq!(
        draft.value("allow_project_commands").as_deref(),
        Some("true")
    );
    let done = Event::Written(Scope::User, Ok((draft.clone(), None)));
    assert_eq!(state.update(done), [Action::Order(Order::Reload)]);
}

/// The list and the run of Discount.php after another audit: the numbers are others, and a new
/// place stands before the rest.
fn another_run() -> (Listing, RunId, Detail) {
    let mut after = listing();
    let row = after.rows.iter_mut();
    let row = { row }.find(|row| row.name.as_str() == "src/Cart/Discount.php");
    let known = row.unwrap().known.as_mut().unwrap();
    known.run = "bbbb01".parse().unwrap();
    let run = known.run.clone();
    let mut detail = super::super::samples::detail();
    for place in &mut detail.places {
        place.line += u32::from(place.line > 0) * 3;
        for change in &mut place.changes {
            change.number += 1;
        }
    }
    let mut first = detail.places[0].clone();
    first.line = 3;
    first.changes[0].number = 17;
    first.changes[0].original = "$new > 1".into();
    detail.places.insert(0, first);
    (after, run, detail)
}

#[test]
fn chosen_changes_belong_to_one_run() {
    let mut state = with_open("src/Cart/Discount.php");
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Char(' '));
    let (after, run, detail) = another_run();
    state.update(Event::Listed(after));
    assert!(state.open.as_ref().unwrap().picked.is_empty());
    assert!(
        said(&state).contains("not chosen any more"),
        "{}",
        said(&state)
    );
    state.update(Event::Opened(run.clone(), Ok(detail)));
    // The cursor is on the same change, which has another number now.
    assert_eq!(state.open.as_ref().unwrap().place, 2);
    press(&mut state, KeyCode::Char('i'));
    assert_eq!(asked(&state), [22, 23]);
    let Some(Dialog::Ignore(asking)) = &state.dialog else {
        panic!();
    };
    assert_eq!(asking.run, run);
}

#[test]
fn what_is_asked_stays_with_the_run_it_was_shown_for() {
    let mut state = with_open("src/Cart/Discount.php");
    let before = run_of(2);
    press(&mut state, KeyCode::Char('i'));
    type_in(&mut state, "No");
    let (after, run, detail) = another_run();
    state.update(Event::Listed(after));
    state.update(Event::Opened(run, Ok(detail)));
    let order = Order::Ignore {
        run: before,
        numbers: vec![17],
        reason: Some("No".into()),
        seen: Vec::new(),
    };
    assert_eq!(press(&mut state, KeyCode::Enter), [Action::Order(order)]);
}

#[test]
fn a_wish_to_read_during_reading_is_kept() {
    let mut state = state();
    state.start();
    press(&mut state, KeyCode::Char('r'));
    let actions = state.update(Event::Listed(listing()));
    assert!(actions.contains(&Action::Order(Order::Read)), "{actions:?}");
}

#[test]
fn a_file_without_code_to_test_is_only_counted() {
    let mut state = with_files();
    let mut listing = listing();
    let at = listing.rows.iter().position(|row| row.known.is_none());
    listing.rows[at.unwrap()].is_bare = true;
    let name = listing.rows[at.unwrap()].name.clone();
    state.update(Event::Listed(listing));
    assert_eq!(state.bare(), 1);
    assert!(state.rows().iter().all(|row| row.name != name));
}

#[test]
fn the_cursor_goes_on_after_an_ignore() {
    let mut state = with_open("src/Cart/Discount.php");
    let goes = asked_numbers(&mut state);
    state.update(Event::Ignored(Ok(("Done.".into(), Vec::new()))));
    // In the new list the change is among the ignored ones, and the next one took its place.
    let mut detail = super::super::samples::detail();
    let mut gone = detail.places.remove(0);
    assert_eq!(gone.changes[0].number, goes[0]);
    let next = detail.places[0].changes[0].number;
    gone.kind = Kind::Ignored;
    let end = detail.places.len();
    detail.places.insert(end - 1, gone);
    let row = state.row().unwrap().clone();
    let fresh = Fresh {
        rows: vec![(row.file, row.known, false)],
        problems: Vec::new(),
    };
    let read = state.update(Event::Fresh(fresh));
    assert_eq!(read, [Action::Order(Order::Open(run_of(2)))]);
    state.update(Event::Opened(run_of(2), Ok(detail)));
    assert_eq!(asked_numbers(&mut state)[0], next);
}

/// What `i` is about, without doing it.
fn asked_numbers(state: &mut State) -> Vec<u32> {
    press(state, KeyCode::Char('i'));
    asked(state)
}

#[test]
fn an_answer_that_was_read_before_a_change_is_not_kept() {
    let mut state = with_open("src/Cart/Discount.php");
    let run = run_of_row(&state);
    let open = Action::Order(Order::Open(run.clone()));
    let row = state.row().unwrap().clone();
    let fresh = || {
        Event::Fresh(Fresh {
            rows: vec![(row.file.clone(), row.known.clone(), false)],
            problems: Vec::new(),
        })
    };
    assert_eq!(state.update(fresh()), std::slice::from_ref(&open));
    // While that is read, something else is ignored or saved.
    assert_eq!(state.update(fresh()), []);
    let old = super::super::samples::detail();
    let again = state.update(Event::Opened(run.clone(), Ok(old)));
    assert_eq!(again, [open]);
    assert!(state.detail(&run).is_none());
}

#[test]
fn the_first_list_is_by_name_and_the_next_starts_at_the_weakest() {
    let mut state = state();
    state.start();
    let mut early = listing();
    early.is_early = true;
    for row in &mut early.rows {
        row.known = None;
    }
    early
        .rows
        .sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    let first = early.rows[0].name.clone();
    state.update(Event::Listed(early.clone()));
    assert_eq!(selected(&state), first.as_str());
    state.update(Event::Listed(listing()));
    assert_eq!(selected(&state), listing().rows[0].name.as_str());
    // Who moved already stays where they are.
    state.update(Event::Listed(early));
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Down);
    let file = selected(&state).to_string();
    state.update(Event::Listed(listing()));
    assert_eq!(selected(&state), file);
}

#[test]
fn the_panels_of_a_small_screen_take_turns() {
    let mut state = with_open("src/Cart/Discount.php");
    let to = |state: &mut State, key| {
        press(state, key);
        state.panel()
    };
    assert_eq!(to(&mut state, KeyCode::Tab), FilePanel::Code);
    assert_eq!(to(&mut state, KeyCode::Tab), FilePanel::Places);
    state.size = (80, 24);
    for panel in [FilePanel::Code, FilePanel::Test, FilePanel::Places] {
        assert_eq!(to(&mut state, KeyCode::Tab), panel);
    }
    assert_eq!(to(&mut state, KeyCode::BackTab), FilePanel::Test);
    // In a terminal that grows, the test shows always.
    state.size = (120, 38);
    assert_eq!(state.panel(), FilePanel::Places);
    state.size = (80, 24);
    assert_eq!(to(&mut state, KeyCode::Esc), FilePanel::Places);
    assert!(state.open.is_some());
    press(&mut state, KeyCode::Esc);
    assert!(state.open.is_none());
}

fn run_of_row(state: &State) -> RunId {
    state.row().unwrap().known.as_ref().unwrap().run.clone()
}

#[test]
fn setup_asks_here_and_only_y_is_a_yes() {
    let mut state = with_files();
    assert_eq!(
        press(&mut state, KeyCode::Char('m')),
        [Action::Order(Order::Check)]
    );
    assert_eq!(
        press(&mut state, KeyCode::Enter),
        [Action::Order(Order::Setup)]
    );
    assert_eq!(press(&mut state, KeyCode::Enter), [], "it runs already");
    let ask = Setup::AsksYes("It runs this:\n  claude mcp add\nDo it? [y/N] ".into());
    state.update(Event::Setup(ask));
    let question = |state: &State| match &state.connect.as_ref().unwrap().phase {
        connect::Phase::Asks(question) => question.text.as_str().to_string(),
        phase => format!("{phase:?}"),
    };
    assert_eq!(question(&state), "Do it?");
    for code in [KeyCode::Enter, KeyCode::Esc, KeyCode::Char(' ')] {
        assert_eq!(press(&mut state, code), []);
    }
    assert_eq!(press(&mut state, KeyCode::Char('q')), []);
    let yes = Order::Answer(Some("yes".into()));
    assert_eq!(press(&mut state, KeyCode::Char('y')), [Action::Order(yes)]);
    assert_eq!(
        press(&mut state, KeyCode::Char('y')),
        [],
        "one answer to one question"
    );
    state.update(Event::Setup(Setup::AsksLine("The folder: ".into())));
    type_in(&mut state, "/shop qy");
    let line = Order::Answer(Some("/shop qy".into()));
    assert_eq!(press(&mut state, KeyCode::Enter), [Action::Order(line)]);
    let end = Event::Setup(Setup::Ended(Ok(crate::setup::Outcome::Done)));
    assert_eq!(state.update(end), [Action::Order(Order::Reload)]);
    let lines: Vec<&str> = state
        .connect
        .as_ref()
        .unwrap()
        .lines
        .iter()
        .map(Shown::as_str)
        .collect();
    assert_eq!(
        lines,
        [
            "It runs this:",
            "  claude mcp add",
            "Do it?  yes",
            "The folder:  /shop qy"
        ]
    );
    press(&mut state, KeyCode::Esc);
    assert!(state.connect.is_none());
}

#[test]
fn a_run_that_comes_in_during_a_question_does_not_deny_what_enter_does() {
    let mut state = with_open("src/Cart/Discount.php");
    press(&mut state, KeyCode::Char(' '));
    press(&mut state, KeyCode::Char('i'));
    let (after, _, _) = another_run();
    state.update(Event::Listed(after));
    let said = said(&state);
    assert!(
        !said.contains("not chosen any more") && said.contains("enter still ignores"),
        "{said}"
    );
}

#[test]
fn a_repaired_file_is_not_broken_any_more_and_reading_ends() {
    let mut state = with_files();
    let mut broken = listing();
    let problem: Shown = "/shop/.chaos/ignored.json: not JSON.".into();
    broken.rows[0].known.as_mut().unwrap().problem = Some(problem.clone());
    broken.problems = vec![problem];
    let file = broken.rows[0].file.clone();
    press(&mut state, KeyCode::Char('r'));
    assert!(said(&state).starts_with("Reading"));
    state.update(Event::Listed(broken));
    assert_eq!(said(&state), "");
    let fresh = Fresh {
        rows: vec![(file, listing().rows[0].known.clone(), false)],
        problems: Vec::new(),
    };
    state.update(Event::Fresh(fresh));
    assert_eq!(state.listing.as_ref().unwrap().problems, []);
}

#[test]
fn a_reason_that_was_not_on_the_screen_is_asked_about_first() {
    let mut state = with_open("src/Cart/Discount.php");
    press(&mut state, KeyCode::Char('i'));
    type_in(&mut state, "Mine");
    press(&mut state, KeyCode::Enter);
    let number = asked(&state)[0];
    state.update(Event::OtherReasons(vec![(number, "Theirs".into())]));
    let Some(Dialog::Ignore(asking)) = &state.dialog else {
        panic!();
    };
    assert!(!asking.is_sent && asking.error.is_some());
    let actions = press(&mut state, KeyCode::Enter);
    let [Action::Order(Order::Ignore { seen, reason, .. })] = &actions[..] else {
        panic!("{actions:?}");
    };
    assert_eq!(reason.as_deref(), Some("Mine"));
    assert_eq!(seen[..], [(number, "Theirs".into())]);
}

/// The app looks at the file by itself. What the list behind a question says was not in the question.
#[test]
fn a_reason_that_is_read_behind_an_open_question_does_not_count_as_seen() {
    let mut state = with_open("src/Cart/Discount.php");
    let run = run_of_row(&state);
    let row = state.row().unwrap().clone();
    press(&mut state, KeyCode::Char('i'));
    state.update(Event::Fresh(Fresh {
        rows: vec![(row.file, row.known, false)],
        problems: Vec::new(),
    }));
    let mut detail = super::super::samples::detail();
    detail.places[0].kind = super::super::data::Kind::Ignored;
    detail.places[0].words = vec!["Theirs".into()];
    state.update(Event::Opened(run, Ok(detail)));
    assert_eq!(asked(&state), [17], "the question stays");
    type_in(&mut state, "Mine");
    let actions = press(&mut state, KeyCode::Enter);
    let [Action::Order(Order::Ignore { seen, .. })] = &actions[..] else {
        panic!("{actions:?}");
    };
    assert_eq!(seen[..], []);
}

#[test]
fn who_has_not_moved_stays_at_the_top_when_empty_files_go_down() {
    let mut state = with_files();
    let mut all = listing();
    for row in &mut all.rows {
        row.known = None;
    }
    state.update(Event::Listed(all.clone()));
    state.files.row = 0;
    let first = state.row().unwrap().file.clone();
    state.update(Event::Bare(vec![first.clone()]));
    assert_eq!(state.files.row, 0);
    assert_ne!(state.row().unwrap().file, first);
}

#[test]
fn a_filter_shows_only_one_kind_of_file() {
    let mut state = with_files();
    let all = state.rows().len();
    let mut seen = Vec::new();
    for _ in 0..4 {
        press(&mut state, KeyCode::Char('f'));
        seen.push((state.files.only, state.rows().len()));
        assert_eq!(state.files.row, 0);
        press(&mut state, KeyCode::Down);
    }
    // The one that cannot be audited is not a file that waits for an audit.
    let wanted = [
        (Only::Weak, 10),
        (Only::Edited, 1),
        (Only::NoAudit, 3),
        (Only::All, all),
    ];
    assert_eq!(seen, wanted);
    press(&mut state, KeyCode::Char('f'));
    press(&mut state, KeyCode::Esc);
    assert_eq!((state.files.only, state.rows().len()), (Only::All, all));
    // Kinds without a file are not stops.
    let mut none = listing();
    none.rows.drain(..11);
    state.update(Event::Listed(none));
    press(&mut state, KeyCode::Char('f'));
    assert_eq!(state.files.only, Only::NoAudit);
    press(&mut state, KeyCode::Char('f'));
    assert_eq!(state.files.only, Only::All);
}

#[test]
fn leaving_the_search_keeps_the_selected_file() {
    for key in [KeyCode::Enter, KeyCode::Tab] {
        let mut state = with_files();
        press(&mut state, KeyCode::Char('/'));
        type_in(&mut state, "cart");
        press(&mut state, KeyCode::Down);
        let name = selected(&state).to_string();
        assert_eq!(state.files.row, 1);
        press(&mut state, key);
        assert!(!state.files.is_searching);
        assert_eq!(selected(&state), name);
    }
}

#[test]
fn a_search_finds_words_in_any_order() {
    let mut state = with_files();
    press(&mut state, KeyCode::Char('/'));
    type_in(&mut state, "php Cart ");
    assert_eq!(state.rows().len(), 3);
    type_in(&mut state, "disc");
    assert_eq!(state.row().unwrap().name.as_str(), "src/Cart/Discount.php");
}

#[test]
fn a_page_is_what_shows() {
    let mut state = with_files();
    state.files.page.set(4);
    press(&mut state, KeyCode::PageDown);
    assert_eq!(state.files.row, 4);
    press(&mut state, KeyCode::PageDown);
    press(&mut state, KeyCode::PageUp);
    assert_eq!(state.files.row, 4);
    press(&mut state, KeyCode::End);
    press(&mut state, KeyCode::PageDown);
    assert_eq!(state.files.row, state.rows().len() - 1);
}
