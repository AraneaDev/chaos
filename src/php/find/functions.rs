//! Functions, methods and classes: what the code in them belongs to, and `block`.

use super::returns::{Returns, Running};
use super::*;

/// A function, a method, a closure or a hook of a property.
pub(super) struct Code<'t> {
    pub name: Option<String>,
    pub attributes: &'t [AttributeList<'t>],
    pub parameters: Option<&'t FunctionLikeParameterList<'t>>,
    /// The type of what it gives back.
    pub hint: Option<&'t Hint<'t>>,
    /// Whether it gives back a reference.
    pub by_reference: bool,
    pub body: Body<'t>,
}

pub(super) enum Body<'t> {
    Block(&'t Block<'t>),
    /// `fn () => expression`
    Expression(&'t Expression<'t>),
}

/// The functions that a file declares, or imports from a namespace, in lower case. Such a name
/// without a namespace in front of it is not the function of PHP.
pub(super) fn own_functions(statements: &[Statement<'_>]) -> HashSet<String> {
    let mut names = HashSet::new();
    collect_functions(statements, &mut names);
    names
}

fn collect_functions(statements: &[Statement<'_>], names: &mut HashSet<String>) {
    let lower = |name: &[u8]| String::from_utf8_lossy(name).to_lowercase();
    for statement in statements {
        let imports = match statement {
            Statement::Namespace(node) => {
                collect_functions(node.statements().nodes, names);
                continue;
            }
            // Where else a function is declared: `if (!function_exists(..)) { function .. }`.
            Statement::If(node) => {
                collect_functions(node.body.statements(), names);
                continue;
            }
            Statement::Block(node) => {
                collect_functions(node.statements.nodes, names);
                continue;
            }
            Statement::Function(node) => {
                names.insert(lower(node.name.value));
                continue;
            }
            Statement::Use(node) => &node.items,
            _ => continue,
        };
        let mut import = |item: &UseItem<'_>, namespace: bool| {
            let target = lower(item.name.value());
            let target = target.trim_start_matches('\\');
            let own = (item.alias.as_ref()).map_or_else(
                || lower(item.name.last_segment()),
                |alias| lower(alias.identifier.value),
            );
            // `use function strlen;` is the function of PHP.
            if namespace || target != own {
                names.insert(own);
            }
        };
        match imports {
            UseItems::TypedSequence(uses) if uses.r#type.is_function() => {
                uses.items.iter().for_each(|item| import(item, false));
            }
            UseItems::TypedList(uses) if uses.r#type.is_function() => {
                uses.items.iter().for_each(|item| import(item, true));
            }
            UseItems::MixedList(uses) => (uses.items.iter())
                .filter(|item| item.r#type.as_ref().is_some_and(UseType::is_function))
                .for_each(|item| import(&item.item, true)),
            _ => {}
        }
    }
}

