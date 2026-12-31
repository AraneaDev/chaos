//! A made-up project, for the tests of the logic and of the drawings.

use super::data::{ChangeRow, Detail, Edit, Kind, Known, Listing, Place, Row};
use super::look::{Depth, Look, Mode};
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
    }
}

fn place(
    kind: Kind,
    line: u32,
    mutator: &'static str,
    function: &'static str,
    changes: &[(u32, &'static str, &'static str)],
    words: &[&'static str],
) -> Place {
    let changes = changes.iter().map(|(number, from, to)| ChangeRow {
        number: *number,
        original: (*from).into(),
        replacement: (*to).into(),
        tests_run: (kind == Kind::Survived).then_some(4),
        edit: (kind != Kind::Gone).then(|| edit_in(CODE, line as usize, from, to)),
    });
    Place {
        kind,
        line,
        mutator: mutator.into(),
        function: function.into(),
        changes: changes.collect(),
        words: words.iter().map(|word| (*word).into()).collect(),
    }
}

pub fn detail() -> Detail {
    use Kind::{Gone, Ignored, NotReached, Survived};
    let limit = "No test notices what happens exactly on this limit.";
    let not_reached = "None of the tests that ran reaches this code.";
    let places = vec![
        place(
            Survived,
            23,
            "boundary",
            "Discount.discount",
            &[(17, "$age > 65", "$age >= 65")],
            &[limit],
        ),
        place(
            Survived,
            24,
            "arithmetic",
            "Discount.discount",
            &[
                (21, "$sum * 0.9", "$sum / 0.9"),
                (22, "$sum * 0.9", "$sum + 0.9"),
            ],
            &["No test notices when this calculation is done differently."],
        ),
        place(
            Survived,
            38,
            "logic",
            "Discount.isMember",
            &[
                (
                    30,
                    "$user->since() && $user->active()",
                    "$user->since() || $user->active()",
                ),
                (31, "$user->since() && $user->active()", "$user->since()"),
                (32, "$user->since() && $user->active()", "$user->active()"),
            ],
            &[
                "No test notices when both sides are not needed.",
                "The first side.",
                "The last side.",
            ],
        ),
        place(
            NotReached,
            43,
            "arithmetic",
            "Discount.refund",
            &[(40, "$sum - 5", "$sum + 5"), (41, "$sum - 5", "$sum * 5")],
            &[not_reached],
        ),
        place(
            NotReached,
            43,
            "number",
            "Discount.refund",
            &[(42, "5", "6")],
            &[not_reached],
        ),
        place(
            Ignored,
            33,
            "number",
            "Discount.steps",
            &[(25, "100", "101")],
            &["The price list is only read by people."],
        ),
        place(
            Gone,
            12,
            "number",
            "Discount.old",
            &[(9, "12", "13")],
            &["This code is gone or written otherwise since the audit."],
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
    Detail {
        count,
        score: count.score(),
        places,
        code: CODE.lines().map(shown).collect(),
        source: CODE.into(),
        limit: None,
    }
}

fn place_of_note(text: &'static str) -> Place {
    Place {
        kind: Kind::Note,
        line: 0,
        mutator: "".into(),
        function: "".into(),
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
        self.code = self.source.lines().map(shown).collect();
        let places = self.places.iter_mut();
        let place = { places }.find(|place| place.line as usize == line);
        place.unwrap().changes[0].edit = Some(edit_in(&self.source, line, from, to));
    }
}
