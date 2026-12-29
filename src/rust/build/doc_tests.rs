//! Builds the doc tests and keeps the programs.
//!
//! `cargo test --doc` starts rustdoc, which compiles each doc test, runs it and throws it away.
//! That takes about a tenth of a second for each, every time, and a run of one that is kept takes a
//! millisecond. But cargo hands rustdoc what the project has in front of its programs, with
//! `--test-runtool`, on Rust 1.94.1 and 1.100.1 also without a nightly one. Chaos gives a script
//! there. It keeps the program, writes down how it was started, names the folder of that and
//! fails, so that rustdoc says which doc test it was. From then on each one starts as any program.
//!
//! - rustdoc reads the changed file and links the library that is built already. The script in front
//!   of rustdoc only adds where the helper is.
//! - Cargo is always given all packages of the build, so that each keeps the features that it has
//!   there. The scripts in front of rustdoc do nothing for the packages whose turn it is not.
//! - From edition 2024 on most doc tests are one program, which starts itself for each of them, with
//!   the number of the doc test in its environment. Chaos lets it start a script once, to learn which
//!   number has which name, and then starts it with a number itself. When rustdoc changes that, or
//!   the program does not list them all, they count as not built, and no change survives them.
//! - A doc test with `should_panic` passes for rustdoc when the script fails, so nothing names it.
//!   When there are more of them, they are built once more, one after the other.
//! - Those with `no_run` and `compile_fail` never come to a switch. But a function that is used in a
//!   constant runs while they compile, and Chaos takes the `const` of a changed function away. So a
//!   `no_run` that does not compile is built once more with each `const` in place.

use super::wrapper::{Cargo, DOC_FOLDER, cannot_prepare, for_shell, read_start, recorder_in};
use super::wrapper::{Round, Start, with_helper};
use super::{BuildContext, BuildError, Instrumented, Without, put, with_original, write};
use crate::process::private_folder;
use crate::rust::cargo::{Program, TargetKind};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tokio::process::Command;

/// How the scripts begin the line with what they have to say.
const SAYS: &str = "CHAOS-DOC ";
/// Of an error of rustdoc, for a note.
const MOST_LINES: usize = 8;
/// The variables between the program of edition 2024 and its own copies.
const ITS_PROGRAM: &str = "RUSTDOC_DOCTEST_BIN_PATH";
const ITS_NUMBER: &str = "RUSTDOC_DOCTEST_RUN_NB_TEST";

/// One that runs.
#[derive(Debug, Clone)]
pub struct DocTest {
    pub package: String,
    /// The target of `program` is the name that rustdoc gives it.
    pub program: Program,
}

/// The doc tests of the chosen libraries.
#[derive(Debug, Default)]
pub struct DocTests {
    pub ready: Vec<DocTest>,
    /// Those that rustdoc did not compile, or that could not be found again, by package and name.
    pub not_ready: Names,
    /// Those with `no_run` that rustdoc did not compile, also not with each `const` in place.
    pub not_compiled: Names,
    /// One of them uses a function in a constant, or could: `compile_fail` does not tell.
    pub sees_constants: bool,
    pub has_compile_fail: bool,
    /// The changes in functions that lost their `const`, and all that are not in the second build,
    /// in which they have it.
    pub in_constants: BTreeSet<u32>,
}

/// Which doc tests can notice something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Examples {
    Run,
    /// Only while they compile, so only a change in a `const` function.
    OnlyCompile,
    None,
}

/// The changes in functions whose `const` is taken away.
pub fn without_const(built: &Instrumented) -> BTreeSet<u32> {
    let own = built.functions.iter().filter(|it| it.const_at.is_some());
    let inside = own.flat_map(|function| &function.mutants).copied();
    inside
        .filter(|id| built.switched.binary_search(id).is_ok())
        .collect()
}

