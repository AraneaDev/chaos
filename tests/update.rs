//! `self-update` against a release on a local HTTP server, signed with the test key in
//! `tests/fixtures/release/update`. No test leaves the loopback address.

use chaos::release::{PublicKey, ReleaseError, parse_key};
use chaos::update::{Outcome, Request, UpdateError, Version, self_update};
use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/release/update");
const ASSET: &str = "chaos-x86_64-linux";
const OLD: &[u8] = b"the old chaos binary\n";

fn fixture(name: &str) -> Vec<u8> {
    fs::read(Path::new(FIXTURES).join(name)).unwrap()
}

fn key() -> PublicKey {
    parse_key(&String::from_utf8(fixture("update.pub")).unwrap()).unwrap()
}

#[derive(Clone)]
enum Reply {
    Body(Vec<u8>),
    Redirect(String),
}

/// A tiny HTTP/1.1 server on 127.0.0.1 that answers one request per connection from a fixed
/// table, and records every path it was asked for.
struct Server {
    port: u16,
    hits: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start(routes: HashMap<String, Reply>) -> Server {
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
                let head_and_body = match routes.get(&path) {
                    Some(Reply::Body(body)) => {
                        let mut out = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        out.extend_from_slice(body);
                        out
                    }
                    Some(Reply::Redirect(to)) => format!(
                        "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n\
                         Connection: close\r\n\r\n"
                    )
                    .into_bytes(),
                    None => {
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_vec()
                    }
                };
                let _ = stream.write_all(&head_and_body);
            }
        });
        Server { port, hits }
    }

    /// The fixture release under `/r`, with `changes` laid over it.
    fn release(changes: &[(&str, Reply)]) -> Server {
        let mut routes = HashMap::new();
        for name in ["SHA256SUMS", "SHA256SUMS.minisig", ASSET] {
            routes.insert(format!("/r/{name}"), Reply::Body(fixture(name)));
        }
        for (path, reply) in changes {
            routes.insert((*path).to_string(), reply.clone());
        }
        Server::start(routes)
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}/r", self.port)
    }

    fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }

    fn asked_for_asset(&self) -> bool {
        self.hits().iter().any(|path| path.ends_with(ASSET))
    }
}

/// A folder with an old `chaos` in it.
fn install() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("chaos");
    fs::write(&binary, OLD).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    (dir, binary)
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn update(
    server_base: &str,
    binary: &Path,
    current: &str,
    check_only: bool,
) -> Result<Outcome, UpdateError> {
    let key = key();
    self_update(&Request {
        key: &key,
        base_url: server_base,
        binary,
        asset: ASSET,
        current,
        check_only,
    })
}

/// Old binary still in place, byte for byte, and nothing else left in its folder.
fn untouched(binary: &Path) {
    assert_eq!(fs::read(binary).unwrap(), OLD);
    assert_eq!(
        names_in(binary.parent().unwrap()),
        vec!["chaos".to_string()]
    );
}

/// Starts `program`, a copy of Chaos that waits for its client, retrying while another test's fork
/// still holds the file open for writing. A copy of `sleep` stops on a system where all such tools
/// are one program that goes by its name.
fn spawn_retrying(program: &Path) -> Child {
    for _ in 0..50 {
        match Command::new(program)
            .arg("mcp")
            .stdin(Stdio::piped())
            .spawn()
        {
            Ok(child) => return child,
            Err(err) if err.raw_os_error() == Some(libc::ETXTBSY) => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(err) => panic!("cannot start {}: {err}", program.display()),
        }
    }
    panic!("{} stayed busy", program.display());
}

#[test]
fn a_newer_release_replaces_the_binary_and_the_running_one_keeps_running() {
    let server = Server::release(&[]);
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("chaos");
    fs::copy(env!("CARGO_BIN_EXE_chaos"), &binary).unwrap();
    let mut running = spawn_retrying(&binary);

    let outcome = update(&server.base(), &binary, "1.9.9", false).unwrap();

    assert!(
        matches!(&outcome, Outcome::Replaced { from, to, .. }
            if *from == Version(1, 9, 9) && *to == Version(2, 0, 0)),
        "{outcome:?}"
    );
    assert_eq!(fs::read(&binary).unwrap(), fixture(ASSET));
    let mode = fs::metadata(&binary).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
    assert_eq!(names_in(dir.path()), vec!["chaos".to_string()]);
    assert!(
        running.try_wait().unwrap().is_none(),
        "the running copy stopped when its file was replaced"
    );
    running.kill().unwrap();
    running.wait().unwrap();
}

