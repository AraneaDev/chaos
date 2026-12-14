//! `chaos mcp`: the audit as an MCP tool over stdin and stdout.
//!
//! stdout belongs to the protocol. At the start it is moved to a private descriptor and
//! descriptor 1 is pointed at stderr, so a stray `println!`, a library or a process that
//! inherits it can never put a line in the middle of the conversation.

use crate::audit::{AuditRequest, audit, line_range, time_limit};
use crate::config::UserSettings;
use crate::report::Report;
use crate::schedule::Progress;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ProgressNotificationParam, ProgressToken,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, Peer, RoleServer, ServerHandler, ServiceExt};
use schemars::JsonSchema;
use serde::Deserialize;
use std::io;
use std::os::fd::FromRawFd;
use std::sync::Arc;
use std::time::Duration;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

const TOOL_NAME: &str = "audit";
const TOOL_DESCRIPTION: &str = "Find changes to one source file that its tests do not notice. Start with only \"file\". Runs the project's tests in a copy, so it can take minutes.";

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

/// What a client may send to the `audit` tool.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AuditInput {
    /// The Python file to audit, absolute or relative to the folder the server runs in.
    file: String,
    /// Only change these lines. Both numbers start at 1, and `end` is not before `start`.
    lines: Option<Lines>,
    /// Also change string literals. Off unless chaos.toml turns it on.
    strings: Option<bool>,
    /// Show at most this many survivors.
    max_survivors: Option<usize>,
    /// Stop after this many seconds, 1 to 86400, for the whole audit. It starts when the
    /// audit starts, not while the call waits for an audit that is already running.
    time_limit: Option<u64>,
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
            strings: self.strings,
            max_survivors: self.max_survivors,
            time_limit,
        })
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
        let tool = Tool::new(
            TOOL_NAME,
            TOOL_DESCRIPTION,
            Arc::new(serde_json::Map::new()),
        )
        .with_input_schema::<AuditInput>()
        .with_output_schema::<Report>();
        Ok(ListToolsResult {
            tools: vec![tool],
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        if request.name != TOOL_NAME {
            return Err(McpError::invalid_params(
                format!("there is no tool `{}`", request.name),
                None,
            ));
        }
        Ok(self.audit(request, context).await.into())
    }
}

impl Chaos {
    async fn audit(
        &self,
        request: CallToolParams,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        let arguments = serde_json::Value::Object(request.arguments.unwrap_or_default());
        let request = parse_input(arguments).and_then(AuditInput::request);
        let request = match request {
            Ok(request) => request,
            Err(message) => return failure(message),
        };

        // A call that is cancelled while it waits never starts. Cancelling comes first when
        // both are ready.
        let _turn = tokio::select! {
            biased;
            () = context.ct.cancelled() => return failure(cancelled()),
            () = self.shutdown.cancelled() => return failure(cancelled()),
            turn = self.turn.lock() => turn,
        };
        if context.ct.is_cancelled() || self.shutdown.is_cancelled() {
            return failure(cancelled());
        }

        // The audit takes its start time itself, so the time limit counts from here.
        let stop = self.shutdown.child_token();
        let (on_progress, forwarder) = match context.meta.get_progress_token() {
            Some(token) => {
                let (on_progress, forwarder) = forward_progress(context.peer.clone(), token);
                (Some(on_progress), Some(forwarder))
            }
            None => (None, None),
        };
        let running = audit(request, &self.user, stop.clone(), |progress| {
            if let Some(on_progress) = &on_progress {
                on_progress(progress);
            }
        });
        tokio::pin!(running);
        let result = loop {
            tokio::select! {
                result = &mut running => break result,
                // The audit stops the tests and deletes its copy, and only then returns.
                () = context.ct.cancelled(), if !stop.is_cancelled() => stop.cancel(),
            }
        };
        // No progress after the answer is on its way.
        if let Some(forwarder) = forwarder {
            forwarder.abort();
        }
        match result {
            Ok(report) => match serde_json::to_value(&report) {
                Ok(data) => {
                    let mut result =
                        CallToolResult::success(vec![ContentBlock::text(report.text())]);
                    result.structured_content = Some(data);
                    result
                }
                Err(error) => failure(format!("cannot write the report: {error}")),
            },
            Err(error) => failure(error.to_string()),
        }
    }
}