/// Builds all doc tests with the changes that `built` has. For after everything else that needs the
/// build: the library can be built anew.
pub async fn doc_tests(
    ctx: &BuildContext<'_>,
    built: &Instrumented,
    end: Instant,
) -> Result<DocTests, BuildError> {
    let folder = ctx.folder.for_doc_tests().map_err(cannot_prepare)?;
    let mut cargo = new_cargo(ctx, ctx.folder.path().to_path_buf(), end).await?;
    let mut found = DocTests::default();
    for package in packages(ctx) {
        let mut keep = Keep::new(ctx, &mut cargo, &folder, package)?;
        keep.build(&[], &mut found).await?;
    }
    found.in_constants = without_const(built);
    if found.in_constants.is_empty() {
        found.not_compiled.clear();
        return Ok(found);
    }
    found.sees_constants = found.has_compile_fail;
    if found.not_ready.is_empty() && found.not_compiled.is_empty() {
        return Ok(found);
    }
    let functions = built.functions.iter();
    let keep_const: BTreeSet<usize> = functions.filter_map(|function| function.const_at).collect();
    // One that uses such a function in a constant of its own only compiles with the `const`.
    let all = ctx.found.mutants.iter().map(|m| m.id);
    let without = Without {
        mutants: all.filter(|id| !built.switched.contains(id)).collect(),
        keep_const,
    };
    let input = Arc::new((ctx.source.to_string(), ctx.found.clone()));
    let second = write(ctx, &input, &without).await?;
    let missing = std::mem::take(&mut found.not_ready);
    let only_compile = std::mem::take(&mut found.not_compiled);
    let with_all = found.ready.len();
    put(ctx, &second.source)?;
    let tried = async {
        for package in packages(ctx) {
            let of_it = missing.union(&only_compile).filter(|(of, _)| of == package);
            let names: Vec<String> = of_it.map(|(_, name)| name.clone()).collect();
            if !names.is_empty() {
                let mut keep = Keep::new(ctx, &mut cargo, &folder, package)?;
                keep.build(&names, &mut found).await?;
            }
        }
        Ok(())
    };
    let tried = tried.await;
    put(ctx, &built.source)?;
    tried?;
    let is_missing = |id: &&u32| second.switched.binary_search(id).is_err();
    let more = built.switched.iter().filter(is_missing);
    found.in_constants.extend(more);
    found.sees_constants |= found.ready.len() > with_all;
    // Or it was not even listed the second time.
    found.sees_constants |= !only_compile.is_subset(&found.not_compiled);
    for (package, name) in missing {
        let mut ready = found.ready[with_all..].iter();
        if !ready.any(|test| test.package == package && test.program.target == name) {
            found.not_ready.insert((package, name));
        }
    }
    Ok(found)
}

/// Which doc tests there are. This builds them too, so it is only cheap when there are few.
pub async fn has_doc_tests(
    ctx: &BuildContext<'_>,
    built: &Instrumented,
    end: Instant,
) -> Result<Examples, BuildError> {
    let folder = ctx.folder.for_doc_tests().map_err(cannot_prepare)?;
    let mut cargo = new_cargo(ctx, ctx.folder.path().to_path_buf(), end).await?;
    let can_see = !without_const(built).is_empty();
    let mut found = Examples::None;
    for package in packages(ctx) {
        let mut keep = Keep::new(ctx, &mut cargo, &folder, package)?;
        let (said, _) = keep.compile(&[]).await?;
        let mut does_run = said.lines.iter().any(|line| line.how.does_run());
        for bundle in &said.outside {
            // It also has those with `no_run`, and only tells when it is asked.
            let mut inside = DocTests::default();
            keep.unpack(Path::new(bundle), &[], &mut inside).await?;
            does_run |= !inside.ready.is_empty() || !inside.not_ready.is_empty();
        }
        if does_run {
            return Ok(Examples::Run);
        }
        let mut compiled = said.lines.iter();
        if can_see && compiled.any(|line| matches!(line.how, How::NotCompiled | How::CompileFail)) {
            found = Examples::OnlyCompile;
        }
    }
    Ok(found)
}

/// Whether a source seems to have an example that runs as a doc test. Not sure in either case: a
/// macro can make one, and this can be in a string.
pub fn shows_example(source: &str) -> bool {
    let mut is_open = false;
    for line in source.lines() {
        let line = line.trim_start_matches(['/', '!', '*', ' ', '\t']);
        let Some(tags) = line.strip_prefix("```") else {
            continue;
        };
        is_open = !is_open;
        let mut tags = tags.split([',', ' ']).map(str::trim);
        let does_run =
            |tag: &str| matches!(tag, "" | "rust" | "should_panic") || tag.starts_with("edition");
        if is_open && tags.all(does_run) {
            return true;
        }
    }
    false
}

