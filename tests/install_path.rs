//! The whole path a new user takes, with real binaries: `install.sh` piped into `sh` as
//! `curl | sh` does, `chaos check`, `chaos setup --yes`, `chaos self-update` to a newer release
//! and `chaos uninstall --yes`, which leaves the home as it was apart from the `.bak` files.
//! Then `install.sh --from-source` builds Chaos from this checkout.
//!
//! Ignored by default, because it builds Chaos twice in release mode, which takes many minutes
//! and a lot of memory. Run it on its own:
//!
//! ```text
//! cargo test --test install_path -- --ignored
//! ```
//!
//! `CHAOS_INSTALL_PATH_TARGET` names the cargo target folder for both builds (default
//! `target/install-path`), so a second run only builds the `chaos` crate again. Both builds use
//! the release profile with `opt-level = 0`: at the full level the `chaos` crate alone needs
//! more than 2.5 GB to compile, and a binary that runs these commands needs no speed. The build from
//! source clones the last commit of this checkout, not the files as they are on disk. It needs
//! OpenSSL 3, which signs the test release with a key made for this run and checks it in
//! `install.sh`, and `setsid`, so the installer has no terminal to ask on. Nothing leaves the
//! loopback address: cargo runs offline and takes its crates from the cache.

use chaos::release::{asset_name, checked, parse_key};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Instant;

const CHECKOUT: &str = env!("CARGO_MANIFEST_DIR");
const KEY_LINE: &str = "RELEASE_KEY=\"\"";
const MARKER: &[u8] = b"\nchaos install_path: release 2\n";

/// A `claude` that keeps its state, and a log of every call, in the folder `{state}`, outside
/// the home that is compared. The same answers as the fake in `tests/setup.rs`.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
s='{state}'
mkdir -p "$s"
printf '%s\n' "$*" >> "$s/log"
case "$1 $2" in
  "mcp add")
    if [ -f "$s/mcp-chaos" ]; then echo "MCP server chaos already exists in user config" >&2; exit 1; fi
    shift 2; printf '%s\n' "$*" > "$s/mcp-chaos"; echo "Added stdio MCP server chaos" ;;
  "mcp get")
    if [ -f "$s/mcp-chaos" ]; then echo "chaos:"; echo "  Command: $(cat "$s/mcp-chaos")"
    else echo "No MCP server named \"$3\". Run \`claude mcp add\` to add one." >&2; exit 1; fi ;;
  "mcp remove") rm -f "$s/mcp-chaos"; echo "Removed MCP server chaos" ;;
  "plugin marketplace")
    case "$3" in
      list) cat "$s/marketplaces" 2>/dev/null; true ;;
      add) echo aranea >> "$s/marketplaces"; echo "Successfully added marketplace: aranea" ;;
    esac ;;
  "plugin install") echo "Plugin \"chaos\" not found in marketplace \"aranea\"" >&2; exit 1 ;;
  "plugin list") true ;;
esac
"#;

