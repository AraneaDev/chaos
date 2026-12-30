//! What the tests of every family use.

use super::*;

/// Where `src` starts in the file that `made` puts it in.
pub(super) const START: usize = 9;

fn in_a_function(src: &str) -> String {
    format!("fn f() {{\n{src}\n}}\n")
}

/// The mutants of one kind as `line:column original -> replacement`. `src` is the inside of a
/// function, whose own line does not count.
pub(super) fn made(src: &str, mutator: Mutator) -> Vec<String> {
    made_with(src, &FindOptions::default(), mutator)
}

pub(super) fn made_with(src: &str, options: &FindOptions, mutator: Mutator) -> Vec<String> {
    let found = found_in(&in_a_function(src), options);
    (found.mutants.iter())
        .filter(|m| m.mutator == mutator)
        .map(|m| shown(m.line - 1, m))
        .collect()
}

/// The same for a whole file.
pub(super) fn made_in(file: &str, mutator: Mutator) -> Vec<String> {
    let found = found_in(file, &FindOptions::default());
    (found.mutants.iter())
        .filter(|m| m.mutator == mutator)
        .map(|m| shown(m.line, m))
        .collect()
}

/// What the parts of a file become, without where they are.
pub(super) fn replacements_in(file: &str, mutator: Mutator) -> Vec<String> {
    let found = found_in(file, &FindOptions::default());
    (found.mutants.into_iter())
        .filter(|m| m.mutator == mutator)
        .map(|m| m.replacement)
        .collect()
}

/// Everything in a whole file, after checks that hold for each mutant.
pub(super) fn found_in(file: &str, options: &FindOptions) -> Found {
    let found = match find_mutants(file, options) {
        Ok(found) => found,
        Err(error) => panic!("{error} in {file}"),
    };
    on_stack(STACK_BYTES, || {
        for m in &found.mutants {
            let text = &file[m.span.start..m.span.end];
            assert_eq!(text.trim(), text);
            assert!(!m.replacement.contains('\n'), "{}", shown(m.line, m));
            let changed = written(file, m);
            if let Err(error) = read(&changed) {
                panic!("{} breaks the file: {error}\n{changed}", shown(m.line, m));
            }
        }
    })
    .unwrap();
    found
}

/// The file with the mutant written into it, as far as the grammar goes.
fn written(file: &str, m: &Mutant) -> String {
    let (before, after) = (&file[..m.span.start], &file[m.span.end..]);
    match m.place {
        Place::Expression => format!("{before}({}){after}", m.code()),
        Place::Pattern { edit, .. } => {
            let (before, after) = (&file[..edit.start], &file[edit.end..]);
            format!("{before}{}{after}", m.code())
        }
        Place::MatchCase { guard, colon } => {
            assert!(file[colon..].starts_with("=>"));
            let guard = guard.map_or("true", |guard| &file[guard.start..guard.end]);
            format!("{before}_ if false && {guard} {}", &file[colon..])
        }
        Place::FunctionBody { insert_at } => {
            let code = format!("if a {{ return {}; }}", m.code());
            read(&format!(
                "{}{code}{}",
                &file[..insert_at],
                &file[insert_at..]
            ))
            .unwrap_or_else(|error| panic!("{error}: {} in {file}", shown(m.line, m)));
            format!("{before}{}{after}", m.code())
        }
        _ => format!("{before}{}{after}", m.code()),
    }
}

pub(super) fn shown(line: u32, m: &Mutant) -> String {
    format!("{line}:{} {} -> {}", m.column, m.original, m.replacement)
}

/// The mutant that is shown as `change`.
pub(super) fn one(src: &str, change: &str) -> Mutant {
    let found = found_in(&in_a_function(src), &FindOptions::default());
    let mut all = found.mutants.into_iter();
    match all.find(|m| shown(m.line - 1, m) == change) {
        Some(mutant) => mutant,
        None => panic!("no {change} in {src}"),
    }
}

/// What was skipped, as `line:text reason`, with the lines of `src`.
pub(super) fn skipped(src: &str) -> Vec<(u32, String, Mutator, &'static str)> {
    let mut skipped = skipped_in(&in_a_function(src));
    for (line, ..) in &mut skipped {
        *line -= 1;
    }
    skipped
}

pub(super) fn skipped_in(file: &str) -> Vec<(u32, String, Mutator, &'static str)> {
    (found_in(file, &FindOptions::default()).skipped.iter())
        .map(|s| {
            let text = normalise(&file[s.span.start..s.span.end]);
            (s.line, text, s.mutator, s.reason)
        })
        .collect()
}