/// By package and name, as rustdoc gives it. A macro can make more of them with one name.
type Names = BTreeSet<(String, String)>;

/// Runs these doc tests as cargo does, on the unchanged file. Gives those that do not pass there
/// either, and the names of which one passes and another does not.
pub async fn fail_without_changes(
    ctx: &BuildContext<'_>,
    tests: &Names,
    end: Instant,
) -> Result<(Names, Names), BuildError> {
    with_original(ctx, end, async |cargo| {
        let (mut fail, mut pass) = (Names::new(), Names::new());
        for package in packages(ctx) {
            let of_it = tests.iter().filter(|(of, _)| of == package);
            let names: Vec<String> = of_it.map(|(_, name)| name.clone()).collect();
            if names.is_empty() {
                continue;
            }
            let said = run_as_cargo(cargo, package, picking(&names)).await?;
            // One that is not named has perhaps not run.
            for line in said.lines {
                if !names.contains(&line.name) {
                    continue;
                }
                let into = match line.how {
                    How::Failed | How::NotCompiled => &mut fail,
                    How::Passed | How::Compiled => &mut pass,
                    How::CompileFail | How::Ignored => continue,
                };
                into.insert((package.clone(), line.name));
            }
        }
        let both = fail.intersection(&pass).cloned().collect();
        Ok((fail.difference(&pass).cloned().collect(), both))
    })
    .await
}

/// Whether `cargo test --doc` comes to the doc tests of the unchanged file.
pub async fn run_without_changes(ctx: &BuildContext<'_>, end: Instant) -> Result<bool, BuildError> {
    with_original(ctx, end, async |cargo| {
        for package in packages(ctx) {
            let said = run_as_cargo(cargo, package, vec![]).await?;
            if said.is_whole && !said.lines.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    })
    .await
}

async fn run_as_cargo(
    cargo: &mut Cargo<'_>,
    package: &String,
    after: Vec<OsString>,
) -> Result<Said, BuildError> {
    let compilers = cargo.compilers().to_string();
    // The one of this toolchain, also when there is another one in the path.
    let mut script = only_for(package);
    script.extend(b"exec ");
    script.extend(for_shell(cargo.rustdoc().as_os_str()));
    script.extend(b" \"$@\"\n");
    (cargo.write_script("rustdoc-as-it-is.sh", &script)).map_err(cannot_prepare)?;
    let env = vec![
        ("RUST_TEST_THREADS".into(), compilers.into()),
        ("RUSTDOC".into(), cargo.script("rustdoc-as-it-is.sh").into()),
    ];
    cargo.give(env, after);
    let round = cargo.run(&arguments(cargo)).await?;
    Ok(read(&round.printed))
}

/// What makes `cargo test --doc` leave out most others, all when there are no names. Rustdoc takes
/// what it gets apart at each space, so a whole name matches nothing. The last word of one does,
/// the number of its line.
fn picking(names: &[String]) -> Vec<OsString> {
    let words = names.iter().filter_map(|name| name.rsplit(' ').next());
    let words: BTreeSet<&str> = words.collect();
    words.into_iter().map(OsString::from).collect()
}

/// The packages whose doc tests run.
fn packages<'a>(ctx: &BuildContext<'a>) -> BTreeSet<&'a String> {
    let is_lib = |kind| matches!(kind, TargetKind::Lib | TargetKind::ProcMacro);
    let chosen = ctx.workspace.chosen.iter();
    let with = chosen.filter(|target| target.doctest && is_lib(target.kind));
    with.map(|target| &target.package).collect()
}

async fn new_cargo<'a>(
    ctx: &'a BuildContext<'a>,
    target: PathBuf,
    end: Instant,
) -> Result<Cargo<'a>, BuildError> {
    let cargo = Cargo::new(ctx, target, end).await;
    cargo.map_err(cannot_prepare)
}

fn arguments(cargo: &Cargo<'_>) -> Vec<OsString> {
    let mut args = cargo.common("test");
    args.push("--doc".into());
    args
}

