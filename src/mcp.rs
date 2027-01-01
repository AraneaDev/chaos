//! `chaos mcp`: the audit, the check of a run, ignoring changes and the triage of several files
//! as MCP tools over stdin and stdout.
//!
//! stdout belongs to the protocol. At the start it is moved to a private descriptor and
//! descriptor 1 is pointed at stderr, so a stray `println!`, a library or a process that
//! inherits it can never put a line in the middle of the conversation.

use crate::audit::{AuditError, AuditRequest, audit, blocking, line_range, time_limit};
use crate::config::UserSettings;
use crate::host::{CheckReport, report};
use crate::ignored::{IgnoreReport, ignore};
use crate::out::say;
use crate::report::{ProgressText, Report, Shown, in_order};
use crate::runs::RunId;
use crate::schedule::Progress;
use crate::triage::{MAX_FILES, TIME_LIMIT, TriageReport, TriageRequest, max_files, triage};
use crate::verify::{VerifyReport, verify};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ProgressNotificationParam, ProgressToken,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, Peer, RoleServer, ServerHandler, ServiceExt};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::io;
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

const AUDIT: &str = "audit";
const VERIFY: &str = "verify";
const IGNORE: &str = "ignore";
const TRIAGE: &str = "triage";
const CHECK: &str = "check";
const AUDIT_DESCRIPTION: &str = "Use this to find where the tests of one Python, TypeScript, JavaScript, PHP or Rust file are weak: it makes small changes to its code, such as `>` to `>=`, and reports the ones that no test notices. Start with only \"file\". Runs the project's own tests in a copy, with pytest 9, vitest 4 or 5, jest 30, PHPUnit 12 or 13, or cargo test, so it can take minutes. A Rust file starts with a build of the project and its dependencies, each time. What happens to each change: killed or timed out means the tests notice it. Survived means tests run that code and none of them notices. Not reached means no test runs that code. The score counts only these. A possible weak spot is a change that no test that works notices, while a test that Chaos left out, for example because it fails without any change, could. Those do not count in the score, so with any of them open the work is not finished, also with a score of 100: \"score_note\" says so, and \"possible_weak_spots\" names for each the tests to repair first. Not measured, not run and could not be switched say nothing about the tests, and each has its reason in the result. Changes set aside with the ignore tool are not tested and are counted as ignored. A change is left out when another one on the same line covers it, and the result says how many. Text in the code is left alone unless \"strings\" is true. A chaos.toml in the project root can choose the tests (tests), the runner and its config (runner, runner_config), the features of a Rust project (features), paths to leave out (exclude) and kinds of change to skip (mutations_off). Results of an earlier audit of the same code and tests are used again, and the result says how many; \"fresh\" tests everything again. When a change survived, was not reached or is a possible weak spot, the answer ends with the run to give to verify once you have added or repaired tests.";

const VERIFY_DESCRIPTION: &str = "Use this after you have added or changed tests for what an `audit` missed, to see whether the tests catch it now. Give it the \"runId\" from the first line of that audit. It runs the project's tests only for the changes which survived, were not reached or were possible weak spots in that run, also those that the report did not show, so it is faster than another audit. For a Rust file it builds the project again first. Each change is then in one list. Now caught means the tests notice it now. Still missed means it was tested again and no test notices it. Still possible means that no test that works notices it, and that a test which was left out could: repair the tests that its hint names, and verify again. The work is done only when neither list has anything left that a test should catch. Gone means its code has changed, so it was not tested and that says nothing about the tests. Unknown means it has no result, with the reason. Each change keeps its number of that run. The run stays as it is, so you can do this again after more tests.";

const IGNORE_DESCRIPTION: &str = "Use this only for a change from an `audit` that no test can or should notice, such as a limit that the caller never reaches: it sets the change aside for good, so that later audits do not test it and do not score it. Say why in \"reason\". Give the \"runId\" and the numbers of the changes in \"mutants\". Only a change that survived or was not reached can be ignored, and with one that cannot, nothing is written. A possible weak spot cannot be ignored: repair the tests that were left out first, and then it is known whether anything notices it. They are written to .chaos/ignored.json in the project, which is meant to be committed. Every audit counts the ignored changes and lists them with their reasons, and names an entry that matches nothing any more. With \"remove\": true instead of a reason, the changes come back.";

