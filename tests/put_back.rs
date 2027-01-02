//! The copy goes back to how it was, whatever a test did to it, and nothing outside it is
//! touched on the way.

#[cfg(target_os = "linux")]
mod common;

use chaos::project::Project;
use chaos::sandbox::{CopyStates, PutBackError, Sandbox};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

struct World {
    original: PathBuf,
    /// A folder that has nothing to do with the project.
    outside: PathBuf,
    sandbox: Sandbox,
    // After the sandbox, which can delete the read-only folders of the copy.
    _tmp: TempDir,
}

impl World {
    fn new() -> World {
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let original = base.join("repo");
        let outside = base.join("outside");
        for (path, text) in [
            ("repo/price.py", "x = 1\n"),
            ("repo/pkg/a.py", "a = 1\n"),
            ("repo/pkg/deep/b.py", "b = 1\n"),
            ("repo/data/one.txt", "one"),
            ("repo/data/two.txt", "two"),
            ("outside/keep.txt", "keep"),
        ] {
            let path = base.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        symlink("data/one.txt", original.join("link")).unwrap();
        chmod(&original.join("data/two.txt"), 0o444);
        chmod(&original.join("pkg/deep"), 0o555);
        let project = Project {
            copy_root: original.clone(),
            root: original.clone(),
            file: original.join("price.py"),
            python: PathBuf::from("python3"),
            python_version: (3, 14),
            pytest_version: (9, 0),
            plugins: vec![],
            notes: vec![],
        };
        let sandbox = Sandbox::create_in(&project, &[], &base.join("k")).unwrap();
        World {
            original,
            outside,
            sandbox,
            _tmp: tmp,
        }
    }

    fn copy(&self, path: &str) -> PathBuf {
        self.sandbox.root().join(path)
    }

    fn states(&self) -> CopyStates {
        self.sandbox.states()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // Or the temporary folder cannot be deleted.
        chmod(&self.original.join("pkg/deep"), 0o755);
    }
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn set_modified(path: &Path, time: SystemTime) {
    let file = fs::File::open(path).unwrap();
    file.set_modified(time).unwrap();
}

/// Everything below `folder` that a program can see: the kind, the permissions, the time
/// and the contents of each entry.
fn seen(folder: &Path) -> BTreeMap<PathBuf, (u32, i128, Vec<u8>)> {
    let mut found = BTreeMap::new();
    let mut todo = vec![folder.to_path_buf()];
    while let Some(path) = todo.pop() {
        let meta = fs::symlink_metadata(&path).unwrap();
        let contents = if meta.is_symlink() {
            let text = fs::read_link(&path).unwrap();
            text.into_os_string().into_encoded_bytes()
        } else if meta.is_file() {
            fs::read(&path).unwrap()
        } else {
            Vec::new()
        };
        if meta.is_dir() {
            todo.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        }
        let time = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
        let rel = path.strip_prefix(folder).unwrap().to_path_buf();
        found.insert(rel, (meta.mode(), time, contents));
    }
    found
}

/// One thing a test can do, with the copy as its current folder.
type Change = (&'static str, fn(&World));

const CHANGES: [Change; 19] = [
    ("new file", |w| fs::write(w.copy("new"), "new").unwrap()),
    ("new file in a folder", |w| {
        fs::write(w.copy("pkg/new"), "new").unwrap();
    }),
    ("new folders that keep everyone out", |w| {
        fs::create_dir_all(w.copy("out/deep")).unwrap();
        fs::write(w.copy("out/deep/file"), "").unwrap();
        chmod(&w.copy("out/deep"), 0);
        chmod(&w.copy("out"), 0);
    }),
    ("new file in a read-only folder", |w| {
        chmod(&w.copy("pkg/deep"), 0o755);
        fs::write(w.copy("pkg/deep/new"), "").unwrap();
        chmod(&w.copy("pkg/deep"), 0o555);
    }),
    ("other contents", |w| {
        fs::write(w.copy("pkg/a.py"), "a = 12345\n").unwrap();
    }),
    ("shorter contents", |w| {
        fs::write(w.copy("pkg/a.py"), "").unwrap();
    }),
    ("other contents that hide", |w| {
        let path = w.copy("pkg/a.py");
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, "a = 2\n").unwrap();
        set_modified(&path, time);
    }),
    ("other time", |w| {
        set_modified(&w.copy("pkg/a.py"), SystemTime::UNIX_EPOCH);
    }),
    ("other permissions", |w| {
        chmod(&w.copy("pkg/a.py"), 0);
        chmod(&w.copy("data/two.txt"), 0o777);
        chmod(&w.copy("pkg"), 0o700);
        chmod(&w.copy("data"), 0);
    }),
    ("file replaced by another", |w| {
        fs::write(w.copy("new"), "a = 2\n").unwrap();
        fs::rename(w.copy("new"), w.copy("pkg/a.py")).unwrap();
    }),
    ("file replaced by a folder", |w| {
        fs::remove_file(w.copy("pkg/a.py")).unwrap();
        fs::create_dir_all(w.copy("pkg/a.py/x")).unwrap();
    }),
    ("folder replaced by a file", |w| {
        fs::remove_dir_all(w.copy("data")).unwrap();
        fs::write(w.copy("data"), "").unwrap();
    }),
    ("file replaced by a link", |w| {
        fs::remove_file(w.copy("pkg/a.py")).unwrap();
        symlink(w.original.join("pkg/a.py"), w.copy("pkg/a.py")).unwrap();
    }),
    ("file replaced by a hard link", |w| {
        fs::remove_file(w.copy("data/one.txt")).unwrap();
        fs::hard_link(w.outside.join("keep.txt"), w.copy("data/one.txt")).unwrap();
    }),
    ("folder replaced by a link", |w| {
        fs::remove_dir_all(w.copy("data")).unwrap();
        symlink(&w.outside, w.copy("data")).unwrap();
        symlink(&w.outside, w.copy("new")).unwrap();
    }),
    ("file deleted", |w| {
        fs::remove_file(w.copy("pkg/a.py")).unwrap()
    }),
    ("folders deleted", |w| {
        chmod(&w.copy("pkg/deep"), 0o755);
        fs::remove_dir_all(w.copy("pkg")).unwrap();
    }),
    ("link changed", |w| {
        fs::remove_file(w.copy("link")).unwrap();
        symlink("data/two.txt", w.copy("link")).unwrap();
    }),
    ("everything moved", |w| {
        fs::rename(w.copy("pkg"), w.copy("other")).unwrap();
        fs::rename(w.copy("data"), w.copy("pkg")).unwrap();
    }),
];

#[test]
fn every_change_is_undone() {
    let world = World::new();
    let original = seen(&world.original);
    let outside = seen(&world.outside);
    let copy = world.sandbox.root().to_path_buf();
    let copied = seen(&copy);
    world.states().note_loaded().unwrap();
    for round in 0..2 {
        for (name, change) in CHANGES {
            change(&world);
            if round == 0 {
                world.states().put_back_loaded().unwrap();
            } else {
                world.states().put_back_copied().unwrap();
            }
            assert_eq!(seen(&copy), copied, "{name}");
        }
    }
    for (_, change) in &CHANGES[..8] {
        change(&world);
    }
    world.states().put_back_copied().unwrap();
    assert_eq!(seen(&copy), copied, "several at once");
    assert_eq!(seen(&world.original), original);
    assert_eq!(seen(&world.outside), outside);
}

#[test]
fn copy_that_was_replaced_as_a_whole_comes_back() {
    let world = World::new();
    // Without the slash at the end, which would follow the link.
    let copy: PathBuf = world.sandbox.root().components().collect();
    let copied = seen(&copy);
    let outside = seen(&world.outside);
    fs::rename(&copy, world.sandbox.runtime_dir().join("moved")).unwrap();
    symlink(&world.outside, &copy).unwrap();
    world.states().put_back_copied().unwrap();
    assert_eq!(seen(&copy), copied);
    assert_eq!(seen(&world.outside), outside);
}

#[test]
fn what_loading_did_stays_until_the_next_session() {
    let world = World::new();
    let copy = world.sandbox.root().to_path_buf();
    let copied = seen(&copy);

    fs::write(world.copy("cache"), "made while loading").unwrap();
    fs::write(world.copy("data/one.txt"), "other").unwrap();
    fs::remove_file(world.copy("pkg/a.py")).unwrap();
    fs::create_dir(world.copy("made")).unwrap();
    symlink("../cache", world.copy("made/link")).unwrap();
    chmod(&world.copy("made"), 0o500);
    world.states().note_loaded().unwrap();
    let loaded = seen(&copy);

    fs::write(world.copy("cache"), "changed by a test").unwrap();
    fs::write(world.copy("pkg/a.py"), "made by a test").unwrap();
    fs::write(world.copy("data/one.txt"), "changed").unwrap();
    chmod(&world.copy("made"), 0o700);
    fs::remove_dir_all(world.copy("made")).unwrap();
    world.states().put_back_loaded().unwrap();
    assert_eq!(seen(&copy), loaded);

    world.states().put_back_copied().unwrap();
    assert_eq!(seen(&copy), copied);

    // A second session does not get what the first one kept.
    fs::write(world.copy("cache"), "second").unwrap();
    world.states().note_loaded().unwrap();
    fs::remove_file(world.copy("cache")).unwrap();
    world.states().put_back_loaded().unwrap();
    assert_eq!(fs::read(world.copy("cache")).unwrap(), b"second");
}

#[test]
fn change_right_after_the_state_was_noted_shows() {
    // The time of a change moves in steps of some milliseconds, so without waiting for the
    // next step this one could look like the write before it.
    let world = World::new();
    let path = world.copy("data/one.txt");
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for _ in 0..30 {
        fs::write(&path, "abc").unwrap();
        set_modified(&path, time);
        world.states().note_loaded().unwrap();
        fs::write(&path, "xyz").unwrap();
        set_modified(&path, time);
        world.states().put_back_loaded().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"abc");
        fs::write(&path, "xyz").unwrap();
        set_modified(&path, time);
        world.states().put_back_loaded().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"abc");
    }
}

