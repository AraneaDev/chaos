//! Runs instrumented source with real Node: with every switch off it does what the original
//! does, and with one on it does what the change written by hand does.

use chaos::find::{FindOptions, Found};
use chaos::mutant::{Mutant, Place};
use chaos::typescript::find::find_mutants;
use chaos::typescript::instrument::{Instrumented, instrument};
use serde_json::json;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// Reads the snippets from a file. Runs each version of each one in a scope of its own and
/// compares what it logs, the value it ends with and the error it ends with.
const COMPARE: &str = r#"
const fs = require("node:fs"), vm = require("node:vm"), util = require("node:util");
const { stripTypeScriptTypes } = require("node:module");
process.removeAllListeners("warning");
process.on("warning", () => {});
process.on("unhandledRejection", () => {});

function run(source, path, active, names) {
  const log = [];
  const show = (value) =>
    util.types.isPromise(value) ? "a promise" : util.inspect(value, { depth: 6 });
  const scope = vm.createContext({
    log(...values) {
      if (log.length < 200) log.push(values.map(show).join(" "));
      else throw new RangeError("too much");
    },
  }, { microtaskMode: "afterEvaluate" });
  const error = (e) => {
    if (e && e.code === "ERR_SCRIPT_EXECUTION_TIMEOUT") return "no end";
    // What V8 prints for the code that was called differs when that has a switch.
    return names ? String(e && e.name) : String(e);
  };
  scope.error = error;
  if (active !== null) {
    vm.runInContext(fs.readFileSync(__dirname + "/runtime.js", "utf8"), scope);
    scope.__chaos.active = active;
  }
  if (path.endsWith("ts")) source = stripTypeScriptTypes(source, { mode: "transform" });
  let end;
  try {
    const value = vm.runInContext(source, scope, { timeout: 150 });
    // Only `eval` and the like see the value of a statement, and a removed one has none.
    end = names ? "" : "value " + show(value);
  } catch (e) {
    end = "error " + error(e);
  }
  return { log, end, helper: scope.__chaos };
}

let count = 0, wrong = 0;
for (const s of JSON.parse(fs.readFileSync(process.argv[2], "utf8"))) {
  const same = (what, a, b) => {
    const [x, y] = [a, b].map(({ log, end }) => [end, ...log].join("\n    "));
    if (x === y) return;
    wrong++;
    console.log(`${s.name}: ${what}\n  ${x}\n  ${y}`);
  };
  const original = run(s.source, s.path, null, false);
  const plain = run(s.source, s.path, null, true);
  const text = ({ log, end }) => [end, ...log].join("\n");
  if (!s.throws && original.end.startsWith("error")) {
    wrong++;
    console.log(`${s.name}: the snippet itself ends with ${original.end}`);
  }
  const off = run(s.switched, s.path, 0, false);
  same("with every switch off", original, off);
  if (off.helper.depth !== 0 && !off.end.startsWith("error")) {
    wrong++;
    console.log(`${s.name}: still loading`);
  }
  for (const { id, changed, what } of s.mutants) {
    count++;
    const on = run(s.switched, s.path, id, true);
    const hand = run(changed, s.path, null, true);
    same(what, hand, on);
    const noted = off.helper.loading.has(id) || off.helper.reached.has(id);
    if (text(hand) !== text(plain) && !noted) {
      wrong++;
      console.log(`${s.name}: ${what} changes something and is not noted`);
    }
    if (off.helper.loading.has(id) && !on.helper.loading.has(id)) {
      wrong++;
      console.log(`${s.name}: ${what} is not noted when it is on`);
    }
  }
}
console.log(JSON.stringify({ count, wrong }));
"#;

const RUNTIME: &str = include_str!("../src/typescript/js/chaos_runtime.js");

struct Snippet {
    name: &'static str,
    path: &'static str,
    source: &'static str,
}

fn js(name: &'static str, source: &'static str) -> Snippet {
    let path = "a.cjs";
    Snippet { name, path, source }
}

fn ts(name: &'static str, source: &'static str) -> Snippet {
    let path = "a.ts";
    Snippet { name, path, source }
}

fn found(source: &str, path: &str) -> Found {
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    find_mutants(source, Path::new(path), &options).unwrap()
}

fn instrumented(source: &str, path: &str) -> Instrumented {
    instrument(source, Path::new(path), &found(source, path), "tok").unwrap()
}

/// The change as somebody would type it, with brackets around what has an operator.
fn by_hand(source: &str, m: &Mutant) -> String {
    let (before, after) = (&source[..m.span.start], &source[m.span.end..]);
    let mut code = m.code().to_string();
    // The line after it would go on with the new text, where it did not with the old.
    if ["\n(", "\n[", "\n`"]
        .iter()
        .any(|line| after.starts_with(line))
        && !code.ends_with(';')
    {
        code.push(';');
    }
    // What a line starts with in these snippets is a statement.
    let starts = before.ends_with('\n') && !before.ends_with("?\n");
    let space = if before.ends_with(char::is_alphabetic) {
        " "
    } else {
        ""
    };
    let operator = !starts
        && (code.contains([' ', '{']) || code.starts_with(['-', '+', '!']))
        && !code.starts_with(['`', '"']);
    if m.place == Place::Expression && operator && !code.contains("?.") && !code.contains("delete")
    {
        format!("{before}({code}){after}")
    } else {
        format!("{before}{space}{code}{after}")
    }
}

fn node(folder: &Path, args: &[&str]) -> std::process::Output {
    Command::new("node")
        .current_dir(folder)
        .args(args)
        .output()
        .expect("node is installed")
}

