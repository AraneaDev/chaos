//! Which program runs the tests of a PHP project: PHPUnit, its version, its config, the folder it
//! runs in and the PHP that runs it.
//!
//! PHPUnit comes from the project's `vendor`. PHP never does: a project must not decide which
//! program Chaos starts.

use crate::config::{Settings, load_user_php};
use crate::project::{Project, SetupError, ask, php_supported};
use crate::sandbox::Rules;
use crate::typescript::runner::{can_run, folders_around, read_json, stays_outside, without_dots};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// How the tests of the project run. The paths are those of the original project, and
/// `Sandbox::path_of` gives the ones in the copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runner {
    /// PHP itself, not a version manager that stands in front of it.
    pub php: PathBuf,
    pub php_version: (u32, u32),
    /// The script `phpunit` in the installed package, which does not depend on `vendor/bin`.
    pub phpunit: PathBuf,
    pub phpunit_version: (u32, u32, u32),
    /// `None` when there is none, and PHPUnit uses its defaults.
    pub config: Option<PathBuf>,
    /// Where the tests run from. PHPUnit can be installed in a folder above it.
    pub root: PathBuf,
    /// What this PHP has said about itself, for the fingerprint.
    pub(crate) said: Php,
}

/// What PHPUnit remembers of its last run. It writes this in the project, and nothing of the
/// project is in it. The runs of Chaos do not use it.
pub(crate) struct Remembered {
    pub files: Vec<PathBuf>,
    /// These can hold something of the project as well.
    pub folders: Vec<PathBuf>,
}

impl Runner {
    /// Whether this PHP loads an extension, by the name that it has there.
    pub(crate) fn has_extension(&self, name: &str) -> bool {
        self.said.extensions.contains_key(name)
    }

    /// The files that PHP runs before and after every other one by its settings, those that exist.
    pub(crate) fn around(&self) -> Vec<PathBuf> {
        let find = |file: &String| {
            let folders = std::env::split_paths(&self.said.include_path);
            let mut places = folders.map(|folder| self.root.join(folder).join(file));
            places.find(|place| place.is_file())
        };
        self.said.around.iter().filter_map(find).collect()
    }

    /// Where PHPUnit 12 and 13 keep it: by their default names, and in the `cacheDirectory` of the
    /// config. The paths are real ones.
    pub(crate) fn remembered(&self) -> Remembered {
        let base = self.config.as_deref().and_then(Path::parent);
        let base = base.unwrap_or(&self.root);
        let base = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
        let config = self.config.as_ref().and_then(|file| fs::read(file).ok());
        let set = config.and_then(|text| cache_directory(&String::from_utf8_lossy(&text)));
        let set = set.map(|folder| without_dots(&base.join(folder)));
        let set = set.map(|folder| folder.canonicalize().unwrap_or(folder));
        let folders: Vec<PathBuf> = [Some(base.join(".phpunit.cache")), set]
            .into_iter()
            .flatten()
            .collect();
        let names = ["test-results", "test-run-history", "code-coverage"];
        let inside = |folder: &PathBuf| names.map(|name| folder.join(name));
        let mut files: Vec<PathBuf> = folders.iter().flat_map(inside).collect();
        files.push(base.join(".phpunit.result.cache"));
        if self.config.is_none() {
            // Without a config it is beside the script that was started.
            let script = self
                .phpunit
                .parent()
                .and_then(|folder| folder.canonicalize().ok());
            files.extend(script.map(|folder| folder.join(".phpunit.result.cache")));
            files.push(base.join("vendor/bin/.phpunit.result.cache"));
        }
        Remembered { files, folders }
    }
}

/// The attribute `cacheDirectory` of the `<phpunit>` of a config.
fn cache_directory(config: &str) -> Option<String> {
    let mut text = String::new();
    let mut rest = config;
    while let Some((before, comment)) = rest.split_once("<!--") {
        text.push_str(before);
        rest = comment.split_once("-->").map_or("", |(_, after)| after);
    }
    text.push_str(rest);
    let (_, mut attributes) = text.split_once("<phpunit")?;
    loop {
        let (name, after) = attributes.split_once('=')?;
        if name.contains('>') {
            return None;
        }
        let after = after.trim_start();
        let quote = after
            .chars()
            .next()
            .filter(|sign| matches!(sign, '"' | '\''))?;
        let (value, after) = after[1..].split_once(quote)?;
        if name.trim() == "cacheDirectory" {
            return Some(value.replace("&amp;", "&")).filter(|value| !value.is_empty());
        }
        attributes = after;
    }
}