#[test]
fn the_same_version_is_current_and_nothing_is_downloaded() {
    let server = Server::release(&[]);
    let (_dir, binary) = install();
    let outcome = update(&server.base(), &binary, "2.0.0", false).unwrap();
    assert!(
        matches!(outcome, Outcome::Current { latest } if latest == Version(2, 0, 0)),
        "{outcome:?}"
    );
    untouched(&binary);
    assert!(!server.asked_for_asset(), "{:?}", server.hits());
}

#[test]
fn an_older_signed_release_is_not_installed() {
    let server = Server::release(&[]);
    let (_dir, binary) = install();
    let outcome = update(&server.base(), &binary, "2.0.1", false).unwrap();
    assert!(matches!(outcome, Outcome::Current { .. }), "{outcome:?}");
    untouched(&binary);
    assert!(!server.asked_for_asset(), "{:?}", server.hits());
}

#[test]
fn a_bad_signature_leaves_the_old_binary() {
    let mut sums = fixture("SHA256SUMS");
    sums[0] ^= 1;
    let server = Server::release(&[("/r/SHA256SUMS", Reply::Body(sums))]);
    let (_dir, binary) = install();
    let err = update(&server.base(), &binary, "1.9.9", false).unwrap_err();
    assert!(
        matches!(err, UpdateError::Release(ReleaseError::Signature(_))),
        "{err}"
    );
    untouched(&binary);
    assert!(!server.asked_for_asset(), "{:?}", server.hits());
}

#[test]
fn a_bad_checksum_leaves_the_old_binary() {
    let mut asset = fixture(ASSET);
    asset[0] ^= 1;
    let server = Server::release(&[(&format!("/r/{ASSET}"), Reply::Body(asset))]);
    let (_dir, binary) = install();
    let err = update(&server.base(), &binary, "1.9.9", false).unwrap_err();
    assert!(
        matches!(err, UpdateError::Release(ReleaseError::Checksum { .. })),
        "{err}"
    );
    untouched(&binary);
}

#[test]
fn a_trusted_comment_in_another_form_is_refused() {
    let server = Server::release(&[("/r/SHA256SUMS.minisig", Reply::Body(fixture("odd.minisig")))]);
    let (_dir, binary) = install();
    let err = update(&server.base(), &binary, "1.9.9", false).unwrap_err();
    assert!(err.to_string().contains("chaos v2.0.0-rc.1"), "{err}");
    untouched(&binary);
    assert!(!server.asked_for_asset());
}

#[test]
fn a_missing_file_is_named_and_changes_nothing() {
    let server = Server::release(&[]);
    let (_dir, binary) = install();
    let base = format!("http://127.0.0.1:{}/nothing-here", server.port);
    let err = update(&base, &binary, "1.9.9", false).unwrap_err();
    assert!(err.to_string().contains("404"), "{err}");
    assert!(
        err.to_string().contains("/nothing-here/SHA256SUMS"),
        "{err}"
    );
    untouched(&binary);
}

#[test]
fn a_folder_it_cannot_write_is_refused_before_anything_is_fetched() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root can write any folder");
        return;
    }
    let server = Server::release(&[]);
    let (dir, binary) = install();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    let result = update(&server.base(), &binary, "1.9.9", false);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let err = result.unwrap_err();
    let text = err.to_string();
    assert!(text.contains(&dir.path().display().to_string()), "{text}");
    assert!(text.contains("ermission denied"), "{text}");
    untouched(&binary);
    assert!(server.hits().is_empty(), "{:?}", server.hits());
}

#[test]
fn a_binary_a_package_manager_owns_is_refused_naming_it() {
    let server = Server::release(&[]);
    for (path, manager) in [
        ("/usr/bin/chaos", "system package manager"),
        ("/opt/homebrew/bin/chaos", "Homebrew"),
        ("/usr/local/Cellar/chaos/2.0.0/bin/chaos", "Homebrew"),
        ("/nix/store/abc-chaos-2.0.0/bin/chaos", "Nix"),
        ("/snap/chaos/12/bin/chaos", "snap"),
    ] {
        let err = update(&server.base(), Path::new(path), "1.9.9", false).unwrap_err();
        assert!(err.to_string().contains(manager), "{path}: {err}");
    }
    // A link is followed first: this one looks like a private install, but points into
    // `/usr/bin`.
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("chaos");
    let real = (fs::read_dir("/usr/bin").unwrap())
        .map(|entry| entry.unwrap())
        .find(|entry| entry.file_type().unwrap().is_file())
        .unwrap();
    std::os::unix::fs::symlink(real.path(), &link).unwrap();
    let err = update(&server.base(), &link, "1.9.9", true).unwrap_err();
    assert!(err.to_string().contains("system package manager"), "{err}");
    assert!(server.hits().is_empty(), "{:?}", server.hits());
}