impl<'t> Finder<'t> {
    pub(super) fn members(
        &mut self,
        name: Option<&LocalIdentifier<'_>>,
        members: &'t [ClassLikeMember<'t>],
        is_final: bool,
    ) {
        self.scope.extend(name.map(name_of));
        for member in members {
            match member {
                ClassLikeMember::Method(method) => self.method(method, is_final),
                ClassLikeMember::Property(Property::Hooked(property)) => {
                    self.hooks(&property.hook_list, property.hint.as_ref());
                }
                // Constants, cases and default values are worked out before anything runs.
                ClassLikeMember::Property(Property::Plain(_))
                | ClassLikeMember::Constant(_)
                | ClassLikeMember::EnumCase(_)
                | ClassLikeMember::TraitUse(_) => {}
            }
        }
        if name.is_some() {
            self.scope.pop();
        }
    }

    fn method(&mut self, method: &'t Method<'t>, in_final_class: bool) {
        let MethodBody::Concrete(body) = &method.body else {
            return;
        };
        self.visibility(method, in_final_class);
        self.function(Code {
            name: Some(name_of(&method.name)),
            attributes: method.attribute_lists.nodes,
            parameters: Some(&method.parameter_list),
            hint: method.return_type_hint.as_ref().map(|hint| &hint.hint),
            by_reference: method.ampersand.is_some(),
            body: Body::Block(body),
        });
    }

    /// `public` to `protected` and `protected` to `private`, which nothing can switch.
    fn visibility(&mut self, method: &Method<'t>, in_final_class: bool) {
        let modifiers = method.modifiers.nodes;
        let of = |is: fn(&Modifier<'t>) -> bool| modifiers.iter().find(|m| is(m));
        let protected = of(Modifier::is_protected);
        let stays = if protected.is_some() {
            in_final_class || of(Modifier::is_final).is_some()
        } else {
            of(Modifier::is_private).is_some() || method.name.value.starts_with(b"__")
        };
        // What a parent declares cannot be narrowed.
        let overrides = (method.attribute_lists.iter())
            .flat_map(|list| list.attributes.iter())
            .any(|attribute| attribute.name.last_segment() == b"Override");
        if stays || overrides || !self.wanted(Mutator::Call) {
            return;
        }
        // A method without a word about it is public.
        let word = protected
            .or_else(|| of(Modifier::is_public))
            .map_or_else(|| span_of(&method.function), span_of);
        self.skip(Mutator::Call, word, DECLARATION);
    }

    fn hooks(&mut self, list: &'t PropertyHookList<'t>, hint: Option<&'t Hint<'t>>) {
        for hook in list.hooks.nodes {
            let PropertyHookBody::Concrete(body) = &hook.body else {
                continue;
            };
            let gets = hook.name.value.eq_ignore_ascii_case(b"get");
            // What a short `set` works out goes into the property.
            let typed = gets || matches!(body, PropertyHookConcreteBody::Expression(_));
            let body = match body {
                PropertyHookConcreteBody::Block(body) => Body::Block(body),
                PropertyHookConcreteBody::Expression(body) => Body::Expression(body.expression),
            };
            self.function(Code {
                name: Some(name_of(&hook.name)),
                attributes: hook.attribute_lists.nodes,
                parameters: hook.parameter_list.as_ref(),
                hint: hint.filter(|_| typed),
                by_reference: hook.ampersand.is_some(),
                body,
            });
        }
    }

    pub(super) fn function(&mut self, code: Code<'t>) {
        let attributes = |this: &mut Self, lists: &'t [AttributeList<'t>]| {
            for attribute in lists.iter().flat_map(|list| list.attributes.nodes) {
                if let Some(arguments) = &attribute.argument_list {
                    this.constant(|this| this.partial_arguments(arguments));
                }
            }
        };
        attributes(self, code.attributes);
        for parameter in code
            .parameters
            .iter()
            .flat_map(|list| list.parameters.nodes)
        {
            attributes(self, parameter.attribute_lists.nodes);
            if let Some(default) = &parameter.default_value {
                self.constant(|this| this.expression(default.value));
            }
            if let Some(hooks) = &parameter.hooks {
                self.hooks(hooks, parameter.hint.as_ref());
            }
        }
        let named = code.name.is_some();
        self.scope.extend(code.name);
        self.running
            .push(Running::new(Returns::of(code.hint), code.by_reference));
        // No jump leaves a function.
        let around = std::mem::take(&mut self.around);
        let goes_on = std::mem::take(&mut self.goes_on);
        self.apart(|this| match &code.body {
            Body::Block(body) => this.statements(body.statements.nodes),
            Body::Expression(value) => {
                this.returns(Some(value), None);
                this.given_back(value);
            }
        });
        self.around = around;
        self.goes_on = goes_on;
        if let Some(running) = self.running.pop() {
            let body_end = match &code.body {
                Body::Block(body) => span_of(*body).end,
                Body::Expression(value) => span_of(*value).end,
            };
            if let Body::Block(body) = &code.body {
                self.function_body(body, &running);
            }
            self.at_its_end(running, body_end);
        }
        if named {
            self.scope.pop();
        }
    }

    /// A body goes away where that does not break the promise of its type. With a `yield` in it
    /// the function still gives back a generator, without anything in it.
    fn function_body(&mut self, body: &Block<'_>, running: &Running<'_>) {
        let first = (body.statements.iter()).find(|statement| !statement.is_noop());
        let allowed = !running.yields.is_empty() || running.returns.is_nothing();
        if let Some(first) = first.filter(|_| allowed) {
            let insert_at = span_of(first).start;
            self.emptied(Mutator::Block, body, Place::FunctionBody { insert_at });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Block, Call, Collection, Number};

    #[test]
    fn a_body_is_emptied_where_its_type_allows_nothing() {
        for src in [
            "function f() { a(); }",
            "function f(): void { a(); }",
            "function f(): VOID { a(); }",
            "class A { function __construct() { a(); } }",
            "trait A { private static function f() { a(); } }",
            "enum A { case B; function f() { a(); } }",
            "$x = function () { a(); };",
            "class A { public string $b { set { a(); } } }",
        ] {
            let at = src.find("{ a()").unwrap() + 1;
            assert_eq!(
                made(src, Block),
                [format!("1:{at} {{ a(); }} -> {{}}")],
                "{src}"
            );
        }
        for src in [
            "function f(): int { return a(); }",
            "function f(): ?int { return a(); }",
            "function f(): mixed { return a(); }",
            "function f(): static { return $this; }",
            "function f(): never { a(); }",
            "$x = function (): int { return a(); };",
            "class A { public string $b { get { return a(); } } }",
            "function f() {}",
            "function f() { /* a */ ; }",
            "$x = fn () => a();",
            "abstract class A { abstract function f(); }",
            "interface A { function f(); }",
        ] {
            assert!(made(src, Block).is_empty(), "{src}");
        }
    }

    #[test]
    fn a_generator_can_give_nothing() {
        for hint in ["", ": iterable", ": \\Generator"] {
            assert_eq!(
                made(&format!("function f(){hint} {{ yield 1; }}"), Block).len(),
                1
            );
        }
        // This one is not the generator.
        let src = "function f(): iterable { return (function () { yield 1; })(); }";
        assert_eq!(made(src, Block), ["1:46 { yield 1; } -> {}"]);
    }

    #[test]
    fn a_long_body_is_shown_by_its_first_line() {
        let src = "function f() {\n  // b\n  if ($a) {\n    b();\n  }\n  c();\n}";
        assert_eq!(made(src, Block), ["1:14 { if ($a) { ... } -> {}"]);
        let mutant = one(src, "1:14 { if ($a) { ... } -> {}");
        let insert_at = 6 + src.find("if").unwrap();
        assert_eq!(mutant.place, Place::FunctionBody { insert_at });
    }

    #[test]
    fn a_mutant_names_its_function() {
        let src = "namespace N; class A { function b() { $c = function () { return 1; }; } }";
        assert_eq!(one(src, "1:65 1 -> 1 + 1").function, "A.b");
        assert_eq!(one("$a = 1;", "1:6 1 -> 1 + 1").function, "<module>");
        let src = "function f() { return new class { function g() { return 1; } }; }";
        assert_eq!(one(src, "1:57 1 -> 1 + 1").function, "f.g");
        let src = "class A { public int $b { get => 1; } }";
        assert_eq!(one(src, "1:34 1 -> 1 + 1").function, "A.get");
    }

    #[test]
    fn what_php_reads_first_is_never_changed() {
        for src in [
            "const A = 1 + 2;",
            "class A { const B = 1; public int $c = 2; public $d = [3], $e; }",
            "enum A: int { case B = 1; const C = 2; }",
            "#[A(1)] class B { #[C(2)] public $d; }",
            "interface A { const B = 1; function c($d = 2); }",
            "abstract class A { abstract function b($c = 2); }",
            "declare(ticks=1);",
            "/** @var int $a 1 */",
        ] {
            let found = found_in(&format!("<?php\n{src}"), &FindOptions::default());
            assert_eq!((found.mutants, found.skipped), (vec![], vec![]), "{src}");
        }
        let two = |a: (u32, &str, Mutator), b: (u32, &str, Mutator)| {
            [a, b].map(|(line, text, mutator)| (line, text.to_string(), mutator, CONSTANT))
        };
        for (src, noted) in [
            (
                "function f($a = 1, $b = [2]) {}",
                [(1, "1", Number), (1, "[2]", Collection)],
            ),
            (
                "function f() {\nstatic $a = 1,\n$b = [2]; }",
                [(2, "1", Number), (3, "[2]", Collection)],
            ),
            (
                "#[A(1)] function f(#[B([2])] $c) {}",
                [(1, "1", Number), (1, "[2]", Collection)],
            ),
        ] {
            let found = skipped(src);
            assert_eq!(found[..2], two(noted[0], noted[1]), "{src}");
            assert_eq!(found.len(), 3, "the 2 as well: {src}");
            assert!(made(src, Number).is_empty(), "{src}");
        }
        // A function in there that is off is not noted.
        let options = FindOptions {
            off: vec![Number],
            ..FindOptions::default()
        };
        assert!(
            found_in("<?php function f($a = 1) {}", &options)
                .skipped
                .is_empty()
        );
    }

    #[test]
    fn a_narrower_visibility_is_counted_but_not_made() {
        let src = "class A {\npublic function a() {}\nprotected static function b() {}\nfunction c() {}\n}";
        let noted = |line, word: &str| (line, word.to_string(), Call, DECLARATION);
        assert_eq!(
            skipped(src),
            [
                noted(2, "public"),
                noted(3, "protected"),
                noted(4, "function")
            ]
        );
        for src in [
            "class A { private function a() {} }",
            "class A { public function __construct() {} }",
            "class A { final protected function a() {} }",
            "final class A { protected function a() {} }",
            "class A { #[\\Override] public function a() {} }",
            "interface A { public function a(); }",
            "abstract class A { abstract protected function a(); }",
        ] {
            assert!(skipped(src).is_empty(), "{src}");
        }
    }
}
