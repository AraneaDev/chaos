//! Starts the real `chaos mcp` as a child process and talks to it with rmcp's client.

mod common;

use common::project::{PRICE_TESTS, Project};
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, ClientRequest, ProgressNotificationParam, ServerResult,
};
use rmcp::service::{NotificationContext, PeerRequestOptions, RunningService};
use rmcp::transport::TokioChildProcess;
use rmcp::{ClientHandler, RoleClient, ServiceExt};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TOOL_DESCRIPTION: &str = "Find changes to one source file that its tests do not notice. Start with only \"file\". Runs the project's tests in a copy, so it can take minutes.";

#[derive(Clone, Default)]
struct Notices(Arc<Mutex<Vec<ProgressNotificationParam>>>);

impl ClientHandler for Notices {
    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.0.lock().unwrap().push(params);
    }
}

struct Server {
    client: RunningService<RoleClient, Notices>,
    notices: Notices,
    pid: u32,
}

impl Server {
    async fn start(project: &Project) -> Server {
        let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
        command.arg("mcp");
        project.env(&mut command);
        let transport = TokioChildProcess::new(tokio::process::Command::from(command)).unwrap();
        let pid = transport.id().unwrap();
        let notices = Notices::default();
        let client = notices.clone().serve(transport).await.unwrap();
        Server {
            client,
            notices,
            pid,
        }
    }
}

