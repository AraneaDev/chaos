use super::*;
use crate::find::FindOptions;
use crate::typescript::find::find_mutants;

fn found(source: &str, path: &str) -> Found {
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    find_mutants(source, Path::new(path), &options).unwrap()
}

fn made_from(source: &str, path: &str, found: &Found) -> Instrumented {
    instrument(source, Path::new(path), found, "tok").unwrap()
}

fn made(source: &str, path: &str) -> Instrumented {
    made_from(source, path, &found(source, path))
}

/// The file without what goes into every file.
fn body(source: &str) -> String {
    let made = made(source, "a.ts").source;
    let start = made.rfind(".ask(a,a)}").unwrap() + ".ask(a,a)}".len();
    let end = made.rfind(";var __chaos_loaded=").unwrap();
    made[start..end].to_string()
}

/// Whether `new` is `old` with text put in, none of it a line end.
fn only_adds(old: &str, new: &str) -> bool {
    old.split('\n').count() == new.split('\n').count()
        && old.split('\n').zip(new.split('\n')).all(|(old, new)| {
            let mut rest = new.chars();
            old.chars().all(|c| rest.any(|other| other == c))
        })
}

fn reasons(source: &str) -> Vec<&'static str> {
    let made = made(source, "a.tsx");
    made.left_out.iter().map(|l| l.reason).collect()
}

#[test]
fn a_place_asks_once_and_keeps_the_original_last() {
    assert_eq!(
        body("x = [1];"),
        "x = (__chaos_on(1)?([]):([(__chaos_any(2,3)?__chaos_on(2)?(1 + 1):(1 - 1):(1))]));"
    );
}

#[test]
fn an_inner_mutant_stays_reachable_inside_the_original() {
    let body = body("x = f(a * 2);");
    let original = body.rsplit_once("(f(").unwrap().1;
    assert!(original.contains("(a * ("), "{body}");
    assert!(original.contains("2 + 1"), "{body}");
}

#[test]
fn one_broken_mutant_costs_no_other() {
    let source =
        "const f = (a, b) => {\n  if (a > 1) { b = `x${a}`; }\n  g(b?.c);\n  return a && b;\n};\n";
    let whole = made(source, "a.ts");
    let count = whole.switched.len();
    assert_eq!(whole.left_out, []);
    for code in [")", "a +", "`", "/*", "1; 2", "${", "'", "if"] {
        for broken in [
            vec![1],
            vec![count as u32],
            vec![2, 3, 9],
            (1..=count as u32).collect(),
        ] {
            let mut found = found(source, "a.ts");
            for id in &broken {
                found.mutants[*id as usize - 1].replacement = code.to_string();
            }
            let made = made_from(source, "a.ts", &found);
            let left: Vec<u32> = made.left_out.iter().map(|l| l.id).collect();
            // The text of some changes is not used: an emptied block is just skipped.
            let unused = |id: &&u32| found.mutants[**id as usize - 1].mutator == Mutator::Block;
            let expected: Vec<u32> = broken.iter().filter(|id| !unused(id)).copied().collect();
            assert_eq!(left, expected, "{code}");
            assert_eq!(made.switched.len() + left.len(), count);
            let allocator = Allocator::default();
            assert!(parse(&allocator, &made.source, Path::new("a.ts")).is_ok());
            assert!(only_adds(source, &made.source));
        }
    }
}

