//! What the text looks like. `tests/instrument_php.rs` runs it.

use super::*;
use crate::find::FindOptions;
use crate::php::find::find_mutants;

fn found(source: &str) -> Found {
    find_mutants(source, Path::new("a.php"), &FindOptions::default()).unwrap()
}

fn made(source: &str) -> Instrumented {
    instrument(source, &found(source), "tok", Path::new("/r.php"))
}

const LOAD: &str = "require_once '/r.php';\\ChaosRuntime::loaded('tok');";

/// The file without what loads the helper, and with a short name for it.
fn body(source: &str) -> String {
    let made = made(&format!("<?php\n{source}"));
    assert_eq!(made.left_out, []);
    let (start, body) = made.source.split_once('\n').unwrap();
    // Without the list of what is outside of every function.
    let open = LOAD.strip_suffix(");").unwrap();
    assert!(start.starts_with(&format!("<?php {open}")), "{start}");
    body.replace("\\ChaosRuntime::", "@")
}

#[test]
fn statics_that_keep_a_value_are_known() {
    let has = |code: &str| made(&format!("<?php\n{code}")).has_statics;
    for code in [
        "class A { private static ?array $all = null; }",
        "class A { static $a, $b; }",
        "trait T { protected static int $n = 1; }",
        "function f() { static $n = 0; return ++$n; }",
        "class A { function f() { return function () { static $n; return $n; }; } }",
        "$a = new class { public static $n; };",
    ] {
        assert!(has(code), "{code}");
    }
    let code = "class A { const N = 1; private int $n = 1; static function f(): static { \
        $f = static fn() => static::N; return new static; } }";
    assert!(!has(code));
}

#[test]
fn a_switch_keeps_the_original_last() {
    assert_eq!(
        body("$x = [1];"),
        "$x = (@on(1)?([]):([(@on(2)?(1 + 1):(@on(3)?(1 - 1):(1)))]));"
    );
}

#[test]
fn an_inner_mutant_stays_reachable_inside_the_original() {
    let body = body("$x = trim($a . 2);");
    let original = body.rsplit_once(":(trim(").unwrap().1;
    assert!(original.contains("$a . (@on("), "{body}");
}

#[test]
fn a_null_safe_call_stays_the_last_thing_that_is_called() {
    for (source, expected) in [
        ("f($a?->g());", "f((@on(2)?($a??$a->g()):($a))?->g());"),
        (
            "$x = $a->b?->$n($c);",
            "$x = (@on(1)?(@value($a->b)??(null)->$n()):($a->b))?->$n($c);",
        ),
        (
            "$x = $a?->b->c();",
            "$x = (@on(1)?($a??@missing($a->b)):($a))?->b->c();",
        ),
        // When there is no `$a`, the second arrow is not reached.
        (
            "$x = $a?->b->c?->d();",
            "$x = (@on(1)?(($chaosReceiver=($a))===null?null:\
             [$chaosReceiver->b->c,$chaosReceiver=null][0]??(null)->d()):\
             ((@on(2)?($a??@missing($a->b)):($a))?->b->c))?->d();",
        ),
        // No call at the end, so no reference.
        ("$x = $a?->b;", "$x = (@on(1)?($a->b):($a?->b));"),
        (
            "$x = \"$a?->b\";",
            "$x = (@on(1)?(\"$a->b\"):(\"$a?->b\"));",
        ),
    ] {
        let body = body(source);
        let body = body.strip_prefix("if(@on(1));else ").unwrap_or(&body);
        assert_eq!(body, expected, "{source}");
    }
}

#[test]
fn a_property_that_would_be_named_twice_is_left_out() {
    let source = "<?php $x = $a?->{f()}->g(); $x = $a?->{f()}; $x = $a?->{f()}();";
    let made = made(source);
    let reasons: Vec<&str> = made.left_out.iter().map(|l| l.reason).collect();
    assert_eq!(reasons, [NAMED_TWICE]);
    assert_eq!(made.switched.len(), 2);
}

#[test]
fn a_match_over_lines_keeps_the_line_of_its_error() {
    let source = "$x = match ($a) {\n1 => 2,\n3 => 4 };";
    let start = "$x = match (@subject($a)) {default=>match(@unmatched()){},\n(@on(";
    assert!(body(source).starts_with(start), "{}", body(source));
    for source in [
        "$x = match ($a) {1 => 2, 3 => 4 };",
        // No table, and so no other line.
        "$x = match ($a) {\n1 => 2 };",
        "$x = match ($a) {\n1 => 2,\nf() => 4 };",
        "$x = match ($a) {\n1 => 2,\n3 => 4,\ndefault => 5 };",
    ] {
        assert!(!body(source).contains("@subject"), "{source}");
    }
}

