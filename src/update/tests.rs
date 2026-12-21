use super::*;

#[test]
fn a_release_version_is_exactly_chaos_v_and_three_numbers() {
    assert_eq!(release_version("chaos v2.0.0"), Some(Version(2, 0, 0)));
    assert_eq!(
        release_version("chaos v0.12.304"),
        Some(Version(0, 12, 304))
    );
    for odd in [
        "chaos 2.0.0",
        "chaos v2.0",
        "chaos v2.0.0.1",
        "chaos v2.0.0-rc.1",
        "chaos v2.0.0+build",
        "chaos v02.0.0",
        "chaos v2.0.0 ",
        " chaos v2.0.0",
        "Chaos v2.0.0",
        "chaos v-1.0.0",
        "chaos v+1.0.0",
        "chaos v1..0",
        "chaos v",
        "timestamp:1700000000\tfile:SHA256SUMS",
        "chaos v99999999999999999999.0.0",
    ] {
        assert_eq!(release_version(odd), None, "{odd}");
    }
}

#[test]
fn this_build_has_a_version_it_can_compare() {
    assert!(version(env!("CARGO_PKG_VERSION")).is_some());
}

#[test]
fn versions_compare_by_number_not_by_text() {
    assert!(Version(0, 10, 0) > Version(0, 9, 9));
    assert!(Version(1, 0, 0) > Version(0, 99, 99));
}

#[test]
fn package_manager_folders_are_named() {
    for (path, manager) in [
        ("/usr/bin/chaos", "the system package manager"),
        ("/usr/sbin/chaos", "the system package manager"),
        ("/bin/chaos", "the system package manager"),
        ("/opt/homebrew/bin/chaos", "Homebrew"),
        ("/opt/homebrew/Cellar/chaos/2.0.0/bin/chaos", "Homebrew"),
        ("/usr/local/Cellar/chaos/2.0.0/bin/chaos", "Homebrew"),
        (
            "/home/linuxbrew/.linuxbrew/Cellar/chaos/2.0.0/bin/chaos",
            "Homebrew",
        ),
        ("/nix/store/abc-chaos/bin/chaos", "Nix"),
        ("/snap/chaos/12/bin/chaos", "snap"),
    ] {
        assert_eq!(managed_by(Path::new(path)), Some(manager), "{path}");
    }
    for path in [
        "/usr/local/bin/chaos",
        "/home/me/.local/bin/chaos",
        "/opt/chaos/chaos",
        "/usr/binary/chaos",
        "/snapshots/chaos",
    ] {
        assert_eq!(managed_by(Path::new(path)), None, "{path}");
    }
}

#[test]
fn only_https_or_this_machine_is_allowed() {
    for good in [
        "https://github.com/AraneaDev/chaos/releases/latest/download",
        "https://mirror.example/chaos",
        "http://127.0.0.1:8080/r",
        "http://localhost/r",
        "http://[::1]:9/r",
    ] {
        assert!(allowed_url(good).is_ok(), "{good}");
    }
    for bad in [
        "http://github.com/AraneaDev/chaos/releases/latest/download",
        "http://127.0.0.2.example.com/r",
        "ftp://example.com/r",
        "file:///tmp/r",
        "github.com/AraneaDev/chaos",
        "",
    ] {
        assert!(allowed_url(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_redirect_stays_on_its_host_or_goes_to_github_downloads() {
    let github =
        allowed_url("https://github.com/AraneaDev/chaos/releases/latest/download/x").unwrap();
    for good in [
        "https://github.com/AraneaDev/chaos/releases/download/v2.0.0/x",
        "/AraneaDev/chaos/releases/download/v2.0.0/x",
        "https://objects.githubusercontent.com/github-production-release-asset/1?x=y",
        "https://release-assets.githubusercontent.com/github-production-release-asset/1",
    ] {
        assert!(follow(&github, good).is_ok(), "{good}");
    }
    for bad in [
        "http://github.com/AraneaDev/chaos/releases/download/v2.0.0/x",
        "http://objects.githubusercontent.com/x",
        "https://example.com/x",
        "https://githubusercontent.com.example.com/x",
        "https://evilgithubusercontent.com/x",
        "//example.com/x",
        "x",
    ] {
        assert!(follow(&github, bad).is_err(), "{bad}");
    }
    let mirror = allowed_url("https://mirror.example/chaos/SHA256SUMS").unwrap();
    assert!(follow(&mirror, "https://mirror.example/other/SHA256SUMS").is_ok());
    assert!(follow(&mirror, "https://objects.githubusercontent.com/x").is_err());
    let local = allowed_url("http://127.0.0.1:9/r/SHA256SUMS").unwrap();
    assert!(follow(&local, "/files/SHA256SUMS").is_ok());
    assert!(follow(&local, "http://localhost:9/files/SHA256SUMS").is_err());
    assert!(follow(&local, "http://127.0.0.1:10/files/SHA256SUMS").is_err());
}

#[test]
fn a_body_over_its_cap_is_refused() {
    let url = "http://127.0.0.1/x";
    assert_eq!(read_capped(&b"12345"[..], 5, url).unwrap(), b"12345");
    let err = read_capped(&b"123456"[..], 5, url).unwrap_err();
    assert!(err.to_string().contains(url), "{err}");
}
