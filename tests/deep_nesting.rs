//! Source nested far deeper than Python allows must give an error and never overflow the
//! stack, which cannot be caught.

use chaos::project::Language;
use chaos::python::find::{FindOptions, find_mutants};
use std::path::Path;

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

/// The deepest of a shape that is let through does not overflow. Each shape has a test of its
/// own, since some take over a GB: they can then run one at a time.
fn does_not_overflow(source: &str) {
    let found = find_mutants(source, &FindOptions::default())
        .unwrap_or_else(|e| panic!("{e} in {}", &source[..30]));
    let out =
        chaos::python::instrument::instrument(source, &found.mutants, "token", Path::new("/tmp/r"))
            .unwrap();
    assert!(!out.source.is_empty());
    let keys =
        chaos::identity::keys(source, Path::new("a.py"), Language::Python, &found.mutants).unwrap();
    assert_eq!(keys.len(), found.mutants.len());
}

#[test]
fn the_deepest_sum_does_not_overflow() {
    does_not_overflow(&format!("x = 1{}\n", "+1".repeat(11_900)));
}

#[test]
fn the_deepest_call_chain_does_not_overflow() {
    does_not_overflow(&format!("x = f{}\n", "()".repeat(11_900)));
}

#[test]
fn the_deepest_attribute_chain_does_not_overflow() {
    does_not_overflow(&format!("x = a{}\n", ".b".repeat(11_900)));
}

#[test]
fn the_deepest_row_of_nots_does_not_overflow() {
    does_not_overflow(&format!("x = {}1\n", "not ".repeat(3_000)));
}

#[test]
fn the_deepest_row_of_signs_does_not_overflow() {
    does_not_overflow(&format!("x = {}1\n", "-".repeat(11_900)));
}

#[test]
fn the_deepest_row_of_lambdas_does_not_overflow() {
    does_not_overflow(&format!("x = {}1\n", "lambda a,b:".repeat(11_900)));
}

#[test]
fn the_deepest_elif_ladder_does_not_overflow() {
    let mut elifs = String::from("if a:\n    pass\n");
    for i in 0..5900 {
        elifs.push_str(&format!("elif a == {i}:\n    x = a + 1\n"));
    }
    does_not_overflow(&elifs);
}

#[test]
fn the_deepest_nesting_of_brackets_does_not_overflow() {
    let link = "[1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+";
    let nested = format!("x = {}1 + 1{}\n", link.repeat(197), "]".repeat(197));
    does_not_overflow(&nested);
}

#[test]
fn the_deepest_nesting_of_f_strings_does_not_overflow() {
    let nested = format!("x = {}1{}\n", "f\"{".repeat(95), "}\"".repeat(95));
    does_not_overflow(&nested);
}

#[test]
fn a_million_lambdas_are_refused() {
    refuses(&format!("x = {}1\n", "lambda:".repeat(1_000_000)));
}

#[test]
fn lambdas_with_parameters_are_refused_too() {
    refuses(&format!("x = {}1\n", "lambda a,b:".repeat(600_000)));
    refuses(&format!("x = [{}1]\n", "lambda a,b:".repeat(600_000)));
}

#[test]
fn long_chains_of_shifts_are_refused() {
    refuses(&format!("x = 1{}\n", "<<1".repeat(600_000)));
    refuses(&format!("x = 1{}\n", ">>1".repeat(600_000)));
}

#[test]
fn brackets_inside_a_template_string_are_refused() {
    for prefix in ["t", "T", "rt", "tR"] {
        refuses(&format!(
            "x = {prefix}\"{{{}1{}}}\"\n",
            "[".repeat(600_000),
            "]".repeat(600_000)
        ));
    }
}

#[test]
fn a_backslash_does_not_hide_a_field_of_an_f_string() {
    for prefix in ["f", "rf"] {
        refuses(&format!(
            "x = {prefix}\"\\{{{}1{}}}\"\n",
            "[".repeat(600_000),
            "]".repeat(600_000)
        ));
    }
}

#[test]
fn usual_code_with_the_same_parts_is_accepted() {
    let lambdas: String = (0..20_000)
        .map(|i| format!("    lambda a, b={i}: a << b >> 1,\n"))
        .collect();
    let keys: String = (0..20_000)
        .map(|i| format!("    'k{i}': lambda a, b: a + b,\n"))
        .collect();
    for source in [
        format!("F = [\n{lambdas}]\n"),
        format!("F = {{\n{keys}}}\n"),
        "x = 1\ny = f\"\\{x}\" + rf\"\\{x}\\\"\" + f\"\\\\{x}\\N{EM DASH}\"\n".to_string(),
        "z = 1 if\"{\" else 2\n".to_string(),
    ] {
        let found = find_mutants(&source, &FindOptions::default());
        assert!(found.is_ok(), "{found:?}");
    }
}