/// The begin of a script in front of rustdoc that does nothing for other packages.
fn only_for(package: &String) -> Vec<u8> {
    let mut text = b"#!/bin/sh\n[ \"$CARGO_PKG_NAME\" = ".to_vec();
    text.extend(for_shell(package.as_ref()));
    text.extend(b" ] || exit 0\n");
    text
}

/// One package, and where its doc tests go.
struct Keep<'c, 'a> {
    one_by_one: bool,
    cargo: &'c mut Cargo<'a>,
    folder: &'c Path,
    package: &'c String,
}

impl<'c, 'a> Keep<'c, 'a> {
    fn new(
        ctx: &'c BuildContext<'a>,
        cargo: &'c mut Cargo<'a>,
        folder: &'c Path,
        package: &'c String,
    ) -> Result<Self, BuildError> {
        let rustdoc = cargo.rustdoc();
        let keeper = cargo.script("keeper.sh");
        let scripts = [
            (
                "rustdoc.sh",
                for_rustdoc(package, &rustdoc, ctx.helper, &keeper, folder),
            ),
            ("keeper.sh", keeper_script()),
            ("number.sh", number_script()),
        ];
        for (name, text) in scripts {
            cargo.write_script(name, &text).map_err(cannot_prepare)?;
        }
        // Rustdoc makes the programs there, so that keeping one is only a second name for it.
        private_folder(&folder.join("tmp")).map_err(cannot_prepare)?;
        Ok(Keep {
            one_by_one: false,
            cargo,
            folder,
            package,
        })
    }

    /// Those with these names, or all. They end up in `ready` or in `not_ready`.
    async fn build(&mut self, names: &[String], into: &mut DocTests) -> Result<(), BuildError> {
        let (said, kept) = self.compile(names).await?;
        let mut unnamed = kept;
        let mut open: Vec<String> = Vec::new();
        for line in said.lines {
            if !names.is_empty() && !names.contains(&line.name) {
                continue;
            }
            match (line.how, line.told) {
                (How::Failed, Some(folder)) => {
                    let folder = PathBuf::from(folder);
                    unnamed.retain(|other| *other != folder);
                    self.add(line.name, &folder, None, false, into)?;
                }
                (How::Failed, None) => {
                    into.not_ready.insert((self.package.clone(), line.name));
                }
                // The script fails, and this passes, so it has to panic.
                (How::Passed, _) => open.push(line.name),
                (How::NotCompiled, _) => {
                    into.not_compiled.insert((self.package.clone(), line.name));
                }
                (How::CompileFail, _) => into.has_compile_fail = true,
                (How::Compiled | How::Ignored, _) => {}
            }
        }
        for bundle in said.outside {
            let bundle = PathBuf::from(bundle);
            unnamed.retain(|other| *other != bundle);
            self.unpack(&bundle, names, into).await?;
        }
        match (&open[..], &unnamed[..]) {
            ([], _) => Ok(()),
            ([name], [folder]) => self.add(name.clone(), folder, None, true, into),
            _ => self.find_silent(open, into).await,
        }
    }

    /// Finds the programs of these, which are named by nobody. They run one after the other, so the
    /// programs are in the order of the names.
    async fn find_silent(
        &mut self,
        names: Vec<String>,
        into: &mut DocTests,
    ) -> Result<(), BuildError> {
        self.one_by_one = true;
        let compiled = self.compile(&names).await;
        self.one_by_one = false;
        let (said, mut kept) = compiled?;
        kept.retain(|folder| !said.outside.iter().any(|it| Path::new(it) == folder));
        let ran = said.lines.iter().filter(|line| match line.how {
            How::Passed => true,
            // Without a word of the script it did not compile.
            How::Failed => line.told.is_some(),
            _ => false,
        });
        let ran: Vec<&Line> = ran.collect();
        let is_sure = ran.len() == kept.len()
            && ran.iter().zip(&kept).all(|(line, folder)| {
                let told = line.told.as_deref();
                told.is_none_or(|told| Path::new(told) == folder)
            });
        let mut silent: Vec<usize> = (0..ran.len()).collect();
        silent.retain(|&at| ran[at].how == How::Passed);
        for name in names {
            // Of those with one name each is taken once.
            let at = silent.iter().position(|&at| ran[at].name == name);
            let at = at.map(|place| silent.remove(place));
            match at.filter(|_| is_sure) {
                Some(at) => self.add(name, &kept[at], None, true, into)?,
                None => {
                    into.not_ready.insert((self.package.clone(), name));
                }
            }
        }
        Ok(())
    }