/// In the order in which PHPUnit looks for them itself.
const CONFIGS: [&str; 3] = ["phpunit.xml", "phpunit.dist.xml", "phpunit.xml.dist"];

const JSON_CAP: u64 = 64 * 1024 * 1024;

/// Where PHP can come from, replaceable in tests.
#[derive(Debug, Clone, Default)]
struct PhpSource {
    /// As in the environment variable `PATH`.
    path: Option<OsString>,
    /// From the user's own settings file.
    configured: Option<PathBuf>,
}

/// Finds the PHPUnit of the project and the PHP for it. Starts PHP outside the project, and reads
/// the rest from files.
pub fn find_runner(project: &Project, settings: &Settings) -> Result<Runner, SetupError> {
    let source = PhpSource {
        path: std::env::var_os("PATH"),
        configured: load_user_php()?,
    };
    find_runner_with(project, settings, &source, Duration::from_secs(20))
}

fn find_runner_with(
    project: &Project,
    settings: &Settings,
    source: &PhpSource,
    timeout: Duration,
) -> Result<Runner, SetupError> {
    let set = set_config(project, settings)?;
    let place = place(project, set.is_some())?;
    let config = set.or_else(|| config_in(&place.root));
    check_copied(project, settings, &place, config.as_deref())?;
    let (text, phpunit_version) = phpunit_version(&place)?;
    let inside = folders_around(&project.copy_root, &[".git", "composer.json"]);
    let php = find_php(&inside, source, timeout)?;
    // The one supported PHPUnit that does not run on every supported PHP.
    if phpunit_version.0 == 13 && php.version < (8, 4) {
        return Err(SetupError::PhpTooOldForPhpunit {
            folder: place.installed_in,
            phpunit: text,
            php: php.program,
            found: php.version_text,
        });
    }
    Ok(Runner {
        said: php.clone(),
        php: php.program,
        php_version: php.version,
        phpunit: script_in(&place.vendor),
        phpunit_version,
        config,
        root: place.root,
    })
}

/// The config file that `runner_config` names.
fn set_config(project: &Project, settings: &Settings) -> Result<Option<PathBuf>, SetupError> {
    let Some(set) = &settings.runner_config else {
        return Ok(None);
    };
    let config = without_dots(&project.root.join(set));
    if config.starts_with(&project.copy_root) && config.is_file() {
        return Ok(Some(config));
    }
    Err(SetupError::InvalidValue {
        file: project.root.join("chaos.toml"),
        key: "runner_config",
        allowed: format!(
            "a file inside {} (got `{}`)",
            project.copy_root.display(),
            set.display()
        ),
    })
}

/// An error when `exclude` keeps something out of the copy that the tests cannot start without.
fn check_copied(
    project: &Project,
    settings: &Settings,
    place: &Place,
    config: Option<&Path>,
) -> Result<(), SetupError> {
    let rules = Rules::new(&settings.exclude);
    let top = &project.copy_root;
    let is_left_out = |path: &Path| {
        let real = path.canonicalize().unwrap_or_default();
        let mut inside = [path, &real]
            .into_iter()
            .filter_map(|p| p.strip_prefix(top).ok());
        inside.any(|rel| rules.excludes_path(top, rel))
    };
    let script = script_in(&place.vendor);
    // What `vendor/autoload.php` loads.
    let composer = place.vendor.join("composer");
    let needed = [Some(script.as_path()), Some(&composer), config];
    match needed.into_iter().flatten().find(|path| is_left_out(path)) {
        None => Ok(()),
        Some(path) => Err(SetupError::Excluded {
            path: path.to_path_buf(),
            settings: project.root.join("chaos.toml"),
            exclude: settings.exclude.join(", "),
        }),
    }
}

