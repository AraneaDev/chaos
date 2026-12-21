use super::*;

const SUMS: &[u8] = include_bytes!("../../tests/fixtures/release/SHA256SUMS");
const SIG: &str = include_str!("../../tests/fixtures/release/SHA256SUMS.minisig");
const ASSET: &[u8] = include_bytes!("../../tests/fixtures/release/chaos-x86_64-linux");
const KEY: &str = include_str!("../../tests/fixtures/release/test.pub");
const OTHER_KEY: &str = include_str!("../../tests/fixtures/release/other.pub");
const OTHER_SIG: &str = include_str!("../../tests/fixtures/release/other.minisig");
const NAME: &str = "chaos-x86_64-linux";

fn key() -> PublicKey {
    parse_key(KEY).unwrap()
}

fn good() -> Result<(), ReleaseError> {
    checked(SUMS, SIG.as_bytes(), &key(), NAME, ASSET)
}

#[test]
fn a_good_asset_passes() {
    good().unwrap();
}

#[test]
fn a_changed_byte_fails_as_checksum() {
    let mut bytes = ASSET.to_vec();
    bytes[0] ^= 1;
    let err = checked(SUMS, SIG.as_bytes(), &key(), NAME, &bytes).unwrap_err();
    assert!(matches!(err, ReleaseError::Checksum { .. }), "{err}");
}

#[test]
fn an_extra_or_missing_byte_fails_as_checksum() {
    let mut longer = ASSET.to_vec();
    longer.push(0);
    for bytes in [&longer[..], &ASSET[..ASSET.len() - 1], &[][..]] {
        let err = checked(SUMS, SIG.as_bytes(), &key(), NAME, bytes).unwrap_err();
        assert!(matches!(err, ReleaseError::Checksum { .. }), "{err}");
    }
}

#[test]
fn a_changed_listing_fails_as_signature() {
    let mut sums = SUMS.to_vec();
    sums[0] = if sums[0] == b'0' { b'1' } else { b'0' };
    let err = checked(&sums, SIG.as_bytes(), &key(), NAME, ASSET).unwrap_err();
    assert!(matches!(err, ReleaseError::Signature(_)), "{err}");
}

#[test]
fn a_listing_with_one_more_line_fails_as_signature() {
    let mut sums = SUMS.to_vec();
    sums.extend_from_slice(&[b'a'; 64]);
    sums.extend_from_slice(b"  chaos-evil\n");
    let err = checked(&sums, SIG.as_bytes(), &key(), "chaos-evil", ASSET).unwrap_err();
    assert!(matches!(err, ReleaseError::Signature(_)), "{err}");
}

#[test]
fn a_signature_by_another_key_fails() {
    let err = checked(SUMS, OTHER_SIG.as_bytes(), &key(), NAME, ASSET).unwrap_err();
    assert!(matches!(err, ReleaseError::Signature(_)), "{err}");
    let other = parse_key(OTHER_KEY).unwrap();
    let err = checked(SUMS, SIG.as_bytes(), &other, NAME, ASSET).unwrap_err();
    assert!(matches!(err, ReleaseError::Signature(_)), "{err}");
    // The other key does accept its own signature, so the failures above are about the key.
    checked(SUMS, OTHER_SIG.as_bytes(), &other, NAME, ASSET).unwrap();
}

#[test]
fn a_changed_trusted_comment_fails() {
    let edited = SIG.replace(
        "trusted comment: chaos test fixture",
        "trusted comment: chaos 9.9",
    );
    assert_ne!(edited, SIG);
    let err = checked(SUMS, edited.as_bytes(), &key(), NAME, ASSET).unwrap_err();
    assert!(matches!(err, ReleaseError::Signature(_)), "{err}");
}

#[test]
fn a_signature_that_is_not_one_fails() {
    for junk in [&b""[..], b"hello", &[0xff, 0xfe, 0x00][..]] {
        let err = checked(SUMS, junk, &key(), NAME, ASSET).unwrap_err();
        assert!(matches!(err, ReleaseError::Signature(_)), "{err}");
    }
}

#[test]
fn an_asset_that_is_not_listed_fails() {
    let err = checked(SUMS, SIG.as_bytes(), &key(), "chaos-aarch64-macos", ASSET).unwrap_err();
    assert!(matches!(err, ReleaseError::NotListed { .. }), "{err}");
    assert!(err.to_string().contains("chaos-aarch64-macos"));
}

#[test]
fn another_listed_assets_hash_does_not_pass() {
    let err = checked(SUMS, SIG.as_bytes(), &key(), "chaos-aarch64-linux", ASSET).unwrap_err();
    assert!(matches!(err, ReleaseError::Checksum { .. }), "{err}");
}

#[test]
fn without_a_release_key_everything_is_refused_and_the_file_is_named() {
    let err = key_from(None).unwrap_err();
    assert!(matches!(err, ReleaseError::NoKey));
    assert!(err.to_string().contains("release/minisign.pub"), "{err}");
}

