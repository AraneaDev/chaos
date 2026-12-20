//! What stands around each mutant, as far as that decides how its switch is written.

use super::*;
use oxc_ast::AstKind;
use oxc_ast_visit::walk;
use oxc_semantic::{ReferenceId, SemanticBuilder, SymbolId};
use std::collections::HashMap;

/// A statement that a switch begins or ends. A bracket at its start would go on with a line
/// before it that has no semicolon, and one at its end with the line after it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Apart {
    pub span: Span,
    pub before: bool,
    pub after: bool,
}

/// A `case` with statements.
#[derive(Debug, Clone)]
pub(super) struct Case {
    /// Where its first statement starts.
    pub first: usize,
    /// Whether it is the last one of its `switch`.
    pub is_last: bool,
    /// Its statements, when one of them declares something for the whole `switch`.
    pub parts: Option<Vec<Part>>,
}

/// A statement of a `case` that declares something.
#[derive(Debug, Clone, Copy)]
pub(super) enum Part {
    /// Can be skipped.
    Runs { start: usize },
    /// The value of a variable, with what takes its place when the case does nothing.
    Value { value: Span, instead: &'static str },
    /// A declaration of variables that ends with its line.
    Unended { span: Span },
    /// Cannot be skipped without an error that the case itself does not give.
    Fixed,
}

/// The name that a function or class without one gets from where it stands.
#[derive(Debug, Clone)]
pub(super) enum Name {
    /// As it is written between the brackets of a key.
    Known(String),
    /// That of a property of an object, whose key is worked out.
    Computed { key: Span, property: Span },
    /// The same for a field of a class.
    Unknown,
}

pub(super) struct Places<'a> {
    source: &'a str,
    comments: &'a [Comment],
    /// The expressions that are changed.
    wanted: HashSet<Span>,
    /// The expression that the switch of each goes around.
    pub around: HashMap<Span, Span>,
    /// The statements that a switch around an expression begins or ends.
    pub statements: HashMap<Span, Vec<Apart>>,
    /// Where the test of a `for` without one goes.
    pub for_tests: HashMap<Span, usize>,
    pub constructors: HashSet<Span>,
    pub named: HashMap<Span, Name>,
    pub cases: HashMap<Span, Case>,
    /// Code that a build tool reads as it is written, with the reason to leave it alone.
    read: Vec<(Span, &'static str)>,
    uses: Uses,
    /// Whether what takes the types out writes `a = ..` for `(a) = ..`.
    pub loses_brackets: bool,
    above: Vec<AstKind<'a>>,
}

fn span_of(range: Range) -> Span {
    Span {
        start: range.start as usize,
        end: range.end as usize,
    }
}

/// The offset of the first code at or after `at`.
pub(super) fn code_from(source: &str, comments: &[Comment], mut at: usize) -> usize {
    loop {
        let rest = &source[at..];
        at += rest.len()
            - rest
                .trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                .len();
        match comments.binary_search_by_key(&(at as u32), |c| c.span.start) {
            Ok(index) => at = comments[index].span.end as usize,
            Err(_) => return at,
        }
    }
}

impl<'a> Places<'a> {
    pub fn new(source: &'a str, mutants: &[Mutant]) -> Self {
        Places {
            source,
            comments: &[],
            wanted: (mutants.iter())
                .filter(|m| m.place == Place::Expression)
                .map(|m| m.span)
                .collect(),
            around: HashMap::new(),
            statements: HashMap::new(),
            for_tests: HashMap::new(),
            constructors: HashSet::new(),
            named: HashMap::new(),
            cases: HashMap::new(),
            read: Vec::new(),
            uses: Uses::default(),
            loses_brackets: false,
            above: Vec::new(),
        }
    }

    /// Finds where the switch goes for the expression that the walk has just come to.
    fn place(&mut self, span: Span) {
        let above = &self.above;
        let mut at = above.len() - 1;
        while let Some(outer) = outside(above, at) {
            at = outer;
        }
        let around = above[at].span();
        self.around.insert(span, span_of(around));
        if self.statements.contains_key(&span_of(around)) {
            return;
        }
        let mut aparts = Vec::new();
        for (index, kind) in above[..at].iter().enumerate().rev() {
            let range = kind.span();
            let (starts, ends) = (range.start == around.start, range.end == around.end);
            if !starts && !ends {
                break;
            }
            let before = starts && matches!(kind, AstKind::ExpressionStatement(_));
            // It ends with its line, since a semicolon is part of it.
            let after = ends && can_end_with_line(above, index);
            if before || after {
                aparts.push(Apart {
                    span: span_of(range),
                    before,
                    after,
                });
            }
        }
        self.statements.insert(span_of(around), aparts);
    }

