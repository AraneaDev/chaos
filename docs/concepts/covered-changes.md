# Changes that another one covers

Chaos leaves out a change when another one on the same line covers it. Take `if a < 5`. Where "always false" gives another answer than your code, so does `a >= 5`, and it is the same answer. A test that asks this once and catches the first catches the second, so testing both tells you nothing new. If no test catches the first, that one is in the report and names the line. On files of my own projects this takes away about 21% of the changes in PHP, 20% in TypeScript, 12% in Python and 8% in Rust. I tested nearly all changes of those files, also the ones that go, and each line that had a survivor still has one.

The report and `--list` say how many changes were left out, and `--list --json` names each one with the change that covers it. They are not in the score, so the same tests can get another score than from a Chaos that still counted them. Mostly it is a little lower: in eight real files it stayed the same or fell by 1 to 3 points. `price.py` went from 86 to 87. The other changes keep their numbers.

These can go:

- **A comparison.** Of `a < 5`, "always false" covers `a == 5`, `a > 5` and `a >= 5`, and `a <= 5` covers "always true". A change of the number by one goes when a change of the comparison already tells the same: `a <= 5` covers `a < 5 + 1`, or `a < 6` in Rust. PHP does not have this.
- **A test that is turned around.** "Always true" or "always false" covers `not a`, or `!a` in the other languages.
- **`and` and `or`, `&&` and `||`.** What makes the whole row false covers what makes one side of an `and` false. In TypeScript, JavaScript, PHP and Rust "always true" for the last side also covers "always true" for the row.

When I was not sure, the change stays:

- In a loop, and in a function that is written out inside another one or in a call, a change that turns the test around stays: `!a`, `xor`, `!=` for `==`, and `>=` for `<`. In any other function it can be left out, also when a loop calls that function. With "a%", `==` in `text.bytes().filter(|c| *c == b'%').count()` can become `!=` and the count is still 1, while "always true" and "always false" are both caught.
- `===` and `==` never cover each other, and neither do `is` and `==` in Python. Only a value of another type or another object tells those apart, so they often survive good tests.
- "Always true" and "always false" cover nothing when the test calls something that may do more than answer. Chaos knows a short list of functions that only answer, such as `len`, `count` and `Array.isArray`. An assignment, `await` or `yield` counts as doing more, and so does `in` in Python, unless what it looks in is written out there.
- A comparison that can raise an error where your code does not covers nothing. In Python an order (`<`, `<=`, `>`, `>=`) only covers something next to a number, a text or `len()`, and next to `None` it covers nothing.
- In Python a comparison outside a test keeps all its forms, because a class can return anything there, as the columns of SQLAlchemy do. A test is an `if`, a `while`, an `assert`, a conditional expression or the `if` of a comprehension.
- A change that you ignored, switched off with `mutations_off`, or that cannot be switched covers nothing. What it covered is then tested again.
- In Rust what can panic counts as doing more than answer: `v[i]`, `unwrap()` and a calculation that can overflow. So do `?`, a macro other than `matches!`, a function that is given by name, as in `any(check)`, and `contains`, unless what it looks in is written out there. What `starts_with` and `ends_with` get could be such a function, so they count too, unless it is written out there or comes from `as_str()`. Changes in a pattern cover nothing and are never covered. When a change does not compile, what it covered is tested in the same audit.

In these cases a survivor can be missed, and then its line may not be in the report:

- **One test asks the comparison more than once and only looks at a total.** Two wrong answers can then cancel out. In a loop Chaos keeps the changes that turn a test around, but not every other pair: count what is under 5 in 3 and 7, and `a > 5` counts 1 as well. It is left out, because "always false" covers it, and that one is caught. In a function that is not written out inside another one or in a call, this goes for every change outside a loop, also `!=` for `==`. It happens when your test calls that function several times and adds up the answers. It also happens when your test calls your code once, and your code calls the function several times: from a loop, by its name as in `filter(is_six)`, or from the function itself.
- **The only test of a line expects an error** from working out the test there: a call, a calculation such as a division by zero, a comparison, or reading a property. Take `if int(text):` with only a test that `"x"` raises a `ValueError`. "Always true" and "always false" raise nothing, so that test catches both. `not int(text)` still raises the error and would survive, but it is left out. In Rust a call or a calculation that can panic covers nothing, so this does not happen with those.
- **Reading a key or a property does more than answer**, such as a `defaultdict` that adds the key, `__get` in PHP, a getter in TypeScript or your own `Deref` in Rust, and a test only looks at that effect. The same goes for a comparison of your own that has an effect.
- **A method of your own has a name that Chaos trusts**, such as `is_empty` or `len` in Rust, and does more than answer.
- **A type of your own answers in a way that makes no sense**, such as a Python class or mock, or a Rust type, for which `a < b` and `a == b` are both true, or a class with `>` but no `>=`.