const TRIAGE_DESCRIPTION: &str = "Use this first, to find which of several Python, TypeScript, JavaScript, PHP or Rust files have the weakest tests: it scores them in one go and lists them weakest first, lowest score, then most missed. A file with \"possible\" has possible weak spots, which its score does not count, so it is not finished, also with a score of 100: \"worst_possible\" names the tests to repair first. Give \"paths\", files and folders relative to the folder the server runs in. A folder gives its source files, not the tests, packages, environments, hidden folders, what chaos.toml excludes or what git ignores. With \"diffBase\" only the files and lines changed since that commit, below \"paths\" or else the folder the server runs in. Each file gets the same audit as the audit tool, one after another, and its own run, so verify and ignore work for each row. \"timeLimit\" is for the whole triage, and each file gets an equal share of what is left. The first Rust file of a workspace gets more, for the build. With more files than \"maxFiles\", those with the most mutants are audited and the others are named. A file that cannot be audited is told with its reason, and the others go on. When the time is up or the call is cancelled, the files not reached are named and the result is partial.";

/// How far the work is, for whoever has asked for it.
type OnProgress<P> = Box<dyn Fn(P) + Send + Sync>;

/// The shortest time between two progress messages. An audit can finish a mutant every few
/// milliseconds, and a client should not have to keep up with that.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("cannot set up stdin and stdout for MCP: {0}")]
    Stdio(io::Error),
    #[error("cannot listen for Ctrl-C and SIGTERM: {0}")]
    Signals(io::Error),
    #[error("the MCP connection did not start: {0}")]
    Start(String),
}

const CHECK_DESCRIPTION: &str = "Use this when an audit is refused because a language is off, or before the first audit on a machine: it tells which languages this machine can run, Python with the first python3 on the path, TypeScript or JavaScript with Node, PHP with php, and Rust with cargo, each with its version and path, or why it is off and what to install or change. Chaos supports Python 3.11 to 3.15, Node 22 or newer, PHP 8.3 to 8.6 and Rust 1.94 or newer. The machine is checked when the server starts, so restart the server after installing one. With \"folder\" it also tells what an audit of a file in that folder would use: pytest and its interpreter, vitest or jest and its Node, PHPUnit and its PHP, or cargo and its Rust, or why an audit there cannot run. That asks the project's interpreter for its versions and runs no tests.";

/// What a client may send to the `check` tool.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CheckInput {
    /// A folder, absolute or relative to the folder the server runs in, to also tell what an
    /// audit there would use.
    folder: Option<String>,
}

/// What a client may send to the `audit` tool.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AuditInput {
    /// The Python, TypeScript, JavaScript, PHP or Rust file to audit, absolute or relative to the folder the server runs in.
    file: String,
    /// Only change the code on these lines. Both numbers start at 1, and `end` is not before `start`.
    lines: Option<Lines>,
    /// Only change the code on the lines that changed since this commit, such as "main" or a
    /// hash, with changes that are not committed yet. Compared with where HEAD left the line of
    /// that commit. A file that git does not track counts whole. With "lines", only those of its
    /// lines.
    diff_base: Option<String>,
    /// Also change string literals. Off unless chaos.toml turns it on, because many of those
    /// changes say little about the tests.
    strings: Option<bool>,
    /// Show at most this many places with survivors. One place can have several changes. For Rust
    /// also at most this many patterns with values that no test uses.
    max_survivors: Option<usize>,
    /// Stop after this many seconds, 1 to 86400, for the whole audit. It starts when the
    /// audit starts, not while the call waits for an audit that is already running. Without
    /// it, what chaos.toml says, else 900.
    time_limit: Option<u64>,
    /// Test every change again. Without it, a result that an earlier audit of the same code,
    /// tests, settings and installed packages measured is used again, and the result says so.
    fresh: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Lines {
    start: u32,
    end: u32,
}

impl AuditInput {
    fn request(self) -> Result<AuditRequest, String> {
        let lines = self
            .lines
            .map(|lines| line_range(lines.start, lines.end))
            .transpose()?;
        let time_limit = self.time_limit.map(time_limit).transpose()?;
        Ok(AuditRequest {
            file: self.file.into(),
            lines,
            diff_base: self.diff_base,
            strings: self.strings,
            max_survivors: self.max_survivors,
            time_limit,
            fresh: self.fresh.unwrap_or(false),
        })
    }
}

