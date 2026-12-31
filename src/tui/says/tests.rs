use super::*;
use crate::find::FindOptions;
use crate::{php, python, rust, typescript};
use std::path::Path;

fn found(file: &str, source: &str) -> Vec<Mutant> {
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    let path = Path::new(file);
    match Language::of(path).unwrap() {
        Language::Python => python::find::find_mutants(source, &options),
        Language::TypeScript => typescript::find::find_mutants(source, path, &options),
        Language::Php => php::find::find_mutants(source, path, &options),
        Language::Rust => rust::find::find_mutants(source, &options),
    }
    .unwrap()
    .mutants
}

/// The first change with this replacement, in words and with its test.
fn said(file: &str, source: &str, replacement: &str) -> (String, String) {
    let language = Language::of(Path::new(file)).unwrap();
    let all = found(file, source);
    let mutant = all.iter().find(|m| m.replacement == replacement);
    let mutant = mutant.unwrap_or_else(|| {
        let all: Vec<&str> = all.iter().map(|m| m.replacement.as_str()).collect();
        panic!("{replacement} is not in {all:#?}")
    });
    (
        mistake(mutant, language),
        test(mutant, Around { source, language }),
    )
}

const PRICE: &str = "\
def price(total, items):
    if total > 20 and items:
        log(total, str(items))
        return total * 0.9
    for item in items:
        if not item.ok:
            continue
        total += 1
    names = [\"a\", \"b\"]
    return names
";

#[test]
fn python_in_plain_words() {
    let cases = [
        (
            "total >= 20",
            "exactly 20 is not tested",
            "Call price() so that total is exactly 20, and check what happens then.",
        ),
        (
            "total > 20 or items",
            "and can be or",
            "Write a test of price() that fails when and is or.",
        ),
        (
            "total / 0.9",
            "* can be /",
            "Write a test of price() that fails when * is /.",
        ),
        (
            "break",
            "this loop can stop here",
            "Write a test of price() that fails when this loop stops here.",
        ),
        (
            "item.ok",
            "item.ok can be the opposite",
            "Write a test of price() that fails when item.ok is the opposite.",
        ),
    ];
    for (replacement, says, test) in cases {
        let (is, its_test) = said("a.py", PRICE, replacement);
        assert_eq!((is.as_str(), its_test.as_str()), (says, test));
    }
    let all: Vec<String> = (found("a.py", PRICE).iter())
        .map(|m| mistake(m, Language::Python))
        .collect();
    for says in [
        "total > 20 and items can be false",
        "log() can be left out",
        "0.9 can be another number",
        "[\"a\", \"b\"] can be empty",
    ] {
        assert!(all.iter().any(|it| it == says), "{says}: {all:#?}");
    }
}

#[test]
fn brackets_that_rust_needs_are_not_in_the_words() {
    let source = "fn a(b: &str) -> bool { b.len() * 2 > MOST }\n";
    let all: Vec<String> = (found("a.rs", source).iter())
        .map(|m| mistake(m, Language::Rust))
        .collect();
    assert!(all.iter().any(|it| it == "* can be /"), "{all:#?}");
    assert!(
        all.iter().any(|it| it == "exactly MOST is not tested"),
        "{all:#?}"
    );
    assert!(all.iter().all(|it| !it.contains("(MOST)")), "{all:#?}");
}

#[test]
fn a_call_is_told_by_its_names() {
    let names = |code: &str| only_names(code);
    assert_eq!(names("log(a, b(c))").unwrap(), "log()");
    assert_eq!(names("a(b).map(c).join()").unwrap(), "a().map().join()");
    assert_eq!(
        names("$this->siren->sound(3);").unwrap(),
        "$this->siren->sound()"
    );
    assert_eq!(names("Run::finish(1)?;").unwrap(), "Run::finish()?");
    assert_eq!(names("[a].each(b)"), None);
    assert_eq!(names("new A(b)"), None);
}

#[test]
fn php_and_typescript_in_plain_words() {
    let php = "<?php\nfunction a(?B $b) {\n    try { b(); } finally { c(); }\n    return $b?->name() === null;\n}\n";
    let all: Vec<String> = (found("a.php", php).iter())
        .map(|m| mistake(m, Language::Php))
        .collect();
    for says in [
        "this finally can be left out",
        "the ? here can be left out",
        "c() can be left out",
    ] {
        assert!(all.iter().any(|it| it == says), "{says}: {all:#?}");
    }
    let ts =
        "export function a(b: string) {\n  const c = 1\n  return /^\\w+$/.test(b) ? -c : null\n}\n";
    let all: Vec<String> = (found("a.ts", ts).iter())
        .map(|m| mistake(m, Language::TypeScript))
        .collect();
    let says = "/^\\w+$/ can be another pattern";
    assert!(all.iter().any(|it| it == says), "{says}: {all:#?}");
}

/// Whatever the change is, the words are one short line, and the test is a sentence.
#[test]
fn every_change_is_told_in_one_line() {
    let files = [
        ("a.py", include_str!("../../../bench/compare_python.py")),
        ("a.php", include_str!("../../../bench/thin_tests.php")),
        ("a.rs", include_str!("../says.rs")),
    ];
    for (file, source) in files {
        let language = Language::of(Path::new(file)).unwrap();
        let around = Around { source, language };
        let all = found(file, source);
        assert!(all.len() > 50, "{file}");
        for mutant in &all {
            let says = mistake(mutant, language);
            let test = test(mutant, around);
            let is_fine = !says.contains('\n')
                && says.contains(" can be ")
                    | says.contains(" can ")
                    | says.ends_with(" is not tested")
                && says.chars().count() <= 2 * MOST + 8
                && !says.starts_with(' ')
                && !says.contains("  ");
            assert!(is_fine, "{mutant:?}: {says}");
            assert!(test.ends_with('.') && !test.contains('\n'), "{test}");
        }
    }
}

#[test]
fn dump() {
    let Ok(files) = std::env::var("CHAOS_SAYS") else {
        return;
    };
    let mut seen = std::collections::HashSet::new();
    for file in files.split(' ') {
        let Ok(source) = std::fs::read_to_string(file) else {
            continue;
        };
        let language = Language::of(Path::new(file)).unwrap();
        let around = Around {
            source: &source,
            language,
        };
        for mutant in found(file, &source) {
            let says = mistake(&mutant, language);
            let cut = |s: &str| on_one_line(s).chars().take(70).collect::<String>();
            if seen.insert((format!("{language:?}"), mutant.mutator, says.clone())) {
                println!(
                    "@@{language:?}|{:?}|{} -> {}|{says}|{}",
                    mutant.mutator,
                    cut(&mutant.original),
                    cut(&mutant.replacement),
                    test(&mutant, around)
                );
            }
        }
    }
}
