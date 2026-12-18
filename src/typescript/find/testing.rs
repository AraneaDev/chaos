//! What the tests of every family use.

use super::*;

/// The mutants of one kind as `line:column original -> replacement`.
pub(super) fn made(src: &str, mutator: Mutator) -> Vec<String> {
    made_with(src, "a.ts", &FindOptions::default(), mutator)
}

pub(super) fn made_with(
    src: &str,
    path: &str,
    options: &FindOptions,
    mutator: Mutator,
) -> Vec<String> {
    (all_with(src, path, options).iter())
        .filter(|m| m.mutator == mutator)
        .map(shown)
        .collect()
}

/// Every mutant, after checks that hold for each of them.
pub(super) fn all_with(src: &str, path: &str, options: &FindOptions) -> Vec<Mutant> {
    let mutants = match find_mutants(src, Path::new(path), options) {
        Ok(found) => found.mutants,
        Err(error) => panic!("{error} in {src}"),
    };
    for m in &mutants {
        assert!(src[m.span.start..m.span.end].trim() == &src[m.span.start..m.span.end]);
        let allocator = Allocator::default();
        let changed = written(src, m);
        if let Err(error) = parse(&allocator, &changed, Path::new(path)) {
            panic!("{} breaks the file: {error}\n{changed}", shown(m));
        }
    }
    mutants
}

/// `src` with the mutant written into it.
fn written(src: &str, m: &Mutant) -> String {
    let (before, after) = (&src[..m.span.start], &src[m.span.end..]);
    match m.place {
        Place::Expression => format!("{before}({}){after}", m.replacement),
        _ => format!("{before}{}{after}", m.replacement),
    }
}

pub(super) fn shown(m: &Mutant) -> String {
    format!(
        "{}:{} {} -> {}",
        m.line, m.column, m.original, m.replacement
    )
}

/// Checks that these changes are among the ones made.
pub(super) fn has(src: &str, mutator: Mutator, expected: &[&str]) {
    let made = made(src, mutator);
    for change in expected {
        assert!(made.iter().any(|m| m == change), "no {change} in {made:?}");
    }
}