/// Asking changes nothing, also for a folder that keeps its owner out.
#[test]
fn what_is_no_longer_as_it_was_is_named() {
    let world = World::new();
    let states = world.states();
    let changed = || states.changed().unwrap();
    assert_eq!(changed(), None);
    chmod(&world.copy("pkg/deep"), 0o000);
    states.note_loaded().unwrap();
    for _ in 0..2 {
        assert_eq!(changed(), None);
    }
    let place = |path: &str| Some(PathBuf::from(path));
    fs::write(world.copy("data/one.txt"), "one").unwrap();
    assert_eq!(changed(), place("data/one.txt"), "also with the same text");
    states.put_back_loaded().unwrap();
    assert_eq!(changed(), None);
    // It was there for a moment, and tests side by side can both want it.
    fs::write(world.copy("data/new"), "").unwrap();
    fs::remove_file(world.copy("data/new")).unwrap();
    assert_eq!(changed(), place("data"));
    states.put_back_loaded().unwrap();
    fs::remove_file(world.copy("pkg/a.py")).unwrap();
    assert_eq!(changed(), place("pkg"));
    states.put_back_loaded().unwrap();
    assert_eq!(changed(), None);
}

#[test]
fn file_stays_the_same_file_for_who_has_it_open() {
    let world = World::new();
    world.states().note_loaded().unwrap();
    let path = world.copy("data/one.txt");
    let before = fs::metadata(&path).unwrap().ino();
    fs::write(&path, "a lot more than there was").unwrap();
    world.states().put_back_loaded().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"one");
    assert_eq!(fs::metadata(&path).unwrap().ino(), before);
}

