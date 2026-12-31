//! The command line: reads the arguments, shows progress and prints the report. The work
//! itself is in `audit.rs`, `verify.rs`, `ignored.rs` and `triage.rs`.

use crate::audit::{AuditError, AuditRequest, audit, line_range, list, time_limit};
use crate::config::{UserSettings, load_user_settings};
use crate::host::{Env, check, report};
use crate::ignored::ignore;
use crate::release::{asset_name, release_key};
use crate::report::{ProgressText, Shown, list_json, list_text};
use crate::runs::RunId;
use crate::schedule::Progress;
use crate::setup::{Answers, Context as SetupContext, SetupOptions, Terminal, setup, uninstall};
use crate::triage::{MAX_FILES, TIME_LIMIT, TriageRequest, max_files, triage};
use crate::tui::Asked;
use crate::update::{DEFAULT_RELEASE_URL, Outcome, Request as UpdateRequest, self_update};
use crate::verify::verify;
use clap::{Parser, Subcommand};
use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(
    name = "chaos",
    version,
    about = "Mutation testing for Python, TypeScript, JavaScript, PHP and Rust"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Change one source file in small ways and see whether the tests notice
    Audit(AuditArgs),
    /// Test again what an earlier audit had missed, after you have added tests
    Verify(VerifyArgs),
    /// Set changes of a run aside for good, with a reason, in .chaos/ignored.json
    Ignore(IgnoreArgs),
    /// Audit several files one after another, and show the weakest first
    Triage(TriageArgs),
    /// Do all of it in the terminal: see the weakest files, open one, audit and verify
    Tui(TuiArgs),
    /// Serve the same as MCP tools over stdin and stdout
    Mcp,
    /// Show which languages this machine can run, and with a folder what an audit there uses
    Check(CheckArgs),
    /// Replace this binary with the newest signed release, when that is newer
    SelfUpdate(SelfUpdateArgs),
    /// Offer each step that connects Chaos to your clients and settings, and do it on a yes
    Setup(SetupArgs),
    /// Undo what `chaos setup` did, and remove the binary it recorded
    Uninstall(UninstallArgs),
}

#[derive(clap::Args)]
struct SetupArgs {
    /// Yes to every step, without asking
    #[arg(long, short = 'y')]
    yes: bool,
    /// The folder that holds your code, for `allowed_folders` in your settings
    #[arg(long, value_name = "DIR")]
    code_folder: Option<PathBuf>,
}

#[derive(clap::Args)]
struct TuiArgs {
    /// The folder with the code. Without it, the one you are in
    folder: Option<PathBuf>,
    /// Colours for a light terminal
    #[arg(long)]
    light: bool,
    /// Without the kanji, and with bars and signs of plain characters
    #[arg(long)]
    ascii: bool,
}

#[derive(clap::Args)]
struct UninstallArgs {
    /// Yes to every step, without asking
    #[arg(long, short = 'y')]
    yes: bool,
}

#[derive(clap::Args)]
struct SelfUpdateArgs {
    /// Only say whether there is a newer release, and change nothing
    #[arg(long)]
    check: bool,
}

