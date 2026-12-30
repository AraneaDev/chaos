//! Builds and runs instrumented source with real Rust: with every switch off it does what the
//! original does, and with one on it does what the change written by hand does.
//!
//! The snippets are in `tests/fixtures/rust/forms`. A build for each change by hand would take
//! hours, so all of them are modules of one program, each in a file of its own. What does not
//! compile is taken out by the file that the error is in.

#[path = "common/rust_toolchain.rs"]
mod asked;
mod common;

use chaos::find::{FindOptions, Found};
use chaos::mutant::{Mutant, Mutator, Place, Span};
use chaos::rust::cargo::{Edition, Toolchain};
use chaos::rust::find::find_mutants;
use chaos::rust::helper::{self, ACTIVE, ANOTHER_BUILD, REACH, TOKEN};
use chaos::rust::instrument::{Instrumented, Without, instrument};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

const FORMS: [&str; 4] = [
    include_str!("fixtures/rust/forms/values.rs"),
    include_str!("fixtures/rust/forms/flow.rs"),
    include_str!("fixtures/rust/forms/functions.rs"),
    include_str!("fixtures/rust/forms/patterns.rs"),
];

/// Changes that compile by hand and not with a switch: the snippet, the original and how the
/// replacement begins.
const ONLY_BY_HAND: &[(&str, &str, &str)] = &[
    // All that a function gives as an `impl` has to be of one type.
    (
        "impl Trait and dyn",
        "{ (0..n).map(move |x| x + 1) }",
        "{ ::core::iter::",
    ),
];

/// "type annotations needed". By hand somebody would write the type too. With a switch it comes from
/// what was there.
const NO_TYPE: [&str; 3] = ["error[E0282]", "error[E0283]", "error[E0284]"];

struct Snippet {
    name: &'static str,
    source: &'static str,
    /// It has a row of tests with a `let` in it.
    only_2024: bool,
}

fn snippets() -> Vec<Snippet> {
    let mut all = Vec::new();
    for part in FORMS.iter().flat_map(|file| file.split("//= ").skip(1)) {
        let (name, source) = part.split_once('\n').unwrap();
        let (name, only_2024) = match name.strip_suffix(" 2024") {
            Some(name) => (name, true),
            None => (name, false),
        };
        all.push(Snippet {
            name,
            source,
            only_2024,
        });
    }
    all
}

fn name_of(edition: Edition) -> &'static str {
    match edition {
        Edition::E2018 => "2018",
        Edition::E2021 => "2021",
        Edition::E2024 => "2024",
    }
}

fn found(source: &str) -> Found {
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    find_mutants(source, &options).unwrap_or_else(|e| panic!("{e}: {source}"))
}

/// The change as somebody would type it.
fn by_hand(source: &str, m: &Mutant, edition: Edition) -> String {
    let text = |span: Span| &source[span.start..span.end];
    let (span, code) = match m.place {
        Place::Statement { statement } if m.mutator == Mutator::Loop => {
            (statement, format!("if false {{ {} }}", text(statement)))
        }
        Place::Statement { .. } if m.mutator == Mutator::Condition => {
            let test = text(m.span);
            let code = if edition == Edition::E2024 {
                format!("false && {test}")
            } else {
                // What it looks at is worked out, as in a `match` without the arm.
                let (pattern, value) = test.split_once(" = ").unwrap();
                let pattern = pattern.strip_prefix("let").unwrap().trim_start();
                format!("let Some({pattern}) = Some({value}).filter(|_| false)")
            };
            (m.span, code)
        }
        Place::MatchCase { guard, .. } => {
            assert!(guard.is_none());
            (m.span, format!("{} if false", text(m.span)))
        }
        Place::Pattern { edit, .. } => (edit, m.code().to_string()),
        Place::Expression => (m.span, format!("({})", m.code())),
        _ => (m.span, m.code().to_string()),
    };
    // What comes after it stays on its line.
    let lines = |text: &str| text.matches('\n').count();
    let gone = lines(text(span)).saturating_sub(lines(&code));
    let (before, after) = (&source[..span.start], &source[span.end..]);
    format!("{before}{code}{}{after}", "\n".repeat(gone))
}