/// What a client may send to the `verify` tool.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct VerifyInput {
    /// The id of the run to check again: `run` in the result of `audit`.
    #[schemars(with = "String")]
    run_id: RunId,
    /// Stop after this many seconds, 1 to 86400, for the whole check. It starts when the check
    /// starts, not while the call waits for another one. Without it, what chaos.toml says, else
    /// 900.
    time_limit: Option<u64>,
}

impl VerifyInput {
    fn limited(self) -> Result<(RunId, Option<Duration>), String> {
        let limit = self.time_limit.map(time_limit).transpose()?;
        Ok((self.run_id, limit))
    }
}

/// What a client may send to the `ignore` tool.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct IgnoreInput {
    /// The id of the run: `run` in the result of `audit`.
    #[schemars(with = "String")]
    run_id: RunId,
    /// The numbers of the changes in that run, as `numbers` and `number` in its result give them.
    mutants: Vec<u32>,
    /// Why no test needs to notice these changes: one line of at most 500 characters. Either this
    /// or `remove`.
    reason: Option<String>,
    /// True brings the changes back, so that they are tested again. Either this or `reason`.
    remove: Option<bool>,
}

/// What a client may send to the `triage` tool.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TriageInput {
    /// Files and folders to audit, absolute or relative to the folder the server runs in. A
    /// folder gives its source files. Either this or `diffBase`, or both.
    paths: Option<Vec<String>>,
    /// Only the files and lines that changed since this commit, such as "main" or a hash, with
    /// changes that are not committed yet. Without `paths`, below the folder the server runs in.
    diff_base: Option<String>,
    /// Audit at most this many files, those with the most mutants. 25 without it.
    max_files: Option<usize>,
    /// Stop after this many seconds, 1 to 86400, for the whole triage. 3600 without it.
    time_limit: Option<u64>,
    /// Also change string literals. Off unless chaos.toml turns it on.
    strings: Option<bool>,
    /// Test every change again, as for `audit`.
    fresh: Option<bool>,
}

impl TriageInput {
    fn request(self) -> Result<TriageRequest, String> {
        let max_files = (self.max_files.map(max_files).transpose())
            .map_err(|error| format!("`maxFiles`: {error}"))?;
        let time_limit = self.time_limit.map(time_limit).transpose()?;
        if self.paths.is_none() && self.diff_base.is_none() {
            return Err("give `paths`, `diffBase` or both".to_string());
        }
        Ok(TriageRequest {
            paths: self
                .paths
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect(),
            diff_base: self.diff_base,
            max_files: max_files.unwrap_or(MAX_FILES),
            time_limit: time_limit.unwrap_or(TIME_LIMIT),
            strings: self.strings,
            fresh: self.fresh.unwrap_or(false),
        })
    }
}

/// A run, the numbers of its changes, and the reason, which is `None` to bring them back.
type Ignoring = (RunId, Vec<u32>, Option<String>);

impl IgnoreInput {
    fn wanted(self) -> Result<Ignoring, String> {
        if self.mutants.is_empty() {
            return Err("`mutants` needs the number of at least one change".to_string());
        }
        let reason = match (self.reason, self.remove) {
            (Some(reason), None) => Some(reason),
            (None, Some(true)) => None,
            (None, Some(false)) => {
                return Err(
                    "`remove` can only be true. Give `reason` to ignore the changes.".to_string(),
                );
            }
            (Some(_), Some(_)) => {
                return Err("give either `reason` or `remove`, not both".to_string());
            }
            (None, None) => {
                return Err(
                    "give `reason` to ignore the changes, or `remove`: true to bring them back"
                        .to_string(),
                );
            }
        };
        Ok((self.run_id, self.mutants, reason))
    }
}

#[derive(Clone)]
struct Chaos {
    user: Arc<UserSettings>,
    /// Held for the whole of an audit, so calls run one after the other, in the order they
    /// came in.
    turn: Arc<Mutex<()>>,
    /// Cancelled when the server is going down.
    shutdown: CancellationToken,
}