    /// Why nothing in `span` can have a switch, if a build tool reads it.
    pub fn objection(&self, span: Span) -> Option<&'static str> {
        (self.read.iter())
            .find(|(read, _)| read.start <= span.start && span.end <= read.end)
            .map(|(_, reason)| *reason)
    }

    /// Notes the name that `value` gets, for all that a switch can go around.
    fn name(&mut self, value: &Expression<'_>, name: Option<Name>) {
        let Some(name) = name.filter(|_| takes_name(value)) else {
            return;
        };
        let mut value = value;
        loop {
            self.named.insert(span_of(value.span()), name.clone());
            value = match value {
                Expression::ParenthesizedExpression(node) => &node.expression,
                Expression::TSAsExpression(node) => &node.expression,
                Expression::TSSatisfiesExpression(node) => &node.expression,
                Expression::TSNonNullExpression(node) => &node.expression,
                Expression::TSTypeAssertion(node) => &node.expression,
                Expression::TSInstantiationExpression(node) => &node.expression,
                _ => return,
            };
        }
    }

    /// Whether the variable right here is one that a TypeScript namespace exports. That becomes
    /// `N.a = ..`, which gives no name.
    fn is_member_of_namespace(&self) -> bool {
        let mut above = (self.above.iter().rev()).skip_while(|kind| {
            matches!(
                kind,
                AstKind::AssignmentPattern(_)
                    | AstKind::ArrayPattern(_)
                    | AstKind::ObjectPattern(_)
                    | AstKind::BindingProperty(_)
            )
        });
        matches!(above.next(), Some(AstKind::VariableDeclarator(_)))
            && matches!(above.next(), Some(AstKind::VariableDeclaration(_)))
            && matches!(above.next(), Some(AstKind::ExportDeclaration(_)))
            && matches!(above.next(), Some(AstKind::TSModuleBlock(_)))
    }

    /// The name that `target` gives to what is put in it by `whole`.
    fn name_of(&self, target: &AssignmentTarget<'_>, whole: Range) -> Option<Name> {
        // `(a) = ..` gives none. Where types are taken out, the brackets go along with them.
        if !self.loses_brackets && self.source[whole.start as usize..].starts_with('(') {
            return None;
        }
        let inner = match target {
            AssignmentTarget::AssignmentTargetIdentifier(node) => {
                return self.name_of_variable(node);
            }
            AssignmentTarget::TSAsExpression(node) => &node.expression,
            AssignmentTarget::TSSatisfiesExpression(node) => &node.expression,
            AssignmentTarget::TSNonNullExpression(node) => &node.expression,
            AssignmentTarget::TSTypeAssertion(node) => &node.expression,
            _ => return None,
        };
        match inner.get_inner_expression() {
            Expression::Identifier(node) => self.name_of_variable(node),
            _ => None,
        }
    }

    fn name_of_variable(&self, node: &IdentifierReference<'_>) -> Option<Name> {
        let is_member = (node.reference_id.get()).is_some_and(|id| self.uses.members.contains(&id));
        (!is_member).then(|| known(&node.name))
    }

