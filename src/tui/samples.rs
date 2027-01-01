//! A made-up project, for the tests of the logic and of the drawings.

use super::data::{ChangeRow, Detail, Edit, Kind, Known, Listing, Place, Row};
use super::live::{Begun, Heard, Seen};
use super::look::{Depth, Look, Mode};
use super::paint::Tones;
use super::state::{Event, State};
use super::text::shown;
use crate::reopen::Count;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

pub const LOOK: Look = Look {
    mode: Mode::Dark,
    depth: Depth::Full,
    ascii: false,
};

pub const NOW: u64 = 1_000_000;
const HOUR: u64 = 3600;

const CODE: &str = r"<?php

namespace Shop\Cart;

use Shop\Clock;
use Shop\Prices;

/** What a customer pays less. */
final class Discount
{
    private int $limit = 65;

    // Every price in euros.

    public function __construct(
        private Clock $clock,
        private Prices $prices,
    ) {}

    /** Lower price for older customers. */
    public function discount(int $age, float $sum): float
    {
        if ($age > 65) {
            return $sum * 0.9;
        }

        return $sum;
    }

    /** Steps of ten, for the price list. */
    public function steps(): array
    {
        return range(0, 100, 10);
    }

    public function isMember(User $user): bool
    {
        return $user->since() && $user->active();
    }

    public function refund(float $sum): float
    {
        return $sum - 5;
    }
}
";

pub fn state() -> State {
    State::new(LOOK, "shop".into(), NOW)
}

/// With the list and the runs of the selected files read.
pub fn with_files() -> State {
    let mut state = state();
    state.start();
    state.update(Event::Listed(listing()));
    for row in listing().rows {
        if let Some(known) = row.known {
            state.update(Event::Opened(known.run, Ok(detail())));
        }
    }
    state
}

/// With this file open.
pub fn with_open(name: &str) -> State {
    let mut state = with_files();
    let at = state
        .rows()
        .iter()
        .position(|row| row.name.as_str() == name);
    state.files.row = at.unwrap();
    press(&mut state, KeyCode::Enter);
    state
}

