use super::*;
use std::fs;
use tempfile::TempDir;

/// The names of the test files of `files`, all of them listed by a config.
struct Fixture {
    dir: TempDir,
}

fn fixture(files: &[(&str, &str)]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("<?php\n{text}")).unwrap();
    }
    Fixture { dir }
}

impl Fixture {
    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// With all files in `tests` that end in `Test.php`.
    fn selection(&self, audited: &str, before: &[&str], classes: &[&str]) -> Selection {
        let root = self.root();
        let audited = root.join(audited);
        let all = Files::walk(&root, &[], &audited, |_| true, |_| true);
        let is_test = |file: &&usize| {
            let path = &all.files[**file];
            path.starts_with(root.join("tests")) && path.to_string_lossy().ends_with("Test.php")
        };
        let files: Vec<usize> = (0..all.files.len()).collect();
        let tests: Vec<usize> = files.iter().filter(is_test).copied().collect();
        let told = TestFiles {
            before: before.iter().map(|file| root.join(file)).collect(),
            classes: classes.iter().map(|class| class.to_string()).collect(),
            ..TestFiles::default()
        };
        Graph::of(&all, &told).selection(&tests, all.index[&audited])
    }

    fn short(&self, files: &[PathBuf]) -> Vec<String> {
        let root = self.root().join("tests");
        let short = |file: &PathBuf| file.strip_prefix(&root).unwrap().display().to_string();
        files.iter().map(short).collect()
    }

    #[track_caller]
    fn expect(&self, selection: &Selection, rings: &[&[&str]], rest: &[&str]) {
        let found: Vec<_> = selection.rings.iter().map(|r| self.short(r)).collect();
        assert_eq!(
            (found, self.short(&selection.rest)),
            (
                rings
                    .iter()
                    .map(|r| r.iter().map(|f| f.to_string()).collect())
                    .collect(),
                rest.iter().map(|f| f.to_string()).collect(),
            )
        );
    }
}

const PRICE: (&str, &str) = ("src/Price.php", "namespace App; class Price {}");

#[test]
fn every_way_to_name_a_class_is_followed() {
    let ways = [
        "use App\\Price; class T { function t() { new Price(); } }",
        "class T { function t() { \\App\\Price::make(); } }",
        "namespace App; class T { function t(Price $p) {} }",
        "class T extends \\App\\Price {}",
        "use App\\Price as P; class T { use P; }",
        "class T { #[\\App\\Price] function t() {} }",
        "use App\\{Price}; class T { function t() { return Price::class; } }",
        "class T { function t() { $this->get('App\\\\Price'); } }",
        "require __DIR__ . '/../src/Price.php';",
        "require SOMEWHERE . '/src/Price.php';",
        "class T { function t() { new \\APP\\PRICE(); } }",
    ];
    for way in ways {
        let project = fixture(&[
            PRICE,
            ("tests/ATest.php", way),
            ("tests/BTest.php", "class BTest {}"),
        ]);
        let selection = project.selection("src/Price.php", &[], &[]);
        project.expect(&selection, &[&["ATest.php"]], &["BTest.php"]);
    }
}

#[test]
fn the_ways_to_use_something_that_is_no_class_are_followed_too() {
    let functions = "namespace App; function total() {} const RATE = 2;";
    for way in [
        "App\\total();",
        "use function App\\total; total();",
        "echo \\App\\RATE;",
    ] {
        let project = fixture(&[("src/f.php", functions), ("tests/ATest.php", way)]);
        let selection = project.selection("src/f.php", &[], &[]);
        assert!(!selection.fallback, "{way}");
    }
}

#[test]
fn rings_go_from_close_to_far() {
    let project = fixture(&[
        PRICE,
        (
            "src/Cart.php",
            "namespace App; class Cart { private Price $price; }",
        ),
        (
            "src/Shop.php",
            "namespace App; class Shop { private Cart $cart; }",
        ),
        ("tests/ShopTest.php", "new App\\Shop();"),
        ("tests/PriceTest.php", "new App\\Price();"),
        ("tests/CartTest.php", "new App\\Cart();"),
        ("tests/ContainerTest.php", "$c->get($name);"),
    ]);
    let selection = project.selection("src/Price.php", &[], &[]);
    let rings: [&[&str]; 3] = [&["PriceTest.php"], &["CartTest.php"], &["ShopTest.php"]];
    project.expect(&selection, &rings, &["ContainerTest.php"]);
}

#[test]
fn what_is_loaded_for_every_test_makes_all_of_them_a_ring() {
    let files = [
        PRICE,
        ("tests/bootstrap.php", "$price = new App\\Price();"),
        (
            "src/Hook.php",
            "namespace App; class Hook { private Price $price; }",
        ),
        ("tests/PriceTest.php", "new App\\Price();"),
        ("tests/OtherTest.php", "class OtherTest {}"),
    ];
    let project = fixture(&files);
    for (before, classes) in [
        (&["tests/bootstrap.php"][..], &[][..]),
        (&[], &["App\\Hook"]),
    ] {
        let selection = project.selection("src/Price.php", before, classes);
        project.expect(&selection, &[&["PriceTest.php"], &["OtherTest.php"]], &[]);
    }
    // The audited file itself.
    let selection = project.selection("src/Price.php", &["src/Price.php"], &[]);
    project.expect(&selection, &[&["OtherTest.php", "PriceTest.php"]], &[]);
}

#[test]
fn without_a_way_all_test_files_are_taken() {
    let project = fixture(&[
        PRICE,
        ("tests/ATest.php", "$c->get($name);"),
        ("tests/BTest.php", ""),
    ]);
    let selection = project.selection("src/Price.php", &[], &[]);
    assert!(selection.fallback);
    project.expect(&selection, &[&["ATest.php", "BTest.php"]], &[]);
}

/// PHPUnit calls it an error when it does not know the test that another one needs.
#[test]
fn a_test_file_that_another_one_needs_comes_before_it() {
    let project = fixture(&[
        PRICE,
        (
            "tests/ATest.php",
            "class ATest extends Uses { function t(App\\Price $p) {} }",
        ),
        (
            "tests/Uses.php",
            "class Uses { #[DependsExternal(ZTest::class, 'a')] function u() {} }",
        ),
        (
            "tests/BTest.php",
            "class BTest { function t(App\\Price $p) {} }",
        ),
        (
            "tests/ZTest.php",
            "class ZTest { #[DependsOnClass(YTest::class)] function a() {} }",
        ),
        ("tests/YTest.php", "class YTest {}"),
    ]);
    let selection = project.selection("src/Price.php", &[], &[]);
    let ring = ["YTest.php", "ZTest.php", "ATest.php", "BTest.php"];
    project.expect(&selection, &[&ring], &[]);
}

#[test]
fn a_test_file_that_cannot_be_read_comes_last() {
    let project = fixture(&[
        PRICE,
        ("tests/ATest.php", "new App\\Price();"),
        ("tests/BTest.php", "$x = 'never ends"),
    ]);
    let selection = project.selection("src/Price.php", &[], &[]);
    project.expect(&selection, &[&["ATest.php", "BTest.php"]], &[]);
}
