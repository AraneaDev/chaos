//! The statements of a TypeScript or JavaScript file and what stands in it besides usual code,
//! for the keys of mutants.

use super::parse::parse;
use crate::identity::{Code, Kind, Piece, Statement as Found, is_word, operator};
use crate::mutant::Span;
use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span as Range};
use std::path::Path;

/// `None` when `source` is not valid. Call it where the stack is large enough, as `parse`.
pub(crate) fn read(source: &str, path: &Path) -> Option<Code> {
    let allocator = Allocator::default();
    let program = parse(&allocator, source, path).ok()?;
    let mut walk = Walk {
        source,
        code: Code::default(),
        closed: program.comments.iter().map(|c| span_of(c.span)).collect(),
    };
    walk.visit_program(&program);
    let Walk {
        mut code, closed, ..
    } = walk;
    tokens(source, closed, &mut code.pieces);
    Some(code)
}

/// What can stand around a replacement: an expression, in which `await`, `yield` and `super` are
/// allowed, a statement, a header, a `case` or a member.
const AROUND: [(&str, &str); 5] = [
    ("({async*a(){(", "\n)}})"),
    ("({async*a(){for(;;){", "\n}}})"),
    ("({async*a(){", "\n;}})"),
    ("({async*a(){switch(0){", "\n}}})"),
    ("(class{", "\n})"),
];

/// The pieces of some code that does not have to be valid on its own.
pub(crate) fn pieces_of(code: &str, path: &Path) -> Vec<Piece> {
    // The others have only tokens, and looking at the tree takes a while.
    let is_plain = !code.contains(['"', '\'', '`', '/', '<', ';', '{', '\n'])
        // Brackets around the value of a statement say nothing.
        && !(code.contains('(') && ["=", "return", "throw"].iter().any(|of| code.contains(of)));
    let read_in = |(before, after): &(&str, &str)| {
        let mut pieces = read(&format!("{before}{code}{after}"), path)?.pieces;
        let all = before.len()..before.len() + code.len();
        pieces.retain(|piece| all.contains(&piece.span.start));
        for piece in &mut pieces {
            piece.span.start -= all.start;
            piece.span.end -= all.start;
        }
        Some(pieces)
    };
    let read = (!is_plain).then(|| AROUND.iter().find_map(read_in));
    read.flatten().unwrap_or_else(|| {
        let mut pieces = Vec::new();
        tokens(code, Vec::new(), &mut pieces);
        pieces
    })
}

/// Adds the tokens of the code that is not in `closed`.
fn tokens(source: &str, mut closed: Vec<Span>, pieces: &mut Vec<Piece>) {
    closed.sort_by_key(|span| span.start);
    let end = Span {
        start: source.len(),
        end: source.len(),
    };
    let mut at = 0;
    for closed in closed.into_iter().chain([end]) {
        while at < closed.start {
            let code = &source[at..closed.start];
            let first = code.chars().next().unwrap_or_default();
            let length = if is_word(first) {
                code.find(|c| !is_word(c)).unwrap_or(code.len())
            } else if first.is_whitespace() || first == '\u{feff}' {
                at += first.len_utf8();
                continue;
            } else {
                operator(code)
            };
            let span = Span {
                start: at,
                end: at + length,
            };
            let kind = Kind::Token;
            pieces.push(Piece { span, kind });
            at = span.end;
        }
        at = at.max(closed.end);
    }
}

fn span_of(range: Range) -> Span {
    Span {
        start: range.start as usize,
        end: range.end as usize,
    }
}

struct Walk<'s> {
    source: &'s str,
    code: Code,
    /// Where no tokens are: comments, literals, and every `;` that says nothing.
    closed: Vec<Span>,
}

