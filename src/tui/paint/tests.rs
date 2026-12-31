use super::*;

/// The code with a sign around each part: ‹keyword› «constant» ⟦text⟧ ⟨quiet⟩.
fn marked(parts: &[(&str, Tone)]) -> String {
    let parts = parts.iter().map(|(text, tone)| match tone {
        Tone::Plain => (*text).to_string(),
        Tone::Keyword => format!("‹{text}›"),
        Tone::Constant => format!("«{text}»"),
        Tone::Text => format!("⟦{text}⟧"),
        Tone::Quiet => format!("⟨{text}⟩"),
    });
    parts.collect()
}

fn in_tones(file: &str, source: &str) -> String {
    let (tones, _) = paint(Path::new(file), source, &[]);
    marked(&tones.parts(source, 0..source.len()))
}

#[test]
fn python() {
    let source = r#"import os  # why
@cache
def price(match: float, of: list[int] | None = None) -> float:
    """More
    lines."""
    type = f"a {of!r} b" if not match else 'x'
    total: "Total" = 0x1F + 2.5 + inf
    return True and (lambda: None)
"#;
    let marked = r#"‹import› os  ⟨# why⟩
@cache
‹def› price(match: ⟨float⟩, of: ⟨list⟩[⟨int⟩] | «None» = «None») -> ⟨float⟩:
    ⟦"""More
    lines."""⟧
    type = ⟦f"⟧⟦a ⟧{of!r}⟦ b⟧⟦"⟧ ‹if› ‹not› match ‹else› ⟦'x'⟧
    total: ⟦"Total"⟧ = «0x1F» + «2.5» + inf
    ‹return› «True» ‹and› (‹lambda›: «None»)
"#;
    assert_eq!(in_tones("a.py", source), marked);
}

#[test]
fn typescript() {
    let source = r#"// first
import { type A, of as from } from "a";
interface B<T> { get: Map<string, T>; readonly type?: number }
export const type = async (a: string | null, ...b: A[]): Promise<void> => {
  /* two
     lines */
  if (a === undefined || !/x+/g.test(`in ${b.delete} it`)) return void 0;
  a.default = { default: 1_000n, class: 'x', get: true } as unknown;
};
"#;
    let marked = r#"⟨// first⟩
‹import› { ‹type› A, of ‹as› from } ‹from› ⟦"a"⟧;
‹interface› B<T> { get: ⟨Map⟩<⟨string⟩, ⟨T⟩>; ‹readonly› type?: ⟨number⟩ }
‹export› ‹const› type = ‹async› (a: ⟨string⟩ | «null», ...b: ⟨A⟩[]): ⟨Promise⟩<⟨void⟩> => {
  ⟨/* two
     lines */⟩
  ‹if› (a === «undefined» || !⟦/x+/g⟧.test(⟦`in ${⟧b.delete⟦} it`⟧)) ‹return› ‹void› «0»;
  a.default = { default: «1_000n», class: ⟦'x'⟧, get: «true» } ‹as› ⟨unknown⟩;
};
"#;
    assert_eq!(in_tones("a.ts", source), marked);
    let source = "const a = <b class=\"c\">no if here {1}</b>;";
    let marked = "‹const› a = <b class=⟦\"c\"⟧>⟦no if here ⟧{«1»}</b>;";
    assert_eq!(in_tones("a.jsx", source), marked);
}

#[test]
fn php() {
    let source = r##"<h1>if</h1>
<?php
/** Doc
 * more */
final class A extends \B\C {
    private ?int $a = null; # why
    public function list(array|self $b, C &$c): static {
        $x = "a $b {$c->d} e" . 'f' . <<<TXT
          if $b
          TXT;
        return (int) $this->list(A::class, 1.5, PHP_EOL) ?? \true;
    }
}
"##;
    let marked = r##"<h1>if</h1>
⟨<?php⟩
⟨/** Doc
 * more */⟩
‹final› ‹class› A ‹extends› \B\C {
    ‹private› ?⟨int⟩ $a = «null»; ⟨# why⟩
    ‹public› ‹function› list(⟨array⟩|⟨self⟩ $b, ⟨C⟩ &$c): ⟨static⟩ {
        $x = ⟦"⟧⟦a ⟧$b⟦ ⟧{$c->d}⟦ e⟧⟦"⟧ . ⟦'f'⟧ . ⟦<<<TXT
⟧          ⟦if ⟧$b
⟦          TXT⟧;
        ‹return› ⟨(int)⟩ $this->list(A::‹class›, «1.5», PHP_EOL) ?? \true;
    }
}
"##;
    assert_eq!(in_tones("a.php", source), marked);
}

