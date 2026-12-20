use super::*;
use crate::project::git::test_git;
use std::fs;

/// A repository in `dir` with `files` in its first commit.
fn repo(dir: &Path, files: &[(&str, &str)]) {
    fs::create_dir_all(dir).unwrap();
    test_git(dir, &["init", "-q"]);
    write(dir, files);
    commit(dir, "start");
}

fn write(dir: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

fn commit(dir: &Path, message: &str) {
    test_git(dir, &["add", "-A"]);
    test_git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
}

/// As first and last line, which reads better in a test than a list of ranges.
fn lines(file: &Path, base: &str) -> Vec<(u32, u32)> {
    match changed_lines(file, base).unwrap() {
        ChangedLines::Lines(lines) => lines.iter().map(|r| (*r.start(), *r.end())).collect(),
        ChangedLines::WholeFile => panic!("{} counts whole", file.display()),
    }
}

fn base_of(tmp: &tempfile::TempDir) -> PathBuf {
    tmp.path().canonicalize().unwrap()
}

const TEN: &str = "a = 1\nb = 2\nc = 3\nd = 4\ne = 5\nf = 6\ng = 7\nh = 8\ni = 9\nj = 10\n";

#[test]
fn added_changed_and_deleted_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    repo(&dir, &[("a.py", TEN)]);
    let file = dir.join("a.py");
    // Line 2 changed, a line after 4 added, 7 and 8 deleted: f and i are around them now.
    let now = TEN
        .replace("b = 2", "b = 20")
        .replace("d = 4\n", "d = 4\nnew = 0\n")
        .replace("g = 7\nh = 8\n", "");
    fs::write(&file, now).unwrap();
    assert_eq!(lines(&file, "HEAD"), [(2, 2), (5, 5), (7, 8)]);
    // Moved: two lines swap places, and only those and the lines around them count.
    fs::write(&file, TEN.replace("c = 3\nd = 4\n", "d = 4\nc = 3\n")).unwrap();
    let moved = lines(&file, "HEAD");
    assert!(!moved.is_empty(), "{moved:?}");
    assert!(moved.iter().all(|(a, b)| *a >= 2 && *b <= 5), "{moved:?}");
    fs::write(&file, TEN).unwrap();
    assert_eq!(lines(&file, "HEAD"), []);
}

#[test]
fn deleted_lines_count_the_lines_around_them() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    repo(&dir, &[("a.py", TEN)]);
    let file = dir.join("a.py");
    // Removing a guard changes what the code around it does.
    let now = TEN.replace("e = 5\n", "").replace("j = 10\n", "");
    fs::write(&file, now).unwrap();
    // Around e: d and f. After the last line there is nothing, which selects nothing.
    assert_eq!(lines(&file, "HEAD"), [(4, 5), (8, 9)]);
    fs::write(&file, TEN.replace("a = 1\n", "")).unwrap();
    assert_eq!(lines(&file, "HEAD"), [(1, 1)]);
}

#[test]
fn a_hunk_header_that_does_not_parse_is_an_error_that_names_it() {
    assert_eq!(
        new_lines(b"@@ -3,2 +3,0 @@\n@@ -9 +8 @@ x\n").unwrap(),
        [3..=4, 8..=8]
    );
    for header in [
        "@@ -1 +x @@",
        "@@ -1 @@",
        "@@ -1 +2,y @@",
        "@@ -1 +4294967295,2 @@",
    ] {
        let error = new_lines(format!("{header}\n").as_bytes())
            .unwrap_err()
            .to_string();
        assert!(error.contains(header), "{error}");
    }
}

#[test]
fn a_branch_behind_its_base_counts_only_its_own_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    repo(&dir, &[("a.py", TEN)]);
    test_git(&dir, &["checkout", "-q", "-b", "feature"]);
    write(&dir, &[("a.py", &TEN.replace("b = 2", "b = 22"))]);
    commit(&dir, "feature");
    // The base moves on after the branch was made, and changes another line.
    test_git(&dir, &["checkout", "-q", "main"]);
    write(&dir, &[("a.py", &TEN.replace("i = 9", "i = 99"))]);
    commit(&dir, "main");
    test_git(&dir, &["checkout", "-q", "feature"]);
    let file = dir.join("a.py");
    assert_eq!(lines(&file, "main"), [(2, 2)]);
    // Without a merge base, the base itself.
    test_git(&dir, &["checkout", "-q", "--orphan", "alone"]);
    write(&dir, &[("a.py", &TEN.replace("j = 10", "j = 0"))]);
    commit(&dir, "alone");
    // `b = 2` is as the base has it again.
    assert_eq!(lines(&file, "main"), [(9, 10)]);
}

