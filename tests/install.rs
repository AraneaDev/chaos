//! `install.sh`, run the way a new user runs it, against a release on a local HTTP server signed
//! with the throwaway key in `tests/fixtures/release/install`. Every run gets its own HOME,
//! XDG_CONFIG_HOME and TMPDIR, a PATH with no `claude` on it and a fake `sudo` that records being
//! called. The asset served is a stand-in script that records how it was called. No test leaves
//! the loopback address.

use chaos::release::asset_name;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/release/install"
);
const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/install.sh");
const ASSET: &str = "chaos-x86_64-linux";
const KEY_LINE: &str = "RELEASE_KEY=\"\"";
const SYSTEM: [&str; 2] = ["/usr/bin", "/bin"];

fn fixture(name: &str) -> Vec<u8> {
    fs::read(Path::new(FIXTURES).join(name)).unwrap()
}

fn fixture_text(name: &str) -> String {
    String::from_utf8(fixture(name)).unwrap()
}

/// The test public key, as the release script puts it into `install.sh`: the second line of
/// the key file.
fn test_key() -> String {
    fixture_text("install.pub")
        .lines()
        .nth(1)
        .unwrap()
        .to_string()
}

/// A tiny HTTP/1.1 server on 127.0.0.1 that answers one request per connection from a fixed
/// table, and records every path it was asked for.
struct Server {
    port: u16,
    hits: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start(routes: HashMap<String, Vec<u8>>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&hits);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buffer[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&request);
                let path = text.split(' ').nth(1).unwrap_or("").to_string();
                seen.lock().unwrap().push(path.clone());
                let reply = match routes.get(&path) {
                    // A whole answer of its own, such as a redirect.
                    Some(raw) if raw.starts_with(b"HTTP/1.1 ") => raw.clone(),
                    Some(body) => {
                        let mut out = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        out.extend_from_slice(body);
                        out
                    }
                    None => {
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_vec()
                    }
                };
                let _ = stream.write_all(&reply);
            }
        });
        Server { port, hits }
    }

    /// The fixture release under `/r`, with `changes` laid over it. An empty body for a name
    /// takes that file away.
    fn release(changes: &[(&str, Vec<u8>)]) -> Server {
        let mut routes = HashMap::new();
        for name in ["SHA256SUMS", "SHA256SUMS.minisig", ASSET] {
            routes.insert(format!("/r/{name}"), fixture(name));
        }
        for (name, body) in changes {
            if body.is_empty() {
                routes.remove(&format!("/r/{name}"));
            } else {
                routes.insert(format!("/r/{name}"), body.clone());
            }
        }
        Server::start(routes)
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}/r", self.port)
    }

    fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }
}

/// A HOME, a config folder, a TMPDIR and a folder of fake tools, all in one temporary folder.
struct Sandbox {
    root: tempfile::TempDir,
}

struct Run {
    status: bool,
    code: Option<i32>,
    text: String,
}

