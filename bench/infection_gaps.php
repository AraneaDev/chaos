<?php

// The part of infection_gaps.py that needs Infection itself and the parser it brings.
//
//     php infection_gaps.php VENDOR
//
// VENDOR is a `vendor` folder of Composer that has Infection. Reads one line of JSON for each
// file, `{ path, listing }` with what `chaos audit --list --json` says about it, or null when
// Chaos cannot read it, and writes one line back: `{ gaps, counts, mutators }` or `{ error }`.
//
// What Infection changes comes out of its own generator, with its default mutators and without
// a run of the tests. Such a change is put into the tree of the file. A change of Chaos is
// typed into its text, which is parsed again. Both are compared as trees, without places,
// brackets and comments. Only the method or function that has the change in it is compared,
// since the rest is the same.

declare(strict_types=1);

use Infection\FileSystem\FileStore;
use Infection\FileSystem\FileSystem;
use Infection\Mutation\FileMutationGenerator;
use Infection\Mutation\Mutation;
use Infection\Mutator\MutatorFactory;
use Infection\Mutator\MutatorResolver;
use Infection\PhpParser\FileParser;
use Infection\PhpParser\NodeTraverserFactory;
use Infection\Source\MatcherLine\NullSourceLineMatcher;
use Infection\TestFramework\Tracing\Trace\EmptyTrace;
use Infection\TestFramework\Tracing\Trace\LineRangeCalculator;
use Infection\TestFramework\Tracing\Trace\Trace;
use Infection\TestFramework\Tracing\Tracer;
use PhpParser\Error;
use PhpParser\NodeTraverser;
use PhpParser\NodeVisitor\CloningVisitor;
use PhpParser\NodeVisitorAbstract;
use PhpParser\Node;
use PhpParser\Node\Expr;
use PhpParser\Node\Expr\BinaryOp;
use PhpParser\Node\Scalar;
use PhpParser\Node\Stmt;
use PhpParser\Parser;
use PhpParser\ParserFactory;
use PhpParser\PrettyPrinter\Standard;

require $argv[1] . '/autoload.php';

// As in src/php/instrument.rs and src/php/find.rs, which a test compares. The first is a fault
// of Chaos, no exception.
const BREAKS_FILE = 'the file cannot be read with it';
const DECLARATION = 'a declaration cannot hold a switch';

// --- The same program ----------------------------------------------------------------------

/** Writes a tree as text, the same for two programs only when no program can tell them apart. */
final class Canonical
{
    private const NOTHING = '';
    private const LOGIC = [
        BinaryOp\BooleanAnd::class => '&&', BinaryOp\LogicalAnd::class => '&&',
        BinaryOp\BooleanOr::class => '||', BinaryOp\LogicalOr::class => '||',
    ];
    /** Exact opposites, whatever the values are. `<` and `>=` are not: both are false for NAN. */
    private const OPPOSITE = [
        BinaryOp\Identical::class => BinaryOp\NotIdentical::class,
        BinaryOp\NotIdentical::class => BinaryOp\Identical::class,
        BinaryOp\Equal::class => BinaryOp\NotEqual::class,
        BinaryOp\NotEqual::class => BinaryOp\Equal::class,
    ];

    /** @param array<Node> $nodes */
    public static function statements(array $nodes): string
    {
        $found = [];
        foreach ($nodes as $node) {
            $found[] = self::statement($node);
        }

        return implode(';', array_filter($found, static fn (string $each): bool => $each !== self::NOTHING));
    }

    public static function of(Node $node): string
    {
        return $node instanceof Stmt ? self::statement($node) : self::expression($node);
    }

    private static function statement(Node $node): string
    {
        return match (true) {
            $node instanceof Stmt\Nop => self::NOTHING,
            $node instanceof Stmt\Block => self::statements($node->stmts),
            // What is left of `throw $e;`.
            $node instanceof Stmt\Expression && $node->expr instanceof Expr\Variable => self::NOTHING,
            $node instanceof Stmt\Return_ => self::given($node->expr),
            $node instanceof Stmt\If_ => self::tested($node),
            $node instanceof Stmt\While_ => 'while(' . self::truth($node->cond) . '){' . self::statements($node->stmts) . '}',
            $node instanceof Stmt\Do_ => 'do{' . self::statements($node->stmts) . '}(' . self::truth($node->cond) . ')',
            $node instanceof Stmt\For_ => self::counted($node),
            $node instanceof Stmt\Switch_ => self::cases($node),
            $node instanceof Stmt\TryCatch => self::tried($node),
            $node instanceof Stmt\ClassMethod, $node instanceof Stmt\Function_ => self::ended($node),
            default => self::parts($node),
        };
    }

    /** `return;` gives null too. Chaos keeps what a call does with `return [f(), null][1];`. */
    private static function given(?Expr $value): string
    {
        if ($value === null || self::isConstant($value, 'null')) {
            return 'return';
        }
        if ($value instanceof Expr\ArrayDimFetch && $value->var instanceof Expr\Array_ && $value->dim instanceof Scalar\Int_) {
            $items = $value->var->items;
            if (count($items) === 2 && $value->dim->value === 1 && self::isConstant($items[1]->value, 'null')) {
                return self::statement(new Stmt\Expression($items[0]->value)) . ';return';
            }
        }

        return 'return(' . self::expression($value) . ')';
    }

    private static function tested(Stmt\If_ $node): string
    {
        $text = 'if(' . self::truth($node->cond) . '){' . self::statements($node->stmts) . '}';
        foreach ($node->elseifs as $each) {
            $text .= 'elseif(' . self::truth($each->cond) . '){' . self::statements($each->stmts) . '}';
        }
        $else = $node->else === null ? self::NOTHING : self::statements($node->else->stmts);

        return $else === self::NOTHING ? $text : $text . "else{{$else}}";
    }