/// The rustc of these tests, without the rustup in front of it.
fn toolchain() -> Toolchain {
    if let Some(toolchain) = asked::asked_toolchain() {
        return toolchain;
    }
    let output = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    let programs = Path::new(String::from_utf8(output.stdout).unwrap().trim()).join("bin");
    Toolchain {
        cargo: programs.join("cargo"),
        rustc: programs.join("rustc"),
        version: (0, 0, 0),
        verbose: String::new(),
        host: String::new(),
        name: None,
    }
}

fn helper_in(folder: &Path) -> PathBuf {
    let (toolchain, lost) = (toolchain(), folder.join("lost"));
    let made = helper::compile(&toolchain, None, folder, &lost);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(made).unwrap_or_else(|e| panic!("{e}"))
}

/// One module after another in a program that runs the one that it is asked for.
struct Program<'a> {
    folder: &'a Path,
    edition: Edition,
    helper: &'a Path,
    modules: BTreeMap<usize, String>,
}

impl Program<'_> {
    fn write(&self) {
        let mut main = "#![allow(warnings)]\n".to_string();
        let mut arms = String::new();
        for (index, source) in &self.modules {
            let _ = writeln!(main, "#[path = \"m{index}.rs\"] mod m{index};");
            let _ = write!(arms, "{index} => m{index}::run_it(), ");
            let source = format!("{source}\npub fn run_it() {{ main() }}\n");
            fs::write(self.folder.join(format!("m{index}.rs")), source).unwrap();
        }
        let _ = write!(
            main,
            "fn main() {{
                std::panic::set_hook(Box::new(|it| println!(
                    \"panic on line {{}}: {{:?}}\", it.location().unwrap().line(), it.payload_as_str()
                )));
                match std::env::args().nth(1).unwrap().parse::<usize>().unwrap() {{ {arms} _ => () }}
            }}"
        );
        fs::write(self.folder.join("main.rs"), main).unwrap();
    }

    /// The modules with an error in them, with the first one of each.
    fn errors(&self, kind: &str) -> BTreeMap<usize, String> {
        self.write();
        let mut command = Command::new(toolchain().rustc);
        command
            .args(["--edition", name_of(self.edition), "--cap-lints", "warn"])
            .args([
                "--error-format",
                "json",
                "-C",
                "debuginfo=0",
                "--emit",
                kind,
            ])
            .args(["-C", "codegen-units=4", "--extern"])
            .arg(format!("chaos_rt={}", self.helper.display()))
            .arg("main.rs")
            .current_dir(self.folder);
        let output = command.output().unwrap();
        let said = String::from_utf8(output.stderr).unwrap();
        let mut errors = BTreeMap::new();
        for line in said.lines() {
            let Ok(message) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if message["level"] != "error" {
                continue;
            }
            let spans = message["spans"].as_array().unwrap();
            let modules = spans.iter().filter_map(|span| {
                let name = span["file_name"].as_str()?.strip_prefix('m')?;
                name.strip_suffix(".rs")?.parse::<usize>().ok()
            });
            if let Some(module) = modules.into_iter().next() {
                let text = message["rendered"].as_str().unwrap().to_string();
                errors.entry(module).or_insert(text);
            }
        }
        assert_eq!(output.status.success(), errors.is_empty(), "{said}");
        errors
    }

    /// Takes out what does not compile, and gives that. The program is there then.
    fn build(&mut self, kind: &str) -> BTreeMap<usize, String> {
        let mut all = BTreeMap::new();
        for kind in ["metadata", kind] {
            loop {
                let errors = self.errors(kind);
                if errors.is_empty() {
                    break;
                }
                self.modules.retain(|index, _| !errors.contains_key(index));
                all.extend(errors);
            }
        }
        all
    }

    fn run(&self, module: usize, told: &[(&str, String)]) -> Ended {
        run(Command::new(self.folder.join("main"))
            .arg(module.to_string())
            .envs(told.iter().map(|(name, value)| (*name, value))))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ended {
    With(Option<i32>, String),
    /// It would have gone on without end.
    Stopped,
}

/// Runs a program for at most half a second of its own time.
fn run(command: &mut Command) -> Ended {
    let limit = |kind: libc::c_int, seconds: i64, micros: i64| {
        let none = libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        };
        let limit = libc::itimerval {
            it_interval: none,
            it_value: libc::timeval {
                tv_sec: seconds,
                tv_usec: micros as libc::suseconds_t,
            },
        };
        // SAFETY: it reads the value and can be called between `fork` and `exec`.
        unsafe { libc::setitimer(kind as _, &limit, std::ptr::null_mut()) };
    };
    let start = move || {
        limit(libc::ITIMER_VIRTUAL as libc::c_int, 0, 500_000);
        limit(libc::ITIMER_REAL as libc::c_int, 20, 0);
        let memory = libc::rlimit {
            rlim_cur: 1 << 30,
            rlim_max: 1 << 30,
        };
        // SAFETY: as above.
        unsafe { libc::setrlimit(libc::RLIMIT_AS, &memory) };
        Ok(())
    };
    // SAFETY: `start` only makes the calls above.
    let output = unsafe { command.pre_exec(start) }.output().unwrap();
    match output.status.signal() {
        // No memory left ends in an abort.
        Some(libc::SIGVTALRM | libc::SIGALRM | libc::SIGABRT) => Ended::Stopped,
        _ => {
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            Ended::With(output.status.code(), text)
        }
    }
}

