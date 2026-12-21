//! `chaos self-update`: replaces this binary with a newer signed release, only when asked.
//!
//! The order is what makes it safe. Nothing goes online until the place of the binary is known to
//! be one Chaos may replace. Then the two small files come first: `SHA256SUMS` and its signature.
//! The signed trusted comment names the version (`chaos vX.Y.Z`), so the binary is only
//! downloaded when that version is newer than this one. The download is accepted by
//! `release::checked` alone, written next to the binary, and renamed over it. A process that
//! still runs the old binary (a `chaos mcp`, say) keeps its open file and goes on working.

use crate::release::{self, PublicKey, ReleaseError};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::IpAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use ureq::http::Uri;
use ureq::tls::{TlsConfig, TlsProvider};

/// Where a release is fetched from without `CHAOS_RELEASE_URL`. GitHub's `latest` skips drafts
/// and pre-releases, and needs no API call.
pub const DEFAULT_RELEASE_URL: &str = "https://github.com/AraneaDev/chaos/releases/latest/download";

/// The largest binary Chaos downloads. A release binary is far smaller.
pub const MAX_ASSET: u64 = 200 * 1024 * 1024;

/// The largest `SHA256SUMS` or signature Chaos reads.
const MAX_SMALL: u64 = 64 * 1024;

/// GitHub sends a download through two redirects.
const MAX_REDIRECTS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u64, pub u64, pub u64);

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

pub struct Request<'a> {
    /// The release key: only what it signed is installed.
    pub key: &'a PublicKey,
    /// The folder of one release: `<base_url>/SHA256SUMS`, `.../SHA256SUMS.minisig`, `.../<asset>`.
    pub base_url: &'a str,
    /// The binary to replace. A link is followed, and its target is what is replaced.
    pub binary: &'a Path,
    /// The release file for this machine, from `release::asset_name`.
    pub asset: &'a str,
    /// The version of the binary that runs, as `X.Y.Z`.
    pub current: &'a str,
    /// Only find out whether there is a newer release; download and change nothing.
    pub check_only: bool,
}

#[derive(Debug)]
pub enum Outcome {
    /// The release is not newer than this binary (it may be older): nothing changed.
    Current { latest: Version },
    /// `check_only`, and the release is newer.
    Available { latest: Version },
    /// The binary at `path` is now the release.
    Replaced {
        from: Version,
        to: Version,
        path: PathBuf,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error(transparent)]
    Release(#[from] ReleaseError),
    #[error("this build calls itself version `{0}`, which is not X.Y.Z, so it cannot compare it")]
    OwnVersion(String),
    #[error(
        "the release address `{url}` {reason}. Use an https address, or http only on this machine \
         (127.0.0.1 or localhost)."
    )]
    Url { url: String, reason: &'static str },
    #[error(
        "{path} belongs to {manager}, so Chaos leaves it alone. Update Chaos with {manager} \
         instead."
    )]
    Managed { path: String, manager: &'static str },
    #[error("cannot find the binary to replace at {path} ({error}). Nothing was changed.")]
    Locate { path: String, error: String },
    #[error(
        "cannot write in {folder} ({error}), so Chaos cannot replace {binary} there. Run the \
         update as a user who can write that folder, or install Chaos in a folder of your own. \
         Nothing was downloaded."
    )]
    Folder {
        folder: String,
        binary: String,
        error: String,
    },
    #[error("cannot fetch {url} ({error}). Nothing was changed.")]
    Fetch { url: String, error: String },
    #[error("{url} answered {status}. Nothing was changed.")]
    Status { url: String, status: String },
    #[error(
        "{url} sent Chaos on to {to}, another server or plain http. Chaos does not follow that, \
         and nothing was changed."
    )]
    Redirect { url: String, to: String },
    #[error("{url} sent Chaos on more than {MAX_REDIRECTS} times. Nothing was changed.")]
    TooManyRedirects { url: String },
    #[error("{url} is larger than {cap} bytes, so Chaos stopped reading it. Nothing was changed.")]
    TooLarge { url: String, cap: u64 },
    #[error(
        "the signed release names itself `{0}`, not `chaos vX.Y.Z`, so Chaos does not install \
         it. Nothing was changed."
    )]
    Comment(String),
    #[error(
        "cannot put the new binary in place at {path} ({error}). The old binary is still there, \
         unchanged."
    )]
    Replace { path: String, error: String },
}