    private static function counted(Stmt\For_ $node): string
    {
        $tests = $node->cond;
        $last = array_pop($tests);
        $tests = array_map(self::expression(...), $tests);
        $tests[] = $last === null ? '' : self::truth($last);

        return 'for(' . self::list($node->init) . ';' . implode(',', $tests) . ';' . self::list($node->loop) . '){'
            . self::statements($node->stmts) . '}';
    }

    /** Labels without code between them are one group. Chaos writes `!subject` for one that is
     * never chosen. */
    private static function cases(Stmt\Switch_ $node): string
    {
        $groups = [];
        $labels = [];
        $never = '!' . self::truth($node->cond);
        foreach ($node->cases as $case) {
            $label = $case->cond === null ? 'default' : self::expression($case->cond);
            if ($label !== $never) {
                $labels[] = $label;
            }
            $code = self::statements($case->stmts);
            if ($code !== self::NOTHING) {
                $groups[] = implode(',', $labels) . "=>{{$code}}";
                $labels = [];
            }
        }
        if ($labels !== []) {
            $groups[] = implode(',', $labels) . '=>{}';
        }

        return 'switch(' . self::expression($node->cond) . '){' . implode(';', $groups) . '}';
    }

    /** A last `catch` that starts by throwing what it caught catches nothing. */
    private static function tried(Stmt\TryCatch $node): string
    {
        $catches = $node->catches;
        while ($catches !== [] && self::throwsAgain(end($catches))) {
            array_pop($catches);
        }
        $finally = $node->finally === null ? self::NOTHING : self::statements($node->finally->stmts);
        $code = self::statements($node->stmts);
        if ($catches === [] && $finally === self::NOTHING) {
            return $code;
        }
        foreach ($catches as $catch) {
            $types = array_map(self::expression(...), $catch->types);
            $name = $catch->var === null ? '' : self::expression($catch->var);
            $code .= self::throwsAgain($catch)
                ? '}catch(' . implode('|', $types) . '){again'
                : '}catch(' . implode('|', $types) . " {$name}){" . self::statements($catch->stmts);
        }

        return "try{{$code}}finally{{$finally}}";
    }

    public static function throwsAgain(Stmt\Catch_ $catch): bool
    {
        $first = $catch->stmts[0] ?? null;

        return $catch->var !== null && $first instanceof Stmt\Expression && $first->expr instanceof Expr\Throw_
            && self::expression($first->expr->expr) === self::expression($catch->var);
    }

    /** Coming to its end gives null, as a last `return` does. With a declared type of its own a
     * function cannot do that, and then Infection leaves its last `return` alone. */
    private static function ended(Stmt\ClassMethod|Stmt\Function_ $node): string
    {
        if ($node->stmts === null) {
            return self::parts($node);
        }
        $copy = clone $node;
        $copy->stmts = [];

        return self::parts($copy) . '{' . self::statements(self::withoutLast($node->stmts)) . '}';
    }

    /**
     * @param array<Node> $nodes
     *
     * @return array<Node>
     */
    private static function withoutLast(array $nodes): array
    {
        $nodes = array_values($nodes);
        while ($nodes !== []) {
            $last = array_pop($nodes);
            if ($last instanceof Stmt\Nop) {
                continue;
            }
            if ($last instanceof Stmt\Block) {
                array_push($nodes, ...$last->stmts);
                continue;
            }
            if ($last instanceof Stmt\Return_) {
                $given = self::given($last->expr);
                if ($given === 'return') {
                    continue;
                }
                if (str_ends_with($given, ';return')) {
                    /** @var Expr\ArrayDimFetch $value */
                    $value = $last->expr;
                    /** @var Expr\Array_ $both */
                    $both = $value->var;
                    $last = new Stmt\Expression($both->items[0]->value);
                }
            }
            if ($last instanceof Stmt\If_) {
                $last = clone $last;
                $last->stmts = self::withoutLast($last->stmts);
                foreach ($last->elseifs as $at => $each) {
                    $last->elseifs[$at] = new Stmt\ElseIf_($each->cond, self::withoutLast($each->stmts));
                }
                if ($last->else !== null) {
                    $last->else = new Stmt\Else_(self::withoutLast($last->else->stmts));
                }
            }
            if ($last instanceof Stmt\TryCatch) {
                $last = clone $last;
                $last->stmts = self::withoutLast($last->stmts);
                foreach ($last->catches as $at => $each) {
                    $last->catches[$at] = new Stmt\Catch_($each->types, $each->var, self::withoutLast($each->stmts));
                }
            }
            if ($last instanceof Stmt\Switch_ && $last->cases !== []) {
                $last = clone $last;
                $case = array_pop($last->cases);
                $last->cases[] = new Stmt\Case_($case->cond, self::withoutLast($case->stmts));
            }
            $nodes[] = $last;
            break;
        }

        return $nodes;
    }

    /** What only its truth counts of. */
    private static function truth(Expr $node): string
    {
        if ($node instanceof Expr\BooleanNot && $node->expr instanceof Expr\BooleanNot) {
            return self::truth($node->expr->expr);
        }

        return $node instanceof Expr\Cast\Bool_ ? self::truth($node->expr) : self::expression($node);
    }