#[test]
fn check_only_says_there_is_a_newer_one_and_changes_nothing() {
    let server = Server::release(&[]);
    let (_dir, binary) = install();
    let outcome = update(&server.base(), &binary, "1.9.9", true).unwrap();
    assert!(
        matches!(outcome, Outcome::Available { latest } if latest == Version(2, 0, 0)),
        "{outcome:?}"
    );
    untouched(&binary);
    assert!(!server.asked_for_asset(), "{:?}", server.hits());
}

#[test]
fn a_redirect_on_the_same_host_is_followed() {
    let server = Server::start({
        let mut routes = HashMap::new();
        for name in ["SHA256SUMS", "SHA256SUMS.minisig", ASSET] {
            routes.insert(
                format!("/r/{name}"),
                Reply::Redirect(format!("/files/{name}")),
            );
            routes.insert(format!("/files/{name}"), Reply::Body(fixture(name)));
        }
        routes
    });
    let (_dir, binary) = install();
    let outcome = update(&server.base(), &binary, "1.9.9", false).unwrap();
    assert!(matches!(outcome, Outcome::Replaced { .. }), "{outcome:?}");
    assert_eq!(fs::read(&binary).unwrap(), fixture(ASSET));
}

#[test]
fn a_redirect_to_another_host_is_refused() {
    let server = Server::release(&[]);
    let elsewhere = format!("http://localhost:{}/r/SHA256SUMS", server.port);
    let server2 = Server::release(&[("/r/SHA256SUMS", Reply::Redirect(elsewhere))]);
    let (_dir, binary) = install();
    let err = update(&server2.base(), &binary, "1.9.9", false).unwrap_err();
    assert!(err.to_string().contains("localhost"), "{err}");
    untouched(&binary);
    assert!(server.hits().is_empty(), "{:?}", server.hits());
}

#[test]
fn plain_http_is_refused_off_this_machine_before_any_connection() {
    let (_dir, binary) = install();
    let err = update("http://example.com/r", &binary, "1.9.9", false).unwrap_err();
    assert!(err.to_string().contains("https"), "{err}");
    untouched(&binary);
}

/// This build has no `release/minisign.pub`, so the command line refuses before it goes online.
#[test]
fn the_command_refuses_without_a_release_key_and_goes_nowhere() {
    if chaos::release::RELEASE_KEY.is_some() {
        eprintln!("skipped: this build has a release key");
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!(
        "http://127.0.0.1:{}/r",
        listener.local_addr().unwrap().port()
    );
    let exe = env!("CARGO_BIN_EXE_chaos");
    let before = fs::read(exe).unwrap();
    // A home of its own, so the real settings are never read.
    let home = tempfile::tempdir().unwrap();
    for args in [&["self-update"][..], &["self-update", "--check"][..]] {
        let output = Command::new(exe)
            .args(args)
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join(".config"))
            .current_dir(home.path())
            .env("CHAOS_RELEASE_URL", &base)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(
            stderr.contains("release/minisign.pub"),
            "{args:?}: {stderr}"
        );
    }
    match listener.accept() {
        Err(err) if err.kind() == ErrorKind::WouldBlock => {}
        other => panic!("something connected: {other:?}"),
    }
    assert_eq!(fs::read(exe).unwrap(), before);
}

/// A settings file that cannot be read does not stop the update that may fix it: self-update
/// gets as far as the release key, and still goes nowhere.
#[test]
fn the_command_runs_with_a_settings_file_that_cannot_be_read() {
    if chaos::release::RELEASE_KEY.is_some() {
        eprintln!("skipped: this build has a release key");
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!(
        "http://127.0.0.1:{}/r",
        listener.local_addr().unwrap().port()
    );
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".config");
    fs::create_dir_all(config.join("chaos")).unwrap();
    fs::write(config.join("chaos/config.toml"), "this is [[ not toml\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_chaos"))
        .args(["self-update", "--check"])
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", &config)
        .current_dir(home.path())
        .env("CHAOS_RELEASE_URL", &base)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("release/minisign.pub"), "{stderr}");
    assert!(!stderr.contains("config.toml"), "{stderr}");
    match listener.accept() {
        Err(err) if err.kind() == ErrorKind::WouldBlock => {}
        other => panic!("something connected: {other:?}"),
    }
}