#[test]
fn every_line_stays_where_it_is() {
    let source = "// first\nimport a from 'a';\n\nexport const f = async (x /* y */) => {\n  // what\n  const s = `a\n${x + 1}\n`;\n  for (;;) {\n    if (x && // one\n        s || !a) break;\n  }\n  return x?.b(\n    '𝒳' + 'é',\n    { c: [1], },\n  );\n};\n";
    let jsx = "const A = (p) => (\n  <a b={p.c + 1} {...p.d}>\n    it's {p.e ? <b /> : 'no'} // 𝒳\n    {/* c */}\n    {p.f && (\n      <i>\n        text\n      </i>\n    )}\n  </a>\n);\n";
    for (source, path) in [(source, "a.ts"), (jsx, "a.tsx"), (jsx, "a.js")] {
        for start in ["", "\u{feff}", "#!/bin/node\n", "'use strict'\n"] {
            let source = format!("{start}{source}");
            for source in [source.replace('\n', "\r\n"), source] {
                let made = made(&source, path);
                assert_eq!(made.left_out, [], "{source}");
                assert!(made.source.starts_with(start.trim_end()));
                assert!(only_adds(&source, &made.source), "{}", made.source);
            }
        }
    }
}

#[test]
fn the_type_check_is_off_where_a_line_has_room() {
    let start = |source: &str| {
        let made = made(source, "a.ts");
        assert!(!made.is_type_checked(), "{source}");
        assert_eq!(made.without_type_check(), made.source);
        let at = made.source.find("// @ts-nocheck").unwrap();
        let line = made.source[at..].lines().next().unwrap();
        (at, line.to_string())
    };
    assert_eq!(start("\na;"), (0, "// @ts-nocheck".to_string()));
    assert_eq!(start("\r\na;"), (0, "// @ts-nocheck".to_string()));
    assert_eq!(start("// b\na;"), (0, "// @ts-nocheck // b".to_string()));
    assert_eq!(start("/* b\n */\na;"), (8, "// @ts-nocheck".to_string()));
    assert_eq!(
        start("/* b\n */ // @ts-check\n'use strict';"),
        (9, "// @ts-nocheck // @ts-check".to_string())
    );
    assert_eq!(
        start("\n/// <reference types=\"b\" />\na;"),
        (0, "// @ts-nocheck".to_string())
    );
    assert_eq!(start("#!b\n\na;"), (4, "// @ts-nocheck".to_string()));
}

#[test]
fn a_file_that_starts_with_code_says_that_it_is_type_checked() {
    for (source, start) in [
        ("a;\n", ""),
        ("/* b\n */ a;\n", ""),
        ("/// <reference types=\"b\" />\na;", ""),
        ("#!b\na;", "#!b\n"),
        ("\u{feff}a;", "\u{feff}"),
    ] {
        let made = made(source, "a.ts");
        assert!(made.is_type_checked());
        assert!(!made.source.contains("@ts-nocheck"));
        let without = made.without_type_check();
        assert!(
            without.starts_with(&format!("{start}// @ts-nocheck\n")),
            "{without}"
        );
    }
}

#[test]
fn a_file_without_code_still_tells_that_it_is_loaded() {
    for source in ["", "// a", "#!a", "'use strict'", "/* a */\n", "#!a\n// b"] {
        let made = made(source, "a.js");
        let begins = made.source.find("begin(\"tok\")").unwrap();
        let ends = made.source.rfind(".end()").unwrap();
        assert!(begins < ends);
        for line in made.source.lines().filter(|line| line.contains("begin(")) {
            assert!(!line.starts_with("//") && !line.starts_with("#!"), "{line}");
        }
    }
}

