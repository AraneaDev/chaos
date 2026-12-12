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
    let other = io::Error::from_raw_os_error(libc::EACCES);
    let text = copy_error(Path::new("/p/secret"), Path::new("/c"), other).to_string();
    assert!(text.contains("/p/secret"), "{text}");
    assert!(!text.contains("disk is full"), "{text}");
}
