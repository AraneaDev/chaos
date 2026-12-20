use super::*;
use crate::find::FindOptions;
use crate::{python, typescript};
use Language::{Python, TypeScript};
use sha2::Digest;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

fn found(source: &str, language: Language, path: &Path) -> Vec<Mutant> {
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    let found = match language {
        Python => python::find::find_mutants(source, &options),
        TypeScript => typescript::find::find_mutants(source, path, &options),
    };
    let found = found.unwrap_or_else(|error| panic!("{error} in {source}"));
    found.mutants
}

fn keys_in(source: &str, language: Language, path: &Path) -> Vec<MutantKey> {
    let mutants = found(source, language, path);
    let keys = keys(source, language, &mutants).unwrap();
    assert_eq!(keys.len(), mutants.len());
    keys
}

fn keys_of(source: &str, language: Language) -> Vec<MutantKey> {
    let keys = keys_in(source, language, Path::new("a.tsx"));
    assert!(!keys.is_empty(), "nothing to change in {source}");
    keys
}

fn python(source: &str) -> Vec<MutantKey> {
    keys_of(source, Python)
}

fn typescript(source: &str) -> Vec<MutantKey> {
    keys_of(source, TypeScript)
}

/// The statements of the keys of one mutator, each once.
fn statements(keys: &[MutantKey], mutator: Mutator) -> Vec<&str> {
    let of = keys.iter().filter(|key| key.mutator == mutator);
    let mut statements: Vec<&str> = of.map(|key| key.statement.as_str()).collect();
    statements.dedup();
    statements
}

fn none_in_both(one: &[MutantKey], other: &[MutantKey]) {
    let both: Vec<_> = one.iter().filter(|key| other.contains(key)).collect();
    assert!(both.is_empty(), "{both:#?}");
}

#[test]
fn moving_a_function_keeps_its_keys() {
    let function = "def total(price, rate):\n    if price > 1:\n        return price * rate\n";
    let moved = format!(
        "{}def other(a):\n    return a + 1\n\n{function}",
        "\n".repeat(10)
    );
    let mut after = python(&moved);
    after.retain(|key| key.function == "total");
    assert_eq!(python(function), after);

    let function = "function total(price, rate) {\n  if (price > 1) { return price * rate; }\n}\n";
    let moved = format!(
        "{}function other(a) {{ return a + 1; }}\n{function}",
        "\n".repeat(10)
    );
    let mut after = typescript(&moved);
    after.retain(|key| key.function == "total");
    assert_eq!(typescript(function), after);
}

#[test]
fn reformatting_keeps_the_keys() {
    for (before, after) in [
        (
            "total=price*( 1+rate )  # net\n",
            "total = price * (  # net\n    # of one\n    1 + rate\n)\n",
        ),
        (
            "total=scale(price,1+rate )  # net\n",
            "total = scale(\n    price,  # net\n    1 + rate,\n)\n",
        ),
        ("total = a + b\n", "total = a \\\n    + b\n"),
        (
            "def f(a=1,*,b=2): # c\n    return a  if b else{1:2}\n",
            "def f(\n    a=1,\n    *,\n    b=2,\n):\n\n    return a if b else {1: 2}\n",
        ),
    ] {
        assert_eq!(python(before), python(after), "{before}");
    }
    for (before, after) in [
        (
            "total=price*( 1+rate );  // net\n",
            "total = price * ( // net\n  /* of one */\n  1 + rate\n);\n",
        ),
        (
            "total=scale(price,1+rate );  // net\n",
            "total = scale(\n  price, // net\n  1 + rate,\n);\n",
        ),
        (
            "x = {a:1,b:[2,3],c(d){return typeof/**/d}};\n",
            "x = {\n  a: 1,\n  b: [\n    2,\n    3,\n  ],\n  c(d) {\n    return typeof d\n  },\n};\n",
        ),
        (
            "x = <p title={a+b} >well, don't do {a+b} // it</p>;\n",
            "x =\n  <p title={a + b}>\n    well, don't\n    do {a + b} // it\n  </p>;\n",
        ),
    ] {
        assert_eq!(typescript(before), typescript(after), "{before}");
    }
}

#[test]
fn changing_the_statement_changes_the_keys() {
    none_in_both(
        &python("total = price * (1 + rate)\n"),
        &python("total = price * (1 + rate) + fee\n"),
    );
    none_in_both(
        &typescript("total = price * (1 + rate);\n"),
        &typescript("total = price * (1 + rate) + fee;\n"),
    );
    // Also when what is changed itself stays the same.
    let same = |a: &MutantKey, b: &MutantKey| (&a.original, a.mutator) == (&b.original, b.mutator);
    let one = python("a = b + c\n");
    let other = python("d = b + c\n");
    assert!(one.iter().zip(&other).all(|(one, other)| same(one, other)));
    none_in_both(&one, &other);
    none_in_both(&typescript("a = b + c;\n"), &typescript("d = b + c;\n"));
}

