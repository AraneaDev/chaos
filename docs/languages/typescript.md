# TypeScript and JavaScript

Chaos tests changes in TypeScript and JavaScript with the vitest 4 or 5 or the jest 30 in the `node_modules` of the project. A project with Yarn Plug'n'Play has no such folder and is refused. Chaos does not check types, so a change that the compiler would refuse is tested like any other. It reads `.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs` and `.cjs`, and no `.d.ts` files, which hold only types. The project folder is the nearest one with a `package.json`, else as for Python. The kinds of change have the same names as for Python:

| Kind | Change |
|---|---|
| `arithmetic` | Each of `+`, `-`, `*`, `/`, `%` and `**` into the others, and each of `&`, `\|`, `^`, `<<`, `>>` and `>>>` into the others. The operands stay the same, with brackets where the new operator needs them. A `+` next to a text is left alone. |
| `assignment` | The same for `+=` and the like, `&&=`, `\|\|=` and `??=` into each other, and `++` into `--` and back. A `+=` of a text is left alone. |
| `boundary`, `equality` | Each of `<`, `<=`, `>`, `>=`, `==`, `!=`, `===` and `!==` into the others. Next to a number, a text or a boolean, comparing with and without the type mostly says the same, so only one of the two is made. Next to `null` and `undefined` nothing becomes an order. |
| `logic` | `&&`, `\|\|` and `??` into each other, one operator of a chain at a time, and `!a` into `a`. Methods into their counterpart: `some` and `every`, `min` and `max`, `startsWith` and `endsWith`, `trimStart` and `trimEnd`, the ones for upper and lower case, and pairs of `Date` setters. |
| `condition` | Every test, comparison and `&&`, `\|\|` or `??` into `true` and `false`. The test of a loop never becomes `true`, and `for (;;)` becomes `for (;false;)`. A `!` goes in front of a test, of `in` and `instanceof`, of a row of `&&` or `\|\|`, of each side of it and of all sides at once, but not where another change does the same, as `!==` does for `===`. Where nothing uses the value of a row, as in the statement `ready && start();`, no `!` goes in front of the whole row or of its last side. |
| `boolean`, `number` | As for Python. |
| `sign` | Each of `-a`, `+a` and `~a` into the other two and into `a`. |
| `return` | A returned value into `undefined`, also in `() => a`. Such a function with parameters or an `async` also becomes `() => undefined` as a whole. |
| `call` | A statement that is only a call, or `throw new A()`, goes away. Any other call becomes `undefined`, except `super()` and `import()`. `trim`, `slice`, `sort`, `reverse`, `filter`, `charAt`, `substr` and `substring` are also replaced by what they are called on. |
| `block` | Every block with code becomes `{}`, except a constructor that has to call `super` first. |
| `branch` | A `case` loses its statements, and `break` and `continue` into each other in a loop. |
| `collection` | `[a]` into `[]`, `{ a }` into `{}`, `[]` into an array with one text, and `Array(...)` with its arguments taken away or, without any, one put in. |
| `chain` | `a?.b`, `a?.[b]` and `a?.()` without the `?.`. `(a?.b)?.c` becomes both `(a?.b).c` and `a?.b.c`. |
| `regex` | In a literal and in the text given to `RegExp`: an anchor or a quantifier goes away (an anchor that is an alternative by itself also goes with its alternative), a class, `\d`, `\w`, `\s`, `\b`, `\v` or `\p{..}` is negated and back, and a look ahead or behind into its opposite. |
| `string` | A text or template into an empty one, and an empty one into a filled one, also when it names a method or an `accessor` of a class. Off by default, as for Python. |

Some changes are left out of a test run, each with its reason, because a build tool reads that code before it runs: the arguments of `import.meta.glob`, of `new URL(.., import.meta.url)` and of a worker made with one, and `vi.mock`, `vi.hoisted` and `jest.mock` with what is in them. The same goes for a `case` that only declares functions or classes, since nothing in it can be skipped, and for one with a class that runs code while it is made.

`bench/stryker_gaps.py` compares this with the changes that Stryker 10.2 makes to any file and prints what is missing. A change that [another one covers](../concepts/covered-changes.md) is not missing, as long as that other one is made. Where Chaos fills an empty text or array, it uses another text than Stryker of the same length and with the same spaces, which does not count as missing. `bench/random_typescript.py` writes files with odd code to try it on.

An emptied block or `case` still declares its names. So where the code after it uses a `var` from that block, it finds `undefined` and not an error, and a name from an emptied `case` hides one with the same name outside the `switch`. Such a change can survive where the same edit by hand would fail.

Types, imports, `declare`, overloads and the names of decorators are never changed, since they are no code that runs or only say what is used. Enums are left alone too, because TypeScript does not allow a value that is worked out later in every one of them. A text that is a key in an object or the name of a field, an attribute of a JSX element, a directive, or what `require` or `Symbol` is called with is left alone too.

## Which tests run

How the tests for a file are found: the first run takes the test files whose imports lead to the changed file. The source does not always tell, for example when a test starts a program or asks a server. So test files that have something like that in their source run once too, and when at most 100 others are left, those do as well. Only test files that used the changed file are run again for the changes. With more than 100 others a note names the first ten that did not run. If one of them matters, name the test files in the `tests` setting: then exactly those run, all of them.

Changes are tested one at a time, whatever `workers` says. A change is caught as soon as one test fails. It survives only when every test passes of each file that has reached it.

With vitest and Node 22.10 or later, Chaos keeps what Node compiles of vitest and of your packages in its own temporary folder until the audit is over. You set nothing for this. When you have set such a folder yourself, or turned it off, Chaos leaves that alone. It also does not do this when a source file of the project has the text `CompileCache` or `COMPILE_CACHE`, because that code would find the cache on already. The same goes when a folder of the project other than `node_modules` has a link to a folder outside the project, or when there are too many files to look through quickly. Packages from elsewhere in `node_modules` are not looked at. A test of one that uses `module.getCompileCacheDir()` or `module.enableCompileCache()` in the process of the tests can see the folder of Chaos.

A test can start a program or a worker thread that loads the changed file itself. It learns from the environment which change is switched on. In these cases Chaos does not notice what happens there, so a change can look as if no test notices or reaches it:

- The test gives the program an environment of its own without `CHAOS_MUTANT` (so `env: {}`, and not `{ ...process.env, .. }`). It then runs the original code.
- The program may not read or write files in the cache folder, as with `node --permission`. Without reading it runs the original code, and without writing it cannot tell what it reached.
- The test reads the changed file and runs its text in a new context with `vm.runInNewContext` and the like. That runs the original code, unless the context gets `process`. A note names test files that look like it.

How Chaos starts vitest or jest, and which config it takes, is on [vitest and jest](vitest-and-jest.md).
