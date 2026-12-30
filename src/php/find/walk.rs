//! The walk over the tree. Where PHP wants a variable and nothing else, only what stands inside
//! it is visited as an expression: no switch can go around the variable itself.

use super::functions::{Body, Code};
use super::*;

/// Where something stands that has to stay the variable it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Spot {
    /// Read without a complaint when it is missing, as in `isset` and before `??`.
    Quiet,
    /// Written to, made a reference of, or used as the name of a class or function.
    Fixed,
}

impl<'t> Finder<'t> {
    // Ways to go on.

    /// Walks to what an operator or a call works on.
    pub(super) fn operand(&mut self, walk: impl FnOnce(&mut Self)) {
        self.operators += 1;
        walk(self);
        self.operators -= 1;
    }

    /// Walks to code that is no part of the operators around it, such as an argument.
    pub(super) fn apart(&mut self, walk: impl FnOnce(&mut Self)) {
        let before = std::mem::take(&mut self.operators);
        walk(self);
        self.operators = before;
    }

    /// Walks to what PHP works out before a switch can work.
    pub(super) fn constant(&mut self, walk: impl FnOnce(&mut Self)) {
        let before = std::mem::replace(&mut self.constant, true);
        self.apart(walk);
        self.constant = before;
    }

    // Statements.