/// Replaces `request.binary` with the release at `request.base_url` when that release is newer
/// and holds under `request.key`, or with `check_only` says whether there is one.
pub fn self_update(request: &Request) -> Result<Outcome, UpdateError> {
    let current =
        version(request.current).ok_or_else(|| UpdateError::OwnVersion(request.current.into()))?;
    let base = request.base_url.trim_end_matches('/');
    let base_uri = allowed_url(base)?;
    let binary = place(request.binary)?;
    // Made before going online, so that a folder Chaos cannot write is found before any
    // download. Removed again on every way out but the rename.
    let mut staged = match request.check_only {
        true => None,
        false => Some(Staged::create(&binary)?),
    };
    let fetcher = Fetcher::new(&base_uri);
    let sums = fetcher.get(&format!("{base}/SHA256SUMS"), MAX_SMALL)?;
    let signature = fetcher.get(&format!("{base}/SHA256SUMS.minisig"), MAX_SMALL)?;
    let comment = release::signed_comment(&sums, &signature, request.key)?;
    let latest = release_version(&comment).ok_or(UpdateError::Comment(comment))?;
    if latest <= current {
        return Ok(Outcome::Current { latest });
    }
    let Some(staged) = staged.take() else {
        return Ok(Outcome::Available { latest });
    };
    let bytes = fetcher.get(&format!("{base}/{}", request.asset), MAX_ASSET)?;
    release::checked(&sums, &signature, request.key, request.asset, &bytes)?;
    staged.install(&bytes)?;
    Ok(Outcome::Replaced {
        from: current,
        to: latest,
        path: binary,
    })
}

/// The version a signed trusted comment names: exactly `chaos vX.Y.Z`, nothing before or after.
pub fn release_version(comment: &str) -> Option<Version> {
    version(comment.strip_prefix("chaos v")?)
}

/// `X.Y.Z`: three numbers without signs, leading zeros or anything after them.
fn version(text: &str) -> Option<Version> {
    let mut parts = text.split('.');
    let mut next = || {
        let part = parts.next()?;
        let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        if !digits || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        part.parse::<u64>().ok()
    };
    let found = Version(next()?, next()?, next()?);
    match parts.next() {
        None => Some(found),
        Some(_) => None,
    }
}

/// The package manager that owns a binary at `path`, by the folder it is in.
pub fn managed_by(path: &Path) -> Option<&'static str> {
    const SYSTEM: &str = "the system package manager";
    const OWNERS: &[(&str, &str)] = &[
        ("/usr/bin", SYSTEM),
        ("/usr/sbin", SYSTEM),
        ("/bin", SYSTEM),
        ("/sbin", SYSTEM),
        ("/usr/local/Cellar", "Homebrew"),
        ("/opt/homebrew", "Homebrew"),
        ("/home/linuxbrew/.linuxbrew", "Homebrew"),
        ("/nix/store", "Nix"),
        ("/snap", "snap"),
    ];
    OWNERS
        .iter()
        .find(|(folder, _)| path.starts_with(folder))
        .map(|(_, manager)| *manager)
}

/// The file to replace: `binary` with every link followed, when neither it nor the file it
/// points to is in a folder a package manager owns.
fn place(binary: &Path) -> Result<PathBuf, UpdateError> {
    let refuse = |path: &Path| match managed_by(path) {
        Some(manager) => Err(UpdateError::Managed {
            path: path.display().to_string(),
            manager,
        }),
        None => Ok(()),
    };
    refuse(binary)?;
    let resolved = fs::canonicalize(binary).map_err(|error| UpdateError::Locate {
        path: binary.display().to_string(),
        error: error.to_string(),
    })?;
    refuse(&resolved)?;
    Ok(resolved)
}

/// `url` parsed, when it is https, or http to this machine.
fn allowed_url(url: &str) -> Result<Uri, UpdateError> {
    let refuse = |reason| UpdateError::Url {
        url: url.to_string(),
        reason,
    };
    let uri: Uri = url.parse().map_err(|_| refuse("is not a web address"))?;
    let host = uri.host().ok_or_else(|| refuse("has no server in it"))?;
    match uri.scheme_str() {
        Some("https") => Ok(uri),
        Some("http") if is_loopback(host) => Ok(uri),
        Some("http") => Err(refuse("is plain http to another machine")),
        _ => Err(refuse("is not https")),
    }
}

fn is_loopback(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost" || bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Where a redirect from `from` to `location` leads, when Chaos may follow it: to the same server
/// (scheme, host and port), or from github.com to GitHub's download hosts over https.
fn follow(from: &Uri, location: &str) -> Result<Uri, UpdateError> {
    let refuse = || UpdateError::Redirect {
        url: shown(from),
        to: location.to_string(),
    };
    let to: Uri = if location.starts_with('/') && !location.starts_with("//") {
        let mut parts = from.clone().into_parts();
        parts.path_and_query = Some(location.parse().map_err(|_| refuse())?);
        Uri::from_parts(parts).map_err(|_| refuse())?
    } else {
        location.parse().map_err(|_| refuse())?
    };
    let to_shown = || UpdateError::Redirect {
        url: shown(from),
        to: shown(&to),
    };
    let (Some(scheme), Some(authority)) = (to.scheme_str(), to.authority()) else {
        return Err(refuse());
    };
    let same_server = Some(scheme) == from.scheme_str() && Some(authority) == from.authority();
    let github_download = from.host() == Some("github.com")
        && scheme == "https"
        && to
            .host()
            .is_some_and(|host| host.ends_with(".githubusercontent.com"));
    if same_server || github_download {
        Ok(to)
    } else {
        Err(to_shown())
    }
}

/// A URL as it may appear in a message: without its query, which for a GitHub download holds a
/// short-lived token.
fn shown(uri: &Uri) -> String {
    format!(
        "{}://{}{}",
        uri.scheme_str().unwrap_or(""),
        uri.authority().map(|a| a.as_str()).unwrap_or(""),
        uri.path()
    )
}

/// At most `cap` bytes from `reader`, or an error naming `url` when there are more.
fn read_capped(reader: impl Read, cap: u64, url: &str) -> Result<Vec<u8>, UpdateError> {
    let mut bytes = Vec::new();
    reader
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| UpdateError::Fetch {
            url: url.to_string(),
            error: error.to_string(),
        })?;
    if bytes.len() as u64 > cap {
        return Err(UpdateError::TooLarge {
            url: url.to_string(),
            cap,
        });
    }
    Ok(bytes)
}

