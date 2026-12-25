//! Where mutants stand, and what holds for all of them.

use super::testing::*;
use super::*;
use crate::find::SyntaxFailure;

/// All of a whole file as `line:column original -> replacement`.
fn at(file: &str, original: &str) -> Vec<(u32, u32)> {
    let mut places: Vec<_> = (found_in(file, &FindOptions::default()).mutants.iter())
        .filter(|m| m.original == original)
        .map(|m| (m.line, m.column))
        .collect();
    places.dedup();
    places
}

#[test]
fn a_position_counts_lines_and_characters() {
    for (file, place) in [
        ("<?php\n$a = $b + 1;\n", (2, 6)),
        ("<?php\r\n\r\n$a = $b + 1;\r\n", (3, 6)),
        ("\u{feff}<?php $a = $b + 1;", (1, 12)),
        ("\u{feff}<?php\n$a = $b + 1;", (2, 6)),
        ("#!/usr/bin/env php\n<?php\n$a = $b + 1;", (3, 6)),
        ("<p>\n  é</p> <?php $a = $b + 1; ?>\n", (2, 20)),
        ("<p>\n<?= $b + 1 ?></p>", (2, 5)),
        ("<?php\n$c = '😀é'; $a = $b + 1;", (2, 17)),
        ("<?php\n/* 😀\n */ $a = $b + 1;", (3, 10)),
        ("<?php\n$c = <<<A\n  b\n  A . 'd'; $a = $b + 1;", (4, 17)),
        ("<?php\n$c = <<<'A'\n$b + 1\nA;\n$a = $b + 1;", (5, 6)),
        ("<?php\nf(<<<A\n  b {$c[$b + 1]}\n  A);", (3, 9)),
        ("<?php\nf(\"é {$c[$b + 1]}\");", (2, 10)),
    ] {
        assert_eq!(at(file, "$b + 1"), [place], "{file}");
    }
}

#[test]
fn a_span_is_what_stands_in_the_file() {
    let file = "\u{feff}<?php\r\n$c = '😀';\r\n$a = $b\r\n  + 1;\r\n";
    let found = found_in(file, &FindOptions::default());
    let sum = (found.mutants.iter())
        .find(|m| m.mutator == Mutator::Arithmetic)
        .unwrap();
    assert_eq!(&file[sum.span.start..sum.span.end], "$b\r\n  + 1");
    assert_eq!(sum.original, "$b + 1");
}

#[test]
fn mutants_are_in_the_order_of_the_source_and_come_once() {
    let file = "<?php\nif (true) { return max(1, [2, 3]); }\nwhile (false) { a(); }\n";
    let found = found_in(file, &FindOptions::default());
    let places: Vec<_> = found.mutants.iter().map(|m| (m.line, m.column)).collect();
    assert!(places.len() > 10 && places.is_sorted());
    let mut seen = HashSet::new();
    for (index, m) in found.mutants.iter().enumerate() {
        assert_eq!(m.id, index as u32 + 1);
        assert!(seen.insert((m.span, m.code().to_string())), "{m:?}");
    }
}

#[test]
fn a_mutator_that_is_off_makes_nothing() {
    let source = "$a = -1 + round(2) ?: trim((int) $b['c']); $d?->e([1, 2]);\n\
        function f(): int { foreach ($a as $b) { continue; } return match ($a) { 1 => 2 }; }";
    let made: HashSet<Mutator> = found_in(&format!("<?php\n{source}"), &FindOptions::default())
        .mutants
        .iter()
        .map(|m| m.mutator)
        .collect();
    assert!(made.len() > 10, "{made:?}");
    for mutator in made {
        let options = FindOptions {
            off: vec![mutator],
            ..FindOptions::default()
        };
        assert!(
            made_with(source, &options, mutator).is_empty(),
            "{mutator:?}"
        );
    }
}

#[test]
fn text_around_the_code_is_never_changed() {
    let file = "<p>1 + 2</p>\n<?php // 1 + 2\n/** 3 */ # 4\n?>\n5\n<?php __halt_compiler(); 6 + 7";
    let found = found_in(file, &FindOptions::default());
    assert_eq!(found.mutants, []);
}

