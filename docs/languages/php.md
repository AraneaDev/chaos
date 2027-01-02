# PHP

Chaos audits a `.php` file with PHP 8.3 to 8.6 and the PHPUnit 12 or 13 that Composer has installed in the `vendor` folder of the project. PHPUnit 13 needs PHP 8.4 or newer. When there is no `vendor` yet, run `composer install` first. You install nothing else, in the project or in PHP: Chaos needs no Xdebug or PCOV. `chaos check` tells which PHP and, for a folder, which PHPUnit it finds, or why it finds none. Then an audit goes as for the other languages:

```text
chaos audit src/Price.php
```

A larger audit is often faster when your PHP has opcache. Chaos then keeps the compiled code of the project in its own temporary folder until the audit is over, but only when your tests do the same with it as without. Your own opcache and its settings are not used, and you set nothing for this.

A project with Pest or Codeception installed is refused, also when all of its own tests are plain PHPUnit, because PHPUnit alone would pass over the tests of the other two without a word. When your tests do not need the package, the message says how to remove it.

The settings in your PHPUnit config are kept: a change counts as caught when PHPUnit itself would not accept the run. So a change that only makes a test risky is caught with `failOnRisky` and survives without it. A deprecation or notice that is there without any change does not count, also when your config does not accept it, and a note names it.

The kinds of change have the same names as for Python and TypeScript:

| Kind | Change |
|---|---|
| `arithmetic` | Each of `+`, `-`, `*`, `/`, `%` and `**` into the others, and each of `&`, `\|`, `^`, `<<` and `>>` into the others, with brackets where the new operator needs them. A `+` next to an array is left alone. `round`, `floor` and `ceil` into each other. `bcadd` and the like into the same with plain numbers. |
| `assignment` | The same for `+=` and the like, which also become `=`. `??=` and `.=` into `=`, and `++` into `--` and back. |
| `boundary`, `equality` | Each of `<`, `<=`, `>`, `>=`, `==`, `!=`, `===` and `!==` into the others, with the same exceptions as for TypeScript. `$a <=> $b` into `$b <=> $a`, unless the result is only compared with 0 for being the same. `$a == 1` also becomes `$a = 1`. |
| `logic` | `&&`, `\|\|`, `and`, `or` and `xor` into each other, one operator of a chain at a time. `$a ?? $b` into `$a`, into `$b` and into `$b ?? $a`, the last one not where `$b` is a constant or never null. In an `empty` it does not become a variable, item or property alone, because PHP says nothing of a missing one there. `!$a` into `$a`. `array_any` and `array_all`, and `min` and `max`, into each other. |
| `condition` | Every test, comparison, `instanceof` and `&&`, `\|\|`, `and`, `or` or `xor` into `true` and `false`, and so do `array_any` and `array_all`. The test of a loop never becomes `true`. A `!` goes in front of a test, of `instanceof`, of a row of `&&` or `\|\|`, of each side of it and of all sides at once, but not where another change does the same, as `!==` does for `===`. `$a ?: $b` into `$a`, into `$b` and into `$a ? $b : $a`. What a call or an assignment in a condition does still happens. A row of `&&` or `\|\|` that is a statement, such as `$a->save() \|\| $b->fail();`, becomes its left side, or `false` when that side does nothing. |
| `boolean`, `number` | As for Python, and `1.0` into `0.0` and back. |
| `sign` | Each of `-$a`, `+$a` and `~$a` into the other two and into `$a`. A number that a function gives back is negated. |
| `return` | A returned value into `null` when the type of the function allows that or when there is none, else into `0`, `0.0`, `''`, `false` or `[]`. An `''` at the end of a function of type `string` becomes a filled text. A function that can only give back an object or never comes back gets no such change. A `return` also goes away where other code can run after it, as in a loop, and in a function with a type when its value has no other change and code follows in the source. What a returned value does besides that, such as a call in it, still happens. A generator that has its only `yield` in a returned value gets `yield from []`, which gives nothing. |
| `call` | A statement that is only a call or a `throw` goes away, also with `@` or `(void)` in front of it. A `throw` or `clone` elsewhere becomes what stands behind it. |
| `block` | The body of a function, method or closure becomes `{}` when its type allows that. |
| `loop` | `foreach` goes over `[]`, and `break` and `continue` into each other in a loop. |
| `branch` | A `case` and a `finally` lose their statements. What is in a `finally` also runs only when the `try` ends by itself. A `case` that shares its statements with another one never matches. |
| `exception` | A `catch` throws again what it caught, when its `try` has several. One with several types leaves each of them out. |
| `match` | A condition of an arm never matches, and the `default` arm throws an `\UnhandledMatchError`. |
| `collection` | An array into `[]` and into its first item only, and without its first and without its last one. `...$a` in an array goes away, becomes `$a`, or gives only its first item. `$a . $b` into `$a`, `$b` and `$b . $a`. `yield $k => $v` into `yield $v`. `=>` becomes `>` in a `yield`, and in an array when a property or a method is on one side of it. A variable that a function of type `array` gives back keeps only its first item. |
| `chain` | `$a?->b` and `$a?->b()` without the question mark. |
| `cast` | `(int) $a` and the other casts into `$a`. |
| `unwrap` | Functions such as `trim`, `strtolower`, `array_map` and `array_merge` become what they work on. `array_find`, `array_find_key`, `array_first` and `array_last` become `null`. `mb_strlen` and the like become the function that counts bytes. |
| `regex` | In a pattern that is written out in a call of a `preg_` function: the same changes as for TypeScript, and each flag goes away. `preg_quote($a)` into `$a`, and a `preg_match` that finds nothing. |
| `string` | A text into an empty one, and an empty one into a filled one. Off by default, as for Python. |