fn config_in(folder: &Path) -> Option<PathBuf> {
    let mut files = CONFIGS.iter().map(|name| folder.join(name));
    files.find(|file| file.is_file())
}

fn script_in(vendor: &Path) -> PathBuf {
    vendor.join("phpunit/phpunit/phpunit")
}

/// Where the tests run from, and where PHPUnit is.
struct Place {
    root: PathBuf,
    /// The folder with the `composer.json` that PHPUnit was installed for.
    installed_in: PathBuf,
    vendor: PathBuf,
}

/// The nearest folder with a `composer.json` that has PHPUnit, or that has a config for it while
/// PHPUnit is in a folder above. A package without either is tested from the folder above that
/// has PHPUnit. `is_set` when the settings of the nearest one name the config.
fn place(project: &Project, is_set: bool) -> Result<Place, SetupError> {
    let start = project.file.parent().unwrap_or(&project.file);
    let folders = start.ancestors();
    let mut nearest = None;
    let mut root = None;
    for folder in folders.take_while(|folder| folder.starts_with(&project.copy_root)) {
        let Some(json) = composer_json(folder)? else {
            continue;
        };
        nearest.get_or_insert(folder);
        let vendor = vendor_of(folder, &json);
        if script_in(&vendor).is_file() {
            check_vendor(project, folder, &vendor)?;
            return Ok(Place {
                root: root.unwrap_or(folder).to_path_buf(),
                installed_in: folder.to_path_buf(),
                vendor,
            });
        }
        if config_in(folder).is_some() || (is_set && folder == project.root) {
            root.get_or_insert(folder);
        }
    }
    let top = project.copy_root.clone();
    Err(match nearest {
        Some(folder) => SetupError::NoPhpunit {
            folder: folder.to_path_buf(),
            top,
        },
        None => SetupError::NoComposerJson {
            folder: start.to_path_buf(),
            top,
        },
    })
}

fn composer_json(folder: &Path) -> Result<Option<Value>, SetupError> {
    read_json(folder.join("composer.json"), JSON_CAP)
}

/// `vendor`, unless `config.vendor-dir` in the `composer.json` names another folder.
fn vendor_of(folder: &Path, json: &Value) -> PathBuf {
    let set = json["config"]["vendor-dir"].as_str();
    let name = set.filter(|name| !name.is_empty()).unwrap_or("vendor");
    without_dots(&folder.join(name))
}

/// Composer writes down where the project is as seen from the real place of `vendor`. In the
/// copy that only holds when both are in it.
fn check_vendor(project: &Project, folder: &Path, vendor: &Path) -> Result<(), SetupError> {
    let real = vendor
        .canonicalize()
        .map_err(|source| SetupError::ReadFile {
            file: vendor.to_path_buf(),
            source,
        })?;
    if vendor.starts_with(&project.copy_root) && real.starts_with(&project.copy_root) {
        return Ok(());
    }
    Err(SetupError::VendorOutside {
        folder: folder.to_path_buf(),
        vendor: vendor.to_path_buf(),
        real,
        top: project.copy_root.clone(),
    })
}

/// Whether a folder from the file up to `top` has PHPUnit. A `composer.json` that cannot be read
/// counts, so that `find_runner` tells about it.
pub(crate) fn has_phpunit(file: &Path, top: &Path) -> bool {
    let folders = file.ancestors().skip(1);
    let mut folders = folders.take_while(|folder| folder.starts_with(top));
    folders.any(|folder| match composer_json(folder) {
        Ok(json) => json.is_some_and(|json| script_in(&vendor_of(folder, &json)).is_file()),
        Err(_) => true,
    })
}

/// The nearest folder above `top` with a `composer.json` and PHPUnit. Nothing outside `boundary`
/// is read, so there only the usual place of `vendor` counts.
pub(crate) fn phpunit_above(top: &Path, boundary: Option<&PathBuf>) -> Option<PathBuf> {
    let mut folders = top.ancestors().skip(1);
    let found = folders.find(|folder| {
        let vendor = if boundary.is_some_and(|boundary| folder.starts_with(boundary)) {
            let json = composer_json(folder).ok().flatten();
            json.map(|json| vendor_of(folder, &json))
        } else {
            let is_project = folder.join("composer.json").is_file();
            is_project.then(|| folder.join("vendor"))
        };
        vendor.is_some_and(|vendor| script_in(&vendor).is_file())
    });
    found.map(Path::to_path_buf)
}