struct Fetcher {
    agent: ureq::Agent,
}

impl Fetcher {
    fn new(base: &Uri) -> Fetcher {
        let local = base.host().is_some_and(is_loopback);
        // Deprecated only because ring has no post-quantum key exchange. The other provider,
        // aws-lc-rs, needs cmake to build, and what is downloaded is checked by its signature.
        #[allow(deprecated)]
        let crypto = Arc::new(rustls::crypto::ring::default_provider());
        let config = ureq::Agent::config_builder()
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::Rustls)
                    .unversioned_rustls_crypto_provider(crypto)
                    .build(),
            )
            // Every redirect is checked here, in `follow`, and not followed by ureq.
            .max_redirects(0)
            .http_status_as_error(false)
            .user_agent(format!("chaos/{}", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_global(Some(Duration::from_secs(15 * 60)));
        // A proxy from the environment is used, except for this machine.
        let config = match local {
            true => config.proxy(None),
            false => config,
        };
        Fetcher {
            agent: config.build().new_agent(),
        }
    }

    /// The body at `url`, at most `cap` bytes, following only the redirects `follow` allows.
    fn get(&self, url: &str, cap: u64) -> Result<Vec<u8>, UpdateError> {
        let mut uri = allowed_url(url)?;
        for _ in 0..=MAX_REDIRECTS {
            let response =
                self.agent
                    .get(uri.clone())
                    .call()
                    .map_err(|error| UpdateError::Fetch {
                        url: url.to_string(),
                        error: error.to_string(),
                    })?;
            let status = response.status();
            if status.is_redirection() {
                let location = response
                    .headers()
                    .get("location")
                    .and_then(|value| value.to_str().ok())
                    .ok_or_else(|| UpdateError::Status {
                        url: url.to_string(),
                        status: format!("{status} without a Location"),
                    })?;
                uri = follow(&uri, location)?;
                continue;
            }
            if status != 200 {
                return Err(UpdateError::Status {
                    url: url.to_string(),
                    status: status.to_string(),
                });
            }
            return read_capped(response.into_body().into_reader(), cap, url);
        }
        Err(UpdateError::TooManyRedirects {
            url: url.to_string(),
        })
    }
}

/// The new binary on its way in: a file next to the old one, removed when dropped unless it was
/// renamed over the old one.
struct Staged {
    path: PathBuf,
    target: PathBuf,
    file: Option<File>,
}

impl Staged {
    fn create(target: &Path) -> Result<Staged, UpdateError> {
        let folder = target.parent().unwrap_or(Path::new("/"));
        let name = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "chaos".into());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let path = folder.join(format!(".{name}.update-{}-{nanos}", std::process::id()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| UpdateError::Folder {
                folder: folder.display().to_string(),
                binary: target.display().to_string(),
                error: error.to_string(),
            })?;
        Ok(Staged {
            path,
            target: target.to_path_buf(),
            file: Some(file),
        })
    }

    /// Writes `bytes`, makes the file executable, flushes it to disk, reads it back to check it,
    /// and renames it over the target.
    fn install(mut self, bytes: &[u8]) -> Result<(), UpdateError> {
        let shown = self.target.display().to_string();
        let fail = |error: std::io::Error| UpdateError::Replace {
            path: shown.clone(),
            error: error.to_string(),
        };
        let mut file = self
            .file
            .take()
            .ok_or_else(|| fail(std::io::Error::other("the new file was already used")))?;
        file.write_all(bytes).map_err(fail)?;
        file.set_permissions(fs::Permissions::from_mode(0o755))
            .map_err(fail)?;
        file.sync_all().map_err(fail)?;
        drop(file);
        if fs::read(&self.path).map_err(fail)? != bytes {
            return Err(fail(std::io::Error::other(
                "the file written does not read back the same",
            )));
        }
        fs::rename(&self.path, &self.target).map_err(fail)?;
        // The rename is done: there is nothing left to remove.
        self.path = PathBuf::new();
        // So that the rename itself survives a crash. The new binary is in place either way.
        if let Some(folder) = self.target.parent()
            && let Ok(folder) = File::open(folder)
        {
            let _ = folder.sync_all();
        }
        Ok(())
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests;
