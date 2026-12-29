//! The Chaos plugin for Claude Code, which is this repository itself: its manifest, the MCP
//! server it registers and its skill, checked against the server that skill talks to.

use rmcp::ServiceExt;
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const LANGUAGES: [&str; 5] = ["Python", "TypeScript", "JavaScript", "PHP", "Rust"];

fn json(relative: &str) -> Value {
    let text = fs::read_to_string(Path::new(ROOT).join(relative)).unwrap();
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{relative}: {error}"))
}

fn skill() -> String {
    fs::read_to_string(Path::new(ROOT).join("skills/chaos/SKILL.md")).unwrap()
}

#[test]
fn the_manifest_names_chaos_by_araneadev_at_the_crate_version() {
    let manifest = json(".claude-plugin/plugin.json");
    assert_eq!(manifest["name"], "chaos");
    assert_eq!(manifest["author"]["name"], "AraneaDev");
    assert_eq!(manifest["author"]["url"], "https://github.com/AraneaDev");
    assert_eq!(manifest["homepage"], "https://github.com/AraneaDev/chaos");
    assert_eq!(manifest["repository"], "https://github.com/AraneaDev/chaos");
    assert_eq!(manifest["license"], env!("CARGO_PKG_LICENSE"));
    assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
    let description = manifest["description"].as_str().unwrap();
    assert!(
        description.to_lowercase().contains("mutation"),
        "{description}"
    );
    let skill = skill();
    for language in LANGUAGES {
        for (text, of) in [
            (description, "plugin.json"),
            (env!("CARGO_PKG_DESCRIPTION"), "Cargo.toml"),
            (skill.as_str(), "SKILL.md"),
        ] {
            assert!(text.contains(language), "{of} does not name {language}");
        }
    }
}

#[test]
fn the_mcp_entry_runs_chaos_mcp_from_the_path() {
    let servers = json(".mcp.json");
    let chaos = &servers["mcpServers"]["chaos"];
    assert_eq!(chaos["command"], "chaos");
    assert_eq!(chaos["args"], serde_json::json!(["mcp"]));
    assert_eq!(servers["mcpServers"].as_object().unwrap().len(), 1);
}

#[test]
fn the_skill_says_who_it_is_and_when_to_use_it() {
    let text = skill();
    let front = text
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map(|(front, _)| front)
        .expect("frontmatter between two --- lines");
    let field = |key: &str| {
        front
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}: ")))
            .unwrap_or_else(|| panic!("no {key} in the frontmatter"))
            .trim_matches('"')
            .to_string()
    };
    assert_eq!(field("name"), "chaos");
    let description = field("description");
    for words in ["mutation testing", "good enough", "after changing code"] {
        assert!(description.contains(words), "{words:?} in {description}");
    }
}

#[test]
fn the_skill_has_no_em_dash() {
    assert!(!skill().contains('\u{2014}'));
}

/// Every key named `properties` in a JSON schema, at any depth, so the output names of nested
/// rows and of `$defs` count too.
fn property_names(schema: &Value, names: &mut BTreeSet<String>) {
    match schema {
        Value::Object(map) => {
            for (key, value) in map {
                if key == "properties"
                    && let Value::Object(properties) = value
                {
                    names.extend(properties.keys().cloned());
                }
                property_names(value, names);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| property_names(item, names)),
        _ => {}
    }
}

/// The names the running server offers: its tools, their inputs, and the fields of their results.
async fn server_names() -> (BTreeSet<String>, BTreeSet<String>) {
    let home = tempfile::tempdir().unwrap();
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chaos"));
    command
        .arg("mcp")
        .current_dir(home.path())
        .env("XDG_CONFIG_HOME", home.path().join("cfg"))
        .env("XDG_CACHE_HOME", home.path().join("cache"));
    let client = ().serve(TokioChildProcess::new(command).unwrap()).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    client.cancel().await.unwrap();
    let mut fields = BTreeSet::new();
    let mut names = BTreeSet::new();
    for tool in &tools {
        names.insert(tool.name.to_string());
        let tool = serde_json::to_value(tool).unwrap();
        property_names(&tool["inputSchema"], &mut fields);
        property_names(&tool["outputSchema"], &mut fields);
    }
    (names, fields)
}

/// The inline code of `text` that looks like a name, outside fenced blocks.
fn code_names(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        for (index, span) in line.split('`').enumerate() {
            let is_name = span.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && span.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if index % 2 == 1 && is_name {
                names.insert(span.to_string());
            }
        }
    }
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_tool_and_input_the_skill_names_exists_in_the_server() {
    let (tools, fields) = server_names().await;
    let named = code_names(&skill());
    let unknown: Vec<&String> = named
        .iter()
        .filter(|name| !tools.contains(*name) && !fields.contains(*name))
        .collect();
    assert!(
        unknown.is_empty(),
        "the skill names {unknown:?}, which the server does not have; tools {tools:?}"
    );
    // The loop needs these, so the skill must name each.
    for name in [
        "triage", "audit", "verify", "ignore", "diffBase", "runId", "reason",
    ] {
        assert!(named.contains(name), "the skill does not name `{name}`");
    }
}

fn on_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    })
}

#[test]
fn claude_accepts_the_plugin_when_it_is_there() {
    let Some(claude) = on_path("claude") else {
        eprintln!("skipped: no claude on the PATH");
        return;
    };
    let output = Command::new(claude)
        .args(["plugin", "validate", "."])
        .current_dir(ROOT)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