    private static function expression(Node $node): string
    {
        if ($logic = self::LOGIC[$node::class] ?? null) {
            return "{$logic}(" . implode(',', array_map(self::truth(...), self::sides($node, $logic))) . ')';
        }

        return match (true) {
            $node instanceof BinaryOp\LogicalXor => 'xor(' . self::truth($node->left) . ',' . self::truth($node->right) . ')',
            $node instanceof Expr\BooleanNot => self::negated($node),
            $node instanceof Expr\Cast\Bool_ => 'bool(' . self::truth($node->expr) . ')',
            // `null` is never chosen. Reading what is not there still gives its warning.
            $node instanceof BinaryOp\Coalesce && self::isConstant($node->left, 'null') => self::expression($node->right),
            $node instanceof Expr\Ternary => self::chosen($node),
            $node instanceof Expr\Match_ => self::matched($node),
            $node instanceof Expr\UnaryMinus, $node instanceof Expr\UnaryPlus, $node instanceof BinaryOp\Plus, $node instanceof BinaryOp\Minus => self::number($node),
            $node instanceof Expr\Closure => self::parts(self::closed($node)),
            $node instanceof Expr\FuncCall && $node->name instanceof Node\Name => 'call(' . self::global($node->name) . ',' . self::list($node->args) . ')',
            $node instanceof Expr\ConstFetch => 'constant(' . self::global($node->name) . ')',
            $node instanceof Scalar\Int_ => "int({$node->value})",
            $node instanceof Scalar\Float_ => 'float(' . var_export($node->value, true) . ')',
            $node instanceof Scalar\String_ => 'text(' . json_encode(bin2hex($node->value)) . ')',
            $node instanceof Node\Identifier => $node->name,
            $node instanceof Node\Name => ($node instanceof Node\Name\FullyQualified ? '\\' : '') . $node->toString(),
            default => self::parts($node),
        };
    }

    /** `a && (b && c)` and `(a && b) && c` ask the same in the same order.
     *
     * @return list<Expr> */
    private static function sides(Node $node, string $logic): array
    {
        if ((self::LOGIC[$node::class] ?? null) !== $logic) {
            return [$node];
        }

        return [...self::sides($node->left, $logic), ...self::sides($node->right, $logic)];
    }

    private static function negated(Expr\BooleanNot $node): string
    {
        $inner = $node->expr;
        if ($opposite = self::OPPOSITE[$inner::class] ?? null) {
            return self::expression(new $opposite($inner->left, $inner->right));
        }
        if ($inner instanceof Expr\BooleanNot) {
            return 'bool(' . self::truth($inner->expr) . ')';
        }
        if (self::isConstant($inner, 'true') || self::isConstant($inner, 'false')) {
            return self::isConstant($inner, 'true') ? 'constant(false)' : 'constant(true)';
        }

        return '!' . self::truth($inner);
    }

    /** Infection asks whether an array has several items before it takes the first. */
    private static function chosen(Expr\Ternary $node): string
    {
        if ($node->if === null) {
            return 'or-else(' . self::expression($node->cond) . ',' . self::expression($node->else) . ')';
        }
        // `!a ? b : c` is `a ? c : b`.
        [$test, $if, $else] = [$node->cond, $node->if, $node->else];
        while ($positive = match (true) {
            $test instanceof Expr\BooleanNot => $test->expr,
            $test instanceof BinaryOp\NotIdentical => new BinaryOp\Identical($test->left, $test->right),
            $test instanceof BinaryOp\NotEqual => new BinaryOp\Equal($test->left, $test->right),
            default => null,
        }) {
            [$test, $if, $else] = [$positive, $else, $if];
        }
        $else = self::expression($else);
        $if = self::expression($if);
        if (self::expression($test) === "Expr_BinaryOp_Greater(call(count,Arg({$else})),int(1))"
            && $if === "call(array_slice,Arg({$else}),Arg(int(0)),Arg(int(1)),Arg(constant(true)))") {
            return $if;
        }

        return 'choose(' . self::truth($test) . ",{$if},{$else})";
    }

    /** Chaos writes `\NAN`, which equals nothing, for a condition that is never chosen, or `false`
     * where only `true` is, and a `default` that throws what PHP throws without one. */
    private static function matched(Expr\Match_ $node): string
    {
        $arms = [];
        $never = self::isConstant($node->cond, 'true') ? 'constant(false)' : 'constant(nan)';
        foreach ($node->arms as $arm) {
            $body = self::expression($arm->body);
            if ($arm->conds === null) {
                if ($body !== 'Expr_Throw(Expr_New(\\UnhandledMatchError,))') {
                    $arms[] = "default=>{$body}";
                }
                continue;
            }
            $conditions = array_map(self::expression(...), $arm->conds);
            $conditions = array_filter($conditions, static fn (string $each): bool => $each !== $never);
            if ($conditions !== []) {
                $arms[] = implode(',', $conditions) . "=>{$body}";
            }
        }

        return 'match(' . self::expression($node->cond) . '){' . implode(';', $arms) . '}';
    }

    /** Chaos writes `2 + 1` for one more than 2, and the parser reads -2 as a sign and a number. */
    private static function number(Expr $node): string
    {
        $value = self::value($node);

        return $value === null ? self::parts($node) : self::expression(is_int($value) ? new Scalar\Int_($value) : new Scalar\Float_($value));
    }

    private static function value(Expr $node): int|float|null
    {
        if ($node instanceof Scalar\Int_ || $node instanceof Scalar\Float_) {
            return $node->value;
        }
        if ($node instanceof Expr\UnaryMinus) {
            $value = self::value($node->expr);

            return $value === null ? null : -$value;
        }
        if ($node instanceof Expr\UnaryPlus) {
            return self::value($node->expr);
        }
        if (!$node instanceof BinaryOp\Plus && !$node instanceof BinaryOp\Minus) {
            return null;
        }
        $left = self::value($node->left);
        $right = $left === null ? null : self::value($node->right);
        if ($right === null) {
            return null;
        }

        return $node instanceof BinaryOp\Plus ? $left + $right : $left - $right;
    }

    private static function closed(Expr\Closure $node): Expr\Closure
    {
        $copy = clone $node;
        $copy->stmts = self::withoutLast($node->stmts);

        return $copy;
    }

    /** Neither tool changes a function that the file gives a name of PHP itself. */
    private static function global(Node\Name $name): string
    {
        return strtolower(ltrim($name->toString(), '\\'));
    }

