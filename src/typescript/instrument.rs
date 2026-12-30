//! Writes every mutant into one copy of the source, each behind a runtime switch.
//!
//! As for Python, the tree only says where text goes: the output is the source itself with
//! text put in, so everything that was there stays, on the line where it was. Nothing that is
//! put in has a line end.

mod exports;
mod one_line;
mod places;

use super::find::EMPTY_ARROW;
use super::parse::{STACK_BYTES, parse};
use crate::find::Found;
use crate::mutant::{Mutant, Mutator, Place, Skipped, Span};
use crate::stack::on_stack;
use crate::switches::LeftOut;
use exports::Exports;
use one_line::{keep_division, needs_brackets, one_line};
use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::Visit;
use oxc_span::{GetSpan, Span as Range};
use places::{Name, Part, Places};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instrumented {
    /// Every line of the original is on the line it was on.
    pub source: String,
    /// The mutants that have a switch in `source`, in id order.
    pub switched: Vec<u32>,
    /// The ones that have none, in id order. They must be counted as skipped.
    pub left_out: Vec<LeftOut>,
    /// What a person should know about the file with the switches.
    pub notes: Vec<String>,
    /// Where `// @ts-nocheck` can only go on a line of its own.
    checked_from: Option<usize>,
}

impl Instrumented {
    /// The file as it is in the project, with no mutant in it.
    pub fn unchanged(source: &str) -> Instrumented {
        Instrumented {
            source: source.to_string(),
            switched: Vec::new(),
            notes: Vec::new(),
            left_out: Vec::new(),
            checked_from: None,
        }
    }

    /// Whether a type checker still looks at `source`. TypeScript only reads `@ts-nocheck` in a
    /// line comment above all code, so a file that starts with code on its first line has no
    /// room for it without moving its lines.
    pub fn is_type_checked(&self) -> bool {
        self.checked_from.is_some()
    }

    /// The same with `without_type_check` as its source.
    pub fn unchecked(&self) -> Instrumented {
        Instrumented {
            source: self.without_type_check(),
            checked_from: None,
            ..self.clone()
        }
    }

    /// The source for a runner that checks types, which would refuse the switches. Its lines
    /// are one further than those of the original when `is_type_checked`.
    pub fn without_type_check(&self) -> String {
        let mut source = self.source.clone();
        if let Some(at) = self.checked_from {
            source.insert_str(at, &format!("{NO_TYPE_CHECK}\n"));
        }
        source
    }
}

const NO_TYPE_CHECK: &str = "// @ts-nocheck";
const BOM: &str = "\u{feff}";

const NO_THREAD: &str = "cannot start a thread with enough stack to read the file";
/// A fault of Chaos, since it only makes changes that should be valid.
pub const BREAKS_FILE: &str = "the file cannot be read with it";
const HAS_LINES: &str = "needs line ends that cannot be written another way";
const TOO_DEEP: &str = "inside of too many other mutants";
const CONSTRUCTOR: &str = "only a method with this name written out is the constructor";
const CASE_DECLARES: &str = "the case declares something that cannot be skipped";
const LOSES_NAME: &str = "the function gets its name from a key that is worked out";
const NOT_FOUND: &str = "not in the source";

/// How many switches go around each other. Node reads calls nested about 600 deep when each has
/// a switch, and the TypeScript compiler between 400 and 800.
const MAX_SWITCHES: usize = 250;

/// Makes `globalThis.__chaos` when it is missing, and gives it.
static HELPER: LazyLock<String> = LazyLock::new(|| {
    let lines = include_str!("js/chaos_runtime.js").lines().map(str::trim);
    let code: Vec<&str> = lines.filter(|line| !line.starts_with("//")).collect();
    code.join(" ").trim().to_string()
});

