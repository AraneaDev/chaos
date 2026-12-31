use super::*;
use std::os::unix::fs::symlink;
use std::time::Duration;

fn entry(file: &str, function: &str, replacement: &str, reason: &str) -> Entry {
    let key = MutantKey {
        function: function.into(),
        statement: "if total>100:".into(),
        mutator: Mutator::Boundary,
        original: "total>100".into(),
        replacement: replacement.into(),
        occurrence: 1,
        of: 1,
    };
    Entry::new(file, &key, reason)
}

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let mut names: Vec<String> =
        (entries.map(|e| e.unwrap().file_name().into_string().unwrap())).collect();
    names.sort();
    names
}

#[test]
fn two_entries_write_the_same_file_in_any_order() {
    let a = entry(
        "src/pricing.py",
        "apply_discount",
        "total>=100",
        "Exactly 100 cannot occur.",
    );
    let b = entry("src/b.py", "f", "total==100", "Another.");
    let c = entry(
        "src/pricing.py",
        "apply_discount",
        "total<100",
        "And one more.",
    );
    let written = |order: &[&Entry]| {
        let tmp = tempfile::tempdir().unwrap();
        let mut ignored = Ignored::default();
        for entry in order {
            ignored.set((*entry).clone());
            save(tmp.path(), &ignored).unwrap();
        }
        assert_eq!(load_ignored(tmp.path()).unwrap(), ignored);
        assert_eq!(
            names(&tmp.path().join(".chaos")),
            ["ignored.json"],
            "nothing else stays"
        );
        fs::read_to_string(tmp.path().join(".chaos/ignored.json")).unwrap()
    };
    let first = written(&[&a, &b, &c]);
    assert_eq!(first, written(&[&c, &b, &a]));
    assert_eq!(first, written(&[&b, &a, &c]));
    assert!(
        first.starts_with(
            "{\n  \"version\": 1,\n  \"ignored\": [\n    {\n      \"file\": \"src/b.py\",\n"
        ),
        "{first}"
    );
    assert!(first.ends_with("\n    }\n  ]\n}\n"), "{first}");
    let expected = "    {
      \"file\": \"src/pricing.py\",
      \"function\": \"apply_discount\",
      \"statement\": \"if total>100:\",
      \"mutator\": \"boundary\",
      \"original\": \"total>100\",
      \"replacement\": \"total>=100\",
      \"occurrence\": 1,
      \"of\": 1,
      \"reason\": \"Exactly 100 cannot occur.\"
    }";
    assert!(first.contains(expected), "{first}");

    // The same change again has one entry, with the new reason.
    let again = entry(
        "src/pricing.py",
        "apply_discount",
        "total>=100",
        "Changed my mind.",
    );
    let changed = written(&[&a, &b, &c, &again]);
    assert_eq!(
        changed,
        first.replace("Exactly 100 cannot occur.", "Changed my mind.")
    );
}

#[test]
fn a_link_is_refused_and_nothing_is_written() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, outside) = (tmp.path().join("p"), tmp.path().join("outside"));
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let mut ignored = Ignored::default();
    ignored.set(entry("a.py", "f", "total>=100", "why"));
    let is_link = |error: IgnoredError| matches!(error, IgnoredError::Link(_));

    // A link for the folder, to a folder and to nothing.
    for target in [outside.clone(), tmp.path().join("nowhere")] {
        symlink(&target, root.join(".chaos")).unwrap();
        assert!(is_link(load_ignored(&root).unwrap_err()));
        assert!(is_link(save(&root, &ignored).unwrap_err()));
        assert!(names(&outside).is_empty());
        assert!(!tmp.path().join("nowhere").exists());
        fs::remove_file(root.join(".chaos")).unwrap();
    }

    // A link for the file.
    fs::create_dir(root.join(".chaos")).unwrap();
    let file = outside.join("ignored.json");
    fs::write(&file, "{\"version\": 1, \"ignored\": []}").unwrap();
    symlink(&file, root.join(".chaos/ignored.json")).unwrap();
    let error = load_ignored(&root).unwrap_err();
    assert!(
        error.to_string().contains("ignored.json is a link"),
        "{error}"
    );
    assert!(is_link(save(&root, &ignored).unwrap_err()));
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "{\"version\": 1, \"ignored\": []}"
    );
    assert_eq!(
        names(&root.join(".chaos")),
        ["ignored.json"],
        "no file is left behind"
    );

    // A folder in the place of either.
    fs::remove_file(root.join(".chaos/ignored.json")).unwrap();
    fs::create_dir(root.join(".chaos/ignored.json")).unwrap();
    assert!(matches!(
        load_ignored(&root),
        Err(IgnoredError::NotA { what: "file", .. })
    ));
    assert!(save(&root, &ignored).is_err());
    fs::remove_dir_all(root.join(".chaos")).unwrap();
    fs::write(root.join(".chaos"), "").unwrap();
    assert!(matches!(
        load_ignored(&root),
        Err(IgnoredError::NotA { what: "folder", .. })
    ));
    assert!(save(&root, &ignored).is_err());
    assert_eq!(fs::read_to_string(root.join(".chaos")).unwrap(), "");
}

#[test]
fn without_a_file_nothing_is_ignored_and_nothing_is_made() {
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(load_ignored(tmp.path()).unwrap(), Ignored::default());
    fs::create_dir(tmp.path().join(".chaos")).unwrap();
    assert_eq!(load_ignored(tmp.path()).unwrap(), Ignored::default());
    assert_eq!(names(tmp.path()), [".chaos"]);
    assert!(names(&tmp.path().join(".chaos")).is_empty());
}