#[test]
fn rust() {
    let source = r##"//! Top.
use std::io;
/// Doc.
#[derive(Debug)]
pub(crate) struct A<'a> { r#type: &'a [u8; 4], b: dyn Fn(Self) -> bool }
fn a(self: &mut A) -> Option<u8> { // why
    /* one
       two */
    let x = 'c'; let _ = b"d"; let y = r#"e
      f"#;
    match x { 1..=2 if true => None, _ => Some(1.5_f32 as u8) }
}
"##;
    let marked = r##"⟨//! Top.⟩
‹use› std::io;
⟨/// Doc.⟩
#[derive(Debug)]
‹pub›(‹crate›) ‹struct› A<'a> { r#type: &'⟨a⟩ [⟨u8⟩; «4»], b: ⟨dyn⟩ ⟨Fn⟩(⟨Self⟩) -> ⟨bool⟩ }
‹fn› a(‹self›: &⟨mut⟩ ⟨A⟩) -> ⟨Option⟩<⟨u8⟩> { ⟨// why⟩
    ⟨/* one⟩
       ⟨two */⟩
    ‹let› x = ⟦'c'⟧; ‹let› _ = ⟦b"d"⟧; ‹let› y = ⟦r#"e
      f"#⟧;
    ‹match› x { «1»..=«2» ‹if› «true» => None, _ => Some(«1.5_f32» ‹as› ⟨u8⟩) }
}
"##;
    assert_eq!(in_tones("a.rs", source), marked);
}

#[test]
fn code_that_cannot_be_read_has_no_colours() {
    for (file, source) in [
        ("a.py", "def a(:\n    return 1"),
        ("a.ts", "const a = ;"),
        ("a.php", "<?php if ("),
        ("a.rs", "fn a( {"),
        ("a.txt", "if 1"),
    ] {
        let (tones, pieces) = paint(Path::new(file), source, &["1"]);
        assert_eq!(tones, Tones::default(), "{file}");
        assert_eq!(pieces, [Tones::default()], "{file}");
    }
}

#[test]
fn a_piece_that_is_no_file_has_its_own() {
    for (file, source, piece, expected) in [
        ("a.py", "a", ">= 20 and 'x'", ">= «20» ‹and› ⟦'x'⟧"),
        ("a.py", "a", "return False", "‹return› «False»"),
        ("a.ts", "a", "return false;", "‹return› «false»;"),
        ("a.ts", "a", "a || 2", "a || «2»"),
        ("a.php", "<?php a();", "&& null", "&& «null»"),
        ("a.php", "<?php a();", "return 'x';", "‹return› ⟦'x'⟧;"),
        ("a.rs", "fn a() {}", ">= 2", ">= «2»"),
        ("a.rs", "fn a() {}", "if false", "‹if› «false»"),
    ] {
        let (_, of) = paint(Path::new(file), source, &[piece]);
        assert_eq!(marked(&of[0].parts(piece, 0..piece.len())), expected);
    }
}

#[test]
fn lines_keep_their_tones_around_a_change() {
    let source = "a = '''x\r\n  y''' # é\r\nif a > 20:\r\n    b()";
    let (tones, of) = paint(Path::new("a.py"), source, &["False"]);
    let lines = tones.lines(source);
    let text: Vec<String> = lines.iter().map(Line::text).collect();
    assert_eq!(text, source.lines().collect::<Vec<_>>());
    assert_eq!(lines[1].parts()[0], ("  y'''".into(), Tone::Text));
    let start = source.find("a > 20").unwrap();
    let after = tones.lines_with(source, &(start..start + 6), "False", &of[0]);
    let parts: Vec<(&str, Tone)> = (after[0].parts().iter())
        .map(|(text, tone)| (text.as_str(), *tone))
        .collect();
    assert_eq!(
        (after.len(), marked(&parts)),
        (1, "‹if› «False»:".to_string())
    );
    assert_eq!(after[0].same_start(&lines[2]), 3);
    let cut = after[0].without_start(4);
    assert_eq!(cut.text(), "…alse:");
    assert_eq!(cut.parts()[1], ("alse".into(), Tone::Constant));
}