const DESKTOP: &str = "{\n  \"mcpServers\": {\n    \"other\": {\n      \"command\": \"/usr/bin/other\"\n    }\n  },\n  \"theme\": \"dark\"\n}\n";

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Runs `openssl` with `args` in `dir`, and gives its stdout.
fn openssl(dir: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("openssl, which signs the test release");
    assert!(
        output.status.success(),
        "openssl {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// A minisign key pair made with OpenSSL for this run only. The secret half is a file in the
/// run's temporary folder and goes with it.
struct Signer {
    dir: PathBuf,
    id: [u8; 8],
    public: String,
}

impl Signer {
    fn new(dir: &Path) -> Signer {
        fs::create_dir_all(dir).unwrap();
        openssl(
            dir,
            &["genpkey", "-algorithm", "ed25519", "-out", "key.pem"],
        );
        let der = openssl(
            dir,
            &["pkey", "-in", "key.pem", "-pubout", "-outform", "DER"],
        );
        let raw = &der[der.len() - 32..];
        let mut id = [0u8; 8];
        id.copy_from_slice(&Sha256::digest(raw)[..8]);
        let mut key = b"Ed".to_vec();
        key.extend_from_slice(&id);
        key.extend_from_slice(raw);
        Signer {
            dir: dir.to_path_buf(),
            id,
            public: base64(&key),
        }
    }

    fn ed25519(&self, message: &[u8]) -> Vec<u8> {
        fs::write(self.dir.join("message"), message).unwrap();
        openssl(
            &self.dir,
            &[
                "pkeyutl", "-sign", "-inkey", "key.pem", "-rawin", "-in", "message",
            ],
        )
    }

    /// What `minisign -S -t comment` writes: a prehashed signature over the BLAKE2b-512 hash
    /// of `file`, and a global signature over that signature and the trusted comment.
    fn sign(&self, file: &[u8], comment: &str) -> Vec<u8> {
        fs::write(self.dir.join("file"), file).unwrap();
        let hash = openssl(&self.dir, &["dgst", "-blake2b512", "-binary", "file"]);
        let signature = self.ed25519(&hash);
        let mut line = b"ED".to_vec();
        line.extend_from_slice(&self.id);
        line.extend_from_slice(&signature);
        let mut global = signature.clone();
        global.extend_from_slice(comment.as_bytes());
        let global = self.ed25519(&global);
        format!(
            "untrusted comment: signature from a key made for one test run\n{}\ntrusted comment: {comment}\n{}\n",
            base64(&line),
            base64(&global)
        )
        .into_bytes()
    }
}

/// The three files of one release, checked with Chaos's own check before they are served, so a
/// mistake in the signer shows here and not as a refusal further on.
fn release(signer: &Signer, asset: &str, bytes: &[u8], version: &str) -> Vec<(String, Vec<u8>)> {
    let sums = format!("{}  {asset}\n", hex(&Sha256::digest(bytes))).into_bytes();
    let signature = signer.sign(&sums, &format!("chaos {version}"));
    checked(
        &sums,
        &signature,
        &parse_key(&signer.public).unwrap(),
        asset,
        bytes,
    )
    .expect("the test release passes Chaos's own check");
    vec![
        ("SHA256SUMS".into(), sums),
        ("SHA256SUMS.minisig".into(), signature),
        (asset.into(), bytes.to_vec()),
    ]
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An HTTP/1.1 server on 127.0.0.1 that answers one request per connection from a fixed table.
fn serve(routes: HashMap<String, Vec<u8>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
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
            let reply = match routes.get(&path) {
                Some(body) => {
                    let mut out = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .into_bytes();
                    out.extend_from_slice(body);
                    out
                }
                None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            };
            let _ = stream.write_all(&reply);
        }
    });
    port
}