impl Walk<'_> {
    fn piece(&mut self, range: Range, kind: Kind) {
        let span = span_of(range);
        self.code.pieces.push(Piece { span, kind });
    }

    fn closed(&mut self, range: Range, kind: Kind) {
        self.closed.push(span_of(range));
        self.piece(range, kind);
    }

    /// The end of a statement or a member, which can have a sign there or not.
    fn end(&mut self, range: Range) {
        let mut at = range.end;
        if self.source[..at as usize].ends_with([';', ',']) {
            at -= 1;
            self.closed.push(span_of(Range::new(at, range.end)));
        }
        self.piece(Range::empty(at), Kind::End);
    }

    /// The members of an interface or a type. What is between them says nothing.
    fn members(&mut self, body: Range, members: &[TSSignature<'_>]) {
        let starts = members.iter().skip(1).map(|member| member.span().start);
        let starts: Vec<u32> = starts.chain([body.end - 1]).collect();
        for (member, next) in members.iter().zip(starts) {
            let range = member.span();
            self.end(range);
            self.closed.push(span_of(Range::new(range.end, next)));
        }
    }

    /// The brackets around the whole value of a statement say nothing, but without them `x = (a, b)`
    /// and `() => ({})` would be read as something else. Gives what is left without them.
    fn drop_brackets<'e, 'a>(
        &mut self,
        mut value: &'e Expression<'a>,
        kept: &dyn Fn(&Expression<'_>) -> bool,
    ) -> &'e Expression<'a> {
        while let Expression::ParenthesizedExpression(node) = value {
            if kept(&node.expression) {
                break;
            }
            let Range { start, end, .. } = node.span;
            self.closed.push(span_of(Range::new(start, start + 1)));
            self.closed.push(span_of(Range::new(end - 1, end)));
            value = &node.expression;
        }
        value
    }

    /// Of `a = b = (c)` and `a = (b = (c))` too.
    fn assigned(&mut self, mut value: &Expression<'_>) {
        loop {
            value = self.drop_brackets(value, &is_sequence);
            let Expression::AssignmentExpression(node) = value else {
                return;
            };
            value = &node.right;
        }
    }

    fn add(&mut self, inside: Range, text: Range) {
        self.code.statements.push(Found {
            inside: span_of(inside),
            text: span_of(text),
        });
    }

    /// One whose text ends where its body starts.
    fn header(&mut self, range: Range, body: Range) {
        self.add(range, Range::new(range.start, body.start));
    }

    /// One whose bodies, if it has any, are pieces.
    fn whole(&mut self, range: Range) {
        self.add(range, range);
    }
}

fn is_sequence(it: &Expression<'_>) -> bool {
    matches!(it, Expression::SequenceExpression(_))
}

impl<'a> Visit<'a> for Walk<'_> {
    fn visit_statement(&mut self, it: &Statement<'a>) {
        match it {
            Statement::ExpressionStatement(node) => {
                let expression = node.expression.without_parentheses();
                if matches!(expression, Expression::AssignmentExpression(_)) {
                    self.assigned(expression);
                }
            }
            Statement::ReturnStatement(node) => {
                if let Some(value) = &node.argument {
                    self.drop_brackets(value, &|_| false);
                }
            }
            Statement::ThrowStatement(node) => {
                self.drop_brackets(&node.argument, &|_| false);
            }
            _ => {}
        }
        match it {
            // Belongs to the statement around it.
            Statement::BlockStatement(_) => {}
            Statement::IfStatement(node) => {
                self.header(node.span, node.consequent.span());
                if let Some(other) = &node.alternate {
                    self.piece(node.consequent.span(), Kind::Body);
                    let text = Range::new(node.span.start, other.span().start);
                    self.add(other.span(), text);
                }
            }
            Statement::DoWhileStatement(node) => {
                self.piece(node.body.span(), Kind::Body);
                self.whole(node.span);
            }
            Statement::WhileStatement(node) => self.header(node.span, node.body.span()),
            Statement::ForStatement(node) => self.header(node.span, node.body.span()),
            Statement::ForInStatement(node) => self.header(node.span, node.body.span()),
            Statement::ForOfStatement(node) => self.header(node.span, node.body.span()),
            Statement::WithStatement(node) => self.header(node.span, node.body.span()),
            Statement::LabeledStatement(node) => self.header(node.span, node.body.span()),
            Statement::SwitchStatement(node) => match node.cases.first() {
                Some(first) => self.header(node.span, first.span),
                None => self.whole(node.span),
            },
            Statement::TryStatement(node) => {
                self.header(node.span, node.block.span);
                if let Some(last) = &node.finalizer {
                    let before = (node.handler.as_ref()).map_or(node.block.span, |h| h.span);
                    self.add(last.span, Range::new(before.end, last.span.start));
                }
            }
            _ => self.whole(it.span()),
        }
        if has_end(it) {
            self.end(it.span());
        }
        walk::walk_statement(self, it);
    }

    fn visit_statements(&mut self, it: &oxc_allocator::Vec<'a, Statement<'a>>) {
        // One that does nothing. It is something only where it is the whole body of a loop.
        for empty in it
            .iter()
            .filter(|s| matches!(s, Statement::EmptyStatement(_)))
        {
            self.closed.push(span_of(empty.span()));
        }
        walk::walk_statements(self, it);
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let Some(value) = &it.init {
            self.assigned(value);
        }
        walk::walk_variable_declarator(self, it);
    }

    fn visit_property_definition(&mut self, it: &PropertyDefinition<'a>) {
        if let Some(value) = &it.value {
            self.assigned(value);
        }
        walk::walk_property_definition(self, it);
    }

    fn visit_accessor_property(&mut self, it: &AccessorProperty<'a>) {
        if let Some(value) = &it.value {
            self.assigned(value);
        }
        walk::walk_accessor_property(self, it);
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        if let Some(value) = it.body.as_expression() {
            let source = self.source;
            // Read as the body of the function without its brackets.
            let is_object =
                |it: &Expression<'_>| source[span_of(it.span()).start..].starts_with('{');
            self.drop_brackets(value, &|it| is_sequence(it) || is_object(it));
        }
        walk::walk_arrow_function_expression(self, it);
    }

    fn visit_directive(&mut self, it: &Directive<'a>) {
        self.end(it.span);
        walk::walk_directive(self, it);
    }

    fn visit_switch_case(&mut self, it: &SwitchCase<'a>) {
        match it.consequent.first() {
            Some(first) => self.header(it.span, first.span()),
            None => self.whole(it.span),
        }
        walk::walk_switch_case(self, it);
    }

    fn visit_catch_clause(&mut self, it: &CatchClause<'a>) {
        self.header(it.span, it.body.span);
        walk::walk_catch_clause(self, it);
    }

    fn visit_class_element(&mut self, it: &ClassElement<'a>) {
        match it {
            ClassElement::StaticBlock(node) => {
                let word = Range::sized(node.span.start, "static".len() as u32);
                self.add(node.span, word);
            }
            _ => self.whole(it.span()),
        }
        let is_whole = match it {
            ClassElement::StaticBlock(_) => true,
            ClassElement::MethodDefinition(node) => node.value.body.is_some(),
            _ => false,
        };
        if !is_whole {
            self.end(it.span());
        }
        walk::walk_class_element(self, it);
    }

    fn visit_decorators(&mut self, it: &oxc_allocator::Vec<'a, Decorator<'a>>) {
        // Those before an `export` stand outside of that statement, which is the last one yet.
        if let (Some(first), Some(last)) = (it.first(), self.code.statements.last_mut()) {
            let start = first.span.start as usize;
            last.inside.start = last.inside.start.min(start);
            last.text.start = last.text.start.min(start);
        }
        walk::walk_decorators(self, it);
    }

    // Bodies.

    fn visit_block_statement(&mut self, it: &BlockStatement<'a>) {
        self.piece(it.span, Kind::Body);
        walk::walk_block_statement(self, it);
    }

    fn visit_function_body(&mut self, it: &FunctionBody<'a>) {
        self.piece(it.span, Kind::Body);
        walk::walk_function_body(self, it);
    }

    fn visit_class_body(&mut self, it: &ClassBody<'a>) {
        self.piece(it.span, Kind::Body);
        // Between the members there are only comments and `;`.
        let starts = it.body.iter().map(|member| member.span().start);
        let mut from = it.span.start + 1;
        for (start, end) in starts
            .zip(it.body.iter().map(|member| member.span().end))
            .chain([(it.span.end - 1, it.span.end)])
        {
            self.closed.push(span_of(Range::new(from, start)));
            from = end;
        }
        walk::walk_class_body(self, it);
    }

    fn visit_ts_module_block(&mut self, it: &TSModuleBlock<'a>) {
        self.piece(it.span, Kind::Body);
        walk::walk_ts_module_block(self, it);
    }

    fn visit_ts_interface_body(&mut self, it: &TSInterfaceBody<'a>) {
        self.members(it.span, &it.body);
        walk::walk_ts_interface_body(self, it);
    }

    fn visit_ts_type_literal(&mut self, it: &TSTypeLiteral<'a>) {
        self.members(it.span, &it.members);
        walk::walk_ts_type_literal(self, it);
    }

    fn visit_ts_mapped_type(&mut self, it: &TSMappedType<'a>) {
        // Between this and the `}` there can only be a `]`, a `?`, a `;` and comments.
        let last =
            (it.type_annotation.as_ref().or(it.name_type.as_ref())).unwrap_or(&it.constraint);
        let (from, to) = (last.span().end as usize, it.span.end as usize - 1);
        let in_comment = |at: usize| self.closed.iter().any(|c| c.start <= at && at < c.end);
        let ends = self.source[from..to]
            .match_indices(';')
            .map(|(at, _)| from + at);
        if let Some(start) = ends.into_iter().find(|&at| !in_comment(at)) {
            let end = start + 1;
            self.closed.push(Span { start, end });
        }
        walk::walk_ts_mapped_type(self, it);
    }

    fn visit_ts_type_parameter_instantiation(&mut self, it: &TSTypeParameterInstantiation<'a>) {
        self.closed(Range::new(it.span.end - 1, it.span.end), Kind::CloseTypes);
        walk::walk_ts_type_parameter_instantiation(self, it);
    }

    fn visit_ts_type_parameter_declaration(&mut self, it: &TSTypeParameterDeclaration<'a>) {
        self.closed(Range::new(it.span.end - 1, it.span.end), Kind::CloseTypes);
        walk::walk_ts_type_parameter_declaration(self, it);
    }

    // Literals.

    fn visit_string_literal(&mut self, it: &StringLiteral<'a>) {
        self.closed(it.span, Kind::Literal);
    }

    fn visit_template_literal(&mut self, it: &TemplateLiteral<'a>) {
        self.piece(it.span, Kind::Literal);
        walk::walk_template_literal(self, it);
    }

    fn visit_ts_template_literal_type(&mut self, it: &TSTemplateLiteralType<'a>) {
        self.piece(it.span, Kind::Literal);
        walk::walk_ts_template_literal_type(self, it);
    }

    fn visit_template_element(&mut self, it: &TemplateElement<'a>) {
        self.closed.push(span_of(it.span));
    }

    fn visit_reg_exp_literal(&mut self, it: &RegExpLiteral<'a>) {
        self.closed(it.span, Kind::Literal);
    }

    fn visit_jsx_text(&mut self, it: &JSXText<'a>) {
        self.closed(it.span, Kind::JsxText);
    }
}

/// Whether a `;` comes after it, written or not.
fn has_end(it: &Statement<'_>) -> bool {
    let of = |declaration: &Declaration<'_>| match declaration {
        Declaration::FunctionDeclaration(node) => node.body.is_none(),
        Declaration::TSExternalModuleDeclaration(node) => node.body.is_none(),
        Declaration::ClassDeclaration(_)
        | Declaration::TSInterfaceDeclaration(_)
        | Declaration::TSNamespaceDeclaration(_)
        | Declaration::TSEnumDeclaration(_)
        | Declaration::TSGlobalDeclaration(_) => false,
        _ => true,
    };
    match it {
        Statement::BlockStatement(_)
        | Statement::EmptyStatement(_)
        | Statement::ForInStatement(_)
        | Statement::ForOfStatement(_)
        | Statement::ForStatement(_)
        | Statement::IfStatement(_)
        | Statement::LabeledStatement(_)
        | Statement::SwitchStatement(_)
        | Statement::TryStatement(_)
        | Statement::WhileStatement(_)
        | Statement::WithStatement(_) => false,
        Statement::ExportDeclaration(node) => of(&node.declaration),
        Statement::ExportDefaultDeclaration(node) => match &node.declaration {
            ExportDefaultDeclarationKind::FunctionDeclaration(node) => node.body.is_none(),
            ExportDefaultDeclarationKind::ClassDeclaration(_)
            | ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => false,
            _ => true,
        },
        _ => it.as_declaration().is_none_or(of),
    }
}