#[test]
fn a_syntax_error_is_told_with_its_line() {
    let error = find_mutants(
        "<?php\n\n$a = ;\n",
        Path::new("a.php"),
        &FindOptions::default(),
    );
    match error {
        Err(FindError::Syntax(SyntaxFailure { line: 3, .. })) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn what_php_can_do_is_walked_through() {
    let source = r#"
namespace A\B { const C = 1; }
namespace {
    use A\{B, function c, const D};
    declare(ticks=1) { a(1 + 2); }
    goto end; end:
    global $g;
    static $s = 1, $t;
    abstract class E extends F implements G {
        use H, I { H::a insteadof I; I::a as protected b; }
        public private(set) int $p = 1 { get => $this->p + 1; set(int $v) { $this->p = $v; } }
        public function __construct(private readonly int $q = 5, #[J(1)] &...$r) {}
    }
    $a = new class(1) extends E { public function f(): static { return clone $this; } };
    $a = new ($b . 'C')(...$c);
    [$a, , 'k' => [$b]] = [1, 2, 'k' => [3]];
    $a = fn (int $x): int => $x <=> 2;
    $a = $b(...); $a = $b->c(...); $a = B::c(...);
    $a = "a {$b['c']} ${d} ${e['f']} $g->h $i[j]" . `ls $k`;
    $a = $$b; $a = ${'b' . 'c'}; $a = $b::$c; $a = $b::{$c}; $a = $b->{'c' . 'd'}();
    $a = include 'b.php'; print 1 + 1; exit(1 + 1);
    $a = $b |> strlen(...) |> (fn ($x) => $x + 1);
    function &h() { yield from [1]; $x = yield; return $x; }
    switch ($a): case 1; b(); break; endswitch;
    try { throw new E; } catch (F | G) { exit; } finally { }
    $a = __LINE__ . __CLASS__ . PHP_EOL . \M_PI . E::class . static::X . 0b11 . 0o17 . .5e3;
    $a = !($b instanceof $c) ? $d : ($e ?: throw new E);
}
"#;
    let found = found_in(&format!("<?php{source}"), &FindOptions::default());
    assert!(found.mutants.len() > 100, "{}", found.mutants.len());
}

/// What a call gives back can be written to, also in brackets, and a switch around it cannot.
#[test]
fn a_call_that_is_written_to_stays() {
    for src in [
        "array_first($a)->b = 1;",
        "(array_first($a))->b = 1;",
        "(array_first($a))->b['c'] .= 'd';",
        "unset((array_first($a))->b);",
        "foreach ((array_first($a)) as &$b) {}",
        "function &f() { return (array_first($a)); }",
    ] {
        assert!(made(src, Mutator::Unwrap).is_empty(), "{src}");
    }
    for src in ["$x = (array_first($a))->b;", "(array_first($a))($b);"] {
        assert_eq!(made(src, Mutator::Unwrap).len(), 1, "{src}");
    }
}

/// The parser takes more than PHP does, such as a value for `$this`.
#[test]
fn php_compiles_every_change() {
    let source = r#"
namespace A\B;
use function strlen; use RuntimeException as R;
abstract class C implements \Countable {
    private static int $n = 0;
    public function __construct(protected readonly array $items = [], public ?C $next = null) {}
    public function equals(self $other): bool { return $this == $other; }
    public function same($other): bool { return $other == $this || $this === $other; }
    public function me(): static { return $this; }
    public function count(): int { return \count($this->items) + (int) self::$n++; }
    public function &at(int|string $key): mixed { return $this->items[$key]; }
    public function rows(array &$row): array {
        return [$this->next->n => &$row, 'a' => $this->count(), ...$row, 3 => &$row[1]];
    }
    public function run(iterable $all, ?callable $f = null): void {
        foreach ($all as $key => &$one) {
            if ($one?->next?->ok($key) ?? !$f) { return; }
            ['a' => $a, 'k' => [$b, &$c]] = $one; list(, $d) = $a;
            $c .= "a{$b['x']}b$d[0]c" . $d . 'e';
        }
        unset($one, $a['b']);
        do { if (!$f) break; else continue; } while ($f($all) && --self::$n > 0 xor true);
    }
    public function never(): never { throw new R('a' . 1); }
}
function g(int ...$x): \Generator {
    static $calls = 1 + 1;
    global $h;
    try { $y = yield 'a' => -$x[0]; yield from [1, 2]; yield; return $y; }
    catch (R | \TypeError) { } catch (\Exception $e) { return $e; }
    finally { $h = null; }
}
function h(array $a) {
    try { static $n = 1; if ($n++) goto a; a: $GLOBALS == $a; } catch (R) { static $m = 1; }
    finally { static $o = 1; b: if ($o++ < 3) goto b; function i() {} }
    foreach ($a as &$v) { static $p = 1; c: $p++; class D { function __toString() { return 'd'; } } }
    for (;;) { static $q = 1; d: if ($q++ > 3) break; }
}
$i = $j = &$k['l']; $i ??= []; $i['m'] ??= 1 <=> 2; $i['n'][] = clone $j;
isset($i['a'], $i->b[1 + 1]); empty($i['c']); $x = @$i[~1] ?: 'd';
$x = match (true) { $i instanceof C, $i > 1 => $j, default => throw new R };
$x = match ($i) { 1, 2 => 'a', 3 => 'b', default => 'c' };
switch (g(1)->current()) { case 1: case 2: $x = 1; break; case 3; $x = 2; default: { exit; } }
switch ($x): case 'a': echo 1, 2; endswitch;
for ($a = 0, $b = 1; $a < 3, $b <= 4; $a++, --$b): if ($a) continue; endfor;
for (;;) { while (true) { break 2; } }
$x = fn (array &$q = [1, 2]): ?int => $q[0] ** -2 % 3 . ' ' . 4;
$x = function () use (&$x): ?C { return new class extends C { }; };
$x = static fn () => [...$x, ...[1], 'a' => print 'b'];
sort($x['a']); preg_match('/^a+(b|c)$/i', "x$x", $m); array_push($x, ...$m); f(b: 1 + 2);
$x = array_map(strlen(...), array_filter(\array_merge([1], $x))); $x = round($x / 2, 1) | 3 ^ 4 << 5;
$x = $x and $y or !$z; $x = (object) (array) (string) (float) (bool) $x; $x = -(+$x) - -1;
$x = <<<T
  a {$x->b['c']} ${y} $x[d]
  T . 'e';
goto end; end: $x = new ($x . 'y')(1); $x = $$y . ${'a' . 'b'} . $x::{'c' . 'd'}(); $x = C::$n[0];
if ($a): echo 1; elseif ($b): echo 2; else: echo 3; endif
?><p><?= $x + 1 ?></p><?php $x->y()->z(1)['a'] ?>
"#;
    // PHP 8.3 does not have what this one lacks: `C::{..}` is new, `|>` and hooks came later.
    let source = source.replace("$x::{'c' . 'd'}()", "$x::$y()");
    let file = format!("<?php{source}");
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    let found = found_in(&file, &options);
    assert!(found.mutants.len() > 350, "{}", found.mutants.len());
    let refused = refused_by_php(&file, &found.mutants);
    assert!(refused.is_empty(), "{refused:#?}");
}
