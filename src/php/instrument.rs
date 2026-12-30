//! Writes every mutant into one copy of the source, each behind a runtime switch.
//!
//! As for the other languages, the tree only says where text goes: the output is the source
//! itself with text put in, so everything that was there stays, on the line where it was.
//! Nothing that is put in has a line end.
//!
//! PHP refuses a whole file for one thing that it does not compile. So a statement is never
//! written twice: it could have a label or a `static` in it, which a function has once.

mod null_safe;
mod one_line;
mod places;

use super::parse::{Arena, STACK_BYTES, before_opening_tag, parse};
use crate::find::Found;
use crate::mutant::{Mutant, Mutator, Place, Span};
use crate::stack::on_stack;
use crate::switches::LeftOut;
use one_line::one_line;
use places::{Opening, Places};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The helper that the switches ask, as the file that `runtime` has to name.
pub const RUNTIME: &str = include_str!("php/chaos_runtime.php");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instrumented {
    /// Every line of the original is on the line it was on.
    pub source: String,
    /// The mutants that have a switch in `source`, in id order.
    pub switched: Vec<u32>,
    /// The ones that have none, in id order. They must be counted as skipped.
    pub left_out: Vec<LeftOut>,
    /// The file has a static property or a static variable in a function, which can keep a value
    /// for the tests after the one that worked it out.
    pub has_statics: bool,
}

const NO_THREAD: &str = "cannot start a thread with enough stack to read the file";
/// A fault of Chaos, since the mutants come from the same source.
const BREAKS_FILE: &str = "the file cannot be read with it";
const HAS_LINES: &str = "needs line ends that cannot be written another way";
const TOO_DEEP: &str = "inside of too many other mutants";
const IN_ASSERT: &str = "PHP keeps the text of an assert";
const NAMED_TWICE: &str = "the name of its property would be worked out twice";
const NOT_FOUND: &str = "not in the source";

/// How many switches go around each other. PHP reads somewhat more than 1600 of them, and what
/// is nested in the source itself needs room as well.
const MAX_SWITCHES: usize = 1000;

/// Puts the mutants of `found` into `source`. Both must come from the same `find_mutants` call.
/// A mutant that cannot be written is left out and costs no other. The file loads the helper
/// from `runtime`, an absolute path, and tells it `token`.
pub fn instrument(source: &str, found: &Found, token: &str, runtime: &Path) -> Instrumented {
    let mutants = &found.mutants;
    on_stack(STACK_BYTES, || {
        instrument_in(source, mutants, token, runtime)
    })
    .unwrap_or(Err(NO_THREAD))
    .unwrap_or_else(|reason| Instrumented {
        source: source.to_string(),
        switched: Vec::new(),
        left_out: (mutants.iter())
            .map(|m| LeftOut { id: m.id, reason })
            .collect(),
        has_statics: false,
    })
}

fn instrument_in(
    source: &str,
    mutants: &[Mutant],
    token: &str,
    runtime: &Path,
) -> Result<Instrumented, &'static str> {
    let arena = Arena::new();
    let parsed = parse(&arena, source).map_err(|_| BREAKS_FILE)?;
    let places = Places::of(parsed.program);
    let has_statics = places.has_statics;
    let mut left_out = Vec::new();
    let mut plans = Vec::new();
    for m in mutants {
        match plan(source, m, &places) {
            Ok(plan) => plans.push((m.id, plan)),
            Err(reason) => left_out.push(LeftOut { id: m.id, reason }),
        }
    }
    leave_out_deep(&mut plans, &mut left_out);
    let outside = mutants.iter().filter(|m| !places.is_in_function(m.span));
    let outside: Vec<u32> = outside.map(|m| m.id).collect();
    left_out.sort_by_key(|l| l.id);

    let mut edits: Vec<Edit> = (places.opening.into_iter())
        .map(|at| opening(at, token, &outside, runtime))
        .collect();
    edits.extend(edits_of(&plans, &places));
    edits.extend(on_the_same_line(source, &plans, &places));
    Ok(Instrumented {
        source: written(source, edits),
        switched: plans.iter().map(|(id, _)| *id).collect(),
        left_out,
        has_statics,
    })
}