#[test]
fn a_million_brackets_inside_an_f_string_are_refused() {
    refuses(&format!(
        "x = f\"{{{}1{}}}\"\n",
        "[".repeat(1_000_000),
        "]".repeat(1_000_000)
    ));
}

#[test]
fn f_strings_inside_f_strings_are_refused_too() {
    let nested = format!("x = {}1{}\n", "f\"{".repeat(1000), "}\"".repeat(1000));
    refuses(&nested);
}

#[test]
fn the_shapes_that_python_compiles_are_accepted_also_on_a_small_stack() {
    let mut ladder = String::from("if a:\n    pass\n");
    for i in 0..4000 {
        ladder.push_str(&format!("elif a == {i}:\n    x = a + 1\n"));
    }
    let small: String = (0..2500)
        .map(|i| format!("def f{i}(a):\n    if a:\n        return 1\n    elif a == 2:\n        return 2\n    elif a == 3:\n        return 3\n"))
        .collect();
    let sources = vec![
        format!("x = 1{}\n", "+1".repeat(5000)),
        format!("x = f{}\n", "()".repeat(2000)),
        format!(
            "x = 1{}\nmatch x:\n    case 1{}:\n        pass\n",
            "|1".repeat(2100),
            "|1".repeat(2100)
        ),
        ladder,
        small,
    ];
    // The caller has 2 MB, as a thread of a test or a worker may.
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            for source in &sources {
                let found = find_mutants(source, &FindOptions::default())
                    .unwrap_or_else(|e| panic!("{e} in {}", &source[..20]));
                let out = chaos::python::instrument::instrument(
                    source,
                    &found.mutants,
                    "token",
                    std::path::Path::new("/tmp/r"),
                )
                .unwrap();
                assert!(!out.source.is_empty());
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

fn rust_mutants(source: &str) -> Result<usize, String> {
    chaos::rust::find::find_mutants(source, &FindOptions::default())
        .map(|found| found.mutants.len())
        .map_err(|error| error.to_string())
}

#[test]
fn a_million_brackets_in_rust_are_refused() {
    let count = 1_000_000;
    for (open, close) in [("(", ")"), ("[", "]"), ("{", "}")] {
        for close in [close, ""] {
            let source = format!("fn f() {{\n{}{}}}", open.repeat(count), close.repeat(count));
            let error = rust_mutants(&source).unwrap_err();
            assert!(
                error.ends_with("the code is nested too deep"),
                "{open}{close}: {error}"
            );
        }
    }
}

/// Nearly the most of each shape that is let through.
#[test]
fn the_deepest_rust_that_is_let_through_does_not_overflow() {
    for (before, link, middle, after) in [
        ("a = 1", " + 1", "", ""),
        ("a = b", " && b", "", ""),
        ("a = b", ".c()", "", ""),
        ("a = b", "()", "", ""),
        ("a = b", "?", "", ""),
        ("a = b", " as c", "", ""),
        ("a = ", "!", "b", ""),
        ("a = ", "-", "b", ""),
        ("", "a = ", "b", ""),
        ("a = ", "&", "b", ""),
        ("a = ", "|| ", "b", ""),
        ("", "return ", "b", ""),
        ("if a { b() }", " else if a { b() }", "", ""),
        ("a = ", "(", "b", ")"),
        ("a = ", "[", "1", "]"),
        ("a = ", "b(", "1", ")"),
        ("", "{", "b()", "}"),
        ("", "if a {", "b()", "}"),
        ("", "a(|| {", "b()", "})"),
        ("", "match a { _ => ", "b()", "}"),
        ("a = ", "vec![", "b", "]"),
        ("let a: ", "A<", "B", ">"),
        ("let a: ", "&", "B", ""),
        ("fn g() -> ", "A<", "B", ">"),
        ("fn g() -> ", "&", "B", ""),
        ("fn g() -> ", "(u8, ", "B", ")"),
        ("fn g() -> ", "Option<", "B", ">"),
        ("let ", "&", "b", " = c"),
        ("let ", "A(", "b", ")"),
    ] {
        let end = if before.starts_with("fn") {
            "{ b }"
        } else {
            ";"
        };
        let source = |count: usize| {
            format!(
                "fn f() {{ {before}{}{middle}{}{end} }}",
                link.repeat(count),
                after.repeat(count)
            )
        };
        let mut count = 40_000;
        // What is refused takes no time.
        while let Err(error) = rust_mutants(&source(count)) {
            assert!(error.ends_with("nested too deep"), "{link}: {error}");
            count = count * 95 / 100;
        }
        assert!((700..40_000).contains(&count), "{count} of {link}");
    }
}