/// Puts the mutants of `found` into `source`. Both must come from the same `find_mutants` call.
/// A mutant that cannot be written is left out and costs no other. The file tells the helper
/// `token` when it is loaded.
///
/// When no switch at all can be written, every mutant is given back as skipped.
pub fn instrument(
    source: &str,
    path: &Path,
    found: &Found,
    token: &str,
) -> Result<Instrumented, Vec<Skipped>> {
    let mutants = &found.mutants;
    on_stack(STACK_BYTES, || instrument_in(source, path, mutants, token))
        .unwrap_or(Err(NO_THREAD))
        .map_err(|reason| {
            let skipped = |m: &Mutant| Skipped {
                line: m.line,
                span: m.span,
                mutator: m.mutator,
                reason,
            };
            mutants.iter().map(skipped).collect()
        })
}

fn instrument_in(
    source: &str,
    path: &Path,
    mutants: &[Mutant],
    token: &str,
) -> Result<Instrumented, &'static str> {
    let allocator = Allocator::default();
    let program = parse(&allocator, source, path).map_err(|_| BREAKS_FILE)?;
    let mut places = Places::new(source, mutants);
    places.loses_brackets = program.source_type.is_typescript()
        || path.extension().is_some_and(|extension| extension == "jsx");
    places.visit_program(&program);

    let names = Names::not_in(source);
    let last = mutants.iter().map(|m| m.id).max().unwrap_or(0);
    let opening = opening(&names, token, last);
    let reads = |text: &str| parse(&Allocator::default(), text, path).is_ok();
    let exports = Exports::of(source, &program);
    let (frame, notes) = frame_that_reads(source, &program, &opening, &names, &exports, &reads)?;
    let mut left_out = Vec::new();
    let mut plans = Vec::new();
    for m in mutants {
        match plan(source, path, m, &places, &names) {
            Ok(plan) => plans.push((m.id, plan)),
            Err(reason) => left_out.push(LeftOut { id: m.id, reason }),
        }
    }
    leave_out_deep(&mut plans, &mut left_out);

    let write = |chosen: &[usize]| {
        let mut edits = frame.edits.clone();
        edits.extend(edits_of(&plans, chosen, &places, &names));
        written(source, edits)
    };
    let mut chosen = Vec::new();
    let all: Vec<usize> = (0..plans.len()).collect();
    let mut broken = Vec::new();
    choose(&mut chosen, &all, &mut broken, &|chosen| {
        reads(&write(chosen))
    });
    left_out.extend(broken.iter().map(|&index| LeftOut {
        id: plans[index].0,
        reason: BREAKS_FILE,
    }));
    left_out.sort_by_key(|l| l.id);
    Ok(Instrumented {
        notes,
        source: write(&chosen),
        switched: chosen.iter().map(|&index| plans[index].0).collect(),
        left_out,
        checked_from: frame.checked_from,
    })
}

const NO_NAMES: &str = "Node reads the names of `import { a } from` a CommonJS file from its text, \
                        and Chaos cannot keep them readable here. A test that has Node itself \
                        import a name from this file fails because of that.";

/// What goes into the file besides the switches, and what to say about it. The names for Node
/// are left out when the file cannot be read with them: no mutant depends on them.
fn frame_that_reads(
    source: &str,
    program: &Program<'_>,
    opening: &str,
    names: &Names,
    exports: &Exports,
    reads: &dyn Fn(&str) -> bool,
) -> Result<(Frame, Vec<String>), &'static str> {
    let made = |exports: &Exports| {
        let frame = Frame::new(source, program, opening.to_string(), names, exports);
        reads(&written(source, frame.edits.clone())).then_some(frame)
    };
    if let Some(frame) = made(exports) {
        return Ok((frame, Vec::new()));
    }
    if exports.is_empty() {
        return Err(BREAKS_FILE);
    }
    let frame = made(&Exports::default()).ok_or(BREAKS_FILE)?;
    Ok((frame, vec![NO_NAMES.to_string()]))
}

/// Adds those of `group` to `chosen` with which the file can still be read, and the others to
/// `broken`. Halves the group until what breaks the file is on its own, so it takes one look
/// when nothing does.
fn choose(
    chosen: &mut Vec<usize>,
    group: &[usize],
    broken: &mut Vec<usize>,
    reads: &dyn Fn(&[usize]) -> bool,
) {
    let before = chosen.len();
    chosen.extend(group);
    if group.is_empty() || reads(chosen) {
        return;
    }
    chosen.truncate(before);
    if let [only] = group {
        broken.push(*only);
        return;
    }
    let (first, second) = group.split_at(group.len() / 2);
    choose(chosen, first, broken, reads);
    choose(chosen, second, broken, reads);
}