/// Every file and folder below `dir`, with its bytes, and the target of every link.
fn tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for item in fs::read_dir(&folder).unwrap() {
            let path = item.unwrap().path();
            let name = path.strip_prefix(dir).unwrap().to_path_buf();
            let meta = path.symlink_metadata().unwrap();
            if meta.file_type().is_symlink() {
                let target = fs::read_link(&path).unwrap();
                files.push((name, format!("-> {}", target.display()).into_bytes()));
            } else if meta.is_dir() {
                files.push((name, b"/".to_vec()));
                stack.push(path);
            } else {
                files.push((name, fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

fn without_backups(files: &[(PathBuf, Vec<u8>)]) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|(path, _)| !path.to_string_lossy().contains(".bak"))
        .map(|(path, bytes)| path.join(format!("#{}", hex(&Sha256::digest(bytes)))))
        .collect()
}

/// The machine of one run: a home with Claude Desktop and Cursor, a fake `claude` outside it,
/// a code folder and a TMPDIR.
struct Machine {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

struct Ran {
    ok: bool,
    text: String,
}

impl Machine {
    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn binary(&self) -> PathBuf {
        self.home().join(".local/bin/chaos")
    }

    fn path(&self) -> String {
        format!(
            "{}:{}:/usr/bin:/bin",
            self.home().join(".local/bin").display(),
            self.root.join("fake").display()
        )
    }

    fn command(&self, program: &Path, path: &str) -> Command {
        let mut command = if Path::new("/usr/bin/setsid").exists() {
            let mut command = Command::new("/usr/bin/setsid");
            command.arg("-w").arg(program);
            command
        } else {
            Command::new(program)
        };
        command
            .env_clear()
            .env("HOME", self.home())
            .env("TMPDIR", self.root.join("tmp"))
            .env("PATH", path)
            .current_dir(self.root.join("code"))
            .stdin(Stdio::null());
        command
    }

    fn run(&self, mut command: Command, stdin: Option<&[u8]>) -> Ran {
        let started = Instant::now();
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        if stdin.is_some() {
            command.stdin(Stdio::piped());
        }
        let mut child = command.spawn().unwrap();
        if let Some(bytes) = stdin {
            child.stdin.take().unwrap().write_all(bytes).unwrap();
        }
        let output = child.wait_with_output().unwrap();
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&output.stderr));
        eprintln!(
            "--- {command:?} ({:.1} s)\n{text}",
            started.elapsed().as_secs_f64()
        );
        let left: Vec<_> = fs::read_dir(self.root.join("tmp"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "TMPDIR not cleaned: {left:?}\n{text}");
        Ran {
            ok: output.status.success(),
            text,
        }
    }

    fn chaos(&self, args: &[&str], release_url: Option<&str>) -> Ran {
        let mut command = self.command(&self.binary(), &self.path());
        command.args(args);
        if let Some(url) = release_url {
            command.env("CHAOS_RELEASE_URL", url);
        }
        self.run(command, None)
    }

    fn claude_log(&self) -> String {
        fs::read_to_string(self.root.join("claude-state/log")).unwrap_or_default()
    }
}

/// Builds Chaos in release mode with `key` as its release key, into `target`. From a copy of the
/// sources in `folder`, because this checkout has the real key in `release/minisign.pub`.
fn build(folder: &Path, target: &Path, key: &str) -> Vec<u8> {
    let started = Instant::now();
    fs::create_dir(folder).unwrap();
    let copied = Command::new("cp")
        .arg("-R")
        .args(["Cargo.toml", "Cargo.lock", "rust-toolchain.toml"])
        .args(["build.rs", "src", "release"])
        .arg(folder)
        .current_dir(CHECKOUT)
        .status()
        .unwrap();
    assert!(copied.success(), "the sources could not be copied");
    fs::write(folder.join("release/minisign.pub"), format!("{key}\n")).unwrap();
    let status = Command::new(env!("CARGO"))
        .args([
            "build",
            "--release",
            "--locked",
            "--offline",
            "--bin",
            "chaos",
        ])
        .current_dir(folder)
        .env("CARGO_TARGET_DIR", target)
        .env("CARGO_PROFILE_RELEASE_OPT_LEVEL", "0")
        .status()
        .unwrap();
    assert!(status.success(), "the build with the test key failed");
    eprintln!(
        "--- built Chaos with the test key ({:.0} s)",
        started.elapsed().as_secs_f64()
    );
    fs::read(target.join("release/chaos")).unwrap()
}

#[test]
#[ignore = "builds Chaos twice in release mode; run with --ignored"]
fn install_set_up_update_and_uninstall_leave_the_home_as_it_was_and_from_source_builds() {
    let started = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let machine = Machine { _dir: dir, root };
    let root = &machine.root;
    for folder in [
        "home/.config/Claude",
        "home/.cursor",
        // Most homes have it. install.sh makes it when it is not there, and nothing takes the
        // folder away again, so a home without it would keep an empty one.
        "home/.local/bin",
        "fake",
        "tmp",
        "code",
    ] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    let desktop = machine
        .home()
        .join(".config/Claude/claude_desktop_config.json");
    fs::write(&desktop, DESKTOP).unwrap();
    let claude = root.join("fake/claude");
    fs::write(
        &claude,
        FAKE_CLAUDE.replace("{state}", &root.join("claude-state").display().to_string()),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    let found = Command::new("/bin/sh")
        .args(["-c", "command -v claude"])
        .env_clear()
        .env("PATH", machine.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&found.stdout).trim(),
        claude.to_str().unwrap(),
        "the only claude on the path is the fake"
    );

    // Two releases signed with a key made for this run, and a binary built to trust it.
    let signer = Signer::new(&root.join("signer"));
    let target = std::env::var_os("CHAOS_INSTALL_PATH_TARGET")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(CHECKOUT).join("target/install-path"));
    let first = build(&root.join("sources"), &target, &signer.public);
    let mut second = first.clone();
    second.extend_from_slice(MARKER);
    let asset = asset_name(std::env::consts::OS, std::env::consts::ARCH)
        .expect("a platform with a release binary");
    let ours = format!("v{}", env!("CARGO_PKG_VERSION"));
    let newer = format!(
        "v{}.0.0",
        env!("CARGO_PKG_VERSION_MAJOR").parse::<u64>().unwrap() + 1
    );
    let mut routes = HashMap::new();
    for (folder, bytes, version) in [("r1", &first, &ours), ("r2", &second, &newer)] {
        for (name, body) in release(&signer, asset, bytes, version) {
            routes.insert(format!("/{folder}/{name}"), body);
        }
    }
    let port = serve(routes);
    let release_1 = format!("http://127.0.0.1:{port}/r1");
    let release_2 = format!("http://127.0.0.1:{port}/r2");

    let before = tree(&machine.home());

    // install.sh as `curl ... | sh` runs it: the script on stdin, no arguments, no terminal.
    let text = fs::read_to_string(Path::new(CHECKOUT).join("install.sh")).unwrap();
    assert_eq!(text.matches(KEY_LINE).count(), 1);
    let script = text.replacen(KEY_LINE, &format!("RELEASE_KEY=\"{}\"", signer.public), 1);
    let mut command = machine.command(Path::new("/bin/sh"), &machine.path());
    command
        .args(["-s", "--"])
        .env("CHAOS_RELEASE_URL", &release_1);
    let ran = machine.run(command, Some(script.as_bytes()));
    assert!(ran.ok, "{}", ran.text);
    assert!(ran.text.contains(&format!("({ours})")), "{}", ran.text);
    assert!(ran.text.contains("chaos setup"), "{}", ran.text);
    assert_eq!(fs::read(machine.binary()).unwrap(), first);
    let names: Vec<_> = fs::read_dir(machine.home().join(".local/bin"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["chaos"]);

    let ran = machine.chaos(&["check"], None);
    assert!(ran.ok, "{}", ran.text);

    let code = root.join("code");
    let ran = machine.chaos(
        &["setup", "--yes", "--code-folder", code.to_str().unwrap()],
        None,
    );
    assert!(ran.ok, "{}", ran.text);
    let binary = machine.binary().display().to_string();
    assert!(
        machine
            .claude_log()
            .contains(&format!("mcp add --scope user chaos -- {binary} mcp")),
        "{}",
        machine.claude_log()
    );
    let entry: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&desktop).unwrap()).unwrap();
    assert_eq!(entry["mcpServers"]["chaos"]["command"], binary.as_str());
    let cursor = fs::read_to_string(machine.home().join(".cursor/mcp.json")).unwrap();
    assert!(cursor.contains(&binary), "{cursor}");

    let ran = machine.chaos(&["self-update"], Some(&release_2));
    assert!(ran.ok, "{}", ran.text);
    assert_eq!(
        fs::read(machine.binary()).unwrap(),
        second,
        "release 2 is in place"
    );
    assert!(
        ran.text.contains(&format!("now {}", &newer[1..])),
        "{}",
        ran.text
    );
    // Release 2 is the bytes of release 1 and a marker, so it still says it is the version in
    // Cargo.toml, and a second self-update would replace it again. That it runs is the point.
    let ran = machine.chaos(&["--version"], None);
    assert!(ran.ok, "{}", ran.text);

    let ran = machine.chaos(&["uninstall", "--yes"], None);
    assert!(ran.ok, "{}", ran.text);
    assert!(!machine.binary().exists(), "{}", ran.text);
    assert!(
        machine
            .claude_log()
            .contains("mcp remove --scope user chaos"),
        "{}",
        machine.claude_log()
    );
    let after = tree(&machine.home());
    assert_eq!(without_backups(&after), without_backups(&before));
    let backups: Vec<_> = after
        .iter()
        .filter(|(path, _)| path.to_string_lossy().contains(".bak"))
        .map(|(path, _)| path.clone())
        .collect();
    eprintln!("--- the home after uninstall is as before, apart from {backups:?}");
    assert_eq!(
        fs::read_to_string(desktop.with_file_name("claude_desktop_config.json.bak")).unwrap(),
        DESKTOP
    );

    // From source: a clone of this checkout, built offline with the cargo that runs this test.
    let toolchain = Path::new(env!("CARGO")).parent().unwrap();
    let real_home = std::env::var_os("HOME").expect("HOME");
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(&real_home).join(".cargo"));
    let built = root.join("built");
    // A clone without tags, so the installer builds its HEAD, the commit under test, and not
    // the newest release tag of this checkout.
    let source = root.join("source");
    let cloned = Command::new("git")
        .args(["clone", "--quiet", "--no-tags", "--depth", "1"])
        .arg(format!("file://{CHECKOUT}"))
        .arg(&source)
        .env("HOME", machine.home())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        cloned.status.success(),
        "{}",
        String::from_utf8_lossy(&cloned.stderr)
    );
    let path = format!(
        "{}:{}:/usr/bin:/bin",
        root.join("fake").display(),
        toolchain.display()
    );
    let mut command = machine.command(Path::new("/bin/sh"), &path);
    command
        .arg(Path::new(CHECKOUT).join("install.sh"))
        .args(["--from-source", "--source"])
        .arg(&source)
        .arg("--dir")
        .arg(&built)
        .env("CARGO_HOME", cargo_home)
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_PROFILE_RELEASE_OPT_LEVEL", "0")
        .env("CARGO_TARGET_DIR", &target);
    // The machine's limit on parallel jobs, which the cleared environment would drop.
    if let Some(jobs) = std::env::var_os("CARGO_BUILD_JOBS") {
        command.env("CARGO_BUILD_JOBS", jobs);
    }
    let ran = machine.run(command, None);
    assert!(ran.ok, "{}", ran.text);
    assert!(ran.text.contains("built from its HEAD"), "{}", ran.text);
    let mut version = Command::new(built.join("chaos"));
    version.arg("--version").env_clear();
    let output = version.output().unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{said}");
    assert!(said.contains(env!("CARGO_PKG_VERSION")), "{said}");
    eprintln!(
        "--- the whole path took {:.0} s",
        started.elapsed().as_secs_f64()
    );
}