    /// What rustdoc says, and the folders of all programs that it has made, in their order. With
    /// names it can be about others too.
    async fn compile(&mut self, names: &[String]) -> Result<(Said, Vec<PathBuf>), BuildError> {
        let last = self.folder.join("last");
        let _ = fs::remove_file(&last);
        let threads = if self.one_by_one {
            1
        } else {
            self.cargo.compilers()
        };
        let env = vec![
            ("RUSTDOC".into(), self.cargo.script("rustdoc.sh").into()),
            ("TMPDIR".into(), self.folder.join("tmp").into()),
            ("RUST_TEST_THREADS".into(), threads.to_string().into()),
        ];
        self.cargo.give(env, picking(names));
        let round = self.cargo.run(&arguments(self.cargo)).await?;
        let Ok(folder) = fs::read_to_string(&last) else {
            return Err(no_doc_tests(&round));
        };
        let said = read(&round.printed);
        if !said.is_whole {
            return Err(no_doc_tests(&round));
        }
        let kept = fs::read_to_string(Path::new(&folder).join("kept")).unwrap_or_default();
        Ok((said, kept.lines().map(PathBuf::from).collect()))
    }

    /// The doc tests of a program that has more of them. It runs one after the other, so the numbers
    /// that the script is given are in the order of the names. An error when it does not list them
    /// all: nobody knows what the others are.
    async fn unpack(
        &mut self,
        bundle: &Path,
        names: &[String],
        into: &mut DocTests,
    ) -> Result<(), BuildError> {
        let (program, runner) = self.start_of(bundle)?;
        let numbers = bundle.join("numbers");
        let script = self.cargo.script("number.sh");
        let make = |cargo: &Cargo<'_>| {
            let mut words = runner.iter().chain(std::iter::once(&program.file_os));
            let mut command = Command::new(words.next().unwrap_or(&program.file_os));
            let (mark, value) = cargo.for_all();
            command
                .args(words)
                .current_dir(&program.start.folder)
                .envs(program.start.env.iter().map(|(name, value)| (name, value)))
                .env(ITS_PROGRAM, &script)
                .env(DOC_FOLDER, bundle)
                .env("RUST_TEST_THREADS", "1")
                .env(mark, value);
            let _ = fs::remove_file(&numbers);
            command
        };
        let round = self.cargo.run_this(make).await?;
        let said = read(&round.printed);
        let written = fs::read_to_string(&numbers).unwrap_or_default();
        let mut written = written.lines();
        if !said.is_whole || said.lines.is_empty() {
            let text = "The program with the doc tests in it does not list them all".to_string();
            return Err(BuildError::NoDocTests { text });
        }
        let mut is_sure = true;
        let mut found = Vec::new();
        for line in said.lines {
            if !line.how.does_run() {
                continue;
            }
            let number = written.next().unwrap_or_default().to_string();
            is_sure &= !number.is_empty();
            found.push((line, number));
        }
        // What failed has said its number too. With the name alone, because of those with one name
        // nobody says which was which. One that has to panic says nothing.
        let failed = || found.iter().filter(|(line, _)| line.how == How::Failed);
        let told: BTreeSet<_> = failed()
            .map(|(line, _)| (&line.name, line.told.as_ref()))
            .collect();
        let given: BTreeSet<_> = failed().map(|(line, it)| (&line.name, Some(it))).collect();
        is_sure &= told == given;
        is_sure &= written.next().is_none();
        for (line, number) in found {
            if !names.is_empty() && !names.contains(&line.name) {
                continue;
            }
            if is_sure {
                let must_panic = line.how == How::Passed;
                self.add(line.name, bundle, Some(&number), must_panic, into)?;
            } else {
                into.not_ready.insert((self.package.clone(), line.name));
            }
        }
        Ok(())
    }

    fn start_of(&self, folder: &Path) -> Result<(Kept, Vec<OsString>), BuildError> {
        let start = read_start(folder).map_err(cannot_prepare)?;
        let runner = fs::read(folder.with_file_name("runner")).unwrap_or_default();
        let words = runner.split(|&byte| byte == 0).filter(|it| !it.is_empty());
        let words = words.map(|word| {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(word.to_vec())
        });
        let file_os = folder.join("doc_test").into_os_string();
        Ok((Kept { start, file_os }, words.collect()))
    }

    fn add(
        &self,
        name: String,
        folder: &Path,
        number: Option<&str>,
        must_panic: bool,
        into: &mut DocTests,
    ) -> Result<(), BuildError> {
        let (kept, runner) = self.start_of(folder)?;
        let mut env = kept.start.env;
        // With this it would start itself for all of them.
        env.retain(|(name, _)| name != ITS_PROGRAM);
        env.extend(number.map(|number| (ITS_NUMBER.into(), number.into())));
        into.ready.push(DocTest {
            package: self.package.clone(),
            program: Program {
                target: name,
                kind: TargetKind::Lib,
                file: kept.file_os.into(),
                folder: kept.start.folder,
                env,
                runner,
                harness: false,
                must_panic,
            },
        });
        Ok(())
    }
}