/// The names of what is put at the top of the file.
struct Names(String);

impl Names {
    fn not_in(source: &str) -> Self {
        let free = |name: &String| !source.contains(name.as_str());
        let numbered = (2..).map(|number| format!("__chaos{number}_"));
        let mut names = std::iter::once("__chaos_".to_string()).chain(numbered);
        Names(names.find(free).expect("some number is not in the source"))
    }

    /// Asks whether one of these ids, which are in order, is switched on.
    fn any(&self, ids: &[u32]) -> String {
        let runs: Vec<String> = ids
            .chunk_by(|a, b| a + 1 == *b)
            .map(|run| match run {
                [id] => self.on(*id),
                _ => format!("{}any({},{})", self.0, run[0], run[run.len() - 1]),
            })
            .collect();
        runs.join("||")
    }

    fn on(&self, id: u32) -> String {
        format!("{}on({id})", self.0)
    }
}

/// What goes into every file, whatever its mutants are.
struct Frame {
    edits: Vec<Edit>,
    checked_from: Option<usize>,
}

impl Frame {
    fn new(
        source: &str,
        program: &Program<'_>,
        mut opening: String,
        names: &Names,
        exports: &Exports,
    ) -> Self {
        let after_hashbang = program.hashbang.as_ref().map(|hashbang| {
            let end = hashbang.span.end as usize;
            let line_end = (source[end..].chars())
                .take_while(|c| matches!(c, '\r' | '\n'))
                .take(if source[end..].starts_with("\r\n") {
                    2
                } else {
                    1
                });
            end + line_end.map(char::len_utf8).sum::<usize>()
        });
        let bom = if source.starts_with(BOM) {
            BOM.len()
        } else {
            0
        };
        let start = after_hashbang.unwrap_or(bom);
        let code = places::code_from(source, &program.comments, start);
        let has_code = code < source.len();

        let comment = no_type_check(source, &program.comments, start, code);
        let checked_from = comment.is_none().then_some(start);
        let mut edits: Vec<Edit> = comment.into_iter().collect();

        if program.hashbang.is_some() && !source[..start].ends_with(['\n', '\r']) {
            // There is nothing after it, so no line moves.
            opening.insert(0, '\n');
        }
        // Nothing can go before a directive without taking its meaning away.
        let opening = match program.directives.last() {
            Some(last) => Edit::at(last.span.end as usize, Layer::Frame, format!(";{opening}")),
            None if has_code => Edit::at(code, Layer::Frame, opening),
            // Before the comments, which can go on to the end.
            None => Edit::at(start, Layer::Frame, opening),
        };
        // A declaration gives a script no value of its own, so it keeps the one it had.
        let seen = exports.written();
        let seen = seen.map_or(String::new(), |seen| format!(",{}names={seen}", names.0));
        let closing = format!(";var {0}loaded={0}helper().end(){seen};", names.0);
        let end = (program.body.last()).map_or(opening.span.end, |s| s.span().end as usize);
        edits.extend(exports.defined_on.iter().map(|&(start, end)| Edit {
            span: Span { start, end },
            layer: Layer::Expression,
            // Brackets alone do not stay when a tool writes the code anew.
            open: "(0,".to_string(),
            close: ")".to_string(),
        }));
        edits.push(opening);
        edits.push(Edit::at(end, Layer::End, closing));
        Frame {
            edits,
            checked_from,
        }
    }
}

/// The prologue. Everything in it is a declaration that is there before the code of the file
/// runs, since a file that is imported in a circle can be called before that. In a place that
/// is noted already, asking is one look in a list.
fn opening(names: &Names, token: &str, last: u32) -> String {
    let token = serde_json::to_string(token).expect("a text can be written as JSON");
    let helper = &*HELPER;
    let name = &names.0;
    let ask = |what: &str, from: &str, ids: &str| {
        format!(
            "function {name}{what}({from}){{return({name}seen===void 0||{name}seen[a]!==1)&&\
             {name}helper().ask({ids})}}"
        )
    };
    [
        format!("var {name}rt,{name}seen,{name}loading={name}helper().begin({token});"),
        format!(
            "function {name}helper(){{if(!{name}rt){{{name}rt={helper};\
             {name}seen={name}rt.room({last})}}return {name}rt}}"
        ),
        ask("any", "a,b", "a,b"),
        ask("on", "a", "a,a"),
    ]
    .concat()
}

