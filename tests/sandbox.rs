//! The sandbox copies a project the way a real audit would, and the original must come out
//! of every test exactly as it went in.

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
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let cache = base.join("cache");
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

#[test]
fn leaves_out_the_listed_folders() {
    let w = World::new();
    let project = w.default_project();
    for dir in [
        ".git",
        ".hg",
        "venv",
        ".venv",
        "node_modules",
        "__pycache__",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
        ".tox",
        ".nox",
        "target",
        "pkg/__pycache__",
        "deep/er/node_modules",
        "mine",
    ] {
        w.write(&format!("repo/{dir}/f.txt"), "x");
    }
    let sandbox = w.create(&project, &["mine"]);
    for gone in [
        ".git",
        ".hg",
        "venv",
        ".venv",
        "node_modules",
        "__pycache__",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
        ".tox",
        ".nox",
        "target",
        "pkg/__pycache__",
        "deep/er/node_modules",
        "mine",
    ] {
        assert!(!sandbox.root().join(gone).exists(), "{gone}");
    }
    assert!(sandbox.root().join("deep/er").is_dir());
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
    w.write("repo/.venv/lib/site.py", "s");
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
    let socket = sandbox.runtime_dir().join("w00.sock");
    assert!(socket.as_os_str().len() < 100, "{socket:?}");
}

#[test]
fn skips_sockets_fifos_and_reports_unreadable_files() {
    let w = World::new();
    let project = w.default_project();
    let _listener = std::os::unix::net::UnixListener::bind(w.repo().join("s.sock")).unwrap();
    let fifo = std::ffi::CString::new(w.repo().join("pipe").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc_mkfifo(fifo.as_ptr(), 0o644) }, 0);
    w.write("repo/ok.txt", "fine");
    let sandbox = w.create(&project, &[]);
    assert!(!sandbox.root().join("s.sock").exists());
    assert!(fs::symlink_metadata(sandbox.root().join("s.sock")).is_err());
    assert!(fs::symlink_metadata(sandbox.root().join("pipe")).is_err());
    assert!(sandbox.root().join("ok.txt").exists());
}

unsafe extern "C" {
    #[link_name = "mkfifo"]
    fn libc_mkfifo(path: *const std::ffi::c_char, mode: u32) -> i32;
}

#[test]
fn an_unreadable_file_is_an_error_that_names_it() {
    if unsafe { geteuid() } == 0 {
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

unsafe extern "C" {
    fn geteuid() -> u32;
}

#[test]
fn the_audited_file_must_be_in_the_copy() {
    let w = World::new();
    let project = w.default_project();
    let error = w.try_create(&project, &["pkg"]).err().unwrap();
    let text = error.to_string();
    assert!(text.contains("mod.py"), "{text}");
    assert!(text.contains("exclude"), "{text}");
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
    let second = Sandbox::create_in(&project, &[], &inside).unwrap();
    assert!(!second.root().join("home/.cache/chaos/sandboxes").exists());
    assert!(second.root().join("pkg/mod.py").exists());
    drop(first);
}

fn spawn_and_finish() -> u32 {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

#[test]
fn deletes_sandboxes_of_dead_processes() {
    let w = World::new();
    let project = w.default_project();
    let dead = spawn_and_finish();
    let stale = sandbox_dir(&w).join(format!("{dead}-0a1b2c3d"));
    fs::create_dir_all(stale.join("p/sub")).unwrap();
    fs::write(stale.join("p/sub/f"), "x").unwrap();
    fs::set_permissions(stale.join("p/sub"), fs::Permissions::from_mode(0o500)).unwrap();
    let _sandbox = w.create(&project, &[]);
    assert!(!stale.exists());
}

#[test]
fn keeps_sandboxes_of_living_processes() {
    let w = World::new();
    let project = w.default_project();
    let mut alive = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let theirs = sandbox_dir(&w).join(format!("{}-0a1b2c3d", alive.id()));
    fs::create_dir_all(theirs.join("p")).unwrap();
    let _sandbox = w.create(&project, &[]);
    let survived = theirs.exists();
    alive.kill().unwrap();
    alive.wait().unwrap();
    assert!(survived);
}

#[test]
fn cleanup_only_touches_matching_folders_and_never_follows_links() {
    let w = World::new();
    let project = w.default_project();
    let dead = spawn_and_finish();
    let precious = w.write("precious/keep.txt", "keep");
    let folder = sandbox_dir(&w);
    fs::create_dir_all(&folder).unwrap();
    // A link with a matching name that leads to a folder outside.
    symlink(
        w.base.join("precious"),
        folder.join(format!("{dead}-deadbeef")),
    )
    .unwrap();
    // A folder with a name that does not match, and one that holds a link inside.
    fs::create_dir_all(folder.join("notes")).unwrap();
    fs::create_dir_all(folder.join(format!("{dead}-cafef00d/p"))).unwrap();
    symlink(
        w.base.join("precious"),
        folder.join(format!("{dead}-cafef00d/p/l")),
    )
    .unwrap();
    fs::create_dir_all(folder.join(format!("{dead}-ZZZZ"))).unwrap();
    fs::create_dir_all(folder.join(format!("{dead}"))).unwrap();
    fs::create_dir_all(folder.join("0-12345678")).unwrap();
    let _sandbox = w.create(&project, &[]);
    assert!(precious.exists());
    assert!(folder.join("notes").exists());
    assert!(folder.join(format!("{dead}-ZZZZ")).exists());
    assert!(folder.join(format!("{dead}")).exists());
    assert!(folder.join("0-12345678").exists());
    // The matching link is not a folder, so it is left alone.
    assert!(fs::symlink_metadata(folder.join(format!("{dead}-deadbeef"))).is_ok());
    // The matching folder is deleted, and the link inside went without its target.
    assert!(!folder.join(format!("{dead}-cafef00d")).exists());
}

#[test]
fn two_processes_may_clean_at_the_same_time() {
    let w = World::new();
    let project = w.default_project();
    let dead = spawn_and_finish();
    let folder = sandbox_dir(&w);
    for i in 0..40 {
        let stale = folder.join(format!("{dead}-{i:08x}"));
        fs::create_dir_all(stale.join("p/a/b")).unwrap();
        fs::write(stale.join("p/a/b/f"), "x").unwrap();
    }
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let sandbox = Sandbox::create_in(&project, &[], &w.cache).unwrap();
                assert!(sandbox.root().join("pkg/mod.py").exists());
            });
        }
    });
    let left: Vec<_> = fs::read_dir(&folder).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
}