impl ServerHandler for Chaos {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("chaos", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let tool = |name, description| {
            Tool::new::<&str, &str, _>(name, description, Arc::new(serde_json::Map::new()))
        };
        let audit = tool(AUDIT, AUDIT_DESCRIPTION)
            .with_input_schema::<AuditInput>()
            .with_output_schema::<Report>();
        let verify = tool(VERIFY, VERIFY_DESCRIPTION)
            .with_input_schema::<VerifyInput>()
            .with_output_schema::<VerifyReport>();
        let ignore = tool(IGNORE, IGNORE_DESCRIPTION)
            .with_input_schema::<IgnoreInput>()
            .with_output_schema::<IgnoreReport>();
        let triage = tool(TRIAGE, TRIAGE_DESCRIPTION)
            .with_input_schema::<TriageInput>()
            .with_output_schema::<TriageReport>();
        let check = tool(CHECK, CHECK_DESCRIPTION)
            .with_input_schema::<CheckInput>()
            .with_output_schema::<CheckReport>();
        let mut tools = vec![audit, verify, ignore, triage, check];
        for tool in &mut tools {
            let schemas = [Some(&mut tool.input_schema), tool.output_schema.as_mut()];
            for schema in schemas.into_iter().flatten() {
                let fields = std::mem::take(Arc::make_mut(schema));
                if let serde_json::Value::Object(fields) = in_order(fields.into()) {
                    *schema = Arc::new(fields);
                }
            }
        }
        Ok(ListToolsResult {
            tools,
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let arguments = in_order(request.arguments.unwrap_or_default().into());
        let result = match request.name.as_ref() {
            AUDIT => {
                let input = parse_input::<AuditInput>(arguments, &[("file", "x".into())]);
                match input.and_then(AuditInput::request) {
                    Ok(request) => {
                        let work = async move |user: Arc<UserSettings>, stop, progress| {
                            audit(request, &user, stop, progress).await
                        };
                        self.run::<Progress, _, _>(context, work).await
                    }
                    Err(message) => failure(message),
                }
            }
            VERIFY => {
                let input = parse_input::<VerifyInput>(arguments, &[("runId", "000000".into())]);
                match input.and_then(VerifyInput::limited) {
                    Ok((run, limit)) => {
                        let work = async move |user: Arc<UserSettings>, stop, progress| {
                            verify(&run, limit, &user, stop, progress).await
                        };
                        self.run::<Progress, _, _>(context, work).await
                    }
                    Err(message) => failure(message),
                }
            }
            IGNORE => {
                let required = [("runId", "000000".into()), ("mutants", vec![1].into())];
                let input = parse_input::<IgnoreInput>(arguments, &required);
                match input.and_then(IgnoreInput::wanted) {
                    Ok((run, numbers, reason)) => {
                        // In the turn of an audit, so no audit reads the file while it is written.
                        let work = async move |user: Arc<UserSettings>, _, _| {
                            blocking(move || ignore(&run, &numbers, reason.as_deref(), &user))
                                .await?
                        };
                        self.run::<Progress, _, _>(context, work).await
                    }
                    Err(message) => failure(message),
                }
            }
            TRIAGE => {
                let input = parse_input::<TriageInput>(arguments, &[]);
                match input.and_then(TriageInput::request) {
                    Ok(request) => {
                        let work = async move |user: Arc<UserSettings>, stop, progress| {
                            triage(request, &user, stop, progress).await
                        };
                        self.run(context, work).await
                    }
                    Err(message) => failure(message),
                }
            }
            CHECK => match parse_input::<CheckInput>(arguments, &[]) {
                // Not in the turn of an audit: it changes nothing and tests nothing.
                Ok(input) => {
                    let user = Arc::clone(&self.user);
                    let folder = input.folder.map(PathBuf::from);
                    let found = blocking(move || report(folder.as_deref(), &user)).await;
                    match found {
                        Ok(Ok(report)) => checked(&report),
                        Ok(Err(message)) => failure(message),
                        Err(error) => failure(error.to_string()),
                    }
                }
                Err(message) => failure(message),
            },
            name => {
                return Err(McpError::invalid_params(
                    format!("there is no tool `{name}`"),
                    None,
                ));
            }
        };
        Ok(result.into())
    }
}

impl Chaos {
    /// Does `work` in its turn, sends its progress, stops it when the call is cancelled, and
    /// answers with what came out. Every tool that tests mutants goes through here.
    async fn run<P, R, F>(
        &self,
        context: RequestContext<RoleServer>,
        work: impl FnOnce(Arc<UserSettings>, CancellationToken, OnProgress<P>) -> F + Send + 'static,
    ) -> CallToolResult
    where
        P: ProgressText,
        R: Shown + Send + 'static,
        F: Future<Output = Result<R, AuditError>> + Send,
    {
        // A call that is cancelled while it waits never starts. Cancelling comes first when
        // both are ready.
        let turn = tokio::select! {
            biased;
            () = context.ct.cancelled() => return failure(cancelled()),
            () = self.shutdown.cancelled() => return failure(cancelled()),
            turn = Arc::clone(&self.turn).lock_owned() => turn,
        };
        if context.ct.is_cancelled() || self.shutdown.is_cancelled() {
            return failure(cancelled());
        }

        // The audit takes its start time itself, so the time limit counts from here.
        let stop = self.shutdown.child_token();
        // Stops the audit if this call is dropped without an answer.
        let _stop_on_drop = stop.clone().drop_guard();
        let (on_progress, forwarder) = match context.meta.get_progress_token() {
            Some(token) => {
                let (on_progress, forwarder) = forward_progress(context.peer.clone(), token);
                (Some(on_progress), Some(forwarder))
            }
            None => (None, None),
        };
        // Its own task: a panic in the audit ends only that task, and this call can still
        // answer. The turn is released when that task ends, not when this call does.
        let mut task = run_owning_turn(turn, {
            let (user, stop) = (Arc::clone(&self.user), stop.clone());
            async move {
                let on_progress = move |progress| {
                    #[cfg(debug_assertions)]
                    panic_once_for_tests();
                    if let Some(on_progress) = &on_progress {
                        on_progress(progress);
                    }
                };
                work(user, stop, Box::new(on_progress)).await
            }
        });
        let result = loop {
            tokio::select! {
                result = &mut task => break result,
                // The audit stops the tests and deletes its copy, and only then returns.
                () = context.ct.cancelled(), if !stop.is_cancelled() => stop.cancel(),
            }
        };
        // The last value goes out before the answer, and nothing after it.
        if let Some(forwarder) = forwarder {
            forwarder.finish().await;
        }
        match result {
            Ok(Ok(report)) => match serde_json::to_value(&report).map(in_order) {
                Ok(data) => {
                    let content = vec![ContentBlock::text(report.text())];
                    // Part of the work with an error: the result has both.
                    let mut result = match report.error() {
                        Some(_) => CallToolResult::error(content),
                        None => CallToolResult::success(content),
                    };
                    result.structured_content = Some(data);
                    result
                }
                Err(error) => failure(format!("cannot write the report: {error}")),
            },
            Ok(Err(error)) => failure(error.to_string()),
            Err(error) => failure(format!(
                "the audit stopped unexpectedly: {}",
                panic_message(error)
            )),
        }
    }
}

/// Runs `work` in a task that owns the turn. The turn is freed when the work has ended,
/// also by a panic, and not when the caller stops waiting for it: a dropped call leaves the
/// audit still ending its tests and deleting its copy, and no other audit, and not the
/// shutdown, may go on before that is done.
fn run_owning_turn<T: Send + 'static>(
    turn: tokio::sync::OwnedMutexGuard<()>,
    work: impl std::future::Future<Output = T> + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    tokio::spawn(async move {
        let _turn = turn;
        work.await
    })
}

pub(crate) fn panic_message(error: tokio::task::JoinError) -> String {
    if !error.is_panic() {
        return error.to_string();
    }
    let payload = error.into_panic();
    payload
        .downcast_ref::<&str>()
        .map(ToString::to_string)
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic".to_string())
}

/// Lets a test make the first audit panic. It is compiled into debug builds only, so a
/// release binary has no way to be made to panic from outside.
#[cfg(debug_assertions)]
fn panic_once_for_tests() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SPENT: AtomicBool = AtomicBool::new(false);
    if std::env::var_os("CHAOS_TEST_PANIC_ONCE").is_some() && !SPENT.swap(true, Ordering::SeqCst) {
        panic!("panic asked for by a test");
    }
}

