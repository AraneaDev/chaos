use super::*;
use crate::python::find::find_mutants;

const CODE: &str = "\
def price(total):
    if total > 20:
        return total * 0.9
    return total

def refund(total):
    cost = 5
    return total - cost
";

fn begun() -> Begun {
    Begun {
        source: CODE.to_string(),
        language: Language::Python,
        mutants: find_mutants(CODE, &Default::default()).unwrap().mutants,
        known: Vec::new(),
    }
}

fn id(begun: &Begun, replacement: &str) -> u32 {
    let mut all = begun.mutants.iter();
    all.find(|m| m.replacement == replacement).unwrap().id
}

fn words(live: &Live) -> Vec<String> {
    let row = |row: &Found| {
        format!(
            "{} {} {} {}",
            row.line,
            row.function.as_str(),
            row.says.as_str(),
            row.count
        )
    };
    live.found().iter().map(row).collect()
}

#[test]
fn an_outcome_that_is_taken_back_goes_from_the_screen() {
    let begun = begun();
    let (limit, always) = (id(&begun, "total >= 20"), id(&begun, "False"));
    let mut live = Live::new(begun);
    let total = live.total();
    live.hear(&Heard::Outcome(limit, Seen::Missed));
    live.hear(&Heard::Outcome(always, Seen::Missed));
    let both = [
        "2 price() total > 20 can be false 1",
        "2 price() exactly 20 goes unnoticed 1",
    ];
    assert_eq!(words(&live), both, "the newest first");
    live.hear(&Heard::Outcome(limit, Seen::Missed));
    assert_eq!(words(&live), both, "the same outcome is no news");
    live.hear(&Heard::Outcome(always, Seen::Caught));
    assert_eq!(words(&live), both[1..]);
    assert_eq!((live.count().caught, live.count().survived), (1, 1));
    assert_eq!(live.to_go(), total - 2);
}

#[test]
fn what_starts_over_keeps_only_what_was_known() {
    let mut begun = begun();
    let (limit, always) = (id(&begun, "total >= 20"), id(&begun, "False"));
    begun.known = vec![(limit, Seen::Missed), (9999, Seen::Missed)];
    let mut live = Live::new(begun);
    let total = live.total();
    live.hear(&Heard::Trying(always));
    live.hear(&Heard::Outcome(always, Seen::Missed));
    let now = live.now().unwrap();
    assert_eq!(
        (now.0.as_str(), now.1.as_str()),
        ("line 2, price()", "total > 20 -> False")
    );
    live.hear(&Heard::StartsOver);
    assert_eq!(words(&live), ["2 price() exactly 20 goes unnoticed 1"]);
    assert_eq!((live.to_go(), live.now()), (total - 1, None));
}

#[test]
fn what_no_test_gets_to_counts_as_soon_as_that_is_known() {
    let begun = begun();
    let ids: Vec<u32> = begun.mutants.iter().map(|m| m.id).collect();
    let mut live = Live::new(begun);
    live.hear(&Heard::Outcome(ids[0], Seen::Caught));
    live.hear(&Heard::Unreached(vec![ids[0], ids[1], ids[2], 9999]));
    let count = live.count();
    assert_eq!((count.caught, count.not_reached), (1, 2));
    assert_eq!(live.to_go(), ids.len() - 3);
    // A file that is tried last gets there after all.
    live.hear(&Heard::Outcome(ids[1], Seen::Caught));
    assert_eq!((live.count().caught, live.count().not_reached), (2, 1));
    assert!(live.is_unsure());
    live.hear(&Heard::Outcome(ids[2], Seen::NotReached));
    assert!(!live.is_unsure());
    // A doc test runs with one that has an outcome, and does not count twice for the speed.
    let tried = live.tried();
    live.hear(&Heard::Trying(ids[0]));
    assert!(live.is_unsure() && live.now().is_some());
    live.hear(&Heard::Outcome(ids[0], Seen::Missed));
    assert_eq!(live.tried(), tried);
    live.hear(&Heard::StartsOver);
    assert!(!live.is_unsure());
    assert_eq!(live.to_go(), ids.len());
}

#[test]
fn a_function_that_no_test_calls_is_one_row() {
    let begun = begun();
    let of_refund: Vec<u32> = (begun.mutants.iter())
        .filter(|m| m.function == "refund")
        .map(|m| m.id)
        .collect();
    let has_body = |m: &Mutant| matches!(m.place, Place::FunctionBody { .. });
    assert!(
        begun
            .mutants
            .iter()
            .any(|m| m.function == "refund" && has_body(m))
    );
    let mut live = Live::new(begun);
    for id in &of_refund[1..] {
        live.hear(&Heard::Outcome(*id, Seen::NotReached));
    }
    assert!(
        words(&live)
            .iter()
            .all(|row| row.contains("no test gets here"))
    );
    live.hear(&Heard::Outcome(of_refund[0], Seen::NotReached));
    let count = of_refund.len();
    let row = format!("7 refund() no test calls this function {count}");
    let first = words(&live).remove(0);
    assert_eq!(first, row);
    assert_eq!(words(&live).len(), 1);
}

#[test]
fn a_method_has_its_class_when_another_one_has_that_name() {
    let source = "\
class Cart:
    def total(self):
        return 1

    def rows(self):
        return 2

class Order:
    def total(self):
        return 3
";
    let begun = Begun {
        source: source.to_string(),
        language: Language::Python,
        mutants: find_mutants(source, &Default::default()).unwrap().mutants,
        known: Vec::new(),
    };
    let ids: Vec<u32> = begun.mutants.iter().map(|m| m.id).collect();
    let mut live = Live::new(begun);
    for id in ids {
        live.hear(&Heard::Outcome(id, Seen::Missed));
    }
    let words = words(&live);
    for name in [" Cart.total() ", " rows() ", " Order.total() "] {
        assert!(words.iter().any(|row| row.contains(name)), "{words:#?}");
    }
}

#[test]
fn there_is_no_score_when_nothing_could_be_started() {
    let begun = begun();
    let ids: Vec<u32> = begun.mutants.iter().map(|m| m.id).collect();
    let mut live = Live::new(begun);
    let reason = reason::NO_JOB;
    let seen = Seen::from(&Outcome::NotMeasured { reason });
    live.hear(&Heard::Outcome(ids[0], seen));
    live.hear(&Heard::Outcome(ids[1], Seen::NotReached));
    let count = live.count();
    assert_eq!((count.no_result, count.not_started), (1, 1));
    assert_eq!((count.score(), count.lowest_score()), (None, None));
    live.hear(&Heard::Outcome(ids[0], Seen::Caught));
    assert_eq!(live.count().score(), Some(50));
}