#[test]
fn changing_the_body_keeps_the_keys_of_the_header() {
    let header = |keys: Vec<MutantKey>, statement: &str| -> Vec<MutantKey> {
        let keys = keys.into_iter().filter(|key| key.statement == statement);
        // What changes the body as well has that as its original. Only bodies have these names.
        let keys: Vec<_> = keys
            .filter(|key| !key.original.contains(['x', 'y']))
            .collect();
        assert!(!keys.is_empty(), "{statement}");
        keys
    };
    for (before, statement) in [
        ("if a > b:\n    BODY\n", "if a>b:"),
        ("if c:\n    d()\nelif a > b:\n    BODY\n", "elif a>b:"),
        ("while a > b:\n    BODY\nelse:\n    BODY\n", "while a>b:"),
        ("for a in b + c:\n    BODY\n", "for a in b+c:"),
        ("with a(b + c) as d:\n    BODY\n", "with a(b+c)as d:"),
        (
            "try:\n    BODY\nexcept (A, B):\n    BODY\nfinally:\n    BODY\n",
            "except(A,B):",
        ),
        ("match a + b:\n    case 1:\n        BODY\n", "match a+b:"),
        (
            "match a:\n    case 1 if b > c:\n        BODY\n",
            "case 1 if b>c:",
        ),
        (
            "@d(1 + 2)\nasync def f(a=1):\n    BODY\n",
            "@d(1+2)async def f(a=1):",
        ),
        ("@d\nclass A(b(1)):\n    BODY\n", "@d class A(b(1)):"),
    ] {
        let one = header(python(&before.replace("BODY", "x = 1")), statement);
        let other = python(&before.replace("BODY", "y = f(a + 1, '  # ')"));
        assert_eq!(one, header(other, statement), "{before}");
    }
    for (before, statement) in [
        ("if (a > b) { BODY } else { BODY }", "if(a>b)"),
        ("if (c) d(); else if (a > b) { BODY }", "if(a>b)"),
        ("while (a > b) { BODY }", "while(a>b)"),
        ("do { BODY } while (a > b);", "do while(a>b);"),
        (
            "for (let i = 0; i < n; i++) { BODY }",
            "for(let i=0;i<n;i++)",
        ),
        ("for (const a of b + c) { BODY }", "for(const a of b+c)"),
        ("switch (a + b) { case 1: BODY }", "switch(a+b){"),
        ("switch (a) { case b + c: { BODY } }", "case b+c:"),
        ("try { BODY } catch ({ a = 1 }) { BODY }", "catch({a=1})"),
        ("function f(a = 1) { BODY }", "function f(a=1)"),
        (
            "const f = useMemo((a = 1) => { BODY }, [b + c]);",
            "const f=useMemo((a=1)=>,[b+c]);",
        ),
        (
            "class A extends b(1) { m() { BODY } }",
            "class A extends b(1)",
        ),
        ("class A { static m(a = 1) { BODY } }", "static m(a=1)"),
        ("class A { a = [1, () => { BODY }]; }", "a=[1,()=>];"),
        ("@d(1 + 2) class A { b() { BODY } }", "@d(1+2)class A"),
        ("class A { @d(1 + 2) b() { BODY } }", "@d(1+2)b()"),
    ] {
        let one = header(typescript(&before.replace("BODY", "x = 1;")), statement);
        let other = typescript(&before.replace("BODY", "y = f(a + 1, '  // ');"));
        assert_eq!(one, header(other, statement), "{before}");
    }
}

#[test]
fn a_block_has_its_header_and_its_whole_body() {
    let block = |keys: Vec<MutantKey>| -> Vec<(String, String)> {
        let keys = keys.into_iter().filter(|key| key.mutator == Mutator::Block);
        keys.map(|key| (key.statement, key.original)).collect()
    };
    let pair = |one: &str, other: &str| (one.to_string(), other.to_string());
    // A body of one statement takes the same place as that statement.
    assert_eq!(
        block(python("def f(a):\n    '''Doc.'''\n    for b in a: b()\n")),
        [pair("def f(a):", "for b in a:b()")]
    );
    assert_eq!(
        block(python(
            "def f(a):\n    def g():\n        # why\n        b()\n        return  2\n"
        )),
        [
            pair("def f(a):", "def g():b()return 2"),
            pair("def g():", "b()return 2")
        ]
    );
    assert_eq!(
        block(typescript(
            "function f(a) {\n  if (a) { b(); } else { b(); }\n  try { c(); } finally { c(); }\n}"
        )),
        [
            pair(
                "function f(a)",
                "{if(a){b();}else{b();}try{c();}finally{c();}}"
            ),
            pair("if(a)", "{b();}"),
            pair("if(a)else", "{b();}"),
            pair("try", "{c();}"),
            pair("finally", "{c();}"),
        ]
    );
    assert_eq!(
        block(typescript(
            "class A { static { a(); } b = () => { c(); }; }"
        )),
        [pair("static", "{a();}"), pair("b=()=>;", "{c();}")]
    );
}