/// Runs every mutant of every snippet both ways, and gives how many there were.
fn compare(snippets: &[Snippet]) -> serde_json::Value {
    let folder = TempDir::new().unwrap();
    let cases: Vec<_> = snippets
        .iter()
        .map(|s| {
            let found = found(s.source, s.path);
            let made = instrument(s.source, Path::new(s.path), &found, "tok").unwrap();
            assert_eq!(made.left_out, [], "{}", s.name);
            let mutants: Vec<_> = (found.mutants.iter())
                .map(|m| {
                    let what = format!("{}:{} {} -> {}", m.line, m.column, m.original, m.code());
                    json!({ "id": m.id, "changed": by_hand(s.source, m), "what": what })
                })
                .collect();
            json!({
                "name": s.name,
                "path": s.path,
                "source": s.source,
                "switched": made.source,
                "throws": s.name.contains("throws"),
                "mutants": mutants,
            })
        })
        .collect();
    std::fs::write(folder.path().join("runtime.js"), RUNTIME).unwrap();
    std::fs::write(folder.path().join("compare.cjs"), COMPARE).unwrap();
    let text = serde_json::to_string(&cases).unwrap();
    std::fs::write(folder.path().join("cases.json"), text).unwrap();
    let output = node(folder.path(), &["compare.cjs", "cases.json"]);
    let out = String::from_utf8(output.stdout).unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{out}{error}");
    let result: serde_json::Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
    assert_eq!(result["wrong"], 0, "{out}");
    result
}