    private static function isConstant(Node $node, string $name): bool
    {
        return $node instanceof Expr\ConstFetch && self::global($node->name) === $name;
    }

    /** @param array<Node|null> $nodes */
    private static function list(array $nodes): string
    {
        return implode(',', array_map(static fn (?Node $each): string => $each === null ? '' : self::of($each), $nodes));
    }

    private static function parts(Node $node): string
    {
        $parts = [];
        foreach ($node->getSubNodeNames() as $name) {
            $value = $node->$name;
            // Those that say nothing, so that a tree that is made is like one that is read.
            if ($value === null || $value === false || $value === 0) {
                continue;
            }
            $parts[] = match (true) {
                $value instanceof Node => self::of($value),
                $name === 'stmts' => '{' . self::statements($value) . '}',
                is_array($value) => self::list($value),
                default => json_encode($value, JSON_THROW_ON_ERROR | JSON_INVALID_UTF8_SUBSTITUTE),
            };
        }

        return $node->getType() . '(' . implode(',', $parts) . ')';
    }
}

// --- The file ------------------------------------------------------------------------------

/** The method or function that has a change in it, or the whole file. */
final class Part
{
    /** @var array<string, array<string, mixed>> What Chaos makes, by the program it gives. */
    public array $made = [];
    /** @var array<string, string> What it leaves out, with the reason. */
    public array $leftOut = [];

    /** @var array<string, true> */
    public array $covered = [];
    public readonly string $unchanged;

    /** @param list<Node> $nodes */
    public function __construct(
        public array $nodes,
        public readonly int $start,
        public readonly int $end,
    ) {
        $this->unchanged = $this->program();
    }

    public function program(): string
    {
        return hash('xxh128', Canonical::statements($this->nodes));
    }
}

final class File
{
    private readonly Parser $parser;
    /** @var list<Part> */
    private array $parts = [];
    private readonly Part $whole;
    /** @var array<string, array{Node, ?Node, string, ?int}> Each node with its parent and its place in there. */
    private array $places = [];
    /** @var array<string, true> The places of expressions. */
    private array $expressions = [];

    /** @param array<Node> $tree */
    public function __construct(public readonly string $source, array $tree)
    {
        $this->parser = (new ParserFactory())->createForNewestSupportedVersion();
        $this->whole = new Part(array_values($tree), 0, strlen($source));
        foreach ($this->whole->nodes as $at => $node) {
            $this->read($node, null, 'nodes', $at, false);
        }
    }

    private function read(Node $node, ?Node $parent, string $key, ?int $at, bool $inPart): void
    {
        $this->places[self::id($node::class, $node->getAttributes())] ??= [$node, $parent, $key, $at];
        $start = $node->getStartFilePos();
        $end = $node->getEndFilePos() + 1;
        if ($node instanceof Expr) {
            $this->expressions["{$start}:{$end}"] = true;
        }
        if (!$inPart && ($node instanceof Stmt\ClassMethod || $node instanceof Stmt\Function_)) {
            $this->parts[] = new Part([$node], $start, $end);
            $inPart = true;
        }
        foreach ($node->getSubNodeNames() as $name) {
            $value = $node->$name;
            if ($value instanceof Node) {
                $this->read($value, $node, $name, null, $inPart);
            } elseif (is_array($value)) {
                foreach ($value as $index => $each) {
                    if ($each instanceof Node) {
                        $this->read($each, $node, $name, $index, $inPart);
                    }
                }
            }
        }
    }

    /** @param array<string, mixed> $attributes */
    private static function id(string $class, array $attributes): string
    {
        return "{$class}:{$attributes['startTokenPos']}:{$attributes['endTokenPos']}";
    }

    public function partAt(int $start, int $end): Part
    {
        foreach ($this->parts as $part) {
            if ($part->start <= $start && $end <= $part->end) {
                return $part;
            }
        }

        return $this->whole;
    }

    /** The node that Infection changes. */
    public function changed(Mutation $mutation): Node
    {
        $place = $this->places[self::id($mutation->getMutatedNodeClass(), $mutation->getAttributes())] ?? null;
        if ($place === null) {
            throw new RuntimeException("no {$mutation->getMutatedNodeClass()} on line {$mutation->getOriginalStartingLine()}");
        }

        return $place[0];
    }

    public function around(Node $node): Node
    {
        return $this->places[self::id($node::class, $node->getAttributes())][1] ?? $node;
    }

    /**
     * The program with something else in the place of a node.
     *
     * @param Node|array<Node>|null $replacement
     */
    public function replaced(Part $part, Node $node, Node|array|null $replacement): string
    {
        $new = statements_of($replacement);
        if ($part->nodes === [$node]) {
            return hash('xxh128', Canonical::statements($new));
        }
        [, $parent, $key, $at] = $this->places[self::id($node::class, $node->getAttributes())];
        $holder = $parent ?? $part;
        $before = $holder->$key;
        if ($at !== null) {
            $holder->$key = [...array_slice($before, 0, $at), ...$new, ...array_slice($before, $at + 1)];
        } elseif (is_array($replacement)) {
            throw new RuntimeException("several nodes for one on line {$node->getStartLine()}");
        } else {
            $holder->$key = $replacement;
        }
        try {
            return $part->program();
        } finally {
            $holder->$key = $before;
        }
    }

