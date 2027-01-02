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

const TOOL_DESCRIPTION: &str = "Use this to find where the tests of one Python, TypeScript, JavaScript, PHP or Rust file are weak: it makes small changes to its code, such as `>` to `>=`, and reports the ones that no test notices. Start with only \"file\". Runs the project's own tests in a copy, with pytest 9, vitest 4 or 5, jest 30, PHPUnit 12 or 13, or cargo test, so it can take minutes. A Rust file starts with a build of the project and its dependencies, each time. What happens to each change: killed or timed out means the tests notice it. Survived means tests run that code and none of them notices. Not reached means no test runs that code. The score counts only these. A possible weak spot is a change that no test that works notices, while a test that Chaos left out, for example because it fails without any change, could. Those do not count in the score, so with any of them open the work is not finished, also with a score of 100: \"score_note\" says so, and \"possible_weak_spots\" names for each the tests to repair first. Not measured, not run and could not be switched say nothing about the tests, and each has its reason in the result. Changes set aside with the ignore tool are not tested and are counted as ignored. A change is left out when another one on the same line covers it, and the result says how many. Text in the code is left alone unless \"strings\" is true. A chaos.toml in the project root can choose the tests (tests), the runner and its config (runner, runner_config), the features of a Rust project (features), paths to leave out (exclude) and kinds of change to skip (mutations_off). Results of an earlier audit of the same code and tests are used again, and the result says how many; \"fresh\" tests everything again. When a change survived, was not reached or is a possible weak spot, the answer ends with the run to give to verify once you have added or repaired tests.";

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
        Server::start_with(project, &[]).await
    }

    async fn start_with(project: &Project, env: &[(&str, &str)]) -> Server {
        let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
        command.arg("mcp").envs(env.iter().copied());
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

/// Tests everything again unless the call says otherwise, so that no test reuses a result unless
/// that is what it tests.
fn audit_call(arguments_value: Value) -> CallToolRequestParams {
    let mut arguments = arguments(arguments_value);
    arguments.entry("fresh").or_insert(json!(true));
    CallToolRequestParams::new("audit").with_arguments(arguments)
}

fn verify_call(arguments_value: Value) -> CallToolRequestParams {
    CallToolRequestParams::new("verify").with_arguments(arguments(arguments_value))
}

/// The result as plain JSON, so a test reads it the way a client does.
async fn call(server: &Server, arguments_value: Value) -> Value {
    call_with(server, audit_call(arguments_value)).await
}

async fn call_with(server: &Server, request: CallToolRequestParams) -> Value {
    let result = server.client.call_tool(request).await.unwrap();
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

/// Makes the first start of the interpreter, which is the probe at the start of every audit,
/// take `seconds`. Later starts are not delayed. That holds an audit in its setup for as long
/// as a test needs, whatever the machine does.
fn delay_first_probe(project: &Project, seconds: u32) {
    use std::os::unix::fs::PermissionsExt;
    let base = project.base();
    let script = base.join("python-wrapper");
    let (flag, started) = (base.join("flag"), base.join("probe-started"));
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ ! -e '{flag}' ]; then : > '{flag}'; : > '{started}'; sleep {seconds}; fi\nexec '{python}' \"$@\"\n",
            flag = flag.display(),
            started = started.display(),
            python = common::python().display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    project.write(
        "chaos.toml",
        &format!(
            "python = {:?}\ntime_limit = 300\n",
            script.display().to_string()
        ),
    );
}

#[test]
fn the_time_limit_covers_the_setup() {
    let project = Project::priced();
    delay_first_probe(&project, 4);
    let output = project
        .chaos(&["audit", "price.py", "--time-limit", "2", "--json"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{err}");
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    // The probe alone took longer than the limit, so no mutant can have run.
    assert_eq!(json["partial"], true, "{json}");
    assert_eq!(json["stopped_at_time_limit"], true, "{json}");
    assert_eq!(json["killed"], 0, "{json}");
    assert_eq!(json["survived"], 0, "{json}");
    // The changes were not all looked at, so their keys could be wrong.
    assert!(json["run"].is_null(), "{json}");
    let note = json["notes"][0].as_str().unwrap();
    assert!(note.contains("not saved as a run"), "{note}");
    assert!(!project.base().join(".cache/chaos/runs").exists());
}

fn wait_for_probe(project: &Project) {
    let started = project.base().join("probe-started");
    wait_until("the audit never started", Duration::from_secs(60), || {
        started.exists()
    });
    std::thread::sleep(Duration::from_millis(200));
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
#[cfg(target_os = "macos")]
fn processes_in(base: &Path, except: u32) -> Vec<String> {
    let base = base.canonicalize().unwrap();
    let base = base.to_str().unwrap();
    let text = |program: &str, args: &[&str]| {
        let output = std::process::Command::new(program).args(args).output();
        String::from_utf8_lossy(&output.unwrap().stdout).into_owned()
    };
    // Lines with `p` and the id of a process, each with a line `n` and its folder after it.
    let folders = text("/usr/sbin/lsof", &["-w", "-d", "cwd", "-F", "pn"]);
    let (mut inside, mut pid) = (std::collections::BTreeSet::new(), 0);
    for line in folders.lines() {
        if let Some(id) = line.strip_prefix('p') {
            pid = id.parse().unwrap();
        } else if line
            .strip_prefix('n')
            .is_some_and(|it| it.starts_with(base))
        {
            inside.insert(pid);
        }
    }
    let all = text("/bin/ps", &["-A", "-ww", "-o", "pid=,command="]);
    let found = all.lines().filter_map(|line| {
        let (pid, command) = line.trim_start().split_once(' ')?;
        let pid: u32 = pid.parse().unwrap();
        let in_folder = inside.contains(&pid) || command.contains(base);
        (pid != except && in_folder).then(|| format!("{pid} {command}"))
    });
    found.collect()
}

/// As above.
#[cfg(not(target_os = "macos"))]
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
        // Also by command line: the interpreter probe does not run in the project.
        let command = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        let command = String::from_utf8_lossy(&command).replace('\0', " ");
        let in_folder = std::fs::read_link(entry.path().join("cwd"))
            .is_ok_and(|cwd| cwd.starts_with(base))
            || command.contains(&base.display().to_string());
        if pid != except && in_folder {
            found.push(format!("{pid} {command}"));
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

/// Whether the names in every object of a value are in the order of the alphabet.
fn is_in_order(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.keys().is_sorted() && fields.values().all(is_in_order),
        Value::Array(items) => items.iter().all(is_in_order),
        _ => true,
    }
}

/// Which crates are in the program decides whether `serde_json` keeps names in the order they
/// came in. What Chaos writes does not change with that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn names_in_schemas_and_data_are_in_order() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    for tool in server.client.list_all_tools().await.unwrap() {
        let tool = serde_json::to_value(&tool).unwrap();
        for schema in ["inputSchema", "outputSchema"] {
            assert!(
                is_in_order(&tool[schema]),
                "{}: {}",
                tool["name"],
                tool[schema]
            );
        }
    }
    let request = CallToolRequestParams::new("check").with_arguments(arguments(json!({})));
    let result = call_with(&server, request).await;
    assert!(is_in_order(&result["structuredContent"]), "{result}");
    let result = call(&server, json!({"file": "price.py"})).await;
    assert!(result["structuredContent"].is_object(), "{result}");
    assert!(is_in_order(&result["structuredContent"]), "{result}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lists_the_tools_with_their_schemas() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let tools = server.client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 5);
    // The first sentence of each says when to use it, so an agent can choose by that alone.
    for tool in &tools {
        let description = tool.description.as_deref().unwrap();
        assert!(description.starts_with("Use this "), "{description}");
    }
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
        [
            "diffBase",
            "file",
            "fresh",
            "lines",
            "maxSurvivors",
            "strings",
            "timeLimit"
        ]
    );
    assert!(tool["outputSchema"]["properties"]["survivors"].is_object());
    assert!(tool["outputSchema"]["properties"]["not_reached_mutants"].is_object());
    assert!(tool["outputSchema"]["properties"]["run"].is_object());
    for name in [
        "lines",
        "changed_lines",
        "diff_base",
        "reused",
        "reused_from",
    ] {
        assert!(
            tool["outputSchema"]["properties"][name].is_object(),
            "{name}"
        );
    }

    let tool = serde_json::to_value(&tools[1]).unwrap();
    assert_eq!(tool["name"], "verify");
    assert!(tool["description"].as_str().unwrap().contains("runId"));
    let input = &tool["inputSchema"];
    assert_eq!(input["required"], json!(["runId"]));
    assert_eq!(input["additionalProperties"], json!(false));
    let properties = input["properties"].as_object().unwrap();
    let names: Vec<&str> = properties.keys().map(String::as_str).collect();
    assert_eq!(names, ["runId", "timeLimit"]);
    let output = &tool["outputSchema"]["properties"];
    for name in [
        "now_caught",
        "still_missed",
        "gone",
        "unknown",
        "not_checked",
    ] {
        assert!(output[name].is_object(), "{name}: {tool}");
    }

    let tool = serde_json::to_value(&tools[2]).unwrap();
    assert_eq!(tool["name"], "ignore");
    let description = tool["description"].as_str().unwrap();
    assert!(description.contains(".chaos/ignored.json"), "{description}");
    let input = &tool["inputSchema"];
    assert_eq!(input["required"], json!(["runId", "mutants"]));
    assert_eq!(input["additionalProperties"], json!(false));
    let properties = input["properties"].as_object().unwrap();
    let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["mutants", "reason", "remove", "runId"]);
    let output = &tool["outputSchema"]["properties"];
    for name in ["file", "changes"] {
        assert!(output[name].is_object(), "{name}: {tool}");
    }

    let tool = serde_json::to_value(&tools[3]).unwrap();
    assert_eq!(tool["name"], "triage");
    let description = tool["description"].as_str().unwrap();
    assert!(description.contains("weakest first"), "{description}");
    let input = &tool["inputSchema"];
    assert_eq!(input["additionalProperties"], json!(false));
    let properties = input["properties"].as_object().unwrap();
    let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "diffBase",
            "fresh",
            "maxFiles",
            "paths",
            "strings",
            "timeLimit"
        ]
    );
    let output = &tool["outputSchema"]["properties"];
    for name in [
        "files",
        "failed",
        "not_run",
        "left_out",
        "nothing_to_change",
        "partial",
    ] {
        assert!(output[name].is_object(), "{name}: {tool}");
    }
}