/// Reads the input. A wrong value is reported with the name of its field, which serde does
/// not do for a value of the wrong type.
fn parse_input(arguments: serde_json::Value) -> Result<AuditInput, String> {
    let error = match serde_json::from_value::<AuditInput>(arguments.clone()) {
        Ok(input) => return Ok(input),
        Err(error) => error,
    };
    if let Some(fields) = arguments.as_object() {
        for (name, value) in fields {
            // Alone, with a valid `file`, so that only this field can be the problem.
            let mut alone = serde_json::Map::from_iter([("file".to_string(), "x".into())]);
            alone.insert(name.clone(), value.clone());
            if let Err(culprit) = serde_json::from_value::<AuditInput>(alone.into()) {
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

type CallToolParams = CallToolRequestParams;

fn cancelled() -> String {
    "The audit was cancelled".to_string()
}

/// A tool error: the message as the client shows it, and nothing around it.
fn failure(message: String) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message)])
}

/// Sends the latest progress to the client, at most once per `PROGRESS_INTERVAL`. The audit
/// only stores a value, so a slow client cannot hold it up.
fn forward_progress(
    peer: Peer<RoleServer>,
    token: ProgressToken,
) -> (impl Fn(Progress), tokio::task::JoinHandle<()>) {
    let (sender, mut latest) = watch::channel(None::<Progress>);
    let forwarder = tokio::spawn(async move {
        let mut last_sent = None;
        while latest.changed().await.is_ok() {
            let Some(progress) = *latest.borrow_and_update() else {
                continue;
            };
            if progress.total > 0 && last_sent != Some(progress.done) {
                last_sent = Some(progress.done);
                let notice = ProgressNotificationParam::new(token.clone(), progress.done as f64)
                    .with_total(progress.total as f64)
                    .with_message(format!(
                        "{} of {} mutants done",
                        progress.done, progress.total
                    ));
                // A client that stopped listening is the connection's business.
                let _ = peer.notify_progress(notice).await;
            }
            tokio::time::sleep(PROGRESS_INTERVAL).await;
        }
    });
    (
        move |progress| {
            sender.send_replace(Some(progress));
        },
        forwarder,
    )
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

struct Signals {
    interrupt: Signal,
    terminate: Signal,
}

impl Signals {
    async fn next(&mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
        }
    }
}

/// Serves until the client closes stdin, or SIGINT or SIGTERM arrives. Whatever audit is
/// running is stopped first, so no test process and no copy of a project stays behind.
pub async fn serve(user: UserSettings) -> Result<(), ServeError> {
    let output = take_stdout().map_err(ServeError::Stdio)?;
    let mut signals = Signals {
        interrupt: signal(SignalKind::interrupt()).map_err(ServeError::Signals)?,
        terminate: signal(SignalKind::terminate()).map_err(ServeError::Signals)?,
    };
    let chaos = Chaos {
        user: Arc::new(user),
        turn: Arc::new(Mutex::new(())),
        shutdown: CancellationToken::new(),
    };
    let (turn, shutdown) = (Arc::clone(&chaos.turn), chaos.shutdown.clone());
    let running = chaos
        .serve((tokio::io::stdin(), output))
        .await
        .map_err(|error| ServeError::Start(error.to_string()))?;
    let closing = running.cancellation_token();
    let waiting = running.waiting();
    tokio::pin!(waiting);

    let client_left = tokio::select! {
        _ = &mut waiting => true,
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
            () = signals.next() => eprintln!("chaos: still cleaning up, please wait"),
        }
    }
}
