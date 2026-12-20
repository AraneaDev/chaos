use super::*;

#[test]
fn cache_base_prefers_xdg_then_home_then_the_database() {
    let database = || Some(PathBuf::from("/db"));
    assert_eq!(
        cache_base_from(Some("/x".into()), Some("/h".into()), database),
        Some(PathBuf::from("/x"))
    );
    assert_eq!(
        cache_base_from(None, Some("/h".into()), database),
        Some(PathBuf::from("/h/.cache"))
    );
    assert_eq!(
        cache_base_from(None, None, database),
        Some(PathBuf::from("/db/.cache"))
    );
    assert_eq!(cache_base_from(None, None, || None), None);
}

#[test]
fn a_relative_cache_or_home_setting_is_ignored() {
    let database = || Some(PathBuf::from("/db"));
    assert_eq!(
        cache_base_from(Some("rel".into()), Some("/h".into()), database),
        Some(PathBuf::from("/h/.cache"))
    );
    assert_eq!(
        cache_base_from(None, Some("relative/home".into()), database),
        Some(PathBuf::from("/db/.cache"))
    );
    assert_eq!(
        cache_base_from(None, Some("relative/home".into()), || None),
        None
    );
}

#[test]
fn a_full_disk_is_named_with_the_place_and_the_way_out() {
    let full = io::Error::from_raw_os_error(libc::ENOSPC);
    let text = copy_error(Path::new("/p/big.bin"), Path::new("/cache/sandboxes"), full).to_string();
    assert!(text.contains("disk is full"), "{text}");
    assert!(text.contains("/cache/sandboxes"), "{text}");
    assert!(text.contains("exclude"), "{text}");
    let quota = io::Error::from_raw_os_error(libc::EDQUOT);
    let text = copy_error(Path::new("/p/big.bin"), Path::new("/c"), quota).to_string();
    assert!(text.contains("disk is full"), "{text}");
    let other = io::Error::from_raw_os_error(libc::EACCES);
    let text = copy_error(Path::new("/p/secret"), Path::new("/c"), other).to_string();
    assert!(text.contains("/p/secret"), "{text}");
    assert!(!text.contains("disk is full"), "{text}");
}

#[test]
fn locking_tells_a_held_lock_from_a_file_system_that_cannot_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock");
    let first = fs::File::create(&path).unwrap();
    let second = fs::File::open(&path).unwrap();
    assert!(remove::lock_exclusive(&first).unwrap());
    // Somebody else holds it: not an error, the caller tries another folder.
    assert!(!remove::lock_exclusive(&second).unwrap());
    // A descriptor that cannot be locked at all is an error to report, not to retry.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let unlockable = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(&path)
            .unwrap();
        assert!(remove::lock_exclusive(&unlockable).is_err());
    }
}

#[test]
fn a_large_copy_is_named_with_its_three_biggest_folders() {
    const MB: u64 = 1024 * 1024;
    let folders: BTreeMap<OsString, u64> = [
        ("src", 10 * MB),
        ("data", 400 * MB),
        ("dumps", 300 * MB),
        ("models", 200 * MB),
        (".", MB),
    ]
    .into_iter()
    .map(|(name, bytes)| (OsString::from(name), bytes))
    .collect();
    let size = CopySize::from_folders(folders);
    let note = size.note(LARGE_COPY).unwrap();
    assert!(note.contains("911 MB"), "{note}");
    assert!(
        note.contains("data (400 MB), dumps (300 MB), models (200 MB)"),
        "{note}"
    );
    assert!(!note.contains("src ("), "{note}");
    assert!(note.contains("`exclude`"), "{note}");
}

#[test]
fn a_copy_of_ordinary_size_gets_no_note() {
    let folders = BTreeMap::from([(OsString::from("src"), 499 * 1024 * 1024)]);
    assert_eq!(CopySize::from_folders(folders).note(LARGE_COPY), None);
}

#[test]
fn own_places_are_real_paths_before_they_exist() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().canonicalize().unwrap().join("real");
    fs::create_dir_all(&real).unwrap();
    let link = tmp.path().join("link");
    symlink(&real, &link).unwrap();
    // As a copy walking the project will meet them, once they are made.
    let (sandboxes, runs) = own_places(&link.join("cache"));
    assert_eq!(sandboxes, real.join("cache/chaos/sandboxes"));
    assert_eq!(runs, real.join("cache/chaos/runs"));
    fs::create_dir_all(real.join("cache/chaos/runs")).unwrap();
    assert_eq!(
        own_places(&link.join("cache")).1,
        real.join("cache/chaos/runs")
    );
}