fn ignore_call(arguments_value: Value) -> CallToolRequestParams {
    CallToolRequestParams::new("ignore").with_arguments(arguments(arguments_value))
}

/// An audit never reads the ignore file while it is written: `ignore` waits for its turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ignore_waits_for_the_audit_before_it() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let first = call(&server, json!({"file": "price.py"})).await;
    let data = &first["structuredContent"];
    let run = data["run"].as_str().unwrap();
    let survivors = data["survivors"].as_array().unwrap();
    let limit = survivors
        .iter()
        .find(|s| s["mutator"] == "boundary")
        .unwrap();
    let number = limit["numbers"][0].as_u64().unwrap();

    delay_first_probe(&project, 3);
    let started = project.base().join("probe-started");
    let reason = "Exactly 100 never comes in.";
    let (audit, ignored) = tokio::join!(
        async {
            let result = call(&server, json!({"file": "price.py"})).await;
            (result, Instant::now())
        },
        async {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let input = json!({"runId": run, "mutants": [number], "reason": reason});
            let result = call_with(&server, ignore_call(input)).await;
            (result, Instant::now())
        }
    );
    assert_eq!(audit.0["isError"], json!(false), "{}", audit.0);
    assert_eq!(ignored.0["isError"], json!(false), "{}", ignored.0);
    assert!(ignored.1 > audit.1, "ignore answered while the audit ran");
    assert_eq!(audit.0["structuredContent"]["not_scored"]["ignored"], 0);
    let data = &ignored.0["structuredContent"];
    let file = project.repo.join(".chaos/ignored.json");
    assert_eq!(data["file"], file.display().to_string());
    assert_eq!(data["changes"][0]["number"], number);
    assert_eq!(data["changes"][0]["reason"], reason);
    assert!(text_of(&ignored.0).contains(reason));
    let again = call(&server, json!({"file": "price.py"})).await;
    assert_eq!(
        again["structuredContent"]["not_scored"]["ignored"], 1,
        "{again}"
    );

    let wrong = [
        (json!({"runId": run, "mutants": [number]}), "reason"),
        (
            json!({"runId": run, "mutants": [number], "reason": reason, "remove": true}),
            "reason",
        ),
        (
            json!({"runId": run, "mutants": [number], "remove": false}),
            "remove",
        ),
        (
            json!({"runId": run, "mutants": [], "remove": true}),
            "mutants",
        ),
        (
            json!({"runId": run, "mutants": ["x"], "remove": true}),
            "mutants",
        ),
        (
            json!({"runId": run, "mutants": [number], "why": reason}),
            "why",
        ),
    ];
    for (input, expected) in wrong {
        let result = call_with(&server, ignore_call(input.clone())).await;
        assert_eq!(result["isError"], json!(true), "{input}: {result}");
        assert!(text_of(&result).contains(expected), "{input}: {result}");
    }
    let input = json!({"runId": run, "mutants": [number], "remove": true});
    let result = call_with(&server, ignore_call(input)).await;
    assert_eq!(result["isError"], json!(false), "{result}");
    let written = std::fs::read_to_string(&file).unwrap();
    assert_eq!(written, "{\n  \"version\": 1,\n  \"ignored\": []\n}\n");
}

