//! Runs instrumented source with real PHP: with every switch off it does what the original
//! does, and with one on it does what the change written by hand does.
//!
//! What only a newer PHP can read runs in Docker, in the tests that are ignored by default:
//! `cargo test --test instrument_php -- --ignored`.

mod common;

use chaos::find::{FindOptions, Found};
use chaos::mutant::{Mutant, Place, Span};
use chaos::php::find::find_mutants;
use chaos::php::instrument::{Instrumented, RUNTIME, instrument};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const RUN: &str = include_str!("fixtures/php/run.php");
const COMPARE: &str = include_str!("fixtures/php/compare.php");

struct Snippet {
    name: &'static str,
    source: &'static str,
    /// Whether the original itself can end with an exception.
    throws: bool,
    /// Whether a change is compared with its lines. A copy stands on one line, so what is thrown
    /// further down in an expression of several lines has another one. With every switch off the
    /// lines always count, see `OTHER_LINES`.
    lines: bool,
}

/// Names of snippets that PHP 8.6 does not run. It refuses a null-safe chain and a yield where a
/// reference is wanted, which were no error or only a notice before.
const BEFORE_8_6: &[&str] = &[
    "null-safe calls that give back a reference",
    "places that want a reference",
    "a yield where a reference is wanted",
];

/// Snippets where an error can have another line with every switch off. These do need to have one,
/// and no others can.
const OTHER_LINES: &[&str] = &[
    "a match over lines with a table that is worked out",
    "a match over lines about something over lines",
    "a literal array over lines",
    "literal arrays with an error over lines",
];

const fn php(name: &'static str, source: &'static str) -> Snippet {
    Snippet {
        name,
        source,
        throws: false,
        lines: true,
    }
}

const fn throws(name: &'static str, source: &'static str) -> Snippet {
    Snippet {
        throws: true,
        ..php(name, source)
    }
}

const fn over_lines(name: &'static str, source: &'static str) -> Snippet {
    Snippet {
        lines: false,
        ..php(name, source)
    }
}

