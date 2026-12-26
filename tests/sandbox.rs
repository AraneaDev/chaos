//! The sandbox copies a project the way a real audit would, and the original must come out
//! of every test exactly as it went in.

mod common;

use chaos::project::Project;
use chaos::sandbox::Sandbox;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

struct World {
    _tmp: TempDir,
    base: PathBuf,
    cache: PathBuf,
}

impl World {
    fn new() -> World {
        // Short on purpose: a socket path in the runtime folder is limited to about 100
        // bytes on macOS, and the default temporary folder there is far longer.
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let cache = base.join("k");
        fs::create_dir_all(base.join("repo")).unwrap();
        World {
            _tmp: tmp,
            base,
            cache,
        }
    }

    fn repo(&self) -> PathBuf {
        self.base.join("repo")
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.base.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn project(&self, root: &str, file: &str) -> Project {
        Project {
            copy_root: self.repo(),
            root: self.base.join(root),
            file: self.base.join(file),
            python: PathBuf::from("python3"),
            python_version: (3, 14),
            pytest_version: (9, 0),
            plugins: vec![],
            notes: vec![],
        }
    }

    fn default_project(&self) -> Project {
        self.write("repo/pkg/mod.py", "x = 1\n");
        self.project("repo", "repo/pkg/mod.py")
    }

    fn create(&self, project: &Project, exclude: &[&str]) -> Sandbox {
        let exclude: Vec<String> = exclude.iter().map(|s| s.to_string()).collect();
        Sandbox::create_in(project, &exclude, &self.cache).unwrap()
    }

    fn try_create(
        &self,
        project: &Project,
        exclude: &[&str],
    ) -> Result<Sandbox, chaos::project::SetupError> {
        let exclude: Vec<String> = exclude.iter().map(|s| s.to_string()).collect();
        Sandbox::create_in(project, &exclude, &self.cache)
    }
}

/// A fingerprint of everything below `path`: names, kinds, modes, contents, link texts.
fn fingerprint(path: &Path) -> u64 {
    let mut hasher = DefaultHasher::new();
    walk(path, Path::new(""), &mut hasher);
    hasher.finish()
}

fn walk(dir: &Path, rel: &Path, hasher: &mut DefaultHasher) {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    for name in names {
        let path = dir.join(&name);
        let rel = rel.join(&name);
        let meta = fs::symlink_metadata(&path).unwrap();
        rel.hash(hasher);
        (meta.mode()).hash(hasher);
        if meta.file_type().is_symlink() {
            fs::read_link(&path).unwrap().hash(hasher);
        } else if meta.is_dir() {
            walk(&path, &rel, hasher);
        } else if meta.is_file() {
            fs::read(&path).unwrap().hash(hasher);
            meta.nlink().hash(hasher);
        }
    }
}

/// Folders the way Chaos makes its own: owner only, whatever the umask of the test run.
fn make_private_dirs(path: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
}

fn sandbox_dir(world: &World) -> PathBuf {
    world.cache.join("chaos/sandboxes")
}

#[test]
fn copies_files_and_modes() {
    let w = World::new();
    let project = w.default_project();
    let tool = w.write("repo/bin/tool.sh", "#!/bin/sh\n");
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let readonly = w.write("repo/ro.txt", "fixed");
    fs::set_permissions(&readonly, fs::Permissions::from_mode(0o444)).unwrap();
    let before = fingerprint(&w.repo());
    let sandbox = w.create(&project, &[]);
    assert_eq!(
        fs::read_to_string(sandbox.root().join("pkg/mod.py")).unwrap(),
        "x = 1\n"
    );
    let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(sandbox.root().join("bin/tool.sh")), 0o755);
    assert_eq!(mode(sandbox.root().join("ro.txt")), 0o444);
    assert_ne!(sandbox.root(), w.repo());
    assert_eq!(fingerprint(&w.repo()), before);
}

const ALWAYS_LEFT_OUT: [&str; 9] = [
    ".git",
    ".hg",
    "node_modules",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".nox",
];

#[test]
fn leaves_out_the_listed_folders() {
    let w = World::new();
    let project = w.default_project();
    for dir in ALWAYS_LEFT_OUT {
        w.write(&format!("repo/{dir}/f.txt"), "x");
    }
    w.write("repo/pkg/__pycache__/f.txt", "x");
    w.write("repo/deep/er/node_modules/f.txt", "x");
    w.write("repo/mine/f.txt", "x");
    let sandbox = w.create(&project, &["mine"]);
    for dir in ALWAYS_LEFT_OUT {
        assert!(!sandbox.root().join(dir).exists(), "{dir}");
    }
    for gone in ["pkg/__pycache__", "deep/er/node_modules", "mine"] {
        assert!(!sandbox.root().join(gone).exists(), "{gone}");
    }
    assert!(sandbox.root().join("deep/er").is_dir());
}

