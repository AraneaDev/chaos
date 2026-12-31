//! What a session knows of the tests from earlier runs: which ones need others, and how long they
//! take. A run of chosen tests can be wrong without the first, and too short without the second.

use super::{Job, JobEnd};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Which tests need others: those of `#[Depends]` and the attributes like it.
///
/// A test is `App\PriceTest::testTotal`, and `App\PriceTest::class` stands for all tests of a class.
#[derive(Debug, Default)]
pub(super) struct Dependencies<'a> {
    needs: BTreeMap<&'a str, &'a [String]>,
    classes: BTreeMap<&'a str, Vec<&'a str>>,
}

impl<'a> Dependencies<'a> {
    pub fn of(methods: impl Iterator<Item = (&'a str, &'a [String])>) -> Dependencies<'a> {
        let mut all = Dependencies::default();
        for (method, needs) in methods {
            if all.needs.insert(method, needs).is_none() {
                all.classes
                    .entry(class_of(method))
                    .or_default()
                    .push(method);
            }
        }
        all
    }

    /// These methods and all that they need, directly or not. A method needs what it names, so one
    /// that never ran is in here too.
    pub fn with(&self, methods: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
        let mut found = BTreeSet::new();
        let mut open: Vec<&str> = methods.into_iter().collect();
        while let Some(method) = open.pop() {
            if let Some(class) = method.strip_suffix("::class")
                && let Some(all) = self.classes.get(class)
            {
                open.extend(all);
            } else if found.insert(method) {
                let needs = self.needs.get(method).copied().unwrap_or_default();
                open.extend(needs.iter().map(String::as_str));
            }
        }
        found
    }
}

pub(super) fn class_of(method: &str) -> &str {
    method.rsplit_once("::").map_or("", |(class, _)| class)
}

#[derive(Debug, Clone, Default)]
struct Method {
    file: PathBuf,
    depends: Vec<String>,
    /// With all its data sets.
    millis: u64,
    /// It never ran, because a test that it needs has not passed.
    blocked: bool,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Known {
    methods: BTreeMap<String, Method>,
    /// How long a class takes beside its tests.
    classes: BTreeMap<String, u64>,
    /// The time of the tests in a file that have no name to choose them by.
    unnamed: BTreeMap<PathBuf, u64>,
    startup: u64,
}

/// What PHPUnit gets, with everything that the chosen tests need.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Chosen {
    /// In the order in which PHPUnit gets them. Empty for those of the config.
    pub files: Vec<PathBuf>,
    pub methods: Option<Vec<String>>,
}

impl Known {
    /// Takes over what a run without a mutant has told.
    pub fn learn(&mut self, end: &JobEnd) {
        let mut methods: BTreeMap<&str, Method> = BTreeMap::new();
        let mut unnamed: BTreeMap<&Path, u64> = BTreeMap::new();
        for test in &end.tests {
            let Some(name) = &test.method else {
                *unnamed.entry(&test.file).or_default() += test.millis;
                continue;
            };
            let method = methods.entry(name).or_default();
            method.file.clone_from(&test.file);
            method.depends.clone_from(&test.depends);
            method.millis += test.millis;
            method.blocked |= test.blocked;
            let class = self.classes.entry(class_of(name).to_string());
            let millis = class.or_default();
            *millis = test.class_millis.max(*millis);
        }
        for (name, mut method) in methods {
            let before = self.methods.get(name).map_or(0, |before| before.millis);
            method.millis = method.millis.max(before);
            self.methods.insert(name.to_string(), method);
        }
        for (file, millis) in unnamed {
            let before = self.unnamed.entry(file.to_path_buf()).or_default();
            *before = millis.max(*before);
        }
        self.startup = self.startup.max(end.startup_millis);
    }

