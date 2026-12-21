//! Releases: which binary belongs to this machine, and whether a download is the one that was
//! signed. Nothing here touches the network or the disk.
//!
//! A release has the four binaries, `SHA256SUMS` (as `sha256sum` writes it) and
//! `SHA256SUMS.minisig`, a minisign signature over the exact bytes of `SHA256SUMS`. A download is
//! accepted when the signature holds for those bytes under the release key, and the checksum the
//! signed listing gives for the asset is the checksum of the downloaded bytes. Both, in that
//! order: the listing is only read once its signature holds.

pub use minisign_verify::PublicKey;
use minisign_verify::Signature;
use sha2::{Digest, Sha256};

/// The public release key, from `release/minisign.pub` at build time (see `build.rs`). `None`
/// when the file did not exist, and then every download is refused.
pub const RELEASE_KEY: Option<&str> = option_env!("CHAOS_RELEASE_KEY");

#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    #[error(
        "this build of Chaos has no release key, so it cannot check a download. The key is the \
         file release/minisign.pub, which has to exist when Chaos is built. Build Chaos again \
         with that file in place."
    )]
    NoKey,
    #[error(
        "the release key is not a minisign public key ({0}). Use the line that `minisign -G` \
         writes to release/minisign.pub."
    )]
    BadKey(String),
    #[error(
        "the signature on SHA256SUMS does not hold ({0}). The download may be damaged or not \
         from the release key, so nothing was installed. Try again, and report it if it \
         persists."
    )]
    Signature(String),
    #[error(
        "SHA256SUMS is not in the form `sha256sum` writes ({0}), so it cannot be trusted. \
         Nothing was installed."
    )]
    Listing(String),
    #[error(
        "SHA256SUMS does not list {asset}, so Chaos has no checksum to hold it against. Nothing \
         was installed. Check that this release has a binary for this machine."
    )]
    NotListed { asset: String },
    #[error(
        "{asset} does not match the checksum in the signed SHA256SUMS. The download is damaged \
         or was changed on the way, so nothing was installed. Try again."
    )]
    Checksum { asset: String },
}

/// The release asset for a platform, given as Rust names it (`std::env::consts::OS` and `ARCH`).
pub fn asset_name(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => Some("chaos-x86_64-linux"),
        ("linux", "aarch64") => Some("chaos-aarch64-linux"),
        ("macos", "aarch64") => Some("chaos-aarch64-macos"),
        ("macos", "x86_64") => Some("chaos-x86_64-macos"),
        _ => None,
    }
}

/// A minisign public key, bare or as the two-line file `minisign -G` writes (an
/// `untrusted comment:` line, then the key).
pub fn parse_key(text: &str) -> Result<PublicKey, ReleaseError> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines
        .next()
        .ok_or_else(|| ReleaseError::BadKey("it is empty".into()))?;
    let key = if first.starts_with("untrusted comment:") {
        lines
            .next()
            .ok_or_else(|| ReleaseError::BadKey("the key line is missing".into()))?
    } else {
        first
    };
    PublicKey::from_base64(key).map_err(|err| ReleaseError::BadKey(err.to_string()))
}

/// The key this build was made with, or `NoKey`.
pub fn release_key() -> Result<PublicKey, ReleaseError> {
    key_from(RELEASE_KEY)
}

pub fn key_from(source: Option<&str>) -> Result<PublicKey, ReleaseError> {
    parse_key(source.ok_or(ReleaseError::NoKey)?)
}

/// The trusted comment of `signature`, once the signature holds over exactly `sums` under `key`.
/// The comment is covered by the signature, so it is as trustworthy as the listing. Nothing here
/// accepts an asset: that is `checked`, which calls this first.
pub fn signed_comment(
    sums: &[u8],
    signature: &[u8],
    key: &PublicKey,
) -> Result<String, ReleaseError> {
    let signature = std::str::from_utf8(signature)
        .map_err(|_| ReleaseError::Signature("it is not text".into()))?;
    let signature =
        Signature::decode(signature).map_err(|err| ReleaseError::Signature(err.to_string()))?;
    key.verify(sums, &signature, false)
        .map_err(|err| ReleaseError::Signature(err.to_string()))?;
    Ok(signature.trusted_comment().to_string())
}

/// Accepts `bytes` as the release asset `asset` only when `signature` holds over exactly
/// `sums` under `key` and `sums` lists `asset` with the SHA-256 of `bytes`.
///
/// Prehashed signatures (what `minisign -S` writes) are accepted and the legacy unhashed
/// form is not. The trusted comment is covered by the signature, and is checked with it.
pub fn checked(
    sums: &[u8],
    signature: &[u8],
    key: &PublicKey,
    asset: &str,
    bytes: &[u8],
) -> Result<(), ReleaseError> {
    signed_comment(sums, signature, key)?;
    let sums =
        std::str::from_utf8(sums).map_err(|_| ReleaseError::Listing("it is not text".into()))?;
    let expected = listed(sums, asset)?;
    // Not constant time, and it need not be: both sides are public, the listing is published
    // and the digest of the download is not a secret an attacker could learn from timing.
    if Sha256::digest(bytes).as_slice() != expected {
        return Err(ReleaseError::Checksum {
            asset: asset.to_string(),
        });
    }
    Ok(())
}

/// The checksum `sums` gives for `asset`. Every line has to be `<64 lowercase hex>  <name>`
/// and no name may repeat, whichever line is asked for: a listing with anything odd in it is
/// refused whole. Uppercase hex is refused as well, because `sha256sum` never writes it.
fn listed(sums: &str, asset: &str) -> Result<[u8; 32], ReleaseError> {
    let body = sums.strip_suffix('\n').unwrap_or(sums);
    let mut found: Option<[u8; 32]> = None;
    let mut seen: Vec<&str> = Vec::new();
    for (index, line) in body.split('\n').enumerate() {
        let number = index + 1;
        let (hex, name) = line
            .split_once("  ")
            .ok_or_else(|| ReleaseError::Listing(format!("line {number} has no two spaces")))?;
        let digest = decode_hex(hex).ok_or_else(|| {
            ReleaseError::Listing(format!("line {number} has no 64 lowercase hex digits"))
        })?;
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(ReleaseError::Listing(format!(
                "line {number} has no usable name"
            )));
        }
        if seen.contains(&name) {
            return Err(ReleaseError::Listing(format!("{name} is listed twice")));
        }
        seen.push(name);
        if name == asset {
            found = Some(digest);
        }
    }
    found.ok_or_else(|| ReleaseError::NotListed {
        asset: asset.to_string(),
    })
}

fn decode_hex(hex: &str) -> Option<[u8; 32]> {
    let hex = hex.as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(hex.chunks(2)) {
        *slot = nibble(pair[0])? << 4 | nibble(pair[1])?;
    }
    Some(out)
}

#[cfg(test)]
mod tests;