    /**
     * The program with a change of Chaos typed in, with brackets where docs/languages/php.md says, or null
     * when it is none.
     *
     * @param array<string, mixed> $change
     */
    public function typed(Part $part, array $change): ?string
    {
        ['start' => $start, 'end' => $end, 'written' => $written] = $change;
        $before = substr($this->source, $part->start, $start - $part->start);
        $after = substr($this->source, $end, $part->end - $end);
        if ($change['mutator'] === 'exception' && preg_match('/^(throw|if) ?\(?(\$\w+)/', $written, $found)) {
            // First in the block, with a name for what is caught when it has none.
            $head = $change['original'];
            if (!str_contains($head, '$')) {
                $head = preg_replace('/\s*\)$/', " {$found[2]})", $head);
            }
            $written = preg_match('/^throw/', $written) ? $head . '{' . $written : $change['replacement'];
            $after = preg_match('/^throw/', $change['written']) ? preg_replace('/\{/', '', $after, 1) : $after;
        } elseif ($change['mutator'] === 'branch' && str_starts_with($change['original'], 'finally') && $written[0] === '{') {
            // Without a `catch` the `try` cannot stand there by itself.
            $written = 'finally{}' . $written;
        } elseif (isset($this->expressions["{$start}:{$end}"])) {
            $written = "({$written})";
        }
        $text = $before . $written . $after;
        if ($part !== $this->whole) {
            $isMethod = $part->nodes[0] instanceof Stmt\ClassMethod;
            $text = $isMethod ? "<?php class A{{$text}}" : "<?php {$text}";
        }
        try {
            $tree = $this->parser->parse($text) ?? [];
        } catch (Error) {
            return null;
        }
        if ($part !== $this->whole && $tree[0] instanceof Stmt\Class_) {
            $tree = $tree[0]->stmts;
        }

        return hash('xxh128', Canonical::statements($tree));
    }
}

// --- The changes ---------------------------------------------------------------------------

/**
 * What Infection puts in a place, as a list. It can leave the place empty.
 *
 * @param Node|array<Node>|null $replacement
 *
 * @return list<Node>
 */
function statements_of(Node|array|null $replacement): array
{
    return is_array($replacement) ? array_values($replacement) : array_filter([$replacement]);
}

/** Infection asks PHP about each trait, interface and enum, and about the class that another one
 * extends. When Composer does not know them, the file itself is loaded, and what it needs comes
 * from the files of that name beside it. */
function load_classes(string $path): void
{
    try {
        $tree = (new ParserFactory())->createForHostVersion()->parse(file_get_contents($path)) ?? [];
    } catch (Error) {
        return;
    }
    $statements = [];
    foreach ($tree as $node) {
        $space = $node instanceof Stmt\Namespace_ ? (string) $node->name?->toString() : '';
        foreach ($node instanceof Stmt\Namespace_ ? $node->stmts : [$node] as $each) {
            $statements[] = [$space, $each];
        }
    }
    $missing = false;
    foreach ($statements as [$space, $node]) {
        if ($node instanceof Stmt\ClassLike) {
            $name = ltrim("{$space}\\{$node->name}", '\\');
            $isAsked = !$node instanceof Stmt\Class_ || $node->extends !== null;
            $missing = $missing || ($isAsked && !class_exists($name) && !interface_exists($name) && !trait_exists($name));
        } elseif (!$node instanceof Stmt\Use_ && !$node instanceof Stmt\GroupUse && !$node instanceof Stmt\Declare_
            && !$node instanceof Stmt\Nop && !$node instanceof Stmt\Function_ && !$node instanceof Stmt\Const_) {
            // It would run.
            return;
        }
    }
    if (!$missing) {
        return;
    }
    $beside = static function (string $class) use ($path): void {
        $file = dirname($path) . '/' . basename(str_replace('\\', '/', $class)) . '.php';
        if (is_file($file)) {
            require_once $file;
        }
    };
    spl_autoload_register($beside);
    try {
        require_once $path;
    } finally {
        spl_autoload_unregister($beside);
    }
}

/** Every mutant of Infection, also where no test comes: nothing knows here which lines the tests reach.
 *
 * @return list<Mutation> */
function infection_changes(string $path): array
{
    $files = new FileStore(new FileSystem());
    $nowhere = new class implements Tracer {
        public function trace(SplFileInfo $fileInfo): Trace
        {
            return new EmptyTrace($fileInfo);
        }
    };
    $generator = new FileMutationGenerator(
        new FileParser((new ParserFactory())->createForHostVersion(), $files),
        new NodeTraverserFactory(new NullSourceLineMatcher(), new LineRangeCalculator(), false),
        $nowhere,
        $files,
    );
    $mutators = (new MutatorFactory())->create((new MutatorResolver())->resolve(['@default' => true]), false);

    // A comment that keeps Infection from some code is taken out of a copy, with its length kept.
    $source = file_get_contents($path);
    if (!str_contains($source, IGNORE)) {
        return iterator_to_array($generator->generate(new SplFileInfo($path), false, $mutators), false);
    }
    $copy = tempnam(sys_get_temp_dir(), 'gaps');
    try {
        file_put_contents($copy, str_replace(IGNORE, strtr(IGNORE, '-', '_'), $source));

        return iterator_to_array($generator->generate(new SplFileInfo($copy), false, $mutators), false);
    } finally {
        unlink($copy);
    }
}

/** Whether PHP itself takes the program. The parser says nothing of what only the compiler refuses. */
function compiles(File $file, Node $node, Node|array|null $replacement): bool
{
    static $printer = new Standard();
    $start = $node->getStartFilePos();
    $end = $node->getEndFilePos() + 1;
    $code = $printer->prettyPrint(statements_of($replacement));
    $code = $node instanceof Expr ? '(' . rtrim($code, ';') . ')' : $code;
    $text = substr($file->source, 0, $start) . $code . substr($file->source, $end);
    $pipes = [['pipe', 'r'], ['file', '/dev/null', 'w'], ['file', '/dev/null', 'w']];
    $process = proc_open([PHP_BINARY, '-n', '-l'], $pipes, $open);
    fwrite($open[0], $text);
    fclose($open[0]);

    return proc_close($process) === 0;
}