/// The edit that puts `// @ts-nocheck` between `start` and the first code, when there is a line
/// end that it can stand before. It goes before the last one: of two such comments that say
/// something else the last one counts.
fn no_type_check(source: &str, comments: &[Comment], start: usize, code: usize) -> Option<Edit> {
    let mut at = code;
    while let Some(found) = source[start..at].rfind('\n') {
        let line_end = start + found;
        at = line_end;
        let line = source[start..line_end]
            .strip_suffix('\r')
            .map_or(line_end, |line| start + line.len());
        let around = comments.iter().find(|c| {
            let range = c.span;
            (range.start as usize) < line && line <= range.end as usize
        });
        let place = match around {
            None => Some((line, "")),
            Some(c) => {
                let text = &source[c.span.start as usize..c.span.end as usize];
                match text.strip_prefix("//") {
                    // `/// <reference .. />` says something to the compiler.
                    Some(rest) if rest.starts_with('/') => None,
                    Some(_) => Some((c.span.start as usize, " ")),
                    None if c.span.end as usize == line => Some((line, "")),
                    None => None,
                }
            }
        };
        if let Some((place, space)) = place {
            let text = format!("{NO_TYPE_CHECK}{space}");
            return Some(Edit::at(place, Layer::Frame, text));
        }
    }
    None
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
}

/// The order of edits that start at the same offset, outermost first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layer {
    Frame,
    Block,
    Statement,
    /// What keeps a statement apart from the ones around it.
    Apart,
    Expression,
    /// After everything.
    End,
}

/// How a mutant is written.
enum Plan {
    /// Instead of the expression `around`, which is the one that is changed or one around it.
    Expression { around: Span, code: String },
    /// Text that is the same whatever other mutants there are.
    Edits(Vec<Edit>),
}