/// Reads the input. A wrong value is reported with the name of its field, which serde does
/// not do for a value of the wrong type. `required` are the fields that have to be there, each
/// with a value that is valid.
fn parse_input<T: DeserializeOwned>(
    arguments: serde_json::Value,
    required: &[(&str, serde_json::Value)],
) -> Result<T, String> {
    let error = match serde_json::from_value::<T>(arguments.clone()) {
        Ok(input) => return Ok(input),
        Err(error) => error,
    };
    if let Some(fields) = arguments.as_object() {
        for (name, value) in fields {
            // Alone with the required ones, so that only this field can be the problem.
            let valid = required
                .iter()
                .map(|(name, valid)| (name.to_string(), valid.clone()));
            let mut alone = serde_json::Map::from_iter(valid);
            alone.insert(name.clone(), value.clone());
            if let Err(culprit) = serde_json::from_value::<T>(alone.into()) {
                let culprit = culprit.to_string();
                return Err(if culprit.contains(&format!("`{name}`")) {
                    culprit
                } else {
                    format!("`{name}`: {culprit}")
                });
            }
        }
    }
    Err(error.to_string())
}

fn cancelled() -> String {
    "The audit was cancelled".to_string()
}

/// The answer of the `check` tool, as text and as data.
fn checked(report: &CheckReport) -> CallToolResult {
    match serde_json::to_value(report).map(in_order) {
        Ok(data) => {
            let mut result = CallToolResult::success(vec![ContentBlock::text(report.text())]);
            result.structured_content = Some(data);
            result
        }
        Err(error) => failure(format!("cannot write the result: {error}")),
    }
}