/// Loads the helper before anything in the file runs. The mutants `outside` of every function are
/// reached only while the file is loaded.
fn opening(at: Opening, token: &str, outside: &[u32], runtime: &Path) -> Edit {
    let runtime = php_text(runtime.as_os_str().as_encoded_bytes());
    let token = php_text(token.as_bytes());
    let outside: Vec<String> = outside.iter().map(u32::to_string).collect();
    let outside = match outside.is_empty() {
        true => String::new(),
        false => format!(",[{}]", outside.join(",")),
    };
    let load = format!("require_once {runtime};\\ChaosRuntime::loaded({token}{outside});");
    let (at, text) = match at {
        Opening::Code(at) => (at, format!(" {load}")),
        Opening::Unended(at) => (at, format!(";{load}")),
        Opening::Text(at) => (at, format!("<?php {load} ?>")),
    };
    Edit::at(at, Layer::Block, text)
}

/// A string of PHP on one line, whatever is in it: a path can be any bytes.
fn php_text(text: &[u8]) -> String {
    if let Ok(plain) = std::str::from_utf8(text)
        && !plain.contains(char::is_control)
    {
        return format!("'{}'", plain.replace('\\', "\\\\").replace('\'', "\\'"));
    }
    let bytes: String = text.iter().map(|byte| format!("\\x{byte:02x}")).collect();
    format!("\"{bytes}\"")
}

fn on(id: u32) -> String {
    format!("\\ChaosRuntime::on({id})")
}

/// Text to put around a span.
#[derive(Debug, Clone)]
struct Edit {
    span: Span,
    layer: Layer,
    open: String,
    close: String,
}

impl Edit {
    fn at(at: usize, layer: Layer, text: String) -> Self {
        Edit {
            span: Span { start: at, end: at },
            layer,
            open: text,
            close: String::new(),
        }
    }

    fn around(span: Span, layer: Layer, open: String, close: &str) -> Self {
        Edit {
            span,
            layer,
            open,
            close: close.to_string(),
        }
    }
}

/// The order of edits that start at the same offset, outermost first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layer {
    Block,
    Statement,
    /// What a `switch` is about.
    Subject,
    Expression,
}

/// How a mutant is written.
enum Plan {
    /// Instead of the expression `around`: the one that is changed, one around it, or what a
    /// `?->` in it is on.
    Expression { around: Span, code: String },
    /// First in a `catch`. `variable_at` is where the variable that it uses goes.
    Caught {
        insert_at: usize,
        variable_at: Option<usize>,
        code: String,
    },
    /// Text that is the same whatever other mutants there are.
    Edits(Vec<Edit>),
}

fn plan(source: &str, m: &Mutant, places: &Places) -> Result<Plan, &'static str> {
    let on = on(m.id);
    let text = |span: Span| &source[span.start..span.end];
    // With a switch in it an `assert` that fails would show that, so the switch goes around it.
    let assert = places.assert_around(m.span);
    let is_expression = matches!(m.place, Place::Expression | Place::NullSafe { .. });
    if assert.is_some() && !is_expression {
        return Err(IN_ASSERT);
    }
    let code = || match (m.mutator, m.code()) {
        // What a `match` never finds.
        (Mutator::Match, "\\NAN") => Some("\\ChaosRuntime::nothing()".to_string()),
        (_, code) => one_line(code),
    };
    let skipped = |block: Span| {
        let inside = Span {
            start: block.start + 1,
            end: block.end - 1,
        };
        let open = format!("if({on});else{{");
        vec![Edit::around(inside, Layer::Block, open, "}")]
    };
    let edits = match m.place {
        Place::NullSafe { arrow } if assert.is_none() => {
            let parts = places.null_safe.get(&arrow).ok_or(NOT_FOUND)?;
            return Ok(Plan::Expression {
                around: parts.receiver,
                code: parts.code(source)?,
            });
        }
        Place::Expression | Place::NullSafe { .. } => {
            let mut code = code().ok_or(HAS_LINES)?;
            let around = assert.unwrap_or(m.span);
            if around != m.span {
                let before = &source[around.start..m.span.start];
                let whole = format!("{before}({code}){}", &source[m.span.end..around.end]);
                code = one_line(&whole).ok_or(HAS_LINES)?;
            }
            return Ok(Plan::Expression { around, code });
        }
        Place::CatchBody {
            insert_at,
            variable_at,
        } => {
            return Ok(Plan::Caught {
                insert_at,
                variable_at,
                code: code().ok_or(HAS_LINES)?,
            });
        }
        // Without a `return`, which PHP does not compile in `__toString`: that has a type also
        // when none is written. All that is between the braces, since the first statement can be
        // text outside of the code.
        Place::FunctionBody { .. } => skipped(m.span),
        // Only Rust has it.
        Place::Pattern { .. } => return Err(NOT_FOUND),
        Place::MatchCase { colon, .. } => {
            let body = Span {
                start: colon + 1,
                end: m.span.end,
            };
            let open = format!("if({on});else{{");
            vec![Edit::around(body, Layer::Block, open, "}")]
        }
        // The subject is only kept when the switch is on: a variable that keeps it can put off
        // its destructor. Its value is worked out before it is known which cases are tried.
        Place::CaseLabel { subject } => {
            let kept = one_line(text(subject)).ok_or(HAS_LINES)?;
            let id = m.id;
            let open = format!("(\\ChaosRuntime::is({id})?($chaosSubject=({kept})):(");
            let code = code().ok_or(HAS_LINES)?;
            vec![
                Edit::around(subject, Layer::Subject, open, "))"),
                Edit::around(m.span, Layer::Expression, format!("({on}?({code}):("), "))"),
            ]
        }
        Place::Statement { statement } => match m.mutator {
            Mutator::Condition => {
                let at = *places.for_tests.get(&m.span).ok_or(NOT_FOUND)?;
                vec![Edit::at(at, Layer::Expression, format!("!{on}"))]
            }
            // The block of a `finally`.
            Mutator::Branch if m.span == statement => skipped(statement),
            Mutator::Branch => {
                let parts = places.finals.get(&m.span).ok_or(NOT_FOUND)?;
                unwrapped_finally(&on, parts)
            }
            // A `foreach` over nothing does nothing.
            Mutator::Loop if m.span.start > statement.start => {
                let open = format!("if({on});else ");
                vec![Edit::around(statement, Layer::Statement, open, "")]
            }
            // One that has no other statements in it.
            _ => {
                let before = &source[statement.start..m.span.start];
                let whole = format!("{before}{}{}", m.code(), &source[m.span.end..statement.end]);
                let code = one_line(&whole).ok_or(HAS_LINES)?;
                let code = code.trim_end().trim_end_matches(';');
                // With an `else` of its own, so that it takes none of an `if` around it.
                let open = format!("if({on}){code};else ");
                vec![Edit::around(statement, Layer::Statement, open, "")]
            }
        },
    };
    Ok(Plan::Edits(edits))
}