fn plan(
    source: &str,
    path: &Path,
    m: &Mutant,
    places: &Places<'_>,
    names: &Names,
) -> Result<Plan, &'static str> {
    if let Some(reason) = places.objection(m.span) {
        return Err(reason);
    }
    let on = names.on(m.id);
    let edit = |span, layer, open: String, close: &str| {
        let close = close.to_string();
        Edit {
            span,
            layer,
            open,
            close,
        }
    };
    let edits = match m.place {
        Place::Expression => {
            let around = *places.around.get(&m.span).ok_or(NOT_FOUND)?;
            match places.named.get(&around) {
                Some(Name::Unknown) => return Err(LOSES_NAME),
                // The whole property, so that the key is worked out once.
                Some(Name::Computed { key, property }) => {
                    let key = one_line(&source[key.start..key.end], path).ok_or(HAS_LINES)?;
                    let code = one_line(m.code(), path).ok_or(HAS_LINES)?;
                    let open = format!("...({on}?{{[{key}]:{code}}}:{{");
                    return Ok(Plan::Edits(vec![edit(
                        *property,
                        Layer::Expression,
                        open,
                        "})",
                    )]));
                }
                Some(Name::Known(_)) | None => {}
            }
            let brackets = needs_brackets(m.code(), path).ok_or(BREAKS_FILE)?;
            let code = one_line(m.code(), path).ok_or(HAS_LINES)?;
            let code = if around == m.span {
                code
            } else {
                let code = match brackets {
                    true => format!("({code})"),
                    false => code,
                };
                let before = &source[around.start..m.span.start];
                let whole = format!("{before}{code}{}", &source[m.span.end..around.end]);
                one_line(&whole, path).ok_or(HAS_LINES)?
            };
            let code = keep_division(code, path);
            return Ok(Plan::Expression { around, code });
        }
        // No value: that is what a function without statements gives.
        Place::FunctionBody { insert_at } => {
            vec![Edit::at(
                insert_at,
                Layer::Block,
                format!("if({on})return;"),
            )]
        }
        Place::Statement { statement } => match m.mutator {
            // Inside the braces, which can be part of an `if` or a `try`.
            Mutator::Block => vec![edit(
                Span {
                    start: statement.start + 1,
                    end: statement.end - 1,
                },
                Layer::Block,
                format!("if({on});else{{"),
                "}",
            )],
            Mutator::Condition => {
                let at = *places.for_tests.get(&statement).ok_or(NOT_FOUND)?;
                vec![Edit::at(at, Layer::Expression, format!("!{on}"))]
            }
            Mutator::String => {
                if places.constructors.contains(&statement) {
                    return Err(CONSTRUCTOR);
                }
                // A field before it can be without a semicolon.
                let apart = if m.span.start == statement.start {
                    ";"
                } else {
                    ""
                };
                let code = one_line(m.code(), path).ok_or(HAS_LINES)?;
                vec![edit(
                    m.span,
                    Layer::Expression,
                    format!("{apart}[{on}?{code}:"),
                    "]",
                )]
            }
            _ => {
                let code = m.code().trim_end_matches(';');
                if code.contains(['\n', '\r', '\u{2028}', '\u{2029}']) || code.contains("//") {
                    return Err(HAS_LINES);
                }
                // With an `else` of its own, so that it takes none of an `if` around it.
                let open = format!("if({on}){code};else ");
                vec![edit(statement, Layer::Statement, open, "")]
            }
        },
        // Only PHP and Rust have these.
        Place::CaseLabel { .. }
        | Place::CatchBody { .. }
        | Place::NullSafe { .. }
        | Place::Pattern { .. } => return Err(NOT_FOUND),
        Place::MatchCase { .. } => {
            let case = places.cases.get(&m.span).ok_or(NOT_FOUND)?;
            let first = case.first;
            let body = Span {
                start: first,
                end: m.span.end,
            };
            match &case.parts {
                // There is nothing to go on with.
                _ if case.is_last => {
                    vec![Edit::at(first, Layer::Block, format!("if({on})break;"))]
                }
                None => vec![edit(body, Layer::Block, format!("if({on});else{{"), "}")],
                // With only functions and the like in it there is nowhere to write a switch.
                Some(parts)
                    if parts
                        .iter()
                        .all(|part| matches!(part, Part::Unended { .. })) =>
                {
                    return Err(CASE_DECLARES);
                }
                // Brackets would hide what it declares from the other cases.
                Some(parts) => (parts.iter())
                    .map(|part| match *part {
                        Part::Runs { start } => {
                            let open = format!("if({on});else ");
                            Ok(Edit::at(start, Layer::Block, open))
                        }
                        Part::Value { value, instead } => {
                            let open = format!("({on}?{instead}:(");
                            Ok(edit(value, Layer::Block, open, "))"))
                        }
                        Part::Unended { span } => Ok(edit(span, Layer::Apart, String::new(), ";")),
                        Part::Fixed => Err(CASE_DECLARES),
                    })
                    .collect::<Result<_, _>>()?,
            }
        }
    };
    Ok(Plan::Edits(edits))
}

/// Takes out the expressions that have too many switches around them.
fn leave_out_deep(plans: &mut Vec<(u32, Plan)>, left_out: &mut Vec<LeftOut>) {
    let spans: BTreeSet<(usize, Reverse<usize>)> = (plans.iter())
        .filter_map(|(_, plan)| match plan {
            Plan::Expression { around, .. } => Some((around.start, Reverse(around.end))),
            Plan::Edits(_) => None,
        })
        .collect();
    let mut ends: Vec<usize> = Vec::new();
    let mut deep = HashSet::new();
    for (start, Reverse(end)) in spans {
        while ends.last().is_some_and(|&outer| outer <= start) {
            ends.pop();
        }
        if ends.len() < MAX_SWITCHES {
            ends.push(end);
        } else {
            deep.insert(Span { start, end });
        }
    }
    plans.retain(|(id, plan)| {
        let stays = !matches!(plan, Plan::Expression { around, .. } if deep.contains(around));
        if !stays {
            let reason = TOO_DEEP;
            left_out.push(LeftOut { id: *id, reason });
        }
        stays
    });
}

