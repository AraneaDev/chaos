//! What the tests of every family use.

use super::*;
use crate::php::instrument::{RUNTIME, instrument};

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

/// The file with a switch for each of these, which loads the helper from `runtime`.
fn switched(file: &str, mutants: &[Mutant], runtime: &Path) -> String {
    let found = Found {
        mutants: mutants.to_vec(),
        skipped: Vec::new(),
        tests: Vec::new(),
        repeated: Default::default(),
    };
    let made = instrument(file, &found, "tok", runtime);
    assert_eq!(made.left_out, [], "{file}");
    made.source
}

/// What `php` says with this mutant switched on, or `None` on a machine without it.
fn php(args: &[&std::ffi::OsStr], mutant: u32) -> Option<String> {
    let run = std::process::Command::new("php")
        .args(["-n", "-d", "display_errors=1", "-d", "error_reporting=-1"])
        .args(args)
        .env("CHAOS_MUTANT", mutant.to_string())
        .output();
    match run {
        Ok(output) => {
            let said = [output.stdout, output.stderr].concat();
            Some(String::from_utf8_lossy(&said).into_owned())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("not checked: there is no `php` on this machine");
            None
        }
        Err(error) => panic!("{error}"),
    }
}

/// Lets PHP compile a file with each of these changes, and one with all of them, and gives what
/// it does not take. The parser knows the grammar only, and one change that PHP refuses stops
/// the whole file.
pub(super) fn refused_by_php(file: &str, mutants: &[Mutant]) -> Vec<String> {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("original.php");
    std::fs::write(&path, file).unwrap();
    if let Some(said) = php(&["-l".as_ref(), path.as_os_str()], 0) {
        assert!(said.contains("No syntax errors"), "{said}");
    }
    let mut all: Vec<(String, &[Mutant])> = (mutants.iter())
        .map(|m| (shown(m.line, m), std::slice::from_ref(m)))
        .collect();
    all.push(("all of them".to_string(), mutants));
    let mut refused = Vec::new();
    for (batch, chosen) in all.chunks(200).enumerate() {
        let paths: Vec<_> = (0..chosen.len())
            .map(|index| folder.path().join(format!("{batch}-{index}.php")))
            .collect();
        for (path, (_, mutants)) in paths.iter().zip(chosen) {
            std::fs::write(path, switched(file, mutants, Path::new("/runtime.php"))).unwrap();
        }
        let args = std::iter::once("-l".as_ref()).chain(paths.iter().map(|p| p.as_os_str()));
        let Some(said) = php(&args.collect::<Vec<_>>(), 0) else {
            return refused;
        };
        for (path, (what, _)) in paths.iter().zip(chosen) {
            let fine = format!("No syntax errors detected in {}", path.display());
            if !said.lines().any(|line| line == fine) {
                let about = path.display().to_string();
                let why = said.lines().find(|line| line.contains(&about));
                refused.push(format!("{what}: {}", why.unwrap_or(&said)));
            }
        }
    }
    refused
}

/// What a file writes when it runs with this change switched on.
pub(super) fn output_with(file: &str, m: &Mutant) -> Option<String> {
    let folder = tempfile::tempdir().unwrap();
    let runtime = folder.path().join("runtime.php");
    std::fs::write(&runtime, RUNTIME).unwrap();
    let path = folder.path().join("a.php");
    std::fs::write(&path, switched(file, std::slice::from_ref(m), &runtime)).unwrap();
    php(&[path.as_os_str()], m.id)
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