/// Does all of `work` with three threads.
fn at_once<T: Sync>(work: &[T], each: impl Fn(&T) + Sync) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                while let Some(it) = work.get(next.fetch_add(1, Ordering::Relaxed)) {
                    each(it);
                }
            });
        }
    });
}

fn reach_file(folder: &Path, name: &str, last: u32) -> PathBuf {
    let file = folder.join(name);
    helper::make_reach_file(&file, last).unwrap();
    file
}

struct Change {
    snippet: usize,
    mutant: Mutant,
}

/// Builds and compares every change of every snippet, and gives how many there were and how many
/// of them do something.
fn compare(edition: Edition) -> (usize, usize) {
    let snippets = snippets();
    let base = TempDir::new().unwrap();
    let folder = |name: &str| {
        let folder = base.path().join(name);
        fs::create_dir(&folder).unwrap();
        folder
    };
    let helper = helper_in(base.path());
    let program = |folder| Program {
        folder,
        edition,
        helper: &helper,
        modules: BTreeMap::new(),
    };
    let used: Vec<usize> = (0..snippets.len())
        .filter(|index| edition == Edition::E2024 || !snippets[*index].only_2024)
        .collect();
    let all_found: Vec<Found> = snippets.iter().map(|it| found(it.source)).collect();
    let changes: Vec<Change> = (used.iter())
        .flat_map(|&snippet| {
            (all_found[snippet].mutants.iter()).map(move |mutant| Change {
                snippet,
                mutant: mutant.clone(),
            })
        })
        .collect();
    let what = |change: &Change| {
        let m = &change.mutant;
        let snippet = snippets[change.snippet].name;
        format!(
            "{snippet} in {}, {}:{} {} -> {}",
            name_of(edition),
            m.line,
            m.column,
            m.original,
            m.code()
        )
    };
    let only_by_hand = |change: &Change| {
        let m = &change.mutant;
        ONLY_BY_HAND.iter().any(|(snippet, original, code)| {
            let is_there = *snippet == snippets[change.snippet].name && *original == m.original;
            is_there && m.code().starts_with(code)
        })
    };
    let mut wrong = Vec::new();

    // By hand: the originals, and behind them each change.
    let (hand_folder, switch_folder, one_folder) =
        (folder("hand"), folder("switch"), folder("one"));
    let mut hand = program(&hand_folder);
    for &index in &used {
        hand.modules
            .insert(index, snippets[index].source.to_string());
    }
    let first = snippets.len();
    for (index, change) in changes.iter().enumerate() {
        let source = snippets[change.snippet].source;
        hand.modules
            .insert(first + index, by_hand(source, &change.mutant, edition));
    }
    let not_by_hand = hand.build("link");
    if let Some((index, error)) = not_by_hand
        .first_key_value()
        .filter(|(index, _)| **index < first)
    {
        panic!("{} does not compile: {error}", snippets[*index].name);
    }

    // With switches: all changes of a snippet at once, but for those that cannot compile.
    let mut without = vec![Without::default(); snippets.len()];
    for (index, change) in changes.iter().enumerate() {
        if not_by_hand.contains_key(&(first + index)) || only_by_hand(change) {
            without[change.snippet].mutants.insert(change.mutant.id);
        }
    }
    let written = |index: usize, without: &Without| -> Instrumented {
        let token = index as u32 + 1;
        instrument(
            snippets[index].source,
            &all_found[index],
            without,
            token,
            edition,
        )
    };
    let mut switch = program(&switch_folder);
    for &index in &used {
        let made = written(index, &without[index]);
        for left_out in &made.left_out {
            if !without[index].mutants.contains(&left_out.id) {
                wrong.push(format!("{}: {left_out:?}", snippets[index].name));
            }
        }
        switch.modules.insert(index, made.source);
    }
    for (index, error) in switch.build("link") {
        wrong.push(format!("{} with switches: {error}", snippets[index].name));
    }

    // What cannot compile by hand, each alone with its switch.
    let mut one = program(&one_folder);
    for index in not_by_hand.keys().map(|index| index - first) {
        let Change { snippet, mutant } = &changes[index];
        let others = all_found[*snippet].mutants.iter().map(|m| m.id);
        let without = Without {
            mutants: others.filter(|id| *id != mutant.id).collect(),
            ..Without::default()
        };
        one.modules
            .insert(index, written(*snippet, &without).source);
    }
    for (index, change) in changes
        .iter()
        .enumerate()
        .filter(|(_, it)| only_by_hand(it))
    {
        let others = all_found[change.snippet].mutants.iter().map(|m| m.id);
        let mutants = others.filter(|id| *id != change.mutant.id).collect();
        let without = Without {
            mutants,
            ..Without::default()
        };
        one.modules
            .insert(index, written(change.snippet, &without).source);
    }
    one.build("metadata");
    for index in one.modules.keys() {
        let change = &changes[*index];
        let error = not_by_hand.get(&(first + index)).map_or("", |error| error);
        let has_no_type = NO_TYPE.iter().any(|code| error.starts_with(code));
        if !has_no_type {
            wrong.push(format!(
                "compiles only with a switch: {}\n{error}",
                what(change)
            ));
        }
    }

    // What they do.
    let told = |snippet: usize, active: u32, reach: &Path| {
        [
            (ACTIVE, active.to_string()),
            (TOKEN, (snippet + 1).to_string()),
            (REACH, reach.to_str().unwrap().to_string()),
        ]
    };
    let wrong = Mutex::new(wrong);
    let originals: BTreeMap<usize, (Ended, Vec<u8>)> = (used.iter())
        .filter(|index| switch.modules.contains_key(index))
        .map(|&index| {
            let last = all_found[index].mutants.len() as u32;
            let reach = reach_file(base.path(), "reach", last);
            let (by_hand, off) = (
                hand.run(index, &[]),
                switch.run(index, &told(index, 0, &reach)),
            );
            if by_hand != off {
                let name = snippets[index].name;
                let text = format!("{name}, all switches off: {off:?}\nthe original: {by_hand:?}");
                wrong.lock().unwrap().push(text);
            }
            let reached = fs::read(&reach).unwrap();
            assert_eq!(reached[ANOTHER_BUILD], 0);
            let Ended::With(Some(_), text) = &by_hand else {
                panic!(
                    "{} does not end by itself: {by_hand:?}",
                    snippets[index].name
                );
            };
            assert!(
                !text.is_empty() && reached.contains(&1),
                "{}",
                snippets[index].name
            );
            (index, (by_hand, reached))
        })
        .collect();
    let numbered: Vec<(usize, &Change)> = (changes.iter().enumerate())
        .filter(|(index, change)| {
            !not_by_hand.contains_key(&(first + index))
                && !only_by_hand(change)
                && originals.contains_key(&change.snippet)
        })
        .collect();
    let noticed = AtomicUsize::new(0);
    let any = reach_file(base.path(), "any", 10_000);
    at_once(&numbered, |(index, change)| {
        let by_hand = hand.run(first + index, &[]);
        let by_switch = switch.run(
            change.snippet,
            &told(change.snippet, change.mutant.id, &any),
        );
        let (original, reached) = &originals[&change.snippet];
        if by_hand != *original {
            noticed.fetch_add(1, Ordering::Relaxed);
        }
        if by_switch != *original && reached[change.mutant.id as usize] == 0 {
            let text = format!("does something but was not reached: {}", what(change));
            wrong.lock().unwrap().push(text);
        }
        if by_hand != by_switch {
            let text = format!(
                "{}\nby hand: {by_hand:?}\nswitch:  {by_switch:?}",
                what(change)
            );
            wrong.lock().unwrap().push(text);
        }
    });
    let noticed = noticed.into_inner();
    println!(
        "{}: {} changes compared, {} that do something here, {} that do not compile by hand",
        name_of(edition),
        numbered.len(),
        noticed,
        not_by_hand.len(),
    );
    let mut wrong = wrong.into_inner().unwrap();
    wrong.sort();
    let shown: Vec<String> = (wrong.iter())
        .map(|it| it.chars().take(1500).collect())
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        shown.join("\n\n")
    );
    (numbered.len(), noticed)
}