#[derive(clap::Args)]
struct CheckArgs {
    /// Also show the test runner and interpreter that an audit of a file in this folder uses
    folder: Option<PathBuf>,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct AuditArgs {
    /// The Python, TypeScript, JavaScript, PHP or Rust file to audit
    file: PathBuf,
    /// Only mutate these lines, as 10-40 or 12
    #[arg(long, value_parser = parse_lines)]
    lines: Option<RangeInclusive<u32>>,
    /// Only mutate the lines that changed since this commit, saved changes included. With
    /// --lines, only those of its lines
    #[arg(long, value_name = "COMMIT")]
    diff_base: Option<String>,
    /// Also mutate string literals
    #[arg(long)]
    strings: bool,
    /// Leave string literals alone, also when chaos.toml says `strings = true`
    #[arg(long, conflicts_with = "strings")]
    no_strings: bool,
    /// Show at most this many places with survivors, and for Rust as many patterns with values that no test uses
    #[arg(long, value_name = "N")]
    max_survivors: Option<usize>,
    /// Stop after this many seconds, for the whole audit [default: chaos.toml, else 900]
    #[arg(long, value_name = "SECONDS", value_parser = parse_time_limit)]
    time_limit: Option<Duration>,
    /// Print the report, or the list, as JSON
    #[arg(long)]
    json: bool,
    /// Only print the mutants the audit would make; no test runs
    #[arg(long, conflicts_with_all = ["max_survivors", "time_limit", "fresh"])]
    list: bool,
    /// Test everything again, also what an earlier audit of the same code and tests measured
    #[arg(long)]
    fresh: bool,
}

#[derive(clap::Args)]
struct VerifyArgs {
    /// The id of the run, from the first line of the audit
    run: RunId,
    /// Stop after this many seconds, for the whole check [default: chaos.toml, else 900]
    #[arg(long, value_name = "SECONDS", value_parser = parse_time_limit)]
    time_limit: Option<Duration>,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
#[command(group(clap::ArgGroup::new("what").required(true).args(["reason", "remove"])))]
struct IgnoreArgs {
    /// The id of the run, from the first line of the audit
    run: RunId,
    /// The numbers of the changes, as `#12` in the audit shows them
    #[arg(required = true)]
    numbers: Vec<u32>,
    /// Why no test needs to notice these changes, in one line
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,
    /// Bring the changes back, so that they are tested again
    #[arg(long)]
    remove: bool,
}

#[derive(clap::Args)]
struct TriageArgs {
    /// Files and folders to audit. A folder gives its source files, not the tests, packages,
    /// environments, hidden folders, what `exclude` names or what git ignores. With
    /// --diff-base and no path, the folder Chaos runs in
    paths: Vec<PathBuf>,
    /// Only the files and lines that changed since this commit, saved changes included
    #[arg(long, value_name = "COMMIT")]
    diff_base: Option<String>,
    /// Audit at most this many files: those with the most mutants
    #[arg(long, value_name = "N", default_value_t = MAX_FILES, value_parser = parse_max_files)]
    max_files: usize,
    /// Stop after this many seconds, for the whole triage. Each file gets an equal share of what
    /// is left [default: 3600]
    #[arg(long, value_name = "SECONDS", value_parser = parse_time_limit)]
    time_limit: Option<Duration>,
    /// Also mutate string literals
    #[arg(long)]
    strings: bool,
    /// Leave string literals alone, also when chaos.toml says `strings = true`
    #[arg(long, conflicts_with = "strings")]
    no_strings: bool,
    /// Test everything again, also what an earlier audit of the same code and tests measured
    #[arg(long)]
    fresh: bool,
    /// Print the report as JSON
    #[arg(long)]
    json: bool,
}

fn parse_max_files(text: &str) -> Result<usize, String> {
    let number = text
        .trim()
        .parse::<usize>()
        .map_err(|_| format!("`{text}` is not a number of files"))?;
    max_files(number)
}

fn parse_lines(text: &str) -> Result<RangeInclusive<u32>, String> {
    let number = |part: &str| {
        part.trim()
            .parse::<u32>()
            .map_err(|_| format!("`{part}` is not a line number of 1 or more"))
    };
    let (from, to) = match text.split_once('-') {
        Some((from, to)) => (number(from)?, number(to)?),
        None => (number(text)?, number(text)?),
    };
    line_range(from, to)
}

fn parse_time_limit(text: &str) -> Result<Duration, String> {
    let seconds = text
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("`{text}` is not a number of seconds"))?;
    time_limit(seconds)
}

pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            // Help and version go to stdout with 0. Wrong arguments mean the audit could not
            // run, which is 1 like every other reason.
            let _ = error.print();
            return ExitCode::from(u8::from(error.use_stderr()));
        }
    };
    // The screen has a thread of its own next to the runtime, so it does not start inside one.
    if let Command::Tui(args) = &cli.command {
        let asked = Asked {
            light: args.light,
            ascii: args.ascii,
        };
        return crate::tui::run(args.folder.as_deref(), asked);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    match runtime {
        Ok(runtime) => {
            let code = runtime.block_on(async {
                // These work also when the settings file cannot be read, so that an update
                // that may fix it is never blocked by it.
                match &cli.command {
                    Command::Setup(args) => return run_setup(args),
                    Command::Uninstall(args) => return run_uninstall(args),
                    Command::SelfUpdate(args) => return run_self_update(args),
                    _ => {}
                }
                let user = match user_with_host() {
                    Ok(user) => user,
                    Err(error) => return fail(&error),
                };
                match cli.command {
                    Command::Audit(args) => run_audit(args, &user).await,
                    Command::Verify(args) => run_verify(args, &user).await,
                    Command::Ignore(args) => run_ignore(args, &user).await,
                    Command::Triage(args) => run_triage(args, &user).await,
                    Command::Mcp => run_mcp(user).await,
                    Command::Check(args) => run_check(&args, &user),
                    Command::Setup(_)
                    | Command::Uninstall(_)
                    | Command::SelfUpdate(_)
                    | Command::Tui(_) => ExitCode::SUCCESS,
                }
            });
            // A blocked read of stdin must not hold the process up once it is done.
            runtime.shutdown_background();
            code
        }
        Err(error) => fail(&format!("cannot start the runtime: {error}")),
    }
}

