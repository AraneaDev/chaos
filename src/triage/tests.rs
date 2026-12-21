use super::*;
use crate::project::git::test_git;
use std::fs;

struct Folder {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Folder {
    fn new() -> Folder {
        let tmp = tempfile::Builder::new()
            .prefix("t")
            .tempdir_in("/tmp")
            .unwrap();
        let root = tmp.path().canonicalize().unwrap().join("repo");
        fs::create_dir_all(&root).unwrap();
        Folder { _tmp: tmp, root }
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn user(&self) -> UserSettings {
        UserSettings {
            allowed_folders: vec![self.root.clone()],
            allow_project_commands: false,
        }
    }

    /// The files a triage of the whole folder would audit, relative to it.
    fn sources(&self) -> Vec<String> {
        let found = sources(std::slice::from_ref(&self.root), None, &self.user()).unwrap();
        let mut names: Vec<String> = (found.planned.iter())
            .map(|planned| shown_below(&planned.file, &self.root))
            .collect();
        names.sort();
        names
    }
}

fn shown_below(file: &Path, root: &Path) -> String {
    file.strip_prefix(root).unwrap().display().to_string()
}

fn row(file: &str, score: Option<u8>, survived: usize, not_reached: usize) -> TriageRow {
    TriageRow {
        file: file.to_string(),
        run: None,
        score,
        mutants: survived + not_reached + 4,
        survived,
        not_reached,
        ignored: 0,
        partial: false,
        worst: None,
    }
}

#[test]
fn the_weakest_file_comes_first() {
    let mut rows = vec![
        row("a.py", Some(50), 2, 0),
        row("none.py", None, 0, 0),
        row("b.py", Some(50), 3, 1),
        row("untested.py", Some(0), 0, 6),
        row("c.py", Some(90), 1, 0),
        row("d.py", Some(20), 4, 0),
    ];
    weakest_first(&mut rows);
    let order: Vec<&str> = rows.iter().map(|r| r.file.as_str()).collect();
    assert_eq!(
        order,
        ["untested.py", "d.py", "b.py", "a.py", "c.py", "none.py"]
    );
}

#[test]
fn tests_and_packages_are_not_audited() {
    let folder = Folder::new();
    folder.write("pyproject.toml", "");
    folder.write("package.json", "{}");
    folder.write("chaos.toml", "exclude = [\"migrations\"]\n");
    for rel in [
        "src/shop.py",
        "web/cart.ts",
        // The tests, by name and by folder.
        "tests/test_shop.py",
        "tests/helpers.py",
        "conftest.py",
        "test_root.py",
        "shop_test.py",
        "web/cart.test.ts",
        "web/cart.spec.js",
        "web/__tests__/more.ts",
        // Types only, packages, environments, hidden folders and what `exclude` names.
        "web/types.d.ts",
        "node_modules/left/index.js",
        "env/lib/inside.py",
        ".hidden/secret.py",
        ".eslintrc.js",
        "migrations/0001.py",
        // The configuration of a tool, and what is no source at all.
        "vitest.config.ts",
        "setup.py",
        "README.md",
    ] {
        folder.write(rel, "x = 1\n");
    }
    folder.write("env/pyvenv.cfg", "home = /usr\n");
    assert_eq!(folder.sources(), ["src/shop.py", "web/cart.ts"]);
}

#[test]
fn what_git_ignores_is_left_out() {
    let folder = Folder::new();
    folder.write("pyproject.toml", "");
    folder.write(".gitignore", "generated/\n*_gen.py\n");
    folder.write("shop.py", "x = 1\n");
    folder.write("gone.py", "x = 1\n");
    folder.write("generated/made.py", "x = 1\n");
    folder.write("shop_gen.py", "x = 1\n");
    test_git(&folder.root, &["init", "-q"]);
    test_git(&folder.root, &["add", "-A"]);
    test_git(&folder.root, &["commit", "-q", "-m", "start"]);
    // Not committed yet, and deleted without telling git.
    folder.write("new.py", "x = 1\n");
    fs::remove_file(folder.root.join("gone.py")).unwrap();
    assert_eq!(folder.sources(), ["new.py", "shop.py"]);
}

#[test]
fn more_files_than_the_limit_are_counted_and_not_hidden() {
    let counted = vec![
        ("a.py".to_string(), 3),
        ("b.py".to_string(), 9),
        ("c.py".to_string(), 1),
        ("d.py".to_string(), 9),
    ];
    let (chosen, left_out) = most_mutants_first(counted, 2);
    // Audited in the order of their names, whatever their size.
    assert_eq!(chosen, ["b.py", "d.py"]);
    assert_eq!(left_out, ["a.py", "c.py"]);
}

#[test]
fn the_same_failure_is_told_once() {
    let failed = told_once(vec![
        ("broken: line 1".to_string(), "b.py".to_string()),
        ("no pytest".to_string(), "c.py".to_string()),
        ("broken: line 1".to_string(), "a.py".to_string()),
    ]);
    assert_eq!(
        failed,
        [
            FailedFile {
                reason: "broken: line 1".to_string(),
                files: vec!["a.py".to_string(), "b.py".to_string()],
            },
            FailedFile {
                reason: "no pytest".to_string(),
                files: vec!["c.py".to_string()],
            },
        ]
    );
}

#[test]
fn the_time_is_shared() {
    let s = Duration::from_secs;
    // An equal share of what is left.
    assert_eq!(share(s(60), 3, s(900)), s(20));
    // A file that used only 5 of its 20 seconds leaves 55 for the other two.
    assert_eq!(share(s(55), 2, s(900)), Duration::from_millis(27_500));
    // Never more than the project allows for one audit.
    assert_eq!(share(s(3600), 2, s(900)), s(900));
}

#[test]
fn progress_never_goes_back() {
    let seen = Mutex::new(Vec::new());
    let on = |progress| seen.lock().unwrap().push(progress);
    let tracker = Tracker::new(&[10, 5], &on);
    tracker.start(0);
    tracker.audit(Progress { done: 4, total: 12 });
    // An audit can count fewer than the list did, as results it reused are not tested.
    tracker.audit(Progress {
        done: 12,
        total: 12,
    });
    tracker.start(1);
    tracker.audit(Progress { done: 1, total: 3 });
    tracker.audit(Progress { done: 3, total: 3 });
    tracker.finish();
    let seen = seen.into_inner().unwrap();
    for pair in seen.windows(2) {
        assert!(pair[1].done >= pair[0].done, "{seen:?}");
        assert!(pair[1].file >= pair[0].file, "{seen:?}");
    }
    assert!(
        seen.iter().all(|p| p.done <= p.total && p.files == 2),
        "{seen:?}"
    );
    let last = seen.last().unwrap();
    assert_eq!((last.done, last.total), (15, 15));
    assert_eq!(seen[1].text(), "file 1 of 2, 4 of 15 mutants done");
}
