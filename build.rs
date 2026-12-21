//! Reads the public release key into the build when `release/minisign.pub` exists. Without the
//! file the build has no key and refuses every download.

use std::fs;

fn main() {
    // Watch the folder, not the file: a path that does not exist is always dirty, so watching the
    // missing file would rebuild every time. A new file in the folder marks the build dirty.
    println!("cargo:rerun-if-changed=release");
    println!("cargo:rerun-if-changed=build.rs");
    let Ok(text) = fs::read_to_string("release/minisign.pub") else {
        return;
    };
    // `minisign -G` writes a comment line and then the key. The key is the one line that does
    // not start with `untrusted comment:`.
    let key = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("untrusted comment:"));
    if let Some(key) = key {
        println!("cargo:rustc-env=CHAOS_RELEASE_KEY={key}");
    }
}