/// A program of rustdoc that is kept, and how rustdoc started it.
struct Kept {
    start: Start,
    file_os: OsString,
}

/// Rustdoc has not come to the doc tests, or what it said cannot be read.
fn no_doc_tests(round: &Round) -> BuildError {
    let mut lines = round.text.lines().map(str::trim_end);
    let from_error = lines.by_ref().skip_while(|line| !line.starts_with("error"));
    let error: Vec<&str> = from_error.take(MOST_LINES).collect();
    let text = match error[..] {
        [] => round.text.trim().to_string(),
        _ => error.join("\n").trim().to_string(),
    };
    BuildError::NoDocTests { text }
}

/// In front of rustdoc. Takes the runner of the project out of the arguments, for `start_of`, and
/// puts the script there that keeps the programs.
fn for_rustdoc(
    package: &String,
    rustdoc: &Path,
    helper: &Path,
    keeper: &Path,
    folder: &Path,
) -> Vec<u8> {
    let mut text = only_for(package);
    text.extend(b"folder=$(mktemp -d ");
    text.extend(for_shell(folder.join("XXXXXX").as_os_str()));
    text.extend(b") || exit 1\nprintf '%s' \"$folder\" > ");
    text.extend(for_shell(folder.join("last").as_os_str()));
    text.extend(format!(" || exit 1\nexport {DOC_FOLDER}=\"$folder\"\n").as_bytes());
    text.extend(
        br#"left=$#
while [ "$left" -gt 0 ]; do
    case "$1" in
    --test-runtool | --test-runtool-arg)
        printf '%s\0' "$2" >> "$folder/runner"
        shift 2
        left=$((left - 2)) ;;
    --test-runtool=* | --test-runtool-arg=*)
        printf '%s\0' "${1#*=}" >> "$folder/runner"
        shift
        left=$((left - 1)) ;;
    *)
        set -- "$@" "$1"
        shift
        left=$((left - 1)) ;;
    esac
done
exec "#,
    );
    text.extend(for_shell(rustdoc.as_os_str()));
    text.extend(b" \"$@\"");
    text.extend(with_helper(helper));
    if cfg!(target_os = "linux") {
        // Each program has the standard library in it: 4 MB, and a tenth of that without what is for
        // a debugger. It is done sooner too.
        text.extend(b" -C strip=debuginfo");
    }
    // The project can forbid warnings, and a switch can be cause for one. This is not for the doc
    // tests themselves.
    text.extend(b" --cap-lints warn");
    text.extend(b" --test-runtool ");
    text.extend(for_shell(keeper.as_os_str()));
    text.push(b'\n');
    text
}

/// Rustdoc starts this with the program.
fn keeper_script() -> Vec<u8> {
    let mut text = recorder_in(format!("\"${DOC_FOLDER}/XXXXXX\"").as_bytes());
    text.extend(
        format!(
            r#"ln "$1" "$folder/doc_test" 2>/dev/null || cp "$1" "$folder/doc_test" || exit 1
printf '%s\n' "$folder" >> "${DOC_FOLDER}/kept"
printf '%s%s\n' '{SAYS}' "$folder"
exit 1
"#
        )
        .as_bytes(),
    );
    text
}