pub(crate) fn fail(message: &str) -> ExitCode {
    eprintln!("chaos: {message}");
    ExitCode::from(1)
}

/// The user's settings for the folder Chaos runs in.
fn user_settings() -> Result<UserSettings, String> {
    let working_dir = std::env::current_dir()
        .map_err(|error| format!("cannot find the current folder: {error}"))?;
    load_user_settings(&working_dir).map_err(|error| error.to_string())
}

/// The user's settings with what this machine can run. Asked at every start, and never kept: what
/// was installed since is found.
pub(crate) fn user_with_host() -> Result<UserSettings, String> {
    let mut user = user_settings()?;
    let env = Env::of_this_process().map_err(|error| error.to_string())?;
    user.host = check(&user, &env);
    Ok(user)
}

/// A language that is off is no failure here: saying so is what the check is for.
fn run_check(args: &CheckArgs, user: &UserSettings) -> ExitCode {
    let report = match report(args.folder.as_deref(), user) {
        Ok(report) => report,
        Err(error) => return fail(&error),
    };
    let text = if args.json {
        match serde_json::to_string_pretty(&report) {
            Ok(json) => json + "\n",
            Err(error) => return fail(&format!("cannot write the result as JSON: {error}")),
        }
    } else {
        report.text()
    };
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(&format!("cannot write the result: {error}")),
    }
}

/// Goes online only here, and only after the release key and the binary's place are known.
fn run_self_update(args: &SelfUpdateArgs) -> ExitCode {
    let key = match release_key() {
        Ok(key) => key,
        Err(error) => return fail(&error.to_string()),
    };
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let Some(asset) = asset_name(os, arch) else {
        return fail(&format!(
            "there is no release binary for {os} on {arch}. Build Chaos from source to update it."
        ));
    };
    let binary = match std::env::current_exe() {
        Ok(binary) => binary,
        Err(error) => return fail(&format!("cannot find this binary: {error}")),
    };
    let base_url = std::env::var("CHAOS_RELEASE_URL")
        .ok()
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASE_URL.to_string());
    let current = env!("CARGO_PKG_VERSION");
    let request = UpdateRequest {
        key: &key,
        base_url: &base_url,
        binary: &binary,
        asset,
        current,
        check_only: args.check,
    };
    let text = match self_update(&request) {
        Ok(Outcome::Current { latest }) if latest.to_string() == current => {
            format!("Chaos {current} is the newest release. Nothing changed.\n")
        }
        Ok(Outcome::Current { latest }) => format!(
            "Chaos {current} is newer than the newest release ({latest}). Nothing changed.\n"
        ),
        Ok(Outcome::Available { latest }) => format!(
            "Chaos {latest} is out, and this is {current}. Run `chaos self-update` to install it.\n"
        ),
        Ok(Outcome::Replaced { from, to, path }) => format!(
            "Chaos at {} is now {to} (was {from}). A `chaos mcp` that is running goes on with \
             {from} until it is started again.\n",
            path.display()
        ),
        Err(error) => return fail(&error.to_string()),
    };
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(&format!("cannot write the result: {error}")),
    }
}

/// `--yes`, else the terminal when there is one, else nobody to ask.
fn answers_for<'a>(yes: bool, terminal: &'a mut Terminal) -> Answers<'a> {
    if yes {
        Answers::All
    } else if std::io::stdin().is_terminal() {
        Answers::Ask(terminal)
    } else {
        Answers::Nobody
    }
}

fn run_setup(args: &SetupArgs) -> ExitCode {
    let ctx = match SetupContext::of_this_process() {
        Ok(ctx) => ctx,
        Err(error) => return fail(&error),
    };
    let mut out = std::io::stdout();
    // What this machine can run, as every start checks it.
    let host = user_with_host().map(|user| user.host.text());
    let _ = match host {
        Ok(text) => writeln!(out, "This machine:\n{text}"),
        Err(error) => writeln!(out, "The language check is skipped: {error}\n"),
    };
    let mut terminal = Terminal;
    let mut answers = answers_for(args.yes, &mut terminal);
    let options = SetupOptions {
        code_folder: args.code_folder.clone(),
    };
    match setup(&ctx, &options, &mut answers, &mut out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(&error),
    }
}

fn run_uninstall(args: &UninstallArgs) -> ExitCode {
    let ctx = match SetupContext::of_this_process() {
        Ok(ctx) => ctx,
        Err(error) => return fail(&error),
    };
    let mut terminal = Terminal;
    let mut answers = answers_for(args.yes, &mut terminal);
    match uninstall(&ctx, &mut answers, &mut std::io::stdout()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(&error),
    }
}

async fn run_mcp(user: UserSettings) -> ExitCode {
    match crate::mcp::serve(user).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(&error.to_string()),
    }
}