/// The run of an audit of `price.py`, with the tests as they are.
async fn audited_run(server: &Server) -> String {
    let result = call(server, json!({"file": "price.py"})).await;
    assert_eq!(result["isError"], json!(false), "{result}");
    result["structuredContent"]["run"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_returns_text_and_structured_data() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let run = audited_run(&server).await;
    let limit = "\n\ndef test_limit():\n    assert discount(100) == 100\n";
    project.write("tests/test_price.py", &format!("{PRICE_TESTS}{limit}"));
    let result = call_with(&server, verify_call(json!({"runId": run}))).await;
    assert_eq!(result["isError"], json!(false), "{result}");
    let data = &result["structuredContent"];
    assert_eq!(data["run"], run);
    let caught = data["now_caught"].as_array().unwrap();
    let limit = caught.iter().find(|m| m["replacement"] == "amount >= 100");
    let limit = limit.expect("the limit is caught now");
    let text = text_of(&result);
    assert!(
        text.starts_with(&format!("price.py   run {run} ")),
        "{text}"
    );
    let line = format!("amount > 100  ->  amount >= 100   #{}\n", limit["number"]);
    assert!(text.contains(&line), "{text}");
    let missed = data["still_missed"].as_array().unwrap().len();
    assert!(
        text.contains(&format!(", {missed} still missed, ")),
        "{text}"
    );
    assert_eq!(project.sandboxes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_refuses_what_is_no_run_with_the_name_of_the_field() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let cases = [
        (
            json!({"runId": "../x"}),
            "`runId`: `../x` is not the id of a run",
        ),
        (json!({"runId": 7}), "runId"),
        (json!({}), "runId"),
        (json!({"runId": "abcdef", "file": "price.py"}), "file"),
        (
            json!({"runId": "abcdef", "timeLimit": 0}),
            "the time limit must be between 1 and 86400 seconds",
        ),
        (json!({"runId": "abcdef"}), "there is no run abcdef"),
    ];
    for (input, expected) in cases {
        let result = call_with(&server, verify_call(input.clone())).await;
        assert_eq!(result["isError"], json!(true), "{input}: {result}");
        let text = text_of(&result);
        assert!(text.contains(expected), "{input}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_verify_stops_the_tests() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let run = audited_run(&server).await;
    project.write(
        "tests/test_price.py",
        &format!("import time\n{PRICE_TESTS}\n\ndef test_slow():\n    time.sleep(30)\n"),
    );
    let request = CallToolRequest::new(verify_call(json!({"runId": run})));
    let handle = server
        .client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(request),
            PeerRequestOptions::no_options(),
        )
        .await
        .unwrap();
    wait_for_sandbox(&project);
    assert!(!processes_in(&project.base(), server.pid).is_empty());
    handle.cancel(Some("test".into())).await.unwrap();
    wait_until(
        "the tests were still running",
        Duration::from_secs(5),
        || processes_in(&project.base(), server.pid).is_empty(),
    );
    wait_until("the sandbox was left", Duration::from_secs(5), || {
        project.sandboxes() == 0
    });
    // The server still works.
    let result = call_with(&server, verify_call(json!({"runId": "abcdef"}))).await;
    assert!(text_of(&result).contains("there is no run"), "{result}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_in_verify_is_a_tool_error() {
    let project = Project::priced();
    let run = audited_run(&Server::start(&project).await).await;
    let server = Server::start_with(&project, &[("CHAOS_TEST_PANIC_ONCE", "1")]).await;
    let result = call_with(&server, verify_call(json!({"runId": run}))).await;
    assert_eq!(result["isError"], json!(true), "{result}");
    let text = text_of(&result);
    assert!(text.starts_with("the audit stopped unexpectedly"), "{text}");
    wait_until("something was left", Duration::from_secs(5), || {
        processes_in(&project.base(), server.pid).is_empty() && project.sandboxes() == 0
    });
    let result = call_with(&server, verify_call(json!({"runId": run}))).await;
    assert_eq!(result["isError"], json!(false), "{result}");
}

/// The same crate and numbers as in `cli.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_of_a_rust_file() {
    let project = Project::priced_rust();
    let server = Server::start(&project).await;
    let result = call(&server, json!({"file": "src/lib.rs"})).await;
    assert_eq!(result["isError"], json!(false), "{result}");
    let text = text_of(&result);
    assert!(
        text.starts_with("src/lib.rs   score 76   28 mutants   "),
        "{text}"
    );
    let data = &result["structuredContent"];
    for (key, count) in [
        ("killed", 19),
        ("survived", 2),
        ("not_reached", 4),
        ("tests_run", 2),
    ] {
        assert_eq!(data[key], count, "{key} in {data}");
    }
    assert!(
        data["phases_ms"]["building"].as_u64().unwrap() > 0,
        "{data}"
    );
    assert_eq!(project.sandboxes(), 0);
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
    // The first entry holds every change of that comparison that survived.
    assert_eq!(data["survivors"][0]["replacements"][0], "amount >= 100");
    assert!(number("survivors_hidden") > 0);
    // The run and its numbers are in both.
    let run = data["run"].as_str().unwrap();
    let first = text.lines().next().unwrap();
    assert!(first.ends_with(&format!("   run {run}")), "{text}");
    assert!(
        text.ends_with(&format!("\nAfter adding tests: verify {run}\n")),
        "{text}"
    );
    let survivor = &data["survivors"][0];
    let changes = survivor["replacements"].as_array().unwrap().iter();
    for (change, number) in changes.zip(survivor["numbers"].as_array().unwrap()) {
        let shown = format!("  ->  {}   #{number}\n", change.as_str().unwrap());
        assert!(text.contains(&shown), "{shown}: {text}");
    }
    let file = format!(".cache/chaos/runs/{run}.json");
    assert!(project.base().join(file).is_file());
    assert_eq!(project.sandboxes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_input_is_refused() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let result = call(&server, json!({"file": "price.py", "since": "main"})).await;
    assert_eq!(result["isError"], json!(true), "{result}");
    let text = text_of(&result);
    assert!(text.contains("since"), "{text}");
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
    // Everything that was sent before the answer has been handled a moment later. What
    // matters is that the last value, all mutants done, is among it, and that nothing
    // follows once the answer is out.
    let last = |server: &Server| {
        server
            .notices
            .0
            .lock()
            .unwrap()
            .last()
            .map(|n| (n.progress, n.total))
    };
    wait_until("the last value never came", Duration::from_secs(5), || {
        last(&server).is_some_and(|(done, total)| Some(done) == total)
    });
    let count = server.notices.0.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        server.notices.0.lock().unwrap().len(),
        count,
        "progress after the answer"
    );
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
    assert_eq!(result["isError"], json!(false), "{result}");
    assert!(
        text_of(&result).starts_with("price.py   no score   0 mutants"),
        "{result}"
    );
}

/// A project for vitest. `slow` is a test that takes 30 seconds.
fn typescript_project(slow: bool) -> Project {
    let project = Project::new();
    project.write("package.json", r#"{"type": "module"}"#);
    project.write("chaos.toml", "workers = 1\n");
    project.write(
        "price.ts",
        "export function total(a: number, b: number) {\n  return a + b;\n}\n",
    );
    let wait = if slow { 30_000 } else { 0 };
    let tests = format!(
        "import {{ expect, test }} from 'vitest';\nimport {{ total }} from './price';\n\
         test('total', async () => {{\n  expect(total(1, 2)).toBe(3);\n\
           await new Promise((ok) => setTimeout(ok, {wait}));\n}}, 60000);\n"
    );
    project.write("price.test.ts", &tests);
    let packages = project.repo.join("node_modules");
    common::link_vitest(5, &packages);
    project
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_typescript_file_is_audited() {
    let project = typescript_project(false);
    let server = Server::start(&project).await;
    let result = call(&server, json!({"file": "price.ts"})).await;
    assert_eq!(result["isError"], json!(false), "{result}");
    let data = &result["structuredContent"];
    assert_eq!(data["survived"], 0, "{result}");
    assert!(data["killed"].as_u64().unwrap() > 3, "{result}");
    assert!(!text_of(&result).contains("pytest"), "{result}");
    // As many as the settings allow.
    assert_eq!(
        (&data["workers"], &data["workers_allowed"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(data["fewer_workers_reason"], json!(null), "{result}");
}

/// The test file that uses the audited one fails before it loads it, in the process that it shares
/// with another one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_typescript_file_that_no_test_got_to_is_not_called_unreached() {
    let project = typescript_project(false);
    let config = "export default { test: { isolate: false } };\n";
    project.write("vitest.config.ts", config);
    project.write(
        "price.test.ts",
        "import { readFileSync } from 'node:fs';\nimport { expect, test } from 'vitest';\n\
         readFileSync('/outside');\nconst name = ['.', 'price.ts'].join('/');\n\
         const { total } = await import(name);\n\
         test('total', () => { expect(total(1, 2)).toBe(3); });\n",
    );
    project.write(
        "other.test.ts",
        "import { test } from 'vitest';\ntest('other', () => {});\n",
    );
    let server = Server::start(&project).await;
    let result = call(&server, json!({"file": "price.ts"})).await;
    assert_eq!(result["isError"], json!(false), "{result}");
    common::nothing_is_known(&result["structuredContent"], "price.test.ts", "/outside");
    let text = text_of(&result);
    assert!(text.contains("price.test.ts"), "{text}");
    assert!(!text.contains("None of the tests"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_stops_the_tests_of_a_typescript_file() {
    let project = typescript_project(true);
    let server = Server::start(&project).await;
    let request = CallToolRequest::new(audit_call(json!({"file": "price.ts"})));
    let handle = server
        .client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(request),
            PeerRequestOptions::no_options(),
        )
        .await
        .unwrap();
    wait_for_sandbox(&project);
    wait_until("vitest did not start", Duration::from_secs(30), || {
        !processes_in(&project.base(), server.pid).is_empty()
    });
    handle.cancel(Some("test".into())).await.unwrap();
    wait_until("vitest was still running", Duration::from_secs(5), || {
        processes_in(&project.base(), server.pid).is_empty()
    });
    wait_until("the sandbox was left", Duration::from_secs(5), || {
        project.sandboxes() == 0
    });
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

/// A server that a test talks to by hand, with an audit of `price.py` sent to it.
struct RawServer {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    lines: std::sync::mpsc::Receiver<String>,
}

/// Talks to the server by hand, one JSON message per line, as any client does.
fn start_raw_audit(project: &Project) -> RawServer {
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
        "params": {"name": "audit", "arguments": {"file": "price.py", "fresh": true}}}));
    RawServer {
        child,
        stdin,
        lines,
    }
}

fn stop_server_during_audit(how: Stop, in_setup: bool) {
    let project = if in_setup {
        let project = Project::priced();
        delay_first_probe(&project, 4);
        project
    } else {
        slow_project()
    };
    let RawServer {
        mut child,
        stdin,
        lines,
    } = start_raw_audit(&project);
    if in_setup {
        wait_for_probe(&project);
    } else {
        wait_for_sandbox(&project);
    }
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
    stop_server_during_audit(Stop::CloseStdin, false);
}

#[test]
fn sigterm_stops_everything() {
    stop_server_during_audit(Stop::Term, false);
}

#[test]
fn sigint_stops_everything() {
    stop_server_during_audit(Stop::Int, false);
}

#[test]
fn closing_stdin_during_setup_stops_everything() {
    stop_server_during_audit(Stop::CloseStdin, true);
}

#[test]
fn sigterm_during_setup_stops_everything() {
    stop_server_during_audit(Stop::Term, true);
}

/// A client that goes away stops the audit at once: its tests end and its copy is deleted,
/// not when a test or the time limit would have ended them.
#[test]
fn a_lost_client_stops_the_audit_within_two_seconds() {
    let project = Project::priced();
    project.write(
        "tests/test_price.py",
        &format!("import time\n{PRICE_TESTS}\n\ndef test_slow():\n    time.sleep(300)\n"),
    );
    // Far longer than the test may take, so only the lost client can end the audit in time.
    project.write("chaos.toml", "time_limit = 600\n");
    let RawServer {
        mut child,
        stdin,
        lines: _lines,
    } = start_raw_audit(&project);
    wait_for_sandbox(&project);
    assert!(!processes_in(&project.base(), child.id()).is_empty());
    drop(stdin);
    let began = Instant::now();
    wait_until(
        "the tests were still running 2 seconds after the client left",
        Duration::from_secs(2),
        || processes_in(&project.base(), child.id()).is_empty(),
    );
    wait_until(
        "the sandbox was left 2 seconds after the client left",
        Duration::from_secs(2).saturating_sub(began.elapsed()),
        || project.sandboxes() == 0,
    );
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "the server did not exit"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "{status:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_during_setup_leaves_nothing() {
    let project = Project::priced();
    delay_first_probe(&project, 4);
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
    wait_for_probe(&project);
    handle.cancel(Some("test".into())).await.unwrap();
    wait_until("something was left", Duration::from_secs(15), || {
        processes_in(&project.base(), server.pid).is_empty() && project.sandboxes() == 0
    });
    // The next call is not held up and works.
    let result = call(&server, json!({"file": "price.py"})).await;
    assert_eq!(result["isError"], json!(false), "{result}");
    assert_eq!(project.sandboxes(), 0);
}

/// The signals must work before the client has said anything.
#[test]
fn sigterm_before_initialize_ends_the_server() {
    let project = Project::priced();
    let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
    command.arg("mcp");
    project.env(&mut command);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    // SAFETY: the pid is that of the child that was started above.
    unsafe { libc::kill(i32::try_from(child.id()).unwrap(), libc::SIGTERM) };
    wait_until("the server ignored SIGTERM", Duration::from_secs(5), || {
        child.try_wait().unwrap().is_some()
    });
    assert!(child.wait().unwrap().success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_in_the_audit_is_a_tool_error() {
    let project = Project::priced();
    // Only a debug build looks at this, so a release binary cannot be made to panic.
    let server = Server::start_with(&project, &[("CHAOS_TEST_PANIC_ONCE", "1")]).await;
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        call(&server, json!({"file": "price.py"})),
    )
    .await
    .expect("the call got no answer");
    assert_eq!(result["isError"], json!(true), "{result}");
    assert!(
        text_of(&result).starts_with("the audit stopped unexpectedly"),
        "{result}"
    );
    wait_until("something was left", Duration::from_secs(5), || {
        processes_in(&project.base(), server.pid).is_empty() && project.sandboxes() == 0
    });
    // The turn was released: the next call runs.
    let result = call(&server, json!({"file": "price.py"})).await;
    assert_eq!(result["isError"], json!(false), "{result}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_does_not_use_up_the_time_limit() {
    let project = Project::priced();
    delay_first_probe(&project, 8);
    let server = Server::start(&project).await;
    let first = call(&server, json!({"file": "price.py"}));
    let second = async {
        wait_for_probe(&project);
        // The first audit holds the turn for at least 8 seconds more, longer than the limit
        // of this one, which alone needs a second or two.
        call(&server, json!({"file": "price.py", "timeLimit": 6})).await
    };
    let (first, second) = tokio::join!(first, second);
    assert_eq!(first["isError"], json!(false), "{first}");
    assert_eq!(second["isError"], json!(false), "{second}");
    assert_eq!(
        second["structuredContent"]["partial"],
        json!(false),
        "{second}"
    );
    assert_eq!(
        second["structuredContent"]["stopped_at_time_limit"],
        json!(false)
    );
}

/// Anything that writes to stdout, such as a library or a process that inherits it, goes
/// to the same place as stderr and not into the protocol.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdout_of_the_server_is_stderr() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    #[cfg(not(target_os = "macos"))]
    let link = |fd: u32| std::fs::read_link(format!("/proc/{}/fd/{fd}", server.pid)).unwrap();
    // The device and the name, which for a pipe are its two ends.
    #[cfg(target_os = "macos")]
    let link = |fd: u32| {
        let (pid, fd) = (server.pid.to_string(), fd.to_string());
        let output = std::process::Command::new("/usr/sbin/lsof")
            .args(["-w", "-a", "-p", &pid, "-d", &fd, "-F", "dn"])
            .output();
        let text = String::from_utf8(output.unwrap().stdout).unwrap();
        let known: Vec<String> = (text.lines())
            .filter(|line| line.starts_with(['d', 'n']))
            .map(String::from)
            .collect();
        assert!(!known.is_empty(), "{text}");
        known
    };
    assert_eq!(link(1), link(2));
    assert_ne!(link(1), link(0));
}

/// A failed audit carries the notes about the copy in its error, so the client sees why
/// the copy was narrower.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copy_notes_are_in_the_error_of_a_failed_audit() {
    let project = Project::priced();
    project.write(
        "tests/test_price.py",
        "from price import total\n\n\ndef test_broken():\n    assert total(1, 1) == -1\n",
    );
    common::git(&project.repo, &["init", "-q"]);
    common::git(&project.repo, &["add", "-A"]);
    common::git(&project.repo, &["commit", "-q", "-m", "start"]);
    project.write("vendor/lib/helper.py", "z = 3\n");
    common::git(&project.repo.join("vendor/lib"), &["init", "-q"]);

    let server = Server::start(&project).await;
    let result = call(&server, json!({"file": "price.py"})).await;
    assert_eq!(result["isError"], json!(true), "{result}");
    let text = text_of(&result);
    assert!(text.contains("test_broken"), "{text}");
    assert!(
        text.contains("vendor/lib is a git repository that"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_base_audits_only_the_changed_lines() {
    let project = Project::priced();
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "start"],
    ] {
        common::git(&project.repo, args);
    }
    let server = Server::start(&project).await;
    for base in ["-h", "--output=x"] {
        let result = call(&server, json!({"file": "price.py", "diffBase": base})).await;
        assert_eq!(result["isError"], json!(true), "{result}");
        assert!(text_of(&result).contains("starts with `-`"), "{result}");
    }
    assert!(!project.repo.join("x").exists());
    let result = call(&server, json!({"file": "price.py", "diffBase": "HEAD"})).await;
    assert_eq!(result["isError"], json!(false), "{result}");
    assert!(
        text_of(&result).contains("Nothing to change on the changed lines."),
        "{result}"
    );
    let data = &result["structuredContent"];
    assert_eq!(data["diff_base"], "HEAD", "{data}");
    assert_eq!(data["lines"], Value::Null, "{data}");
    assert_eq!(data["changed_lines"], json!([]), "{data}");
    assert_eq!(data["score"], Value::Null, "{data}");
    assert_eq!(data["run"], Value::Null, "{data}");

    project.write(
        "price.py",
        &common::project::PRICE.replace("amount - 10", "(amount - 10)"),
    );
    let input = json!({"file": "price.py", "diffBase": "HEAD", "lines": {"start": 1, "end": 9}});
    let result = call(&server, input).await;
    assert_eq!(result["isError"], json!(false), "{result}");
    let data = &result["structuredContent"];
    assert_eq!(data["lines"], json!([{"from": 1, "to": 9}]), "{data}");
    assert_eq!(
        data["changed_lines"],
        json!([{"from": 7, "to": 7}]),
        "{data}"
    );
    assert!(data["mutants"].as_u64().unwrap() > 0, "{data}");
    assert_eq!(project.sandboxes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_audit_reuses_and_fresh_tests_again() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let audit = |fresh: bool| call(&server, json!({"file": "price.py", "fresh": fresh}));
    let first = audit(false).await;
    assert_eq!(first["isError"], json!(false), "{first}");
    assert_eq!(first["structuredContent"]["reused"], 0, "{first}");
    let second = audit(false).await;
    let data = &second["structuredContent"];
    let n = data["reused"].as_u64().unwrap();
    assert!(n > 0, "{second}");
    let run = first["structuredContent"]["run"].as_str().unwrap();
    let line = format!(
        "{n} of {n} results come from an earlier audit of the same code and tests. From run {run}."
    );
    assert!(text_of(&second).contains(&line), "{second}");
    let fresh = audit(true).await;
    assert_eq!(fresh["structuredContent"]["reused"], 0, "{fresh}");
}

/// Tests everything again unless the call says otherwise.
fn triage_call(arguments_value: Value) -> CallToolRequestParams {
    let mut arguments = arguments(arguments_value);
    arguments.entry("fresh").or_insert(json!(true));
    CallToolRequestParams::new("triage").with_arguments(arguments)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn triage_refuses_unknown_and_wrong_input() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let cases = [
        (json!({"path": "."}), "path"),
        (json!({"paths": ["."], "maxFiles": 0}), "maxFiles"),
        (
            json!({"paths": ["."], "timeLimit": 0}),
            "the time limit must be between",
        ),
        (json!({}), "paths"),
        (json!({"diffBase": "-x"}), "-x"),
    ];
    for (input, expected) in cases {
        let result = call_with(&server, triage_call(input.clone())).await;
        assert_eq!(result["isError"], json!(true), "{input}: {result}");
        let text = text_of(&result);
        assert!(text.contains(expected), "{input}: {text}");
    }
    assert_eq!(project.sandboxes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn triage_returns_text_and_structured_data_and_its_progress_never_goes_back() {
    let project = Project::priced();
    project.write("tax.py", "def tax(amount):\n    return amount * 2\n");
    let server = Server::start(&project).await;
    let handle = server
        .client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(CallToolRequest::new(triage_call(
                json!({"paths": ["."]}),
            ))),
            PeerRequestOptions::no_options(),
        )
        .await
        .unwrap();
    let response = handle.await_response().await.unwrap();
    let ServerResult::CallToolResult(result) = response else {
        panic!("not a tool result");
    };
    assert_eq!(result.is_error, Some(false), "{result:?}");
    let data = result.structured_content.clone().unwrap();
    let files: Vec<&str> = (data["files"].as_array().unwrap().iter())
        .map(|row| row["file"].as_str().unwrap())
        .collect();
    assert_eq!(files, ["tax.py", "price.py"], "{data}");
    assert!(data["files"][0]["run"].is_string(), "{data}");
    let text = serde_json::to_value(&result).unwrap();
    assert!(text_of(&text).contains("tax.py"), "{text}");
    wait_until("the last value never came", Duration::from_secs(5), || {
        let notices = server.notices.0.lock().unwrap();
        notices.last().is_some_and(|n| Some(n.progress) == n.total)
    });
    let notices = server.notices.0.lock().unwrap();
    let mut last = -1.0;
    for notice in notices.iter() {
        // Strictly higher each time, as MCP asks, also when only the file changes.
        assert!(notice.progress > last, "progress did not grow");
        last = notice.progress;
        assert!(notice.total.is_some_and(|t| t >= notice.progress));
    }
    let messages: Vec<&str> = notices
        .iter()
        .filter_map(|n| n.message.as_deref())
        .collect();
    assert!(
        messages.iter().any(|m| m.starts_with("file 2 of 2, ")),
        "{messages:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_error_after_the_first_file_returns_the_rows_with_the_error() {
    // As in tests/cli.rs: `tax.py` of a second project, audited first, breaks the ignored file
    // of the first.
    let project = Project::priced();
    let other = project.base().join("other");
    let file = project.repo.join(".chaos/ignored.json");
    let write = |rel: &str, text: &str| {
        let path = other.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "pyproject.toml",
        "[tool.pytest.ini_options]\npythonpath = [\".\"]\n",
    );
    write(
        "chaos.toml",
        &format!(
            "python = {:?}\ntime_limit = 300\n",
            common::python().display().to_string()
        ),
    );
    // More changes than `price.py`, so that it is audited first.
    write(
        "tax.py",
        "def tax(a):\n    return a * 2 + a * 3 - a * 4 + a * 5 - a // 6 + a % 7\n",
    );
    write(
        "tests/test_tax.py",
        &format!(
            "from tax import tax\n\n\ndef test_tax():\n    assert tax(2) == 14\n\n\ndef test_breaks():\n    import pathlib\n    p = pathlib.Path({:?})\n    p.parent.mkdir(exist_ok=True)\n    p.write_text('{{ broken')\n",
            file.display().to_string()
        ),
    );
    let server = Server::start(&project).await;
    let paths = json!([".", other.display().to_string()]);
    let result = call_with(&server, triage_call(json!({"paths": paths}))).await;
    assert_eq!(result["isError"], json!(true), "{result}");
    let data = &result["structuredContent"];
    let tax = other.join("tax.py").display().to_string();
    assert_eq!(data["files"][0]["file"], json!(tax), "{result}");
    assert_eq!(data["partial"], true, "{result}");
    assert!(
        data["error"].as_str().unwrap().contains("ignored.json"),
        "{result}"
    );
    assert!(text_of(&result).contains("ignored.json"), "{result}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check_returns_the_same_report_as_the_command_line() {
    let project = Project::priced();
    let server = Server::start(&project).await;
    let tools = server.client.list_all_tools().await.unwrap();
    let tool = serde_json::to_value(&tools[4]).unwrap();
    assert_eq!(tool["name"], "check");
    let input = &tool["inputSchema"];
    assert_eq!(input["additionalProperties"], json!(false));
    let properties = input["properties"].as_object().unwrap();
    let names: Vec<&str> = properties.keys().map(String::as_str).collect();
    assert_eq!(names, ["folder"]);
    assert!(
        tool["outputSchema"]["properties"]["languages"].is_object(),
        "{tool}"
    );

    let request = CallToolRequestParams::new("check").with_arguments(arguments(json!({})));
    let result = call_with(&server, request).await;
    assert_eq!(result["isError"], false, "{result}");
    let mut command = project.chaos(&["check", "--json"]);
    let output = command.output().unwrap();
    let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["structuredContent"], cli, "{result}");
    assert!(text_of(&result).contains("Python: "), "{result}");

    let request =
        CallToolRequestParams::new("check").with_arguments(arguments(json!({"folder": "."})));
    let result = call_with(&server, request).await;
    let tools = result["structuredContent"]["folder"]["tools"].to_string();
    assert!(tools.contains("pytest"), "{result}");

    let request =
        CallToolRequestParams::new("check").with_arguments(arguments(json!({"what": "."})));
    let result = call_with(&server, request).await;
    assert_eq!(result["isError"], true, "{result}");
}
