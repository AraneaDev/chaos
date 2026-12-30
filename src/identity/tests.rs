use super::*;
use crate::find::FindOptions;
use crate::{php, python, rust, typescript};
use Language::{Php, Python, Rust, TypeScript};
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
        Php => php::find::find_mutants(source, path, &options),
        Rust => rust::find::find_mutants(source, &options),
    };
    let found = found.unwrap_or_else(|error| panic!("{error} in {source}"));
    found.mutants
}

fn keys_in(source: &str, language: Language, path: &Path) -> Vec<MutantKey> {
    let mutants = found(source, language, path);
    let keys = keys(source, path, language, &mutants).unwrap();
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

fn php(source: &str) -> Vec<MutantKey> {
    keys_of(&format!("<?php\n{source}"), Php)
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

    let function =
        "function total($price, $rate) {\n  if ($price > 1) { return $price * $rate; }\n}\n";
    let moved = format!(
        "{}function other($a) {{ return $a + 1; }}\n{function}",
        "\n".repeat(10)
    );
    let mut after = php(&moved);
    after.retain(|key| key.function == "total");
    assert_eq!(php(function), after);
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
    for (before, after) in [
        (
            "$total=$price*( 1+$rate );  // net\n",
            "$total = $price * ( # net\n  /* of one */\n  1 + $rate\n);\n",
        ),
        (
            "$total=scale($price,1+$rate );\n",
            "$total = scale(\n  $price, // net\n  1 + $rate,\n);\n",
        ),
        (
            "$x = ['a'=>1,2=>[2,3],3=>fn($d)=>(int)$d.'a'];\n",
            "$x = [\n  'a' => 1,\n  2 => [\n    2,\n    3,\n  ],\n  3 => fn($d) => (int) $d . 'a',\n];\n",
        ),
        (
            "$x = match($a){1,2=>$b+1,default=>$c?->d()};\n",
            "$x = match ($a) {\n  1, 2 => $b + 1, // two\n  default => $c?->d(),\n};\n",
        ),
    ] {
        assert_eq!(php(before), php(after), "{before}");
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
    none_in_both(
        &php("$total = $price * (1 + $rate);\n"),
        &php("$total = $price * (1 + $rate) + $fee;\n"),
    );
    none_in_both(&php("$a = $b + $c;\n"), &php("$d = $b + $c;\n"));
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
        ("do { BODY } while (a > b);", "do while(a>b)"),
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
            "const f=useMemo((a=1)=>,[b+c])",
        ),
        (
            "class A extends b(1) { m() { BODY } }",
            "class A extends b(1)",
        ),
        ("class A { static m(a = 1) { BODY } }", "static m(a=1)"),
        ("class A { a = [1, () => { BODY }]; }", "a=[1,()=>]"),
        ("@d(1 + 2) class A { b() { BODY } }", "@d(1+2)class A"),
        ("class A { @d(1 + 2) b() { BODY } }", "@d(1+2)b()"),
    ] {
        let one = header(typescript(&before.replace("BODY", "x = 1;")), statement);
        let other = typescript(&before.replace("BODY", "y = f(a + 1, '  // ');"));
        assert_eq!(one, header(other, statement), "{before}");
    }
    for (before, statement) in [
        ("if ($a > $b) { BODY } else { BODY }", "if($a>$b)"),
        ("if ($c) d(); elseif ($a > $b) { BODY }", "elseif($a>$b)"),
        ("if ($c) d(); else if ($a > $b) { BODY }", "if($a>$b)"),
        (
            "if ($a > $b): BODY elseif ($c): BODY else: BODY endif;",
            "if($a>$b)",
        ),
        (
            "if ($c): BODY elseif ($a > $b): BODY else: BODY endif;",
            "elseif($a>$b)",
        ),
        ("while ($a > $b) { BODY }", "while($a>$b)"),
        ("while ($a > $b): BODY endwhile;", "while($a>$b)"),
        ("do { BODY } while ($a > $b);", "do while($a>$b)"),
        (
            "for ($i = 0; $i < $n; $i++) { BODY }",
            "for($i=0;$i<$n;$i++)",
        ),
        ("foreach ($b + $c as $a) { BODY }", "foreach($b+$c as $a)"),
        ("switch ($a + $b) { case 1: BODY }", "switch($a+$b)"),
        ("switch ($a) { case $b + $c: BODY }", "case $b+$c"),
        (
            "$f = array_map(function ($a) use ($g) { BODY }, [$b + $c]);",
            "$f=array_map(function($a)use($g),[$b+$c])",
        ),
        (
            "$f = match ($a + 1) { 1 => g(function () { BODY }) };",
            "$f=match($a+1)",
        ),
    ] {
        let one = header(php(&before.replace("BODY", "$x = 1;")), statement);
        let other = php(&before.replace("BODY", "$y = f($a + 1, '  // ');"));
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
        [pair("def f(a):", "for b in a:>b()")]
    );
    assert_eq!(
        block(python(
            "def f(a):\n    def g():\n        # why\n        b()\n        return  2\n"
        )),
        [
            pair("def f(a):", "def g():>b();return 2"),
            pair("def g():", "b();return 2")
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
        [pair("static", "{a();}"), pair("b=()=>", "{c();}")]
    );
    assert_eq!(
        block(php(
            "function f($a) {\n  if ($a) { b(); } elseif ($c) { b(); } else { b(); }\n  try { c(); } finally { c(); }\n}"
        )),
        [pair(
            "function f($a)",
            "{if($a){b();}elseif($c){b();}else{b();}try{c();}finally{c();}}"
        ),]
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
        ["b=a+1", "c=a=>a-1", "return a*2"]
    );
    let keys = php(
        "function f($a) { if ($a) $b = $a + 1; else $c = fn($a) => $a - 1; return match ($a) { 1 => $a / 2, default => $a * 2 }; }",
    );
    assert_eq!(
        statements(&keys, Mutator::Arithmetic),
        ["$b=$a+1", "$c=fn($a)=>$a-1", "1=>$a/2", "default=>$a*2"]
    );
}

#[test]
fn the_same_statement_twice_gets_occurrence_1_and_2_of_2() {
    for keys in [
        python("def f():\n    a += 1\n    b()\n    a += 1\ndef g():\n    a += 1\n"),
        typescript("function f() { a += 1; b(); a += 1; }\nfunction g() { a += 1; }"),
        php("function f() { $a += 1; b(); $a += 1; }\nfunction g() { $a += 1; }"),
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
            .filter(|key| key.statement.trim_start_matches('$').starts_with("a+="));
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
        (
            php("function f() { $a += 1; b(); $a += 1; }"),
            php("function f() { b(); $a += 1; }"),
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
    for (one, other) in [
        ("$a = f(\"a b\", 1);", "$a = f(\"ab\", 1);"),
        ("$a = f('a // b', 1);", "$a = f('a', 1);"),
        ("$a = f(\"$b ,)\", 1);", "$a = f(\"$b,)\", 1);"),
        ("$a = f(\"{$b['c']} d\", 1);", "$a = f(\"{$b['c']}d\", 1);"),
        (
            "$a = f(<<<X\n  a b\n  X, 1);",
            "$a = f(<<<X\n  ab\n  X, 1);",
        ),
    ] {
        none_in_both(&php(one), &php(other));
    }
    // Of what takes its place too.
    let replaced = |keys: Vec<MutantKey>, text: &str| {
        let has = keys.iter().any(|key| key.replacement.contains(text));
        assert!(has, "{text}: {keys:#?}");
    };
    replaced(python("a = b + 'c  #  d'\n"), "b-'c  #  d'");
    replaced(typescript("a = b * 'c  //  d';"), "b/'c  //  d'");
    replaced(typescript("a = b * /c  ' d/g;"), "b//c  ' d/g");
    replaced(php("$a = $b * f('c  #  d');"), "$b/f('c  #  d')");
    replaced(php("$a = $b * f(\"c  $d\");"), "$b/f(\"c  $d\")");
}

#[test]
fn a_long_text_is_cut_and_ends_with_its_digest() {
    let long = "b".repeat(300);
    for keys in [
        python(&format!("a = {long}1 + 1\n")),
        typescript(&format!("a = {long}1 + 1;")),
    ] {
        let whole = format!("a={long}1+1");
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
fn every_mutant_of_php_has_a_statement() {
    for source in [
        "<?php #[A(1)] final class A { #[B(2)] public int $a = 3; const C = 4; function f() { return $this->a + 5; } }",
        "<?php namespace A; function f() { return 1 + 2; }",
        "<?php namespace A { function f() { return 1 + 2; } }",
        "<?php $a = new class($b + 1) { public function c() { return 1 + 2; } };",
        "<?php enum A: int { case B = 1; public function c() { return $this->value + 2; } }",
        "<?php class A { public int $p { get => $this->q + 1; set(int $v) { $this->q = $v + 2; } } private int $q = 0; }",
        "<?php class A { function __construct(private int $a = 1) { b(); } }",
        "<?php while (a()) { if (b()) continue; elseif (c()) break; else d(); }",
        "<?php switch ($a) { case 1: default: b(2); }",
        "<p><?= $a + 1 ?></p>\n<?php if ($a > 1): ?>\n<b>'</b>\n<?php endif ?>\n",
        "<?php static fn() => throw new E(1 + 2);",
        "<?php f(1 + 2); __halt_compiler(); it's { data",
    ] {
        let keys = keys_in(source, Php, Path::new("a.php"));
        assert!(!keys.is_empty(), "{source}");
        let empty = keys.iter().find(|key| key.statement.is_empty());
        assert!(empty.is_none(), "{source}: {empty:#?}");
    }
}

#[test]
fn php_reads_the_same_when_only_the_layout_differs() {
    let equal = [
        ("$a=$b+$c;", "$a = $b  +  $c; // why\n"),
        ("f($a,$b);", "f(\n  $a, // one\n  $b, # two\n);\n"),
        ("$x=[$a,$b];", "$x = [\n  $a,\n  $b,\n];"),
        ("[$a,,$b]=$c;", "[$a, , $b] = $c;"),
        ("a(); b() ?>", "a(); b();"),
        ("a() ?><?php b();", "a(); b();"),
        ("if ($a) { b(); };", "if ($a) {\n  b();\n}"),
        ("for (;;) a();", "for (; ; )\n  a();"),
        ("for (;;);", "for (;;)\n  ;"),
        ("$x = $a ? .5 : 1;", "$x = $a?.5:1;"),
        ("$x = $a ?: 1;", "$x = $a ? : 1;"),
        ("$x = (int)$a;", "$x = ( int ) $a;"),
        ("$x = - -$a;", "$x = - - $a;"),
        ("$x = $a . 'b';", "$x = $a.'b';"),
        ("$x = \"a{$b}c\";", "$x =  \"a{$b}c\" ;"),
        (
            "class A { public $a = 1; function b(): int { return 1; } }",
            "class A\n{\n  public $a = 1;\n\n  function b(): int\n  {\n    return 1;\n  }\n}",
        ),
        ("use A\\{B, C};", "use A\\{\n  B,\n  C,\n};"),
        // Brackets around the value of a statement.
        ("$x = ($a + $b);", "$x = $a + $b;"),
        ("$x = $y = ($a);", "$x = $y = $a;"),
        ("$x = ($y = ($a));", "$x = $y = $a;"),
        ("$x .= (\n  $a\n  . 'b'\n);", "$x .= $a . 'b';"),
        (
            "function f() { return ($a); }",
            "function f() { return $a; }",
        ),
        ("throw (new A());", "throw new A();"),
        ("f(fn($a) => ($b));", "f(fn($a) => $b);"),
        (
            "class A { const B = (1 + 2); }",
            "class A { const B = 1 + 2; }",
        ),
        ("static $a = (1);", "static $a = 1;"),
    ];
    let other = [
        ("$x = $a + +$b;", "$x = $a++; $b;"),
        ("$x = - -$a;", "$x = --$a;"),
        ("$x = $a < $b;", "$x = $a << $b;"),
        ("$x = $a <=> $b;", "$x = $a <= $b;"),
        ("$x = $a ?-> b;", "$x = $a -> b;"),
        ("if ($a) { b(); } c();", "if ($a) { b(); c(); }"),
        ("if ($a); b();", "if ($a) b();"),
        ("while ($a); { b(); }", "while ($a) { b(); }"),
        ("for (;$a;);", "for ($a;;);"),
        ("[, $a] = $b;", "[$a] = $b;"),
        ("$x = 'a  b';", "$x = 'a b';"),
        ("$x = \"a $b\";", "$x = \"a$b\";"),
        ("a(); ?> b <?php c();", "a(); ?> d <?php c();"),
        ("$x = <<<X\n  a\n  X;", "$x = <<<X\n   a\n  X;"),
        ("$x = <<<X\n  $a\n  X;", "$x = <<<'X'\n  $a\n  X;"),
        ("$x = $a and $b;", "$x = ($a and $b);"),
        ("$x = ($a + $b) * $c;", "$x = $a + $b * $c;"),
        ("$x = $a * ($b + $c);", "$x = $a * $b + $c;"),
        ("$x = ($a)->b;", "$x = $a->b;"),
        ("$x = (fn() => $a)();", "$x = fn() => $a();"),
        ("$x = new A;", "$x = newA;"),
    ];
    let php = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        let tagged = |text: &str| format!("<?php {text}");
        pairs.iter().map(|(a, b)| (tagged(a), tagged(b))).collect()
    };
    let (equal, other) = (php(&equal), php(&other));
    let equal: Vec<_> = equal.iter().map(|(a, b)| (&**a, &**b)).collect();
    let other: Vec<_> = other.iter().map(|(a, b)| (&**a, &**b)).collect();
    check_pairs(Php, "a.php", &equal, &other);
}

#[test]
fn only_what_is_selected_is_chosen() {
    let source = "a = b + c\nd = (e\n    + f)\n";
    let path = Path::new("a.py");
    let mutants = found(source, Python, path);
    let chosen = |subset: &Subset| -> Vec<u32> {
        let chosen = subset.choose(source, path, Python, &mutants).unwrap();
        chosen.iter().map(|m| m.id).collect()
    };
    let all: Vec<u32> = mutants.iter().map(|m| m.id).collect();
    let on = |line: u32| -> Vec<u32> {
        let on = mutants.iter().filter(|m| m.line == line);
        on.map(|m| m.id).collect()
    };
    let lines = |ranges: &[(u32, u32)]| Subset {
        lines: Some(ranges.iter().map(|&(from, to)| from..=to).collect()),
        only: None,
        ..Default::default()
    };
    assert_eq!(chosen(&Subset::default()), all);
    assert_eq!(chosen(&lines(&[(2, 2)])), on(2));
    assert_eq!(chosen(&lines(&[(1, 1), (2, 9)])), all);
    // One belongs to its first line.
    assert!(chosen(&lines(&[(3, 3)])).is_empty());
    assert!(chosen(&lines(&[])).is_empty());

    let keys = keys(source, path, Python, &mutants).unwrap();
    let mut subset = Subset {
        lines: None,
        only: Some(BTreeSet::from([keys[0].clone(), keys[12].clone()])),
        ..Default::default()
    };
    assert_eq!(chosen(&subset), [all[0], all[12]]);
    subset.lines = lines(&[(1, 1)]).lines;
    assert_eq!(chosen(&subset), [all[0]]);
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

/// The whole of a file without layout.
fn text_of(source: &str, language: Language, path: &str) -> String {
    let path = Path::new(path);
    let mut code = match language {
        Python => python::statements::read(source),
        TypeScript => typescript::statements::read(source, path),
        Php => php::statements::read(source),
        Rust => rust::statements::read(source),
    }
    .unwrap_or_else(|| panic!("not valid: {source}"));
    sort(&mut code.pieces);
    let all = Span {
        start: 0,
        end: source.len(),
    };
    without_layout(source, all, &code.pieces, false)
}

fn check_pairs(language: Language, path: &str, equal: &[(&str, &str)], other: &[(&str, &str)]) {
    let mut wrong = Vec::new();
    for (pairs, is_equal) in [(equal, true), (other, false)] {
        for (one, two) in pairs {
            let texts = [one, two].map(|source| text_of(source, language, path));
            if (texts[0] == texts[1]) != is_equal {
                wrong.push(format!("{is_equal}: {one:?} {two:?} {texts:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn python_reads_the_same_when_only_the_layout_differs() {
    let equal = [
        ("a=b+c", "a = b  +  c  # why\n"),
        ("f(a,b)", "f(\n    a,  # one\n    b,\n)\n"),
        ("x=[a,b]", "x = [\n    a,\n    b,\n]"),
        ("x={a:b}", "x = {\n  a: b,\n}"),
        ("x = (a,)", "x = (\n    a,\n)"),
        ("x = (a, b)", "x = (a, b,)"),
        ("x = ((a), b)", "x = (\n (a),\n b,)"),
        ("a[b, c]", "a[b, c,]"),
        ("from a import (b)", "from a import (\n    b,\n)"),
        ("def f(a): pass", "def f(\n    a,\n):\n    pass"),
        ("with (a as b): c", "with (\n    a as b,\n):\n    c"),
        ("a = b + \\\n    c", "a = b + c"),
        ("a = b + \\\r\n    c\r\n", "a = b + c\n"),
        (
            "if a: b(); c()",
            "if a:\n\n        b()\n        # why\n        c()\n",
        ),
        ("a(); b();", "a()\nb()"),
        ("if a:\n  b()\nc()", "if a:\n\tb()\n\n\nc()"),
        ("x = - -a", "x = --a"),
        ("x = 1if a else b", "x = 1 if a else b"),
        ("@d\ndef f(): pass", "@d  # why\n\n\ndef f():\n    pass"),
        (
            "match a:\n case (b): c",
            "match a:\n  case (\n   b\n  ):\n    c",
        ),
        ("x = f'{a}' 'b'", "x = f'{a}'\\\n  'b'"),
    ];
    let other = [
        ("x = (a + b,)", "x = (a + b)"),
        ("x = ((a),)", "x = ((a))"),
        ("x = a,", "x = a"),
        ("a[b + 1,]", "a[b + 1]"),
        ("a[b:c,]", "a[b:c]"),
        ("for (a,) in b: c", "for (a) in b: c"),
        ("f((a,))", "f((a))"),
        ("f((a,),)", "f((a),)"),
        ("x = f'{(a,)}'", "x = f'{(a)}'"),
        ("match a:\n case (b,): c", "match a:\n case (b): c"),
        ("if a:\n  b()\n  c()", "if a:\n  b()\nc()"),
        (
            "if a:\n  if b:\n    c()\n    d()",
            "if a:\n  if b:\n    c()\n  d()",
        ),
        (
            "if a:\n  if b:\n    c()\nd()",
            "if a:\n  if b:\n    c()\n  d()",
        ),
        (
            "for a in b:\n  if c: d\n  else: e",
            "for a in b:\n  if c: d\nelse: e",
        ),
        ("a\n(b)", "a(b)"),
        ("a\n[b]", "a[b]"),
        ("a\n-b", "a - b"),
        ("if a: {b}", "if a: b"),
        ("if a:\n  b\nd", "if a: b < d"),
        ("return_a = 1", "return_ = a = 1"),
        ("not_a", "not a"),
        ("x = a if b else c", "x = aif if b else c"),
        ("x = 'a' 'b'", "x = 'ab'"),
        ("x = '' 'b' ''", "x = '''b'''"),
        ("x = f'{a }'", "x = f'{a}'"),
        ("x = f'{a = }'", "x = f'{a=}'"),
        ("x = 'a  b'", "x = 'a b'"),
        ("x = 'a\\\n  b'", "x = 'a\\\nb'"),
        ("x = rb'a'", "x = b'a'"),
        ("x = a // b", "x = a / b"),
        ("x = a ** b", "x = a * b"),
        ("f(*a)", "f(**a)"),
        ("x = a < -b", "x = a << b"),
    ];
    check_pairs(Python, "a.py", &equal, &other);
}

#[test]
fn typescript_reads_the_same_when_only_the_layout_differs() {
    let equal = [
        ("a=b+c", "a = b  +  c; // why\n"),
        ("f(a,b)", "f(\n  a, // one\n  b,\n);\n"),
        ("x=[a,b]", "x = [\n  a,\n  b,\n];"),
        ("a(b)", "a\n(b)"),
        ("a()\nb()", "a(); b();"),
        ("return_(a)\n;[b].c()", "return_(a);\n[b].c();\n"),
        ("function f() { return }", "function f() {\n  return;\n}"),
        (
            "function f() { return a }",
            "function f() {\n  return a;\n}",
        ),
        ("const a = () => { b() }", "const a = () => {\n  b();\n};"),
        ("if (a) { b };", "if (a) {\n  b;\n}"),
        ("if (a) b\nelse c", "if (a) b;\nelse c;"),
        ("do a\nwhile (b)\nc", "do a; while (b); c;"),
        ("do { a } while (b) c", "do {\n  a;\n} while (b);\nc;"),
        ("for (;;) a", "for (; ; ) a;"),
        ("for (;;);", "for (;;)\n  ;"),
        ("a\n++b", "a; ++b"),
        (
            "class A { a = 1\nb = 2; c() {}; d }",
            "class A {\n  a = 1;\n  b = 2;\n  c() {}\n  d;\n}",
        ),
        (
            "class A { a(): void\na(b?: c) {} }",
            "class A {\n  a(): void;\n  a(b?: c) {}\n}",
        ),
        (
            "interface A { a: b, c: d }",
            "interface A {\n  a: b; // why;\n  c: d;\n}",
        ),
        ("type A = { a: b }", "type A = {\n  a: b;\n};"),
        ("import { a } from 'b'", "import {\n  a,\n} from 'b';"),
        ("export { a }", "export { a, };"),
        ("export default a", "export default a;"),
        ("export const a = 1", "export const a = 1;"),
        ("declare function f(): void", "declare function f(): void;"),
        ("'use strict'\na", "'use strict';\na;"),
        ("x = a ? .5 : 1", "x = a?.5:1"),
        ("x = - -a", "x = - - a"),
        ("let a: A<B<C>>", "let a: A<B<C> >;"),
        ("let a:A<B>=c", "let a: A<B> = c;"),
        ("x = a as const", "x = a  as\n const;"),
        (
            "switch (a) { case b: c\ndefault: d }",
            "switch (a) {\n  case b:\n    c;\n  default:\n    d;\n}",
        ),
        ("x = `a${b+c}`", "x = `a${b+c}`;"),
        ("x = <p>a {b}</p>", "x = <p>\n  a {b}\n</p>;"),
        ("x = <p>a b</p>", "x = <p>\n  a\n\n  b\n</p>;"),
        ("x = <p a={b}><q/></p>", "x = <p\n a={b}\n>\n  <q />\n</p>"),
    ];
    let other = [
        ("f(a! == b, c + 1)", "f(a !== b, c + 1)"),
        ("f(a! = b)", "f(a != b)"),
        ("f(a++ + b, c + 1)", "f(a + ++b, c + 1)"),
        ("x = a + +b", "x = a++\nb"),
        ("x = a - -b", "x = a--\nb"),
        ("x = - -a", "x = --a"),
        ("x = a ? .5 : 1", "x = a?.b"),
        ("x = a < b", "x = a << b"),
        ("function f() { return\na }", "function f() { return a }"),
        ("a\n++b", "a++\nb"),
        ("a\nb", "a(b)"),
        ("if (a) { b() } c()", "if (a) { b(); c() }"),
        ("if (a); b()", "if (a) b()"),
        ("while (a); { b() }", "while (a) { b() }"),
        ("for (;;) a", "for (a;;) ;"),
        ("for (a;;);", "for (;a;);"),
        ("x = [,]", "x = []"),
        ("x = [a,,]", "x = [a,]"),
        ("x = [,a]", "x = [a]"),
        ("x = () => { a }", "x = () => ({ a })"),
        ("x = 'a  b'", "x = 'a b'"),
        ("x = `a ${b}`", "x = `a${b}`"),
        ("x = /a b/", "x = /ab/"),
        ("x = /a/g", "x = /a/"),
        ("x = a / b / c", "x = a / /b/ / c"),
        ("typeof a", "typeofa"),
        ("class A { static a }", "class A { static\n;a }"),
        ("class A { get\n;a() {} }", "class A { get a() {} }"),
        ("class A { 'a b' = 1 }", "class A { 'ab' = 1 }"),
        ("x = <p>Hello {a + b}</p>", "x = <p>Hello{a + b}</p>"),
        ("x = <p>{a + b} a - b</p>", "x = <p>{a + b} a-b</p>"),
        ("x = <p>({a + b}, )</p>", "x = <p>({a + b})</p>"),
        ("x = <p>a  b</p>", "x = <p>a b</p>"),
        ("x = <p>a, b;</p>", "x = <p>a, b</p>"),
        ("x = <p>a // b</p>", "x = <p>a</p>"),
        ("x = <p> </p>", "x = <p></p>"),
        ("x = <p>{a} {b}</p>", "x = <p>{a}\n{b}</p>"),
        ("x = <p a='b  c' />", "x = <p a='b c' />"),
    ];
    check_pairs(TypeScript, "a.tsx", &equal, &other);
    // Of these the kind of file decides what they are.
    check_pairs(
        TypeScript,
        "a.ts",
        &[
            ("x = <A>b", "x = < A > b;"),
            ("x = <A,>(a: A) => a", "x = <A>(a: A) => a"),
        ],
        &[("x = <A>b", "x = b")],
    );
    check_pairs(
        TypeScript,
        "a.js",
        &[("x = a<b>(c)", "x = a < b > (c);")],
        &[("x = <p>a</p>", "x = <p> a</p>")],
    );
}

#[test]
fn another_meaning_is_another_key() {
    let block = |source: &str, language: Language| -> Vec<MutantKey> {
        let mut keys = keys_of(source, language);
        keys.retain(|key| key.mutator == Mutator::Block && key.function == "f");
        assert!(!keys.is_empty(), "{source}");
        keys
    };
    none_in_both(
        &block("def f(a):\n  if a:\n    b()\n    c()\n", Python),
        &block("def f(a):\n  if a:\n    b()\n  c()\n", Python),
    );
    none_in_both(&python("x = (a + b,)"), &python("x = (a + b)"));
    none_in_both(&python("a[b + 1,]"), &python("a[b + 1]"));
    for (one, other) in [
        ("f(a! == b, c + 1)", "f(a !== b, c + 1)"),
        ("f(a++ + b, c + 1)", "f(a + ++b, c + 1)"),
        ("x = <p>Hello {a + b}</p>", "x = <p>Hello{a + b}</p>"),
        ("x = <p>{a + b} a - b</p>", "x = <p>{a + b} a-b</p>"),
    ] {
        none_in_both(&typescript(one), &typescript(other));
    }
    assert_eq!(typescript("x = a + b"), typescript("x = a + b;"));
    // Also in what takes the place of a part.
    let replaced = |source: &str, language| -> Vec<String> {
        let keys = keys_of(source, language).into_iter();
        keys.map(|key| key.replacement).collect()
    };
    let has = |texts: &[String], text: &str| {
        assert!(texts.iter().any(|t| t == text), "{text}: {texts:#?}");
    };
    has(&replaced("x = a + (b,)", Python), "a-(b,)");
    has(
        &replaced("x = a * <p>b, c </p>", TypeScript),
        "a/<p>b, c </p>",
    );
    has(
        &replaced("x = a * f(() => { b  })", TypeScript),
        "a/f(()=>{b;})",
    );
}

#[test]
fn brackets_around_the_value_of_a_python_statement_are_layout() {
    let equal = [
        ("x = (a + b)", "x = a + b"),
        ("x = (\n    a\n    + b  # why\n)", "x = a + b"),
        ("x = ((a))", "x = a"),
        ("x = y = (a)", "x = y = a"),
        ("x: int = (a)", "x: int = a"),
        ("x += (a)", "x += a"),
        ("x = ('a'\n     'b')", "x = 'a' 'b'"),
        ("x = ((a, b))", "x = (a, b)"),
        ("x = (yield)", "x = yield"),
        ("def f():\n  return (a)", "def f():\n  return a"),
        ("assert (a)", "assert a"),
        ("assert (a), (\n    'b'\n)", "assert a, 'b'"),
        ("(a.b())", "a.b()"),
        ("if (a): b\nelif (c): d", "if a: b\nelif c: d"),
        ("while (a): (b)", "while a: b"),
        ("for a in (b): c", "for a in b: c"),
        ("match (a):\n case 1: b", "match a:\n case 1: b"),
        ("with (a): b", "with a: b"),
        ("with (a) as b, (c): d", "with a as b, c: d"),
        ("with (a as b): c", "with a as b: c"),
        ("with (a, b): c", "with a, b: c"),
        (
            "with (\n    a as b,\n    (c) as d,\n): e",
            "with a as b, c as d: e",
        ),
        ("with (a,): b", "with a: b"),
        (
            "async def f():\n  async for a in (b): c\n  async with (a, b): c",
            "async def f():\n  async for a in b: c\n  async with a, b: c",
        ),
    ];
    let other = [
        ("x = (a, b)", "x = a, b"),
        ("x = (a,)", "x = (a)"),
        ("x = ()", "x = a"),
        ("return_(a)", "return_, a"),
        ("x = (a for a in b)", "x = [a for a in b]"),
        ("f((a for a in b))", "f(a for a in b)"),
        ("for a in (b, c): d", "for a in b, c: d"),
        ("with (a, b) as c: d", "with a, b as c: d"),
        ("with ((a, b)): c", "with (a, b): c"),
        ("assert (a, b)", "assert a, b"),
        ("x = (a + b) * c", "x = a + b * c"),
        ("x = a * (b + c)", "x = a * b + c"),
        ("x = (a).b", "x = a.b"),
        ("x = (a) + (b)", "x = a + b"),
        ("f((a))", "f(a)"),
        ("x = [(a)]", "x = [a]"),
        ("x = lambda: (a)", "x = lambda: a"),
        ("if (a) and (b): c", "if a and b: c"),
        ("(x) = a", "x = a"),
        ("(x): int = a", "x: int = a"),
    ];
    check_pairs(Python, "a.py", &equal, &other);
    for (before, after) in [
        ("x = (\n    a\n    + b\n)\n", "x = a + b\n"),
        ("x += (\n    a\n    + b\n)\n", "x += a + b\n"),
        ("x = -(\n    a\n    + b\n)\n", "x = -(a + b)\n"),
        (
            "if (\n    a > b\n):\n    c = (1)\n",
            "if a > b:\n    c = 1\n",
        ),
        (
            "with (\n    a(b + 1) as c,\n):\n    d()\n",
            "with a(b + 1) as c:\n    d()\n",
        ),
    ] {
        assert_eq!(python(before), python(after), "{before}");
    }
}

#[test]
fn brackets_around_the_value_of_a_typescript_statement_are_layout() {
    let equal = [
        ("x = (a + b)", "x = a + b"),
        ("x = (\n  // why\n  a +\n  b\n);", "x = a + b;"),
        ("x = ((a))", "x = a"),
        ("x = y = (a)", "x = y = a"),
        ("x += (a)", "x += a"),
        ("const x = (a), y = (b)", "const x = a, y = b"),
        ("x = (y = (a + b));", "x = y = a + b;"),
        ("x = ((y = ((z += (a)))))", "x = y = z += a"),
        ("const x = (y = (a))", "const x = y = a"),
        ("class A { a = (b) }", "class A { a = b }"),
        (
            "class A { accessor a = (b + 1) }",
            "class A { accessor a = b + 1 }",
        ),
        ("x = (<p>a</p>)", "x = <p>a</p>"),
        ("function f() { return (a) }", "function f() { return a }"),
        ("function f() { throw (a) }", "function f() { throw a }"),
        (
            "function f() { return (\na, b) }",
            "function f() { return a, b }",
        ),
        ("f(a => (b))", "f(a => b)"),
        ("x = () => (a ? b : c)", "x = () => a ? b : c"),
        ("x = (() => ({ a }))", "x = () => ({ a })"),
        ("x = () => (({ a }))", "x = () => ({ a })"),
        (
            "type A = { [B in C]: D }",
            "type A = {\n  [B in C]: D; // why;\n};",
        ),
        ("type A = { [B in C] }", "type A = { [B in C]; /* ; */ }"),
        (
            "type A = { [B in C]?: { d: E } }",
            "type A = { [B in C]?: { d: E; }; }",
        ),
    ];
    let other = [
        ("x = (a, b)", "x = a, b"),
        ("let x = (a, b)", "let x = a, b"),
        ("f(a => (b, c))", "f(a => b, c)"),
        ("x = () => ({})", "x = () => {}"),
        ("x = () => ({ a })", "x = () => { a }"),
        ("x = (a + b) * c", "x = a + b * c"),
        ("x = a * (b + c)", "x = a * b + c"),
        ("x = (a).b", "x = a.b"),
        ("f((a))", "f(a)"),
        ("x = [(a)]", "x = [a]"),
        ("f(a = (b))", "f(a = b)"),
        ("x = (y = (a, b))", "x = (y = a, b)"),
        (
            "function f() { return (\na) }",
            "function f() { return\na }",
        ),
        ("x = (() => a)()", "x = () => a()"),
        ("type A = { [B in C]: D }", "type A = { [B in C]?: D }"),
    ];
    check_pairs(TypeScript, "a.tsx", &equal, &other);
    for (before, after) in [
        ("x = (\n  a + b\n);\n", "x = a + b;\n"),
        ("x += (\n  a + b\n);\n", "x += a + b;\n"),
        ("f(() => (\n  a + b\n));\n", "f(() => a + b);\n"),
        ("x = a * f(b => (c));\n", "x = a * f(b => c);\n"),
        (
            "function f() {\n  return (\n    a > b\n  );\n}\n",
            "function f() { return a > b; }\n",
        ),
    ] {
        assert_eq!(typescript(before), typescript(after), "{before}");
    }
}

#[test]
fn a_part_of_a_rust_pattern_is_set_apart_from_the_word_before_it() {
    let source = "fn f(a: A) -> u8 { match a { \"b\" | (1,  2) | 3 => 1, _ => 2 } }";
    let keys = keys_of(source, Rust).into_iter();
    let keys: Vec<String> = (keys.filter(|key| key.replacement.starts_with("without")))
        .map(|key| key.replacement)
        .collect();
    assert_eq!(keys, ["without \"b\"", "without (1,2)", "without 3"]);
}
