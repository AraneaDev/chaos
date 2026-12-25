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

/// The file with a switch between the mutant and what was there, in the simplest form that can
/// do that. `z()` is the switch.
pub(super) fn switched(file: &str, m: &Mutant) -> String {
    let around =
        |span: Span, text: String| format!("{}{text}{}", &file[..span.start], &file[span.end..]);
    let text = |span: Span| &file[span.start..span.end];
    match m.place {
        Place::Expression => around(
            m.span,
            format!("(z() ? ({}) : ({}))", m.code(), text(m.span)),
        ),
        Place::Statement { statement } => {
            let before = &file[statement.start..m.span.start];
            let after = &file[m.span.end..statement.end];
            let changed = format!("{before}{}{after}", m.code());
            let original = text(statement);
            around(
                statement,
                format!("{{ if (z()) {{ {changed}; }} else {{ {original}; }} }}"),
            )
        }
        Place::FunctionBody { insert_at } => {
            let at = Span {
                start: insert_at,
                end: insert_at,
            };
            around(at, "if (z()) { return; } ".to_string())
        }
        Place::MatchCase { colon, .. } => {
            let body = Span {
                start: colon + 1,
                end: m.span.end,
            };
            around(body, format!(" if (!z()) {{ {} }}", text(body)))
        }
        Place::CaseLabel { subject } => format!(
            "{}($chaosSubject = ({})){}(z() ? ({}) : ({})){}",
            &file[..subject.start],
            text(subject),
            &file[subject.end..m.span.start],
            m.code(),
            text(m.span),
            &file[m.span.end..]
        ),
        Place::CatchBody {
            insert_at,
            variable_at,
        } => {
            let variable_at = variable_at.unwrap_or(insert_at);
            let name = if variable_at < insert_at {
                " $chaosCaught"
            } else {
                ""
            };
            format!(
                "{}{name}{} if (z()) {{ {} }}{}",
                &file[..variable_at],
                &file[variable_at..insert_at],
                m.code(),
                &file[insert_at..]
            )
        }
    }
}

/// What `php` says, or `None` on a machine without it.
fn php(args: &[&std::ffi::OsStr]) -> Option<String> {
    let run = std::process::Command::new("php")
        .args(["-n", "-d", "display_errors=1", "-d", "error_reporting=-1"])
        .args(args)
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

/// Lets PHP compile a file with each of these changes, and gives what it does not take. The
/// parser knows the grammar only, and one change that PHP refuses stops the whole file.
pub(super) fn refused_by_php(file: &str, mutants: &[Mutant]) -> Vec<String> {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("original.php");
    std::fs::write(&path, file).unwrap();
    if let Some(said) = php(&["-l".as_ref(), path.as_os_str()]) {
        assert!(said.contains("No syntax errors"), "{said}");
    }
    let mut refused = Vec::new();
    for (batch, mutants) in mutants.chunks(200).enumerate() {
        let paths: Vec<_> = (0..mutants.len())
            .map(|index| folder.path().join(format!("{batch}-{index}.php")))
            .collect();
        for (path, m) in paths.iter().zip(mutants) {
            std::fs::write(path, switched(file, m)).unwrap();
        }
        let args = std::iter::once("-l".as_ref()).chain(paths.iter().map(|p| p.as_os_str()));
        let Some(said) = php(&args.collect::<Vec<_>>()) else {
            return refused;
        };
        for (path, m) in paths.iter().zip(mutants) {
            let fine = format!("No syntax errors detected in {}", path.display());
            if !said.lines().any(|line| line == fine) {
                let about = path.display().to_string();
                let why = said.lines().find(|line| line.contains(&about));
                refused.push(format!("{}: {}", shown(m.line, m), why.unwrap_or(&said)));
            }
        }
    }
    refused
}

/// What a file writes when it runs with this change switched on.
pub(super) fn output_with(file: &str, m: &Mutant) -> Option<String> {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a.php");
    let source = format!("{}\nfunction z() {{ return true; }}", switched(file, m));
    std::fs::write(&path, source).unwrap();
    php(&[path.as_os_str()])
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