#[test]
fn environments_and_build_folders_are_recognised_by_what_they_hold() {
    let w = World::new();
    let project = w.default_project();
    // Left out: a folder with pyvenv.cfg whatever its name, and a target with a cache tag.
    w.write("repo/.venv/pyvenv.cfg", "home = /usr\n");
    w.write("repo/envs/py314/pyvenv.cfg", "home = /usr\n");
    w.write("repo/envs/py314/lib/x.py", "x");
    w.write(
        "repo/target/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    w.write("repo/target/debug/out", "x");
    // Copied: the same names as packages.
    w.write("repo/myapp/target/__init__.py", "t = 1\n");
    w.write("repo/myapp/venv/__init__.py", "v = 1\n");
    w.write("repo/myapp/.venv/__init__.py", "v = 1\n");
    let sandbox = w.create(&project, &[]);
    for gone in [".venv", "envs/py314", "target"] {
        assert!(!sandbox.root().join(gone).exists(), "{gone}");
    }
    assert!(sandbox.root().join("envs").is_dir());
    for kept in [
        "myapp/target/__init__.py",
        "myapp/venv/__init__.py",
        "myapp/.venv/__init__.py",
    ] {
        assert!(sandbox.root().join(kept).exists(), "{kept}");
    }
}

#[test]
fn exclude_matches_whole_names() {
    let w = World::new();
    let project = w.default_project();
    w.write("repo/logic.py", "a");
    w.write("repo/log/x.py", "b");
    w.write("repo/src/log", "c");
    w.write("repo/gen/out/a.py", "d");
    w.write("repo/out/a.py", "e");
    w.write("repo/other/gen/out/a.py", "f");
    let sandbox = w.create(&project, &["log", "gen/out"]);
    assert!(sandbox.root().join("logic.py").exists());
    assert!(!sandbox.root().join("log").exists());
    assert!(!sandbox.root().join("src/log").exists());
    assert!(!sandbox.root().join("gen/out").exists());
    assert!(sandbox.root().join("gen").is_dir());
    assert!(sandbox.root().join("out/a.py").exists());
    assert!(!sandbox.root().join("other/gen/out").exists());
}

#[test]
fn root_may_lie_deeper_than_the_copy() {
    let w = World::new();
    w.write("repo/sub/proj/mod.py", "y = 2\n");
    w.write("repo/shared/lib.py", "z\n");
    let project = w.project("repo/sub/proj", "repo/sub/proj/mod.py");
    let sandbox = w.create(&project, &[]);
    assert!(sandbox.root().ends_with("sub/proj"));
    assert!(sandbox.root().join("mod.py").exists());
    let shared = sandbox.root().join("../../shared/lib.py");
    assert!(shared.exists());
    assert_eq!(
        sandbox.path_of(&w.repo().join("sub/proj/mod.py")),
        sandbox.root().join("mod.py")
    );
}

#[test]
fn inner_links_point_into_the_copy() {
    let w = World::new();
    let project = w.default_project();
    w.write("repo/real/data.txt", "data");
    symlink(w.repo().join("real/data.txt"), w.repo().join("abs_link")).unwrap();
    symlink("real/data.txt", w.repo().join("rel_link")).unwrap();
    symlink("../real", w.repo().join("pkg/dir_link")).unwrap();
    // A chain: first -> second -> real file.
    symlink("real/data.txt", w.repo().join("second")).unwrap();
    symlink(w.repo().join("second"), w.repo().join("first")).unwrap();
    let before = fingerprint(&w.repo());
    let sandbox = w.create(&project, &[]);
    let root = sandbox.root().canonicalize().unwrap();
    for link in ["abs_link", "rel_link", "first", "second", "pkg/dir_link"] {
        let resolved = sandbox.root().join(link).canonicalize().unwrap();
        assert!(resolved.starts_with(&root), "{link} leads to {resolved:?}");
    }
    assert_eq!(
        fs::read_to_string(sandbox.root().join("first")).unwrap(),
        "data"
    );
    assert!(
        sandbox
            .root()
            .join("pkg/dir_link/data.txt")
            .canonicalize()
            .unwrap()
            .starts_with(&root)
    );
    // The link is still a link, and a relative one stays relative.
    let kept = fs::read_link(sandbox.root().join("rel_link")).unwrap();
    assert!(kept.is_relative());
    assert_eq!(fingerprint(&w.repo()), before);
}

#[test]
fn links_to_outside_keep_their_place() {
    let w = World::new();
    let project = w.default_project();
    w.write("shared/outside.txt", "out");
    w.write("shared/dir/inner.txt", "in");
    symlink(w.base.join("shared/outside.txt"), w.repo().join("abs_out")).unwrap();
    symlink("../shared/outside.txt", w.repo().join("rel_out")).unwrap();
    symlink("../../shared/dir", w.repo().join("pkg/dir_out")).unwrap();
    let sandbox = w.create(&project, &[]);
    let outside = w.base.join("shared").canonicalize().unwrap();
    for link in ["abs_out", "rel_out"] {
        let resolved = sandbox.root().join(link).canonicalize().unwrap();
        assert_eq!(resolved, outside.join("outside.txt"), "{link}");
    }
    assert_eq!(
        sandbox.root().join("pkg/dir_out").canonicalize().unwrap(),
        outside.join("dir")
    );
}

#[test]
fn broken_links_are_copied_as_they_are() {
    let w = World::new();
    let project = w.default_project();
    symlink("missing/target", w.repo().join("dangling")).unwrap();
    symlink(w.base.join("nowhere"), w.repo().join("dangling_abs")).unwrap();
    symlink("loop_b", w.repo().join("loop_a")).unwrap();
    symlink("loop_a", w.repo().join("loop_b")).unwrap();
    let sandbox = w.create(&project, &[]);
    assert_eq!(
        fs::read_link(sandbox.root().join("dangling")).unwrap(),
        PathBuf::from("missing/target")
    );
    assert_eq!(
        fs::read_link(sandbox.root().join("dangling_abs")).unwrap(),
        w.base.join("nowhere")
    );
    assert_eq!(
        fs::read_link(sandbox.root().join("loop_a")).unwrap(),
        PathBuf::from("loop_b")
    );
}

#[test]
fn links_to_their_own_parents_are_not_followed() {
    let w = World::new();
    let project = w.default_project();
    symlink(".", w.repo().join("pkg/self")).unwrap();
    symlink("..", w.repo().join("pkg/up")).unwrap();
    symlink(w.repo(), w.repo().join("pkg/everything")).unwrap();
    let sandbox = w.create(&project, &[]);
    for link in ["self", "up", "everything"] {
        let path = sandbox.root().join("pkg").join(link);
        assert!(
            fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
    let root = sandbox.root().canonicalize().unwrap();
    assert!(
        sandbox
            .root()
            .join("pkg/everything")
            .canonicalize()
            .unwrap()
            .starts_with(&root)
    );
}

#[test]
fn links_to_folders_that_are_not_copied_point_to_the_original() {
    let w = World::new();
    let project = w.default_project();
    w.write("repo/.venv/pyvenv.cfg", "home = /usr\n");
    w.write("repo/.venv/lib/site.py", "s");
    w.write("repo/node_modules/dep/index.js", "j");
    symlink("node_modules/dep", w.repo().join("dep")).unwrap();
    symlink(".venv/lib", w.repo().join("libs_rel")).unwrap();
    symlink(w.repo().join(".venv"), w.repo().join("libs_abs")).unwrap();
    let sandbox = w.create(&project, &[]);
    let original = w.repo().join(".venv").canonicalize().unwrap();
    assert_eq!(
        sandbox.root().join("libs_rel").canonicalize().unwrap(),
        original.join("lib")
    );
    assert_eq!(
        sandbox.root().join("libs_abs").canonicalize().unwrap(),
        original
    );
    assert_eq!(
        sandbox.root().join("dep").canonicalize().unwrap(),
        w.repo().join("node_modules/dep").canonicalize().unwrap()
    );
}

#[test]
fn replacing_a_file_never_changes_the_original() {
    let w = World::new();
    let project = w.default_project();
    let target = w.write("repo/real/target.py", "t = 1\n");
    symlink("../real/target.py", w.repo().join("pkg/linked.py")).unwrap();
    fs::hard_link(&target, w.repo().join("hard.py")).unwrap();
    symlink(w.base.join("shared.py"), w.repo().join("out.py")).unwrap();
    w.write("shared.py", "outside\n");
    symlink(".venv/lib", w.repo().join("viaenv")).unwrap();
    w.write("repo/.venv/pyvenv.cfg", "home = /usr\n");
    w.write("repo/.venv/lib/e.py", "env\n");
    let before_repo = fingerprint(&w.repo());
    let before_shared = fs::read(w.base.join("shared.py")).unwrap();
    let sandbox = w.create(&project, &[]);
    for rel in [
        "pkg/mod.py",
        "pkg/linked.py",
        "hard.py",
        "out.py",
        "real/target.py",
    ] {
        sandbox
            .replace_file(&w.repo().join(rel), "changed = True\n")
            .unwrap();
        let copy = sandbox.path_of(&w.repo().join(rel));
        assert_eq!(
            fs::read_to_string(&copy).unwrap(),
            "changed = True\n",
            "{rel}"
        );
        assert!(
            !fs::symlink_metadata(&copy)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::symlink_metadata(&copy).unwrap().nlink(), 1, "{rel}");
    }
    // Through a link to a folder that was not copied the write would reach the original.
    let through = w.repo().join("viaenv/e.py");
    assert!(sandbox.replace_file(&through, "bad\n").is_err());
    assert_eq!(fingerprint(&w.repo()), before_repo);
    assert_eq!(fs::read(w.base.join("shared.py")).unwrap(), before_shared);
}

#[test]
fn replace_file_keeps_the_mode_and_refuses_outside_paths() {
    let w = World::new();
    let project = w.default_project();
    let script = w.write("repo/run.py", "a\n");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let outside = w.write("elsewhere/x.py", "o\n");
    let sandbox = w.create(&project, &[]);
    sandbox.replace_file(&script, "b\n").unwrap();
    let copy = sandbox.path_of(&script);
    assert_eq!(
        fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert!(sandbox.replace_file(&outside, "z\n").is_err());
    let sneaky = w.repo().join("../elsewhere/x.py");
    assert!(sandbox.replace_file(&sneaky, "z\n").is_err());
    assert!(sandbox.replace_file(&w.repo(), "z\n").is_err());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "o\n");
}

#[test]
fn replace_file_works_in_a_folder_without_write_permission() {
    let w = World::new();
    let project = w.default_project();
    w.write("repo/locked/a.py", "a\n");
    fs::set_permissions(w.repo().join("locked"), fs::Permissions::from_mode(0o555)).unwrap();
    let sandbox = w.create(&project, &[]);
    sandbox
        .replace_file(&w.repo().join("locked/a.py"), "b\n")
        .unwrap();
    let copy = sandbox.path_of(&w.repo().join("locked/a.py"));
    assert_eq!(fs::read_to_string(&copy).unwrap(), "b\n");
    let dir_mode = fs::metadata(copy.parent().unwrap())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(dir_mode & 0o777, 0o555);
    drop(sandbox);
    fs::set_permissions(w.repo().join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn is_deleted_on_drop() {
    let w = World::new();
    let project = w.default_project();
    w.write("repo/locked/inner/a.py", "a\n");
    fs::set_permissions(
        w.repo().join("locked/inner"),
        fs::Permissions::from_mode(0o555),
    )
    .unwrap();
    fs::set_permissions(w.repo().join("locked"), fs::Permissions::from_mode(0o500)).unwrap();
    let sandbox = w.create(&project, &[]);
    let folder = sandbox.root().parent().unwrap().to_path_buf();
    let runtime = sandbox.runtime_dir().to_path_buf();
    assert!(folder.exists());
    assert!(runtime.exists());
    drop(sandbox);
    assert!(!folder.exists());
    assert!(!runtime.exists());
    fs::set_permissions(w.repo().join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(
        w.repo().join("locked/inner"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
}

#[test]
fn the_sandbox_is_private_and_the_runtime_folder_is_outside_the_copy() {
    let w = World::new();
    let project = w.default_project();
    let sandbox = w.create(&project, &[]);
    let outer = sandbox.runtime_dir().parent().unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(outer), 0o700);
    assert_eq!(mode(sandbox.runtime_dir()), 0o700);
    assert!(sandbox.runtime_dir().is_dir());
    assert!(!sandbox.runtime_dir().starts_with(sandbox.root()));
    // Nothing a test could list in the project shows the runtime folder.
    let copy_top = sandbox.path_of(&w.repo());
    assert!(!sandbox.runtime_dir().starts_with(&copy_top));
    assert!(outer.starts_with(sandbox_dir(&w)));
}

#[test]
fn a_runtime_path_too_long_for_a_socket_is_refused_with_a_clear_message() {
    let w = World::new();
    let project = w.default_project();
    let long = w.base.join("a".repeat(60)).join("b".repeat(40));
    fs::create_dir_all(&long).unwrap();
    let error = Sandbox::create_in(&project, &[], &long).err().unwrap();
    let text = error.to_string();
    assert!(text.contains("socket"), "{text}");
    assert!(text.contains("XDG_CACHE_HOME"), "{text}");
    assert!(
        !text.contains("chaos-cache"),
        "no fixed folder is recommended: {text}"
    );
    // Nothing is left behind.
    let leftovers = fs::read_dir(long.join("chaos/sandboxes"))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(leftovers, 0);
}

#[test]
fn a_socket_path_stays_within_the_limit() {
    let w = World::new();
    let project = w.default_project();
    let sandbox = w.create(&project, &[]);
    let socket = sandbox.socket_path("w00.sock").unwrap();
    assert!(socket.as_os_str().len() <= 100, "{socket:?}");
    assert!(socket.starts_with(sandbox.runtime_dir()));
    let text = sandbox
        .socket_path(&"n".repeat(200))
        .unwrap_err()
        .to_string();
    assert!(text.contains("socket"), "{text}");
    assert!(!text.contains("chaos-cache"), "{text}");
}

#[test]
fn skips_sockets_fifos_and_reports_unreadable_files() {
    let w = World::new();
    let project = w.default_project();
    let _listener = std::os::unix::net::UnixListener::bind(w.repo().join("s.sock")).unwrap();
    let fifo = std::ffi::CString::new(w.repo().join("pipe").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
    w.write("repo/ok.txt", "fine");
    let sandbox = w.create(&project, &[]);
    assert!(!sandbox.root().join("s.sock").exists());
    assert!(fs::symlink_metadata(sandbox.root().join("s.sock")).is_err());
    assert!(fs::symlink_metadata(sandbox.root().join("pipe")).is_err());
    assert!(sandbox.root().join("ok.txt").exists());
}

#[test]
fn an_unreadable_file_is_an_error_that_names_it() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let w = World::new();
    let project = w.default_project();
    let secret = w.write("repo/secret.txt", "s");
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
    let error = w.try_create(&project, &[]).err().unwrap();
    assert!(error.to_string().contains("secret.txt"), "{error}");
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).unwrap();
    let leftovers = fs::read_dir(sandbox_dir(&w)).unwrap().count();
    assert_eq!(leftovers, 0);
}

#[test]
fn the_audited_file_must_be_in_the_copy() {
    let w = World::new();
    let project = w.default_project();
    let error = w.try_create(&project, &["pkg"]).err().unwrap();
    let text = error.to_string();
    assert!(text.contains("mod.py"), "{text}");
    assert!(text.contains("exclude"), "{text}");
    w.write("repo/.venv/pyvenv.cfg", "home = /usr\n");
    w.write("repo/.venv/x.py", "a");
    let in_venv = w.project("repo", "repo/.venv/x.py");
    let text = w.try_create(&in_venv, &[]).err().unwrap().to_string();
    assert!(text.contains("x.py"), "{text}");
}

#[test]
fn does_not_copy_itself_when_the_cache_lies_inside_the_project() {
    let w = World::new();
    let project = w.default_project();
    let inside = w.repo().join("home/.cache");
    let first = Sandbox::create_in(&project, &[], &inside).unwrap();
    // Another audit can write its run there while this copies.
    w.write("repo/home/.cache/chaos/runs/7f3a2c.json", "{}");
    let second = Sandbox::create_in(&project, &[], &inside).unwrap();
    assert!(!second.root().join("home/.cache/chaos/sandboxes").exists());
    assert!(!second.root().join("home/.cache/chaos/runs").exists());
    assert!(second.root().join("pkg/mod.py").exists());
    drop(first);
}

fn spawn_and_finish() -> u32 {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

/// A leftover sandbox: the folder, and the lock file that marks it as one of Chaos.
fn leftover(w: &World, name: &str) -> PathBuf {
    let folder = sandbox_dir(w).join(name);
    make_private_dirs(&folder.join("p/sub"));
    fs::write(folder.join("p/sub/f"), "x").unwrap();
    fs::write(folder.join("lock"), "").unwrap();
    folder
}

/// Holds the lock a running sandbox holds, until the file is dropped.
fn hold_lock(folder: &Path) -> fs::File {
    let file = fs::File::open(folder.join("lock")).unwrap();
    use std::os::fd::AsRawFd;
    assert_eq!(
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    file
}

#[test]
fn deletes_sandboxes_nobody_holds_the_lock_of() {
    let w = World::new();
    let project = w.default_project();
    let dead = spawn_and_finish();
    let stale = leftover(&w, &format!("{dead}-0a1b2c3d"));
    fs::set_permissions(stale.join("p/sub"), fs::Permissions::from_mode(0o500)).unwrap();
    let _sandbox = w.create(&project, &[]);
    assert!(!stale.exists());
}

#[test]
fn keeps_sandboxes_that_are_in_use_whatever_their_pid() {
    let w = World::new();
    let project = w.default_project();
    let dead = spawn_and_finish();
    // The pid is gone, but somebody holds the lock: it is in use.
    let theirs = leftover(&w, &format!("{dead}-0a1b2c3d"));
    let lock = hold_lock(&theirs);
    let _sandbox = w.create(&project, &[]);
    let survived = theirs.join("p/sub/f").exists();
    drop(lock);
    assert!(survived);
}

#[test]
fn a_running_process_cleans_its_own_leftovers_but_not_its_live_sandboxes() {
    let w = World::new();
    let project = w.default_project();
    let first = w.create(&project, &[]);
    let mine = leftover(&w, &format!("{}-0badcafe", std::process::id()));
    let second = w.create(&project, &[]);
    assert!(!mine.exists());
    assert!(first.root().join("pkg/mod.py").exists());
    assert!(second.root().join("pkg/mod.py").exists());
}

#[test]
fn the_lock_is_not_inherited_by_child_processes() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let w = World::new();
    let project = w.default_project();
    let sandbox = w.create(&project, &[]);
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let held = fs::read_dir(format!("/proc/{}/fd", child.id()))
        .unwrap()
        .filter_map(|e| fs::read_link(e.unwrap().path()).ok())
        .any(|target| target.starts_with(sandbox.runtime_dir().parent().unwrap()));
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!held, "the child holds a file of the sandbox");
}

#[test]
fn a_partly_deleted_sandbox_is_removed_by_a_later_run() {
    let w = World::new();
    let project = w.default_project();
    let dead = spawn_and_finish();
    // What an interrupted deletion leaves: the copy is gone, the marker is not.
    let half = sandbox_dir(&w).join(format!("{dead}-0a0a0a0a"));
    make_private_dirs(&half.join("r"));
    fs::write(half.join("lock"), "").unwrap();
    let _sandbox = w.create(&project, &[]);
    assert!(!half.exists());
}

#[test]
fn a_folder_without_the_marker_is_never_deleted() {
    let w = World::new();
    let project = w.default_project();
    let dead = spawn_and_finish();
    // Matches the name pattern, but is somebody's backup, not a sandbox.
    let backup = sandbox_dir(&w).join(format!("{dead}-12345678"));
    make_private_dirs(&backup);
    fs::write(backup.join("important"), "x").unwrap();
    let _sandbox = w.create(&project, &[]);
    assert!(backup.join("important").exists());
}

#[test]
fn cleanup_only_touches_matching_folders_and_never_follows_links() {
    let w = World::new();
    let project = w.default_project();
    let dead = spawn_and_finish();
    let precious = w.write("precious/keep.txt", "keep");
    let folder = sandbox_dir(&w);
    make_private_dirs(&folder);
    // A link with a matching name that leads to a folder outside.
    symlink(
        w.base.join("precious"),
        folder.join(format!("{dead}-deadbeef")),
    )
    .unwrap();
    // Folders with names that do not match, and one that holds a link inside.
    for odd in [
        "notes".to_string(),
        format!("{dead}-ZZZZ"),
        format!("{dead}"),
        // Matches the pattern, but holds no lock file: somebody's backup.
        "20251212-12345678".into(),
    ] {
        let dir = leftover(&w, &odd);
        if odd == "20251212-12345678" {
            fs::remove_file(dir.join("lock")).unwrap();
        }
    }
    let stale = leftover(&w, &format!("{dead}-cafef00d"));
    symlink(w.base.join("precious"), stale.join("p/l")).unwrap();
    let _sandbox = w.create(&project, &[]);
    assert!(precious.exists());
    assert!(folder.join("notes/lock").exists());
    assert!(folder.join("20251212-12345678/p/sub/f").exists());
    assert!(folder.join(format!("{dead}-ZZZZ/lock")).exists());
    assert!(folder.join(format!("{dead}/lock")).exists());
    // The matching link is not a folder, so it is left alone.
    assert!(fs::symlink_metadata(folder.join(format!("{dead}-deadbeef"))).is_ok());
    // The matching folder is deleted, and the link inside went without its target.
    assert!(!stale.exists());
}

#[test]
fn two_processes_may_clean_at_the_same_time() {
    let w = World::new();
    let project = w.default_project();
    let dead = spawn_and_finish();
    for i in 0..40 {
        leftover(&w, &format!("{dead}-{i:08x}"));
    }
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let sandbox = Sandbox::create_in(&project, &[], &w.cache).unwrap();
                assert!(sandbox.root().join("pkg/mod.py").exists());
                // Hold on, so the others see it in use and cannot take it.
                std::thread::sleep(std::time::Duration::from_millis(200));
            });
        }
    });
    let left: Vec<_> = fs::read_dir(sandbox_dir(&w)).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_sandboxes_folder_that_is_a_link_is_refused() {
    let w = World::new();
    let project = w.default_project();
    let backup = w.base.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let dead = spawn_and_finish();
    fs::create_dir_all(backup.join(format!("{dead}-12345678"))).unwrap();
    fs::write(backup.join(format!("{dead}-12345678/lock")), "").unwrap();
    make_private_dirs(&w.cache.join("chaos"));
    symlink(&backup, w.cache.join("chaos/sandboxes")).unwrap();
    let text = w.try_create(&project, &[]).err().unwrap().to_string();
    assert!(text.contains("sandboxes"), "{text}");
    assert!(text.contains("link"), "{text}");
    assert!(backup.join(format!("{dead}-12345678/lock")).exists());
    // The same for the folder above it.
    fs::remove_file(w.cache.join("chaos/sandboxes")).unwrap();
    fs::remove_dir(w.cache.join("chaos")).unwrap();
    symlink(&backup, w.cache.join("chaos")).unwrap();
    let text = w.try_create(&project, &[]).err().unwrap().to_string();
    assert!(text.contains("chaos"), "{text}");
    assert!(!text.contains("/tmp/chaos-cache"), "{text}");
}

#[test]
fn a_sandboxes_folder_others_can_write_to_is_refused() {
    let w = World::new();
    let project = w.default_project();
    make_private_dirs(&sandbox_dir(&w));
    fs::set_permissions(sandbox_dir(&w), fs::Permissions::from_mode(0o777)).unwrap();
    let text = w.try_create(&project, &[]).err().unwrap().to_string();
    assert!(text.contains("others"), "{text}");
    fs::set_permissions(sandbox_dir(&w), fs::Permissions::from_mode(0o770)).unwrap();
    assert!(w.try_create(&project, &[]).is_err());
    fs::set_permissions(sandbox_dir(&w), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(w.try_create(&project, &[]).is_ok());
}

#[test]
fn links_to_files_that_do_not_exist_yet_point_into_the_copy() {
    let w = World::new();
    let project = w.default_project();
    symlink(w.repo().join("out.log"), w.repo().join("abs_log")).unwrap();
    symlink("out2.log", w.repo().join("rel_log")).unwrap();
    // A chain of dangling links: first -> second -> a file that does not exist yet.
    symlink(w.repo().join("out3.log"), w.repo().join("second")).unwrap();
    symlink("second", w.repo().join("first")).unwrap();
    // Through a folder that does not exist yet.
    symlink("later/dir/out4.log", w.repo().join("deep_log")).unwrap();
    let before = fingerprint(&w.repo());
    let sandbox = w.create(&project, &[]);
    fs::write(sandbox.root().join("abs_log"), "a").unwrap();
    fs::write(sandbox.root().join("rel_log"), "b").unwrap();
    fs::write(sandbox.root().join("first"), "c").unwrap();
    assert!(fs::write(sandbox.root().join("deep_log"), "d").is_err());
    assert_eq!(fingerprint(&w.repo()), before);
    for name in ["out.log", "out2.log", "out3.log"] {
        assert!(sandbox.root().join(name).is_file(), "{name}");
        assert!(!w.repo().join(name).exists(), "{name}");
    }
}

#[test]
fn links_to_project_folders_that_are_not_copied_cannot_reach_the_original() {
    let w = World::new();
    let project = w.default_project();
    w.write("repo/mine/data.txt", "d");
    w.write("repo/.git/HEAD", "ref");
    w.write("repo/.pytest_cache/v/x", "c");
    symlink("mine/data.txt", w.repo().join("to_excluded")).unwrap();
    symlink(".git/HEAD", w.repo().join("to_git")).unwrap();
    symlink(
        w.repo().join(".pytest_cache/v/x"),
        w.repo().join("to_cache"),
    )
    .unwrap();
    // A build folder is not an environment: its tag leaves it out of the copy, nothing more.
    w.write(
        "repo/target/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    w.write("repo/target/out", "built");
    symlink("target/out", w.repo().join("build")).unwrap();
    let before = fingerprint(&w.repo());
    let sandbox = w.create(&project, &["mine"]);
    for link in ["to_excluded", "to_git", "to_cache", "build"] {
        let path = sandbox.root().join(link);
        let target = fs::read_link(&path).unwrap();
        let resolved = path.parent().unwrap().join(target);
        assert!(
            resolved.starts_with(sandbox.root()),
            "{link} -> {resolved:?}"
        );
        assert!(fs::write(&path, "overwritten").is_err(), "{link}");
    }
    assert_eq!(fingerprint(&w.repo()), before);
}

#[test]
fn a_folder_without_any_permission_is_deleted() {
    let w = World::new();
    let project = w.default_project();
    let sandbox = w.create(&project, &[]);
    let folder = sandbox.runtime_dir().parent().unwrap().to_path_buf();
    fs::create_dir_all(sandbox.root().join("sealed/inner")).unwrap();
    fs::write(sandbox.root().join("sealed/inner/f"), "x").unwrap();
    fs::set_permissions(
        sandbox.root().join("sealed/inner"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    fs::set_permissions(
        sandbox.root().join("sealed"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    drop(sandbox);
    assert!(!folder.exists());
}

/// Runs the deep tree in a process that may hold only 200 descriptors, so a deletion that
/// keeps one open per level fails however high the limit of the test process is.
#[test]
fn a_very_deep_tree_is_deleted() {
    if std::env::var_os("CHAOS_DEEP_CHILD").is_some() {
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new("sh")
        .args([
            "-c",
            "ulimit -n 200 && exec \"$0\" --exact deep_body --nocapture",
        ])
        .arg(exe)
        .env("CHAOS_DEEP_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn deep_body() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    if std::env::var_os("CHAOS_DEEP_CHILD").is_none() {
        return;
    }
    let w = World::new();
    let project = w.default_project();
    let sandbox = w.create(&project, &[]);
    let folder = sandbox.runtime_dir().parent().unwrap().to_path_buf();
    let top = std::ffi::CString::new(sandbox.root().join("deep").to_str().unwrap()).unwrap();
    unsafe { libc::mkdir(top.as_ptr(), 0o755) };
    let start = unsafe { libc::open(top.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
    let mut fd = unsafe { OwnedFd::from_raw_fd(start) };
    let name = std::ffi::CString::new("d").unwrap();
    for _ in 0..1100 {
        assert_eq!(
            unsafe { libc::mkdirat(fd.as_raw_fd(), name.as_ptr(), 0o755) },
            0
        );
        let next = unsafe {
            libc::openat(
                fd.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY,
            )
        };
        assert!(next >= 0);
        fd = unsafe { OwnedFd::from_raw_fd(next) };
    }
    drop(fd);
    drop(sandbox);
    assert!(!folder.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn deleting_never_enters_a_mount() {
    if std::env::var_os("CHAOS_NS_CHILD").is_some() {
        return;
    }
    let probe = std::process::Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "true"])
        .stderr(std::process::Stdio::null())
        .status();
    if !probe.is_ok_and(|s| s.success()) {
        eprintln!("SKIPPED deleting_never_enters_a_mount: no unprivileged user namespaces here");
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount"])
        .arg(exe)
        .args(["--exact", "mount_body", "--nocapture", "--test-threads=1"])
        .env("CHAOS_NS_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Runs inside the namespace of `deleting_never_enters_a_mount`, where this process may
/// bind mount. A bind mount shares the file system and the device number of its
/// surroundings, so only the mount itself tells it apart.
#[cfg(target_os = "linux")]
#[test]
fn mount_body() {
    if std::env::var_os("CHAOS_NS_CHILD").is_none() {
        return;
    }
    let w = World::new();
    let project = w.default_project();
    let precious = w.write("precious/keep.txt", "keep");
    let sandbox = w.create(&project, &[]);
    let folder = sandbox.runtime_dir().parent().unwrap().to_path_buf();
    let mount_point = sandbox.root().join("mnt");
    fs::create_dir(&mount_point).unwrap();
    let from = std::ffi::CString::new(w.base.join("precious").to_str().unwrap()).unwrap();
    let to = std::ffi::CString::new(mount_point.to_str().unwrap()).unwrap();
    let status = unsafe {
        libc::mount(
            from.as_ptr(),
            to.as_ptr(),
            std::ptr::null(),
            libc::MS_BIND,
            std::ptr::null(),
        )
    };
    assert_eq!(status, 0, "{}", std::io::Error::last_os_error());
    // The caller learns where the leftover is, not only the user on stderr.
    assert_eq!(sandbox.delete(), Some(folder.clone()));
    assert!(precious.exists(), "the mounted folder was emptied");
    // Left in place, for somebody to look at.
    assert!(folder.exists());
    // The marker stays too, or no later run would ever clean this sandbox up.
    assert!(folder.join("lock").exists());
    // Once the mount is gone, the next run finishes the job.
    assert_eq!(unsafe { libc::umount2(to.as_ptr(), libc::MNT_DETACH) }, 0);
    let _next = w.create(&project, &[]);
    assert!(!folder.exists(), "the sandbox was not cleaned up later");
}

/// What an entry of the copy really is, `None` when nothing is there.
fn real(path: PathBuf) -> Option<PathBuf> {
    path.canonicalize().ok()
}

/// A workspace as npm lays it out, with the packages `a` and `b`, and `a` to audit.
fn npm_workspace(w: &World) -> Project {
    w.write("repo/package.json", "{}");
    w.write("repo/packages/a/package.json", "{}");
    w.write("repo/packages/b/package.json", "{}");
    w.write("repo/packages/b/index.ts", "export const b = 1;\n");
    let file = w.write("repo/packages/a/price.ts", "export const a = 1;\n");
    w.write("repo/node_modules/ms/index.js", "ms");
    w.write("repo/node_modules/ms/node_modules/deep/index.js", "deep");
    w.write("repo/node_modules/@types/node/index.d.ts", "types");
    w.write("repo/node_modules/.package-lock.json", "{}");
    fs::create_dir_all(w.repo().join("node_modules/@ws")).unwrap();
    fs::create_dir_all(w.repo().join("node_modules/.bin")).unwrap();
    let link = |to: &str, at: &str| symlink(to, w.repo().join("node_modules").join(at)).unwrap();
    link("../../packages/a", "@ws/a");
    link("../../packages/b", "@ws/b");
    link("../packages/b", "plain-b");
    link("../ms/index.js", ".bin/ms");
    link("../../packages/b/index.ts", ".bin/b");
    Project {
        root: w.repo().join("packages/a"),
        file,
        ..w.project("repo", "repo")
    }
}

/// Walks the whole copy, through its links too, and fails when a path in it reaches a file
/// or folder of the project that is copied. Only the installed packages may be shared.
fn assert_apart(w: &World, sandbox: &Sandbox) {
    let top = sandbox.path_of(&w.repo()).canonicalize().unwrap();
    let mut seen = std::collections::HashSet::new();
    let mut pending = vec![top];
    while let Some(path) = pending.pop() {
        let Some(there) = real(path.clone()) else {
            continue;
        };
        if let Ok(rel) = there.strip_prefix(w.repo()) {
            let installed = rel.iter().any(|part| part == "node_modules");
            assert!(installed, "{} leads to {}", path.display(), there.display());
        }
        assert!(
            !w.repo().starts_with(&there),
            "{} leads to {}, above the project",
            path.display(),
            there.display()
        );
        if there.is_dir() && seen.insert(there) {
            let entries = fs::read_dir(&path).unwrap();
            pending.extend(entries.map(|entry| entry.unwrap().path()));
        }
    }
}

/// Whatever is a link in a `node_modules`, nothing in the copy leads to the source of the
/// project: a test could change it there, and an import would load the unchanged file.
#[test]
fn no_link_in_node_modules_leads_back_to_the_project() {
    // Each link as its place and what it says, both below the base folder of the test.
    let cases: &[(&str, &[(&str, &str)])] = &[
        ("a scope", &[("repo/node_modules/@app", "../src")]),
        (
            "a scope of packages",
            &[("repo/node_modules/@all", "../packages")],
        ),
        ("node_modules", &[("repo/lib/node_modules", "../plain")]),
        (
            "node_modules of the top",
            &[("repo/lib/node_modules", "../node_modules")],
        ),
        ("an entry", &[("repo/node_modules/src", "../src")]),
        ("a file", &[("repo/node_modules/util.ts", "../src/util.ts")]),
        ("the project", &[("repo/node_modules/all", "..")]),
        ("above the project", &[("repo/node_modules/up", "../..")]),
        ("above, as a scope", &[("repo/node_modules/@up", "../..")]),
        (
            "above, twice",
            &[
                ("repo/node_modules/up", "../.."),
                ("repo/node_modules/up2", "../.."),
                ("self", "."),
            ],
        ),
        (
            "a chain",
            &[
                ("repo/node_modules/one", "two"),
                ("repo/node_modules/two", "../../elsewhere/three"),
                ("elsewhere/three", "../repo/src"),
            ],
        ),
        (
            "a chain of a scope",
            &[
                ("repo/node_modules/@one", "../../elsewhere/three"),
                ("elsewhere/three", "../repo/packages"),
            ],
        ),
        (
            "a nested node_modules",
            &[("repo/node_modules/ms/node_modules/b", "../../../packages/b")],
        ),
        (
            "a nested scope",
            &[("repo/node_modules/ms/node_modules/@ws", "../../../packages")],
        ),
        (
            "a nested node_modules that is a link",
            &[(
                "repo/node_modules/@types/node/node_modules",
                "../../../packages",
            )],
        ),
        (
            "twice nested",
            &[(
                "repo/node_modules/ms/node_modules/deep/node_modules",
                "../../../../packages",
            )],
        ),
        (
            "a linked package that links back",
            &[
                ("repo/node_modules/ext", "../../elsewhere/ext"),
                ("elsewhere/ext/node_modules/b", "../../../repo/packages/b"),
                ("elsewhere/ext/node_modules/ext2", "../../ext2"),
                ("elsewhere/ext2/node_modules/ext", "../../ext"),
            ],
        ),
        (
            "node_modules elsewhere that links back",
            &[
                ("repo/packages/a/node_modules", "../../../elsewhere/modules"),
                ("elsewhere/modules/b", "../../repo/packages/b"),
                ("elsewhere/modules/@ws", "../../repo/packages"),
            ],
        ),
        (
            "a store",
            &[
                ("repo/node_modules/foo", ".pnpm/foo@1/node_modules/foo"),
                (
                    "repo/node_modules/.pnpm/foo@1/node_modules/b",
                    "../../../../packages/b",
                ),
                (
                    "repo/node_modules/.pnpm/node_modules/b",
                    "../../../packages/b",
                ),
                ("repo/node_modules/hoisted", ".pnpm/node_modules"),
                ("repo/node_modules/id", ".pnpm/foo@1"),
                ("repo/to-store", "node_modules/.pnpm"),
            ],
        ),
        (
            "the modules as an entry",
            &[
                ("repo/node_modules/again", "../node_modules"),
                ("repo/node_modules/scope", "@ws"),
            ],
        ),
        (
            "a link in the project",
            &[("repo/src/modules", "../node_modules/@ws")],
        ),
        (
            "another hidden store",
            &[
                ("repo/node_modules/foo", ".other/foo@1/node_modules/foo"),
                (
                    "repo/node_modules/.other/foo@1/node_modules/b",
                    "../../../../packages/b",
                ),
            ],
        ),
        (
            "generated code",
            &[("repo/node_modules/.prisma/client", "../../src")],
        ),
        (
            "links from the project into a store",
            &[
                (
                    "repo/node_modules/.pnpm/foo@1/node_modules/b",
                    "../../../../packages/b",
                ),
                (
                    "repo/vendor/foo",
                    "../node_modules/.pnpm/foo@1/node_modules/foo",
                ),
                (
                    "repo/vendor/all",
                    "../node_modules/.pnpm/foo@1/node_modules",
                ),
                ("repo/vendor/modules", "../node_modules"),
            ],
        ),
    ];
    for (name, links) in cases {
        let w = World::new();
        let project = npm_workspace(&w);
        w.write("repo/src/util.ts", "u");
        w.write("repo/plain/q/index.js", "q");
        w.write("repo/lib/x.ts", "x");
        w.write("elsewhere/ext/index.js", "e");
        w.write("elsewhere/ext2/index.js", "e");
        w.write("elsewhere/modules/left/index.js", "l");
        w.write(
            "repo/node_modules/.pnpm/foo@1/node_modules/foo/index.js",
            "f",
        );
        w.write(
            "repo/node_modules/.other/foo@1/node_modules/foo/index.js",
            "f",
        );
        for (place, text) in *links {
            let place = w.base.join(place);
            fs::create_dir_all(place.parent().unwrap()).unwrap();
            symlink(text, place).unwrap();
        }
        let before = fingerprint(&w.repo());
        let sandbox = w.create(&project, &[]);
        println!("{name}");
        assert_apart(&w, &sandbox);
        for (place, _) in *links {
            let Ok(rel) = Path::new(place).strip_prefix("repo") else {
                continue;
            };
            let there = sandbox.path_of(&w.repo().join(rel));
            assert!(there.exists(), "{name}: {} is missing", rel.display());
        }
        // Tools can make new files in every `node_modules`.
        for modules in [
            "node_modules",
            "lib/node_modules",
            "packages/a/node_modules",
        ] {
            let cache = sandbox.path_of(&w.repo()).join(modules).join(".vite");
            fs::create_dir_all(cache).unwrap();
        }
        sandbox.states().put_back_copied().unwrap();
        assert_apart(&w, &sandbox);
        drop(sandbox);
        assert_eq!(fingerprint(&w.repo()), before, "{name}");
    }
}

/// Own code can lie in a `node_modules` too, such as a fixture. It is copied as all code is.
fn own_code(w: &World) -> Vec<&'static str> {
    let own = vec![
        "src/node_modules/utils/format.ts",
        "src/node_modules/@lib/fmt/a.ts",
        "test/fixtures/node_modules/plug/main.mjs",
        "test/fixtures/node_modules/plug/node_modules/deep/style.css",
        "test/fixtures/node_modules/single.js",
    ];
    for file in &own {
        w.write(&format!("repo/{file}"), "own");
    }
    own
}

fn assert_own_code_is_copied(w: &World, sandbox: &Sandbox, own: &[&str]) {
    let top = sandbox.path_of(&w.repo()).canonicalize().unwrap();
    for file in own {
        let there = real(top.join(file)).unwrap_or_else(|| panic!("{file} is missing"));
        assert!(there.starts_with(&top), "{file} is {}", there.display());
        fs::write(there, "changed by a test").unwrap();
        assert_eq!(fs::read_to_string(w.repo().join(file)).unwrap(), "own");
    }
    sandbox.states().put_back_copied().unwrap();
    for file in own {
        assert_eq!(fs::read_to_string(top.join(file)).unwrap(), "own");
    }
}

#[test]
fn outside_git_code_in_a_node_modules_without_a_package_json_is_copied() {
    let w = World::new();
    let project = npm_workspace(&w);
    let own = own_code(&w);
    let sandbox = w.create(&project, &[]);
    assert_own_code_is_copied(&w, &sandbox, &own);
    // What is installed is next to a `package.json`.
    let ms = sandbox.path_of(&w.repo().join("node_modules/ms"));
    assert!(fs::symlink_metadata(ms).unwrap().is_symlink());
}

#[test]
fn code_in_node_modules_that_git_tracks_is_copied() {
    let w = World::new();
    let project = npm_workspace(&w);
    let mut own = own_code(&w);
    own.extend(["node_modules/patched/lib/x.js", "node_modules/@own/p/x.js"]);
    for file in &own {
        w.write(&format!("repo/{file}"), "own");
    }
    common::git(&w.repo(), &["init", "-q"]);
    let mut add = vec!["add", "-f", "package.json"];
    add.extend(&own);
    common::git(&w.repo(), &add);
    w.write("repo/node_modules/patched/built.js", "not in git");
    w.write("repo/src/node_modules/installed/index.js", "not in git");
    // An installed package that leads to own code has to find the copy of it.
    w.write("repo/node_modules/ext/index.js", "e");
    fs::create_dir_all(w.repo().join("node_modules/ext/node_modules")).unwrap();
    symlink(
        "../../patched",
        w.repo().join("node_modules/ext/node_modules/patched"),
    )
    .unwrap();
    let sandbox = w.create(&project, &[]);
    assert_own_code_is_copied(&w, &sandbox, &own);
    let copy = sandbox.path_of(&w.repo());
    assert!(copy.join("node_modules/patched/built.js").is_file());
    for linked in ["node_modules/ms", "src/node_modules/installed"] {
        let meta = fs::symlink_metadata(copy.join(linked)).unwrap();
        assert!(meta.is_symlink(), "{linked}");
    }
    let through = real(copy.join("node_modules/ext/node_modules/patched"));
    assert_eq!(through, real(copy.join("node_modules/patched")));
}

/// pnpm writes scripts that start `../.pnpm/...` from the folder they are in.
#[test]
fn the_programs_of_pnpm_start_in_the_copy() {
    let w = World::new();
    let project = npm_workspace(&w);
    w.write(
        "repo/node_modules/.pnpm/t@1/node_modules/t/t.sh",
        "echo started\n",
    );
    w.write("repo/node_modules/.pnpm/lock.yaml", "lock");
    let program = w.write(
        "repo/node_modules/.bin/t",
        "sh \"$(dirname \"$0\")/../.pnpm/t@1/node_modules/t/t.sh\"\n",
    );
    let sandbox = w.create(&project, &[]);
    let program = sandbox.path_of(&program);
    let mut shell = std::process::Command::new("sh");
    let output = shell.arg(program).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "started\n");
    let store = sandbox.path_of(&w.repo().join("node_modules/.pnpm"));
    assert!(!fs::symlink_metadata(&store).unwrap().is_symlink());
    fs::write(store.join("lock.yaml"), "new").unwrap();
    let lock = w.repo().join("node_modules/.pnpm/lock.yaml");
    assert_eq!(fs::read_to_string(lock).unwrap(), "lock");
}

#[test]
fn node_modules_is_a_folder_of_links() {
    let w = World::new();
    let project = npm_workspace(&w);
    let before = fingerprint(&w.repo());
    let sandbox = w.create(&project, &[]);
    let copy = sandbox.path_of(&w.repo());
    let modules = copy.join("node_modules");
    let original = w.repo().join("node_modules");
    let is_link = |path: &Path| fs::symlink_metadata(path).unwrap().is_symlink();
    for folder in ["", "@types", "@ws", ".bin"] {
        assert!(!is_link(&modules.join(folder)), "{folder}");
    }
    for package in ["ms", "@types/node", ".bin/ms"] {
        assert!(is_link(&modules.join(package)), "{package}");
        let there = real(original.join(package));
        assert_eq!(real(modules.join(package)), there, "{package}");
    }
    let lock = modules.join(".package-lock.json");
    assert!(!is_link(&lock), "a write to it would reach the project");
    assert_eq!(fs::read_to_string(lock).unwrap(), "{}");
    // The packages of the workspace are those of the copy.
    let b = copy.canonicalize().unwrap().join("packages/b");
    assert_eq!(real(modules.join("@ws/b")), Some(b.clone()));
    assert_eq!(real(modules.join("plain-b")), Some(b.clone()));
    assert_eq!(real(modules.join(".bin/b")), Some(b.join("index.ts")));

    // What tools write there stays in the copy.
    for new in [".vite/vitest/results.json", "new/index.js", "@ws/c/x.js"] {
        let new = modules.join(new);
        fs::create_dir_all(new.parent().unwrap()).unwrap();
        fs::write(new, "x").unwrap();
    }
    assert_eq!(fingerprint(&w.repo()), before);
    sandbox.states().put_back_copied().unwrap();
    assert!(!modules.join(".vite").exists());
    assert_eq!(real(modules.join("ms")), real(original.join("ms")));
    assert_eq!(sandbox.delete(), None);
    assert_eq!(fingerprint(&w.repo()), before);
}

#[test]
fn a_pnpm_workspace_uses_its_store_and_its_own_packages() {
    let w = World::new();
    let project = npm_workspace(&w);
    let stored = "repo/node_modules/.pnpm/ms@2.1.3/node_modules/ms";
    w.write(&format!("{stored}/index.js"), "stored");
    w.write("repo/packages/a/node_modules/.bin/tool", "#!/bin/sh\n");
    let own = w.repo().join("packages/a/node_modules");
    fs::create_dir_all(own.join("@ws")).unwrap();
    symlink(
        "../../../node_modules/.pnpm/ms@2.1.3/node_modules/ms",
        own.join("ms"),
    )
    .unwrap();
    symlink("../../../b", own.join("@ws/b")).unwrap();
    let sandbox = w.create(&project, &[]);
    let modules = sandbox.root().join("node_modules");
    assert_eq!(real(modules.join("ms")), real(w.base.join(stored)));
    let b = sandbox.path_of(&w.repo().join("packages/b"));
    assert_eq!(real(modules.join("@ws/b")), real(b));
    // Some of these scripts look for their package beside their real place.
    let tool = fs::symlink_metadata(modules.join(".bin/tool")).unwrap();
    assert!(tool.is_file());
    assert_apart(&w, &sandbox);
}

/// Vite, vitest and others keep their caches in `node_modules`. A link to one that is there
/// already would let the run write into the project.
#[test]
fn caches_in_node_modules_do_not_reach_the_copy() {
    let w = World::new();
    let project = npm_workspace(&w);
    for cache in [".vite", ".vite-temp", ".vitest", ".vitest-cache", ".cache"] {
        w.write(&format!("repo/node_modules/{cache}/x"), "old");
    }
    w.write("repo/node_modules/.prisma/client/index.js", "made");
    symlink("node_modules/.cache", w.repo().join("cache")).unwrap();
    let before = fingerprint(&w.repo());
    let sandbox = w.create(&project, &[]);
    let copy = sandbox.path_of(&w.repo());
    for cache in [".vite", ".vite-temp", ".vitest", ".vitest-cache", ".cache"] {
        let cache = copy.join("node_modules").join(cache);
        assert!(fs::symlink_metadata(&cache).is_err(), "{}", cache.display());
        fs::create_dir(&cache).unwrap();
        fs::write(cache.join("x"), "new").unwrap();
    }
    fs::write(copy.join("cache/y"), "through a link").unwrap();
    assert!(copy.join("node_modules/.prisma/client/index.js").is_file());
    assert_eq!(fingerprint(&w.repo()), before);
}

/// As in a second git worktree that shares the packages of the first.
#[test]
fn a_node_modules_that_is_a_link_becomes_a_folder_too() {
    let w = World::new();
    let project = npm_workspace(&w);
    w.write("elsewhere/node_modules/left/index.js", "l");
    w.write("elsewhere/node_modules/.package-lock.json", "{}");
    let own = w.repo().join("packages/a/node_modules");
    symlink(w.base.join("elsewhere/node_modules"), &own).unwrap();
    symlink("nowhere", w.repo().join("packages/b/node_modules")).unwrap();
    let before = fingerprint(&w.base.join("elsewhere"));
    let sandbox = w.create(&project, &[]);
    let modules = sandbox.root().join("node_modules");
    assert!(!fs::symlink_metadata(&modules).unwrap().is_symlink());
    assert_eq!(
        fs::read_to_string(modules.join("left/index.js")).unwrap(),
        "l"
    );
    fs::write(modules.join("new"), "x").unwrap();
    fs::write(modules.join(".package-lock.json"), "x").unwrap();
    assert_eq!(fingerprint(&w.base.join("elsewhere")), before);
}

/// The packages can hold 100,000 files, so nothing below the links may be looked at.
#[test]
fn what_is_in_the_packages_is_not_read() {
    let w = World::new();
    let project = npm_workspace(&w);
    let closed = w.repo().join("node_modules/closed");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    // `exclude` is for what is copied, and these are links.
    let sandbox = w.try_create(&project, &["node_modules"]);
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
    let sandbox = sandbox.unwrap();
    let modules = sandbox.path_of(&w.repo().join("node_modules"));
    assert_eq!(real(modules.join("closed")), real(closed));
}

/// The stores of package managers hold every version of every package.
#[test]
fn package_stores_are_not_copied() {
    let w = World::new();
    let project = npm_workspace(&w);
    w.write("repo/.pnpm-store/v10/files/00/x", "x");
    w.write("repo/.yarn/cache/ms.zip", "x");
    w.write("repo/.yarn/plugins/p.cjs", "x");
    let sandbox = w.create(&project, &[]);
    let copy = sandbox.path_of(&w.repo());
    assert!(!copy.join(".pnpm-store").exists());
    assert!(!copy.join(".yarn/cache").exists());
    assert!(copy.join(".yarn/plugins/p.cjs").exists());
}

/// Every place that a path in `folder` leads to, through all links. Each real folder is entered
/// once, so links in a circle end.
fn reachable(folder: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut seen = std::collections::HashSet::new();
    let mut found = vec![];
    let mut pending = vec![folder.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            let Some(real) = real(path.clone()) else {
                continue;
            };
            if real.is_dir() && seen.insert(real.clone()) {
                pending.push(path.clone());
            }
            found.push((path, real));
        }
    }
    found
}

/// A PHP project as Composer leaves it: its own package `acme/pkg` linked, and `acme/out` linked
/// from a folder next to the project.
fn php_project(w: &World) -> Project {
    w.write("repo/composer.json", "{}");
    w.write("repo/src/Price.php", "<?php\n");
    w.write("repo/packages/pkg/src/A.php", "<?php // pkg\n");
    w.write("out/src/B.php", "<?php // out\n");
    w.write("out/bin/run", "#!/usr/bin/env php\n");
    w.write("repo/vendor/composer/installed.json", "{\"packages\": []}");
    w.write("repo/vendor/autoload.php", "<?php\n");
    fs::create_dir_all(w.base.join("repo/vendor/acme")).unwrap();
    fs::create_dir_all(w.base.join("repo/vendor/bin")).unwrap();
    let link = |to: &str, at: &str| symlink(to, w.base.join(at)).unwrap();
    link("../../packages/pkg/", "repo/vendor/acme/pkg");
    link("../../../out/", "repo/vendor/acme/out");
    link("../acme/out/bin/run", "repo/vendor/bin/run");
    w.project("repo", "repo/src/Price.php")
}

fn assert_nothing_leads_to(sandbox: &Sandbox, places: &[PathBuf]) {
    for (path, real) in reachable(sandbox.root()) {
        for place in places {
            assert!(!real.starts_with(place), "{path:?} leads to {real:?}");
        }
    }
}

#[test]
fn a_linked_package_of_a_php_project_is_the_one_in_the_copy() {
    let w = World::new();
    let project = php_project(&w);
    let absolute = w.repo().join("vendor/acme/absolute");
    symlink(w.repo().join("packages/pkg"), absolute).unwrap();
    let before = fingerprint(&w.base);
    let sandbox = w.create(&project, &[]);
    let package = sandbox.root().join("packages/pkg").canonicalize().unwrap();
    for link in ["pkg", "absolute"] {
        let link = sandbox.root().join("vendor/acme").join(link);
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(link.canonicalize().unwrap(), package);
    }
    // So a changed file is the one that is reached through `vendor`.
    let original = w.repo().join("packages/pkg/src/A.php");
    sandbox.replace_file(&original, "<?php // new\n").unwrap();
    let through = sandbox.root().join("vendor/acme/pkg/src/A.php");
    assert_eq!(fs::read_to_string(through).unwrap(), "<?php // new\n");
    assert_nothing_leads_to(&sandbox, &[w.repo(), w.base.join("out")]);
    drop(sandbox);
    fs::remove_dir_all(&w.cache).unwrap();
    assert_eq!(fingerprint(&w.base), before);
}

#[test]
fn a_php_package_outside_the_project_becomes_a_real_folder() {
    let w = World::new();
    let project = php_project(&w);
    // What the package has of its own that the project does not use, or that leads elsewhere.
    w.write("out/vendor/composer/installed.json", "{}");
    w.write("out/vendor/x/y.php", "<?php\n");
    w.write("out/.git/HEAD", "ref\n");
    symlink("src/B.php", w.base.join("out/B.php")).unwrap();
    symlink("..", w.base.join("out/up")).unwrap();
    symlink(".", w.base.join("out/self")).unwrap();
    symlink(w.repo().join("src"), w.base.join("out/app")).unwrap();
    // The same package twice stays one, and so does what links into it.
    symlink("../../../out", w.repo().join("vendor/acme/again")).unwrap();
    fs::create_dir_all(w.repo().join("public")).unwrap();
    symlink("../vendor/acme/out/src", w.repo().join("public/rel")).unwrap();
    let absolute = w.repo().join("vendor/acme/out/src");
    symlink(absolute, w.repo().join("public/abs")).unwrap();

    let sandbox = w.create(&project, &[]);
    let root = sandbox.root().canonicalize().unwrap();
    let real_of = |rel: &str| root.join(rel).canonicalize().unwrap();
    let vendor = root.join("vendor/acme");
    let names: Vec<_> = ["again", "out"]
        .iter()
        .filter(|name| {
            !fs::symlink_metadata(vendor.join(name))
                .unwrap()
                .is_symlink()
        })
        .collect();
    assert_eq!(names.len(), 1, "one real folder and one link to it");
    assert_eq!(real_of("vendor/acme/again"), real_of("vendor/acme/out"));
    let package = real_of("vendor/acme/out");
    assert!(package.starts_with(&root));
    let text = fs::read_to_string(package.join("src/B.php")).unwrap();
    assert_eq!(text, "<?php // out\n");
    for gone in ["vendor", ".git", "up"] {
        let there = fs::symlink_metadata(package.join(gone));
        assert!(there.is_err(), "{gone}");
    }
    assert_eq!(real_of("vendor/acme/out/B.php"), package.join("src/B.php"));
    assert_eq!(real_of("vendor/acme/out/self"), package);
    assert_eq!(real_of("vendor/acme/out/app"), root.join("src"));
    assert_eq!(real_of("vendor/bin/run"), package.join("bin/run"));
    assert_eq!(real_of("public/rel"), package.join("src"));
    assert_eq!(real_of("public/abs"), package.join("src"));
    assert_nothing_leads_to(&sandbox, &[w.repo(), w.base.join("out")]);

    // What a test changes there is put back from the package itself.
    fs::write(package.join("src/B.php"), "changed").unwrap();
    sandbox.states().put_back_copied().unwrap();
    let text = fs::read_to_string(package.join("src/B.php")).unwrap();
    assert_eq!(text, "<?php // out\n");
    let original = fs::read_to_string(w.base.join("out/src/B.php")).unwrap();
    assert_eq!(original, "<?php // out\n");
}

/// A library with a demo application in it, which links to the library around it.
#[test]
fn a_php_package_that_holds_the_project_is_copied_once() {
    let w = World::new();
    let mut project = php_project(&w);
    w.write("repo/lib.php", "<?php\n");
    w.write("repo/demo/composer.json", "{}");
    let file = w.write("repo/demo/src/Demo.php", "<?php\n");
    w.write("repo/demo/vendor/composer/installed.json", "{}");
    fs::create_dir_all(w.repo().join("demo/vendor/acme")).unwrap();
    symlink("../../..", w.repo().join("demo/vendor/acme/lib")).unwrap();
    symlink("../..", w.repo().join("demo/src/around")).unwrap();
    project.copy_root = w.repo().join("demo");
    project.root = project.copy_root.clone();
    project.file = file;
    let sandbox = w.create(&project, &[]);
    let root = sandbox.root().canonicalize().unwrap();
    let library = root.join("vendor/acme/lib");
    assert!(library.join("lib.php").is_file());
    assert!(!library.is_symlink());
    assert_eq!(library.join("demo").canonicalize().unwrap(), root);
    assert_nothing_leads_to(&sandbox, &[w.repo()]);
}

#[test]
fn a_php_package_that_is_left_out_of_the_copy_is_still_in_vendor() {
    let w = World::new();
    let project = php_project(&w);
    w.write("repo/node_modules/tool/x.js", "x");
    symlink("node_modules/tool", w.repo().join("tool")).unwrap();
    let sandbox = w.create(&project, &["packages"]);
    let package = sandbox.root().join("vendor/acme/pkg");
    assert!(!sandbox.root().join("packages").exists());
    assert!(!package.is_symlink());
    assert!(package.join("src/A.php").is_file());
    // Not in the copy, so nothing is there either.
    assert!(!sandbox.root().join("tool").exists());
    assert_nothing_leads_to(&sandbox, &[w.repo()]);
}

#[test]
fn a_php_package_never_makes_chaos_copy_a_folder_that_is_too_wide() {
    let w = World::new();
    let project = php_project(&w);
    symlink("/tmp", w.repo().join("vendor/acme/all")).unwrap();
    let error = w.try_create(&project, &[]).err().unwrap().to_string();
    assert!(error.contains("vendor/acme/all"), "{error}");
    assert!(error.contains("system temporary folder"), "{error}");
    assert!(error.contains("\"symlink\": false"), "{error}");
}

/// A package in `ext` that leads back to the project in more than one way.
fn package_with_ways_back(w: &World) {
    w.write("ext/foo/composer.json", "{}");
    w.write("ext/foo/src/helpers.php", "<?php // foo\n");
    w.write("ext/foo/vendor/composer/installed.json", "{}");
    fs::create_dir_all(w.base.join("ext/foo/vendor/acme")).unwrap();
    symlink(w.repo(), w.base.join("ext/foo/vendor/acme/app")).unwrap();
    symlink("../../repo/src", w.base.join("ext/foo/app")).unwrap();
}

/// All these places in the copy are the same real file, in the copy, and nothing leads out.
fn assert_one_package(w: &World, sandbox: &Sandbox, places: &[&str]) {
    let root = sandbox.root().canonicalize().unwrap();
    let first = root.join(places[0]).canonicalize().unwrap();
    assert!(first.starts_with(&root), "{first:?}");
    for place in places {
        assert_eq!(root.join(place).canonicalize().unwrap(), first, "{place}");
    }
    assert_nothing_leads_to(sandbox, &[w.repo(), w.base.join("ext"), w.base.join("out")]);
}

/// `packages/*` where one of the packages is a link itself. Composer links to its real place.
#[test]
fn a_php_package_folder_that_is_a_link_is_the_one_in_vendor() {
    let w = World::new();
    let project = php_project(&w);
    package_with_ways_back(&w);
    symlink("../../ext/foo", w.repo().join("packages/foo")).unwrap();
    symlink("../../../ext/foo/", w.repo().join("vendor/acme/foo")).unwrap();
    // Into the package, to it from another package, and to a folder around both.
    symlink("../ext/foo/src", w.repo().join("sources")).unwrap();
    symlink("../ext/foo", w.base.join("out/foo")).unwrap();
    symlink("../ext", w.repo().join("all")).unwrap();
    let before = fingerprint(&w.base);
    let sandbox = w.create(&project, &[]);
    assert_one_package(
        &w,
        &sandbox,
        &[
            "vendor/acme/foo/src/helpers.php",
            "packages/foo/src/helpers.php",
            "sources/helpers.php",
            "vendor/acme/out/foo/src/helpers.php",
        ],
    );
    let app = sandbox.root().join("vendor/acme/foo/app/Price.php");
    assert_eq!(fs::read_to_string(app).unwrap(), "<?php\n");
    drop(sandbox);
    fs::remove_dir_all(&w.cache).unwrap();
    assert_eq!(fingerprint(&w.base), before);
}

#[test]
fn a_php_package_behind_a_chain_of_links_is_in_the_copy() {
    let w = World::new();
    let project = php_project(&w);
    package_with_ways_back(&w);
    let absolute = w.base.join("ext/foo");
    symlink(absolute, w.repo().join("packages/foo")).unwrap();
    symlink("../../packages/foo", w.repo().join("vendor/acme/foo")).unwrap();
    let sandbox = w.create(&project, &[]);
    let places = [
        "vendor/acme/foo/src/helpers.php",
        "packages/foo/src/helpers.php",
    ];
    assert_one_package(&w, &sandbox, &places);

    // The way goes through a link that the copy does not have.
    let w = World::new();
    let project = php_project(&w);
    package_with_ways_back(&w);
    symlink("../ext", w.repo().join("ext")).unwrap();
    symlink("../../ext/foo", w.repo().join("vendor/acme/foo")).unwrap();
    let sandbox = w.create(&project, &[]);
    assert_one_package(&w, &sandbox, &["vendor/acme/foo/src/helpers.php"]);
}

/// Nothing in `vendor` names it, so it is a package by its `composer.json`.
#[test]
fn a_php_package_in_another_package_is_copied_once() {
    let w = World::new();
    let project = php_project(&w);
    package_with_ways_back(&w);
    w.write("ext/composer.json", "{}");
    w.write("ext/top.php", "<?php\n");
    symlink("../ext", w.repo().join("all")).unwrap();
    symlink("../../../ext/foo", w.repo().join("vendor/acme/foo")).unwrap();
    let sandbox = w.create(&project, &[]);
    assert!(sandbox.root().join("all/top.php").is_file());
    let places = ["vendor/acme/foo/src/helpers.php", "all/foo/src/helpers.php"];
    assert_one_package(&w, &sandbox, &places);
}