/// With the switch on, a `finally` runs only when what is before it has come to its end. That is
/// written down there, so that the code of the `finally` does not have to be in the file twice.
fn unwrapped_finally(on: &str, parts: &places::Finally) -> Vec<Edit> {
    let ended = |at: usize, value: bool| {
        let text = format!("if({on})$chaosEnded={value};");
        Edit::at(at, Layer::Block, text)
    };
    let mut edits: Vec<Edit> = (parts.before.first().into_iter())
        .map(|first| ended(first.start, false))
        .collect();
    edits.extend(parts.before.iter().map(|block| ended(block.end, true)));
    let open = format!("if(!{on}||$chaosEnded){{");
    edits.push(Edit::around(parts.last, Layer::Block, open, "}"));
    edits
}

/// Takes out the expressions that have too many switches around them.
fn leave_out_deep(plans: &mut Vec<(u32, Plan)>, left_out: &mut Vec<LeftOut>) {
    // The subject of a `switch` goes around the expression that it is.
    let place = |plan: &Plan| match plan {
        Plan::Expression { around, .. } => Some((around.start, Reverse(around.end), true)),
        Plan::Edits(edits) => (edits.iter())
            .find(|edit| edit.layer == Layer::Subject)
            .map(|edit| (edit.span.start, Reverse(edit.span.end), false)),
        Plan::Caught { .. } => None,
    };
    let mut spans: BTreeMap<(usize, Reverse<usize>, bool), usize> = BTreeMap::new();
    for at in plans.iter().filter_map(|(_, plan)| place(plan)) {
        *spans.entry(at).or_default() += 1;
    }
    // Where each expression around ends, and how many switches there are up to it.
    let mut around: Vec<(usize, usize)> = Vec::new();
    spans.retain(|&(start, Reverse(end), _), count| {
        while around.pop_if(|(outer, _)| *outer <= start).is_some() {}
        let all = *count + around.last().map_or(0, |(_, before)| *before);
        let deep = all > MAX_SWITCHES;
        if !deep {
            around.push((end, all));
        }
        deep
    });
    plans.retain(|(id, plan)| {
        let deep = place(plan).is_some_and(|at| spans.contains_key(&at));
        if deep {
            let reason = TOO_DEEP;
            left_out.push(LeftOut { id: *id, reason });
        }
        !deep
    });
}