#[test]
fn the_innermost_statement_counts() {
    let source = "def f(a):\n    if a: b = 1; c = a + 1\n    c += lambda: a - 1\n";
    let keys = python(source);
    assert_eq!(
        statements(&keys, Mutator::Arithmetic),
        ["c=a+1", "c+=lambda:a-1"]
    );
    assert_eq!(statements(&keys, Mutator::Assignment), ["c+=lambda:a-1"]);
    let keys = typescript("function f(a) { if (a) b = a + 1; else c = a => a - 1; return a * 2 }");
    assert_eq!(
        statements(&keys, Mutator::Arithmetic),
        ["b=a+1;", "c=a=>a-1;", "return a*2"]
    );
}

#[test]
fn the_same_statement_twice_gets_occurrence_1_and_2_of_2() {
    for keys in [
        python("def f():\n    a += 1\n    b()\n    a += 1\ndef g():\n    a += 1\n"),
        typescript("function f() { a += 1; b(); a += 1; }\nfunction g() { a += 1; }"),
    ] {
        let numbers = |function: &str| -> Vec<(u32, u32)> {
            let keys = keys.iter().filter(|key| key.function == function);
            let keys = keys.filter(|key| key.mutator == Mutator::Assignment);
            let keys = keys.filter(|key| key.replacement.contains("-="));
            keys.map(|key| (key.occurrence, key.of)).collect()
        };
        assert_eq!(numbers("f"), [(1, 2), (2, 2)]);
        assert_eq!(numbers("g"), [(1, 1)]);
    }
    // Twice in one statement is the same.
    let keys = python("a = f(b + c, b + c)\n");
    let swaps: Vec<_> = (keys.iter().filter(|key| key.replacement == "b-c"))
        .map(|key| (key.occurrence, key.of))
        .collect();
    assert_eq!(swaps, [(1, 2), (2, 2)]);
}

#[test]
fn deleting_one_of_two_equal_statements_matches_neither() {
    let of = |keys: Vec<MutantKey>| -> Vec<MutantKey> {
        let keys = keys
            .into_iter()
            .filter(|key| key.statement.starts_with("a+="));
        keys.collect()
    };
    for (before, after) in [
        (
            python("def f():\n    a += 1\n    b()\n    a += 1\n"),
            python("def f():\n    b()\n    a += 1\n"),
        ),
        (
            typescript("function f() { a += 1; b(); a += 1; }"),
            typescript("function f() { b(); a += 1; }"),
        ),
    ] {
        let (before, after) = (of(before), of(after));
        assert!(after.iter().all(|key| (key.occurrence, key.of) == (1, 1)));
        assert_eq!(before.len(), 2 * after.len());
        none_in_both(&before, &after);
    }
}

#[test]
fn white_space_in_a_text_counts() {
    for (one, other) in [
        ("a = f(\"a b\", 1)\n", "a = f(\"ab\", 1)\n"),
        ("a = f('''a # b''', 1)\n", "a = f('''a''', 1)\n"),
        ("a = f(f\"{b} ,)\", 1)\n", "a = f(f\"{b},)\", 1)\n"),
        (
            "a = f(f'{b + \"c  d\"}', 1)\n",
            "a = f(f'{b + \"c d\"}', 1)\n",
        ),
    ] {
        none_in_both(&python(one), &python(other));
    }
    for (one, other) in [
        ("a = f(\"a b\", 1);", "a = f(\"ab\", 1);"),
        ("a = f('a // b', 1);", "a = f('a', 1);"),
        ("a = f(`${b} ,)`, 1);", "a = f(`${b},)`, 1);"),
        ("a = f(/a b\"/, 1);", "a = f(/ab\"/, 1);"),
        (
            "a = <p title=\"a b\">{1}</p>;",
            "a = <p title=\"ab\">{1}</p>;",
        ),
    ] {
        none_in_both(&typescript(one), &typescript(other));
    }
    // Of what takes its place too.
    let replaced = |keys: Vec<MutantKey>, text: &str| {
        let has = keys.iter().any(|key| key.replacement.contains(text));
        assert!(has, "{text}: {keys:#?}");
    };
    replaced(python("a = b + 'c  #  d'\n"), "b-'c  #  d'");
    replaced(typescript("a = b * 'c  //  d';"), "b/'c  //  d'");
    replaced(typescript("a = b * /c  ' d/g;"), "b//c  ' d/g");
}