/// The installed version as Composer wrote it down, and its numbers. Refuses the runners that are
/// built on PHPUnit too, since PHPUnit alone would pass over their tests.
fn phpunit_version(place: &Place) -> Result<(String, (u32, u32, u32)), SetupError> {
    let file = place.vendor.join("composer/installed.json");
    let json = read_json(file, JSON_CAP)?.unwrap_or(Value::Null);
    // The first Composer wrote the list alone.
    let packages = json["packages"].as_array().or(json.as_array());
    let version_of = |name: &str| {
        let mut packages = packages.into_iter().flatten();
        let package = packages.find(|package| package["name"] == name)?;
        Some(package["version"].as_str().unwrap_or("").to_string())
    };
    let folder = place.installed_in.clone();
    for (package, name) in [
        ("pestphp/pest", "Pest"),
        ("codeception/codeception", "Codeception"),
    ] {
        if version_of(package).is_some() {
            return Err(SetupError::OtherPhpRunner {
                folder,
                name,
                package,
            });
        }
    }
    let text = version_of("phpunit/phpunit").filter(|text| !text.is_empty());
    let text = text.unwrap_or_else(|| "without a version".to_string());
    match numbers(&text) {
        Some((major @ 12..=13, minor, patch)) => Ok((text, (major, minor, patch.unwrap_or(0)))),
        _ => Err(SetupError::UnsupportedPhpunit {
            folder,
            found: text,
        }),
    }
}

/// `12.5.51`, `v12.5.51` and `13.0.0-RC1`. The branches `12.5.x-dev` and `12.x-dev` have fewer
/// numbers, and then the second is 0.
fn numbers(text: &str) -> Option<(u32, u32, Option<u32>)> {
    let mut parts = text.strip_prefix('v').unwrap_or(text).splitn(3, '.');
    let mut number = || -> Option<u32> {
        let part = parts.next()?;
        let end = part.find(|c: char| !c.is_ascii_digit());
        part[..end.unwrap_or(part.len())].parse().ok()
    };
    Some((number()?, number().unwrap_or(0), number()))
}

/// The PHP of the user's own settings file, else the first on the path that the project has no
/// say in.
fn find_php(project: &[PathBuf], source: &PhpSource, timeout: Duration) -> Result<Php, SetupError> {
    let program = match &source.configured {
        Some(php) => php.clone(),
        None => php_on_path(source.path.as_deref(), project).ok_or(SetupError::NoPhp)?,
    };
    let php = ask_php(&program, timeout)?;
    // As for Node: a version manager chooses a PHP by the folder it is started in, so the PHP
    // behind it is used. But something in front of PHP can also tell it where its settings are.
    // When it does not load the same without that, it stays in front.
    let is_itself = php.binary.canonicalize().ok() == program.canonicalize().ok();
    if is_itself {
        return Ok(Php {
            program: php.binary.clone(),
            ..php
        });
    }
    match ask_php(&php.binary, timeout) {
        Ok(behind) if behind.loads_the_same(&php) => Ok(behind),
        _ => Ok(php),
    }
}

/// The first `php` on the path that can run, in a folder that is not the `vendor/bin` of some
/// project and with a way to it that never enters one of `project`.
pub(crate) fn php_on_path(path: Option<&OsStr>, project: &[PathBuf]) -> Option<PathBuf> {
    let is_of_packages = |folder: &Path| {
        let real = folder.canonicalize().unwrap_or_default();
        folder.ends_with("vendor/bin") || real.ends_with("vendor/bin")
    };
    std::env::split_paths(path.unwrap_or_default())
        .filter(|folder| folder.is_absolute() && !is_of_packages(folder))
        .map(|folder| folder.join("php"))
        .find(|php| can_run(php) && stays_outside(php, project))
}