#[test]
fn a_renamed_file_counts_by_its_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    repo(&dir, &[("old.py", TEN)]);
    test_git(&dir, &["mv", "old.py", "new.py"]);
    let file = dir.join("new.py");
    fs::write(&file, TEN.replace("f = 6", "f = 66")).unwrap();
    assert_eq!(lines(&file, "HEAD"), [(6, 6)]);
    // Also once it is committed.
    commit(&dir, "renamed");
    assert_eq!(lines(&file, "HEAD~1"), [(6, 6)]);
    // With a new file where the old one was, git sees no rename, so it counts whole: more is
    // tested, never less.
    fs::write(dir.join("old.py"), "x = 1\n").unwrap();
    commit(&dir, "another");
    let whole = changed_lines(&file, "HEAD~2").unwrap();
    assert_eq!(whole, ChangedLines::WholeFile);
}

#[test]
fn new_and_untracked_files_count_whole() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    repo(&dir, &[("a.py", TEN)]);
    write(&dir, &[("added.py", TEN), ("loose.py", TEN)]);
    test_git(&dir, &["add", "added.py"]);
    for name in ["added.py", "loose.py"] {
        let whole = changed_lines(&dir.join(name), "HEAD").unwrap();
        assert!(matches!(whole, ChangedLines::WholeFile), "{name}");
    }
}

#[test]
fn crlf_no_line_end_at_the_end_and_bytes_that_look_binary() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    let crlf = TEN.replace('\n', "\r\n");
    let no_end = TEN.trim_end_matches('\n');
    let binary = TEN.replace("c = 3", "c = '\0'");
    repo(
        &dir,
        &[("crlf.py", &crlf), ("end.py", no_end), ("bin.py", &binary)],
    );
    let crlf_file = dir.join("crlf.py");
    fs::write(&crlf_file, crlf.replace("e = 5", "e = 55")).unwrap();
    assert_eq!(lines(&crlf_file, "HEAD"), [(5, 5)]);
    // Only the line ends: no code changed.
    fs::write(&crlf_file, TEN).unwrap();
    assert_eq!(lines(&crlf_file, "HEAD"), []);
    let end_file = dir.join("end.py");
    fs::write(&end_file, no_end.replace("j = 10", "j = 11")).unwrap();
    assert_eq!(lines(&end_file, "HEAD"), [(10, 10)]);
    let bin_file = dir.join("bin.py");
    fs::write(&bin_file, binary.replace("h = 8", "h = 88")).unwrap();
    assert_eq!(lines(&bin_file, "HEAD"), [(8, 8)]);
    assert_eq!(changed_files(&dir, "HEAD").unwrap(), [bin_file, end_file]);
}

#[test]
fn a_file_name_with_a_space_and_one_with_an_accent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    let names = ["my file.py", "café.py", "sub dir/ü \"q\".py"];
    let files: Vec<(&str, &str)> = names.iter().map(|n| (*n, TEN)).collect();
    repo(&dir, &files);
    for name in names {
        let file = dir.join(name);
        fs::write(&file, TEN.replace("c = 3", "c = 33")).unwrap();
        assert_eq!(lines(&file, "HEAD"), [(3, 3)], "{name}");
    }
    let mut changed = changed_files(&dir, "HEAD").unwrap();
    changed.sort();
    let mut expected: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).collect();
    expected.sort();
    assert_eq!(changed, expected);
}

#[test]
fn changed_files_are_the_existing_ones_below_the_folder_untracked_too() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    repo(
        &dir,
        &[
            ("app/same.py", TEN),
            ("app/edited.py", TEN),
            ("app/gone.py", TEN),
            ("app/moved.py", TEN),
            ("app/moved_and_edited.py", TEN),
            ("app/deleted_lines.py", TEN),
            ("other/edited.py", TEN),
        ],
    );
    write(
        &dir,
        &[
            ("app/edited.py", "x = 1\n"),
            ("other/edited.py", "x = 1\n"),
            ("app/loose.py", "x = 1\n"),
            ("app/.gitignore", "skipped.py\n"),
            ("app/skipped.py", "x = 1\n"),
            ("app/deleted_lines.py", &TEN.replace("c = 3\n", "")),
        ],
    );
    fs::remove_file(dir.join("app/gone.py")).unwrap();
    // Only a new name, and a new name with a change of its own.
    test_git(&dir, &["mv", "app/moved.py", "app/renamed.py"]);
    test_git(&dir, &["mv", "app/moved_and_edited.py", "app/both.py"]);
    write(&dir, &[("app/both.py", &TEN.replace("a = 1", "a = 2"))]);
    let app = dir.join("app");
    let expected: Vec<PathBuf> = [
        ".gitignore",
        "both.py",
        "deleted_lines.py",
        "edited.py",
        "loose.py",
    ]
    .iter()
    .map(|n| app.join(n))
    .collect();
    assert_eq!(changed_files(&app, "HEAD").unwrap(), expected);
    assert_eq!(changed_files(&dir, "HEAD").unwrap().len(), 6);
}

#[test]
fn a_project_below_the_top_and_a_file_through_a_link() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    repo(&dir.join("top"), &[("code/project/a.py", TEN)]);
    let file = dir.join("top/code/project/a.py");
    fs::write(&file, TEN.replace("a = 1", "a = 0")).unwrap();
    std::os::unix::fs::symlink(dir.join("top/code"), dir.join("link")).unwrap();
    assert_eq!(lines(&dir.join("link/project/a.py"), "HEAD"), [(1, 1)]);
    let found = changed_files(&dir.join("link/project"), "HEAD").unwrap();
    assert_eq!(found, [file]);
}