fn edits_of(plans: &[(u32, Plan)], places: &Places) -> Vec<Edit> {
    let mut edits = Vec::new();
    let mut switches: BTreeMap<(usize, usize), Vec<(u32, &str)>> = BTreeMap::new();
    let mut caught: BTreeMap<usize, (Option<usize>, String)> = BTreeMap::new();
    for (id, plan) in plans {
        match plan {
            Plan::Expression { around, code } => {
                let key = (around.start, around.end);
                switches.entry(key).or_default().push((*id, code));
            }
            Plan::Caught {
                insert_at,
                variable_at,
                code,
            } => {
                let (_, all) =
                    (caught.entry(*insert_at)).or_insert_with(|| (*variable_at, String::new()));
                all.push_str(&format!("if({}){{{code}}}", on(*id)));
            }
            Plan::Edits(own) => edits.extend(own.iter().cloned()),
        }
    }
    edits.extend(switches.iter().map(|(&(start, end), codes)| {
        let span = Span { start, end };
        switch(span, codes, places.arguments.contains(&span))
    }));
    for (insert_at, (variable_at, mut code)) in caught {
        if let Some(at) = variable_at {
            // It must not keep what was caught for longer than PHP does without a name for it.
            code.push_str("unset($chaosCaught);");
            let name = " $chaosCaught".to_string();
            edits.push(Edit::at(at, Layer::Expression, name));
        }
        edits.push(Edit::at(insert_at, Layer::Block, code));
    }
    edits
}

/// Gives the error of a `match` that finds nothing the line that it has without switches, with a
/// `default` that is another `match` of the same value. What a table is made of has no other
/// code in it, so nothing can come between keeping the value and reading it.
///
/// The line stays another one when a key is worked out, as `self::A` or `1 + 1`, since a constant
/// can also be what no table is made for, and when the subject itself goes over several lines.
fn on_the_same_line(source: &str, plans: &[(u32, Plan)], places: &Places) -> Vec<Edit> {
    let switched: BTreeSet<(usize, usize)> = (plans.iter())
        .filter_map(|(_, plan)| match plan {
            Plan::Expression { around, .. } => Some((around.start, around.end)),
            _ => None,
        })
        .collect();
    let has_switch = |key: &Span| {
        (switched.range((key.start, 0)..))
            .next()
            .is_some_and(|s| s.1 <= key.end)
    };
    let mut edits = Vec::new();
    for table in &places.tables {
        let is_longer = (table.keys.last())
            .is_some_and(|last| source[table.first_arm..last.start].contains('\n'));
        if is_longer && table.keys.iter().any(has_switch) {
            let open = "\\ChaosRuntime::subject(".to_string();
            edits.push(Edit::around(table.subject, Layer::Subject, open, ")"));
            let arm = "default=>match(\\ChaosRuntime::unmatched()){},".to_string();
            edits.push(Edit::at(table.first_arm, Layer::Block, arm));
        }
    }
    edits
}

/// The switches of one expression, with the original last. Where PHP can want a reference it
/// takes a call and refuses what is worked out, so that is what all of it becomes there.
///
/// One thing is different with every switch off. PHP works out a literal array while it
/// compiles, and not when there is a switch in it. An error about an array over several lines as
/// a whole, such as `strlen([...])` or a `return` of the wrong type, then has the line of the
/// last switch in it and not the first one: PHP takes the line of what it compiled last.
fn switch(span: Span, codes: &[(u32, &str)], is_argument: bool) -> Edit {
    let mut open = String::new();
    if is_argument {
        open.push_str("\\ChaosRuntime::value");
    }
    for (id, code) in codes {
        open.push_str(&format!("({}?({code}):", on(*id)));
    }
    open.push('(');
    Edit::around(span, Layer::Expression, open, &")".repeat(codes.len() + 1))
}

/// The source with the edits in it.
fn written(source: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|e| (e.span.start, e.layer, Reverse(e.span.end)));
    let mut out = String::with_capacity(source.len() * 2);
    let mut at = 0;
    let mut open: Vec<&Edit> = Vec::new();
    for edit in &edits {
        while let Some(inner) = open.pop_if(|e| e.span.end <= edit.span.start) {
            out.push_str(&source[at..inner.span.end]);
            at = inner.span.end;
            put(&mut out, &inner.close);
        }
        out.push_str(&source[at..edit.span.start]);
        at = edit.span.start;
        put(&mut out, &edit.open);
        open.push(edit);
    }
    while let Some(inner) = open.pop() {
        out.push_str(&source[at..inner.span.end]);
        at = inner.span.end;
        put(&mut out, &inner.close);
    }
    out.push_str(&source[at..]);
    out
}

/// Adds `text`, with a space behind an opening tag, which is none without it.
fn put(out: &mut String, text: &str) {
    if !text.is_empty() && !text.starts_with(' ') && before_opening_tag(out).is_some() {
        out.push(' ');
    }
    out.push_str(text);
}

#[cfg(test)]
mod tests;