#[test]
fn a_switch_does_what_the_change_does() {
    let snippets = [
        js(
            "this",
            "const o = { n: 2, f() { return this.n + 1; }, g() { return (() => this.n * 2)(); } }; log(o.f(), o.g());\nfunction F() { this.a = this.b || 3; } log(new F().a);",
        ),
        js(
            "super",
            "class A { c() { return 1; } get d() { return 4; } static s() { return 's'; } }\nclass B extends A { constructor() { super(); this.x = super.c() + 1; } c() { return super.c() + super.d; } static s() { return super.s() + 1; } }\nlog(new B().c(), new B().x, B.s());",
        ),
        js(
            "super with fields",
            "class A { constructor(a) { this.a = a; } }\nclass B extends A { #c = 2; b = 1 + 1; constructor(a) { super(a + 1); this.a += this.#c; } }\nlog(new B(3).a, new B(3).b);",
        ),
        js(
            "await",
            "const t = (v) => ({ then(r) { log('asked', v); r(v); } });\nasync function f(a) { const b = await t(a) + 1; if (await t(b) > 2) { await t(9); } return await t(b * 2); }\n(async () => { try { log(await f(1), await f(5)); for await (const x of [t(1), 2]) { log(x + 1); } } catch (e) { log(error(e)); } })();",
        ),
        js(
            "yield",
            "function* g(a) { const b = (yield a + 1) || 3; if (b > 2) { yield* [b, b - 1]; } const c = yield; return c ? 1 : 2; }\nconst i = g(1); log(i.next(), i.next(0), i.next(), i.next(), i.next(true), i.next()); log([...g(5)]);",
        ),
        js(
            "async generator",
            "async function* g(n) { while (n > 0) { yield n; n -= 1; } }\n(async () => { try { for await (const x of g(2)) { log(x); } } catch (e) { log(error(e)); } })();",
        ),
        js(
            "delete",
            "const o = { a: { b: 1, c: 2 }, n: null }; log(delete o?.a.b, o); log(delete o.n?.b.c); log(delete (o?.a).c, o); log(delete o.a?.[`b` + 1]);",
        ),
        js(
            "typeof",
            "log(typeof nothing, typeof nothing === 'undefined', typeof nothing !== 'undefined' ? nothing : 2); if (typeof nothing === 'undefined' || nothing) { log('x'); }",
        ),
        js(
            "callee",
            "const o = { n: 5, f() { return this === undefined ? 'none' : this.n; } };\nlog((o?.f)(), o?.f(), (o?.f)`a`, (o?.f)?.(), ((o?.f))().toFixed?.(1), (o?.['f'])()); const p = null; log(p?.f(), p?.f.g().h[1 + 1]);\nlog([3, 1, 2].slice().sort().map((x) => x + 1));",
        ),
        js(
            "callee of a class",
            "class A { #f() { return this.n; } n = 4; g(a) { return (a?.#f)() + a?.#f() + (a?.#f()); } } log(new A().g(new A()));",
        ),
        js(
            "names",
            "const f = () => 1, g = function () {}, h = class {}; let i, j; i ||= () => {}; j ??= class { static a = 1 }; const { k = () => 2, l = class {} } = {}; const o = { m: () => {}, n() {}, ['o' + 1]: () => {} };\nlog(f.name, g.name, h.name, i.name, j.name, k.name, l.name, o.m.name, o.n.name, o.o1.name); const r = () => () => 1, s = () => function () {}; log([r().name], [s().name]);\nfunction p(a, b = 1, ...c) { return a; } log(p.length, p.name, ((a, b) => a + b).length);",
        ),
        js(
            "arrows",
            "function f(a) { return [(...b) => this.n + a + arguments.length, async (b = a + 1) => [this.n, b, arguments[0]], ({ c }, [d] = [4]) => c + d]; } const [x, y, z] = f.call({ n: 1 }, 2); log(x.length, x(5), y.length, z.length); y().then((v) => log(v)); try { log(z({ c: 3 }), z.name, z({})); z(); } catch (e) { log(error(e)); }\nconst g = (a) => (b) => (c, d) => a + b + c; log(g(1)(2)(3), g.name, g.length, g(1)(2).length); log([1, 2].map((a, i) => a * i)); (async () => { const t = async (a) => a; log(await t(1), t.name, await (async () => 3)()); for (const u of [async () => 1]) log(u().then !== undefined); })();",
        ),
        js(
            "names of arrows",
            "const a = (x) => x, b = ((x) => x), c = async () => 1; let d, e, h, i, j; d = (x) => x; (e) = (x) => x; h ||= (x) => x; i ??= async () => 2; j = [(x) => x][0]; log(a.name, b.name, c.name, d.name, e.name, h.name, i.name, j.name, ((x) => x).name);\nlet n = 0; const s = Symbol('s'), k = () => 'k' + ++n; const o = { a: (x) => x, 'b c': (x) => x, 0x10: (x) => x, [k()]: (x) => x, [s]: (x) => x, ['l' + 1]: (x) => x, ['q']: (x) => x, ...{ r: (x) => x }, __proto__: (x) => x }; for (const key of Reflect.ownKeys(o)) log(key, o[key].name, o[key].length); log(n, Object.getPrototypeOf(o).name); o.late = (x) => x; log(o.late.name);\nconst { p = (x) => x, w: v = (x) => x } = {}, [q = (x) => x] = []; let r, t; ({ r = (x) => x, z: t = (x) => x } = {}); log(p.name, v.name, q.name, r.name, t.name); function f(y = (x) => x, { z = (x) => x } = {}) { return [y.name, z.name]; } log(f());\nclass A { a = (x) => [x, this.b]; #c = (x) => x; static d = async () => 1; 'e f' = (x) => x; ['g'] = (x) => x; b = 2; names() { return [this.a.name, this.#c.name, A.d.name, this['e f'].name, this.g.name, this.a(1)]; } } log(new A().names()); const { __proto__ = (x) => x } = Object.create(null); log(__proto__.name);",
        ),
        js(
            "names in brackets",
            "let a, b, c, d, e, f, g, h; const o = {}; ({ p: (a) = (x) => x, q: ((b)) = () => 1, r: c = (x) => x, d = (x) => x } = {}); [(e) = (x) => x, f = (x) => x, o.g = (x) => x, /* ( */ g = (x) => x, ( /* a */ h) = (x) => x] = []; log([a, b, c, d, e, f, o.g, g, h].map((f) => [f.name, f(1)]));\nlet i, j, k; for ((i) = (x) => x; ;) break; (j) ||= (x) => x; (k) = (x) => x; log([i, j, k].map((f) => [f.name, f(1)]));",
        ),
        ts(
            "names in a namespace",
            "namespace N { export const f = (x: number) => x, { g = () => 1, h: [i = () => 2] } = { h: [] } as any; const j = () => 3; export let k = class {}; export function l() { const m = () => 4; return m; } export const o = { p: () => 5 }; log(f.name, g.name, i.name, j.name, k.name, l().name, o.p.name); export namespace O { export const q = () => 6; const r = () => 7; log(q.name, r.name); } if (k) { const s = () => 8; log(s.name); } }\nconst t = () => 9; log(t.name, (N as any).f(1));",
        ),
        ts(
            "names for variables of a namespace",
            "const fn = [] as any[]; namespace N { export let f: any, [g]: any = [1], h: any; f = (x: any) => x; fn.push(f); [g = (x: any) => x] = [] as any; fn.push(g); h ??= class {}; fn.push(h); ({ f = (x: any) => x } = {} as any); fn.push(f); ({ a: f = (x: any) => x } = {} as any); fn.push(f); (f as any) = (x: any) => x; fn.push(f); early(); { let f: any; f = (x: any) => x; fn.push(f); } function early() { late = (x: any) => x; fn.push(late); } export let late: any; let own: any; own = (x: any) => x; fn.push(own); export namespace M { f = (x: any) => x; fn.push(f); } } fn.forEach((f) => log(f.name));",
        ),
        ts(
            "names for variables with a type around them",
            "let a: any, b: any, c: any, d: any, e: any, f: any, g: any, h: any, i: any; (a as any) = (x: any) => x; b! = (x: any) => x; [c! = (x: any) => x] = [] as any; (<any>d) = class {}; (e satisfies any) ??= (x: any) => x; ({ p: (f as any) = (x: any) => x } = {} as any); ((g) as any)! = (x: any) => x; (h) = (x: any) => x; [(i) = (x: any) => x] = [] as any; for (const f_ of [a, b, c, d, e, f, g, h, i]) log(f_.name); const o: any = {}; (o.k as any) = (x: any) => x; log(o.k.name);",
        ),
        js(
            "optional chains",
            "const o = { a: { b: [1, { c: () => ({ d: 3 }) }] } }, n = null;\nlog(o?.a.b[1]?.c().d, n?.a.b.c(), o.x?.a.b.c, o.a?.b?.[0], o.x?.(1), n?.[log('no')].a, (n?.a)?.b, o.a?.b.slice(0, 1).length);\nlog(o.a?.b.filter((x) => x > 0).map((x) => x)?.length); log((o.a.b || n)?.slice(1)?.length.toFixed(1)); try { log((n?.a).b); } catch (e) { log(error(e)); }",
        ),
        js(
            "tagged templates",
            "const seen = []; const tag = (s, ...v) => { seen.push(s); return s.raw.join('|') + v.join(','); };\nconst o = { t(s, ...v) { return this === o && s.length + v.length; } };\nfor (const i of [1, 2]) { log(tag`a${i + 1}\\n\\unicode`, o.t`x${i}`, tag`b`.length); } log(seen[0] === seen[3], `a${1 + 1}b`, ``);",
        ),
        js(
            "destructuring defaults",
            "const { a = 1 + 1, b: { c = [1] } = {}, ...d } = { e: 1 }; log(a, c, d); let x, y; [x = 2 * 3, y = x > 1] = [undefined, null]; log(x, y); ({ x = { f: 1 }, y: y = !x } = {}); log(x, y);\nfunction f({ a = 1, b = a + 1 } = {}, c = a && b, [d = 3] = []) { return [a, b, c, d]; } const b = 0; log(f(), f({ a: 5 }), f({}, 1, [2]), f.length);",
        ),
        js(
            "labels",
            "outer: for (let i = 0; i < 4; i++) { for (let j = 0; ; j++) { if (j === 2) continue outer; if (i === 2) break outer; log(i, j); } }\nblock: { log('in'); if (typeof log === 'function') break block; log('never'); } a: b: for (const x of [1, 2, 3]) { if (x === 2) continue a; log(x); }",
        ),
        js(
            "loops",
            "let i = 0; while (i < 3) { i++; if (i === 2) continue; log(i); } do { i--; } while (i > 0); do log(i); while (i++ < 1)\nfor (;;) { if (i++ > 4) break; } for (let a = 1, b = ('x' in { x: 1 }); a < 3; a++) log(a, b); for (i = 0; ; ) { if (++i > 2) break; } log(i); const fs = []; for (let k = 0; ; k++) { if (k > 2) break; fs.push(() => k); } log(fs.map((f) => f()));",
        ),
        js(
            "cases",
            "function f(x) { switch (x) { case 1: log('one'); case 2: { log('two'); break; } case 3: case 4: log('four'); break; default: log('other'); case 5: log('five') } return x; }\nfor (const x of [1, 2, 3, 4, 5, 6]) log(f(x));",
        ),
        js(
            "cases that declare",
            "const t = (v) => (log('test', v), v); function f(x) { switch (x) { case t(1): let a = x + 1; log(a); break; case t(2): const b = 1; log(b); case t(3): function g() { return 'g'; } log(g()); break; case 4: class C {} log(typeof C); } return 'end'; }\nfor (const x of [1, 2, 3, 4, 5]) log(f(x)); switch (1) { case 1: let z = 1; default: log(typeof t); } switch (1) { default: let q = 1; log(q); }",
        ),
        js(
            "what a skipped case declares",
            "switch (1) { case 1: let a = 5, { b, c: d } = { b: 6, c: 1 }; log(a, b, d); default: log(typeof a, typeof b, typeof d); }\nswitch (2) { case 2: let { g } = { g: 1 }, [i, , j] = [7, 8, 9]; log(g, i, j); default: log(typeof g, typeof i, typeof j); }",
        ),
        js(
            "cases that declare together",
            "function f(x) { switch (x) { case 0: log(0); return; case 1: case 1 + 1: const a = x * 2; log(a); break; case 3: { if (x) throw 1; else { break } } case 4: let [b] = [x], { c, length: d } = 'e', f = () => {}\n  ;[1].map(log); log(b, c, d, f.name); case 6: let g = x++\n  default: log('d'); } }\nfor (const x of [0, 1, 2, 4, 5, 6]) log(f(x));",
        ),
        js(
            "directives",
            "'use strict'\n'use other'\nlog((function () { return this; })());\nfunction f() { 'use strict'; return this === undefined; } function g() { \"use strict\"\nlog(this); } g(); log(f());",
        ),
        js(
            "no directive",
            "function f() { return this === undefined; } log(f()); try { undeclared = 1; log(undeclared); } catch (e) { log(error(e)); }",
        ),
        js(
            "no semicolons",
            "let a = 1\nlet b = a++\n;[1].forEach((x) => log(x))\na = b\nlog(a) || log(b)\nlog(a) && log(b)\na++\nlog(a)\nlet i = a--\nlog(i)\nif (a) log(1)\nelse log(2)\nif (b) i++\nelse i--\nif (b)\n  i += 1\nelse\n  i -= 1\ndo a++\nwhile (a < 5)\nlog(a, i)\nconst f = () => i++\nlog(f()), f()\nclass C {\n  x = 1\n  y = a++\n  'm'() { return 1 }\n  z = 2\n  static 'n'() { return 2 }\n}\nlog(new C(), new C().m?.(), C.n?.())\nfunction g() {\n  return a++\n}\nlog(g(), a)",
        ),
        js(
            "lines that end a statement",
            "let i = 1\ni++\n[1, 2].forEach((x) => log(x))\nlet a = i++\n(function () { log('called') })()\na = i--\n`x`.split('').map((x) => log(x))\nconst f = () => i++\n(log)(i)\nclass A {\n  *z() { yield }\n  x = i++\n  ['y'] = 2\n}\nlog(new A(), f())\nfunction g() {\n  if (a) throw i++\n  [3].map(log)\n}\ntry { g() } catch (e) { log(e) }",
        ),
        js(
            "words without a space",
            "const f = (a) => { if (a)throw\"x\"; else[1].forEach(log); return\"b\" + a; }; log(f(0)); try { f(1); } catch (e) { log(e); } if (0) log(1); else(log)(2); for (const x of[1 + 1]) log(x); do[3].map(log); while (0) log(typeof[], void 0 || 1); switch (1) { case 1:log(1) }",
        ),
        js(
            "blocks",
            "function f(a) { if (a) { log('yes'); } else { log('no'); } if (a) if (a > 1) log('big'); else log('small'); try { if (a > 2) throw new Error('x'); } catch (e) { log(e.message); } finally { log('end'); } { let a = 5; log(a); } }\nf(0); f(1); f(2); f(3); class A { static a = 1; static { this.a = 2; log(this.a); } } log(A.a);",
        ),
        js(
            "hoisting",
            "log(f(), typeof g, v); { function g() { return 1; } log(g()); } function f() { return h(); function h() { return 'h'; } } var v = 1; { log(k()); function k() { return 2; } } log(typeof k);",
        ),
        js(
            "assignments",
            "let a = 5; a += 2; a -= 1; a *= 3; a <<= 1; a ||= 4; a &&= a - 1; let b = null; b ??= 7; const o = { x: 1 }; let n = 0; const k = () => (n++, 'x'); o[k()] += 5; o[k()]++; --o[k()]; log(a, b, o, n);",
        ),
        js(
            "operators",
            "const t = (v) => (log(v), v); log(t(1) + t(2) * t(3), t(0) || t(1) && t(2), (t(null) ?? t(3)) || 1, -t(1) - -t(2), !t(0), ~t(1), 2 ** 3 ** 1, t(1) < t(2) === true, 5 % 3, 1 << 2 >> 1, 'a' in { a: 1 }, 1n + 2n);",
        ),
        js(
            "literals",
            "log([1, [2, 3]], {}, { a: 1, ...{ b: 2 } }, [], /a+b/.test('aab'), 1 .toFixed(1), 1.5.toFixed(), new Array(2), Array(1, 2), new Array().length, 'x\\'y', [1, 2, 3].some((x) => x > 2), Math.min(1, 2), 'abc'.trim().startsWith('a')); const o = { 1: 2, 'b': 3, [1 + 1]: 4 }; log(o);",
        ),
        js(
            "class keys",
            "class A { 'a'() { return 1; } static 'b'() { return 2; } get 'c'() { return 3; } async 'd'() {} *'e'() { yield 1; } ['f']() { return 6; } } const p = A.prototype; log(Object.getOwnPropertyNames(p).sort(), Object.getOwnPropertyNames(A).sort());",
        ),
        js(
            "conditions",
            "const t = (v) => (log(v), v); class A { #p = 1; static has(o) { return #p in o; } } function f(a, b) { let c; if (c = a) log('set', c); if (a, b) log('last'); if (a ? b : 1) log('chosen'); if (a ?? b) log('there'); if (a?.length) log('long'); if (a + b) log('sum'); if (!a && !(c = b) && t(c) !== 2) log('none'); a && t('ran'); a || b || t('late'); for (a && t('start'); c--; b && t('next')) log(c); return [a && t(b), a || t(b) || 5, !(a && b), a instanceof A, A.has(Object(a))]; }\nfor (const a of [0, 'x', null, new A()]) for (const b of [0, 2]) log(f(a, b)); (async () => { if (await t(0)) log('yes'); else log('no'); do log('once'); while (await t(0)); })(); function* g() { while (yield 1) log('on'); } const i = g(); log(i.next(), i.next(1), i.next(0));",
        ),
        js("throws", "log(1 + 1); null.x;"),
        js("value at the end", "1 + 1; let a = 2; a * 4;"),
        js(
            "new",
            "function F(a) { this.a = a; } const o = { f: F, g: () => F }; log(new F(1 + 1), new (o?.f)(2), new (o.g())(3), new o.f([1].length).a, new (class { b = 1 + 1 })().b);",
        ),
        js(
            "regular expressions",
            "const r = /a/g; let n = 0; while (r.test('aaa')) { if (n++ > 5) break; } log(n, 'a.b'.split(/\\./), new RegExp('^a').test('ba'), 'x1'.replace(/\\d/g, (d) => d + 1));",
        ),
        js(
            "comments",
            "const a = 1 // one\n  + 2 /* two\n  lines */ + 3; const f = (x) => x // if\n  && a || // or\n  `t\n  u${a}`; log(a, f(1), f(0), [ // first\n  1, // '\n  2\n].filter(function (x) {\n  // `\n  log(x)\n  return x > 1\n})); log(f // c\n  ?.(2));",
        ),
        ts(
            "types",
            "const a = [1, 2] as const; const b = ['x'] as string[]; let c: number | undefined = a[0]! + 1; const d = <number>c + 1; const e = { f: 1 } satisfies object; type T = typeof e; interface I { g(): T }\nfunction f<U extends I>(x: U | null, y?: number): asserts x is U { if (!x) { throw new Error('x'); } }\nf<I>({ g: () => e }); log(a, b, c, d, e, (c as any) > 1 ? <any>[1] : null);",
        ),
        ts(
            "typed arrows",
            "const f = <T,>(a: T, { b }: { b: number } = { b: 1 }): [T, number] => [a, b]; const g = (async <T>(a: T) => a) as <T>(a: T) => Promise<T>; const h = (<any>((a?: number) => a)) satisfies object; log(f(2), f.name, f.length, g.name, g.length, h.name, h.length);\nclass A { declare z: number; private readonly a: (x: number) => number = (x) => x; static #b = (x: any) => x; n() { return [this.a.name, A.#b.name]; } } log(new A().n());",
        ),
        ts(
            "narrowing",
            "type A = { kind: 'a'; n: number } | { kind: 'b'; s?: string }; const f = (a: A): unknown => { if (a.kind === 'a') { return a.n + 1; } return (a?.s)!.length + (a.s as string)!.slice(1)!.length; }; log(f({ kind: 'a', n: 1 }), f({ kind: 'b', s: 'xyz' })); const o: any = { p() { return this === o; } }; log((o?.p as any)(), (o?.p)!(), o?.p!());",
        ),
        ts(
            "overloads",
            "function f(a: string): string\nfunction f(a: number): number\nfunction f(a: any) { return a + a }\nlog(f(1), f('a'))\nconst g = (x: any) => x && ((): number => {\n  type Q = number\n  interface R { a: Q\n b: Q }\n  let q: R = { a: 1, b: 2 }\n  return q.a + q.b\n})()\nlog(g(1))\nabstract class C { abstract a(): void; 'b'?: number; c() { return 1 } }\nlog(new (class extends C { a() {} })().c())",
        ),
    ];
    let result = compare(&snippets);
    let count = result["count"].as_u64().unwrap();
    assert!(count > 700, "{count}");
    println!("{count} mutants compared");
}