#[test]
fn a_long_text_is_cut_and_ends_with_its_digest() {
    let long = "b".repeat(300);
    for (keys, end) in [
        (python(&format!("a = {long}1 + 1\n")), ""),
        (typescript(&format!("a = {long}1 + 1;")), ";"),
    ] {
        let whole = format!("a={long}1+1{end}");
        let digest = sha2::Sha256::digest(whole.as_bytes());
        let digest: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
        let expected = format!("a={} ... sha256:{digest}", "b".repeat(118));
        assert_eq!(keys[0].statement, expected);
    }
    let exact = "é".repeat(198);
    assert_eq!(
        python(&format!("{exact}=1\n"))[0].statement,
        format!("{exact}=1")
    );
    assert!(
        python(&format!("{exact}a=1\n"))[0]
            .statement
            .starts_with(&format!("{} ... sha256:", "é".repeat(120)))
    );
}

#[test]
fn every_mutant_has_a_statement() {
    for source in [
        "@a(1) export class A { @b(2) static c = 3; @d(4) accessor e = 5; [f + 6]() {} }",
        "@a(1) export default class { @b(2) public static c = 3; }",
        "export default class A { constructor(@a(1) private b = 2) { c(); } }",
        "export default () => { return 1 + 2; };",
        "export const a = { get b() { return 1 + 2; }, [c + 3]: class { d = 4; } };",
        "namespace A { export const b = 1 + 2; }",
        "a: for (;;) { if (b) continue a; else if (c) break a; else d(); }",
        "switch (a) { case 1: default: b(2); }",
        "export = a + 1;",
    ] {
        let keys = keys_in(source, TypeScript, Path::new("a.ts"));
        assert!(!keys.is_empty(), "{source}");
        let empty = keys.iter().find(|key| key.statement.is_empty());
        assert!(empty.is_none(), "{source}: {empty:#?}");
    }
}

#[test]
fn only_what_is_selected_is_chosen() {
    let source = "a = b + c\nd = (e\n    + f)\n";
    let mutants = found(source, Python, Path::new("a.py"));
    let chosen = |selection: &Selection| -> Vec<u32> {
        let chosen = selection.choose(source, Python, &mutants).unwrap();
        chosen.iter().map(|m| m.id).collect()
    };
    let all: Vec<u32> = mutants.iter().map(|m| m.id).collect();
    let on = |line: u32| -> Vec<u32> {
        let on = mutants.iter().filter(|m| m.line == line);
        on.map(|m| m.id).collect()
    };
    let lines = |ranges: &[(u32, u32)]| Selection {
        lines: Some(ranges.iter().map(|&(from, to)| from..=to).collect()),
        only: None,
    };
    assert_eq!(chosen(&Selection::default()), all);
    assert_eq!(chosen(&lines(&[(2, 2)])), on(2));
    assert_eq!(chosen(&lines(&[(1, 1), (2, 9)])), all);
    // One belongs to its first line.
    assert!(chosen(&lines(&[(3, 3)])).is_empty());
    assert!(chosen(&lines(&[])).is_empty());

    let keys = keys(source, Python, &mutants).unwrap();
    let mut selection = Selection {
        lines: None,
        only: Some(BTreeSet::from([keys[0].clone(), keys[12].clone()])),
    };
    assert_eq!(chosen(&selection), [all[0], all[12]]);
    selection.lines = lines(&[(1, 1)]).lines;
    assert_eq!(chosen(&selection), [all[0]]);
}

fn sample_files(folder: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sample_files(&path, files);
        } else if Language::of(&path).is_some() {
            files.push(path);
        }
    }
}

#[test]
fn keys_are_unique_in_every_sample_file() {
    let mut files = Vec::new();
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/projects");
    sample_files(&folder, &mut files);
    assert!(files.len() > 50);
    for path in files {
        let source = std::fs::read_to_string(&path).unwrap();
        let keys = keys_in(&source, Language::of(&path).unwrap(), &path);
        let unique: HashSet<&MutantKey> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len(), "{}", path.display());
        let has_statement = keys.iter().all(|key| !key.statement.is_empty());
        assert!(has_statement, "{}", path.display());
    }
}

#[test]
fn a_key_is_the_same_after_it_was_saved() {
    let keys = python("a = f(\"a b\", 1)\n");
    let text = serde_json::to_string(&keys).unwrap();
    let back: Vec<MutantKey> = serde_json::from_str(&text).unwrap();
    assert_eq!(back, keys);
}