#[test]
fn each_place_has_its_own_form() {
    for (source, expected) in [
        ("a();", "if(@on(1));else a();"),
        (
            "for (;;) { break; }",
            "for (;!@on(1);) { if(@on(2))continue;else break; }",
        ),
        (
            "foreach ($a as &$b) {}",
            "if(@on(1));else foreach ($a as &$b) {}",
        ),
        (
            "function a() { ?>b<?php }",
            "function a() {if(@on(1));else{ ?>b<?php }}",
        ),
        (
            "switch ($a) { case B: $b = $c; }",
            "switch ($a) { case B:if(@on(1));else{ $b = $c;} }",
        ),
        (
            "$x = match ($a) { $b => $c };",
            "$x = match ($a) { (@on(1)?(@nothing()):($b)) => $c };",
        ),
        (
            "switch ($a->b) { case B: case C: }",
            "switch ((@is(1)?($chaosSubject=($a->b)):((@is(2)?($chaosSubject=($a->b)):($a->b))))) \
             { case (@on(1)?(!$chaosSubject):(B)): case (@on(2)?(!$chaosSubject):(C)): }",
        ),
        (
            "try { } catch (A|B) { } finally { $a = $b; }",
            "try {if(@on(3))$chaosEnded=false; if(@on(3))$chaosEnded=true;} \
             catch (A|B $chaosCaught) {if(@on(1)){if ($chaosCaught instanceof A) { throw $chaosCaught; }}\
             if(@on(2)){if ($chaosCaught instanceof B) { throw $chaosCaught; }}\
             unset($chaosCaught); if(@on(3))$chaosEnded=true;} \
             finally {if(!@on(3)||$chaosEnded){if(@on(4));else{ $a = $b; }}}",
        ),
        (
            "function &f() { return $a; }",
            "function &f() {if(@on(1));else{ if(@on(2))return null;else return $a; }}",
        ),
        (
            "$x = f(trim($a)[0]);",
            "$x = f(@value(@on(1)?($a):(trim($a)))[(@on(2)?(0 + 1):(@on(3)?(0 - 1):(0)))]);",
        ),
        ("assert($a and 1);", ""),
    ] {
        let body = body(source);
        if expected.is_empty() {
            // Every copy is an `assert` as somebody would type it.
            assert!(body.ends_with(":(assert($a and 1))))))))));"), "{body}");
            assert!(body.contains("?(assert(($a or 1))):"), "{body}");
        } else {
            assert_eq!(body, expected, "{source}");
        }
    }
}

#[test]
fn the_helper_is_loaded_before_anything_runs() {
    let html = format!("<?php {LOAD} ?>");
    for (source, before, text) in [
        ("<?php\n/** a */\nclass A {}", "<?php", format!(" {LOAD}")),
        ("<?php", "<?php", format!(" {LOAD}")),
        ("\u{feff}<?php a();", "\u{feff}<?php", format!(" {LOAD}")),
        (
            "#!/bin/php\n<?php\nnamespace A;\nb();",
            "#!/bin/php\n<?php\nnamespace A;",
            format!(" {LOAD}"),
        ),
        (
            "<?php\ndeclare(strict_types=1);\n// a\nnamespace B;\n\nc();",
            "<?php\ndeclare(strict_types=1);\n// a\nnamespace B;",
            format!(" {LOAD}"),
        ),
        (
            "<?php declare(strict_types=1) ?>\n<?php a();",
            "<?php declare(strict_types=1) ",
            format!(";{LOAD}"),
        ),
        (
            "<?php namespace A ?>\n<?php b();",
            "<?php namespace A ",
            format!(";{LOAD}"),
        ),
        (
            "<?php ; namespace A { b(); } namespace C { d(); }",
            "<?php ; namespace A {",
            format!(" {LOAD}"),
        ),
        (
            "<?php declare(ticks=1) { a(); }",
            "<?php",
            format!(" {LOAD}"),
        ),
        ("<p>\n<?php a() ?>", "<p>\n<?php", format!(" {LOAD}")),
        ("<p>\n<?= $a ?>", "<p>\n", html.clone()),
        ("<?= $a ?>", "", html),
        ("<p>a</p>", "<p>a</p>", String::new()),
        ("", "", String::new()),
    ] {
        let none = Found {
            mutants: Vec::new(),
            skipped: Vec::new(),
            tests: Vec::new(),
            repeated: Default::default(),
        };
        let made = instrument(source, &none, "tok", Path::new("/r.php"));
        let after = source.strip_prefix(before).unwrap();
        assert_eq!(made.source, format!("{before}{text}{after}"));
    }
}

#[test]
fn the_helper_knows_what_only_the_loading_reaches() {
    for (source, runs) in [
        ("$a = $b + $c;", true),
        (
            "namespace A; foreach ($b as $c) { if ($c) { a($b + $c); } }",
            true,
        ),
        ("$a = a(function () {}) + $c;", true),
        ("function a($b, $c) { return $b + $c; }", false),
        ("if ($a) { function a($b, $c) { return $b + $c; } }", false),
        ("a(function ($b, $c) { return $b + $c; });", false),
        ("a(fn ($b, $c) => $b + $c);", false),
        ("a(function () { a(fn () => 1); return $b + $c; });", false),
        ("class A { function a($b, $c) { return $b + $c; } }", false),
        ("trait A { function a($b, $c) { return $b + $c; } }", false),
        ("enum A { function a($b, $c) { return $b + $c; } }", false),
        (
            "a(new class { function a($b, $c) { return $b + $c; } });",
            false,
        ),
    ] {
        let source = format!("<?php {source}");
        let mut found = found(&source);
        found.mutants.retain(|m| m.replacement.ends_with(" - $c"));
        let id = found.mutants[0].id;
        let made = instrument(&source, &found, "tok", Path::new("/r.php")).source;
        let loaded = match runs {
            true => format!("\\ChaosRuntime::loaded('tok',[{id}]);"),
            false => "\\ChaosRuntime::loaded('tok');".to_string(),
        };
        assert!(made.contains(&loaded), "{made}");
    }
}

