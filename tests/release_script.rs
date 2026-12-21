//! `scripts/release.sh`, run on a copy of the files it needs, with a fake `minisign` and a fake
//! `gh` that log their arguments. Nothing here signs for real or talks to GitHub, and the
//! repository itself is never changed.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const KEY_LINE: &str = "RELEASE_KEY=\"\"";

/// The throwaway test key that the installer tests use, standing in for `release/minisign.pub`.
fn public_key() -> String {
    fs::read_to_string(Path::new(ROOT).join("tests/fixtures/release/install/install.pub")).unwrap()
}

const FAKE_MINISIGN: &str = r#"#!/bin/sh
{ printf 'minisign'; for a in "$@"; do printf ' [%s]' "$a"; done; echo; } >> "$FAKE_LOG"
sign=no m="" t=""
while [ $# -gt 0 ]; do
    case "$1" in
        -S) sign=yes ;;
        -m) m=$2; shift ;;
        -t) t=$2; shift ;;
    esac
    shift
done
if [ "$sign" = yes ]; then
    printf 'untrusted comment: fake\nRUfakesignature\ntrusted comment: %s\nfakeglobal\n' "$t" > "$m.minisig"
    exit 0
fi
exit "${FAKE_VERIFY:-0}"
"#;

const FAKE_GH: &str = r#"#!/bin/sh
{ printf 'gh'; for a in "$@"; do printf ' [%s]' "$a"; done; echo; } >> "$FAKE_LOG"
case "$1 $2" in
    "release view") printf '%s\n' "${FAKE_DRAFT:-true}" ;;
    "release download")
        dir=.
        while [ $# -gt 0 ]; do
            case "$1" in --dir | -D) dir=$2; shift ;; esac
            shift
        done
        cp "$FAKE_SUMS" "$dir/SHA256SUMS" ;;
    "release upload")
        shift 3
        while [ $# -gt 0 ]; do
            case "$1" in
                -R) shift ;;
                -*) ;;
                *) cp "$1" "$FAKE_UPLOADS/" ;;
            esac
            shift
        done ;;
esac
"#;

const SUMS: &str = "\
1111111111111111111111111111111111111111111111111111111111111111  chaos-x86_64-linux
2222222222222222222222222222222222222222222222222222222222222222  chaos-aarch64-linux
3333333333333333333333333333333333333333333333333333333333333333  chaos-aarch64-macos
4444444444444444444444444444444444444444444444444444444444444444  chaos-x86_64-macos
";

/// A copy of the files the script reads, as a git repository with the release tag, plus a HOME
/// with the default key, the fakes, and a folder for what was uploaded.
struct Release {
    _temp: tempfile::TempDir,
    /// The temporary folder with every link resolved, as the script sees its own folder with
    /// `pwd -P`. On macOS the temporary folder is under /var, a link to /private/var.
    root: PathBuf,
}

struct Run {
    status: bool,
    text: String,
}