/// Only in a plain key does an old target keep the name. `__proto__` is no plain key.
#[test]
fn a_function_gets_its_name_from_a_plain_key() {
    for (source, switched) in [
        ("const f = (b) => a;", r#"({"f":(((b) => "#),
        ("x = { 'b c': (b) => a };", r#"({"b c":(((b) => "#),
        ("x = { 0x1F: (b) => a };", "({0x1F:(((b) => "),
        (
            "const __proto__ = (b) => a;",
            r#"({["__proto__"]:(((b) => "#,
        ),
    ] {
        let body = body(source);
        assert!(body.contains(switched), "{body}");
    }
}

#[test]
fn what_cannot_hold_a_switch_says_why() {
    assert_eq!(
        reasons("class A { 'constructor'() { a(); } }"),
        [CONSTRUCTOR]
    );
    assert!(reasons("x = a && b`c\nd`;").contains(&HAS_LINES));
    assert_eq!(
        reasons("switch (a) { case b: const { c: { d } } = e; f: 1; case g: }"),
        [CASE_DECLARES]
    );
    // There is nothing here that a switch could skip, so without a reason nobody would know.
    for only in [
        "function f() {}",
        "class C {}",
        "const f = () => {};",
        "const f = function () {}",
        "let c, d;",
        "function f() {} class C {} const g = () => {}",
        // Making these runs code, also when all around them is skipped.
        "class C { static { b(); } } b();",
        "class C { static a = b; } b();",
        "class C { static accessor a = b; } b();",
        "class C { [a] = b; } b();",
        "class C { [a]() {} } b();",
        "class C extends b() {} b();",
        "@a class C {} b();",
        "class C { @a b() {} } b();",
        "const C = class { static { b(); } }; b();",
    ] {
        let left = reasons(&format!("switch (a) {{ case b: {only}\n case c: }}"));
        assert!(left.contains(&CASE_DECLARES), "{only}: {left:?}");
        let last = reasons(&format!("switch (a) {{ case b: {only}\n }}"));
        assert!(!last.contains(&CASE_DECLARES), "{only}: {last:?}");
    }
    let switched = "class C extends A { a = b; static c() {} ['d']() {} static e; } f();";
    let left = reasons(&format!("switch (a) {{ case b: {switched} case c: }}"));
    assert_eq!(left, [""; 0], "{switched}");
    let deep = format!("{}1{};", "a(".repeat(300), ")".repeat(300));
    let reasons = reasons(&deep);
    assert!(!reasons.is_empty() && reasons.iter().all(|r| *r == TOO_DEEP));
}

/// Tried with Vite 8, vitest 4 and jest 30: each of these fails as a whole, or is not treated
/// as the original is, when it has a switch.
#[test]
fn what_build_tools_read_has_no_switch() {
    for (source, read) in [
        (
            "x = import.meta.glob('./a/*.ts', { eager: !0 });",
            "('./a/*.ts', { eager: !0 })",
        ),
        (
            "import.meta.glob<A>(['./a', `b`], { eager: true }).c;",
            "(['./a', `b`], { eager: true })",
        ),
        (
            "x = new URL(`./${a + 1}.png`, import.meta.url);",
            "(`./${a + 1}.png`, import.meta.url)",
        ),
        (
            "x = new Worker(new URL('./a', import.meta.url), { type: 'module' });",
            "(new URL('./a', import.meta.url), { type: 'module' })",
        ),
        (
            "vi.mock('a', () => ({ b: 1 + 1 }));",
            "vi.mock('a', () => ({ b: 1 + 1 }));",
        ),
        ("const a = vi.hoisted(() => [1]);", "vi.hoisted(() => [1])"),
        (
            "await vi.hoisted(async () => [1]);",
            "await vi.hoisted(async () => [1]);",
        ),
        (
            "jest.mock('a', () => [1]).mock('b', () => { c(); });",
            "jest.mock('a', () => [1]).mock('b', () => { c(); });",
        ),
        (
            "import { vi } from 'vitest'; vi.mock('a', () => [1]);",
            "vi.mock('a', () => [1]);",
        ),
        (
            "import { jest as j } from '@jest/globals'; j.mock('a', () => [1]);",
            "j.mock('a', () => [1]);",
        ),
        (
            "import * as g from '@jest/globals'; g.jest.mock('a', () => [1]);",
            "g.jest.mock('a', () => [1]);",
        ),
        (
            "declare const jest: any; jest.mock('a', () => [1]);",
            "jest.mock('a', () => [1]);",
        ),
        (
            "function f(vi) { vi.a(); } vi.mock('a', () => [1]);",
            "vi.mock('a', () => [1]);",
        ),
    ] {
        let found = found(source, "a.ts");
        let made = made_from(source, "a.ts", &found);
        let start = source.find(read).unwrap();
        let inside = |m: &&Mutant| start <= m.span.start && m.span.end <= start + read.len();
        let ids: Vec<u32> = found.mutants.iter().filter(inside).map(|m| m.id).collect();
        let left: Vec<u32> = made.left_out.iter().map(|l| l.id).collect();
        assert!(!ids.is_empty());
        assert_eq!(left, ids, "{source}");
        assert!(made.source.contains(read), "{}", made.source);
    }
    for source in [
        "x = import.meta.env.A === 'b';",
        "import.meta.hot?.accept(['./a'], () => { b(); });",
        "x = import(a ? './b' : './c', { with: { type: 'json' } });",
        "x = import(`./${a(1)}.js`); y = import('./' + a(1) + '.js');",
        "x = import(a(1 + 1)); y = import(b || './c');",
        "x = new URL('./a', b); y = new Worker('./a', { type: 'module' });",
        "x = vi.fn(() => 1); vi.doMock('a', () => [1]); jest.fn(); a.mock(1);",
        "x = require('a'); if (import.meta.vitest) { a(); }",
        // A name of the file itself is not the mock object.
        "function f(vi) { vi.mock('a', () => [1]); }",
        "const f = ({ jest }) => jest.mock('a', () => [1]).mock('b', () => [1]);",
        "const vi = make(); vi.hoisted(() => [1]);",
        "import { vi } from './shop'; vi.mock('a', () => [1]);",
        "import { expect as vi } from 'vitest'; vi.mock('a', () => [1]);",
    ] {
        assert_eq!(made(source, "a.ts").left_out, [], "{source}");
    }
}

#[test]
fn mutants_of_another_file_are_all_left_out() {
    let other = found("x = a ? 1 : 2; if (b) { c(); }", "a.ts");
    let made = made_from(
        "a",
        "a.ts",
        &Found {
            mutants: other.mutants[..3].to_vec(),
            skipped: vec![],
            tests: Vec::new(),
            repeated: Default::default(),
        },
    );
    assert!(made.left_out.iter().all(|l| l.reason == NOT_FOUND));
    let refused = instrument("a +", Path::new("a.ts"), &other, "tok").unwrap_err();
    assert_eq!(refused.len(), other.mutants.len());
    assert_eq!(refused[0].reason, BREAKS_FILE);
}

/// As a compiler for another language writes it, on one line. The shifts in it were taken for
/// JSX, and the file for one that is nested too deep with its switches. It was then read once
/// for each change.
#[test]
fn every_change_of_compiled_code_has_a_switch() {
    let source = |functions: usize| -> String {
        let step = "if((d[(a<<2)+c>>2]|0)==(b|0)){c=b<<3;d[c<<1>>1]=a-1|0}else b=b+(c<<a)|0;";
        (0..functions)
            .map(|n| format!("function f{n}(a,b,c,d){{{}return b|0}}", step.repeat(10)))
            .collect()
    };
    let time = |functions: usize| {
        let source = source(functions);
        let found = found(&source, "a.js");
        let start = std::time::Instant::now();
        let made = made_from(&source, "a.js", &found);
        assert_eq!(made.left_out, []);
        assert!(made.switched.len() > functions * 500);
        start.elapsed()
    };
    let (small, large) = (time(4), time(32));
    assert!(large < small * 24, "{small:?} {large:?}");
}

#[test]
fn a_function_that_would_lose_its_name_has_no_switch() {
    assert_eq!(reasons("class A { [b] = (c) => c; }"), [LOSES_NAME]);
    assert_eq!(
        reasons("class A { static [b()] = async () => c; }"),
        [LOSES_NAME]
    );
    assert!(reasons("class A { b = (c) => c; ['d'] = (e) => e; [1] = (f) => f; }").is_empty());
}