#[test]
fn original_that_changed_is_an_error_when_it_is_needed() {
    type Edit = fn(&Path);
    let edits: [Edit; 3] = [
        |path| fs::write(path, "two").unwrap(),
        |path| set_modified(path, SystemTime::UNIX_EPOCH),
        |path| fs::remove_file(path).unwrap(),
    ];
    for edit in edits {
        let world = World::new();
        let original = world.original.join("data/one.txt");
        edit(&original);
        // Nothing has to come from it yet.
        world.states().put_back_copied().unwrap();
        fs::write(world.copy("data/one.txt"), "changed").unwrap();
        let error = world.states().put_back_copied().unwrap_err();
        assert!(
            matches!(&error, PutBackError::Changed { path } if *path == original),
            "{error:?}"
        );
    }
}

#[test]
fn fifo_and_socket_made_while_loading_stay() {
    let world = World::new();
    let status = Command::new("mkfifo")
        .arg(world.copy("fifo"))
        .status()
        .unwrap();
    assert!(status.success());
    let _socket = std::os::unix::net::UnixListener::bind(world.copy("s")).unwrap();
    world.states().note_loaded().unwrap();
    let before = seen(world.sandbox.root());
    fs::remove_file(world.copy("fifo")).unwrap();
    world.states().put_back_loaded().unwrap();
    let kinds = |tree: BTreeMap<PathBuf, (u32, i128, Vec<u8>)>| -> Vec<(PathBuf, u32)> {
        tree.into_iter()
            .map(|(path, (mode, ..))| (path, mode))
            .collect()
    };
    assert_eq!(kinds(seen(world.sandbox.root())), kinds(before));

    // Nobody can put the server back behind it.
    fs::remove_file(world.copy("s")).unwrap();
    let error = world.states().put_back_loaded().unwrap_err();
    assert!(error.to_string().contains("/s back as it was"), "{error}");
}