impl Release {
    fn new() -> Release {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let release = Release { _temp: temp, root };
        for dir in [
            "repo/scripts",
            "repo/release",
            "home/.minisign",
            "fake",
            "uploads",
        ] {
            fs::create_dir_all(release.path(dir)).unwrap();
        }
        for file in ["scripts/release.sh", "install.sh", "Cargo.toml"] {
            fs::copy(Path::new(ROOT).join(file), release.repo().join(file)).unwrap();
        }
        fs::write(release.repo().join("release/minisign.pub"), public_key()).unwrap();
        fs::write(release.default_key(), "not a real key\n").unwrap();
        fs::write(release.path("SHA256SUMS"), SUMS).unwrap();
        for (name, body) in [("minisign", FAKE_MINISIGN), ("gh", FAKE_GH)] {
            let path = release.path("fake").join(name);
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        release.git(&["init", "-q"]);
        release.git(&["add", "."]);
        release.git(&["commit", "-q", "-m", "release"]);
        release.git(&["tag", VERSION]);
        release
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn repo(&self) -> PathBuf {
        self.path("repo")
    }

    fn default_key(&self) -> PathBuf {
        self.path("home/.minisign/chaos.key")
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(self.repo())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "AraneaDev")
            .env(
                "GIT_AUTHOR_EMAIL",
                "12177132+AraneaDev@users.noreply.github.com",
            )
            .env("GIT_COMMITTER_NAME", "AraneaDev")
            .env(
                "GIT_COMMITTER_EMAIL",
                "12177132+AraneaDev@users.noreply.github.com",
            )
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// Runs the script in the copy with `args`, typing `typed` when it asks.
    fn run(&self, args: &[&str], typed: &str, env: &[(&str, &str)]) -> Run {
        let mut child = Command::new("/bin/sh")
            .arg(self.repo().join("scripts/release.sh"))
            .args(args)
            .current_dir(self.repo())
            .env_clear()
            .env("HOME", self.path("home"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("fake").display()),
            )
            .env("TMPDIR", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("FAKE_LOG", self.path("log"))
            .env("FAKE_SUMS", self.path("SHA256SUMS"))
            .env("FAKE_UPLOADS", self.path("uploads"))
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(typed.as_bytes());
        let output = child.wait_with_output().unwrap();
        Run {
            status: output.status.success(),
            text: format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        }
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn calls(&self, tool: &str) -> Vec<String> {
        self.log()
            .into_iter()
            .filter(|line| line.starts_with(&format!("{tool} ")))
            .collect()
    }

    fn published(&self) -> bool {
        self.calls("gh").iter().any(|call| call.contains("[edit]"))
    }

    fn uploaded(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.path("uploads").join(name)).ok()
    }
}

/// Every call to gh names the repository, so none of them depends on the folder it runs in.
fn assert_every_gh_call_names_the_repository(release: &Release) {
    let gh = release.calls("gh");
    assert!(!gh.is_empty());
    for call in &gh {
        assert!(call.contains(" [-R] [AraneaDev/chaos]"), "{call}");
    }
}

fn typed_version() -> String {
    format!("{VERSION}\n")
}

#[test]
fn it_signs_with_the_version_as_trusted_comment_and_publishes_once_the_version_is_typed() {
    let release = Release::new();
    let run = release.run(&[VERSION], &typed_version(), &[]);
    assert!(run.status, "{}", run.text);

    let minisign = release.calls("minisign");
    assert_eq!(minisign.len(), 2, "{minisign:?}");
    let key = release.default_key();
    assert!(
        minisign[0].starts_with(&format!("minisign [-S] [-s] [{}] [-m] [", key.display())),
        "{}",
        minisign[0]
    );
    assert!(
        minisign[0].ends_with(&format!("/SHA256SUMS] [-t] [chaos {VERSION}]")),
        "{}",
        minisign[0]
    );
    assert!(
        minisign[1].starts_with("minisign [-Vm] ["),
        "{}",
        minisign[1]
    );
    let public = release.repo().join("release/minisign.pub");
    assert!(
        minisign[1].contains(&format!("[-p] [{}]", public.display())),
        "{}",
        minisign[1]
    );

    let signature = release.uploaded("SHA256SUMS.minisig").expect("a signature");
    assert_eq!(
        signature.lines().nth(2),
        Some(format!("trusted comment: chaos {VERSION}").as_str())
    );

    // The uploaded installer is the repository copy with only the key line filled in.
    let ours = fs::read_to_string(Path::new(ROOT).join("install.sh")).unwrap();
    let filled = release.uploaded("install.sh").expect("an installer");
    let key_line = format!("RELEASE_KEY=\"{}\"", public_key().lines().nth(1).unwrap());
    let ours_lines: Vec<&str> = ours.lines().collect();
    let filled_lines: Vec<&str> = filled.lines().collect();
    assert_eq!(ours_lines.len(), filled_lines.len());
    let differ: Vec<(&str, &str)> = ours_lines
        .iter()
        .zip(&filled_lines)
        .filter(|(a, b)| a != b)
        .map(|(a, b)| (*a, *b))
        .collect();
    assert_eq!(differ, [(KEY_LINE, key_line.as_str())]);
    assert_eq!(ours.ends_with('\n'), filled.ends_with('\n'));
    // The copy in the repository stays empty.
    let copy = fs::read_to_string(release.repo().join("install.sh")).unwrap();
    assert_eq!(copy, ours);

    let gh = release.calls("gh");
    let last = gh.last().unwrap();
    assert_eq!(
        last,
        &format!("gh [release] [edit] [{VERSION}] [-R] [AraneaDev/chaos] [--draft=false]")
    );
    let upload = gh
        .iter()
        .position(|call| call.contains("[upload]"))
        .unwrap();
    assert!(upload < gh.len() - 1);
    assert_every_gh_call_names_the_repository(&release);
    assert!(!run.text.contains('\u{2014}'));
}

#[test]
fn the_installer_comes_from_the_tag_not_the_working_tree() {
    let release = Release::new();
    let tagged = fs::read_to_string(release.repo().join("install.sh")).unwrap();
    // Edits after the tag, with a second key line, which the tag copy does not have.
    let edited = format!("{tagged}echo changed after the tag\n{KEY_LINE}\n");
    fs::write(release.repo().join("install.sh"), &edited).unwrap();
    let run = release.run(&[VERSION], &typed_version(), &[]);
    assert!(run.status, "{}", run.text);
    let filled = release.uploaded("install.sh").expect("an installer");
    let key_line = format!("RELEASE_KEY=\"{}\"", public_key().lines().nth(1).unwrap());
    assert_eq!(filled, tagged.replacen(KEY_LINE, &key_line, 1));
    assert!(!filled.contains("changed after the tag"), "{filled}");
    assert_eq!(
        fs::read_to_string(release.repo().join("install.sh")).unwrap(),
        edited
    );
}

#[test]
fn a_tag_whose_installer_has_no_empty_key_line_is_refused() {
    let release = Release::new();
    let tagged = fs::read_to_string(release.repo().join("install.sh")).unwrap();
    fs::write(
        release.repo().join("install.sh"),
        tagged.replacen(KEY_LINE, "RELEASE_KEY=\"filled by hand\"", 1),
    )
    .unwrap();
    release.git(&["commit", "-q", "-a", "-m", "fill the key by hand"]);
    release.git(&["tag", "-f", VERSION]);
    // The working tree has the empty line again; the tag does not.
    fs::write(release.repo().join("install.sh"), &tagged).unwrap();
    let run = release.run(&[VERSION], &typed_version(), &[]);
    refused_before_anything(&release, &run, "at the tag");
}

#[test]
fn a_key_given_with_key_is_used() {
    let release = Release::new();
    let key = release.path("elsewhere.key");
    fs::write(&key, "not a real key\n").unwrap();
    let run = release.run(
        &[VERSION, "--key", key.to_str().unwrap()],
        &typed_version(),
        &[],
    );
    assert!(run.status, "{}", run.text);
    assert!(
        release.calls("minisign")[0].contains(&format!("[-s] [{}]", key.display())),
        "{:?}",
        release.log()
    );
}

/// Asserts the run refused before it signed or asked GitHub anything, saying `says`.
fn refused_before_anything(release: &Release, run: &Run, says: &str) {
    assert!(!run.status, "it should have refused:\n{}", run.text);
    assert!(
        run.text.contains(says),
        "expected {says:?} in:\n{}",
        run.text
    );
    assert!(release.log().is_empty(), "{:?}", release.log());
}

#[test]
fn a_key_inside_the_repository_is_refused() {
    let release = Release::new();
    let inside = release.repo().join("release/chaos.key");
    fs::write(&inside, "not a real key\n").unwrap();
    let run = release.run(
        &[VERSION, "--key", inside.to_str().unwrap()],
        &typed_version(),
        &[],
    );
    refused_before_anything(&release, &run, "inside the repository");

    // Also when the path only reaches it through a link, or relative to the repository.
    let link = release.path("link.key");
    std::os::unix::fs::symlink(&inside, &link).unwrap();
    let run = release.run(
        &[VERSION, "--key", link.to_str().unwrap()],
        &typed_version(),
        &[],
    );
    refused_before_anything(&release, &run, "inside the repository");
    let run = release.run(
        &[VERSION, "--key", "release/chaos.key"],
        &typed_version(),
        &[],
    );
    refused_before_anything(&release, &run, "inside the repository");
}

#[test]
fn a_missing_key_is_refused() {
    let release = Release::new();
    fs::remove_file(release.default_key()).unwrap();
    let run = release.run(&[VERSION], &typed_version(), &[]);
    refused_before_anything(&release, &run, "chaos.key");
}

#[test]
fn a_wrong_typed_version_does_not_publish() {
    let release = Release::new();
    let run = release.run(&[VERSION], "v9.9.9\n", &[]);
    assert!(!run.status, "{}", run.text);
    assert!(!release.published(), "{:?}", release.log());
    assert!(run.text.contains("not published"), "{}", run.text);
    assert_every_gh_call_names_the_repository(&release);

    // Nothing typed at all, as when there is no terminal.
    let release = Release::new();
    let run = release.run(&[VERSION], "", &[]);
    assert!(!run.status, "{}", run.text);
    assert!(!release.published(), "{:?}", release.log());
}

#[test]
fn a_signature_that_does_not_verify_is_not_uploaded() {
    let release = Release::new();
    let run = release.run(&[VERSION], &typed_version(), &[("FAKE_VERIFY", "1")]);
    assert!(!run.status, "{}", run.text);
    let gh = release.calls("gh");
    assert!(gh.iter().all(|call| !call.contains("[upload]")), "{gh:?}");
    assert!(!release.published());
    assert!(release.uploaded("SHA256SUMS.minisig").is_none());
}

#[test]
fn a_missing_public_key_is_refused() {
    let release = Release::new();
    fs::remove_file(release.repo().join("release/minisign.pub")).unwrap();
    let run = release.run(&[VERSION], &typed_version(), &[]);
    refused_before_anything(&release, &run, "release/minisign.pub");
}

#[test]
fn a_version_that_is_not_the_crate_version_or_not_tagged_is_refused() {
    let release = Release::new();
    let run = release.run(&["v99.0.0"], "v99.0.0\n", &[]);
    refused_before_anything(&release, &run, "Cargo.toml");
    let run = release.run(&["1.2.3"], "1.2.3\n", &[]);
    refused_before_anything(&release, &run, "vX.Y.Z");

    release.git(&["tag", "-d", VERSION]);
    let run = release.run(&[VERSION], &typed_version(), &[]);
    refused_before_anything(&release, &run, "tag");
}

#[test]
fn a_release_that_is_no_draft_is_not_signed_again() {
    let release = Release::new();
    let run = release.run(&[VERSION], &typed_version(), &[("FAKE_DRAFT", "false")]);
    assert!(!run.status, "{}", run.text);
    assert!(run.text.contains("draft"), "{}", run.text);
    assert_every_gh_call_names_the_repository(&release);
    assert!(release.calls("minisign").is_empty(), "{:?}", release.log());
    assert!(!release.published());
}
