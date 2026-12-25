//! The switch of a `?->` that becomes a `->`. It goes around what the arrow is on, so that the
//! end of the chain stays the call that it was. With the switch on, a `null` there does what it
//! does without the question mark, and the arrow itself is not reached with one.

use super::one_line::one_line;
use super::{HAS_LINES, NAMED_TWICE};
use crate::mutant::Span;
use crate::php::parse::span_of;
use mago_syntax::cst::*;

/// What the switch of one arrow needs to know, by where that is in the source.
pub(super) struct NullSafe {
    /// What the arrow is on.
    pub receiver: Span,
    /// Whether that is a variable and nothing else, which can be read twice.
    is_variable: bool,
    /// Without the brackets of a call. Nothing when working it out twice could be noticed.
    name: Option<Span>,
    is_call: bool,
    /// The last `?->` before this one in the same chain: what it is on, and all that is between
    /// it and this one. When that skips the rest of the chain, this arrow is not reached.
    before: Option<(Span, Span)>,
}

impl NullSafe {
    pub(super) fn property(node: &NullSafePropertyAccess<'_>) -> Self {
        let twice = match &node.property {
            ClassLikeMemberSelector::Identifier(_) => true,
            ClassLikeMemberSelector::Variable(name) => matches!(name, Variable::Direct(_)),
            ClassLikeMemberSelector::Expression(name) => {
                name.expression.is_literal() || is_variable(name.expression)
            }
            ClassLikeMemberSelector::Missing(_) => false,
        };
        let name = twice.then(|| span_of(&node.property));
        Self::new(node.object, name, false)
    }

    /// The name of a method can be any code, since the call that uses it a second time is only
    /// reached when the first one is not.
    pub(super) fn method(node: &NullSafeMethodCall<'_>) -> Self {
        Self::new(node.object, Some(span_of(&node.method)), true)
    }

    fn new(object: &Expression<'_>, name: Option<Span>, is_call: bool) -> Self {
        let receiver = span_of(object);
        NullSafe {
            receiver,
            is_variable: is_variable(object),
            name,
            is_call,
            before: last_arrow(object).map(|(on, arrow)| {
                let between = Span {
                    start: arrow.end,
                    end: receiver.end,
                };
                (on, between)
            }),
        }
    }

    /// What the arrow is on when the switch is on. PHP itself makes the error or the warning, so
    /// it is the one of the edit by hand, with a name that was worked out in it.
    pub(super) fn code(&self, source: &str) -> Result<String, &'static str> {
        let line = |span: Span| one_line(&source[span.start..span.end]).ok_or(HAS_LINES);
        let receiver = line(self.receiver)?;
        let name = line(self.name.ok_or(NAMED_TWICE)?)?;
        let on_null = if self.is_variable {
            // One that is not defined gives its warning this way, which `??` keeps quiet.
            receiver.as_str()
        } else {
            "(null)"
        };
        let without = if self.is_call {
            format!("{on_null}->{name}()")
        } else {
            format!("\\ChaosRuntime::missing({on_null}->{name})")
        };
        Ok(match self.before {
            None if self.is_variable => format!("{receiver}??{without}"),
            // Not by itself, since `??` would ask an object whether it has a property.
            None => format!("\\ChaosRuntime::value({receiver})??{without}"),
            // The variable must not keep an object for longer than the chain does.
            Some((on, between)) => format!(
                "($chaosReceiver=({}))===null?null:\
                 [$chaosReceiver->{},$chaosReceiver=null][0]??{without}",
                line(on)?,
                line(between)?
            ),
        })
    }
}

fn is_variable(it: &Expression<'_>) -> bool {
    matches!(it, Expression::Variable(Variable::Direct(_)))
}

/// What the last `?->` of a chain is on, and that arrow. What a chain does not go through, such
/// as brackets or a call of what it gives, does not skip the rest either.
fn last_arrow(mut it: &Expression<'_>) -> Option<(Span, Span)> {
    loop {
        it = match it {
            Expression::Access(Access::NullSafeProperty(node)) => {
                return Some((span_of(node.object), span_of(&node.question_mark_arrow)));
            }
            Expression::Call(Call::NullSafeMethod(node)) => {
                return Some((span_of(node.object), span_of(&node.question_mark_arrow)));
            }
            Expression::Access(Access::Property(node)) => node.object,
            Expression::Access(Access::StaticProperty(node)) => node.class,
            Expression::Access(Access::ClassConstant(node)) => node.class,
            Expression::Call(Call::Method(node)) => node.object,
            Expression::Call(Call::StaticMethod(node)) => node.class,
            Expression::ArrayAccess(node) => node.array,
            _ => return None,
        };
    }
}