A function counts only when it is the one of PHP: written with a `\` in front, or without a namespace when the file does not declare or import another one with that name.

What is left alone:

- Constants, the default values of properties and parameters, the arguments of attributes, the cases of an enum and the first value of a `static` variable. PHP works them out before a change can be switched on. The list names those of parameters, attributes of functions and `static` variables as skipped.
- The visibility of methods, because a declaration cannot hold a switch. Each `public` or `protected` method that could be narrower is skipped and counted. Chaos reads one file, so that count can include a method that a parent class declares.

`bench/infection_gaps.py` compares this with the changes that Infection 0.35.8 makes to any file and prints what is missing. A change that [another one covers](../concepts/covered-changes.md) is not missing, as long as that other one is made. It loads the classes of the file as Infection does, so only run it on code that you trust.

## Which tests run

The test files are those of the test suites in your PHPUnit config, which is the `phpunit.xml`, `phpunit.dist.xml` or `phpunit.xml.dist` in the folder where the tests run. To use another one, name it in `runner_config`. Without test suites every file whose name ends in `Test.php` or `.phpt` is one. Chaos reads all PHP files of the project for the names of the classes they declare and use, and for the paths in them, and runs the test files that lead to the audited file, the closest first. The others only run when there is a change that none of these reach, and the report says how many were not tried. With `tests` in `chaos.toml` exactly the files you name run. The attribute `groups` of a `<directory>` or `<file>` in that config counts only for groups that `<exclude>` names. With `<include>`, Chaos runs only the tests that name the group themselves. After that first run, each change gets a new PHPUnit process with the tests that reach it.

The project folder is the nearest one with a `composer.json`, and `chaos.toml` stands there. Without a `composer.json` a PHP file is refused, since Chaos needs one to find PHPUnit. In a repository with several packages, the tests run from the nearest folder above the file that has PHPUnit in its `vendor`, or that has a PHPUnit config of its own while a folder above it has PHPUnit. So a package with its own `phpunit.xml` is tested with its own tests only, and a package without one with the tests of the folder that has PHPUnit.

A package that Composer has linked into `vendor` from a folder in the same repository, as it does for a path repository, is audited in its own folder, and the tests use the copy of it. A package that is linked from outside what Chaos copies has to be copied too. So its folder must be in `allowed_folders`, or the project is refused with a message that gives the line to set. The report names what was copied that way.

## When a change is not measured

A change is reported as not measured, and does not count for the score, when the tests that reach it give no answer that Chaos can rely on. The report counts these changes by their reason. In PHP it is mostly one of these:

- **A test needs others.** Chaos runs only the tests that reach a change. A test that passes only after another one, because that one has filled something or left it behind, is tried again with its whole file. When it still fails, or needs a test in another file, it cannot say anything about the change, and the report names it as unreliable. The change is then a [possible weak spot](../concepts/outcomes.md#possible-weak-spots), unless another test notices it. Let the test make what it needs in `setUp`, or name the test it needs with `#[Depends]`, which Chaos follows.
- **A test does something else from run to run.** It skips itself now and then, or only sometimes reaches the change. The report names such a test. When it catches a change, that counts. When it does not, nobody knows whether it would have the next time. Give random input a fixed seed, and do not let the test depend on the clock, a server or a lock.
- **A test starts PHP with an environment of its own.** That process then does not know which change is switched on. Give it the variables of the test as well, such as `[...getenv(), 'APP_ENV' => 'test']`.

## Limits for PHP

- For PHP, the tests that reach a change are tried with it first. When none of them catches it, all tests in their files run with it as well, so a test that uses what an earlier one in the same file left behind can still catch it. When the audited file has a static property or a static variable, all test files that reach that file run together then, so a value that is kept there is also seen by a later test file. What a test file leaves behind in another place, such as a static property of another class, a file or a container, is not followed from one test file to the next: a change that only shows there can wrongly be reported as not caught. The same goes for a test file that has a test that cannot be used, or that only passes after another file. When Chaos cannot run whole test files, or cannot confirm what they caught, the change counts as not caught, the report is partial and a note says why.
- For PHP, the test files that use the audited file are found by the names of classes and by `require`. A test that gets there in another way, such as through a container or a class name that is put together while it runs, is only tried when there is a change that no other test reaches. The report says how many test files were not tried. A web server that was already running before the tests uses the original file, so what a test does through it is not seen.
- For PHP, a test that skips itself at random can do so in both runs with a change and not in the run without it that is made in between. The change is then reported as survived, though nothing was tested. Another program that holds what the test waits for, such as a lock or a port, can do the same.
- For PHP, an error from a `match` or an array that is written over several lines can name another line of it than in your file. A test that expects the exact line of such an error can fail on the copy, and so can a test that reads the source of the audited file. The audit then stops and names the test.
- The config that PHPUnit 13.5 writes makes PHPUnit fail its own run when `memory_limit` in PHP is not -1, as in the official Docker images. The audit then stops with that message. Set `memory_limit` to -1, or take `warnWhenPhpIsNotConfiguredForDevelopment` out of the config.

The limits for every language are on [Limits](../reference/limits.md).