    fn dependencies(&self) -> Dependencies<'_> {
        let methods = self.methods.iter();
        Dependencies::of(methods.map(|(name, method)| (name.as_str(), method.depends.as_slice())))
    }

    /// The tests of `job`, whose files are whole paths in the original project, with everything
    /// that they need. Fails when that is not known.
    pub fn choose(&self, job: &Job) -> Result<Chosen, String> {
        if job.methods.is_none() && job.files.is_empty() {
            return Ok(Chosen::default());
        }
        let all = self.dependencies();
        let mut needed: BTreeSet<&str> = BTreeSet::new();
        if let Some(methods) = &job.methods {
            if let Some(name) = methods
                .iter()
                .find(|name| !self.methods.contains_key(*name))
            {
                return Err(format!(
                    "No earlier run has told of the test {name}, so what it needs is not known"
                ));
            }
            needed = all.with(methods.iter().map(String::as_str));
        }
        let mut files = Vec::new();
        for file in &job.files {
            self.add(
                file,
                job.methods.as_ref().map(|_| &needed),
                &all,
                &mut files,
            );
        }
        if job.methods.is_none() {
            let in_files = self.methods.iter();
            let in_files =
                in_files.filter(|(_, method)| files.iter().any(|f| method.file.starts_with(f)));
            needed = all.with(in_files.map(|(name, _)| name.as_str()));
        } else if !files.is_empty() {
            for name in &needed {
                if let Some(method) = self.methods.get(*name) {
                    self.add(&method.file, Some(&needed), &all, &mut files);
                }
            }
        }
        // PHPUnit calls it an error of the test when it cannot find what the test needs, which
        // would look as if the test had noticed a mutant.
        for name in &needed {
            let Some(method) = self.methods.get(*name).filter(|method| !method.blocked) else {
                continue;
            };
            let is_known = |need: &&String| {
                all.with([need.as_str()])
                    .iter()
                    .all(|n| self.methods.contains_key(*n))
            };
            if let Some(need) = method.depends.iter().find(|need| !is_known(need)) {
                return Err(format!(
                    "The test {name} needs {need}, which Chaos cannot run by its name"
                ));
            }
        }
        let methods = job.methods.is_some();
        Ok(Chosen {
            files,
            methods: methods.then(|| needed.into_iter().map(String::from).collect()),
        })
    }

    /// Adds a file, behind the files of what its tests need: PHPUnit runs them in this order.
    /// `only` has the tests that run, `None` for all of them.
    fn add<'a>(
        &'a self,
        file: &Path,
        only: Option<&BTreeSet<&'a str>>,
        all: &Dependencies<'a>,
        files: &mut Vec<PathBuf>,
    ) {
        let mut open: Vec<(PathBuf, bool)> = vec![(file.to_path_buf(), false)];
        let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
        while let Some((file, is_done)) = open.pop() {
            if is_done {
                if !files.iter().any(|before| file.starts_with(before)) {
                    files.push(file);
                }
                continue;
            }
            if !seen.insert(file.clone()) {
                continue;
            }
            let here = self.methods.iter().filter(|(name, method)| {
                !method.depends.is_empty()
                    && method.file.starts_with(&file)
                    && only.is_none_or(|only| only.contains(name.as_str()))
            });
            let needed = all.with(here.map(|(name, _)| name.as_str()));
            open.push((file, true));
            for name in needed {
                if let Some(method) = self.methods.get(name)
                    && !seen.contains(&method.file)
                    && !open
                        .iter()
                        .any(|(open, is_done)| *is_done && method.file.starts_with(open))
                {
                    open.push((method.file.clone(), false));
                }
            }
        }
    }

    /// How long the tests of `job` took, with all that PHPUnit does around them.
    pub fn millis(&self, job: &Job) -> Result<u64, String> {
        if self.methods.is_empty() && self.unnamed.is_empty() {
            return Err("No earlier run has told how long the tests take".to_string());
        }
        let chosen = self.choose(job)?;
        let in_files = |file: &Path| {
            chosen.files.is_empty() || chosen.files.iter().any(|chosen| file.starts_with(chosen))
        };
        let names: BTreeSet<&String> = match &chosen.methods {
            Some(methods) => methods.iter().collect(),
            None => {
                let methods = self.methods.iter();
                let methods = methods.filter(|(_, method)| in_files(&method.file));
                methods.map(|(name, _)| name).collect()
            }
        };
        let methods = names.iter().filter_map(|name| self.methods.get(*name));
        let mut millis = self.startup + methods.map(|method| method.millis).sum::<u64>();
        let classes: BTreeSet<&str> = names.iter().map(|name| class_of(name)).collect();
        millis += classes
            .iter()
            .filter_map(|class| self.classes.get(*class))
            .sum::<u64>();
        if chosen.methods.is_none() {
            let unnamed = self.unnamed.iter().filter(|(file, _)| in_files(file));
            millis += unnamed.map(|(_, millis)| millis).sum::<u64>();
        }
        Ok(millis)
    }

    /// Whether this test never ran before either, because of a test that it needs.
    pub fn is_blocked(&self, method: &str) -> bool {
        self.methods
            .get(method)
            .is_some_and(|method| method.blocked)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{End, TestResult};
    use super::*;

    fn ran(method: &str, depends: &[&str]) -> TestResult {
        TestResult {
            id: method.to_string(),
            method: Some(method.to_string()),
            file: PathBuf::from(format!("/t/{}.php", class_of(method))),
            passed: true,
            skipped: false,
            why: String::new(),
            blocked: false,
            issues: Vec::new(),
            message: String::new(),
            gives: Vec::new(),
            only_gives: false,
            millis: 10,
            class_millis: 100,
            depends: depends.iter().map(|name| name.to_string()).collect(),
            reached: Vec::new(),
            own: Vec::new(),
            assertions: 1,
        }
    }

    fn known(tests: Vec<TestResult>) -> Known {
        let mut known = Known::default();
        known.learn(&JobEnd {
            tests,
            startup_millis: 1000,
            ..JobEnd::of(End::Finished { code: 0 })
        });
        known
    }

    fn job(files: &[&str], methods: Option<&[&str]>) -> Job {
        Job {
            files: files.iter().map(PathBuf::from).collect(),
            methods: methods.map(|names| names.iter().map(|name| name.to_string()).collect()),
            ..Job::default()
        }
    }

    fn some_tests() -> Known {
        known(vec![
            ran("A::a", &["C::c"]),
            ran("A::other", &[]),
            ran("B::b", &["A::a"]),
            ran("C::c", &["D::class"]),
            ran("D::d", &[]),
            ran("D::e", &[]),
        ])
    }

    #[test]
    fn what_a_test_needs_comes_first() {
        let known = some_tests();
        let chosen = known.choose(&job(&["/t/B.php"], Some(&["B::b"]))).unwrap();
        let files = ["/t/D.php", "/t/C.php", "/t/A.php", "/t/B.php"].map(PathBuf::from);
        assert_eq!(chosen.files, files);
        let methods = ["A::a", "B::b", "C::c", "D::d", "D::e"].map(String::from);
        assert_eq!(chosen.methods.as_deref(), Some(&methods[..]));

        // A whole file brings its files too, and one that has them already gets none.
        let chosen = known.choose(&job(&["/t/B.php"], None)).unwrap();
        assert_eq!(
            (chosen.files.as_slice(), chosen.methods),
            (&files[..], None)
        );
        let chosen = known.choose(&job(&["/t"], Some(&["B::b"]))).unwrap();
        assert_eq!(chosen.files, [PathBuf::from("/t")]);
        // The config names all files.
        let chosen = known.choose(&job(&[], Some(&["B::b"]))).unwrap();
        assert_eq!(chosen.files, [] as [PathBuf; 0]);
        assert_eq!(known.choose(&Job::default()), Ok(Chosen::default()));
    }

    #[test]
    fn tests_that_need_each_other_in_a_circle_come_to_an_end() {
        let known = known(vec![ran("A::a", &["B::b"]), ran("B::b", &["A::a"])]);
        let chosen = known.choose(&job(&["/t/A.php"], Some(&["A::a"]))).unwrap();
        assert_eq!(chosen.files, ["/t/B.php", "/t/A.php"].map(PathBuf::from));
    }

    #[test]
    fn a_test_that_nobody_knows_is_refused() {
        let mut blocked = ran("A::blocked", &["Z::gone"]);
        blocked.blocked = true;
        let known = known(vec![ran("A::a", &["Z::z"]), blocked]);
        let choose = |name: &str| known.choose(&job(&[], Some(&[name])));
        assert!(choose("A::gone").unwrap_err().contains("A::gone"));
        assert!(choose("A::a").unwrap_err().contains("Z::z"));
        // It never runs in this project, whatever Chaos does.
        assert!(choose("A::blocked").is_ok() && known.is_blocked("A::blocked"));
    }

    #[test]
    fn the_time_has_what_the_tests_need() {
        let known = some_tests();
        let time = |files: &[&str], methods| known.millis(&job(files, methods)).unwrap();
        assert_eq!(time(&[], None), 1000 + 6 * 10 + 4 * 100);
        assert_eq!(time(&[], Some(&["D::d"])), 1000 + 10 + 100);
        assert_eq!(time(&[], Some(&["B::b"])), 1000 + 5 * 10 + 4 * 100);
        assert_eq!(time(&["/t/D.php"], None), 1000 + 2 * 10 + 100);
    }

    /// A limit that is far too short would make every mutant a time-out.
    #[test]
    fn the_time_is_not_known_before_a_run() {
        for job in [Job::default(), job(&["/t/D.php"], None)] {
            let error = Known::default().millis(&job).unwrap_err();
            assert!(error.contains("No earlier run"), "{error}");
        }
    }
}