pub fn press(state: &mut State, code: KeyCode) -> Vec<super::state::Action> {
    state.update(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

pub fn type_in(state: &mut State, text: &str) {
    for c in text.chars() {
        press(state, KeyCode::Char(c));
    }
}

pub fn listing() -> Listing {
    let rows = [
        ("src/Cart/Coupon.php", 0, 0, 14, 2, 14),
        ("src/Invoice/Round.php", 17, 17, 4, 2, 0),
        ("src/Cart/Discount.php", 34, 6, 3, 2, 0),
        ("src/Stock/Reserve.php", 44, 14, 3, 2, 0),
        ("web/table/sort.ts", 45, 12, 0, 26, 0),
        ("src/Invoice/Total.php", 42, 9, 1, 26, 0),
        ("web/forms/address.ts", 36, 6, 2, 26, 0),
        ("src/Tax/Rates.php", 23, 4, 0, 74, 0),
        ("src/Cart/Basket.php", 65, 8, 0, 74, 0),
        ("src/Stock/Level.php", 30, 3, 0, 74, 0),
        ("web/forms/check.ts", 21, 0, 0, 74, 0),
    ];
    let mut listing = Listing::default();
    for (at, (name, caught, survived, not_reached, hours, _)) in rows.into_iter().enumerate() {
        let known = Known {
            run: format!("4f2a{at:02x}").parse().unwrap(),
            saved_at: NOW - hours * HOUR,
            count: Count {
                caught,
                survived,
                not_reached,
                ignored: usize::from(at == 2),
                ..Count::default()
            },
            is_part: false,
            is_edited: at == 5,
            problem: None,
        };
        listing.rows.push(row(name, Some(known)));
    }
    for name in [
        "src/Mail/Send.php",
        "src/index.php",
        "web/table/very/long/path/to/a/folder/that/goes/on/columns.ts",
    ] {
        listing.rows.push(row(name, None));
    }
    listing.rows[11].is_older = true;
    let mut off = row("tools/label.py", None);
    off.off = Some("Python cannot be tested here: there is no pytest in this project.".into());
    listing.rows.push(off);
    listing
}

pub fn row(name: &str, known: Option<Known>) -> Row {
    let parent = Path::new(name).parent().unwrap();
    Row {
        file: Path::new("/shop").join(name),
        name: shown(name),
        folder: shown(parent.to_str().unwrap()),
        known,
        is_older: false,
        off: None,
        is_bare: false,
    }
}

/// The first `from` on that line becomes `to`.
fn edit_in(source: &str, line: usize, from: &str, to: &str) -> Edit {
    let before: usize = source
        .split_inclusive('\n')
        .take(line - 1)
        .map(str::len)
        .sum();
    let start = before + source[before..].find(from).unwrap();
    Edit {
        from: line,
        to: line,
        span: start..start + from.len(),
        replacement: to.into(),
        tones: Tones::default(),
    }
}

fn place(
    kind: Kind,
    line: u32,
    function: &'static str,
    says: &'static str,
    changes: &[(u32, &'static str, &'static str)],
    // The test that is missing, or why it is ignored.
    words: &'static str,
) -> Place {
    let is_missed = kind <= Kind::NotReached;
    let changes = changes.iter().map(|(number, from, to)| ChangeRow {
        number: *number,
        original: (*from).into(),
        replacement: (*to).into(),
        tests_run: (kind == Kind::Survived).then_some(4),
        edit: (kind != Kind::Gone).then(|| edit_in(CODE, line as usize, from, to)),
        test: if is_missed { words.into() } else { "".into() },
    });
    Place {
        kind,
        line,
        function: function.into(),
        says: says.into(),
        changes: changes.collect(),
        words: (!is_missed).then(|| words.into()).into_iter().collect(),
    }
}

/// What an audit of this file says when it begins.
pub fn begun() -> Begun {
    let code = "\
<?php
final class Discount
{
    public function discount(int $age, float $sum): float
    {
        if ($age > 65) {
            return $sum * 0.9;
        }
        return $sum;
    }

    public function isMember(User $user, int $years): bool
    {
        return $years >= 3 && $user->active();
    }

    public function refund(float $sum): float
    {
        $cost = $sum > 50 ? 0 : 5;
        return max(0, $sum - $cost);
    }
}
";
    let file = std::path::Path::new("Discount.php");
    let found = crate::php::find::find_mutants(code, file, &Default::default());
    Begun {
        source: code.to_string(),
        language: crate::project::Language::Php,
        mutants: found.unwrap().mutants,
        known: Vec::new(),
    }
}

/// An audit that has tried some of them.
pub fn running() -> State {
    let mut state = with_files();
    press(&mut state, KeyCode::Char('a'));
    let begun = begun();
    let mutants = begun.mutants.clone();
    let total = mutants.len();
    state.update(Event::Heard(Heard::Begins(Box::new(begun))));
    let (not_reached, rest): (Vec<_>, Vec<_>) =
        (mutants.iter()).partition(|m| m.function.contains("refund"));
    let tried = rest.iter().take(rest.len() * 2 / 3).enumerate();
    let mut outcomes: Vec<(u32, Seen)> = Vec::new();
    outcomes.extend(not_reached.iter().map(|m| (m.id, Seen::NotReached)));
    outcomes.extend(tried.map(|(at, m)| match at % 3 {
        0 => (m.id, Seen::Missed),
        _ => (m.id, Seen::Caught),
    }));
    for (at, (id, seen)) in outcomes.into_iter().enumerate() {
        state.update(Event::Heard(Heard::Trying(id)));
        state.update(Event::Heard(Heard::Outcome(id, seen)));
        let done = at + 1;
        state.update(Event::Progress { done, total });
        state.tick(state.now + 1);
    }
    state
}

pub fn detail() -> Detail {
    use Kind::{Gone, Ignored, NotReached, Survived};
    let uncalled = "no test calls this function";
    let user = "$user->since() && $user->active()";
    let places = vec![
        place(
            Survived,
            23,
            "Discount.discount",
            "exactly 65 goes unnoticed",
            &[(17, "$age > 65", "$age >= 65")],
            "Call discount() so that $age is exactly 65, and check what it returns.",
        ),
        place(
            Survived,
            24,
            "Discount.discount",
            "0.9 can be another number",
            &[(21, "0.9", "1.9"), (22, "0.9", "0")],
            "Write a test of discount() that fails when 0.9 is another number.",
        ),
        place(
            Survived,
            38,
            "Discount.isMember",
            "&& can be ||",
            &[(30, user, "$user->since() || $user->active()")],
            "Write a test of isMember() that fails when && is ||.",
        ),
        place(
            Survived,
            38,
            "Discount.isMember",
            "&& $user->active() can be left out",
            &[(31, user, "$user->since()")],
            "Write a test of isMember() that fails when && $user->active() is left out.",
        ),
        place(
            NotReached,
            43,
            "Discount.refund",
            uncalled,
            &[
                (40, "$sum - 5", "$sum + 5"),
                (41, "$sum - 5", "$sum * 5"),
                (42, "5", "6"),
            ],
            "Write a test that calls refund(), and check what it does. No test runs it now.",
        ),
        place(
            Ignored,
            33,
            "Discount.steps",
            "100 can be another number",
            &[(25, "100", "101")],
            "The price list is only read by people.",
        ),
        place(
            Gone,
            12,
            "Discount.old",
            "12 can be 13",
            &[(9, "12", "13")],
            "This code is gone or written otherwise since the audit.",
        ),
        place_of_note("The folder `var` is not copied, because git ignores it."),
    ];
    let count = Count {
        caught: 34,
        survived: 6,
        not_reached: 3,
        ignored: 1,
        ..Count::default()
    };
    let mut detail = Detail {
        count,
        score: count.score(),
        places,
        source: CODE.into(),
        ..Detail::default()
    };
    detail.paint(Path::new("a.php"));
    detail
}

/// One file, in which all that is left are possible weak spots.
pub fn with_possible() -> State {
    let count = Count {
        caught: 34,
        possible: 2,
        ..Count::default()
    };
    let mut listing = listing();
    listing.rows.truncate(1);
    let known = listing.rows[0].known.as_mut().unwrap();
    (known.count, known.is_edited, known.is_part) = (count, false, false);
    let run = known.run.clone();
    let mut detail = detail();
    let why = "Only a test that was left out runs this code: DiscountTest::testRefund.";
    let changes = [(40, "$sum - 5", "$sum + 5"), (42, "5", "6")];
    detail.places = vec![place(
        Kind::Possible,
        43,
        "Discount.refund",
        "- can be +",
        &changes,
        why,
    )];
    for change in &mut detail.places[0].changes {
        change.test = "Repair DiscountTest::testRefund first.".into();
    }
    (detail.count, detail.score) = (count, count.score());
    let mut state = state();
    state.start();
    state.update(Event::Listed(listing));
    state.update(Event::Opened(run, Ok(detail)));
    state
}

fn place_of_note(text: &'static str) -> Place {
    Place {
        kind: Kind::Note,
        line: 0,
        function: "".into(),
        says: "".into(),
        changes: Vec::new(),
        words: vec![text.into()],
    }
}

/// With the settings open, of files in a folder that goes with the first value.
pub fn with_settings() -> (tempfile::TempDir, State) {
    use crate::config::edit::{Draft, Scope};
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().canonicalize().unwrap();
    let text = "# Tests that need the shop\nexclude = [\"build\", \"docs\"]\nrunner = \"phpunit\"\n\n# CI is slow\ntime_limit = 900\n";
    std::fs::write(folder.join("chaos.toml"), text).unwrap();
    let read = |scope, name| Draft::read_at(scope, &folder.join(name), &folder).map_err(shown);
    let files = [
        read(Scope::Project, "chaos.toml"),
        read(Scope::User, "config.toml"),
    ];
    let mut state = with_files();
    press(&mut state, KeyCode::Char('s'));
    state.update(Event::Settings(Box::new(files)));
    (tmp, state)
}

impl Detail {
    /// Puts another line there, with one change in it.
    pub fn set_line(&mut self, line: usize, text: &str, from: &str, to: &str) {
        let mut lines: Vec<&str> = self.source.lines().collect();
        lines[line - 1] = text;
        self.source = lines.join("\n");
        let places = self.places.iter_mut();
        let place = { places }.find(|place| place.line as usize == line);
        place.unwrap().changes[0].edit = Some(edit_in(&self.source, line, from, to));
        self.paint(Path::new("a.php"));
    }
}