async fn run_audit(args: AuditArgs, user: &UserSettings) -> ExitCode {
    if args.list {
        return run_list(args, user);
    }
    let json = args.json;
    let request = request_of(args);
    run_and_print::<_, Progress>(json, async |stop, progress| {
        audit(request, user, stop, progress).await
    })
    .await
}

async fn run_verify(args: VerifyArgs, user: &UserSettings) -> ExitCode {
    run_and_print::<_, Progress>(args.json, async |stop, progress| {
        verify(&args.run, args.time_limit, user, stop, progress).await
    })
    .await
}

async fn run_ignore(args: IgnoreArgs, user: &UserSettings) -> ExitCode {
    run_and_print::<_, Progress>(false, async |_, _| {
        ignore(&args.run, &args.numbers, args.reason.as_deref(), user)
    })
    .await
}

async fn run_triage(args: TriageArgs, user: &UserSettings) -> ExitCode {
    let request = TriageRequest {
        paths: args.paths,
        diff_base: args.diff_base,
        max_files: args.max_files,
        time_limit: args.time_limit.unwrap_or(TIME_LIMIT),
        strings: strings_of(args.strings, args.no_strings),
        fresh: args.fresh,
    };
    run_and_print(args.json, async |stop, progress| {
        triage(request, user, stop, progress).await
    })
    .await
}

/// Runs something that tests mutants, with progress on a terminal and a clean end when it is
/// stopped, and prints what came out.
async fn run_and_print<R: Shown, P: ProgressText>(
    json: bool,
    work: impl AsyncFnOnce(CancellationToken, &(dyn Fn(P) + Sync)) -> Result<R, AuditError>,
) -> ExitCode {
    // Ctrl-C, SIGTERM and SIGHUP end the audit the same way, so the copy is deleted either
    // way. A closed terminal sends SIGHUP.
    let stop = CancellationToken::new();
    let (Ok(mut interrupt), Ok(mut terminate), Ok(mut hangup)) = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
        signal(SignalKind::hangup()),
    ) else {
        return fail("cannot listen for Ctrl-C");
    };
    let on_signal = stop.clone();
    tokio::spawn(async move {
        // The task outlives the first signal, so later ones are swallowed here and cannot
        // end the process in the middle of the cleanup.
        loop {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
                _ = hangup.recv() => {}
            }
            if on_signal.is_cancelled() {
                eprintln!("chaos: still cleaning up, please wait");
            } else {
                eprintln!("\nchaos: stopping, cleaning up");
            }
            on_signal.cancel();
        }
    });

    let show = std::io::stderr().is_terminal();
    let result = work(stop, &|progress: P| {
        if show {
            eprint!("\r{}\x1b[K", progress.text());
            let _ = std::io::stderr().flush();
        }
    })
    .await;
    if show {
        eprint!("\r\x1b[K");
    }
    match result {
        Ok(report) => {
            for note in report.notes() {
                eprintln!("chaos: {note}");
            }
            let text = if json {
                match serde_json::to_string_pretty(&report) {
                    Ok(json) => json + "\n",
                    Err(error) => {
                        return fail(&format!("cannot write the report as JSON: {error}"));
                    }
                }
            } else {
                report.text()
            };
            let mut out = std::io::stdout().lock();
            match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
                Ok(()) => match report.error() {
                    Some(error) => fail(error),
                    None => ExitCode::SUCCESS,
                },
                Err(error) => fail(&format!("cannot write the report: {error}")),
            }
        }
        Err(AuditError::Noted { error, notes }) => {
            for note in &notes {
                eprintln!("chaos: {note}");
            }
            fail(&error.to_string())
        }
        Err(error) => fail(&error.to_string()),
    }
}

fn request_of(args: AuditArgs) -> AuditRequest {
    AuditRequest {
        file: args.file,
        lines: args.lines,
        diff_base: args.diff_base,
        strings: strings_of(args.strings, args.no_strings),
        max_survivors: args.max_survivors,
        time_limit: args.time_limit,
        fresh: args.fresh,
    }
}

fn strings_of(strings: bool, no_strings: bool) -> Option<bool> {
    match (strings, no_strings) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    }
}

fn run_list(args: AuditArgs, user: &UserSettings) -> ExitCode {
    let json = args.json;
    let listing = match list(&request_of(args), user) {
        Ok(listing) => listing,
        Err(error) => return fail(&error.to_string()),
    };
    let text = if json {
        match list_json(&listing) {
            Ok(json) => json + "\n",
            Err(error) => return fail(&format!("cannot write the list as JSON: {error}")),
        }
    } else {
        list_text(&listing)
    };
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(&format!("cannot write the list: {error}")),
    }
}