// --- What Chaos does otherwise on purpose --------------------------------------------------

const IGNORE = '@infection-ignore-all';
const EFFECTS = [
    Expr\Assign::class, Expr\AssignRef::class, Expr\AssignOp::class, Expr\PreInc::class, Expr\PreDec::class,
    Expr\PostInc::class, Expr\PostDec::class, Expr\Include_::class, Expr\Eval_::class, Expr\Exit_::class,
    Expr\Yield_::class, Expr\YieldFrom::class, Expr\Throw_::class, Expr\New_::class, Expr\Print_::class,
    Expr\ShellExec::class, Expr\MethodCall::class, Expr\NullsafeMethodCall::class, Expr\StaticCall::class,
    Expr\FuncCall::class,
];
/** Whether working this out can do more than give a value. Then a change that no longer does it
 * can be noticed where another change of the same place is not. */
function has_effect(Node $node): bool
{
    foreach (EFFECTS as $class) {
        if ($node instanceof $class) {
            return true;
        }
    }
    foreach ($node->getSubNodeNames() as $name) {
        foreach (is_array($node->$name) ? $node->$name : [$node->$name] as $each) {
            if ($each instanceof Node && has_effect($each)) {
                return true;
            }
        }
    }

    return false;
}

function constant_node(string $name): Expr\ConstFetch
{
    return new Expr\ConstFetch(new Node\Name($name));
}

/** Whether Chaos gives this test always the same outcome, and still does all that it does. */
function is_made_always(File $file, Part $part, Expr $test, string $outcome): bool
{
    $value = constant_node($outcome);
    $after = new Expr\ArrayDimFetch(new Expr\Array_([new Node\ArrayItem($test), new Node\ArrayItem($value)]), new Scalar\Int_(1));

    return isset($part->made[$file->replaced($part, $test, $after)])
        || (!has_effect($test) && isset($part->made[$file->replaced($part, $test, $value)]));
}

/** Whether a side of `??` always has a value. */
function is_never_null(Expr $node): bool
{
    return ($node instanceof Scalar && !$node instanceof Scalar\MagicConst) || $node instanceof Expr\Array_
        || $node instanceof Expr\Cast || $node instanceof Expr\New_ || $node instanceof Expr\Closure
        || $node instanceof Expr\ArrowFunction || $node instanceof BinaryOp\Concat || $node instanceof Expr\Throw_
        || ($node instanceof BinaryOp\Coalesce && is_never_null($node->right))
        || ($node instanceof Expr\UnaryMinus && is_never_null($node->expr))
        || ($node instanceof Expr\ConstFetch && in_array($node->name->toLowerString(), ['true', 'false'], true));
}

function is_constant(Expr $node): bool
{
    return ($node instanceof Expr\ConstFetch && $node->name->toLowerString() !== 'null')
        || ($node instanceof Expr\ClassConstFetch && $node->name instanceof Node\Identifier && !has_effect($node->class));
}

function is_row(Node $node): bool
{
    return $node instanceof BinaryOp\BooleanAnd || $node instanceof BinaryOp\BooleanOr
        || $node instanceof BinaryOp\LogicalAnd || $node instanceof BinaryOp\LogicalOr;
}

/** Whether this is a statement, or the last side of a row that is one. */
function is_outcome_unused(File $file, Node $node): bool
{
    $around = $file->around($node);
    while (is_row($around) && $around->right === $node) {
        [$node, $around] = [$around, $file->around($around)];
    }

    return $around instanceof Stmt\Expression;
}

/** A row after a negation, with its last side as it was before and no `!` around the whole. In a
 * statement neither of them shows. */
function with_last_side_of(Expr $after, Expr $before): Expr
{
    if (!is_row($before)) {
        return $before;
    }
    while ($after instanceof Expr\BooleanNot) {
        $after = $after->expr;
    }
    if ($after::class !== $before::class) {
        return $after;
    }
    $again = clone $after;
    $again->right = with_last_side_of($after->right, $before->right);

    return $again;
}

/** Each of these holds only where Chaos makes a change of the same place that no test can catch
 * when none catches that of Infection. */