#[test]
fn a_path_can_have_anything_in_it() {
    use std::os::unix::ffi::OsStrExt;
    for (path, expected) in [
        (&b"/a b/\xc3\xa9.php"[..], "'/a b/\u{e9}.php'"),
        (b"/it's\\$a", r"'/it\'s\\$a'"),
        (b"/a\nb", r#""\x2f\x61\x0a\x62""#),
        (b"/\xff", r#""\x2f\xff""#),
    ] {
        let path = Path::new(std::ffi::OsStr::from_bytes(path));
        let made = instrument("<?php", &found("<?php"), "tok", path);
        let start = format!("<?php require_once {expected};");
        assert!(made.source.starts_with(&start), "{}", made.source);
    }
}

/// Whether the original comes back when what was put in goes away, with every line in its place.
fn only_adds(original: &str, made: &str) -> bool {
    let lines = original.split('\n').count() == made.split('\n').count();
    let same = original.split('\n').zip(made.split('\n')).all(|(a, b)| {
        let mut rest = b.bytes();
        a.bytes().all(|byte| rest.any(|other| other == byte))
    });
    lines && same
}

#[test]
fn every_line_stays_where_it_is() {
    let source = "/** first */\nfunction f(\n  $x /* y */\n) {\n  // what\n  $s = \"a\n{$x[1 + 1]}\n\";\n  for (;;) {\n    if ($x && # one\n        $s || !$a) break;\n  }\n  return $x?->b(\n    '𝒳' . 'é',\n    [<<<A\n      c {$x['d']}\n      A, 2],\n  );\n}\n?>\n<p>\n<?= $x\n + 1 ?>\n</p>\n";
    for start in [
        "<?php\n",
        "\u{feff}<?php\n",
        "#!/bin/php\n<?php\n",
        "a\n<?php\n",
    ] {
        let source = format!("{start}{source}");
        for source in [source.replace('\n', "\r\n"), source] {
            let made = made(&source);
            assert_eq!(made.left_out, [], "{source}");
            assert!(made.switched.len() > 30);
            assert!(made.source.starts_with(start.split('\n').next().unwrap()));
            assert!(only_adds(&source, &made.source), "{}", made.source);
        }
    }
}

#[test]
fn what_cannot_be_written_costs_no_other() {
    let source = "<?php\n$x = f(1);\n$y = $x == function () { ?>\na<?php };\nassert((function () { b(); return 1; })());";
    let found = found(source);
    let made = made(source);
    let reasons: Vec<&str> = made.left_out.iter().map(|l| l.reason).collect();
    assert!(reasons.contains(&HAS_LINES), "{reasons:?}");
    assert!(reasons.contains(&IN_ASSERT), "{reasons:?}");
    assert!(made.switched.contains(&1));
    let mut all = made.switched.clone();
    all.extend(made.left_out.iter().map(|l| l.id));
    all.sort_unstable();
    let ids: Vec<u32> = found.mutants.iter().map(|m| m.id).collect();
    assert_eq!(all, ids);
}

#[test]
fn a_file_that_cannot_be_read_has_no_switches() {
    let found = found("<?php a();");
    let made = instrument("<?php a(;", &found, "tok", Path::new("/r.php"));
    assert_eq!(made.source, "<?php a(;");
    assert!(made.switched.is_empty());
    assert_eq!(made.left_out[0].reason, BREAKS_FILE);
}

#[test]
fn a_long_chain_loses_its_innermost_switches() {
    let source = format!("<?php $x = $a{};", " + $b".repeat(210));
    let made = made(&source);
    assert!(made.left_out.iter().all(|l| l.reason == TOO_DEEP));
    assert_eq!(made.switched.len(), MAX_SWITCHES);
}

/// Each label that shares its code puts a switch around the subject.
#[test]
fn too_many_labels_on_one_subject_are_left_out() {
    let source = |labels: usize| {
        let labels: String = (0..labels).map(|at| format!(" case $a[{at}]:")).collect();
        format!("<?php switch (f($x)) {{{labels} g(); }}")
    };
    assert_eq!(made(&source(MAX_SWITCHES)).left_out, []);
    let made = made(&source(MAX_SWITCHES + 1));
    assert_eq!(made.left_out.len(), MAX_SWITCHES + 1);
    assert!(made.left_out.iter().all(|l| l.reason == TOO_DEEP));
    assert!(!made.source.contains("chaosSubject"));
    assert!(!made.switched.is_empty());
}
