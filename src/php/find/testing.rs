//! What the tests of every family use.

use super::*;

/// The mutants of one kind as `line:column original -> replacement`. `src` is PHP without the
/// opening tag, which stands on a line of its own before it that does not count.
pub(super) fn made(src: &str, mutator: Mutator) -> Vec<String> {
    made_with(src, &FindOptions::default(), mutator)
}

pub(super) fn made_with(src: &str, options: &FindOptions, mutator: Mutator) -> Vec<String> {
    let found = found_in(&format!("<?php\n{src}"), options);
    (found.mutants.iter())
        .filter(|m| m.mutator == mutator)
        .map(|m| shown(m.line - 1, m))
        .collect()
}

/// Everything in a whole file, after checks that hold for each mutant.
pub(super) fn found_in(file: &str, options: &FindOptions) -> Found {
    let found = match find_mutants(file, Path::new("a.php"), options) {
        Ok(found) => found,
        Err(error) => panic!("{error} in {file}"),
    };
    for m in &found.mutants {
        let text = &file[m.span.start..m.span.end];
        assert_eq!(text.trim(), text);
        let changed = written(file, m);
        if let Err(error) = parse(&Arena::new(), &changed) {
            panic!("{} breaks the file: {error}\n{changed}", shown(m.line, m));
        }
    }
    found
}

/// The file with the mutant written into it.
pub(super) fn written(file: &str, m: &Mutant) -> String {
    let (before, after) = (&file[..m.span.start], &file[m.span.end..]);
    match m.place {
        Place::Expression => format!("{before}({}){after}", m.code()),
        Place::CatchBody { insert_at, .. } => {
            format!("{} {}{}", &file[..insert_at], m.code(), &file[insert_at..])
        }
        _ => format!("{before}{}{after}", m.code()),
    }
}

fn shown(line: u32, m: &Mutant) -> String {
    format!("{line}:{} {} -> {}", m.column, m.original, m.replacement)
}

/// The mutant that is shown as `change`.
pub(super) fn one(src: &str, change: &str) -> Mutant {
    let found = found_in(&format!("<?php\n{src}"), &FindOptions::default());
    let mut all = found.mutants.into_iter();
    match all.find(|m| shown(m.line - 1, m) == change) {
        Some(mutant) => mutant,
        None => panic!("no {change} in {src}"),
    }
}

/// Checks that these changes are among the ones made.
pub(super) fn has(src: &str, mutator: Mutator, expected: &[&str]) {
    let made = made(src, mutator);
    for change in expected {
        assert!(made.iter().any(|m| m == change), "no {change} in {made:?}");
    }
}

/// What was skipped, as `line:text reason`, with the lines of `src`.
pub(super) fn skipped(src: &str) -> Vec<(u32, String, Mutator, &'static str)> {
    let file = format!("<?php\n{src}");
    (found_in(&file, &FindOptions::default()).skipped.iter())
        .map(|s| {
            let text = normalise(&file[s.span.start..s.span.end]);
            (s.line - 1, text, s.mutator, s.reason)
        })
        .collect()
}