#[test]
fn every_change_does_the_same_as_the_edit_by_hand() {
    for edition in [Edition::E2024, Edition::E2021, Edition::E2018] {
        let (compared, noticed) = compare(edition);
        // It was 2680 of which 2250 did something. Fewer says that something did not run.
        assert!(compared > 2600 && noticed > 2200, "{compared}, {noticed}");
    }
}

#[test]
fn a_function_that_a_constant_uses_stays_const() {
    let source = "const fn f(a: u32) -> u32 { a + 1 }\nconst fn g(a: u32) -> u32 { a * 2 }\n\
                  const K: u32 = f(2);\nfn main() { println!(\"{}\", K + g(3)); }";
    let folder = TempDir::new().unwrap();
    let helper = helper_in(folder.path());
    let found = found(source);
    let without = |keep_const: &[usize]| {
        let keep_const = keep_const.iter().copied().collect();
        let without = Without {
            keep_const,
            ..Without::default()
        };
        let made = instrument(source, &found, &without, 1, Edition::E2021);
        Program {
            folder: folder.path(),
            edition: Edition::E2021,
            helper: &helper,
            modules: [(1, made.source)].into(),
        }
    };
    let error = without(&[]).build("link").remove(&1).unwrap();
    assert!(
        error.contains("non-const") && error.contains("`f`"),
        "{error}"
    );
    let mut kept = without(&[0]);
    assert_eq!(kept.build("link"), BTreeMap::new());
    assert_eq!(kept.run(1, &[]), Ended::With(Some(0), "9\n".to_string()));
}