/// What a PHP says about itself, with the user's own `php.ini`, as their tests have it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Php {
    /// As it was started.
    pub program: PathBuf,
    /// Where PHP says that it is.
    binary: PathBuf,
    pub version: (u32, u32),
    /// As in `8.3.6`, or with more behind it.
    pub version_text: String,
    /// The `php.ini` and the files that PHP read after it.
    pub ini_files: Vec<PathBuf>,
    /// Each loaded extension with its version.
    pub extensions: BTreeMap<String, String>,
    /// Stands for the values of all settings, wherever they were set.
    pub settings: String,
    /// `auto_prepend_file` and `auto_append_file`, as they are set.
    around: Vec<String>,
    include_path: String,
}

impl Php {
    fn loads_the_same(&self, other: &Php) -> bool {
        self.version_text == other.version_text
            && self.ini_files == other.ini_files
            && self.extensions == other.extensions
            && self.settings == other.settings
    }
}

/// Before the answer, since an extension can print something when PHP starts.
const MARK: &str = "chaos-php";

/// The version comes first and in words that every PHP knows, so that an old one can still be
/// named in the refusal.
const QUESTION: &str = "\
echo \"\\nchaos-php\\n\", PHP_VERSION, \"\\n\";
$extensions = array();
foreach (array_merge(get_loaded_extensions(), get_loaded_extensions(true)) as $name) {
    $extensions[$name] = (string) phpversion($name);
}
echo json_encode(array(
    'binary' => PHP_BINARY,
    'ini' => (string) php_ini_loaded_file(),
    'more' => (string) php_ini_scanned_files(),
    'extensions' => $extensions,
    'settings' => md5(serialize(ini_get_all(null, false))),
    'around' => array((string) ini_get('auto_prepend_file'), (string) ini_get('auto_append_file')),
    'include' => (string) get_include_path(),
)), \"\\n\";
";

/// Asks PHP for all of it in one process, without settings of our own, which would hide the ones
/// it has. With `-r` no file runs that `auto_prepend_file` names.
pub(crate) fn ask_php(program: &Path, timeout: Duration) -> Result<Php, SetupError> {
    let mut command = Command::new(program);
    command.args(["-r", QUESTION]);
    let answer = ask(&mut command, program, timeout)?;
    let failed = |detail: &str| SetupError::InterpreterFailed {
        program: program.to_path_buf(),
        detail: detail.trim().to_string(),
    };
    let unexpected = || failed(&format!("unexpected answer: {}", answer.stdout.trim()));
    let mut lines = answer.stdout.lines().skip_while(|line| *line != MARK);
    lines.next();
    let version_text = lines.next().unwrap_or("").to_string();
    if let Some((major, minor, _)) = numbers(&version_text)
        && !php_supported((major, minor))
    {
        return Err(SetupError::UnsupportedPhp {
            php: program.to_path_buf(),
            found: version_text,
        });
    }
    if !answer.status.success() {
        return Err(failed(&answer.stderr));
    }
    let (major, minor, _) = numbers(&version_text).ok_or_else(unexpected)?;
    let json = lines.next().unwrap_or("");
    let json: Value = serde_json::from_str(json).map_err(|_| unexpected())?;
    let text = |key: &str| json[key].as_str().unwrap_or("");
    let binary = PathBuf::from(text("binary"));
    if !binary.is_absolute() || !can_run(&binary) {
        return Err(failed(&format!(
            "it says that it is `{}`, which is no program on this machine",
            binary.display()
        )));
    }
    let more = text("more").split(',').map(str::trim);
    let ini_files = std::iter::once(text("ini")).chain(more);
    let extensions = json["extensions"].as_object().into_iter().flatten();
    Ok(Php {
        program: program.to_path_buf(),
        binary,
        version: (major, minor),
        version_text,
        ini_files: ini_files
            .filter(|file| !file.is_empty())
            .map(PathBuf::from)
            .collect(),
        extensions: extensions
            .map(|(name, version)| (name.clone(), version.as_str().unwrap_or("").to_string()))
            .collect(),
        settings: text("settings").to_string(),
        around: (json["around"].as_array().into_iter().flatten())
            .filter_map(|file| file.as_str().filter(|file| !file.is_empty()))
            .map(String::from)
            .collect(),
        include_path: text("include").to_string(),
    })
}

#[cfg(test)]
mod tests;