/// Which PHP runs them.
#[derive(Clone, Copy)]
enum With {
    Local,
    /// The official image of this version.
    Docker(&'static str),
}

impl With {
    /// The command that runs `php` with `folder` at the path that it has here.
    fn command(self, folder: &Path) -> Command {
        let With::Docker(version) = self else {
            return Command::new("php");
        };
        let mount = format!("{0}:{0}", folder.display());
        // SAFETY: neither of them can fail or touches memory.
        let user = unsafe { format!("{}:{}", libc::getuid(), libc::getgid()) };
        let mut command = Command::new("docker");
        command
            .args(["run", "--rm", "--network", "none", "--cpus", "1"])
            .args(["--memory", "2500m", "--memory-swap", "2500m"])
            .args(["--user", &user, "--volume", &mount])
            .arg(format!("php:{version}-cli"))
            .arg("php");
        command
    }
}

fn found(source: &str) -> Found {
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    find_mutants(source, Path::new("a.php"), &options).unwrap_or_else(|e| panic!("{e}: {source}"))
}

/// The change as somebody would type it.
fn by_hand(source: &str, m: &Mutant) -> String {
    let with = |edits: &[(Span, String)]| {
        let mut out = String::new();
        let mut at = 0;
        for (span, text) in edits {
            out.push_str(&source[at..span.start]);
            out.push_str(text);
            at = span.end;
        }
        out + &source[at..]
    };
    let here = |at: usize| Span { start: at, end: at };
    let mut code = m.code().to_string();
    if matches!(m.place, Place::FunctionBody { .. }) && m.original.contains("yield") {
        // It stays a generator.
        code = "{ return; yield; }".to_string();
    }
    // What comes after it stays on its line.
    let lines = |text: &str| text.matches('\n').count();
    let gone = lines(&source[m.span.start..m.span.end]).saturating_sub(lines(&code));
    code.push_str(&"\n".repeat(gone));
    match m.place {
        Place::Expression | Place::NullSafe { .. } => with(&[(m.span, format!("({code})"))]),
        Place::CaseLabel { subject } => {
            let kept = format!("$chaosSubject = ({})", &source[subject.start..subject.end]);
            with(&[(subject, kept), (m.span, code)])
        }
        Place::CatchBody {
            insert_at,
            variable_at,
        } => {
            let mut edits = vec![(here(insert_at), code)];
            if let Some(at) = variable_at {
                edits.insert(0, (here(at), " $chaosCaught".to_string()));
            }
            with(&edits)
        }
        _ => with(&[(m.span, code)]),
    }
}

/// Runs every mutant of every snippet both ways, and gives how many there were.
fn compare(with: With, snippets: &[Snippet]) -> u64 {
    let folder = TempDir::new().unwrap();
    let runtime = folder.path().join("chaos_runtime.php");
    let cases: Vec<_> = (snippets.iter())
        .map(|s| {
            let found = found(s.source);
            let made = instrument(s.source, &found, "tok", &runtime);
            assert_eq!(made.left_out, [], "{}", s.name);
            let mutants: Vec<_> = (found.mutants.iter())
                .map(|m| {
                    let what = format!("{}:{} {} -> {}", m.line, m.column, m.original, m.code());
                    json!({ "id": m.id, "changed": by_hand(s.source, m), "what": what })
                })
                .collect();
            json!({
                "name": s.name,
                "source": s.source,
                "switched": made.source,
                "throws": s.throws,
                "lines": s.lines,
                "other_lines": OTHER_LINES.contains(&s.name),
                "before_8_6": BEFORE_8_6.contains(&s.name),
                "mutants": mutants,
            })
        })
        .collect();
    std::fs::write(&runtime, RUNTIME).unwrap();
    std::fs::write(folder.path().join("run.php"), RUN).unwrap();
    std::fs::write(folder.path().join("compare.php"), COMPARE).unwrap();
    let text = serde_json::to_string(&cases).unwrap();
    std::fs::write(folder.path().join("cases.json"), text).unwrap();
    let output = with
        .command(folder.path())
        .arg("-n")
        .arg(folder.path().join("compare.php"))
        .output()
        .expect("PHP or Docker is needed for these tests");
    let out = String::from_utf8_lossy(&output.stdout);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{out}{error}");
    let last = out.lines().last().unwrap_or_default();
    let result: serde_json::Value =
        serde_json::from_str(last).unwrap_or_else(|e| panic!("{e}: {out}{error}"));
    assert_eq!(result["wrong"], 0, "{out}{error}");
    result["count"].as_u64().unwrap()
}

#[test]
fn every_mutant_does_the_same_as_the_edit_by_hand() {
    let count = compare(With::Local, SNIPPETS);
    assert!(count > 2000, "{count}");
}

#[test]
#[ignore = "needs Docker with php:8.4-cli"]
fn property_hooks_do_the_same() {
    assert!(compare(With::Docker("8.4"), HOOKS) > 30);
}

#[test]
#[ignore = "needs Docker with php:8.5-cli and php:8.6-cli"]
fn the_pipe_operator_does_the_same() {
    for version in ["8.5", "8.6"] {
        assert!(compare(With::Docker(version), PIPES) > 20);
    }
}

/// What the other versions make of the snippets for all of them.
#[test]
#[ignore = "needs Docker with php:8.4-cli, php:8.5-cli and php:8.6-cli"]
fn newer_versions_do_the_same() {
    for version in ["8.4", "8.5", "8.6"] {
        compare(With::Docker(version), SNIPPETS);
    }
}

const SNIPPETS: &[Snippet] = &[
    php(
        "an empty with a value for what is missing",
        "<?php\nfunction f($x) { note($x); return $x; } $a = ['a' => 1, 'n' => null]; $o = new stdClass; note(empty($a['z'] ?? 0), empty($a['a'] ?? 0), empty(($a['z'] ?? $a['y'])), empty($a['n'] ?? $a['a'] ?? 1), empty($o->p ?? 2), empty(f(null) ?? 3));",
    ),
    php(
        "calls behind an at sign",
        "<?php\nfunction f($x) { note($x); return $x; } @f(1); @f(2) || f(3); (@f(4)); note(@f([])['a']);",
    ),
    php(
        "a value that does something and is given back",
        "<?php\nclass A { public $n = 0; function f($x) { note($x); return $x; } function a(): bool { return !$this->f(0); } function b(): int { return (int) $this->f('2'); } function c() { return $this->n += 2; } function d(): string { return 'a' . $this->f('b'); } function e(): ?int { return $this->n++; } function &g() { return $this->l[$this->f(1)]; } public $l = [5]; } $a = new A; note($a->a(), $a->b(), $a->c(), $a->d(), $a->e(), $a->n, $a->g(), $a->l); $g = (fn () => $a->f(1) and $a->f(2))(); note($g);",
    ),
    php(
        "a generator in one expression",
        "<?php\n$f = fn () => yield 1; $g = $f(); note(iterator_to_array($g), $g->getReturn()); function f() { return yield from [1, 2]; } $g = f(); note(iterator_to_array($g), $g->getReturn()); function g() { yield 1; return yield 2; } $g = g(); note(iterator_to_array($g), $g->getReturn());",
    ),
    php(
        "foreach by reference",
        "<?php\n$a = [1, 2, 3]; foreach ($a as &$v) { $v = $v * 2; } unset($v); note($a);\nforeach ($a as $k => &$w) if ($k > 0) $w++; else $w--; unset($w); note($a);\n$n = [[1, 2], [3, 4]]; foreach ($n as [&$x, $y]) { $x += $y; } unset($x); note($n);\n$o = new class { public $l = [5, 6]; }; foreach ($o->l as &$z): $z = -$z; endforeach; unset($z); note($o->l);\nif ($a) foreach ($a as &$q) { $q = 0; } else note('else'); note($a, $q);",
    ),
    php(
        "functions that give back a reference",
        "<?php\nclass A { private $d = ['x' => 1, 'y' => 2]; public function &at($k) { if ($k === 'z') { return $this->d['x']; } return $this->d[$k]; } public function all() { return $this->d; } }\n$a = new A; $r = &$a->at('x'); $r = 5; $s = &$a->at('y'); $s .= 'a'; $t = &$a->at('z'); $t++; note($a->all());\nfunction &counter() { static $n = 0; $n++; return $n; } $c = &counter(); $c += 10; note(counter(), $c);\nfunction &nothing_much() { note('ran'); } note(nothing_much());",
    ),
    php(
        "references between variables",
        "<?php\n$a = 1; $b = &$a; $b = $b + 1; note($a, $b); $c = ['k' => [1, 2]]; $d = &$c['k'][0 + 1]; $d = 9; note($c);\n$e = [&$a, 'z' => &$b]; $e[0] = 7; note($a, $b, $e); function f(&$l, $m = 2) { $l[] = $m * 2; } f($c['k']); f($c['new'], 4); note($c);\n$g = function () use (&$a) { $a = $a - 1; return $a > 3; }; note($g(), $g(), $a); $j = ['p' => 1, 'q' => &$a]; ['p' => $h, 'q' => &$i] = $j; $i = 0; note($a, $h);",
    ),
    php(
        "arguments by reference",
        "<?php\n$list = [3, 1, 2]; sort($list); note($list); rsort($list); note(end($list), key($list), array_shift($list), $list);\narray_push($list, 4 + 1); note(preg_match('/a+/', 'baa', $m), $m); usort($list, fn ($a, $b) => $b <=> $a); note($list);\n$data = [['n' => 2], ['n' => 1]]; array_multisort(array_column($data, 'n'), SORT_ASC, $data); note($data);\nclass A { public $p = [2, 1]; public static $s = [4, 3]; } $o = new A; sort($o->p); sort(A::$s); preg_match('/a/', 'a', $o->q['x' . 'y']); note($o, A::$s);",
    ),
    // A change of what goes in would be one that PHP can refer to, so these are only made
    // where the parameter takes a value.
    php(
        "calls as arguments",
        "<?php\nfunction v($x, ...$more) { return [$x, $more]; } class A { public $a = 1; public ?A $n = null; function m($x) { return $x; } function __construct($x = 0) { $this->a = $x; } function g() { return $this; } }\n$l = [3, 4]; $o = new A(array_sum(array_reverse($l))); note(v(array_reverse($l), round(2.5), x2: 1)); note($o->m(trim(' b ')), $o->m(array_values($l)[1]), (new A(ucfirst('c')))->a);\n$f = 'v'; note($f(strtolower('D')), v(...array_reverse($l)), v($o?->g()->a, $o?->n?->g()), v((strrev('ab'))));",
    ),
    php(
        "calls where a reference is wanted",
        "<?php\nfunction r(&$x) { $x = 1; return 'r'; } class A { static function s(&$x) { return $x; } } $a = [1, 2]; $f = 'r';\nnote(r(round(1.5)), A::s(ceil(1.5)), $f(floor(1.5)), @end(explode(',', 'a,b')));",
    ),
    php(
        "a generator",
        "<?php\nfunction g($n) { $got = yield 'k' => $n + 1; if ($got) { yield $got; return 'early'; } yield from [1, 2]; foreach (h() as $x) { yield $x => $x * 2; } return $n; }\nfunction h(): Generator { try { yield 3; yield 4; } finally { note('done'); } }\n$g = g(1); note($g->key(), $g->current(), $g->send('s')); $g->next(); note($g->valid(), $g->getReturn());\nforeach (g(5) as $k => $v) { note($k, $v); if ($v === 6) { note('six'); } } function &refs(array &$a) { foreach ($a as $k => &$v) { yield $k => $v; } } $a = [1, 2]; foreach (refs($a) as &$v) { $v *= 10; } unset($v); note($a);",
    ),
    throws(
        "a match without a default",
        "<?php\nfunction m($x) { return match ($x) { 1, 2 => 'low', 3 => 'three' }; } note(m(1), m(2), m(3));\nfunction t($x) { return match (true) { $x > 5 => 'big', $x > 2, $x < 0 => 'odd', default => throw new DomainException('none') }; } note(t(6), t(3), t(-1));\ntry { t(1); } catch (DomainException $e) { note($e->getMessage(), $e->getLine()); }\ntry { m(NAN); } catch (\\UnhandledMatchError $e) { note(get_class($e), $e->getMessage()); }\nm('9');",
    ),
    php(
        "nested closures and arrow functions",
        "<?php\nclass A { private $n = 2; function f($a) { return function ($b) use ($a) { return fn ($c) => ($d = $a + $b) * $c + $this->n; }; } function s() { return static fn ($x) => isset($this) ? 1 : $x + 1; } static function t() { return static function (int ...$x): int { static $calls = 0; $calls++; return $calls + count($x); }; } }\n$o = new A; note($o->f(1)(2)(3), ($o->s())(4)); $t = A::t(); note($t(1), $t(1, 2), $t()); $y = 1; $z = fn () => [$y++, fn () => $y]; [$p, $q] = $z(); note($p, $q(), $y);\nnote(array_map(static fn ($v) => $v > 1 ? $v : -$v, [1, 2]), (function () { return func_get_args(); })(1, 2)); $u = strlen(...); note($u('abc'));",
    ),
    php(
        "interpolated strings",
        "<?php\n$a = ['x' => 1, 2, [3]]; $o = new stdClass; $o->p = 'P'; $o->q = ['r' => 'R']; $n = 'a'; $f = fn ($x) => $x . '!';\nnote(\"a $a[x] $a[0] {$a['x']} {$a[0 + 1][0]} $o->p {$o->q['r']} {$n} {$f(\"in \\\"{$a['x']}\\\"\")} \\$n \\x41\\n\");\nnote(\"$o?->p {$o?->p}\", 'b' . \"c$n\" . 1, \"{$$n[0]}\", \"\");",
    ),
    over_lines(
        "strings over several lines",
        "<?php\n$a = ['x' => 1]; $n = 'q';\n$r = trim(<<<A\n    one {$a['x']} \"two\" \\\"\n      $n[0] \\\\ \\t \\\n\n    A) . strtoupper('b\n  $c \\' \\n \"') . ucfirst(\"d\r\n $n\\\\\n{$a[\n'x']}\");\nnote($r, rtrim(<<<'B'\n  $n {$a['x']} \\n \"\\\\\n\n  B . 'c' /* no\n */ . 'd' // no\n), 'x');",
    ),
    php(
        "alternative syntax",
        "<?php\nfor ($i = 0; $i < 4; $i++): if ($i == 1): note('one'); elseif ($i > 2): note('more'); break; else: note('else'); endif; endfor;\n$j = 3; while ($j): $j--; if ($j === 1) continue; note($j); endwhile; foreach ([1, 2] as $x): note($x); endforeach;\nswitch ($i): case 1: note('a'); break; case 3: note('b'); default: note('c'); endswitch; if ($j): note('no'); else: note('yes'); endif; $q = [1]; if ($i): foreach ($q as &$w) { $w++; } else: note(2); endif; note($q);\ndeclare(ticks=1): note('t'); enddeclare;",
    ),
    php(
        "goto and labels",
        "<?php\nfunction f($n) { again: note($n); $n--; if ($n > 0) { goto again; } goto end; note('never'); end: return $n; } note(f(2));\nfunction g() { try { note('t'); goto out; } catch (Error) { inner: note('i'); } finally { goto f; f: note('f'); } out: note('o'); } g();\nfunction h($a) { foreach ($a as &$v) { if ($v) goto next; note('zero'); next: $v++; } return $a; } note(h([0, 1]));\nfunction k() { for (;;) { static $n = 0; $n++; stop: if ($n > 2) { return $n; } } } note(k());",
    ),
    php(
        "what a function can have once",
        "<?php\nfunction f($x) { try { static $n = 0; $n += $x; if ($n > 3) { goto big; } function made() { return 'made'; } class Made { const C = 1; } big: note($n); if ($n > 9) { throw new LogicException('x'); } } catch (LogicException $e) { static $m = 1; $m++; caught: note($m); } finally { static $l = 5; $l--; last: note('l', $l); } note('after'); } f(1); f(4); f(6); note(made(), Made::C);\nfunction g(array $a) { foreach ($a as &$v) { static $s = 0; one: $s++; $v = $s; if (!function_exists('in')) { function in() { return 1; } } } for (;;) { static $t = 0; two: if ($t++ > 1) break; } return [$a, $t]; } note(g([0, 0]), in());",
    ),
    throws(
        "never",
        "<?php\nfunction stop(string $why): never { note('stops'); throw new RuntimeException($why . '!', 3); } function ends($x): never { if ($x) { stop('a'); } exit('bye'); }\ntry { stop('one'); } catch (RuntimeException $e) { note($e->getMessage(), $e->getCode(), $e->getLine()); } try { ends(true); } catch (RuntimeException $e) { note($e->getMessage()); }\nends(false);",
    ),
    php(
        "try",
        "<?php\nfunction f($x) { try { note('in'); if ($x === 1) { throw new LogicException('l'); } if ($x === 2) { throw new TypeError('t'); } if ($x === 3) { return 'r'; } } catch (LogicException | RangeException $e) { note($e->getMessage()); } catch (TypeError) { note('type'); return 't'; } finally { note('f'); } return 'e'; } foreach ([0, 1, 2, 3] as $i) note(f($i));\nfunction g() { try { try { throw new Exception('a'); } finally { note('inner'); } } catch (Exception $e) { note(get_class($e)); throw new Error('b', 0, $e); } finally { note('outer'); } } try { g(); } catch (Error $e) { note($e->getMessage(), $e->getPrevious()->getMessage()); }\nfunction h() { foreach ([1, 2, 3] as $i) { try { if ($i === 2) { continue; } note($i); } finally { note('each'); } } } h(); function k() { try { return 1; } finally { return 2; } } note(k());\nfunction l() { try { throw new Exception; } catch (Error) { } catch (Exception) { note(array_keys(get_defined_vars())); } note(array_keys(get_defined_vars())); } l();",
    ),
    php(
        "destructors run as early as before",
        "<?php\nclass D extends Exception { public $b = 'x'; function __construct(public $n) {} function __destruct() { note('gone', $this->n); } }\nfunction f() { try { throw new D('caught'); } catch (Error) { } catch (D) { note('in'); } note('behind'); } f();\nfunction g() { switch ((new D('subject'))->b) { case 'a': case 'b': note('b'); break; case 'x': note('x'); } note('after'); } g();\nfunction h() { switch (new D('kept')) { case null: case 1: note(1); break; default: note('d'); } note('end'); } h();\nfunction i() { note(trim((new D('call'))->b)); note('last'); } i();",
    ),
    php(
        "switch",
        "<?php\nfunction s() { note('asked'); return 'b'; } switch (s()) { case 'a': case 'b': note('ab'); case 'c': note('c'); break; default: note('d'); }\nforeach ([null, true, false, 0, '0', 'a', 1.5] as $x) { $o = (object) ['x' => $x]; switch ($o->x) { case 0: case 'a': note('0a'); break; case null: case 1: { note('n1'); break; } default: note('d'); } switch ($x) { case 1: case 2: note('12'); break; case 0; note(0); } }\nfunction t($v) { switch (true) { case $v > 3: case $v < 0: return 'out'; case $v === 1: ?>html<?php break; default: return 'in'; } return 'one'; } note(t(5), t(-1), t(1), t(2));\nswitch (s()) { case 'b': static $n = 1; function late() { return 'late'; } label: note($n); if ($n++ < 2) goto label; } note(late());",
    ),
    php(
        "operators",
        "<?php\n$a = 7; $b = 2; note($a + $b * 3 - 1, $a % $b, $a / $b, $a ** $b, $a . $b, $a <=> $b, $a & $b | 1, $a << 1 ^ $b, -$a, ~$b, +$b, !$a);\n$c = $a > 3 && $b < 3 || !$b; $d = $a and $b xor $c; note($c, $d, $a == '7', $a === 7, $a != $b, $a <> 7, $a == $b); $a += 2; $a -= 1; $a *= 3; $a .= 'x'; $n = null; $n ??= 4; $n ??= 5; note($a, $n, $n ?? 1, $u ?? 2, $u['x']['y'] ?? 3);\n$i = 1; note($i++ + ++$i, $i-- - --$i, $i); note($a ?: 'e', 0 ?: 'f', $b ? 'g' : 'h', (int) '5' + 1, (bool) 0, (string) 5 . 'z', (array) 1, @$nope['q']);\nnote($a instanceof stdClass, isset($a, $u), empty($b), empty($a . 'x'), isset($i, $c['x']), print('p'), [...[1, 2], ...['k' => 3]], clone new ArrayObject([1]));",
    ),
    php(
        "a test that does something",
        "<?php\nfunction f($x) { note('f', $x); return $x; } class A { public $n = 0; function up() { $this->n++; return $this->n < 4; } function on() { return $this; } function __destruct() { note('gone'); } } $a = new A;\nif (f(1)) { note('a'); } elseif (f(0)) { note('b'); } else { note('c'); } if (!f(1)): elseif ($m = f(2)): note($m); endif; if (f(0) || $n = f(3)) { note($n ?? 'none'); } if (f(1) && f(0) && f(2)) { note('d'); }\nwhile ($a->up()) { note($a->n); } do { note('e'); } while ($a->n++ < 6 && f(1)); for ($i = 0; f($i) < 2 && $i !== 5; $i++) { note($i); } note(f(1) > 0 ? 'y' : 'n', f(0) ?: f('z'), ($k = f(4)) > 3 xor f(0), $k); $l = [3, 0, 1]; while (($p = array_shift($l)) !== null) { if (!$p) continue; note($p); }\nnote(match (true) { f(1) > 1 => 'one', ($q = f(5)) === 5, f(6) => $q, default => 'other' }); switch (true) { case f(0): case f(1): note('s'); break; default: note('t'); } if ((new A)->on()) { note('after'); } $s = [2, 1]; if (sort($s) && $s[0] === 1) { note($s); } function &r() { static $v = 1; return $v; } if ($t = &r()) { $t++; note(r()); }\nfunction g() { if (yield 1) { note('g'); } while (yield 'k' => 2) { note('h'); } return (yield) ? 1 : 2; } $g = g(); foreach ([true, true, false, true] as $v) { note($g->key(), $g->current()); $g->send($v); } note($g->valid() || $g->getReturn()); if ((function () { return f(7); })()) { note('i'); } if (f(<<<X\n  a\n  X) === 'a') { note('j'); }",
    ),
    php(
        "answers that are turned around",
        "<?php\nfunction f($x) { note($x); return $x; } class A { public $v = 1; } $a = new A; $n = 0; foreach (['a', 1, 'b', null, $a] as $i) { if (is_string($i)) { $n++; } if ($i instanceof A || $i === null) { $n += 10; } if (!is_int($i) && $i && !($i instanceof A)) { $n += 100; } note($i ?: 'none', $i ? 'some' : 'nothing', $n > 2 && !is_null($i) && ($i === 'b' || f($n)), is_int($i) or $i, is_int($i) xor $i); } note($n);\n$n && f(1); $n || f(2); f(0) and f(3) or f(4); !$n && $a && f(5); f(6) && ($n = 0); f(7) or note('no'); note($n); $l = [1, 2, 0, 3]; while ($k = array_shift($l)) { note($k); } do { note($l); } while (array_pop($l) && $l); for ($l = [1, 1]; $l; array_pop($l)) { note(count($l)); } $o = f(0) ?: f(8) ?: f(9); note($o, ($p = f(0)) ?: $p, !($n && f(1)), !(f(1) && f(2)) || f(3), $n and throw new Exception('x'));",
    ),
    php(
        "rows that are statements",
        "<?php\nfunction f($x) { note($x); return $x; } $a = null; f(1) || f(2); f(0) or f(3); f(4) && f(0) && f(5); ($a = f(6)) and f(7); note($a); $a = f(0) or f(8); note($a); $a && f(9); $a || (f(1) && f(2)); f(0) || f('') || f(3);",
    ),
    php(
        "sides that change places",
        "<?php\nfunction f($x) { note($x); return $x; } class A { public ?A $n = null; public $v = 1; const C = 2; const D = null; } $a = new A; $l = ['x' => 1, 'n' => null]; $u = null; $w = 3;\nnote($l['x'] ?? $w, $l['n'] ?? $w, $l['no'] ?? $w, $none ?? $w, $w ?? $none, $none ?? $u, $u ?? $none, $a->n?->v ?? $a->v, $a->v ?? $a->n?->v, $a->gone->v ?? A::C, $l['x'] ?? A::D, A::C ?? f(1), f(null) ?? f(2), f(3) ?? f(4));\nnote($l['n'] ?? $l['no'] ?? $w, $l['x'] ?? $u ?? $w, $l['x'] ?? $w ?? 9, ($l['n'] ?? $w) ?? $l['x'], $l['no'] ?? ($l['x'] ?? $w), $u ?? $q = f(5), $q, $u ?? ($w ? null : 1), $w > 2 ? $u ?? $w : 0); function g() { yield 0; return $none ?? yield 1; } note(iterator_to_array(g(), false)); $f = fn () => $a->n ?? $w; note($f()); foreach ($u ?? $l as $k => $i) { note($k); }",
    ),
    php(
        "a last return of a type in front of other code",
        "<?php\nfunction a($x): ?int { try { if ($x) { return null; } else { note('b'); } return 1; } finally { note('c'); } } function b($x): array { if ($x) { return []; } else { note('d'); return [1]; } } note(b(0)); foreach ([fn () => a(1), fn () => a(0), fn () => b(1)] as $f) { try { note($f()); } catch (TypeError $e) { note($e->getMessage()); } }",
    ),
    php(
        "an empty text at the end",
        "<?php\nfunction a(): string { return ''; } function b($x): string { try { if ($x) { throw new Exception; } return 'b'; } catch (Exception) { return \"\"; } finally { note('f'); } } function c(): string|false { return ''; } function &d(): string { return ''; } note(a(), b(0), b(1), c(), @d());",
    ),
    php(
        "functions of PHP",
        "<?php\nnamespace N;\nnote(round(2.5), \\floor(2.5), ceil(2.4), min(1, 2), max(1, 2), array_filter([1, 0, 2]), array_map(fn ($x) => $x + 1, [1, 2]), array_merge([1], [2]), str_replace('a', 'b', 'aa'), substr('abc', 1), array_reverse([1, 2]), array_slice([1, 2, 3], 1));\nfunction trim($x) { return 'own'; } note(trim(' a '), \\trim(' a '), \\strtoupper('a'), in_array(1, [1, 2]), count([1, 2]) > 1, preg_replace('/^a(b|c)*$/i', 'x', 'abc'), preg_split('/[,;]/', 'a,b;c')); isset(array_reverse([1])[0]) ? note(1) : note(2); note(empty(\\trim(' ')), \\trim('') ?: 'none', \\trim(' q ') ?? 'w');",
    ),
    throws(
        "exceptions keep their line",
        "<?php\nfunction a($x) {\n    if ($x > 1) {\n        throw new InvalidArgumentException(\"x is $x\");\n    }\n\n    return intdiv(1, $x);\n}\ntry { a(2); } catch (InvalidArgumentException $e) { note($e->getLine(), $e->getMessage()); }\ntry { a(0); } catch (DivisionByZeroError $e) { note($e->getLine(), $e->getMessage()); }\n\nnote(__LINE__,\n    1); note(__FUNCTION__);\na('q');",
    ),
    php(
        "null-safe chains",
        "<?php\nclass A { public ?A $n = null; public $v = 1; function me(): ?A { return $this; } function no(): ?A { return null; } } $a = new A; $a->n = new A; $z = null; function f() { note('evaluated'); return 1; }\nnote($a?->n?->v, $a?->n->n?->v, $z?->x->y(f()), $a?->me()->no()?->me()->v, $z?->a, isset($z?->a), \"{$a?->v}\", $a?->me()?->n?->v . 'x'); $z?->m(f()); $a?->me()->no();",
    ),
    throws(
        "null-safe calls that give back a reference",
        "<?php\nclass A { public $l = [3, 1]; public ?A $n = null; function &g($x = null) { return $this->l; } function me() { return $this; } function no() { return null; } static function &s(A $a) { return $a->l; } }\nfunction add(&$x) { $x[] = 9; } function &pass(array &$x) { return $x; } function say($x) { note('said', $x); return $x; } $a = new A; $a->n = new A; $z = null;\nadd($a?->g()); note($a->l); add($a?->n?->g(say(1))); note($a->n->l); add($a?->me()->n->g()); note($a->n->l); sort($a?->me()?->g()); note($a->l);\nfunction &refs($a) { yield $a?->g(); yield 'k' => $a?->n->g(); } foreach (refs($a) as &$r) { $r[] = 5; } unset($r); note($a);\nfunction &back($a) { return $a?->g(); } $a->n = null;\nforeach ([fn () => add($z?->g(say(2))), fn () => add($a?->n?->g(say(3))), fn () => $a?->n?->no()?->g(say(4)), fn () => $a?->no()?->g()->x(say(5)), fn () => $z?->n->no()?->g(), fn () => back($a), fn () => $a?->n->g()] as $i => $f) { try { note($i, $f()); } catch (Error $e) { note($i, $e->getMessage(), $e->getLine()); } }\n$a?->no()?->g();",
    ),
    php(
        "null-safe receivers",
        "<?php\nclass M { private $d = []; public $p = 1; function __get($k) { note('get', $k); return $k === 'none' ? null : new M; } function __call($n, $x) { note('call', $n); return $n === 'none' ? null : $this; } function __destruct() { note('gone'); } }\nfunction make($x) { note('made'); return $x ? new M : null; } function name($x) { note('name'); return $x; } $m = new M; $n = 'dyn'; $l = ['m' => $m, 'z' => null]; $bad = 5;\n$t = function (string $what, Closure $f) { try { note($what, is_object($r = $f()) ? get_class($r) : $r); } catch (Error $e) { note($what, $e->getMessage(), $e->getLine()); } unset($r); };\n$t('made', fn () => make(true)?->a()); $t('made null', fn () => make(false)?->a(name('arg'))); $t('magic', fn () => $m->thing?->a()?->p); $t('magic null', fn () => $m->none?->a()); $t('item', fn () => $l['m']?->$n()); $t('item null', fn () => $l['z']?->$n(name('x')));\n$t('named', fn () => $m?->{name('b' . 'c')}()); $t('named null', fn () => $l['z']?->{name('b' . 'c')}(name('y'))); $t('bad name', fn () => $l['z']?->$bad()); $t('undefined', fn () => $u?->a()); $t('undefined property', fn () => $u?->a);\n$t('no object', fn () => $bad?->a()); $t('chain', fn () => make(true)?->none()?->b()?->c()); $t('in brackets', fn () => ($m?->none())?->b()); $t('in a text', fn () => \"{$m?->p} {$m->thing?->p} {$l['z']?->a()}\"); $t('called', fn () => $m?->a()->p); (function () { note($this?->a() === $this); })->call($m); (function () { note($this?->p); })->call($m); $t('gone early', function () { note(make(true)?->a()?->none()?->b()); note('after'); });",
    ),
    php(
        "null-safe properties before a call",
        "<?php\nclass A { public ?A $n = null; public $o = 'n'; public $l = [1]; function &g() { return $this->l; } } function add(&$x) { $x[] = 2; } $a = new A; $a->n = new A; $a->n->n = new A; $z = null; $k = 'n';\nadd($a?->n->g()); add($a?->n?->n->g()); add($a?->{'n'}->g()); add($a?->$k->g()); note($a); $f = fn (callable $c) => (function () use ($c) { try { note($c()); } catch (Error $e) { note($e->getMessage(), $e->getLine()); } })();\n$f(fn () => $z?->n->g()); $f(fn () => $z?->$k?->g()); $f(fn () => $a?->n->n->n?->n->g()); $f(fn () => $z?->n?->n?->g()); $f(fn () => $z?->{'n'}->n?->g()); $f(fn () => $z?->l[0]); $f(fn () => $u?->n->g());",
    ),
    php(
        "other calls that give back a reference",
        "<?php\nclass A { public $l = [1, 2]; public static $s = [3]; function &m() { return $this->l; } static function &t() { return self::$s; } } $v = [4]; function &f() { global $v; return $v; } function add(&$x) { $x[] = 9; } $a = new A; $c = function &() use ($a) { return $a->l; };\nadd(f()); add($a->m()); add(A::t()); add($c()); add((f())); add(x: $a->m()); note($v, $a, A::$s); foreach (f() as &$i) { $i++; } unset($i); foreach ($a->m() as &$i) { $i--; } unset($i); note($v, $a);\nfunction &one() { return f(); } function &two($a) { return $a->m(); } function &three() { return A::t(); } add(one()); add(two($a)); add(three()); note($v, $a, A::$s); function &gen($a) { yield f(); yield 1 => $a->m(); yield A::t(); } foreach (gen($a) as &$i) { $i[] = 7; } unset($i); note($v, $a, A::$s);\n$r = &f(); $r[] = 8; $q = [f(), 'k' => $a->m()]; $q[0][] = 1; foreach (f() as $k => $i) { if ($k === 0) { $r[] = 6; } note($i); } note($v, $q); $w = f() ?: 1; $w[] = 2; note($v); [$h] = f(); $h = 0; note($v);",
    ),
    php(
        "places that want a reference",
        "<?php\nclass A { public ?A $n = null; public $l = [1, 2]; public $active = [5]; function &g() { return $this->l; } static function &s() { static $v = [1]; return $v; } } function add(&$x) { $x[] = 9; } $a = new A; $a->n = new A; $z = null; $o = [new A];\nfunction &back($a) { return $a?->n->g(); } function &twice($a) { return $a?->n?->g(); } foreach ([$a, $z] as $i) { try { $r = &back($i); $r[] = 3; unset($r); $r = &twice($i); note($r); unset($r); } catch (Error $e) { note($e->getMessage()); } } note($a);\nfunction &items($l) { yield array_values($l)[0]; yield 'k' => array_values($l)[0]; yield array_values($l); } foreach (items([[1], [2]]) as &$v) { $v[] = 1; note($v); } unset($v);\n[&$p] = array_values($o)[0]->l; $p = 7; note($o); array_values($o)[0]->l[] = 8; note($o); foreach (array_values($o)[0]->l as &$v) { $v++; } unset($v); note($o);\nassert($a?->n?->g() === [1, 2, 3]); note($a?->active); try { note($z?->active->g()); } catch (Error $e) { note($e->getMessage()); } note([$a?->g(), 'k' => $a?->n->g()], $a?->n::s(), $z?->n::s()?->g());",
    ),
    over_lines(
        "null-safe chains over lines",
        "<?php\nclass A { public ?A $n = null; public $l = []; function &g($x = 1) { return $this->l; } }\nfunction add(&$x) { $x[] = 1; } $a = new A; $z = null;\nforeach ([fn () => $a\n    ?->n\n    ?->g(\n        2\n    ), fn () => $z\n    ?->n // why\n    ->g(), fn () => add(\n    $a /* here */\n        ?->g()\n)] as $f) {\n    try { note($f()); } catch (Error $e) { note($e->getMessage()); }\n}\nnote($a, __LINE__);",
    ),
    over_lines(
        "a match over lines",
        "<?php\nfunction m($x) { return match ($x) {\n    1 => 'a',\n    2, -3 => 'b',\n    'k' => 'c', }; }\nforeach ([1, 2, -3, 'k', 4, 'no', 1.5, null, [1], new ArrayObject] as $x) { tried(fn () => m($x)); }\nclass D { function __destruct() { note('gone'); } }\ntried(fn () => match (new D) {\n    1 => 2,\n    2 => 3 }); note('after');\ntried(fn () => match (m(1)) { 'b' => 1,\n    'c' => match (5) {\n        6 => 7 } });\ntried(fn () => match (m(2)) { 'a' => 1,\n    'b' => match (5) {\n        6 => 7,\n        8 => 9 } });\ntried(fn () => match ($u) {\n    1 => 2 }); note(__LINE__);",
    ),
    over_lines(
        "a match over lines without a table",
        "<?php\ntried(fn () => match (true) {\n    m() === 1 => 'a',\n    m() > 5 => 'b' }); function m() { return 2; }\nconst C = 3; tried(fn () => match (4) {\n    C => 'a',\n    2 => 'b' }); tried(fn () => match (4) {\n    1.5 => 'a',\n    null => 'b' });\ntried(fn () => match (4) {\n    1 => 'a',\n    default => match (3) {\n    1 => 2 } });",
    ),
    over_lines(
        "a match over lines with a table that is worked out",
        "<?php\nclass A { const B = 1; const C = 2; function f($x) { return match ($x) {\n    self::B => 'a',\n    self::C => 'b' }; } }\ntried(fn () => (new A)->f(3)); tried(fn () => (new A)->f(1)); tried(fn () => match (4) {\n    1 => 'a',\n    1 + 1 => 'b' });",
    ),
    over_lines(
        "a match over lines about something over lines",
        "<?php\ntried(fn () => match (abs(\n    -5\n)) {\n    1 => 'a',\n    2 => 'b' });",
    ),
    over_lines(
        "a literal array over lines",
        "<?php\ntried(fn () => strlen([\n    1,\n    2,\n]));",
    ),
    over_lines(
        "calls over lines",
        "<?php\nfunction f(int $a, $b = 0) { return intdiv($a, $b); } class A { public int $p = 1; function g($a) { throw new Exception('g' . $a); } } $a = new A; $z = null;\ntried(fn () => f(\n    1,\n    0\n)); tried(fn () => f(\n    'a' . 'b',\n    1 + 2\n)); tried(fn () => intdiv(\n    1,\n    0\n)); tried(fn () => $a->g(\n    1\n)); tried(fn () => $z->g(\n    1,\n    2\n));\ntried(fn () => f(\n    [\n        1,\n    ],\n    2)); tried(function () { throw new Exception(\n    'a'\n    . 'b'\n); }); tried(fn () => new A(\n    1 + 1\n) instanceof A); tried(fn () => nope(\n    1\n)); tried(fn () => $u[\n    1\n]);\ntried(fn () => $a->nope(\n    [1,\n    2])); tried(fn () => max(\n    [\n    ]\n)); tried(fn () => array_chunk(\n    [1],\n    0\n)); note(__LINE__);",
    ),
    over_lines(
        "operators over lines",
        "<?php\nclass A { public int $p = 1; } $a = new A; $n = 0; $l = ['a' => 1];\ntried(fn () => 5\n    % $n); tried(fn () => 5 +\n    $n -\n    $u); tried(fn () => $l\n    + 1); tried(fn () => 1 <<\n    (0\n    - 1)); tried(fn () => $l[\n    'b'\n]); tried(fn () => 'a'\n    . $l\n    . 'b'); tried(fn () => $n\n    ? 1\n    : $u);\ntried(fn () => $n === 0 &&\n    $u); tried(function () use ($a) { $a->p =\n    'x'\n    . 'y'; }); tried(function (): int { return 'x'\n    . 'y'; }); tried(function () use ($n) { $n[\n    1\n] = 2; return $n; }); note(__LINE__);",
    ),
    over_lines(
        "literal arrays with an error over lines",
        "<?php\nclass A { public int $p = 1; } $a = new A;\ntried(function () use ($a) { $a->p = [\n    1,\n    2\n]; }); tried(function (): int { return [\n    1,\n    2\n]; }); tried(fn () => [\n    1,\n    2\n] + 1); tried(fn () => [\n    1,\n    2\n][5]);",
    ),
    php(
        "an opening tag in capitals",
        "<h1>\n  a</h1>\n<?PHP $x = 2; if ($x > 1): ?>\n<p><?= $x + 1 ?></p>\n<?PHP note(__LINE__); else: ?>no<?Php endif ?>\n<?php switch ($x) { case 1: ?>one<?PHP\ncase 2: note('two'); ?>two<?pHP\n} note(1) ?>in<?PHP\nfunction f() { ?>in f<?PHP } f() ?>\nend <?PHP note(1) ?>\n",
    ),
    php(
        "an opening tag in capitals at the start",
        "<?PHP\ndeclare(strict_types=1); note(1 + 2); function f() { ?>a<?PHP\n} f(); f() ?><?PHP note(2);",
    ),
    php(
        "a yield where a reference is wanted",
        "<?php\nfunction add(&$x) { $x = 1; note($x); } function g() { add(yield 'k' => 1); add((yield 'l' => 2)); add(yield 3); add(x: yield 'm' => 4); note(yield 'n' => 5); } $g = g(); while ($g->valid()) { note($g->key(), $g->current()); $g->send(9); } class A {} function rest() { add(new A); } rest();",
    ),
    php(
        "assert keeps its text",
        "<?php\nfunction f($x) { assert($x > 1 && $x !== 5); return $x + 1; } note(f(2)); try { f(1); } catch (AssertionError $e) { note($e->getMessage(), $e->getLine()); } try { \\assert(!is_int(5)); } catch (AssertionError $e) { note($e->getMessage()); } try { assert(1 > 2, 'own' . 'text'); } catch (AssertionError $e) { note($e->getMessage()); }",
    ),
    php(
        "classes",
        "<?php\ninterface I { const C = 1 + 1; } abstract class B implements I { protected static int $n = 3; abstract function f(int $x = 5): int; static function make(): static { return new static; } function __get($k) { return $k . '?'; } }\nfinal class A extends B { const D = self::C * 2; public array $l = [1, 2]; function f(int $x = self::D): int { return $x > 1 ? $x * self::$n : parent::C; } function __call($m, $a) { return [$m, $a]; } }\nenum E: string { case X = 'x'; case Y = 'y'; static function of($v): self { return self::tryFrom($v) ?? self::X; } function up(): string { return strtoupper($this->value); } } trait T { private $t = 1; function t() { return $this->t += 1; } }\n$a = A::make(); note($a->f(), $a->f(1), $a->nope, $a->other(1), E::of('y')->up(), E::of('q')->up()); $x = new class(4) { use T; function __construct(public readonly int $q) { $this->t(); } }; note($x->q, $x->t(), $a instanceof I, $a::D);",
    ),
    // PHP gives `__toString` a type that is not in the source.
    php(
        "a type that is not written down",
        "<?php\nclass A { function __toString() { note('asked'); return 'a' . 1; } } note('x' . new A, (string) new A);",
    ),
    php(
        "variables with a name that is worked out",
        "<?php\n$n = 'v'; $v = 1; $$n = 2; ${'v' . 'w'} = 3; note($v, $vw, ${'v' . 'w'}); $o = new stdClass; $o->{'a' . 'b'} = 4; $m = 'ab'; note($o->$m, $o->{'a' . 'b'}); class A { static $s = 1; const K = 2; static function f($x) { return $x; } } $c = 'A'; $f = 'f'; note($c::$s, $c::K, $c::$f(1), $c::{'f'}(2), (new ('A'))::K, [new A, 'f'](3)); $a['x' . 1]['y'] = 5; unset($a['x' . 1]['z']); note($a, compact('v', 'm')); extract(['zz' => 1 + 1]); note($zz); function g() { global $gg; $gg = 1; return $GLOBALS['gg']; } note(g());",
    ),
    throws(
        "strict types",
        "<?php\ndeclare(strict_types=1);\nnamespace A\\B;\n\nuse InvalidArgumentException as I;\nconst C = 1;\nfunction f(int $x): string { return (string) ($x + C); }\nclass E extends I {}\n\\note(f(1), namespace\\f(2), \\strlen('a'));\ntry { throw new E('e'); } catch (I $e) { \\note($e::class, $e->getLine()); }\nf('1');",
    ),
    php(
        "several namespaces",
        "<?php\nnamespace A;\nfunction f() { return __NAMESPACE__ . (1 + 1); } \\note(f());\nnamespace B;\nfunction f() { return __NAMESPACE__ . (2 + 1); } \\note(f(), \\A\\f());",
    ),
    php(
        "braced namespaces",
        "<?php\ndeclare(strict_types=1);\nnamespace A { function f() { return __NAMESPACE__ . (1 + 1); } \\note(f()); }\nnamespace { class X { const Y = 1; } note(\\A\\f(), X::Y + 1); }",
    ),
    php(
        "text around the code",
        "<h1>\n  a</h1>\n<?php $x = 2; if ($x > 1): ?>\n<p><?= $x + 1 ?></p>\n<?php note(__LINE__); else: ?>no<?php endif ?>\n<?php for ($i = 0; $i < 2; $i++) { ?>\n  <li><?= $i, 'b' ?>\n<?php } ?>\n<?php function f() { ?>in f<?php } f() ?>\nend <?php note(1) ?>\n",
    ),
    php(
        "only a value",
        "<b><?= strtoupper('a') . 1 ?></b>\n<?php note(2 + 1);",
    ),
    php("a value first", "<?= $x = 1 + 1 ?>\n<?php note($x);"),
    php(
        "a byte order mark",
        "\u{feff}<?php\n$a = 1;\nnote($a + 1, __LINE__);\n",
    ),
    php(
        "a hashbang",
        "#!/usr/bin/env php\n<?php\ndeclare(strict_types=1);\nnamespace A;\n\\note(1 + 1, __LINE__);\n",
    ),
    over_lines(
        "other line ends",
        "<?php\r\ndeclare(strict_types=1);\r\n\r\nfunction f($a,\r\n  $b) {\r\n  // no\r\n  return $a\r\n    + $b;\r\n}\r\nnote(f(1,\r\n  2), __LINE__, trim('a\r\nb'));\r\nif (f(1, 1) > 1) { note('y'); }\r\n",
    ),
    php(
        "declarations are there before the file runs",
        "<?php\nnote(early(1), (new Early)->x()); return early(2);\n\nfunction early($n) { return $n + 1; }\nclass Early { function x() { return 5; } }",
    ),
    php(
        "comments of a declaration",
        "<?php\n/** Of the class. */\nclass A {\n    /** Of the method. */\n    function f() { return 1; }\n}\nnote((new ReflectionClass('A'))->getDocComment(), (new ReflectionMethod('A', 'f'))->getDocComment(), (new ReflectionClass('A'))->getStartLine());",
    ),
    php(
        "data behind the code",
        "<?php\n$f = fopen(__FILE__, 'r'); $s = fseek($f, __COMPILER_HALT_OFFSET__); note(stream_get_contents($f), 1 + 1); __halt_compiler(); 1 + 1",
    ),
    throws(
        "a loop in a loop",
        "<?php\nfor ($i = 0; ; $i++) { while (true) { if ($i > 2) break 2; if ($i == 1) { continue 2; } note($i); break; } } do { note('d'); if ($i--) continue; note('z'); break; } while (true); for ($a = 0, $b = 3; $a < 9, $b > 0; $a++, $b--); note($a, $b);\nforeach (new ArrayIterator([1, 2]) as $k => $v) { if ($v == 2) { throw new OutOfBoundsException((string) $k); } }",
    ),
];

const HOOKS: &[Snippet] = &[
    throws(
        "property hooks",
        "<?php\nclass A { public string $name = 'n' { get { note('get'); return strtoupper($this->name) . 'x'; } set(string $v) { if ($v === '') { throw new ValueError('empty'); } $this->name = $v . '1'; } }\n  public int $twice { get => $this->n * 2; } public int $n = 3 { set => $value + 1; } private array $l = [1, 2]; public array $list { &get { return $this->l; } } public $ref { &get => $this->l; } }\n$a = new A; note($a->name, $a->twice); $a->name = 'q'; $a->n = 5; note($a->name, $a->twice, $a->n); $a->list[] = 3; note($a->list, $a->ref); try { $a->name = ''; } catch (ValueError $e) { note($e->getMessage()); } $a->twice = 1;",
    ),
    php(
        "what else is new",
        "<?php\nclass A { public private(set) int $x = 1; function up() { $this->x++; return $this; } } note(new A()->up()->x, array_any([1, 2], fn ($v) => $v > 1), array_all([1, 2], fn ($v) => $v > 1), array_find([1, 2], fn ($v) => $v > 1));",
    ),
];

const PIPES: &[Snippet] = &[
    php(
        "the pipe operator",
        "<?php\nfunction add($x) { return $x + 1; }\nnote(' ab ' |> trim(...) |> strrev(...) |> (fn ($x) => $x . '!') |> strtoupper(...), 1 + 1 |> add(...), [3, 1] |> array_reverse(...) |> (function ($l) { return $l[0] * 2; }));\n$x = 5 |> 'add'; if ($x > 5) { note($x |> add(...)); } note(array_first([1, 2]), array_last([1, 2]));",
    ),
    php(
        "values that are not used and copies",
        "<?php\n#[\\NoDiscard] function f($x) { note($x); return $x; } (void) f(1 + 1); class A { public $a = 1; public $b = 2; } $c = clone(new A, ['a' => 1 + 2]); note($c->a, $c->b); $d = clone $c; note($d == $c);",
    ),
    php(
        "operators behind a void",
        "<?php\nfunction f($x) { note($x); return $x; } (void) f(1) && f(2); (void)f(0)||f(3)||f(4); ( VOID ) f(1) + f(2) * 3; (void) f(null) ?? f(5); (void) f(6) ? f(7) : f(8); (void) f(9) ?: f(10); (void) f(1) > 2 and f(3); (void) !f(0); (void) $a = f(1) + 1; note($a); (void) /* c */ f(2) . 'b'; (void) (f(1) xor f(0)); (void) f('ab') |> strrev(...); (void) f(new ArrayObject([3]))?->count(); (void) -f(2) <=> f(1);\nfor ((void) f(1) && f(2), $i = 0; $i < 2; $i++, (void) f($i) || f(3)) { (void)\n f(4) &&\n f(5); }",
    ),
];

/// The PHP files under `folder`.
fn files_in(folder: &Path, all: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            files_in(&path, all);
        } else if path.extension().is_some_and(|extension| extension == "php") {
            all.push(path);
        }
    }
}

