//! The copy goes back to how it was, whatever a test did to it, and nothing outside it is
//! touched on the way.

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
    _tmp: TempDir,
    original: PathBuf,
    /// A folder that has nothing to do with the project.
    outside: PathBuf,
    sandbox: Sandbox,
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
        };
        let sandbox = Sandbox::create_in(&project, &[], &base.join("k")).unwrap();
        World {
            _tmp: tmp,
            original,
            outside,
            sandbox,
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
    fs::rename(&copy, world.outside.join("../moved")).unwrap();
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

#[cfg(target_os = "linux")]
#[test]
fn mount_in_the_copy_is_not_entered() {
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
        eprintln!("SKIPPED mount_in_the_copy_is_not_entered: no unprivileged user namespaces here");
        return;
    }
    let out = alone()
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "mount_body", "--nocapture"])
        .env("CHAOS_NS_CHILD", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{text}");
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
        let status = Command::new("umount").arg(world.copy(place)).status();
        assert!(status.unwrap().success());
        assert_eq!(seen(&world.outside), outside, "{place}");
        world.states().put_back_copied().unwrap();
    }
}