/// The program of edition 2024 starts this in place of itself.
fn number_script() -> Vec<u8> {
    format!(
        r#"#!/bin/sh
printf '%s\n' "${ITS_NUMBER}" >> "${DOC_FOLDER}/numbers"
printf '%s%s\n' '{SAYS}' "${ITS_NUMBER}"
exit 1
"#
    )
    .into_bytes()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    Passed,
    Failed,
    /// With `no_run`.
    Compiled,
    NotCompiled,
    /// It has to, and nothing tells why it did not compile.
    CompileFail,
    Ignored,
}

/// What rustdoc puts behind a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Runs,
    NoRun,
    CompileFail,
}

impl How {
    fn does_run(self) -> bool {
        matches!(self, How::Passed | How::Failed)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Line {
    name: String,
    how: How,
    /// What a script said while it ran.
    told: Option<String>,
}

/// What rustdoc printed about the doc tests.
#[derive(Debug, Default)]
struct Said {
    lines: Vec<Line>,
    /// What scripts said that ran for no single doc test.
    outside: Vec<String>,
    /// All that were announced are there.
    is_whole: bool,
}

fn read(printed: &[String]) -> Said {
    let mut said = Said::default();
    let mut announced = 0;
    // More of them can have one name. Which of those said what makes no difference.
    let mut told: BTreeMap<String, VecDeque<String>> = BTreeMap::new();
    let mut section: Option<String> = None;
    for line in printed {
        if let Some(count) = line.strip_prefix("running ") {
            let count = count.split(' ').next().unwrap_or_default();
            announced += count.parse::<usize>().unwrap_or(usize::MAX / 1000);
            section = None;
        } else if let Some(name) =
            (line.strip_prefix("---- ")).and_then(|line| line.strip_suffix(" stdout ----"))
        {
            section = Some(name_of(name).0.to_string());
        } else if let Some(says) = line.strip_prefix(SAYS) {
            match &section {
                Some(name) => {
                    let of_it = told.entry(name.clone()).or_default();
                    of_it.push_back(says.to_string());
                }
                None => said.outside.push(says.to_string()),
            }
        } else if line.starts_with("test result: ") {
            section = None;
        } else if section.is_none()
            && let Some((name, end)) =
                (line.strip_prefix("test ")).and_then(|line| line.rsplit_once(" ... "))
        {
            let (name, kind) = name_of(name);
            let how = match (kind, end) {
                (_, end) if end.starts_with("ignored") => How::Ignored,
                (Kind::CompileFail, _) => How::CompileFail,
                (Kind::NoRun, "ok") => How::Compiled,
                (Kind::NoRun, _) => How::NotCompiled,
                (Kind::Runs, "ok") => How::Passed,
                (Kind::Runs, _) => How::Failed,
            };
            said.lines.push(Line {
                name: name.to_string(),
                how,
                told: None,
            });
        }
    }
    for line in said.lines.iter_mut().filter(|it| it.how == How::Failed) {
        line.told = told.get_mut(&line.name).and_then(VecDeque::pop_front);
    }
    // Without either rustdoc has not come that far.
    let has_begun = printed.iter().any(|line| line.starts_with("running "));
    said.is_whole = (has_begun || !said.outside.is_empty()) && said.lines.len() == announced;
    said
}

/// The name without what rustdoc says behind it, and whether such a doc test runs.
fn name_of(shown: &str) -> (&str, Kind) {
    for (end, kind) in [
        (" - compile fail", Kind::CompileFail),
        (" - compile", Kind::NoRun),
        (" - should panic", Kind::Runs),
    ] {
        if let Some(name) = shown.strip_suffix(end) {
            return (name, kind);
        }
    }
    (shown, Kind::Runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn the_runner_of_the_project_is_taken_out() {
        let folder = tempfile::tempdir().unwrap();
        let script = folder.path().join("rustdoc.sh");
        let of = |name: &str| folder.path().join(name);
        let own = "a".to_string();
        let echo = Path::new("/bin/echo");
        let text = for_rustdoc(&own, echo, &of("h"), &of("k"), folder.path());
        fs::write(&script, text).unwrap();
        for args in [
            ["--test-runtool=x", "--test-runtool-arg=a b", "z"].as_slice(),
            &["--test-runtool", "x", "z", "--test-runtool-arg", "a b"],
        ] {
            let mut sh = std::process::Command::new("sh");
            sh.arg(&script).args(args).env("CARGO_PKG_NAME", "b");
            assert_eq!(sh.output().unwrap().stdout, b"", "another package");
            assert!(!of("last").exists());
            let ran = sh.env("CARGO_PKG_NAME", "a").output().unwrap();
            let said = String::from_utf8(ran.stdout).unwrap();
            assert!(said.starts_with("z "), "{said}");
            assert_eq!(said.matches("--test-runtool").count(), 1, "{said}");
            let made = fs::read_to_string(of("last")).unwrap();
            let runner = fs::read(Path::new(&made).join("runner")).unwrap();
            assert_eq!(runner, b"x\0a b\0");
            fs::remove_file(of("last")).unwrap();
        }
    }

    #[test]
    fn a_source_with_an_example() {
        for shown in [
            "/// Adds.\n///\n/// ```\n/// add(1);\n/// ```\nfn add() {}",
            "/**\n * ```rust,should_panic\n * add(1);\n * ```\n */",
            "//! ```text\n//! 1\n//! ```\n//! ```edition2021\n//! a();\n//! ```",
        ] {
            assert!(shows_example(shown), "{shown}");
        }
        for not in [
            "/// Adds.\nfn add() {}",
            "/// ```text\n/// 1\n/// ```",
            "/// ```ignore\n/// 1\n/// ```\n/// ```rust,no_run\n/// 1\n/// ```",
        ] {
            assert!(!shows_example(not), "{not}");
        }
    }

    #[test]
    fn the_doc_tests_of_all_parts() {
        let said = read(&lines(
            "CHAOS-DOC /d/one

running 6 tests
test src/lib.rs - (line 3) ... FAILED
test src/lib.rs - a::<T>::b (line 9) ... FAILED
test src/lib.rs - c (line 12) - compile fail ... ok
test src/lib.rs - c (line 15) - compile ... FAILED
test src/lib.rs - c (line 18) - should panic ... ok
test src/lib.rs - c (line 20) ... ignored

failures:

---- src/lib.rs - (line 3) stdout ----
Test executable failed (exit status: 1).

stdout:
CHAOS-DOC /d/two

---- src/lib.rs - a::<T>::b (line 9) stdout ----
error: no

failures:
    src/lib.rs - (line 3)

test result: FAILED. 1 passed; 1 failed",
        ));
        let all: Vec<_> = (said.lines.iter())
            .map(|line| (line.name.as_str(), line.how, line.told.as_deref()))
            .collect();
        assert_eq!(
            all,
            [
                ("src/lib.rs - (line 3)", How::Failed, Some("/d/two")),
                ("src/lib.rs - a::<T>::b (line 9)", How::Failed, None),
                ("src/lib.rs - c (line 12)", How::CompileFail, None),
                ("src/lib.rs - c (line 15)", How::NotCompiled, None),
                ("src/lib.rs - c (line 18)", How::Passed, None),
                ("src/lib.rs - c (line 20)", How::Ignored, None),
            ]
        );
        assert_eq!(said.outside, ["/d/one"]);
        assert!(said.is_whole);
        // One that did not compile, and two that ran.
        let said = read(&lines(
            "running 3 tests\ntest a (line 1) ... FAILED\ntest a (line 1) ... FAILED\n\
             test a (line 1) ... FAILED\n---- a (line 1) stdout ----\nCHAOS-DOC /d/one\n\
             ---- a (line 1) stdout ----\nCHAOS-DOC /d/two",
        ));
        let told: Vec<_> = said.lines.iter().map(|line| line.told.as_deref()).collect();
        assert_eq!(told, [Some("/d/one"), Some("/d/two"), None]);
        assert!(!read(&lines("running 2 tests\ntest a (line 1) ... ok")).is_whole);
    }
}