    fn names(&mut self, kind: AstKind<'_>) {
        let pattern =
            |pattern: &BindingPattern<'_>| pattern.get_identifier_name().map(|name| known(&name));
        match kind {
            AstKind::VariableDeclarator(node) => {
                if let Some(value) = (node.init.as_ref()).filter(|_| !self.is_member_of_namespace())
                {
                    self.name(value, pattern(&node.id));
                }
            }
            AstKind::FormalParameter(node) => {
                if let Some(value) = &node.initializer {
                    self.name(value, pattern(&node.pattern));
                }
            }
            AstKind::AssignmentPattern(node) => {
                if !self.is_member_of_namespace() {
                    self.name(&node.right, pattern(&node.left));
                }
            }
            AstKind::AssignmentExpression(node) => {
                // Not for an operator that works something out.
                if node.operator.is_assign() || node.operator.is_logical() {
                    self.name(&node.right, self.name_of(&node.left, node.span));
                }
            }
            AstKind::AssignmentTargetWithDefault(node) => {
                self.name(&node.init, self.name_of(&node.binding, node.span));
            }
            AstKind::AssignmentTargetPropertyIdentifier(node) => {
                if let Some(value) = &node.init {
                    self.name(value, self.name_of_variable(&node.binding));
                }
            }
            AstKind::ObjectProperty(node) => {
                let name = match key_name(&node.key) {
                    // This sets the prototype, and names nothing.
                    Some(Name::Known(name))
                        if name == "\"__proto__\"" && node.key.as_expression().is_none() =>
                    {
                        None
                    }
                    None => Some(Name::Computed {
                        key: span_of(node.key.span()),
                        property: span_of(node.span),
                    }),
                    name => name,
                };
                self.name(&node.value, name);
            }
            AstKind::PropertyDefinition(node) => {
                if let Some(value) = &node.value {
                    self.name(value, key_name(&node.key).or(Some(Name::Unknown)));
                }
            }
            AstKind::AccessorProperty(node) => {
                if let Some(value) = &node.value {
                    self.name(value, key_name(&node.key).or(Some(Name::Unknown)));
                }
            }
            AstKind::ExportDefaultDeclaration(node) => {
                if let Some(value) = node.declaration.as_expression() {
                    self.name(value, Some(known("default")));
                }
            }
            _ => {}
        }
    }

