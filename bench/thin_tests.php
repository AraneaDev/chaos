<?php

// Leaves out test methods of a PHPUnit test file, for compare_php.py.
//
//     php thin_tests.php VENDOR        a `vendor` folder that has nikic/php-parser
//
// Reads `{ source, keepEvery }` as JSON and writes `{ source, kept, leftOut }`: the first test
// stays, then every N after that, and also what one of those needs with `Depends`. What goes
// becomes as many empty lines, so that every other line stays where it is. A test with a data
// provider is one test.

declare(strict_types=1);

use PhpParser\Node;
use PhpParser\Node\Stmt\Class_;
use PhpParser\Node\Stmt\ClassMethod;
use PhpParser\NodeFinder;
use PhpParser\ParserFactory;

require $argv[1] . '/autoload.php';

function doc(ClassMethod $method): string
{
    return $method->getDocComment()?->getText() ?? '';
}

/** @return list<Node\Attribute> */
function attributes(ClassMethod $method, string $name): array
{
    $all = array_merge([], ...array_map(static fn (Node\AttributeGroup $group): array => $group->attrs, $method->attrGroups));

    return array_values(array_filter($all, static fn (Node\Attribute $each): bool => $each->name->getLast() === $name));
}

function is_test(ClassMethod $method): bool
{
    return $method->isPublic() && !$method->isAbstract()
        && (str_starts_with($method->name->name, 'test') || attributes($method, 'Test') !== []
            || preg_match('/^[\s\/*]*@test\b/m', doc($method)) === 1);
}

/** @return list<string> The tests of the same class that this one gets something from. */
function needed(ClassMethod $method): array
{
    preg_match_all('/@depends\s+(?:(?:clone|shallowClone)\s+)?(\w+)/', doc($method), $found);
    $names = $found[1];
    foreach (['Depends', 'DependsUsingDeepClone', 'DependsUsingShallowClone'] as $attribute) {
        foreach (attributes($method, $attribute) as $each) {
            $value = $each->args[0]->value ?? null;
            if ($value instanceof Node\Scalar\String_) {
                $names[] = $value->value;
            }
        }
    }

    return $names;
}

$question = json_decode(stream_get_contents(STDIN), true, flags: JSON_THROW_ON_ERROR);
$source = $question['source'];
$tree = (new ParserFactory())->createForNewestSupportedVersion()->parse($source) ?? [];
$tests = [];
foreach ((new NodeFinder())->findInstanceOf($tree, Class_::class) as $class) {
    // One without a name is a helper of a test.
    foreach ($class->name === null ? [] : $class->getMethods() as $method) {
        if (is_test($method)) {
            $tests["{$class->name->name}::{$method->name->name}"] = $method;
        }
    }
}
$kept = [];
foreach (array_keys($tests) as $at => $name) {
    if ($at % $question['keepEvery'] === 0) {
        $kept[$name] = true;
    }
}
$open = array_keys($kept);
while (($name = array_pop($open)) !== null) {
    foreach (needed($tests[$name]) as $each) {
        $each = explode('::', $name)[0] . "::{$each}";
        if (isset($tests[$each]) && !isset($kept[$each])) {
            $kept[$each] = true;
            $open[] = $each;
        }
    }
}
$leftOut = array_diff_key($tests, $kept);
foreach (array_reverse($leftOut) as $method) {
    // With its comment, which would else belong to the next method.
    $start = $method->getDocComment()?->getStartFilePos() ?? $method->getStartFilePos();
    $end = $method->getEndFilePos() + 1;
    $lines = preg_replace('/[^\r\n]+/', '', substr($source, $start, $end - $start));
    $source = substr($source, 0, $start) . $lines . substr($source, $end);
}
echo json_encode([
    'source' => $source,
    'kept' => array_values(array_filter(array_keys($tests), static fn (string $name): bool => isset($kept[$name]))),
    'leftOut' => array_keys($leftOut),
], JSON_THROW_ON_ERROR);