/// What `php -l` does not take of `files`, each in a file of its own.
fn refused(with: With, files: &[(PathBuf, String)]) -> Vec<String> {
    let folder = TempDir::new().unwrap();
    let mut refused = Vec::new();
    for batch in files.chunks(200) {
        let paths: Vec<PathBuf> = (0..batch.len())
            .map(|index| folder.path().join(format!("{index}.php")))
            .collect();
        for (path, (_, source)) in paths.iter().zip(batch) {
            std::fs::write(path, source).unwrap();
        }
        let output = with
            .command(folder.path())
            .args(["-n", "-d", "display_errors=1", "-l"])
            .args(&paths)
            .output()
            .expect("PHP or Docker is needed for these tests");
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        for (path, (original, _)) in paths.iter().zip(batch) {
            let fine = format!("No syntax errors detected in {}", path.display());
            if !said.lines().any(|line| line == fine) {
                let about = path.display().to_string();
                let why = said.lines().find(|line| line.contains(&about));
                refused.push(format!("{}: {}", original.display(), why.unwrap_or(&said)));
            }
        }
    }
    refused
}

/// Puts every switch in every file of this PHPUnit and gives them to PHP. The files that it
/// does not take as they are do not count.
fn compiles_phpunit(with: With, major: u32) {
    let mut paths = Vec::new();
    let source = common::phpunit_vendor(major).join("phpunit/phpunit/src");
    files_in(&source, &mut paths);
    assert!(paths.len() > 500, "{}", paths.len());
    let (mut switched, mut left_out) = (0, Vec::new());
    let mut files = Vec::new();
    for path in paths {
        let source = std::fs::read_to_string(&path).unwrap();
        let found = found(&source);
        let made: Instrumented = instrument(&source, &found, "tok", Path::new("/runtime.php"));
        assert_eq!(
            source.matches('\n').count(),
            made.source.matches('\n').count(),
            "{}",
            path.display()
        );
        switched += made.switched.len();
        left_out.extend(made.left_out.into_iter().map(|l| (path.clone(), l)));
        files.push((path, made.source));
    }
    println!("{switched} switches in {} files", files.len());
    assert!(switched > 10_000, "{switched}");
    assert!(left_out.is_empty(), "{left_out:#?}");
    let refused = refused(with, &files);
    assert!(refused.is_empty(), "{refused:#?}");
}