    fn parts(&self, statements: &[Statement<'_>]) -> Vec<Part> {
        let mut parts = Vec::new();
        for statement in statements {
            let span = span_of(statement.span());
            let Statement::VariableDeclaration(node) = statement else {
                if !declares(statement) {
                    parts.push(Part::Runs { start: span.start });
                } else if matches!(statement, Statement::ClassDeclaration(class) if runs_code(class))
                {
                    parts.push(Part::Fixed);
                }
                continue;
            };
            if node.kind.is_var() {
                parts.push(Part::Runs { start: span.start });
                continue;
            }
            for variable in &node.declarations {
                let Some(value) = &variable.init else {
                    continue;
                };
                // Making a function does nothing, and a switch would take its name.
                if takes_name(value) {
                    if matches!(value.get_inner_expression(), Expression::ClassExpression(class) if runs_code(class))
                    {
                        parts.push(Part::Fixed);
                    }
                    continue;
                }
                parts.push(match instead_of_value(&variable.id) {
                    Some(instead) if !node.kind.is_using() => Part::Value {
                        value: span_of(value.span()),
                        instead,
                    },
                    _ => Part::Fixed,
                });
            }
            if !self.source[..span.end].ends_with(';') {
                parts.push(Part::Unended { span });
            }
        }
        parts
    }

    /// Where the second semicolon in the head of a `for` without a test is.
    fn for_test(&self, node: &ForStatement<'_>) -> Option<usize> {
        let after = |at: usize, what: &str| {
            let start = code_from(self.source, self.comments, at);
            self.source[start..].starts_with(what).then_some(start + 1)
        };
        let open = match &node.init {
            Some(init) => init.span().end as usize,
            None => after(node.span.start as usize + "for".len(), "(")?,
        };
        Some(after(after(open, ";")?, ";")? - 1)
    }
}

fn can_end_with_line(above: &[AstKind<'_>], index: usize) -> bool {
    match above[index] {
        AstKind::ExpressionStatement(_)
        | AstKind::ReturnStatement(_)
        | AstKind::ThrowStatement(_)
        | AstKind::PropertyDefinition(_)
        | AstKind::AccessorProperty(_)
        | AstKind::ExportDefaultDeclaration(_)
        | AstKind::TSExportAssignment(_) => true,
        // In the head of a loop it is no statement.
        AstKind::VariableDeclaration(node) => !index.checked_sub(1).is_some_and(|up| {
            let head = |body: &Statement<'_>| node.span.end <= body.span().start;
            match above[up] {
                AstKind::ForStatement(outer) => head(&outer.body),
                AstKind::ForInStatement(outer) => head(&outer.body),
                AstKind::ForOfStatement(outer) => head(&outer.body),
                _ => false,
            }
        }),
        _ => false,
    }
}

/// The node around `above[at]` that a switch has to go around instead, because brackets around
/// this one would change what it means.
fn outside(above: &[AstKind<'_>], at: usize) -> Option<usize> {
    let range = above[at].span();
    let mut up = at.checked_sub(1)?;
    // A `?.` that finds nothing skips the rest of the chain, which ends at a bracket.
    if reaches_optional(above[at]) && goes_on(above[up], range) {
        while !matches!(above[up], AstKind::ChainExpression(_)) {
            up = up.checked_sub(1)?;
        }
        return Some(up);
    }
    // A template belongs to the tag before it.
    if let (AstKind::TemplateLiteral(_), AstKind::TaggedTemplateExpression(outer)) =
        (above[at], above[up])
        && outer.quasi.span == range
    {
        return Some(up);
    }
    // A member that is called gives its object as `this`, and one that is deleted is gone.
    if !is_member(above[at]) {
        return None;
    }
    while matches!(
        above[up],
        AstKind::ParenthesizedExpression(_)
            | AstKind::TSAsExpression(_)
            | AstKind::TSSatisfiesExpression(_)
            | AstKind::TSNonNullExpression(_)
            | AstKind::TSTypeAssertion(_)
            | AstKind::TSInstantiationExpression(_)
    ) {
        up = up.checked_sub(1)?;
    }
    let range = above[up + 1].span();
    let uses = match above[up] {
        AstKind::CallExpression(outer) => outer.callee.span() == range,
        AstKind::TaggedTemplateExpression(outer) => outer.tag.span() == range,
        AstKind::UnaryExpression(outer) => outer.operator == UnaryOperator::Delete,
        _ => false,
    };
    uses.then_some(up)
}

/// Whether `outer` is the next link of a chain after the one at `range`.
fn goes_on(outer: AstKind<'_>, range: Range) -> bool {
    match outer {
        AstKind::CallExpression(node) => node.callee.span() == range,
        AstKind::StaticMemberExpression(node) => node.object.span() == range,
        AstKind::ComputedMemberExpression(node) => node.object.span() == range,
        AstKind::PrivateFieldExpression(node) => node.object.span() == range,
        AstKind::TSNonNullExpression(_) => true,
        _ => false,
    }
}

/// Whether this link of a chain, or one before it, is a `?.`.
fn reaches_optional(kind: AstKind<'_>) -> bool {
    let mut link = match kind {
        AstKind::CallExpression(node) if !node.optional => &node.callee,
        AstKind::StaticMemberExpression(node) if !node.optional => &node.object,
        AstKind::ComputedMemberExpression(node) if !node.optional => &node.object,
        AstKind::PrivateFieldExpression(node) if !node.optional => &node.object,
        AstKind::TSNonNullExpression(node) => &node.expression,
        AstKind::CallExpression(_)
        | AstKind::StaticMemberExpression(_)
        | AstKind::ComputedMemberExpression(_)
        | AstKind::PrivateFieldExpression(_) => return true,
        _ => return false,
    };
    loop {
        link = match link {
            Expression::CallExpression(node) if !node.optional => &node.callee,
            Expression::StaticMemberExpression(node) if !node.optional => &node.object,
            Expression::ComputedMemberExpression(node) if !node.optional => &node.object,
            Expression::PrivateFieldExpression(node) if !node.optional => &node.object,
            Expression::TSNonNullExpression(node) => &node.expression,
            Expression::CallExpression(_)
            | Expression::StaticMemberExpression(_)
            | Expression::ComputedMemberExpression(_)
            | Expression::PrivateFieldExpression(_) => return true,
            _ => return false,
        };
    }
}

fn is_member(kind: AstKind<'_>) -> bool {
    match kind {
        AstKind::StaticMemberExpression(_)
        | AstKind::ComputedMemberExpression(_)
        | AstKind::PrivateFieldExpression(_) => true,
        AstKind::ChainExpression(node) => match &node.expression {
            ChainElement::CallExpression(_) => false,
            ChainElement::TSNonNullExpression(node) => {
                let inner = node.expression.get_inner_expression();
                inner.is_member_expression()
            }
            _ => true,
        },
        _ => false,
    }
}

fn is_expression(kind: AstKind<'_>) -> bool {
    !matches!(
        kind,
        AstKind::Program(_)
            | AstKind::ExpressionStatement(_)
            | AstKind::FunctionBody(_)
            | AstKind::Directive(_)
    )
}

impl<'a> Visit<'a> for Places<'a> {
    fn enter_node(&mut self, kind: AstKind<'a>) {
        self.above.push(kind);
        let span = span_of(kind.span());
        // The first one is the outermost: a whole chain, and not its last link.
        if is_expression(kind) && self.wanted.remove(&span) {
            self.place(span);
        }
        self.read.extend(read_by_tools(kind, &self.uses));
        self.names(kind);
        match kind {
            AstKind::Program(node) => {
                self.comments = &node.comments;
                self.uses = Uses::of(node);
            }
            AstKind::ForStatement(node) if node.test.is_none() => {
                self.for_tests
                    .extend(self.for_test(node).map(|at| (span, at)));
            }
            AstKind::MethodDefinition(node) if node.kind.is_constructor() => {
                self.constructors.insert(span);
            }
            AstKind::SwitchStatement(node) => {
                for (index, case) in node.cases.iter().enumerate() {
                    let Some(first) = case.consequent.first() else {
                        continue;
                    };
                    let declares = case.consequent.iter().any(declares);
                    let case_of = Case {
                        first: first.span().start as usize,
                        is_last: index + 1 == node.cases.len(),
                        parts: declares.then(|| self.parts(&case.consequent)),
                    };
                    self.cases.insert(span_of(case.span), case_of);
                }
            }
            _ => {}
        }
    }

    fn leave_node(&mut self, _: AstKind<'a>) {
        self.above.pop();
    }
}

/// Whether a statement declares something that brackets around it would hide.
fn declares(statement: &Statement<'_>) -> bool {
    match statement {
        Statement::VariableDeclaration(node) => !node.kind.is_var(),
        _ => statement.as_declaration().is_some(),
    }
}

/// Whether making this class runs code of its own, and not only what its methods do later.
fn runs_code(class: &Class<'_>) -> bool {
    let element_runs = |element: &ClassElement<'_>| {
        let (decorators, has_value) = match element {
            ClassElement::StaticBlock(block) => return !block.body.is_empty(),
            ClassElement::TSIndexSignature(_) => return false,
            ClassElement::MethodDefinition(node) => (&node.decorators, false),
            ClassElement::PropertyDefinition(node) => (&node.decorators, node.value.is_some()),
            ClassElement::AccessorProperty(node) => (&node.decorators, node.value.is_some()),
        };
        let key = element.property_key().and_then(PropertyKey::as_expression);
        !decorators.is_empty()
            || key.is_some_and(|key| !key.is_literal())
            || element.r#static() && has_value
    };
    let base = class.heritage.as_ref().map(|base| &base.expression);
    !class.declare
        && (!class.decorators.is_empty()
            || base.is_some_and(|base| !base.get_inner_expression().is_identifier_reference())
            || class.body.body.iter().any(element_runs))
}

/// What a variable gets when the statement that gives it a value is skipped. Nothing for a
/// pattern that would then fail or run code of its own.
fn instead_of_value(pattern: &BindingPattern<'_>) -> Option<&'static str> {
    let is_name = |pattern: &BindingPattern<'_>| pattern.is_binding_identifier();
    match pattern {
        BindingPattern::BindingIdentifier(_) => Some("void 0"),
        BindingPattern::ObjectPattern(node) => (node.properties.iter())
            .all(|property| property.key.as_expression().is_none() && is_name(&property.value))
            .then_some("{}"),
        BindingPattern::ArrayPattern(node) => (node.elements.iter())
            .all(|element| element.as_binding_pattern().is_none_or(is_name))
            .then_some("[]"),
        _ => None,
    }
}

fn known(name: &str) -> Name {
    Name::Known(serde_json::to_string(name).expect("a text can be written as JSON"))
}

/// The name that a key gives, when that is known without running the code.
fn key_name(key: &PropertyKey<'_>) -> Option<Name> {
    let written = |raw: Option<&str>| raw.map(|raw| Name::Known(raw.to_string()));
    match key {
        PropertyKey::StaticIdentifier(name) => Some(known(&name.name)),
        PropertyKey::PrivateIdentifier(name) => Some(known(&format!("#{}", name.name))),
        PropertyKey::StaticStringLiteral(text) => text.value.as_str().map(known),
        PropertyKey::StaticNumericLiteral(number) => written(number.raw.as_deref()),
        PropertyKey::StaticBigIntLiteral(number) => written(number.raw.as_deref()),
        key => match key.as_expression()?.without_parentheses() {
            Expression::StringLiteral(text) => text.value.as_str().map(known),
            Expression::NumericLiteral(number) => written(number.raw.as_deref()),
            _ => None,
        },
    }
}

/// Whether this gets its name from the variable it is the value of.
fn takes_name(value: &Expression<'_>) -> bool {
    match value.get_inner_expression() {
        Expression::ArrowFunctionExpression(_) => true,
        Expression::FunctionExpression(node) => node.id.is_none(),
        Expression::ClassExpression(node) => node.id.is_none(),
        _ => false,
    }
}

/// What Vite, vitest and jest read from the source while they compile it, where a switch makes
/// the file fail or does not get the treatment that the original gets.
fn read_by_tools(kind: AstKind<'_>, uses: &Uses) -> Option<(Span, &'static str)> {
    let arguments = |callee: Range, whole: Range| span_of(Range::new(callee.end, whole.end));
    match kind {
        // It takes only texts, arrays and objects that are written out.
        AstKind::CallExpression(node) if is_glob(&node.callee) => {
            Some((arguments(node.callee.span(), node.span), GLOB))
        }
        // These go to the top of the file, where no `if` can go along. Babel also refuses a
        // factory that uses a name from outside it.
        AstKind::CallExpression(node) if uses.are_hoisted(node) => {
            Some((span_of(node.span), HOISTED))
        }
        AstKind::ExpressionStatement(node) => {
            let call = match node.expression.without_parentheses() {
                Expression::AwaitExpression(node) => node.argument.without_parentheses(),
                other => other,
            };
            matches!(call, Expression::CallExpression(call) if uses.are_hoisted(call))
                .then(|| (span_of(node.span), HOISTED))
        }
        // Of `new Worker(new URL(..), { type: 'module' })` the options are read as well.
        AstKind::NewExpression(node) if is_file_url(node) || starts_worker(node) => {
            Some((arguments(node.callee.span(), node.span), FILE_URL))
        }
        _ => None,
    }
}

const GLOB: &str = "Vite reads the arguments of import.meta.glob while it compiles";
const HOISTED: &str = "a mock is moved to the top of the file before it runs";
const FILE_URL: &str = "Vite reads the path of a file from a URL while it compiles";

fn is_import_meta(expr: &Expression<'_>) -> bool {
    matches!(expr.get_inner_expression(), Expression::ImportMeta(_))
}

fn is_glob(callee: &Expression<'_>) -> bool {
    matches!(callee.get_inner_expression(), Expression::StaticMemberExpression(member)
        if member.property.name.starts_with("glob") && is_import_meta(&member.object))
}

/// The variables that the namespaces of the file export.
#[derive(Default)]
struct Exported(Vec<SymbolId>);

impl<'a> Visit<'a> for Exported {
    fn visit_ts_module_block(&mut self, block: &TSModuleBlock<'a>) {
        for statement in &block.body {
            if let Statement::ExportDeclaration(export) = statement
                && let Declaration::VariableDeclaration(declared) = &export.declaration
            {
                for each in &declared.declarations {
                    let names = each.id.get_binding_identifiers();
                    self.0.extend(names.iter().map(|name| name.symbol_id()));
                }
            }
        }
        walk::walk_ts_module_block(self, block);
    }
}

/// Where the file uses the mock object of its runner, and not something of its own that has the
/// same name, and where it uses what a namespace exports.
#[derive(Default)]
struct Uses {
    vitest: HashSet<ReferenceId>,
    jest: HashSet<ReferenceId>,
    /// `import * as g from '@jest/globals'`, where it is `g.jest`.
    jest_globals: HashSet<ReferenceId>,
    /// The variables that a TypeScript namespace exports.
    members: HashSet<ReferenceId>,
}

impl Uses {
    fn of(program: &Program<'_>) -> Self {
        let semantic = SemanticBuilder::new().build(program).semantic;
        let scoping = semantic.scoping();
        let mut found = Uses::default();
        // `declare const jest: any` only tells the type of the global one.
        let ambient = |name: &str| {
            let symbol = scoping.get_root_binding(Ident::from(name));
            symbol.filter(|&symbol| scoping.symbol_flags(symbol).is_ambient())
        };
        for (names, uses) in [
            (&["vi", "vitest"][..], &mut found.vitest),
            (&["jest"][..], &mut found.jest),
        ] {
            for name in names {
                let global = scoping
                    .root_unresolved_references()
                    .get(&Ident::from(*name));
                uses.extend(global.into_iter().flatten());
                if let Some(symbol) = ambient(name) {
                    uses.extend(scoping.get_resolved_reference_ids(symbol));
                }
            }
        }
        for statement in &program.body {
            let Statement::ImportDeclaration(import) = statement else {
                continue;
            };
            for specifier in import.specifiers.iter().flatten() {
                let local = specifier.local();
                let uses = match (import.source.value.as_str(), specifier) {
                    // vitest goes by the name in the file.
                    (Some("vitest"), ImportDeclarationSpecifier::ImportSpecifier(node))
                        if matches!(node.imported.name().as_str(), "vi" | "vitest")
                            && matches!(local.name.as_str(), "vi" | "vitest") =>
                    {
                        &mut found.vitest
                    }
                    (Some("@jest/globals"), ImportDeclarationSpecifier::ImportSpecifier(node))
                        if node.imported.name() == "jest" =>
                    {
                        &mut found.jest
                    }
                    (
                        Some("@jest/globals"),
                        ImportDeclarationSpecifier::ImportNamespaceSpecifier(_),
                    ) => &mut found.jest_globals,
                    _ => continue,
                };
                uses.extend(scoping.get_resolved_reference_ids(local.symbol_id()));
            }
        }
        let mut exported = Exported::default();
        if program.source_type.is_typescript() {
            exported.visit_program(program);
        }
        for symbol in exported.0 {
            let uses = scoping.get_resolved_reference_ids(symbol);
            found.members.extend(uses);
        }
        found
    }

    /// `vi.mock(..)` and the like, also as the last of a chain of them.
    fn are_hoisted(&self, call: &CallExpression<'_>) -> bool {
        let Expression::StaticMemberExpression(member) = call.callee.get_inner_expression() else {
            return false;
        };
        let is_use = |uses: &HashSet<ReferenceId>, name: &IdentifierReference<'_>| {
            (name.reference_id.get()).is_some_and(|id| uses.contains(&id))
        };
        let is_jest = match member.object.get_inner_expression() {
            Expression::Identifier(name) if is_use(&self.vitest, name) => false,
            Expression::Identifier(name) if is_use(&self.jest, name) => true,
            Expression::StaticMemberExpression(jest)
                if jest.property.name == "jest"
                    && matches!(jest.object.get_inner_expression(), Expression::Identifier(all)
                        if is_use(&self.jest_globals, all)) =>
            {
                true
            }
            Expression::CallExpression(before) => return self.are_hoisted(before),
            _ => return false,
        };
        let methods: &[&str] = if is_jest {
            &[
                "mock",
                "unmock",
                "deepUnmock",
                "enableAutomock",
                "disableAutomock",
            ]
        } else {
            &["mock", "unmock", "hoisted"]
        };
        methods.contains(&member.property.name.as_str())
    }
}

/// `new URL(.., import.meta.url)`.
fn is_file_url(node: &NewExpression<'_>) -> bool {
    let base = node.arguments.get(1).and_then(Argument::as_expression);
    let is_own = |base: &Expression<'_>| {
        matches!(base.get_inner_expression(), Expression::StaticMemberExpression(member)
            if member.property.name == "url" && is_import_meta(&member.object))
    };
    is_named_behind_casts(&node.callee, &["URL"]) && base.is_some_and(is_own)
}

fn starts_worker(node: &NewExpression<'_>) -> bool {
    let file = node.arguments.first().and_then(Argument::as_expression);
    is_named_behind_casts(&node.callee, &["Worker", "SharedWorker"])
        && file.is_some_and(|file| {
            matches!(file.get_inner_expression(), Expression::NewExpression(url) if is_file_url(url))
        })
}

fn is_named_behind_casts(expr: &Expression<'_>, names: &[&str]) -> bool {
    matches!(expr.get_inner_expression(), Expression::Identifier(name)
        if names.contains(&name.name.as_str()))
}