function exception(File $file, Part $part, Mutation $mutation, Node $node, array $listing): ?string
{
    $always = static fn (Expr $test, string $outcome): bool => is_made_always($file, $part, $test, $outcome);
    $made = static fn (Node $at, Node|array|null $new): bool => isset($part->made[$file->replaced($part, $at, $new)]);
    $new = $mutation->getMutatedNode()->unwrap();
    if ($new instanceof Expr\Ternary && $node instanceof Expr\Ternary && $node->if !== null) {
        // The two values swapped are the test turned around.
        $new = new Expr\Ternary(new Expr\BooleanNot($node->cond), $node->if, $node->else);
    }
    $opposite = with_opposite_order($new);
    if ($opposite !== null && $made($node, $opposite)) {
        return 'a comparison that is turned around, for which Chaos has the opposite sign';
    }
    if ($new instanceof Expr && str_ends_with($mutation->getMutatorName(), 'Negation') && is_outcome_unused($file, $node)) {
        $plain = with_last_side_of($new, $node);
        if ($made($node, $plain) || $file->replaced($part, $node, $plain) === $file->replaced($part, $node, $node)) {
            return 'the outcome turned around of a row that is a statement, which nothing uses';
        }
    }
    switch ($mutation->getMutatorName()) {
        case 'For_':
            // Only the last of several counts.
            $test = $node->cond[array_key_last($node->cond) ?? 0] ?? null;

            return $test !== null && $always($test, 'false') ? 'the test of a loop left out, which Chaos makes always false' : null;
        case 'While_':
        case 'DoWhile':
            return $always($node->cond, 'false') ? 'the test of a loop left out, which Chaos makes always false' : null;
        case 'Coalesce':
            if (is_never_null($node->right) && $made($node, $node->right)) {
                return 'the sides of `??` swapped, which Chaos makes the right side';
            }
            $second = $node->right instanceof BinaryOp\Coalesce ? $node->right->left : $node->right;

            return is_constant($second) && $made($node, $node->right)
                ? 'a constant put first in `??`, which Chaos makes the right side' : null;
        case 'ReturnRemoval':
            $nothing = new Stmt\Return_(constant_node('null'));
            $isLast = $file->replaced($part, $node, []) === $file->replaced($part, $node, $nothing);

            if (!$isLast || $node->expr === null) {
                return null;
            }
            if ($made($node, [new Stmt\Expression($node->expr), $nothing])) {
                return 'the last `return` removed, which Chaos makes null while the call in it stays';
            }
            $start = $node->expr->getStartFilePos();
            $end = $node->expr->getEndFilePos() + 1;
            foreach ($listing['mutants'] as $each) {
                $changesIt = in_array($each['mutator'], ['return', 'number', 'boolean'], true) && [$each['start'], $each['end']] === [$start, $end];
                if ($changesIt && must_return($file, $node)) {
                    return 'the last `return` removed, for which PHP throws an error, and Chaos changes its value';
                }
            }

            return null;
        case 'MatchArmRemoval':
            $gone = removed_condition($node, $mutation->getMutatedNode()->unwrap());

            return $gone !== null && $always($gone, 'false')
                ? 'a condition of `match (true)` removed, which Chaos makes always false' : null;
        case 'Throw_':
            // An exception that is made and not thrown. Making it does nothing that shows.
            $isCalm = $node->expr instanceof Expr\New_ && $node->expr->class instanceof Node\Name
                && is_of_php($node->expr->class)
                && !array_filter($node->expr->args, has_effect(...));

            return $isCalm && $made($file->around($node), []) ? 'a `throw` left out, with which Chaos leaves out what it throws' : null;
        case 'CatchBlockRemoval':
            $at = removed_catch($node, $mutation->getMutatedNode()->unwrap());
            $again = clone $node;
            $variable = new Expr\Variable('caught');
            $throw = new Stmt\Expression(new Expr\Throw_($variable));
            $again->catches[$at] = new Stmt\Catch_($node->catches[$at]->types, $variable, [$throw]);

            return $made($node, $again) && !is_caught_later($node, $at)
                ? 'a `catch` removed, for which Chaos throws again what no later one catches' : null;
        case 'ProtectedVisibility':
            $class = $file->around($node);

            return $class instanceof Stmt\Class_ && $class->isFinal() && $class->extends === null
                ? 'a `protected` method that nothing outside of its class can use' : null;
        default:
            return null;
    }
}

/** Whether PHP itself makes the objects of this class, so that nothing of a project runs. */
function is_of_php(Node\Name $name): bool
{
    $class = ($name->getAttribute('resolvedName') ?? $name)->toString();

    return class_exists($class) && ((new ReflectionClass($class))->getConstructor()?->isInternal() ?? true);
}

/** Whether the function around cannot come to its end without a `return`. */
function must_return(File $file, Node $node): bool
{
    while (!$node instanceof Node\FunctionLike) {
        $around = $file->around($node);
        if ($around === $node) {
            return false;
        }
        $node = $around;
    }
    $type = $node->getReturnType();
    $name = $type instanceof Node\Name || $type instanceof Node\Identifier ? strtolower($type instanceof Node\Name ? $type->getLast() : $type->name) : '';

    return $type !== null && !in_array($name, ['void', 'never', 'generator', 'iterator', 'traversable', 'iterable'], true);
}

/** The condition of `match (true)` that is not there any more. */
function removed_condition(Expr\Match_ $before, Expr\Match_ $after): ?Expr
{
    if (!$before->cond instanceof Expr\ConstFetch || $before->cond->name->toLowerString() !== 'true') {
        return null;
    }
    $all = static fn (Expr\Match_ $node): array => array_merge(...array_map(static fn (Node\MatchArm $arm): array => $arm->conds ?? [], $node->arms));
    $left = $all($after);
    foreach ($all($before) as $condition) {
        if (!in_array($condition, $left, true)) {
            return $condition;
        }
    }

    return null;
}

function removed_catch(Stmt\TryCatch $before, Stmt\TryCatch $after): int
{
    foreach ($before->catches as $at => $catch) {
        if (!in_array($catch, $after->catches, true)) {
            return $at;
        }
    }
    throw new RuntimeException("no `catch` is removed on line {$before->getStartLine()}");
}

/** Whether an object can be of a type of this `catch` and of a later one too, as far as is known. */
function is_caught_later(Stmt\TryCatch $node, int $at): bool
{
    $names = static fn (Stmt\Catch_ $catch): array => array_map(
        static fn (Node\Name $type): string => ($type->getAttribute('resolvedName') ?? $type)->toString(),
        $catch->types,
    );
    foreach (array_slice($node->catches, $at + 1) as $later) {
        foreach ($names($later) as $one) {
            foreach ($names($node->catches[$at]) as $other) {
                if (!class_exists($one) || !class_exists($other) || is_a($one, $other, true) || is_a($other, $one, true)) {
                    return true;
                }
            }
        }
    }

    return false;
}

/** The same with `a <= b` for each `!(a > b)`, or null when it has none. They only differ for what
 * has no order, such as NAN. */