/// Runs the test `body` of this file where it may mount, and returns what it printed.
/// `None` when this system does not allow that.
#[cfg(target_os = "linux")]
fn in_namespace(body: &str) -> Option<String> {
    let alone = || {
        let mut command = Command::new("unshare");
        command.args(["--user", "--map-root-user", "--mount"]);
        command
    };
    if !alone()
        .arg("true")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        eprintln!("SKIPPED {body}: no unprivileged user namespaces here");
        return None;
    }
    let out = alone()
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", body, "--nocapture"])
        .env("CHAOS_NS_CHILD", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{text}");
    Some(text.into_owned())
}

#[cfg(target_os = "linux")]
#[test]
fn mount_in_the_copy_is_not_entered() {
    in_namespace("mount_body");
}

/// Runs inside the namespace of the test above, where this process may mount.
#[cfg(target_os = "linux")]
#[test]
fn mount_body() {
    if std::env::var_os("CHAOS_NS_CHILD").is_none() {
        return;
    }
    let world = World::new();
    let outside = seen(&world.outside);
    let mount = |args: &[&Path]| {
        assert!(Command::new("mount").args(args).status().unwrap().success());
    };
    // Once over a folder of the project and once on a new one.
    for place in ["data", "new"] {
        let _ = fs::create_dir(world.copy(place));
        mount(&[Path::new("--bind"), &world.outside, &world.copy(place)]);
        let error = world.states().put_back_copied().unwrap_err();
        assert!(error.to_string().contains("mount point"), "{error}");
        if place == "data" {
            let file = world.original.join("data/one.txt");
            let error = world.sandbox.replace_file(&file, "x").unwrap_err();
            assert!(error.to_string().contains("mount point"), "{error}");
        }
        let status = Command::new("umount").arg(world.copy(place)).status();
        assert!(status.unwrap().success());
        assert_eq!(seen(&world.outside), outside, "{place}");
        world.states().put_back_copied().unwrap();
    }
}