fn arguments(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn audit_call(arguments_value: Value) -> CallToolRequestParams {
    CallToolRequestParams::new("audit").with_arguments(arguments(arguments_value))
}

/// The result as plain JSON, so a test reads it the way a client does.
async fn call(server: &Server, arguments_value: Value) -> Value {
    let result = server
        .client
        .call_tool(audit_call(arguments_value))
        .await
        .unwrap();
    serde_json::to_value(result).unwrap()
}

fn text_of(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

/// A project whose last test runs long, so an audit can be stopped in the middle.
fn slow_project() -> Project {
    let project = Project::priced();
    project.write(
        "tests/test_price.py",
        &format!("import time\n{PRICE_TESTS}\n\ndef test_slow():\n    time.sleep(30)\n"),
    );
    project
}

fn wait_for_sandbox(project: &Project) {
    let began = Instant::now();
    while project.sandboxes() == 0 {
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "no sandbox appeared"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // Let pytest start, so there is something to stop.
    std::thread::sleep(Duration::from_millis(1500));
}

/// Processes other than `except` that run inside the folder, which only a leftover of an
/// audit can do. The test itself runs elsewhere.
fn processes_in(base: &Path, except: u32) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(cwd) = std::fs::read_link(entry.path().join("cwd")) else {
            continue;
        };
        if pid != except && cwd.starts_with(base) {
            let command = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
            found.push(format!(
                "{pid} {}",
                String::from_utf8_lossy(&command).replace('\0', " ")
            ));
        }
    }
    found
}

fn wait_until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < limit, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lists_one_tool_with_its_schema() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let tools = server.client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    let tool = serde_json::to_value(&tools[0]).unwrap();
    assert_eq!(tool["name"], "audit");
    assert_eq!(tool["description"], TOOL_DESCRIPTION);
    let input = &tool["inputSchema"];
    assert_eq!(input["required"], json!(["file"]));
    assert_eq!(input["additionalProperties"], json!(false));
    let properties = input["properties"].as_object().unwrap();
    let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["file", "lines", "maxSurvivors", "strings", "timeLimit"]
    );
    assert!(tool["outputSchema"]["properties"]["survivors"].is_object());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_returns_text_and_structured_data() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let result = call(&server, json!({"file": "price.py", "maxSurvivors": 1})).await;
    assert_eq!(result["isError"], json!(false), "{result}");
    let text = text_of(&result);
    assert!(text.starts_with("price.py   score "), "{text}");
    assert!(text.contains("amount > 100  ->  amount >= 100"), "{text}");
    let data = &result["structuredContent"];
    assert_eq!(data["file"], "price.py");
    let number = |key: &str| data[key].as_u64().unwrap();
    assert!(
        text.contains(&format!("   score {}   ", number("score"))),
        "{text}"
    );
    assert!(
        text.contains(&format!("   {} mutants   ", number("mutants"))),
        "{text}"
    );
    assert_eq!(data["survivors"].as_array().unwrap().len(), 1);
    assert_eq!(number("survivors_hidden"), number("survived") - 1);
    assert_eq!(project.sandboxes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_input_is_refused() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let result = call(&server, json!({"file": "price.py", "diffBase": "main"})).await;
    assert_eq!(result["isError"], json!(true), "{result}");
    let text = text_of(&result);
    assert!(text.contains("diffBase"), "{text}");
    let result = call(
        &server,
        json!({"file": "price.py", "lines": {"start": 1, "end": 2, "step": 1}}),
    )
    .await;
    assert_eq!(result["isError"], json!(true), "{result}");
    assert!(text_of(&result).contains("step"), "{result}");
    assert_eq!(project.sandboxes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn values_out_of_range_are_refused_like_on_the_command_line() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let cases = [
        (
            json!({"file": "price.py", "lines": {"start": 0, "end": 3}}),
            "`0` is not a line number of 1 or more",
        ),
        (
            json!({"file": "price.py", "lines": {"start": 1, "end": 0}}),
            "`0` is not a line number of 1 or more",
        ),
        (
            json!({"file": "price.py", "lines": {"start": 9, "end": 2}}),
            "9 is after 2",
        ),
        (
            json!({"file": "price.py", "timeLimit": 0}),
            "the time limit must be between 1 and 86400 seconds",
        ),
        (
            json!({"file": "price.py", "timeLimit": 86401}),
            "the time limit must be between 1 and 86400 seconds",
        ),
        (json!({"file": "price.py", "strings": "yes"}), "strings"),
        (json!({"file": "price.py", "maxSurvivors": -1}), "invalid"),
        (json!({"lines": {"start": 1, "end": 2}}), "file"),
    ];
    for (input, expected) in cases {
        let result = call(&server, input.clone()).await;
        assert_eq!(result["isError"], json!(true), "{input}: {result}");
        let text = text_of(&result);
        assert!(text.contains(expected), "{input}: {text}");
    }
    assert_eq!(project.sandboxes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_outside_allowed_folders_is_a_tool_error() {
    let project = Project::priced();
    let other = tempfile::Builder::new()
        .prefix("o")
        .tempdir_in("/tmp")
        .unwrap();
    let outside = other.path().canonicalize().unwrap().join("x.py");
    std::fs::write(&outside, "def f():\n    return 1\n").unwrap();
    let server = Server::start(&project).await;
    let result = call(&server, json!({"file": outside.display().to_string()})).await;
    assert_eq!(result["isError"], json!(true), "{result}");
    let text = text_of(&result);
    assert!(
        text.contains("is not inside a folder Chaos may use"),
        "{text}"
    );
    // The message is the plain one: no wrapper text around it.
    assert!(text.starts_with(&outside.display().to_string()), "{text}");
    assert!(result.get("structuredContent").is_none(), "{result}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn progress_arrives() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let handle = server
        .client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(CallToolRequest::new(audit_call(
                json!({"file": "price.py"}),
            ))),
            PeerRequestOptions::no_options(),
        )
        .await
        .unwrap();
    let token = handle.progress_token.clone();
    let response = handle.await_response().await.unwrap();
    let ServerResult::CallToolResult(result) = response else {
        panic!("not a tool result");
    };
    assert_eq!(result.is_error, Some(false));
    let notices = server.notices.0.lock().unwrap();
    assert!(!notices.is_empty(), "no progress arrived");
    let mut last = -1.0;
    for notice in notices.iter() {
        assert_eq!(notice.progress_token, token);
        assert!(notice.progress >= last, "progress went back");
        last = notice.progress;
        assert!(notice.total.is_some_and(|t| t >= notice.progress));
    }
    // Far fewer than one per mutant is fine, but it must not be one per mutant on a big file.
    assert!(notices.len() <= 200, "{}", notices.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_stops_the_tests() {
    let project = slow_project();
    let server = Server::start(&project).await;
    let handle = server
        .client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(CallToolRequest::new(audit_call(
                json!({"file": "price.py"}),
            ))),
            PeerRequestOptions::no_options(),
        )
        .await
        .unwrap();
    wait_for_sandbox(&project);
    assert!(!processes_in(&project.base(), server.pid).is_empty());
    handle.cancel(Some("test".into())).await.unwrap();
    wait_until(
        "the tests were still running",
        Duration::from_secs(2),
        || processes_in(&project.base(), server.pid).is_empty(),
    );
    wait_until("the sandbox was left", Duration::from_secs(2), || {
        project.sandboxes() == 0
    });
    // The server still works.
    let result = call(
        &server,
        json!({"file": "price.py", "lines": {"start": 1, "end": 1}}),
    )
    .await;
    assert!(result["isError"].is_boolean());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_calls_run_in_turn() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let most = Arc::new(AtomicUsize::new(0));
    let watcher = {
        let (most, folder) = (
            Arc::clone(&most),
            project.base().join("cache/chaos/sandboxes"),
        );
        tokio::spawn(async move {
            loop {
                let count = std::fs::read_dir(&folder).map_or(0, Iterator::count);
                most.fetch_max(count, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
    };
    let (first, second) = tokio::join!(
        call(&server, json!({"file": "price.py"})),
        call(&server, json!({"file": "price.py", "strings": true}))
    );
    watcher.abort();
    for result in [&first, &second] {
        assert_eq!(result["isError"], json!(false), "{result}");
        // The time limit starts when an audit starts: waiting behind the other call must not
        // use it up.
        assert_eq!(result["structuredContent"]["partial"], json!(false));
    }
    assert_ne!(
        first["structuredContent"]["strings"],
        second["structuredContent"]["strings"]
    );
    // An audit makes one copy per worker, so more copies than the larger audit had workers
    // would mean that the two ran at the same time.
    let workers = |r: &Value| r["structuredContent"]["workers"].as_u64().unwrap() as usize;
    let seen = most.load(Ordering::Relaxed);
    assert!(
        seen <= workers(&first).max(workers(&second)),
        "{seen} copies at once"
    );
    assert_eq!(project.sandboxes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_call_that_is_cancelled_never_starts() {
    let project = slow_project();
    let server = Server::start(&project).await;
    let request = || {
        ClientRequest::CallToolRequest(CallToolRequest::new(audit_call(
            json!({"file": "price.py"}),
        )))
    };
    let running = server
        .client
        .send_cancellable_request(request(), PeerRequestOptions::no_options())
        .await
        .unwrap();
    wait_for_sandbox(&project);
    let waiting = server
        .client
        .send_cancellable_request(request(), PeerRequestOptions::no_options())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    waiting.cancel(Some("test".into())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    running.cancel(Some("test".into())).await.unwrap();
    wait_until("the sandbox was left", Duration::from_secs(5), || {
        project.sandboxes() == 0
    });
    // Had the second call started, it would have made a sandbox of its own by now.
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(project.sandboxes(), 0);
    assert!(processes_in(&project.base(), server.pid).is_empty());
}

#[derive(Clone, Copy, Debug)]
enum Stop {
    CloseStdin,
    Term,
    Int,
}

/// Talks to the server by hand, one JSON message per line, as any client does.
fn stop_server_during_audit(how: Stop) {
    let project = slow_project();
    let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
    command.arg("mcp");
    project.env(&mut command);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (lines_tx, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if lines_tx.send(line.unwrap()).is_err() {
                return;
            }
        }
    });
    let mut send = |message: Value| {
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    };
    send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "test", "version": "0"}}}),
    );
    let first = lines.recv_timeout(Duration::from_secs(20)).unwrap();
    assert!(first.contains("\"jsonrpc\""), "{first}");
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "audit", "arguments": {"file": "price.py"}}}));
    wait_for_sandbox(&project);
    assert!(!processes_in(&project.base(), child.id()).is_empty());
    match how {
        Stop::CloseStdin => drop(stdin),
        Stop::Term | Stop::Int => {
            let signal = if matches!(how, Stop::Term) {
                libc::SIGTERM
            } else {
                libc::SIGINT
            };
            // SAFETY: the pid is that of the child that was started above.
            unsafe { libc::kill(i32::try_from(child.id()).unwrap(), signal) };
            // Kept open: the server must end without its input closing.
            std::mem::forget(stdin);
        }
    }
    let began = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "{how:?}: the server did not exit"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "{how:?}: {status:?}");
    assert_eq!(project.sandboxes(), 0, "{how:?}");
    assert!(
        processes_in(&project.base(), child.id()).is_empty(),
        "{how:?}"
    );
    // Whatever else was printed, it was all MCP.
    for line in lines.try_iter() {
        let message: Value = serde_json::from_str(&line).expect(&line);
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
    }
}

#[test]
fn closing_stdin_stops_everything() {
    stop_server_during_audit(Stop::CloseStdin);
}

#[test]
fn sigterm_stops_everything() {
    stop_server_during_audit(Stop::Term);
}

#[test]
fn sigint_stops_everything() {
    stop_server_during_audit(Stop::Int);
}