fn edits_of(
    plans: &[(u32, Plan)],
    chosen: &[usize],
    places: &Places<'_>,
    names: &Names,
) -> Vec<Edit> {
    let mut edits = Vec::new();
    let mut switches: BTreeMap<(usize, usize), Vec<(u32, &str)>> = BTreeMap::new();
    for &index in chosen {
        match &plans[index] {
            (id, Plan::Expression { around, code }) => {
                let key = (around.start, around.end);
                switches.entry(key).or_default().push((*id, code));
            }
            (_, Plan::Edits(own)) => edits.extend(own.iter().cloned()),
        }
    }
    // More than one switch can begin or end the same statement.
    let mut statements: BTreeMap<(usize, usize), (bool, bool)> = BTreeMap::new();
    for ((start, end), codes) in &switches {
        let (start, end) = (*start, *end);
        let span = Span { start, end };
        let name = match places.named.get(&span) {
            Some(Name::Known(name)) => Some(name.as_str()),
            _ => None,
        };
        edits.push(switch(span, codes, names, name));
        for apart in places.statements.get(&span).into_iter().flatten() {
            let key = (apart.span.start, apart.span.end);
            let (before, after) = statements.entry(key).or_default();
            *before |= apart.before;
            *after |= apart.after;
        }
    }
    edits.extend(
        (statements.into_iter()).map(|((start, end), (before, after))| Edit {
            span: Span { start, end },
            layer: Layer::Apart,
            open: if before { "0," } else { "" }.to_string(),
            close: if after { ";" } else { "" }.to_string(),
        }),
    );
    edits
}

/// One question about all mutants of an expression, so code without an active mutant asks once
/// in each place. The original comes last, so that nothing has to be written after it that a
/// reader could take for the type of an arrow function.
///
/// A function that stands right behind `a =` is called `a`, and one in a switch is not. So it
/// gets its `name` as the value of a property instead. Its key has no square brackets, which a
/// build for ES5 makes into `b[name] = ..`, and that gives no name.
fn switch(span: Span, codes: &[(u32, &str)], names: &Names, name: Option<&str>) -> Edit {
    let (before, after) = match name {
        // Without them this one sets the prototype.
        Some(r#""__proto__""#) => (r#"({["__proto__"]:("#.into(), r#")})["__proto__"]"#.into()),
        Some(name) => (format!("({{{name}:("), format!(")}})[{name}]")),
        None => (String::new(), String::new()),
    };
    let ids: Vec<u32> = codes.iter().map(|(id, _)| *id).collect();
    let mut open = format!("({}?", names.any(&ids));
    for (index, (id, code)) in codes.iter().enumerate() {
        if index + 1 < codes.len() {
            open.push_str(&format!("{}?", names.on(*id)));
        }
        match *code {
            "true" | "false" | "undefined" => open.push_str(code),
            EMPTY_ARROW => open.push_str(&format!("{before}({code}){after}")),
            code => open.push_str(&format!("({code})")),
        }
        open.push(':');
    }
    open.push_str(&before);
    open.push('(');
    Edit {
        span,
        layer: Layer::Expression,
        open,
        close: format!("){after})"),
    }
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
            out.push_str(&inner.close);
        }
        out.push_str(&source[at..edit.span.start]);
        at = edit.span.start;
        put_word(&mut out, &edit.open);
        open.push(edit);
    }
    while let Some(inner) = open.pop() {
        out.push_str(&source[at..inner.span.end]);
        at = inner.span.end;
        out.push_str(&inner.close);
    }
    out.push_str(&source[at..]);
    out
}

/// Adds `text`, with a space when it would become part of the word before it.
fn put_word(out: &mut String, text: &str) {
    let in_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    if out.ends_with(in_word) && text.starts_with(in_word) {
        out.push(' ');
    }
    out.push_str(text);
}

#[cfg(test)]
mod tests;