/// A tool error: the message as the client shows it, and nothing around it.
fn failure(message: String) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message)])
}

/// Whether `progress` is worth a message: its value must be higher than the last one sent, as
/// MCP asks.
fn is_news(last: Option<usize>, progress: &impl ProgressText) -> bool {
    progress.total() > 0 && last.is_none_or(|last| progress.value() > last)
}

/// Sends the latest progress to the client, at most once per `PROGRESS_INTERVAL`. The audit
/// only stores a value, so a slow client cannot hold it up.
fn forward_progress<P: ProgressText>(
    peer: Peer<RoleServer>,
    token: ProgressToken,
) -> (impl Fn(P), Forwarder) {
    let (sender, mut latest) = watch::channel(None::<P>);
    let done = CancellationToken::new();
    let handle = tokio::spawn({
        let done = done.clone();
        async move {
            let mut last_sent = None;
            let mut send = async |latest: &watch::Receiver<Option<P>>| {
                let Some(progress) = *latest.borrow() else {
                    return;
                };
                if is_news(last_sent, &progress) {
                    last_sent = Some(progress.value());
                    let notice =
                        ProgressNotificationParam::new(token.clone(), progress.value() as f64)
                            .with_total(progress.limit() as f64)
                            .with_message(progress.text());
                    // A client that stopped listening is the connection's business.
                    let _ = peer.notify_progress(notice).await;
                }
            };
            loop {
                tokio::select! {
                    changed = latest.changed() => if changed.is_err() { break },
                    () = done.cancelled() => break,
                }
                send(&latest).await;
                tokio::select! {
                    () = tokio::time::sleep(PROGRESS_INTERVAL) => {}
                    () = done.cancelled() => break,
                }
            }
            // What came in during the pause, or last of all.
            send(&latest).await;
        }
    });
    (
        move |progress| {
            sender.send_replace(Some(progress));
        },
        Forwarder { done, handle },
    )
}

struct Forwarder {
    done: CancellationToken,
    handle: tokio::task::JoinHandle<()>,
}

impl Forwarder {
    /// Sends the last value and ends, so that nothing is sent after this returns.
    async fn finish(self) {
        self.done.cancel();
        let _ = self.handle.await;
    }
}

/// Moves stdout to a descriptor of its own, and points descriptor 1 at stderr.
fn take_stdout() -> io::Result<tokio::fs::File> {
    // SAFETY: plain descriptor calls. The new descriptor is not inherited by processes that
    // the audit starts, and is owned by the `File` made from it.
    unsafe {
        let own = libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3);
        if own < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = std::fs::File::from_raw_fd(own);
        if libc::dup2(2, 1) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(tokio::fs::File::from_std(file))
    }
}

/// stdin, which says when the client has closed it. rmcp first lets the calls that are running
/// finish, for up to 5 seconds, and only then ends the connection. An audit would go on for all
/// of that time, for a client that is no longer there.
struct Input {
    stdin: tokio::io::Stdin,
    closed: CancellationToken,
}

impl AsyncRead for Input {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let (wanted, before) = (buf.remaining() > 0, buf.filled().len());
        let poll = Pin::new(&mut self.stdin).poll_read(context, buf);
        // Nothing read into room for something is the end of the input.
        let ended = match &poll {
            Poll::Ready(Ok(())) => wanted && buf.filled().len() == before,
            Poll::Ready(Err(_)) => true,
            Poll::Pending => false,
        };
        if ended {
            self.closed.cancel();
        }
        poll
    }
}

