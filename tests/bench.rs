//! The scripts in `bench` that compare Chaos with cosmic-ray and Stryker. Their unit tests read
//! results, compare changes and match lines. The comparisons themselves need cosmic-ray and
//! Stryker and take long, so they are not run. Of Stryker only the instrumenter is used, which
//! npm installs once into the cache for tests.

mod common;

use std::process::Command;

#[test]
fn the_comparison_script_reads_and_matches_results() {
    let output = Command::new(common::python())
        .args([
            "-I", "-B", "-m", "unittest", "discover", "-s", "bench", "-v",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("OK"), "{text}");
}

/// The same changes as Stryker in a file with a bit of everything, with the real list of Chaos.
#[test]
fn stryker_makes_no_change_to_a_sample_that_chaos_lacks() {
    let folder = tempfile::tempdir().unwrap();
    let sample = folder.path().join("sample.tsx");
    std::fs::write(&sample, SAMPLE).unwrap();
    let output = Command::new(common::python())
        .args(["-B", "bench/stryker_gaps.py", "--chaos"])
        .arg(env!("CARGO_BIN_EXE_chaos"))
        .arg(&sample)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    let gaps = String::from_utf8_lossy(&output.stdout);
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{gaps}{text}");
    assert!(text.contains("1 files compared, 0 not"), "{text}");
    assert!(text.contains(" made by Chaos"), "{text}");
}

const SAMPLE: &str = r#"
import { a, b, c, type D } from "./a";
enum E { F = 1 + 2 }
export const é = "😀" + a.trim().length, empty = "", none: D[] = [];
export class G extends b.H {
  @c("x") private i = a?.j?.[0]?.(1) ?? -2;
  static { c(); }
  get k() { return super.k && !this.i; }
  async *l(m = [1, 2], { n }: D = {}) {
    outer: for (let o = 0; o < m.length; o++) {
      if (o % 2 === 0 || n) continue outer;
      else yield* a.filter(Boolean).sort();
    }
    for (;;) { break; }
    do { m[0] <<= 1; } while (m[0] >= 4);
  }
}
export function p(q: unknown) {
  switch (q) {
    case null: case 1: { throw new Error(`no ${q}`); }
    default: c(q as D)
  }
  try { c(); } catch { return <b r="s" t={a + 1}>u {q satisfies D}</b>; }
  return /^[a-z]+\d*$/i.test(a) ? new Array(3) : { v: new RegExp("a|b$"), ...b };
}
"#;