/// Writes the files, runs the first one with `node` and gives what it prints.
fn run(files: &[(&str, &str)]) -> String {
    let folder = TempDir::new().unwrap();
    for (name, text) in files {
        std::fs::write(folder.path().join(name), text).unwrap();
    }
    let output = node(folder.path(), &[files[0].0]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{error}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn a_module_can_be_called_before_it_has_run() {
    let a =
        "import { b } from './b.mjs';\nexport function a(x) { return x + 1; }\nexport const c = b;";
    let made = instrumented(a, "a.mjs");
    let b = "import { a } from './a.mjs';\nexport const b = a(1);";
    let main = "import { c } from './a.mjs'; import { b } from './b.mjs';
        const h = globalThis.__chaos;
        console.log(b, c, h.active, [...h.tokens], h.loading.size, h.reached.size, h.depth);";
    let out = run(&[("m.mjs", main), ("a.mjs", &made.source), ("b.mjs", b)]);
    // `b` is made while `a` waits for it, so nothing of `a` has started to load.
    let count = made.switched.len();
    assert_eq!(out, format!("2 2 0 [ 'tok' ] {count} 0 0\n"));
}

#[test]
fn a_module_and_a_script_note_what_is_reached_when() {
    for (name, start, main) in [
        ("a.cjs", "exports.f = ", "const { f } = require('./a.cjs');"),
        ("a.mjs", "export const f = ", "import { f } from './a.mjs';"),
        ("a.ts", "export const f = ", "import { f } from './a.ts';"),
    ] {
        let source = format!("{start}(a) =>\n  a > 1;\nlet b = [];\n");
        let made = instrumented(&source, name);
        let main = format!(
            "{main} const h = globalThis.__chaos; const ids = (s) => [...s].join(); const early = ids(h.loading);
            console.log(ids(h.loading), ids(h.reached));
            h.start(); f(1); f(2); console.log(ids(h.take()), ids(h.loading) === early); h.start(); f(1); console.log(ids(h.take()));
            h.active = 2; console.log(f(5), f(1)); console.log(Object.keys(globalThis).includes('__chaos'));"
        );
        let mutants = found(&source, name).mutants;
        let ids = |from: usize| {
            let is_late = |id: u32| mutants[id as usize - 1].line == 2;
            let ids = mutants
                .iter()
                .map(|m| m.id)
                .filter(|id| is_late(*id) == (from == 1));
            ids.map(|id| id.to_string()).collect::<Vec<_>>().join(",")
        };
        let main_name = if name == "a.cjs" { "m.cjs" } else { "m.mjs" };
        let out = run(&[(main_name, &main), (name, &made.source)]);
        assert_eq!(mutants[1].code(), "undefined");
        let expected = format!(
            "{} \n{} true\n{}\nundefined undefined\nfalse\n",
            ids(2),
            ids(1),
            ids(1)
        );
        assert_eq!(out, expected, "{name}");
    }
}

#[test]
fn a_default_export_keeps_its_name() {
    for value in ["(a) => a", "((a) => a)", "async (a) => a"] {
        let made = instrumented(&format!("export default {value};"), "a.mjs");
        assert!(made.source.contains("() => undefined"));
        let main = "import f from './a.mjs'; console.log(f.name, f.length, await f(2));
            globalThis.__chaos.active = 1; const { default: g } = await import('./a.mjs?again');
            console.log(g.length, g(2));";
        let out = run(&[("m.mjs", main), ("a.mjs", &made.source)]);
        assert_eq!(out, "default 1 2\n0 undefined\n", "{value}");
    }
}

/// Node reads the names of `import { a } from './a.cjs'` from the text of the file, without
/// running it. Here are the names that it finds, where `b` and `c` are those of the other files.
/// What TypeScript allows in such an object. Node takes the types out of a `.cts` before it reads
/// the names, and vitest hands on JavaScript.
#[test]
fn types_in_the_exported_object_cost_no_mutants_and_no_names() {
    let cases = [
        "{ first<T>(list: T[]): T { return list[0]; }, add, big(a: number) { return a > 10; } }",
        "{ add, first<T, U extends T = T>(list: T[]) { return list[0]; } }",
        "{ add, async first<T>(list: T[]) { return list[0]; } }",
        "{ add, async *first<T>(list: T[]) { yield list[0]; } }",
        "{ add, get first(): number { return 1; }, set first(a: number) {} }",
        "{ add, get<T>(a: T) { return a; }, big: 1 }",
        "{ add, async: add, set: add }",
        "{ add, get, set }",
        "{ add, 'a-b'<T>(a: T) { return a; } }",
        "{ add, [add.name as string]: 1 }",
        "{ add: add as any, big: 1 }",
        "{ add: <any>add, big: 1 }",
        "{ add: add!, big: add }",
        "{ add: add satisfies object, big: 1 }",
        "{ add: add<number>, big: 1 }",
        "{ add: (a: number): a is 1 => a > 1, big: 1 }",
        "{ add, big: function <T>(this: T) { return 1; } }",
        "{ add, ...(require('./b.cjs') as object) }",
        "{ add, ...require('./b.cjs') as object, big: add }",
        "{ add, big: add } as const",
        "{ add, big: add } satisfies object",
        "<any>{ add, big: add }",
        "{ add, big: class<T> { @add a?: T; private readonly b = 1; declare c: T; static #d(): void; static #d() {} } }",
        "require('./b.cjs') as any",
        "(require('./b.cjs') as any)",
        "{ add: (add as any), ...(<any>require('./b.cjs')), big: add , c: add }",
        "{ add: add , big: add }",
    ];
    let start = "const add: any = (a: number) => a + 1;\nfunction over(a: string): void;\nfunction over(a: any) { exports.over = a > 1; }\n(exports as any).cast = 1;\nabstract class A<T> { abstract a(): T; protected constructor(b?: T) {} c?(): void; }\ninterface I { exports: 1 }\nObject.defineProperty(exports as any, 'given', { value: 1 });\nvar _b: any = require('./b.cjs');\n";
    let folder = TempDir::new().unwrap();
    std::fs::write(folder.path().join("b.cjs"), "exports.b = 1;").unwrap();
    let mut wrong = Vec::new();
    for (index, value) in cases.iter().enumerate() {
        for path in ["a.cts", "a.ts", "a.tsx"] {
            let source = format!("{start}module.exports = {value};\n");
            if path != "a.ts" && value.contains("<any>") {
                continue;
            }
            let options = FindOptions::default();
            let found = find_mutants(&source, Path::new(path), &options).unwrap();
            let token = format!("{index}");
            match instrument(&source, Path::new(path), &found, &token) {
                Ok(made) if made.left_out.is_empty() && made.notes.is_empty() => {
                    let file = |version| folder.path().join(format!("{index}-{version}.cts"));
                    std::fs::write(file(0), &source).unwrap();
                    std::fs::write(file(1), &made.source).unwrap();
                }
                Ok(made) => wrong.push(format!(
                    "{path}: {value}: {:?} {:?}",
                    made.left_out, made.notes
                )),
                Err(skipped) => {
                    wrong.push(format!("{path}: {value}: all {} left out", skipped.len()))
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let main = "import fs from 'node:fs'; import { stripTypeScriptTypes } from 'node:module';
        const names = async (file, mode) => {
            const text = stripTypeScriptTypes(fs.readFileSync(file, 'utf8'), { mode });
            fs.writeFileSync(`${file}.${mode}.cjs`, `return;${text}`);
            return Object.keys(await import(`./${file}.${mode}.cjs`)).filter((k) => k !== 'module.exports').sort().join(' ');
        };
        const found = [];
        for (let i = 0; i < COUNT; i++) found.push(
            await Promise.all(['strip', 'transform'].map((mode) =>
                Promise.all([0, 1].map((v) => names(`${i}-${v}.cts`, mode).catch((e) => `${e}`))))));
        console.log(JSON.stringify(found));";
    let main = main.replace("COUNT", &cases.len().to_string());
    std::fs::write(folder.path().join("m.mjs"), main).unwrap();
    let output = node(folder.path(), &["m.mjs"]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{error}");
    let found: Vec<[[String; 2]; 2]> = serde_json::from_slice(&output.stdout).unwrap();
    for (value, modes) in cases.iter().zip(&found) {
        // Vite writes the code anew too. Without that, when Node only leaves the types out, it
        // can find fewer names in the original, never more.
        let [strip, transform] = modes;
        let has = |all: &str, one: &str| all.split(' ').any(|name| name == one);
        let is_lost = strip[0].split(' ').any(|name| !has(&strip[1], name));
        // Node does not know decorators.
        let is_read = transform[0].contains("cast default") || value.contains('@');
        assert!(is_read, "{value}: {modes:?}");
        if transform[0] != transform[1] || is_lost {
            wrong.push(format!("{value}\n  {modes:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn node_finds_the_same_names_in_a_commonjs_file() {
    let star = "Object.keys(_b).forEach(function (key) {\n  if (key === 'default' || key === '__esModule') return;\n  if (key in exports && exports[key] === _b[key]) return;\n  Object.defineProperty(exports, key, {\n    enumerable: true,\n    get: function () {\n      return _b[key];\n    }\n  });\n});";
    let of_b = |source: &str| source.replace("LOOP", star);
    let cases = [
        ("module.exports = { x, 'y-z': x, z: _b.q, w };", "x y-z z"),
        (
            "'use strict';\nmodule.exports = {\n  x: f, // one\n  y: g,\n  z: 1 + 1,\n  w,\n};",
            "x y",
        ),
        ("module.exports = { x: f(1), w };", "x"),
        ("module.exports = { x: f , w };", "x"),
        ("module.exports = { get x() { return 1; }, w };", "?"),
        ("module.exports = { v, set x(a) { }, w };", "?"),
        ("module.exports = { async x() { return 1; }, w };", "?"),
        ("module.exports = { x() { return 1; }, w };", "x"),
        (
            "module.exports = { x, ...require('./b.cjs'), y, ...other, z, [w]: 1, v };",
            "b x y z",
        ),
        ("module.exports = { ...require('./b.cjs').more, y };", "b"),
        (
            "if (f) module.exports = { x }; else module.exports = { y };",
            "x y",
        ),
        ("a = module.exports = exports = { x };", ""),
        (
            "(function () { module.exports = { x, default: x }; })();",
            "default x",
        ),
        ("module.exports = require('./b.cjs');", "b"),
        (
            "module.exports = require('./b.cjs');\nmodule.exports = require('./c.cjs')(1);",
            "c",
        ),
        (
            "module.exports = require('./b.cjs'); module.exports = f(1);",
            "",
        ),
        ("module.exports = f ? { x } : { y };", ""),
        (
            "exports.x = exports['y-w'] = void 0; exports.x = a > 1; module.exports.z = () => 1;",
            "x y-w z",
        ),
        (
            "exports.x += 1; foo.exports.y = 1; 'exports.z = 1'; /* exports.w = 1 */",
            "",
        ),
        (
            "Object.defineProperty(exports, '__esModule', { value: true });\nexports.x = 1;",
            "__esModule x",
        ),
        (
            "Object.defineProperty(exports, 'x', { enumerable: true, value: 1 + 1 });",
            "x",
        ),
        (
            "Object.defineProperty(exports, 'x', { enumerable: true, get: function () { return b.x; } });",
            "x",
        ),
        (
            "Object.defineProperty(module.exports, 'x', { get() { return b; } });",
            "x",
        ),
        (
            "Object.defineProperty(exports, 'x', { get: function () { return b + 1; } });",
            "",
        ),
        (
            "exports.x = 1; exports.y = 1; Object.defineProperty(exports, 'x', { get: function () { return b + 1; } });",
            "?",
        ),
        (
            "Object.defineProperty(exports, 'x', { configurable: true, value: 1 });",
            "",
        ),
        ("var _b = require('./b.cjs');\nLOOP\nexports.x = 1;", "b x"),
        (
            "const _b = _interopRequireWildcard(require('./b.cjs'));\nLOOP",
            "b",
        ),
        ("var _b = other(require('./b.cjs'));\nLOOP", ""),
        ("const _b = require('./b.cjs');\nif (f) { LOOP }", ""),
        (
            "var _b = require('./b.cjs');\nObject.keys(_b).forEach(function (k) { if (k !== 'default' && !exports.hasOwnProperty(k)) exports[k] = _b[k]; });",
            "b",
        ),
        (
            "var _b = require('./b.cjs');\nObject.keys(_b).forEach(function (k) { if (k !== 'default' && !Object.prototype.hasOwnProperty.call(exports, k)) exports[k] = _b[k]; });",
            "b",
        ),
        (
            "var _b = require('./b.cjs');\nObject.keys(_b).forEach(function (k) { if (k !== 'other') exports[k] = _b[k]; });",
            "",
        ),
        (
            "__exportStar(require('./b.cjs'), exports); tslib_1.__exportStar(require('./c.cjs'), exports);",
            "b c",
        ),
        ("f(__exportStar(require('./b.cjs'), exports));", ""),
        (
            "__exportStar(require('./b.cjs'), exports); module.exports = { x };",
            "x",
        ),
        ("0 && (module.exports = { x, y });", "x y"),
        (
            "const t = `${exports.x = 1} exports.y = 1`, r = /exports.z = 1/;",
            "x",
        ),
    ];
    let folder = TempDir::new().unwrap();
    for name in ["b", "c"] {
        let source = format!("exports.{name} = 1;");
        std::fs::write(folder.path().join(format!("{name}.cjs")), source).unwrap();
    }
    for (index, (source, _)) in cases.iter().enumerate() {
        let source = of_b(source);
        let mut versions = vec![source.clone()];
        for strings in [false, true] {
            let options = FindOptions {
                strings,
                ..FindOptions::default()
            };
            let path = Path::new("a.cjs");
            let found = find_mutants(&source, path, &options).unwrap();
            let made = instrument(&source, path, &found, "tok").unwrap();
            assert_eq!(made.source.lines().count(), source.lines().count());
            versions.push(made.source);
        }
        for (version, text) in versions.iter().enumerate() {
            // It is read to the end, and nothing of it runs.
            let file = folder.path().join(format!("{index}-{version}.cjs"));
            std::fs::write(file, format!("return;{text}")).unwrap();
        }
    }
    let main = "const found = [];
        for (let i = 0; i < COUNT; i++) found.push(await Promise.all([0, 1, 2].map(async (v) =>
            Object.keys(await import(`./${i}-${v}.cjs`)).filter((k) => k !== 'module.exports').sort().join(' '))));
        console.log(JSON.stringify(found));";
    let main = main.replace("COUNT", &cases.len().to_string());
    std::fs::write(folder.path().join("m.mjs"), main).unwrap();
    let output = node(folder.path(), &["m.mjs"]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{error}");
    let found: Vec<[String; 3]> = serde_json::from_slice(&output.stdout).unwrap();
    let mut wrong = Vec::new();
    for ((source, names), found) in cases.iter().zip(&found) {
        let mut names: Vec<&str> = names.split(' ').chain(["default"]).collect();
        names.retain(|name| !name.is_empty());
        names.sort_unstable();
        names.dedup();
        let names = names.join(" ");
        // What versions of Node do not agree on only has to be the same.
        let names = if names.contains('?') {
            &found[0]
        } else {
            &names
        };
        if found.iter().any(|found| found != names) {
            wrong.push(format!("{source}\n  {names}\n  {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// As jest does it: the test and the file have a global scope that is not the one of the
/// process, and the helper of the process is put into it.
#[test]
fn a_scope_of_its_own_uses_the_helper_it_is_given() {
    let made = instrumented("const f = (a) => a + 1; result = f(1);", "a.js");
    let main = "const vm = require('node:vm'), fs = require('node:fs');
        const code = fs.readFileSync('a.js', 'utf8'), helper = fs.readFileSync('helper.js', 'utf8');
        vm.runInThisContext(helper); const h = globalThis.__chaos; h.active = 4;
        const inner = vm.createContext({ __chaos: h, result: 0 }); vm.runInContext(code, inner);
        const alone = vm.createContext({ result: 0 }); vm.runInContext(code, alone);
        console.log(inner.result, h.loading.size > 0, alone.result, alone.__chaos === h);";
    let out = run(&[
        ("m.cjs", main),
        ("a.js", &made.source),
        ("helper.js", RUNTIME),
    ]);
    assert_eq!(
        found("const f = (a) => a + 1;", "a.js").mutants[3].code(),
        "a * 1"
    );
    assert_eq!(out, "1 true 2 false\n");
}

#[test]
fn names_of_the_file_itself_do_not_get_in_the_way() {
    let source = "class Set { has(a) { return a > 1; } }\nclass Object {}\nconst Uint32Array = 1, __chaos_on = (a) => a;\nconsole.log(new Set().has(2), __chaos_on(3 + 1));";
    let made = instrumented(source, "a.cjs");
    assert!(made.source.contains("__chaos2_on("), "{}", made.source);
    assert_eq!(run(&[("a.cjs", &made.source)]), "true 4\n");
}

#[test]
fn an_error_has_the_line_of_the_original() {
    let source = "#!/usr/bin/env node\n// About this file.\nconst a = [\n  1,\n  2 // two\n].map(\n  (x) => x\n    + 1);\n\nfunction f() {\n  if (a.length > 1 &&\n      a[0] === 2) {\n    throw new Error('x');\n  }\n}\ntry { f(); } catch (e) {\n  console.log(e.stack.match(/a.cjs:\\d+/g).slice(0, 2).join());\n}\n";
    let made = instrumented(source, "a.cjs");
    assert!(
        made.source
            .starts_with("#!/usr/bin/env node\n// @ts-nocheck // About this file.\n")
    );
    assert_eq!(run(&[("a.cjs", &made.source)]), "a.cjs:13,a.cjs:16\n");
}

/// More ids than the helper has room for at first.
#[test]
fn a_file_can_have_many_mutants() {
    let source = format!("let n = 0;\n{}console.log(n);", "n += 1;\n".repeat(900));
    let made = instrumented(&source, "a.cjs");
    let count = made.switched.len();
    assert!(count > 2048);
    let code = format!(
        "{}\nconsole.log(globalThis.__chaos.loading.size);",
        made.source
    );
    assert_eq!(run(&[("a.cjs", &code)]), format!("900\n{count}\n"));
}

/// The file keeps what it has noted, so a new round, another mutant and a second file with
/// more mutants must all make it forget that.
#[test]
fn what_is_noted_is_forgotten_when_it_has_to_be() {
    let small = instrumented("exports.f = (a) => a > 1;", "a.cjs");
    let source = format!("let n = 0;\n{}", "n += 1;\n".repeat(900));
    let large = instrumented(&source, "b.cjs");
    let main = "const { f } = require('./a.cjs'); const h = globalThis.__chaos;
        const round = () => { h.start(); f(1); f(2); return h.take().size; };
        const before = round(), again = round(); h.active = 2; const on = f(5), off = (h.active = 0, f(5));
        require('./b.cjs'); console.log(before === again, before > 5, on, off);
        h.active = 3; console.log(f(5), f(0), round() < before); h.active = 0; console.log(round() === before, f(5));";
    let files = [
        ("m.cjs", main),
        ("a.cjs", &*small.source),
        ("b.cjs", &*large.source),
    ];
    assert_eq!(
        run(&files),
        "true true undefined true\ntrue true true\ntrue true\n"
    );
}

/// A file that throws while it loads never says that it is done, and what is reached between
/// tests can have been called by a module that is loading.
#[test]
fn only_what_a_test_reaches_belongs_to_it() {
    let source = "exports.f = (a) => a > 1;\nif (globalThis.fails) null.x;\n";
    let made = instrumented(source, "a.cjs");
    let main = "globalThis.fails = true; const load = () => { delete require.cache[require.resolve('./a.cjs')]; return require('./a.cjs'); };
        let failed = 0; try { load(); } catch { failed++; } const h = globalThis.__chaos; globalThis.fails = false;
        const first = h.loading.size; load().f(1); console.log(failed, h.loading.size > first, h.reached.size, h.depth);
        h.start(); require('./a.cjs').f(1); const one = h.take().size; console.log(one > 5, h.depth);
        require('./a.cjs').f(1); h.start(); console.log(h.take().size);
        globalThis.fails = true; h.start(); try { load(); } catch { failed++; } globalThis.fails = false; h.take();
        const { f } = load(); h.start(); f(1); console.log(failed, h.take().size === one, h.depth);";
    let files = [("m.cjs", main), ("a.cjs", &*made.source)];
    assert_eq!(run(&files), "1 true 0 1\ntrue 0\n0\n2 true 0\n");
}
