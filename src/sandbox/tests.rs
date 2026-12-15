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