function with_opposite_order(Node|array|int $node): ?Node
{
    if (!$node instanceof Node) {
        return null;
    }
    $visitor = new class extends NodeVisitorAbstract {
        public bool $found = false;

        public function leaveNode(Node $node): ?Node
        {
            $class = $node instanceof Expr\BooleanNot ? [
                BinaryOp\Greater::class => BinaryOp\SmallerOrEqual::class,
                BinaryOp\SmallerOrEqual::class => BinaryOp\Greater::class,
                BinaryOp\Smaller::class => BinaryOp\GreaterOrEqual::class,
                BinaryOp\GreaterOrEqual::class => BinaryOp\Smaller::class,
            ][$node->expr::class] ?? null : null;
            if ($class === null) {
                return null;
            }
            $this->found = true;

            return new $class($node->expr->left, $node->expr->right);
        }
    };
    [$changed] = (new NodeTraverser(new CloningVisitor(), $visitor))->traverse([$node]);

    return $visitor->found ? $changed : null;
}

/** What Chaos says itself that it does not do here. */
function not_made(Part $part, string $program, Mutation $mutation, Node $node, array $listing): ?string
{
    if (isset($part->leftOut[$program])) {
        return $part->leftOut[$program];
    }
    $start = $node->getStartFilePos();
    $end = $node->getEndFilePos() + 1;
    $isVisibility = in_array($mutation->getMutatorName(), ['PublicVisibility', 'ProtectedVisibility'], true);
    if ($isVisibility && $node instanceof Stmt\ClassMethod) {
        $end = $node->name->getStartFilePos();
    }
    foreach ($listing['skipped'] as $each) {
        $isIt = $isVisibility
            ? $each['reason'] === DECLARATION && $start <= $each['start'] && $each['end'] <= $end
            : $each['start'] === $start && $each['end'] === $end;
        if ($isIt) {
            return $each['reason'];
        }
    }

    return null;
}

// --- One file ------------------------------------------------------------------------------

function short(string $text): string
{
    $line = trim(preg_replace('/\s+/', ' ', $text) ?? $text);

    return strlen($line) > 160 ? mb_strcut($line, 0, 157) . '...' : $line;
}

/** @return array<string, mixed> */
function compare_file(string $path, ?array $listing): array
{
    load_classes($path);
    $mutations = infection_changes($path);
    if ($listing === null) {
        throw new RuntimeException('Chaos cannot read it and Infection makes ' . count($mutations) . ' changes');
    }
    $source = file_get_contents($path);
    $tree = $mutations === [] ? (new ParserFactory())->createForHostVersion()->parse($source) : $mutations[0]->getOriginalFileAst();
    $file = new File($source, $tree ?? []);
    $gaps = [];
    $counts = [];
    $count = static function (string $what) use (&$counts): void {
        $counts[$what] = ($counts[$what] ?? 0) + 1;
    };
    // Only a change that is made itself, on the same line, can cover another one.
    $has_cover = static fn (array $each): bool => $each['covered_by']['line'] === $each['line']
        && array_filter($listing['mutants'], static fn (array $made): bool => array_diff_assoc($each['covered_by'], $made) === []) !== [];
    foreach ([...$listing['mutants'], ...$listing['left_out'], ...$listing['covered']] as $each) {
        $part = $file->partAt($each['start'], $each['end']);
        $program = $file->typed($part, $each);
        $reason = $each['reason'] ?? null;
        if ($reason === BREAKS_FILE || $program === null) {
            $gaps[] = [
                'line' => $each['line'], 'kind' => "{$each['mutator']} of Chaos does not compile",
                'original' => short($each['original']), 'replacement' => short($each['written']), 'chaos' => [],
            ];
        } elseif ($program === $part->unchanged) {
            $count('of Chaos that change nothing');
        } elseif ($reason !== null) {
            $part->leftOut[$program] = $reason;
        } elseif (isset($each['covered_by'])) {
            if ($has_cover($each)) {
                $part->covered[$program] = true;
            }
        } else {
            $part->made[$program] = $each;
        }
    }

    $printer = new Standard();
    $mutators = [];
    foreach ($mutations as $mutation) {
        $mutators[$mutation->getMutatorName()] = true;
        $node = $file->changed($mutation);
        $start = $node->getStartFilePos();
        $end = $node->getEndFilePos() + 1;
        $part = $file->partAt($start, $end);
        $replacement = $mutation->getMutatedNode()->unwrap();
        $replacement = is_int($replacement) ? null : $replacement;
        $program = $file->replaced($part, $node, $replacement);
        if ($program === $part->unchanged) {
            $count('changes nothing');
        } elseif (isset($part->made[$program])) {
            $count('made by Chaos');
        } elseif (isset($part->covered[$program])) {
            $count('covered by another change on the same line');
        } elseif ($reason = not_made($part, $program, $mutation, $node, $listing)) {
            $count("reported as skipped: {$reason}");
        } elseif ($reason = exception($file, $part, $mutation, $node, $listing)) {
            $count("exception: {$reason}");
        } elseif (!compiles($file, $node, $replacement)) {
            $count('does not compile');
        } else {
            $there = array_filter($listing['mutants'], static fn (array $each): bool => $each['start'] === $start && $each['end'] === $end);
            $gaps[] = [
                'line' => $node->getStartLine(),
                'kind' => $mutation->getMutatorName() . ' ' . $node->getType(),
                'original' => short(substr($source, $start, $end - $start)),
                'replacement' => short($printer->prettyPrint(statements_of($replacement))),
                'chaos' => array_values(array_map(static fn (array $each): string => short("{$each['original']} -> {$each['written']}"), $there)),
            ];
        }
    }
    ksort($mutators);

    return ['gaps' => $gaps, 'counts' => (object) $counts, 'mutators' => array_keys($mutators)];
}

while (($line = fgets(STDIN)) !== false) {
    try {
        $question = json_decode($line, true, flags: JSON_THROW_ON_ERROR);
        $answer = compare_file($question['path'], $question['listing']);
    } catch (Throwable $error) {
        $answer = ['error' => explode("\n", $error->getMessage())[0]];
    }
    fwrite(STDOUT, json_encode($answer, JSON_THROW_ON_ERROR | JSON_INVALID_UTF8_SUBSTITUTE) . "\n");
}