#[test]
fn a_broken_file_is_an_error_that_names_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ignored = Ignored::default();
    ignored.set(entry("a.py", "f", "total>=100", "why"));
    save(tmp.path(), &ignored).unwrap();
    let path = tmp.path().join(".chaos/ignored.json");
    let whole = fs::read_to_string(&path).unwrap();
    let one = entry("a.py", "f", "total>=100", "why");
    let on_disk = OnDisk {
        version: VERSION,
        ignored: vec![one.clone(), one],
    };
    let twice = serde_json::to_string(&on_disk).unwrap();
    for (text, expected) in [
        ("", "is broken"),
        ("[]", "is broken"),
        ("{\"version\": 1}", "missing field `ignored`"),
        ("{\"version\": 2, \"ignored\": []}", "version 2"),
        (
            "{\"version\": 1, \"ignored\": [], \"more\": 1}",
            "unknown field `more`",
        ),
        (
            &whole.replace("\"of\"", "\"line\": 3, \"of\""),
            "unknown field `line`",
        ),
        (&whole.replace("boundary", "eaten"), "eaten"),
        (&whole.replace("\"why\"", "\"\""), "the reason is empty"),
        (&whole.replace("\"why\"", "\"a\\nb\""), "one line"),
        (&twice, "twice"),
    ] {
        fs::write(&path, text).unwrap();
        let error = load_ignored(tmp.path()).unwrap_err().to_string();
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

#[test]
fn a_reason_is_one_line_of_1_to_500_characters() {
    assert_eq!(checked_reason("  why  ").unwrap(), "why");
    let most = "é".repeat(500);
    assert_eq!(checked_reason(&format!(" {most}\n")).unwrap(), most);
    let wrong = [
        "",
        "  \n ",
        "a\nb",
        "a\rb",
        &"x".repeat(501),
        "a\u{2028}b",
        "a\u{2029}b",
        "a\u{85}b",
        "a\u{1b}[31mb",
        "a\0b",
        "a\tb",
    ];
    for wrong in wrong {
        assert!(
            matches!(checked_reason(wrong), Err(IgnoredError::Reason(_))),
            "{wrong:?}"
        );
    }
}

#[test]
fn two_that_change_the_file_at_once_lose_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (cache, root) = (tmp.path().join("cache"), tmp.path().join("p"));
    fs::create_dir_all(&root).unwrap();
    let threads = 8;
    let rounds = 5;
    for round in 0..rounds {
        let barrier = std::sync::Barrier::new(threads);
        std::thread::scope(|scope| {
            for thread in 0..threads {
                let (barrier, cache, root) = (&barrier, &cache, &root);
                scope.spawn(move || {
                    let replacement = format!("total>={round}{thread}");
                    let entry = entry("a.py", "f", &replacement, "why");
                    barrier.wait();
                    update_in(cache, root, |ignored| {
                        ignored.set(entry);
                        Ok(())
                    })
                    .unwrap();
                });
            }
        });
    }
    assert_eq!(
        load_ignored(&root).unwrap().entries().len(),
        threads * rounds
    );
    let locks = names(&cache.join("chaos/locks"));
    assert_eq!(locks.len(), 1, "one for the project: {locks:?}");
    assert!(
        names(&root).iter().all(|n| n == ".chaos"),
        "no lock in the project"
    );
}

#[test]
fn a_lock_that_is_held_too_long_is_an_error_that_names_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (cache, root) = (tmp.path().join("cache"), tmp.path().join("p"));
    let held = lock(&cache, &root, Duration::from_secs(1)).unwrap();
    let began = std::time::Instant::now();
    let error = lock(&cache, &root, Duration::from_millis(300)).unwrap_err();
    assert!(began.elapsed() >= Duration::from_millis(300));
    let locks = cache.join("chaos/locks");
    let name = &names(&locks)[0];
    let text = error.to_string();
    assert!(
        text.contains(&locks.join(name).display().to_string()),
        "{text}"
    );
    drop(held);
    lock(&cache, &root, Duration::from_secs(1)).unwrap();
}

#[test]
fn an_error_with_the_temporary_file_names_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join(".chaos/.ignored.json.new")).unwrap();
    let mut ignored = Ignored::default();
    ignored.set(entry("a.py", "f", "total>=100", "why"));
    let error = save(root, &ignored).unwrap_err().to_string();
    assert!(error.contains(".chaos/.ignored.json.new"), "{error}");
    assert!(!root.join(".chaos/ignored.json").exists());
}

#[test]
fn a_reason_that_nobody_has_seen_is_told_before_it_goes() {
    let tmp = tempfile::tempdir().unwrap();
    let run = crate::reopen::tests::run_of(tmp.path(), &"abc123".parse().unwrap());
    let there = &run.mutants[0];
    let mut ignored = Ignored::default();
    ignored.set(Entry::new("a.py", &there.key, "Theirs."));
    let numbers: Vec<u32> = run.mutants.iter().map(|m| m.number).collect();
    let others = |reason, is_seen| {
        let is_seen = |at: u32, reason: &str| {
            assert_eq!((at, reason), (there.number, "Theirs."));
            is_seen
        };
        other_reasons(&run, "a.py", &numbers, reason, &ignored, &is_seen)
    };
    let theirs = vec![(there.number, "Theirs.".to_string())];
    assert_eq!(others(Some("Mine."), false), theirs);
    assert_eq!(others(None, false), theirs);
    assert_eq!(others(Some("Theirs."), false), []);
    assert_eq!(others(Some("Mine."), true), []);
}