type Edit = (&'static str, fn(&Path));

/// What somebody does to a file that is also in the copy, through its name elsewhere.
const ELSEWHERE: [Edit; 3] = [
    ("contents", |path| {
        fs::write(path, "written by somebody else").unwrap();
    }),
    ("permissions", |path| chmod(path, 0o640)),
    ("time", |path| set_modified(path, SystemTime::UNIX_EPOCH)),
];

#[test]
fn file_that_is_also_outside_the_copy_is_never_changed() {
    for (what, change) in ELSEWHERE {
        for before_loaded in [true, false] {
            let world = World::new();
            let outside = world.outside.join("keep.txt");
            let original = world.original.join("price.py");
            // A file of the copy that a test gives a second name outside it.
            let given = world.outside.join("given.txt");
            let link = || {
                fs::hard_link(&outside, world.copy("linked")).unwrap();
                fs::hard_link(&original, world.copy("linked-original")).unwrap();
                fs::remove_file(world.copy("data/one.txt")).unwrap();
                fs::hard_link(&original, world.copy("data/one.txt")).unwrap();
                fs::hard_link(world.copy("pkg/a.py"), &given).unwrap();
            };
            if before_loaded {
                link();
            }
            world.states().note_loaded().unwrap();
            let loaded = seen(world.sandbox.root());
            if !before_loaded {
                link();
            }
            for path in [&outside, &original, &given] {
                change(path);
            }
            let elsewhere = (seen(&world.outside), seen(&world.original));
            let name = format!("{what}, linked before loading: {before_loaded}");
            world.states().put_back_loaded().unwrap();
            assert_eq!(seen(world.sandbox.root()), loaded, "{name}");
            assert_eq!(
                (seen(&world.outside), seen(&world.original)),
                elsewhere,
                "{name}"
            );
            // price.py in the copy is untouched, so the changed original is not needed.
            world.states().put_back_copied().unwrap();
            assert_eq!(
                (seen(&world.outside), seen(&world.original)),
                elsewhere,
                "{name}, as copied"
            );
        }
    }
}

#[test]
fn file_that_cannot_be_read_is_kept_all_the_same() {
    let world = World::new();
    let path = world.copy("secret");
    fs::write(&path, "made while loading").unwrap();
    chmod(&path, 0o200);
    world.states().note_loaded().unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
    assert_eq!(mode(&path), 0o200);
    for _ in 0..2 {
        let before = fs::metadata(&path).unwrap().ctime_nsec();
        world.states().put_back_loaded().unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ctime_nsec(), before);
    }
    fs::remove_file(&path).unwrap();
    world.states().put_back_loaded().unwrap();
    assert_eq!(mode(&path), 0o200);
    chmod(&path, 0o600);
    assert_eq!(fs::read(&path).unwrap(), b"made while loading");
}

#[test]
fn hard_link_that_cannot_be_read_is_an_error_and_keeps_its_permissions() {
    let world = World::new();
    let outside = world.outside.join("keep.txt");
    chmod(&outside, 0o200);
    fs::hard_link(&outside, world.copy("linked")).unwrap();
    let error = world.states().note_loaded().unwrap_err().to_string();
    assert!(
        error.contains("/linked") && error.contains("hard link"),
        "{error}"
    );
    assert_eq!(fs::metadata(&outside).unwrap().mode() & 0o777, 0o200);
}

#[test]
fn kept_files_never_go_through_a_link() {
    let world = World::new();
    fs::write(world.copy("new"), "one").unwrap();
    world.states().note_loaded().unwrap();
    let kept = world.sandbox.runtime_dir().join("kept");
    fs::rename(&kept, world.sandbox.runtime_dir().join("moved")).unwrap();
    symlink(&world.outside, &kept).unwrap();
    for name in ["1", "2"] {
        fs::write(world.outside.join(name), "not ours").unwrap();
    }
    let outside = seen(&world.outside);
    fs::remove_file(world.copy("new")).unwrap();
    world.states().put_back_loaded().unwrap();
    assert_eq!(fs::read(world.copy("new")).unwrap(), b"one");
    world.states().put_back_copied().unwrap();
    fs::write(world.copy("new"), "two").unwrap();
    world.states().note_loaded().unwrap();
    assert_eq!(seen(&world.outside), outside);
}

#[test]
fn prepared_file_never_goes_through_a_hard_link() {
    let world = World::new();
    let outside = world.outside.join("keep.txt");
    let before = seen(&world.outside);
    fs::remove_file(world.copy("price.py")).unwrap();
    fs::hard_link(&outside, world.copy("price.py")).unwrap();
    let original = world.original.join("price.py");
    world.sandbox.replace_file(&original, "prepared").unwrap();
    assert_eq!(seen(&world.outside), before);
    assert_eq!(fs::read(world.copy("price.py")).unwrap(), b"prepared");
}

/// With real pytest.
#[cfg(target_os = "linux")]
mod mounts_of_tests {
    use super::*;
    use chaos::config::Settings;
    use chaos::mutant::Outcome;
    use chaos::python::find::{FindOptions, find_mutants};
    use chaos::python::instrument::instrument;
    use chaos::python::select::select_tests;
    use chaos::schedule::{Context, Progress, Results, test_mutants};
    use std::time::Instant;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn mount_that_a_test_leaves_behind_is_not_emptied() {
        if let Some(text) = in_namespace("mounts_of_tests::body") {
            assert!(
                text.contains("cannot delete the temporary folder")
                    && text.contains("a mount point"),
                "{text}"
            );
        }
    }

