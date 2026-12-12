//! Source nested far deeper than Python allows must give an error and never overflow the
//! stack, which cannot be caught.

use chaos::python::find::{FindOptions, find_mutants};

fn refuses(source: &str) {
    let error = find_mutants(source, &FindOptions::default()).unwrap_err();
    assert!(error.to_string().contains("deep"), "{error}");
}

#[test]
fn deeply_nested_brackets_are_refused() {
    refuses(&format!("x = {}1{}\n", "[".repeat(1200), "]".repeat(1200)));
}

#[test]
fn a_very_long_sum_is_refused() {
    refuses(&format!("x = 1{}\n", "+1".repeat(30_000)));
}

#[test]
fn a_very_long_call_chain_is_refused() {
    refuses(&format!("x = f{}\n", "()".repeat(30_000)));
}

#[test]
fn a_very_long_elif_ladder_is_refused() {
    let mut source = String::from("if a:\n    pass\n");
    for i in 0..30_000 {
        source.push_str(&format!("elif a == {i}:\n    pass\n"));
    }
    refuses(&source);
}

#[test]
fn nesting_that_python_accepts_is_still_mutated() {
    let source = format!("x = {}1 + 2{}\n", "[".repeat(150), "]".repeat(150));
    assert!(
        !find_mutants(&source, &FindOptions::default())
            .unwrap()
            .mutants
            .is_empty()
    );
    let table: String = (0..20_000)
        .map(|i| format!("    Row({i}, -{i}),\n"))
        .collect();
    let source = format!("ROWS = [\n{table}]\n");
    assert!(find_mutants(&source, &FindOptions::default()).is_ok());
}

#[test]
fn the_deepest_shapes_that_are_let_through_do_not_overflow() {
    let mut elifs = String::from("if a:\n    pass\n");
    for i in 0..3900 {
        elifs.push_str(&format!("elif a == {i}:\n    x = a + 1\n"));
    }
    let nested = format!(
        "x = {}1 + 1{}\n",
        "[1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+".repeat(198),
        "]".repeat(198)
    );
    let sources = [
        format!("x = 1{}\n", "+1".repeat(3900)),
        format!("x = f{}\n", "()".repeat(3900)),
        format!("x = a{}\n", ".b".repeat(3900)),
        elifs,
        nested,
    ];
    for source in &sources {
        let found = find_mutants(source, &FindOptions::default())
            .unwrap_or_else(|e| panic!("{e} in {}", &source[..30]));
        let out = chaos::python::instrument::instrument(
            source,
            &found.mutants,
            "token",
            std::path::Path::new("/tmp/r"),
        );
        assert!(!out.source.is_empty());
    }
}