    pub(super) fn statements(&mut self, all: &'t [Statement<'t>]) {
        let after = self.goes_on;
        // What runs after each of them, from the last one back.
        let mut goes_on = vec![after; all.len()];
        for index in (1..all.len()).rev() {
            goes_on[index - 1] = self.does_something(&all[index], goes_on[index]);
        }
        for (statement, goes_on) in all.iter().zip(goes_on) {
            self.goes_on = goes_on;
            self.statement(statement);
        }
        self.goes_on = after;
    }

    pub(super) fn statement(&mut self, it: &'t Statement<'t>) {
        match it {
            Statement::Namespace(node) => self.statements(node.statements().nodes),
            Statement::Class(node) => {
                let is_final = node.modifiers.iter().any(Modifier::is_final);
                self.members(Some(&node.name), node.members.nodes, is_final);
            }
            Statement::Trait(node) => self.members(Some(&node.name), node.members.nodes, false),
            Statement::Enum(node) => self.members(Some(&node.name), node.members.nodes, true),
            Statement::Block(node) => self.statements(node.statements.nodes),
            Statement::Function(node) => self.function(Code {
                name: Some(name_of(&node.name)),
                attributes: node.attribute_lists.nodes,
                parameters: Some(&node.parameter_list),
                hint: node.return_type_hint.as_ref().map(|hint| &hint.hint),
                by_reference: node.ampersand.is_some(),
                body: Body::Block(&node.body),
            }),
            Statement::Declare(node) => match &node.body {
                DeclareBody::Statement(body) => self.statement(body),
                DeclareBody::ColonDelimited(body) => self.statements(body.statements.nodes),
            },
            Statement::Try(node) => self.r#try(node),
            Statement::Foreach(node) => self.foreach(node),
            Statement::For(node) => self.r#for(node),
            Statement::While(node) => {
                self.tested(node.condition, true);
                self.inside(Around::Loop, |this| match &node.body {
                    WhileBody::Statement(body) => this.statement(body),
                    WhileBody::ColonDelimited(body) => this.statements(body.statements.nodes),
                });
            }
            Statement::DoWhile(node) => {
                self.inside(Around::Loop, |this| this.statement(node.statement));
                self.tested(node.condition, true);
            }
            Statement::Continue(node) => {
                self.jump(
                    self.without_tag(span_of(it)),
                    node.r#continue.span,
                    node.level,
                    "break",
                );
            }
            Statement::Break(node) => {
                self.jump(
                    self.without_tag(span_of(it)),
                    node.r#break.span,
                    node.level,
                    "continue",
                );
            }
            Statement::Switch(node) => self.switch(node),
            Statement::If(node) => self.r#if(node),
            Statement::Return(node) => {
                self.returns(node.value, Some(self.without_tag(span_of(it))));
                if let Some(value) = node.value {
                    self.given_back(value);
                }
            }
            Statement::Expression(node) => self.expression_statement(node),
            Statement::Echo(node) => self.expressions(node.values.nodes),
            Statement::EchoTag(node) => self.expressions(node.values.nodes),
            Statement::Static(node) => {
                for value in node.items.nodes.iter().filter_map(StaticItem::value) {
                    self.constant(|this| this.expression(value));
                }
            }
            Statement::Unset(node) => {
                for value in node.values.nodes {
                    self.variable(value, Spot::Fixed);
                }
            }
            // An interface and a constant hold nothing that runs.
            Statement::Interface(_)
            | Statement::Constant(_)
            | Statement::OpeningTag(_)
            | Statement::ClosingTag(_)
            | Statement::Inline(_)
            | Statement::Use(_)
            | Statement::Goto(_)
            | Statement::Label(_)
            | Statement::Global(_)
            | Statement::HaltCompiler(_)
            | Statement::Noop(_) => {}
            // The parser can get more of them.
            _ => {}
        }
    }

    fn r#if(&mut self, node: &'t If<'t>) {
        self.tested(node.condition, false);
        match &node.body {
            IfBody::Statement(body) => {
                self.statement(body.statement);
                for other in body.else_if_clauses.nodes {
                    self.tested(other.condition, false);
                    self.statement(other.statement);
                }
                if let Some(other) = &body.else_clause {
                    self.statement(other.statement);
                }
            }
            IfBody::ColonDelimited(body) => {
                self.statements(body.statements.nodes);
                for other in body.else_if_clauses.nodes {
                    self.tested(other.condition, false);
                    self.statements(other.statements.nodes);
                }
                if let Some(other) = &body.else_clause {
                    self.statements(other.statements.nodes);
                }
            }
        }
    }

    fn r#for(&mut self, node: &'t For<'t>) {
        self.expressions(node.initializations.nodes);
        // Only the last one decides.
        match node.conditions.nodes.split_last() {
            None => self.endless_for(node),
            Some((last, before)) => {
                self.expressions(before);
                self.tested(last, true);
            }
        }
        self.expressions(node.increments.nodes);
        self.inside(Around::Loop, |this| match &node.body {
            ForBody::Statement(body) => this.statement(body),
            ForBody::ColonDelimited(body) => this.statements(body.statements.nodes),
        });
    }

    fn foreach(&mut self, node: &'t Foreach<'t>) {
        let by_reference = self.over_nothing(node);
        if by_reference {
            self.variable(node.expression, Spot::Fixed);
        } else {
            self.expression(node.expression);
        }
        match &node.target {
            ForeachTarget::Value(target) => self.target(target.value),
            ForeachTarget::KeyValue(target) => {
                self.target(target.key);
                self.target(target.value);
            }
        }
        self.inside(Around::Loop, |this| match &node.body {
            ForeachBody::Statement(body) => this.statement(body),
            ForeachBody::ColonDelimited(body) => this.statements(body.statements.nodes),
        });
    }

    fn expression_statement(&mut self, node: &'t ExpressionStatement<'t>) {
        // A number or a text by itself is thrown away, so changing it changes nothing.
        if node.expression.unparenthesized().is_literal() {
            return;
        }
        self.removed(node);
        if let Expression::Throw(throw) = node.expression {
            self.expression(throw.exception);
        } else {
            self.role = Role::Unused;
            self.expression(node.expression);
        }
    }

    // Expressions.

    fn expressions(&mut self, all: &'t [&'t Expression<'t>]) {
        for expr in all {
            self.expression(expr);
        }
    }

    pub(super) fn expression(&mut self, it: &'t Expression<'t>) {
        let role = std::mem::take(&mut self.role);
        let around = self.chain.take();
        let range = span_of(it);
        let side = self.side.take();
        if !matches!(it, Expression::Parenthesized(_)) {
            self.note_test(it, role, side);
        }
        match it {
            Expression::Parenthesized(node) => {
                // Brackets change nothing about what an expression is for.
                self.role = role;
                self.side = side;
                self.expression(node.expression);
            }
            Expression::Binary(node) => self.binary(it, node, role),
            Expression::UnaryPrefix(node) => self.unary_prefix(node),
            Expression::UnaryPostfix(node) => {
                self.update(range, span_of(&node.operator), node.operator.as_str());
                self.variable(node.operand, Spot::Fixed);
            }
            Expression::Literal(node) => self.literal(node),
            Expression::CompositeString(node) => {
                self.composite(node);
                self.parts(range, node.parts().nodes);
            }
            Expression::Assignment(node) => {
                self.assignment(node);
                self.target(node.lhs);
                if blocks::is_by_reference(node.lhs) {
                    self.variable(node.rhs, Spot::Fixed);
                } else {
                    self.expression(node.rhs);
                }
            }
            Expression::Conditional(node) => {
                if let Some(then) = node.then {
                    self.operand(|this| this.tested(node.condition, false));
                    self.expression(then);
                } else {
                    self.either(node);
                    self.operand(|this| this.expression(node.condition));
                }
                self.operand(|this| this.expression(node.r#else));
            }
            Expression::Array(node) => {
                self.array(range, &node.elements);
                self.elements(&node.elements);
            }
            Expression::LegacyArray(node) => {
                self.array(range, &node.elements);
                self.elements(&node.elements);
            }
            Expression::AnonymousClass(node) => {
                if let Some(arguments) = &node.argument_list {
                    self.partial_arguments(arguments);
                }
                self.members(None, node.members.nodes, false);
            }
            Expression::Closure(node) => self.function(Code {
                name: None,
                attributes: node.attribute_lists.nodes,
                parameters: Some(&node.parameter_list),
                hint: node.return_type_hint.as_ref().map(|hint| &hint.hint),
                by_reference: node.ampersand.is_some(),
                body: Body::Block(&node.body),
            }),
            Expression::ArrowFunction(node) => self.function(Code {
                name: None,
                attributes: node.attribute_lists.nodes,
                parameters: Some(&node.parameter_list),
                hint: node.return_type_hint.as_ref().map(|hint| &hint.hint),
                by_reference: node.ampersand.is_some(),
                body: Body::Expression(node.expression),
            }),
            Expression::ConstantAccess(node) => self.constant_name(range, node),
            Expression::Match(node) => self.r#match(node),
            Expression::Yield(node) => self.r#yield(range, node),
            Expression::Construct(node) => self.construct(node),
            Expression::Throw(node) => {
                self.without(Mutator::Call, range, node.exception);
                self.expression(node.exception);
            }
            Expression::Clone(node) => {
                self.without(Mutator::Call, range, node.object);
                self.expression(node.object);
            }
            Expression::PartialApplication(node) => {
                match node {
                    PartialApplication::Function(node) => self.callee(node.function),
                    PartialApplication::Method(node) => {
                        self.expression(node.object);
                        self.selector(&node.method);
                    }
                    PartialApplication::StaticMethod(node) => {
                        self.variable(node.class, Spot::Fixed);
                        self.selector(&node.method);
                    }
                }
                self.partial_arguments(node.get_argument_list());
            }
            Expression::Instantiation(node) => {
                self.variable(node.class, Spot::Fixed);
                if let Some(arguments) = &node.argument_list {
                    self.arguments(arguments);
                }
            }
            Expression::Pipe(node) => {
                self.operand(|this| this.expression(node.input));
                self.operand(|this| this.expression(node.callable));
            }
            Expression::Call(_)
            | Expression::Access(_)
            | Expression::ArrayAccess(_)
            | Expression::ArrayAppend(_) => {
                if let Expression::Call(Call::Function(call)) = it {
                    self.asks(range, call, role);
                }
                self.whole_chain(it);
            }
            Expression::Variable(node) => self.variable_name(node),
            // A list only stands where something is written to.
            Expression::List(_)
            | Expression::Identifier(_)
            | Expression::Parent(_)
            | Expression::Static(_)
            | Expression::Self_(_)
            | Expression::MagicConstant(_)
            | Expression::Error(_) => {}
            // The parser can get more of them.
            _ => {}
        }
        self.chain = around;
    }

    fn unary_prefix(&mut self, node: &'t UnaryPrefix<'t>) {
        let range = span_of(node);
        match node.operator {
            UnaryPrefixOperator::Reference(_) => self.target(node.operand),
            UnaryPrefixOperator::PreIncrement(at) | UnaryPrefixOperator::PreDecrement(at) => {
                let increments = matches!(node.operator, UnaryPrefixOperator::PreIncrement(_));
                self.update(range, span_of(&at), if increments { "++" } else { "--" });
                self.variable(node.operand, Spot::Fixed);
            }
            _ => {
                self.unary(node);
                self.operand(|this| {
                    if node.operator.is_not() {
                        this.role = Role::Negated;
                    }
                    this.expression(node.operand);
                });
            }
        }
    }

    /// A chain from its end, with nothing around it that belongs to it.
    fn whole_chain(&mut self, it: &'t Expression<'t>) {
        let ends = match it {
            Expression::Call(_) => ChainEnd::Call,
            _ => ChainEnd::Value,
        };
        let whole = span_of(it);
        let around = self.chain.replace(Chain { whole, ends });
        self.link(it);
        self.chain = around;
    }

    /// A part of a chain, with the rest of it still to go. What ends one, such as a bracket, is
    /// an expression by itself.
    fn link(&mut self, it: &'t Expression<'t>) {
        match it {
            Expression::Access(Access::Property(node)) => {
                self.operand(|this| this.link(node.object));
                self.selector(&node.property);
            }
            Expression::Access(Access::NullSafeProperty(node)) => {
                self.null_safe(span_of(&node.question_mark_arrow), false);
                self.operand(|this| this.link(node.object));
                self.selector(&node.property);
            }
            Expression::Access(Access::StaticProperty(_) | Access::ClassConstant(_)) => {
                self.variable(it, Spot::Quiet);
            }
            Expression::ArrayAccess(node) => {
                self.operand(|this| this.link(node.array));
                self.apart(|this| this.expression(node.index));
            }
            Expression::ArrayAppend(node) => self.operand(|this| this.link(node.array)),
            Expression::Call(call) => {
                match call {
                    Call::Function(node) => {
                        self.function_call(node);
                        self.operand(|this| this.callee(node.function));
                    }
                    Call::Method(node) => {
                        self.operand(|this| this.link(node.object));
                        self.selector(&node.method);
                    }
                    Call::NullSafeMethod(node) => {
                        self.null_safe(span_of(&node.question_mark_arrow), true);
                        self.operand(|this| this.link(node.object));
                        self.selector(&node.method);
                    }
                    Call::StaticMethod(node) => {
                        self.variable(node.class, Spot::Fixed);
                        self.selector(&node.method);
                    }
                }
                self.arguments(call.get_argument_list());
            }
            _ => self.expression(it),
        }
    }

    /// What is called: a name, a variable that holds a function, or any code in brackets.
    fn callee(&mut self, it: &'t Expression<'t>) {
        match it {
            Expression::Call(_) | Expression::Access(_) | Expression::ArrayAccess(_) => {
                self.link(it);
            }
            // Nothing is written to what is called.
            Expression::Parenthesized(node) => self.expression(node.expression),
            _ => self.variable(it, Spot::Fixed),
        }
    }

    /// Visits what stands inside a variable, and not the variable itself.
    pub(super) fn variable(&mut self, it: &'t Expression<'t>, place: Spot) {
        match it {
            Expression::Variable(node) => self.variable_name(node),
            Expression::ArrayAccess(node) => {
                self.variable(node.array, place);
                self.apart(|this| this.expression(node.index));
            }
            Expression::ArrayAppend(node) => self.variable(node.array, place),
            Expression::Access(access) => match access {
                Access::Property(node) => {
                    self.variable(node.object, place);
                    self.selector(&node.property);
                }
                Access::NullSafeProperty(node) => {
                    self.variable(node.object, place);
                    self.selector(&node.property);
                }
                Access::StaticProperty(node) => {
                    self.variable(node.class, Spot::Fixed);
                    self.variable_name(&node.property);
                }
                Access::ClassConstant(node) => {
                    self.variable(node.class, Spot::Fixed);
                    if let ClassLikeConstantSelector::Expression(name) = &node.constant {
                        self.apart(|this| this.expression(name.expression));
                    }
                }
            },
            // A call can give back what is written to, but not when something is around it.
            Expression::Call(call) if place == Spot::Fixed => {
                match call {
                    Call::Function(node) => self.callee(node.function),
                    // Nothing that is changed in it goes around all of it.
                    Call::Method(_) | Call::NullSafeMethod(_) => return self.whole_chain(it),
                    Call::StaticMethod(node) => {
                        self.variable(node.class, place);
                        self.selector(&node.method);
                    }
                }
                self.arguments(call.get_argument_list());
            }
            // Also when that call stands in brackets.
            Expression::Parenthesized(node)
                if place == Spot::Fixed && matches!(it.unparenthesized(), Expression::Call(_)) =>
            {
                self.variable(node.expression, place);
            }
            // The name of a function as a text.
            Expression::Literal(_) if place == Spot::Fixed => {}
            _ => self.expression(it),
        }
    }

    /// What gets a value, which can be a whole list of variables.
    fn target(&mut self, it: &'t Expression<'t>) {
        let elements = match it {
            Expression::Array(node) => &node.elements,
            Expression::LegacyArray(node) => &node.elements,
            Expression::List(node) => &node.elements,
            Expression::UnaryPrefix(node) if node.operator.is_reference() => {
                return self.target(node.operand);
            }
            _ => return self.variable(it, Spot::Fixed),
        };
        for element in elements.nodes {
            match element {
                ArrayElement::KeyValue(item) => {
                    self.expression(item.key);
                    self.target(item.value);
                }
                ArrayElement::Value(item) => self.target(item.value),
                ArrayElement::Variadic(item) => self.target(item.value),
                ArrayElement::Missing(_) => {}
            }
        }
    }

    fn variable_name(&mut self, it: &'t Variable<'t>) {
        match it {
            Variable::Direct(_) => {}
            Variable::Indirect(node) => self.apart(|this| this.expression(node.expression)),
            Variable::Nested(node) => self.variable_name(node.variable),
        }
    }

    /// The name behind an arrow, which can be worked out.
    fn selector(&mut self, it: &'t ClassLikeMemberSelector<'t>) {
        match it {
            ClassLikeMemberSelector::Variable(node) => self.variable_name(node),
            ClassLikeMemberSelector::Expression(node) => {
                self.apart(|this| this.expression(node.expression));
            }
            ClassLikeMemberSelector::Identifier(_) | ClassLikeMemberSelector::Missing(_) => {}
        }
    }

    fn arguments(&mut self, list: &'t ArgumentList<'t>) {
        for argument in list.arguments.nodes {
            self.apart(|this| this.expression(argument.value()));
        }
    }

    pub(super) fn partial_arguments(&mut self, list: &'t PartialArgumentList<'t>) {
        for argument in list.arguments.nodes {
            let value = match argument {
                PartialArgument::Positional(argument) => argument.value,
                PartialArgument::Named(argument) => argument.value,
                _ => continue,
            };
            self.apart(|this| this.expression(value));
        }
    }

    fn elements(&mut self, elements: &'t TokenSeparatedSequence<'t, ArrayElement<'t>>) {
        for element in elements.nodes {
            match element {
                ArrayElement::KeyValue(item) => {
                    self.apart(|this| this.expression(item.key));
                    self.apart(|this| this.expression(item.value));
                }
                ArrayElement::Value(item) => self.apart(|this| this.expression(item.value)),
                ArrayElement::Variadic(item) => self.apart(|this| this.expression(item.value)),
                ArrayElement::Missing(_) => {}
            }
        }
    }

    /// The code inside a text, where only something that starts with a variable is code. So what
    /// changes the whole of it changes the whole text.
    fn parts(&mut self, text: Span, parts: &'t [StringPart<'t>]) {
        let in_text = Chain {
            whole: text,
            ends: ChainEnd::Text,
        };
        for part in parts {
            match part {
                StringPart::Literal(_) => {}
                StringPart::BracedExpression(part) => {
                    // `${name}` is a name and no code.
                    if !matches!(part.expression, Expression::Variable(_)) {
                        self.chain = Some(in_text);
                        self.link(part.expression);
                        self.chain = None;
                    }
                }
                StringPart::Expression(expr) => self.simple_part(text, expr),
            }
        }
    }

    fn simple_part(&mut self, text: Span, expr: &'t Expression<'t>) {
        let in_text = Chain {
            whole: text,
            ends: ChainEnd::Text,
        };
        match expr {
            Expression::Access(Access::NullSafeProperty(node)) => {
                self.chain = Some(in_text);
                self.null_safe(span_of(&node.question_mark_arrow), false);
                self.chain = None;
            }
            Expression::ArrayAccess(node) => self.index_in_text(text, node.index),
            _ => {}
        }
    }

    fn construct(&mut self, it: &'t Construct<'t>) {
        let value = match it {
            Construct::Isset(node) => {
                for value in node.values.nodes {
                    self.variable(value, Spot::Quiet);
                }
                return;
            }
            Construct::Empty(node) => {
                if let Expression::Binary(_) = node.value.unparenthesized() {
                    self.role = Role::Quiet;
                }
                return self.variable(node.value, Spot::Quiet);
            }
            Construct::Exit(ExitConstruct { arguments, .. })
            | Construct::Die(DieConstruct { arguments, .. }) => {
                if let Some(arguments) = arguments {
                    self.arguments(arguments);
                }
                return;
            }
            Construct::Eval(node) => node.value,
            Construct::Print(node) => node.value,
            Construct::Include(IncludeConstruct { value, .. })
            | Construct::IncludeOnce(IncludeOnceConstruct { value, .. })
            | Construct::Require(RequireConstruct { value, .. })
            | Construct::RequireOnce(RequireOnceConstruct { value, .. }) => {
                // The name of a file.
                if is_text(value) {
                    return;
                }
                value
            }
        };
        self.expression(value);
    }

    fn r#yield(&mut self, range: Span, node: &'t Yield<'t>) {
        if let Some(running) = self.running.last_mut() {
            running.yields.push(range.start);
        }
        match node {
            Yield::Value(node) => {
                if let Some(value) = node.value {
                    self.yielded(value);
                }
            }
            Yield::Pair(node) => {
                self.without_key(range, node);
                self.expression(node.key);
                self.yielded(node.value);
            }
            Yield::From(node) => self.expression(node.iterator),
        }
    }

    fn yielded(&mut self, value: &'t Expression<'t>) {
        if self.running.last().is_some_and(|it| it.by_reference) {
            self.variable(value, Spot::Fixed);
        } else {
            self.expression(value);
        }
    }
}