#[test]
fn a_base_that_is_an_option_never_reaches_git() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    repo(&dir, &[("a.py", TEN)]);
    let marker = dir.join("written");
    let file = dir.join("a.py");
    for base in [
        "-h".to_string(),
        "--output=written".to_string(),
        format!("--output={}", marker.display()),
        String::new(),
        "HEAD\n".to_string(),
    ] {
        let error = changed_lines(&file, &base).err().unwrap();
        assert!(
            matches!(error, ChangedError::Refused { .. }),
            "{base:?}: {error}"
        );
        assert!(changed_files(&dir, &base).is_err());
    }
    assert!(!marker.exists());
    assert!(!dir.join("written").exists());
}

#[test]
fn an_unknown_base_and_no_repository_are_clear_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    repo(&dir.join("r"), &[("a.py", TEN)]);
    let file = dir.join("r/a.py");
    for base in ["nope", "HEAD~5", "HEAD:a.py"] {
        let error = changed_lines(&file, base).err().unwrap().to_string();
        assert!(
            error.contains(&format!("`{base}` is not a commit")),
            "{error}"
        );
    }
    fs::write(dir.join("b.py"), TEN).unwrap();
    let error = changed_lines(&dir.join("b.py"), "HEAD").err().unwrap();
    assert!(matches!(error, ChangedError::NoRepository(_)), "{error}");
    assert!(error.to_string().contains("git repository"), "{error}");
}

/// What a repository sets in its config or its attributes never runs.
#[test]
fn nothing_of_the_repository_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = base_of(&tmp);
    repo(&dir, &[("a.py", TEN), ("b.py", TEN)]);
    let marker = dir.join("ran");
    let touch = format!("touch {}", marker.display());
    // Set after the commit, so that only Chaos could run them.
    write(&dir, &[(".gitattributes", "*.py filter=evil diff=evil\n")]);
    commit(&dir, "attributes");
    for (key, value) in [
        ("filter.evil.clean", touch.as_str()),
        ("filter.evil.process", touch.as_str()),
        ("filter.evil.required", "true"),
        ("diff.evil.textconv", touch.as_str()),
        ("diff.evil.command", touch.as_str()),
        ("diff.external", touch.as_str()),
        ("core.fsmonitor", touch.as_str()),
        ("core.pager", touch.as_str()),
        ("diff.relative", "true"),
        ("diff.interHunkContext", "10"),
        ("diff.noprefix", "true"),
    ] {
        test_git(&dir, &["config", key, value]);
    }
    // A filter whose name is not UTF-8, for `b.py`.
    let mut config = fs::read(dir.join(".git/config")).unwrap();
    config.extend(b"[filter \"\xff\"]\n\tclean = ");
    config.extend(format!("{touch}; cat\n").as_bytes());
    fs::write(dir.join(".git/config"), config).unwrap();
    fs::create_dir_all(dir.join(".git/info")).unwrap();
    fs::write(dir.join(".git/info/attributes"), b"b.py filter=\xff\n").unwrap();
    let (a, b) = (dir.join("a.py"), dir.join("b.py"));
    let now = TEN.replace("b = 2", "b = 3").replace("e = 5", "e = 6");
    for file in [&a, &b] {
        fs::write(file, &now).unwrap();
        assert_eq!(lines(file, "HEAD"), [(2, 2), (5, 5)]);
    }
    assert_eq!(changed_files(&dir, "HEAD").unwrap(), [a, b]);
    assert!(!marker.exists(), "a command of the repository ran");

    // A partial clone fetches a blob that it lacks to compare it, through the ssh command of
    // the repository.
    let clone = dir.join("clone");
    repo(&clone, &[("a.py", TEN)]);
    let fetched = dir.join("fetched");
    let ssh = format!("touch {}; false", fetched.display());
    for (key, value) in [
        ("core.repositoryformatversion", "1"),
        ("extensions.partialClone", "origin"),
        ("remote.origin.promisor", "true"),
        ("remote.origin.url", "ssh://example.invalid/r"),
        ("core.sshCommand", &ssh),
    ] {
        test_git(&clone, &["config", key, value]);
    }
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD:a.py"])
        .current_dir(&clone)
        .output()
        .unwrap();
    let blob = String::from_utf8(out.stdout).unwrap();
    let blob = blob.trim();
    let objects = clone.join(".git/objects");
    fs::remove_file(objects.join(&blob[..2]).join(&blob[2..])).unwrap();
    let file = clone.join("a.py");
    fs::write(&file, TEN.replace("b = 2", "b = 3")).unwrap();
    assert!(changed_lines(&file, "HEAD").is_err());
    assert!(
        !fetched.exists(),
        "git fetched through the ssh command of the repository"
    );
}