/// PHP reads code that is only so deep, so there is an end to the switches around each other.
#[test]
fn php_compiles_the_deepest_switches() {
    let chain = format!("$a{}", " + $b".repeat(210));
    let ternaries = format!("{}1{}", "($a > 1 ? 1 : ".repeat(200), ")".repeat(200));
    let labels = |count: usize| {
        let labels: String = (0..count).map(|at| format!(" case 'c{at}':")).collect();
        format!("0; switch (strtolower($a)) {{{labels} f(); }}")
    };
    let files: Vec<_> = [
        ("labels that share their code", labels(990), false),
        ("more labels than PHP can read", labels(2500), true),
        ("a chain", chain.clone(), true),
        (
            "a chain in calls",
            format!("{}{chain}{}", "f([".repeat(100), "])".repeat(100)),
            true,
        ),
        ("a test in a test", ternaries, false),
    ]
    .into_iter()
    .map(|(name, code, too_deep)| {
        let source = format!("<?php $x = {code};");
        let made = instrument(&source, &found(&source), "tok", Path::new("/runtime.php"));
        assert_eq!(!made.left_out.is_empty(), too_deep, "{name}");
        // Of the labels all or none have a switch.
        assert!(
            made.switched.len() > 900 || made.left_out.len() == 2500,
            "{name}"
        );
        (PathBuf::from(name), made.source)
    })
    .collect();
    let refused = refused(With::Local, &files);
    assert!(refused.is_empty(), "{refused:#?}");
}

#[test]
fn php_compiles_all_of_phpunit_with_every_switch() {
    compiles_phpunit(With::Local, 12);
}

#[test]
#[ignore = "needs Docker with php:8.4-cli"]
fn php_compiles_all_of_phpunit_13_with_every_switch() {
    compiles_phpunit(With::Docker("8.4"), 13);
}
