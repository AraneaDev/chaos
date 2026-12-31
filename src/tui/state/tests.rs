use super::super::look::Asked;
use super::*;

fn state() -> State {
    let var = |name: &str| match name {
        "COLORTERM" => Some("truecolor".to_string()),
        "LANG" => Some("C.UTF-8".to_string()),
        _ => None,
    };
    State::new(Look::of(Asked::default(), var), "shop".into(), 1_000_000)
}

fn press(state: &mut State, code: KeyCode) -> Vec<Action> {
    state.update(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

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