    /// Runs inside the namespace of the test above.
    #[tokio::test]
    async fn body() {
        if std::env::var_os("CHAOS_NS_CHILD").is_none() {
            return;
        }
        // No other operator between 3 and 1 gives 4.
        // One fails before it unmounts. The other passes, and then pytest deletes its folder.
        let fails = "assert total(3, 1) == 4\n    umount(tmp_path)";
        let passes = "if total(3, 1) == 4:\n        umount(tmp_path)";
        for (end, noticed) in [(fails, true), (passes, false)] {
            let tmp = TempDir::with_prefix_in("c", "/tmp").unwrap();
            let base = tmp.path().canonicalize().unwrap();
            let (outside, cache) = (base.join("outside"), base.join("k"));
            for (path, text) in [
            ("outside/deep/keep.txt", "keep".to_string()),
            (
                "repo/pyproject.toml",
                "[tool.pytest.ini_options]\npythonpath = [\".\"]\naddopts = \"-p no:randomly\"\n\
                 tmp_path_retention_policy = \"failed\"\n"
                    .to_string(),
            ),
            (
                "repo/price.py",
                "def total(a, b):\n    return a + b\n".to_string(),
            ),
            (
                "repo/tests/test_price.py",
                format!(
                    "import subprocess\nfrom price import total\n\n\
                     def umount(tmp_path):\n    \
                     subprocess.run(['umount', tmp_path / 'm'], check=True)\n\n\
                     def test_mount(tmp_path):\n    (tmp_path / 'm').mkdir()\n    \
                     subprocess.run(['mount', '--bind', {outside:?}, tmp_path / 'm'], check=True)\n    \
                     {end}\n"
                ),
            ),
        ] {
            let path = base.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
            let before = seen(&outside);
            let project = Project {
                copy_root: base.join("repo"),
                root: base.join("repo"),
                file: base.join("repo/price.py"),
                python: common::python(),
                python_version: (3, 14),
                pytest_version: (9, 0),
                plugins: vec![],
                notes: vec![],
            };
            let sandbox = Sandbox::create_in(&project, &[], &cache).unwrap();
            let folder = sandbox.runtime_dir().parent().unwrap().to_path_buf();
            let results = audit(&project, &sandbox).await;
            drop(sandbox);
            let still_there = folder.join("lock").exists();
            let after = seen(&outside);

            // Before anything can fail, or the folder of this test is not deleted either.
            let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap();
            let left: Vec<&str> = (mounts.lines())
                .filter_map(|line| line.split(' ').nth(4))
                .filter(|place| Path::new(place).starts_with(&cache))
                .collect();
            for place in &left {
                assert!(
                    Command::new("umount")
                        .arg(place)
                        .status()
                        .unwrap()
                        .success()
                );
            }

            assert_eq!(after, before, "noticed: {noticed}");
            // Each mutant has left one, and none got in the way of the next.
            assert!(left.len() >= results.outcomes.len(), "{left:?}");
            for outcome in results.outcomes.values() {
                let as_expected = match outcome {
                    Outcome::Killed { .. } => noticed,
                    Outcome::Survived { .. } => !noticed,
                    _ => false,
                };
                assert!(as_expected, "{results:?}");
            }
            assert!(still_there);
            // The next run tries again.
            drop(Sandbox::create_in(&project, &[], &cache).unwrap());
            assert!(!folder.exists());
            assert_eq!(seen(&outside), before);
        }
    }

    async fn audit(project: &Project, sandbox: &Sandbox) -> Results {
        let settings = Settings {
            workers: Some(1),
            ..Settings::default()
        };
        let source = fs::read_to_string(&project.file).unwrap();
        let found = find_mutants(&source, &FindOptions::default()).unwrap();
        let mutants = &found.mutants;
        let instrumented = instrument(&source, mutants, "tok", sandbox.runtime_dir()).unwrap();
        let context = Context {
            project,
            sandbox,
            source: &source,
            instrumented: &instrumented,
            token: "tok",
            mutants,
            selection: &select_tests(project, &settings).unwrap(),
            settings: &settings,
            deadline: Instant::now() + Duration::from_secs(60),
            machine: &chaos::limits::Machine::now,
            said_when_lost: None,
        };
        test_mutants(&context, CancellationToken::new(), |_: Progress| {})
            .await
            .unwrap()
    }
}