#[test]
fn a_release_key_is_read_bare_or_as_the_file_minisign_writes() {
    let bare = KEY.lines().nth(1).unwrap();
    for text in [KEY, bare, &format!("{bare}\n"), &format!("  {bare}  \n")] {
        let key = key_from(Some(text)).unwrap();
        checked(SUMS, SIG.as_bytes(), &key, NAME, ASSET).unwrap();
    }
}

#[test]
fn a_key_that_is_not_one_is_named_as_such() {
    for text in ["", "untrusted comment: only\n", "not base64 !!", "RWQ="] {
        let err = parse_key(text).unwrap_err();
        assert!(matches!(err, ReleaseError::BadKey(_)), "{text:?}: {err}");
    }
}

#[test]
fn platforms_have_an_asset_and_others_do_not() {
    assert_eq!(asset_name("linux", "x86_64"), Some("chaos-x86_64-linux"));
    assert_eq!(asset_name("linux", "aarch64"), Some("chaos-aarch64-linux"));
    assert_eq!(asset_name("macos", "aarch64"), Some("chaos-aarch64-macos"));
    assert_eq!(asset_name("macos", "x86_64"), Some("chaos-x86_64-macos"));
    for (os, arch) in [
        ("windows", "x86_64"),
        ("linux", "riscv64"),
        ("freebsd", "x86_64"),
        ("", ""),
        ("Linux", "x86_64"),
    ] {
        assert_eq!(asset_name(os, arch), None, "{os} {arch}");
    }
}

fn line(hex: &str, name: &str) -> String {
    format!("{hex}  {name}\n")
}

const H1: &str = "72b8308ac3539fdd5a319b256d557d8a48ac56372eb7a4952840536534f967cd";
const H2: &str = "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881";

#[test]
fn the_listing_is_read_as_sha256sum_writes_it() {
    let text = line(H1, "a") + &line(H2, "b");
    assert_eq!(listed(&text, "b").unwrap()[0], 0x2d);
    assert_eq!(listed(&text, "a").unwrap()[0], 0x72);
    // The last line may lack its newline.
    assert!(listed(text.trim_end(), "b").is_ok());
}

#[test]
fn a_duplicate_name_is_refused_even_with_the_same_hash() {
    for text in [
        line(H1, "a") + &line(H2, "a"),
        line(H1, "a") + &line(H1, "a"),
    ] {
        let err = listed(&text, "a").unwrap_err();
        assert!(matches!(err, ReleaseError::Listing(_)), "{err}");
        assert!(err.to_string().contains("twice"), "{err}");
    }
}

#[test]
fn a_malformed_line_is_refused() {
    let bad = [
        format!("{H1} a\n"),                   // one space
        format!("{H1} *a\n"),                  // binary mode marker
        format!("{}  a\n", &H1[..63]),         // short
        format!("{H1}0  a\n"),                 // long
        format!("{}  a\n", H1.to_uppercase()), // uppercase hex
        format!("{}g  a\n", &H1[..63]),        // not hex
        format!("{H1}  \n"),                   // no name
        format!("{H1}  a\r\n"),                // carriage return
        format!("{H1}  a\n\n"),                // blank line
        "just words\n".to_string(),
        String::new(),
    ];
    for text in bad {
        let err = listed(&text, "a").unwrap_err();
        assert!(matches!(err, ReleaseError::Listing(_)), "{text:?}: {err}");
    }
}

#[test]
fn a_bad_line_anywhere_spoils_the_listing_even_for_a_good_name() {
    let text = line(H1, "a") + "oops\n";
    assert!(matches!(
        listed(&text, "a").unwrap_err(),
        ReleaseError::Listing(_)
    ));
}

#[test]
fn errors_read_as_sentences_without_em_dashes() {
    let errors = [
        ReleaseError::NoKey,
        ReleaseError::BadKey("x".into()),
        ReleaseError::Signature("x".into()),
        ReleaseError::Listing("x".into()),
        ReleaseError::NotListed { asset: "a".into() },
        ReleaseError::Checksum { asset: "a".into() },
    ];
    for err in errors {
        let text = err.to_string();
        assert!(!text.contains('\u{2014}'), "{text}");
        assert!(text.ends_with('.'), "{text}");
    }
}

#[test]
fn the_trusted_comment_comes_back_only_when_the_signature_holds() {
    assert_eq!(
        signed_comment(SUMS, SIG.as_bytes(), &key()).unwrap(),
        "chaos test fixture"
    );
    let mut sums = SUMS.to_vec();
    sums[0] ^= 1;
    let err = signed_comment(&sums, SIG.as_bytes(), &key()).unwrap_err();
    assert!(matches!(err, ReleaseError::Signature(_)), "{err}");
    let err = signed_comment(SUMS, OTHER_SIG.as_bytes(), &key()).unwrap_err();
    assert!(matches!(err, ReleaseError::Signature(_)), "{err}");
}