impl Sandbox {
    fn new() -> Sandbox {
        let root = tempfile::tempdir().unwrap();
        for sub in ["home/.config", "tmp", "fake"] {
            fs::create_dir_all(root.path().join(sub)).unwrap();
        }
        let sandbox = Sandbox { root };
        let marker = sandbox.root.path().join("sudo-was-called");
        sandbox.fake(
            "sudo",
            &format!("#!/bin/sh\necho \"$*\" >> '{}'\nexit 1\n", marker.display()),
        );
        // The fixture release has the asset for Linux on x86-64, so every machine that runs these
        // tests looks like one. A test of another platform puts its own `uname` over this one.
        sandbox.fake(
            "uname",
            "#!/bin/sh\ncase \"$1\" in -s) echo Linux ;; -m) echo x86_64 ;; esac\n",
        );
        sandbox
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn fakes(&self) -> PathBuf {
        self.root.path().join("fake")
    }

    /// The default install folder, `~/.local/bin`.
    fn dir(&self) -> PathBuf {
        self.home().join(".local/bin")
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.root.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn fake(&self, name: &str, body: &str) {
        let path = self.fakes().join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A copy of `install.sh` with `key` in its key line, as the release script makes it.
    fn script(&self, key: &str) -> PathBuf {
        let text = fs::read_to_string(SCRIPT).unwrap();
        assert_eq!(text.matches(KEY_LINE).count(), 1, "one empty key line");
        let path = self.root.path().join("install.sh");
        fs::write(
            &path,
            text.replacen(KEY_LINE, &format!("RELEASE_KEY=\"{key}\""), 1),
        )
        .unwrap();
        path
    }

    /// Links in the folder `name` to everything in /usr/bin and /bin but `skip`. On macOS the
    /// basic tools (`mkdir`, `chmod`, `mv`, `rm`) are only in /bin, so both are needed.
    fn link_system(&self, name: &str, skip: &[&str]) -> PathBuf {
        let tools = self.root.path().join(name);
        if tools.exists() {
            return tools;
        }
        fs::create_dir_all(&tools).unwrap();
        for dir in SYSTEM {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries {
                let entry = entry.unwrap();
                let name = entry.file_name();
                let taken = tools.join(&name).symlink_metadata().is_ok();
                if taken || skip.iter().any(|skip| name == *skip) {
                    continue;
                }
                std::os::unix::fs::symlink(entry.path(), tools.join(&name)).unwrap();
            }
        }
        tools
    }

    /// The fakes, the OpenSSL that `CHAOS_TEST_OPENSSL` names when it is set, then the system
    /// folders. A real `minisign` there is left out, so these tests check the OpenSSL path
    /// wherever they run; `real_minisign_path` checks the other.
    fn default_path(&self) -> String {
        let mut parts = vec![self.fakes()];
        if let Some(openssl) = std::env::var_os("CHAOS_TEST_OPENSSL") {
            let dir = self.root.path().join("openssl");
            if !dir.exists() {
                fs::create_dir_all(&dir).unwrap();
                std::os::unix::fs::symlink(openssl, dir.join("openssl")).unwrap();
            }
            parts.push(dir);
        }
        if SYSTEM
            .iter()
            .any(|dir| Path::new(dir).join("minisign").exists())
        {
            parts.push(self.link_system("system", &["minisign"]));
        } else {
            parts.extend(SYSTEM.iter().map(PathBuf::from));
        }
        std::env::join_paths(parts).unwrap().into_string().unwrap()
    }

    /// Runs `script` with `args`, in a new session where `setsid` is there so it has no
    /// terminal, and checks what every run must leave: no call to sudo, an empty TMPDIR and
    /// nothing but `chaos` in the install folder.
    fn run(&self, script: &Path, base: &str, args: &[&str], path: &str) -> Run {
        self.run_with(script, base, args, path, None)
    }

    fn run_with(
        &self,
        script: &Path,
        base: &str,
        args: &[&str],
        path: &str,
        stdin: Option<&[u8]>,
    ) -> Run {
        let shell = if Path::new("/usr/bin/dash").exists() {
            "/usr/bin/dash"
        } else {
            "/bin/sh"
        };
        let mut command = if Path::new("/usr/bin/setsid").exists() {
            let mut command = Command::new("/usr/bin/setsid");
            command.arg("-w").arg(shell);
            command
        } else {
            Command::new(shell)
        };
        match stdin {
            Some(_) => {
                command.arg("-s").arg("--");
            }
            None => {
                command.arg(script);
            }
        }
        command
            .args(args)
            .env_clear()
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.home().join(".config"))
            .env("TMPDIR", self.root.path().join("tmp"))
            .env("PATH", path)
            .env("CHAOS_STUB_LOG", self.root.path().join("calls"))
            .env("CHAOS_RELEASE_URL", base)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        if let Some(bytes) = stdin {
            child.stdin.take().unwrap().write_all(bytes).unwrap();
        }
        let Output {
            status,
            stdout,
            stderr,
        } = child.wait_with_output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        assert!(
            !self.root.path().join("sudo-was-called").exists(),
            "sudo was called:\n{text}"
        );
        let left: Vec<_> = fs::read_dir(self.root.path().join("tmp"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "TMPDIR not cleaned: {left:?}\n{text}");
        if let Ok(entries) = fs::read_dir(self.dir()) {
            let names: Vec<String> = entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                names.is_empty() || names == ["chaos"],
                "stray files in the install folder: {names:?}\n{text}"
            );
        }
        Run {
            status: status.success(),
            code: status.code(),
            text,
        }
    }

    fn placed(&self) -> bool {
        self.dir().join("chaos").exists()
    }
}

/// The signature file with line `number` (from 1) changed by `change`.
fn signature_with(number: usize, change: impl Fn(&str) -> String) -> Vec<u8> {
    let text = fixture_text("SHA256SUMS.minisig");
    let lines: Vec<String> = text
        .lines()
        .enumerate()
        .map(|(index, line)| {
            if index + 1 == number {
                change(line)
            } else {
                line.to_string()
            }
        })
        .collect();
    format!("{}\n", lines.join("\n")).into_bytes()
}

/// `line` with the base64 character at `index` swapped for another valid one.
fn swap_char(line: &str, index: usize, to: char) -> String {
    let mut chars: Vec<char> = line.chars().collect();
    assert_ne!(chars[index], to);
    chars[index] = to;
    chars.into_iter().collect()
}

/// Runs the signed script against a release with `changes`, and asserts it refused, placed
/// nothing, ran nothing and said something containing `says`.
fn refused(changes: &[(&str, Vec<u8>)], args: &[&str], says: &str) {
    let sandbox = Sandbox::new();
    let server = Server::release(changes);
    let script = sandbox.script(&test_key());
    let run = sandbox.run(&script, &server.base(), args, &sandbox.default_path());
    assert!(!run.status, "it should have refused:\n{}", run.text);
    assert!(!sandbox.placed(), "a binary was placed:\n{}", run.text);
    assert!(sandbox.log().is_empty(), "chaos was run:\n{}", run.text);
    assert!(
        run.text.contains(says),
        "expected {says:?} in:\n{}",
        run.text
    );
}

#[test]
fn it_installs_to_local_bin_then_runs_check_and_setup_with_yes() {
    if no_openssl_3() {
        return;
    }
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    let run = sandbox.run(&script, &server.base(), &["--yes"], &sandbox.default_path());
    assert!(run.status, "{}", run.text);
    let binary = sandbox.dir().join("chaos");
    assert_eq!(fs::read(&binary).unwrap(), fixture(ASSET));
    assert_eq!(
        fs::metadata(&binary).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(sandbox.log(), ["check", "setup --yes"], "{}", run.text);
    // Setup gives the PATH advice when it runs, so the installer does not repeat it.
    assert!(!run.text.contains("export PATH"), "{}", run.text);
    let asked: BTreeSet<String> = server.hits().into_iter().collect();
    let want: BTreeSet<String> = ["SHA256SUMS", "SHA256SUMS.minisig", ASSET]
        .iter()
        .map(|name| format!("/r/{name}"))
        .collect();
    assert_eq!(asked, want);
}

#[test]
fn a_code_folder_is_passed_on_to_setup() {
    if no_openssl_3() {
        return;
    }
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    let run = sandbox.run(
        &script,
        &server.base(),
        &["--yes", "--code-folder", "/some/code"],
        &sandbox.default_path(),
    );
    assert!(run.status, "{}", run.text);
    assert_eq!(
        sandbox.log(),
        ["check", "setup --yes --code-folder /some/code"]
    );
}

#[test]
fn without_a_terminal_or_yes_setup_is_left_for_later_with_the_command() {
    if no_openssl_3() {
        return;
    }
    if !Path::new("/usr/bin/setsid").exists() {
        eprintln!("skipped: no setsid to take the terminal away");
        return;
    }
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    let run = sandbox.run(&script, &server.base(), &[], &sandbox.default_path());
    assert!(run.status, "{}", run.text);
    assert_eq!(sandbox.log(), ["check"], "{}", run.text);
    let later = format!("{} setup\n", sandbox.dir().join("chaos").display());
    assert!(run.text.contains(&later), "{}", run.text);
}

#[test]
fn the_command_left_for_later_keeps_the_code_folder() {
    if no_openssl_3() {
        return;
    }
    if !no_terminal() {
        return;
    }
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    let run = sandbox.run(
        &script,
        &server.base(),
        &["--code-folder", "/some/code"],
        &sandbox.default_path(),
    );
    assert!(run.status, "{}", run.text);
    assert_eq!(sandbox.log(), ["check"]);
    let later = format!(
        "{} setup --code-folder \"/some/code\"",
        sandbox.dir().join("chaos").display()
    );
    assert!(run.text.contains(&later), "{}", run.text);
}

#[test]
fn it_works_piped_into_sh_as_curl_pipes_it() {
    if no_openssl_3() {
        return;
    }
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    let bytes = fs::read(&script).unwrap();
    let run = sandbox.run_with(
        &script,
        &server.base(),
        &["--yes"],
        &sandbox.default_path(),
        Some(&bytes),
    );
    assert!(run.status, "{}", run.text);
    assert_eq!(sandbox.log(), ["check", "setup --yes"]);
}

#[test]
fn a_named_version_is_checked_against_the_signed_comment() {
    if no_openssl_3() {
        return;
    }
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    let run = sandbox.run(
        &script,
        &server.base(),
        &["--yes", "--version", "v3.0.0"],
        &sandbox.default_path(),
    );
    assert!(run.status, "{}", run.text);
    refused(&[], &["--yes", "--version", "v3.0.1"], "v3.0.1");
}

#[test]
fn a_bad_signature_stops_before_anything_is_placed() {
    if no_openssl_3() {
        return;
    }
    // A character late in the second line sits in the signature bytes.
    let bad = signature_with(2, |line| {
        let index = line.len() - 10;
        let to = if line.as_bytes()[index] == b'A' {
            'B'
        } else {
            'A'
        };
        swap_char(line, index, to)
    });
    refused(&[("SHA256SUMS.minisig", bad)], &["--yes"], "signature");
}

#[test]
fn a_changed_listing_fails_the_signature() {
    if no_openssl_3() {
        return;
    }
    let mut sums = fixture("SHA256SUMS");
    sums.extend_from_slice(format!("{}  chaos-extra\n", "0".repeat(64)).as_bytes());
    refused(&[("SHA256SUMS", sums)], &["--yes"], "signature");
}

#[test]
fn a_tampered_trusted_comment_is_refused() {
    if no_openssl_3() {
        return;
    }
    let bad = signature_with(3, |_| "trusted comment: chaos v3.0.1".to_string());
    refused(&[("SHA256SUMS.minisig", bad)], &["--yes"], "signature");
}

#[test]
fn a_wrong_key_id_is_refused_even_with_a_valid_signature() {
    if no_openssl_3() {
        return;
    }
    // Characters 3 to 12 of the second line encode only key id bytes, which no signature
    // covers, so the Ed25519 checks alone would still pass.
    let bad = signature_with(2, |line| {
        let to = if line.as_bytes()[5] == b'A' { 'B' } else { 'A' };
        swap_char(line, 5, to)
    });
    refused(&[("SHA256SUMS.minisig", bad)], &["--yes"], "key id");
}

#[test]
fn a_signature_by_another_key_is_refused() {
    if no_openssl_3() {
        return;
    }
    refused(
        &[("SHA256SUMS.minisig", fixture("other.minisig"))],
        &["--yes"],
        "key id",
    );
}

#[test]
fn a_legacy_signature_is_refused() {
    if no_openssl_3() {
        return;
    }
    // `RU` starts `ED` (prehashed), `RW` starts `Ed` (legacy); the rest stays the same.
    let legacy = signature_with(2, |line| swap_char(line, 1, 'W'));
    refused(&[("SHA256SUMS.minisig", legacy)], &["--yes"], "legacy");
}

#[test]
fn a_signed_comment_in_another_form_is_refused() {
    if no_openssl_3() {
        return;
    }
    refused(
        &[("SHA256SUMS.minisig", fixture("odd.minisig"))],
        &["--yes"],
        "chaos v3.0.0-rc.1",
    );
}

#[test]
fn a_binary_that_does_not_match_its_checksum_is_refused() {
    if no_openssl_3() {
        return;
    }
    let mut asset = fixture(ASSET);
    asset.extend_from_slice(b"echo tampered\n");
    refused(&[(ASSET, asset)], &["--yes"], "checksum");
}

#[test]
fn a_missing_file_is_named() {
    if no_openssl_3() {
        return;
    }
    refused(
        &[("SHA256SUMS.minisig", Vec::new())],
        &["--yes"],
        "SHA256SUMS.minisig",
    );
}

#[test]
fn a_url_that_only_looks_like_loopback_is_refused_before_any_connection() {
    let sandbox = Sandbox::new();
    // A curl that only notes that it was called.
    let marker = sandbox.root.path().join("curl-was-called");
    sandbox.fake(
        "curl",
        &format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 1\n", marker.display()),
    );
    let script = sandbox.script(&test_key());
    for base in [
        "http://127.0.0.1:x@example.invalid/r",
        "http://localhost@example.invalid/r",
        "http://127.0.0.1.example.invalid/r",
        "http://localhost.example.invalid:80/r",
        "http://example.invalid/r",
    ] {
        let run = sandbox.run(&script, base, &["--yes"], &sandbox.default_path());
        assert!(!run.status, "{base}: it should have refused:\n{}", run.text);
        assert!(
            run.text.contains("refusing to download"),
            "{base}:\n{}",
            run.text
        );
        assert!(
            !marker.exists(),
            "{base}: curl was called: {}",
            fs::read_to_string(&marker).unwrap_or_default()
        );
        assert!(!sandbox.placed());
    }
}

#[test]
fn plain_http_follows_no_redirect_to_another_host() {
    let sandbox = Sandbox::new();
    let other = Server::release(&[]);
    let mut routes = HashMap::new();
    for name in ["SHA256SUMS", "SHA256SUMS.minisig", ASSET] {
        let to = format!("http://localhost:{}/r/{name}", other.port);
        let raw = format!(
            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        routes.insert(format!("/r/{name}"), raw.into_bytes());
    }
    let first = Server::start(routes);
    let script = sandbox.script(&test_key());
    let run = sandbox.run(&script, &first.base(), &["--yes"], &sandbox.default_path());
    assert!(!run.status, "it should have refused:\n{}", run.text);
    assert!(!first.hits().is_empty(), "{}", run.text);
    assert!(
        other.hits().is_empty(),
        "the redirect was followed: {:?}\n{}",
        other.hits(),
        run.text
    );
    assert!(!sandbox.placed());
}

#[test]
fn the_script_as_committed_has_no_key_and_refuses_every_download() {
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let run = sandbox.run(
        Path::new(SCRIPT),
        &server.base(),
        &["--yes"],
        &sandbox.default_path(),
    );
    assert!(!run.status, "{}", run.text);
    assert!(run.text.contains("--from-source"), "{}", run.text);
    assert!(
        server.hits().is_empty(),
        "it downloaded: {:?}",
        server.hits()
    );
    assert!(!sandbox.placed());
}

/// A PATH of links to everything in /usr/bin and /bin but `openssl` and `sudo`, plus the fakes.
fn path_without_openssl(sandbox: &Sandbox) -> String {
    let tools = sandbox.link_system("tools", &["openssl", "minisign", "sudo", "claude"]);
    format!("{}:{}", sandbox.fakes().display(), tools.display())
}

/// True, with the reason printed, when the OpenSSL that `default_path` gives install.sh is not
/// OpenSSL 3, as on macOS, whose `/usr/bin/openssl` is LibreSSL. install.sh refuses that one, so
/// a test of its OpenSSL path cannot run there. CI names an OpenSSL 3 in `CHAOS_TEST_OPENSSL`.
fn no_openssl_3() -> bool {
    let openssl = std::env::var_os("CHAOS_TEST_OPENSSL")
        .map(PathBuf::from)
        .or_else(|| {
            SYSTEM
                .iter()
                .map(|dir| Path::new(dir).join("openssl"))
                .find(|path| path.exists())
        });
    let version = openssl
        .and_then(|openssl| Command::new(openssl).arg("version").output().ok())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();
    let three = version.starts_with("OpenSSL ")
        && version["OpenSSL ".len()..]
            .split('.')
            .next()
            .and_then(|major| major.parse::<u32>().ok())
            .is_some_and(|major| major >= 3);
    if !three {
        eprintln!(
            "skipped: the openssl for these tests is {version:?}, not OpenSSL 3; \
             set CHAOS_TEST_OPENSSL to one"
        );
    }
    !three
}

#[test]
fn with_neither_minisign_nor_openssl_it_refuses_and_names_from_source() {
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    let path = path_without_openssl(&sandbox);
    let run = sandbox.run(&script, &server.base(), &["--yes"], &path);
    assert!(!run.status, "{}", run.text);
    assert!(run.text.contains("--from-source"), "{}", run.text);
    assert!(run.text.contains("minisign"), "{}", run.text);
    assert!(
        server.hits().is_empty(),
        "it downloaded: {:?}",
        server.hits()
    );
    assert!(!sandbox.placed());
}

#[test]
fn on_macos_the_libressl_there_counts_as_none_and_brew_is_named() {
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    sandbox.fake(
        "uname",
        "#!/bin/sh\ncase \"$1\" in -s) echo Darwin ;; -m) echo arm64 ;; esac\n",
    );
    sandbox.fake("openssl", "#!/bin/sh\necho 'LibreSSL 3.3.6'\n");
    let run = sandbox.run(&script, &server.base(), &["--yes"], &sandbox.default_path());
    assert!(!run.status, "{}", run.text);
    assert!(run.text.contains("LibreSSL"), "{}", run.text);
    assert!(run.text.contains("brew install minisign"), "{}", run.text);
    assert!(run.text.contains("--from-source"), "{}", run.text);
    assert!(server.hits().is_empty());
    assert!(!sandbox.placed());
}

#[test]
fn an_openssl_older_than_3_counts_as_none() {
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    sandbox.fake("openssl", "#!/bin/sh\necho 'OpenSSL 1.1.1w  11 Sep 2023'\n");
    let run = sandbox.run(&script, &server.base(), &["--yes"], &sandbox.default_path());
    assert!(!run.status, "{}", run.text);
    assert!(run.text.contains("--from-source"), "{}", run.text);
    assert!(server.hits().is_empty());
}

/// A PATH with the real minisign that `CHAOS_TEST_MINISIGN` names and no OpenSSL, so only
/// minisign can let an install through. CI sets it in the job that installs minisign.
fn real_minisign_path(sandbox: &Sandbox) -> Option<String> {
    let real = std::env::var_os("CHAOS_TEST_MINISIGN")?;
    let dir = sandbox.root.path().join("real");
    fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(&real, dir.join("minisign")).unwrap();
    Some(format!(
        "{}:{}",
        dir.display(),
        path_without_openssl(sandbox)
    ))
}

#[test]
fn the_real_minisign_lets_a_good_release_through_and_stops_a_bad_one() {
    let sandbox = Sandbox::new();
    let Some(path) = real_minisign_path(&sandbox) else {
        eprintln!("skipped: CHAOS_TEST_MINISIGN does not name a minisign");
        return;
    };
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    let run = sandbox.run(&script, &server.base(), &["--yes"], &path);
    assert!(run.status, "{}", run.text);
    assert_eq!(
        fs::read(sandbox.dir().join("chaos")).unwrap(),
        fixture(ASSET)
    );

    let bad_signature = signature_with(2, |line| {
        let index = line.len() - 10;
        let to = if line.as_bytes()[index] == b'A' {
            'B'
        } else {
            'A'
        };
        swap_char(line, index, to)
    });
    let mut changed_listing = fixture("SHA256SUMS");
    changed_listing.extend_from_slice(format!("{}  chaos-extra\n", "0".repeat(64)).as_bytes());
    let refusals = [
        ("SHA256SUMS.minisig", bad_signature),
        ("SHA256SUMS", changed_listing),
        ("SHA256SUMS.minisig", fixture("other.minisig")),
    ];
    for (name, body) in refusals {
        let sandbox = Sandbox::new();
        let path = real_minisign_path(&sandbox).unwrap();
        let server = Server::release(&[(name, body)]);
        let script = sandbox.script(&test_key());
        let run = sandbox.run(&script, &server.base(), &["--yes"], &path);
        assert!(
            !run.status,
            "{name} should have been refused:\n{}",
            run.text
        );
        assert!(run.text.contains("minisign refused"), "{}", run.text);
        assert!(!sandbox.placed(), "{}", run.text);
        assert!(sandbox.log().is_empty(), "{}", run.text);
    }
}

#[test]
fn a_minisign_that_refuses_stops_the_install() {
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    sandbox.fake(
        "minisign",
        "#!/bin/sh\necho 'Signature verification failed' >&2\nexit 1\n",
    );
    let run = sandbox.run(&script, &server.base(), &["--yes"], &sandbox.default_path());
    assert!(!run.status, "{}", run.text);
    assert!(!sandbox.placed());
    assert!(sandbox.log().is_empty());
}

#[test]
fn with_minisign_the_trusted_comment_is_still_read_and_checked() {
    let sandbox = Sandbox::new();
    let server = Server::release(&[("SHA256SUMS.minisig", fixture("odd.minisig"))]);
    let script = sandbox.script(&test_key());
    // A minisign that passes everything, so only the comment check can stop this.
    sandbox.fake("minisign", "#!/bin/sh\nexit 0\n");
    let run = sandbox.run(&script, &server.base(), &["--yes"], &sandbox.default_path());
    assert!(!run.status, "{}", run.text);
    assert!(run.text.contains("chaos v3.0.0-rc.1"), "{}", run.text);
    assert!(!sandbox.placed());
}

#[test]
fn an_unknown_platform_offers_from_source() {
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    sandbox.fake(
        "uname",
        "#!/bin/sh\ncase \"$1\" in -s) echo FreeBSD ;; -m) echo amd64 ;; esac\n",
    );
    let run = sandbox.run(&script, &server.base(), &["--yes"], &sandbox.default_path());
    assert!(!run.status, "{}", run.text);
    assert!(run.text.contains("FreeBSD"), "{}", run.text);
    assert!(run.text.contains("--from-source"), "{}", run.text);
    assert!(server.hits().is_empty());
}

#[test]
fn from_source_without_cargo_says_how_to_get_rust() {
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    let run = sandbox.run(
        &script,
        &server.base(),
        &["--from-source", "--yes"],
        &sandbox.default_path(),
    );
    assert!(!run.status, "{}", run.text);
    assert!(run.text.contains("https://rustup.rs"), "{}", run.text);
    assert!(server.hits().is_empty());
}

/// A fake `git` that records its arguments and makes the folder `clone` names, and a fake
/// `cargo` that records its arguments and puts the stand-in binary where `--root` says.
fn fake_build_tools(sandbox: &Sandbox) {
    let log = sandbox.root.path().join("calls");
    // `ls-remote` prints the file `tags`, as `git ls-remote --tags` would list the source.
    let tags = sandbox.root.path().join("tags");
    sandbox.fake(
        "git",
        &format!(
            "#!/bin/sh\nprintf 'git %s\\n' \"$*\" >> '{log}'\n\
             if [ \"$1\" = ls-remote ]; then cat '{tags}' 2>/dev/null; exit 0; fi\n\
             for last; do :; done\nmkdir -p \"$last\"\n",
            log = log.display(),
            tags = tags.display()
        ),
    );
    let stand_in = Path::new(FIXTURES).join(ASSET);
    sandbox.fake(
        "cargo",
        &format!(
            "#!/bin/sh\nprintf 'cargo %s\\n' \"$*\" >> '{log}'\nroot=\"\"\n\
             while [ $# -gt 0 ]; do [ \"$1\" = --root ] && root=$2; shift; done\n\
             mkdir -p \"$root/bin\"\ncp '{stand_in}' \"$root/bin/chaos\"\n",
            log = log.display(),
            stand_in = stand_in.display()
        ),
    );
}

/// What `git ls-remote --tags` lists for a source with releases: out of order, with a peeled
/// line, a pre-release and a tag that is no release version.
const TAGS: &str = "1111111111111111111111111111111111111111\trefs/tags/v1.2.0
2222222222222222222222222222222222222222\trefs/tags/v1.10.0
3333333333333333333333333333333333333333\trefs/tags/v1.10.0^{}
4444444444444444444444444444444444444444\trefs/tags/v1.9.3
5555555555555555555555555555555555555555\trefs/tags/v2.0.0-rc1
6666666666666666666666666666666666666666\trefs/tags/v3.0
";

fn from_source(args: &[&str]) -> (Sandbox, Run) {
    let sandbox = Sandbox::new();
    fake_build_tools(&sandbox);
    fs::write(sandbox.root.path().join("tags"), TAGS).unwrap();
    // The committed script, with no key: building from source needs none.
    let path = sandbox.default_path();
    let run = sandbox.run(Path::new(SCRIPT), "", args, &path);
    (sandbox, run)
}

#[test]
fn from_source_clones_the_github_repository_by_default() {
    let (sandbox, run) = from_source(&["--from-source", "--yes"]);
    assert!(run.status, "{}", run.text);
    let log = sandbox.log();
    assert_eq!(
        log[0],
        "git ls-remote --tags -- https://github.com/AraneaDev/chaos refs/tags/v*"
    );
    // The newest release, not the default branch.
    assert!(
        log[1].starts_with(
            "git clone --quiet --depth 1 --branch v1.10.0 -- https://github.com/AraneaDev/chaos "
        ),
        "{log:?}"
    );
    assert!(run.text.contains("Chaos v1.10.0"), "{}", run.text);
    assert!(log[2].starts_with("cargo install --locked"), "{log:?}");
    assert_eq!(log[3..], ["check", "setup --yes"]);
    assert!(sandbox.placed());
}

/// Chaos is installed when setup has left something, and setup has said what.
#[test]
fn only_a_setup_that_could_not_go_on_fails_the_install() {
    for (setup, install) in [(0, 0), (2, 0), (1, 1), (143, 143)] {
        let sandbox = Sandbox::new();
        fake_build_tools(&sandbox);
        fs::write(sandbox.root.path().join("tags"), TAGS).unwrap();
        let chaos = format!("[ \"$1\" = setup ] || exit 0; echo what setup says; exit {setup}");
        sandbox.fake(
            "cargo",
            &format!(
                "#!/bin/sh\nwhile [ $# -gt 0 ]; do [ \"$1\" = --root ] && root=$2; shift; done\n\
                 mkdir -p \"$root/bin\"\nprintf '#!/bin/sh\\n%s\\n' '{chaos}' > \"$root/bin/chaos\"\n\
                 chmod +x \"$root/bin/chaos\"\n"
            ),
        );
        let args = ["--from-source", "--yes"];
        let run = sandbox.run(Path::new(SCRIPT), "", &args, &sandbox.default_path());
        assert_eq!(run.code, Some(install), "{setup}: {}", run.text);
        assert!(run.text.contains("what setup says"), "{}", run.text);
    }
}

#[test]
fn from_source_with_a_version_clones_that_tag_without_listing() {
    let (sandbox, run) = from_source(&["--from-source", "--version", "v1.2.0", "--yes"]);
    assert!(run.status, "{}", run.text);
    let log = sandbox.log();
    assert!(
        log[0].starts_with("git clone --quiet --depth 1 --branch v1.2.0 -- "),
        "{log:?}"
    );
}

#[test]
fn a_repository_without_a_release_tag_is_refused() {
    let sandbox = Sandbox::new();
    fake_build_tools(&sandbox);
    let url = "https://example.invalid/fork/chaos.git";
    let run = sandbox.run(
        Path::new(SCRIPT),
        "",
        &["--from-source", "--source", url, "--yes"],
        &sandbox.default_path(),
    );
    assert!(!run.status, "{}", run.text);
    assert!(run.text.contains("has no release tag"), "{}", run.text);
    assert!(run.text.contains("--version"), "{}", run.text);
    assert!(
        !sandbox
            .log()
            .iter()
            .any(|line| line.starts_with("git clone")),
        "{:?}",
        sandbox.log()
    );
    assert!(!sandbox.placed());
}

#[test]
fn source_takes_a_git_url_as_it_is() {
    let url = "https://example.invalid/fork/chaos.git";
    let (sandbox, run) = from_source(&["--from-source", "--source", url, "--yes"]);
    assert!(run.status, "{}", run.text);
    assert!(
        sandbox.log()[1].starts_with(&format!(
            "git clone --quiet --depth 1 --branch v1.10.0 -- {url} "
        )),
        "{:?}",
        sandbox.log()
    );
}

#[test]
fn source_takes_a_local_folder_as_a_file_url() {
    let sandbox = Sandbox::new();
    fake_build_tools(&sandbox);
    let checkout = sandbox.root.path().join("checkout");
    fs::create_dir_all(&checkout).unwrap();
    // A path with `..` in it, which the script resolves: git takes a local path only as a URL
    // when `--depth` is to count.
    let given = sandbox.root.path().join("tmp/../checkout");
    let run = sandbox.run(
        Path::new(SCRIPT),
        "",
        &[
            "--from-source",
            "--source",
            given.to_str().unwrap(),
            "--yes",
        ],
        &sandbox.default_path(),
    );
    assert!(run.status, "{}", run.text);
    let real = checkout.canonicalize().unwrap();
    // It has no release tag, so its HEAD is built, and the answer says so.
    assert!(
        sandbox.log()[1].starts_with(&format!(
            "git clone --quiet --depth 1 -- file://{} ",
            real.display()
        )),
        "{:?}",
        sandbox.log()
    );
    assert!(run.text.contains("has no release tag"), "{}", run.text);
    assert!(run.text.contains("built from its HEAD"), "{}", run.text);
    assert!(sandbox.placed());
}

#[test]
fn a_local_folder_with_release_tags_builds_the_newest() {
    let sandbox = Sandbox::new();
    fake_build_tools(&sandbox);
    fs::write(sandbox.root.path().join("tags"), TAGS).unwrap();
    let checkout = sandbox.root.path().join("checkout");
    fs::create_dir_all(&checkout).unwrap();
    let run = sandbox.run(
        Path::new(SCRIPT),
        "",
        &[
            "--from-source",
            "--source",
            checkout.to_str().unwrap(),
            "--yes",
        ],
        &sandbox.default_path(),
    );
    assert!(run.status, "{}", run.text);
    assert!(
        sandbox.log()[1].starts_with("git clone --quiet --depth 1 --branch v1.10.0 -- file://"),
        "{:?}",
        sandbox.log()
    );
}

#[test]
fn source_without_from_source_is_refused() {
    let (sandbox, run) = from_source(&["--source", "https://example.invalid/x", "--yes"]);
    assert!(!run.status, "{}", run.text);
    assert!(
        run.text.contains("--source only goes with --from-source"),
        "{}",
        run.text
    );
    assert!(sandbox.log().is_empty(), "{:?}", sandbox.log());
}

#[test]
fn source_needs_a_value() {
    let (sandbox, run) = from_source(&["--from-source", "--source"]);
    assert!(!run.status, "{}", run.text);
    assert!(run.text.contains("--source needs"), "{}", run.text);
    assert!(sandbox.log().is_empty(), "{:?}", sandbox.log());
}

/// The PATH advice is the installer's own only when it leaves setup for later, which it does
/// with no terminal and no `--yes`: setup gives the same advice when it runs. A run with no
/// terminal needs `setsid`.
fn no_terminal() -> bool {
    let there = Path::new("/usr/bin/setsid").exists();
    if !there {
        eprintln!("skipped: no setsid to take the terminal away");
    }
    there
}

#[test]
fn a_folder_not_on_the_path_gets_the_line_to_add() {
    if no_openssl_3() {
        return;
    }
    if !no_terminal() {
        return;
    }
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    let run = sandbox.run(&script, &server.base(), &[], &sandbox.default_path());
    assert!(run.status, "{}", run.text);
    let line = format!("export PATH=\"{}:$PATH\"", sandbox.dir().display());
    assert!(run.text.contains(&line), "{}", run.text);
}

#[test]
fn a_chosen_folder_on_the_path_gets_no_line() {
    if no_openssl_3() {
        return;
    }
    if !no_terminal() {
        return;
    }
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    let dir = sandbox.dir();
    let path = format!("{}:{}", dir.display(), sandbox.default_path());
    let dir_text = dir.display().to_string();
    let run = sandbox.run(&script, &server.base(), &["--dir", &dir_text], &path);
    assert!(run.status, "{}", run.text);
    assert!(!run.text.contains("export PATH"), "{}", run.text);
    assert!(sandbox.placed());
}

#[test]
fn another_chaos_earlier_on_the_path_is_named() {
    if no_openssl_3() {
        return;
    }
    if !no_terminal() {
        return;
    }
    let sandbox = Sandbox::new();
    let server = Server::release(&[]);
    let script = sandbox.script(&test_key());
    sandbox.fake("chaos", "#!/bin/sh\nexit 0\n");
    let path = format!("{}:{}", sandbox.default_path(), sandbox.dir().display());
    let run = sandbox.run(&script, &server.base(), &[], &path);
    assert!(run.status, "{}", run.text);
    let other = sandbox.fakes().join("chaos").display().to_string();
    assert!(run.text.contains(&other), "{}", run.text);
    assert!(!run.text.contains("export PATH"), "{}", run.text);
}

#[test]
fn it_never_calls_sudo() {
    // Every run above checks that the fake sudo was not called; this checks the text, so a
    // path that no test reaches cannot call it either.
    let text = fs::read_to_string(SCRIPT).unwrap();
    assert!(!text.contains("sudo"), "install.sh mentions sudo");
}

#[test]
fn shellcheck_finds_nothing() {
    let Ok(output) = Command::new("shellcheck")
        .args(["-s", "sh", SCRIPT])
        .output()
    else {
        eprintln!("skipped: shellcheck is not installed");
        return;
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn the_asset_names_in_the_script_match_the_release_module() {
    let text = fs::read_to_string(SCRIPT).unwrap();
    let mut patterns = BTreeSet::new();
    for line in text.lines() {
        let line = line.trim();
        let Some((cases, rest)) = line.split_once(") asset=") else {
            continue;
        };
        let asset = rest.trim_end_matches(";;").trim();
        if cases == "*" && asset == "\"\"" {
            continue;
        }
        for case in cases.split('|').map(str::trim) {
            let (os, arch) = case.split_once(':').unwrap();
            let os = match os {
                "Linux" => "linux",
                "Darwin" => "macos",
                other => panic!("unexpected system {other}"),
            };
            let arch = if arch == "arm64" { "aarch64" } else { arch };
            assert_eq!(asset_name(os, arch), Some(asset), "{case}");
            patterns.insert(case.to_string());
        }
    }
    let want: BTreeSet<String> = [
        "Linux:x86_64",
        "Linux:aarch64",
        "Linux:arm64",
        "Darwin:arm64",
        "Darwin:x86_64",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(patterns, want);
    assert_eq!(text.matches("asset=chaos-").count(), 4);
}