struct Signals {
    interrupt: Signal,
    terminate: Signal,
    hangup: Signal,
}

impl Signals {
    async fn next(&mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
            _ = self.hangup.recv() => {}
        }
    }
}

/// Serves until the client closes stdin, or SIGINT, SIGTERM or SIGHUP arrives. Whatever audit is
/// running is stopped first, so no test process and no copy of a project stays behind.
pub async fn serve(user: UserSettings) -> Result<(), ServeError> {
    let output = take_stdout().map_err(ServeError::Stdio)?;
    // The check ran once at the start, and every audit of this server goes by it.
    for line in user.host.text().lines() {
        say(line);
    }
    let mut signals = Signals {
        interrupt: signal(SignalKind::interrupt()).map_err(ServeError::Signals)?,
        terminate: signal(SignalKind::terminate()).map_err(ServeError::Signals)?,
        hangup: signal(SignalKind::hangup()).map_err(ServeError::Signals)?,
    };
    let chaos = Chaos {
        user: Arc::new(user),
        turn: Arc::new(Mutex::new(())),
        shutdown: CancellationToken::new(),
    };
    let (turn, shutdown) = (Arc::clone(&chaos.turn), chaos.shutdown.clone());
    let input = Input {
        stdin: tokio::io::stdin(),
        closed: CancellationToken::new(),
    };
    let client_gone = input.closed.clone();
    // The signals count from the start, also while the client has not said hello yet.
    let running = tokio::select! {
        running = chaos.serve((input, output)) => {
            running.map_err(|error| ServeError::Start(error.to_string()))?
        }
        () = signals.next() => return Ok(()),
    };
    let closing = running.cancellation_token();
    let waiting = running.waiting();
    tokio::pin!(waiting);

    // A client that is gone stops every call at once: each stops its tests, deletes its copy
    // and frees the turn.
    let client_left = tokio::select! {
        _ = &mut waiting => true,
        () = client_gone.cancelled() => true,
        () = signals.next() => false,
    };
    shutdown.cancel();
    closing.cancel();
    // The handlers are not part of the connection, so wait for the audit itself: it holds
    // the turn until the tests are stopped and the copy is deleted.
    let cleanup = async {
        if !client_left {
            let _ = (&mut waiting).await;
        }
        drop(turn.lock().await);
    };
    tokio::pin!(cleanup);
    loop {
        tokio::select! {
            () = &mut cleanup => return Ok(()),
            () = signals.next() => say("still cleaning up, please wait"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn progress_is_sent_when_its_value_grows() {
        use crate::triage::TriageProgress;
        let first = TriageProgress {
            file: 1,
            files: 2,
            done: 3,
            total: 5,
        };
        // The next file starts with the same number done, and still a higher value.
        let next = TriageProgress { file: 2, ..first };
        assert!(is_news(None, &first));
        assert!(!is_news(Some(first.value()), &first));
        assert!(next.value() > first.value());
        assert!(is_news(Some(first.value()), &next));
        assert!(!is_news(Some(next.value()), &first));
        assert!(!is_news(None, &TriageProgress { total: 0, ..first }));
        // An audit counts its mutants.
        let audit = Progress { done: 4, total: 9 };
        assert_eq!((audit.value(), audit.limit()), (4, 9));
    }

    #[tokio::test]
    async fn the_turn_stays_taken_until_the_work_has_ended() {
        let turn = Arc::new(Mutex::new(()));
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let work = run_owning_turn(Arc::clone(&turn).lock_owned().await, async move {
            let _ = finished.await;
        });
        // The call goes away, as when its handler is dropped.
        drop(work);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(turn.try_lock().is_err(), "the turn was free during cleanup");
        finish.send(()).unwrap();
        let _free = tokio::time::timeout(Duration::from_secs(5), turn.lock())
            .await
            .expect("the turn was never freed");
    }

    #[tokio::test]
    async fn a_panic_frees_the_turn() {
        let turn = Arc::new(Mutex::new(()));
        let work = run_owning_turn(Arc::clone(&turn).lock_owned().await, async {
            panic!("on purpose");
        });
        assert!(work.await.unwrap_err().is_panic());
        assert!(turn.try_lock().is_ok());
    }
}