// The helper.

/// A program with two switches, 1 and 2, which prints which ones are on.
const ASKS: &str = "
fn asked() -> String { format!(\"{} {}\", ::chaos_rt::on(0x7_0000_0001), ::chaos_rt::on(0x7_0000_0002)) }
fn clear() { for (name, _) in std::env::vars_os() { unsafe { std::env::remove_var(name) } } }
fn main() {
    let mut arguments = std::env::args().skip(1);
    let myself = std::env::current_exe().unwrap();
    match arguments.next().as_deref() {
        Some(\"cleared\") => { clear(); println!(\"{}\", asked()) }
        Some(\"child\") => { std::process::Command::new(myself).status().unwrap(); }
        Some(\"bare child\") => { std::process::Command::new(myself).env_clear().status().unwrap(); }
        Some(\"abort\") => { ::chaos_rt::on(0x7_0000_0002); std::process::abort() }
        Some(\"other\") => println!(\"{}\", ::chaos_rt::on(0x8_0000_0001)),
        Some(\"library\") => {
            unsafe extern \"C\" { fn dlopen(p: *const u8, f: i32) -> *mut u8; fn dlsym(l: *mut u8, n: *const u8) -> *mut u8; }
            let path = arguments.next().unwrap() + \"\\0\";
            unsafe {
                let library = dlopen(path.as_ptr(), 2);
                clear();
                let ask: extern \"C\" fn() -> bool = std::mem::transmute(dlsym(library, b\"ask\\0\".as_ptr()));
                println!(\"{}\", ask());
            }
        }
        _ => println!(\"{}\", asked()),
    }
}
#[test] fn in_a_test() { clear(); println!(\"{}\", asked()); }
#[unsafe(no_mangle)] pub extern \"C\" fn ask() -> bool { ::chaos_rt::on(0x7_0000_0001) }
";

struct Asks {
    folder: TempDir,
    helper: PathBuf,
}

impl Asks {
    fn new() -> Asks {
        let folder = TempDir::new().unwrap();
        let helper = helper_in(folder.path());
        fs::write(folder.path().join("asks.rs"), ASKS).unwrap();
        let asks = Asks { folder, helper };
        asks.build("asks", &[]);
        reach_file(asks.folder.path(), "lost", 2);
        asks
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn build(&self, name: &str, arguments: &[&str]) {
        let output = Command::new(toolchain().rustc)
            .args(["--edition", "2024", "--cap-lints", "allow", "-o"])
            .arg(self.path(name))
            .args(["--extern", &format!("chaos_rt={}", self.helper.display())])
            .args(arguments)
            .arg(self.path("asks.rs"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// What it prints, and what it reached, with the switch 1 on.
    fn run(&self, program: &str, arguments: &[&str]) -> (String, Vec<u8>) {
        let reach = reach_file(self.folder.path(), "reach", 2);
        let output = Command::new(self.path(program))
            .args(arguments)
            .envs([(ACTIVE, "1"), (TOKEN, "7")])
            .env(REACH, &reach)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        (text, fs::read(reach).unwrap())
    }

    fn lost(&self) -> Vec<u8> {
        fs::read(self.path("lost")).unwrap()
    }
}

#[test]
fn a_cleared_environment_does_not_turn_it_off() {
    let asks = Asks::new();
    assert_eq!(
        asks.run("asks", &[]),
        ("true false\n".to_string(), vec![0, 1, 1])
    );
    assert_eq!(
        asks.run("asks", &["cleared"]),
        ("true false\n".to_string(), vec![0, 1, 1])
    );
    assert_eq!(asks.lost(), [0, 0, 0]);
}

/// The linker can drop what nobody seems to use. When it does, the variables are gone here before
/// the first switch asks for them.
#[test]
fn it_is_told_before_main_however_it_is_linked() {
    let asks = Asks::new();
    let on = |text: &str| assert!(text.contains("true"), "{text}");
    asks.build(
        "small",
        &["-O", "-C", "lto=fat", "-C", "link-arg=-Wl,--gc-sections"],
    );
    on(&asks.run("small", &["cleared"]).0);
    asks.build(
        "tests",
        &[
            "--test",
            "--crate-type",
            "cdylib",
            "-C",
            "link-arg=-Wl,--gc-sections",
        ],
    );
    on(&asks.run("tests", &["--nocapture"]).0);
    asks.build("library.so", &["--crate-type", "cdylib"]);
    let library = asks.path("library.so");
    let (text, reached) = asks.run("asks", &["library", library.to_str().unwrap()]);
    assert_eq!((text.as_str(), reached), ("true\n", vec![0, 1, 0]));
    asks.build("aborts", &["-C", "panic=abort"]);
    on(&asks.run("aborts", &["cleared"]).0);
}

#[test]
fn a_child_reports_too() {
    let asks = Asks::new();
    assert_eq!(
        asks.run("asks", &["child"]),
        ("true false\n".to_string(), vec![0, 1, 1])
    );
    assert_eq!(asks.lost(), [0, 0, 0]);
}

#[test]
fn a_child_that_lost_it_says_so() {
    let asks = Asks::new();
    let (text, reached) = asks.run("asks", &["bare child"]);
    assert_eq!((text.as_str(), reached), ("false false\n", vec![0, 0, 0]));
    assert_eq!(asks.lost(), [0, 1, 1]);
}

/// The change would be on and nobody would know that it was reached.
#[test]
fn a_change_without_a_byte_stays_off_and_is_noticed() {
    let asks = Asks::new();
    let reach = reach_file(asks.folder.path(), "reach", 0);
    let output = Command::new(asks.path("asks"))
        .envs([(ACTIVE, "1"), (TOKEN, "7")])
        .env(REACH, &reach)
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"false false\n");
    assert_eq!(fs::read(reach).unwrap(), [1]);
}

#[test]
fn a_process_that_was_told_only_a_part_is_lost_too() {
    let asks = Asks::new();
    let reach = reach_file(asks.folder.path(), "reach", 2);
    let reach = reach.to_str().unwrap();
    for told in [
        &[(ACTIVE, "1"), (TOKEN, "7")][..],
        &[(ACTIVE, "1"), (REACH, reach)],
        &[(TOKEN, "7"), (REACH, reach)],
        &[(ACTIVE, "1"), (TOKEN, "x"), (REACH, reach)],
        &[(ACTIVE, "1"), (TOKEN, "7"), (REACH, "/nowhere/at/all")],
    ] {
        reach_file(asks.folder.path(), "lost", 2);
        let output = Command::new(asks.path("asks"))
            .envs(told.iter().copied())
            .output()
            .unwrap();
        assert_eq!(output.stdout, b"false false\n", "{told:?}");
        assert_eq!(output.stderr, b"");
        assert_eq!(asks.lost(), [0, 1, 1], "{told:?}");
    }
    assert_eq!(fs::read(reach).unwrap(), [0, 0, 0]);
}

#[test]
fn another_token_is_noticed() {
    let asks = Asks::new();
    assert_eq!(
        asks.run("asks", &["other"]),
        ("false\n".to_string(), vec![1, 0, 0])
    );
}

#[test]
fn reach_survives_abort() {
    let asks = Asks::new();
    assert_eq!(asks.run("asks", &["abort"]), (String::new(), vec![0, 0, 1]));
}

#[test]
fn a_helper_that_does_not_compile_says_why() {
    let folder = TempDir::new().unwrap();
    let lost = folder.path().join("lost");
    let toolchain = toolchain();
    let made = helper::compile(&toolchain, Some("no-such-target"), folder.path(), &lost);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let error = runtime.block_on(made).unwrap_err().to_string();
    assert!(
        error.contains("rustc cannot build the small helper"),
        "{error}"
    );
    assert!(error.contains("no-such-target"), "{error}");
}

/// Set `CHAOS_RUST_SOURCES` to a folder with source of others, such as `syn` in the registry.
#[test]
#[ignore = "needs a folder with a lot of source"]
fn a_lot_of_source_is_written() {
    let folder = std::env::var_os("CHAOS_RUST_SOURCES").expect("CHAOS_RUST_SOURCES is not set");
    let mut folders = vec![PathBuf::from(folder)];
    let (mut files, mut changes, mut reasons) = (0, 0, BTreeMap::new());
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let is_rust = path.extension().is_some_and(|it| it == "rs");
            let Some(source) = is_rust.then(|| fs::read_to_string(&path).ok()).flatten() else {
                continue;
            };
            let options = FindOptions {
                strings: true,
                ..FindOptions::default()
            };
            let Ok(found) = find_mutants(&source, &options) else {
                println!("not read: {}", path.display());
                continue;
            };
            files += 1;
            let mut left_out = BTreeSet::new();
            for edition in [Edition::E2021, Edition::E2024] {
                let made = instrument(&source, &found, &Without::default(), 1, edition);
                assert_eq!(made.source.lines().count(), source.lines().count());
                if let Err(error) = chaos::rust::parse::parse(&made.source) {
                    panic!("{}: {error}", path.display());
                }
                assert_eq!(
                    made.switched.len() + made.left_out.len(),
                    found.mutants.len()
                );
                left_out.insert(made.left_out.iter().map(|it| it.id).collect::<Vec<_>>());
                for it in made.left_out {
                    *reasons.entry(it.reason).or_insert(0) += 1;
                }
            }
            assert_eq!(left_out.len(), 1, "{}", path.display());
            changes += found.mutants.len();
        }
    }
    println!("{files} files, {changes} changes, left out twice each: {reasons:?}");
    assert!(files > 0);
}
