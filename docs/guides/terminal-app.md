# The terminal app

`chaos tui` finds weak tests, audits, verifies and ignores in one screen, in a terminal of at least 60 by 16. It opens on the score of the project, the file that needs a test most, and all files, the weakest first. Click a picture on this page to see it at full size.

![The start screen of chaos tui for a small shop: a score of 64, the weakest file to look at next, a table of 11 files with their scores, and a panel with what the tests of the selected file miss](../images/tui.png)

The screen uses the whole terminal. A wide one has more columns: how many mistakes were tried, how many were caught, and when the file was audited. A mistake is one small change in a copy of your code.

Where there is room, a panel tells more of the selected file: what its tests miss, the first of those mistakes in your code, and the test to write for it. It stands beside the list from about 180 columns, and below a short list in a tall terminal.

## Open a file

`enter` opens a file: what its tests miss, in plain words and by function, with the code around it and the test that would catch it. `i` ignores one with a reason, and `v` tries what was missed again after you added a test. `esc` goes back.

![The file src/stock/reserve.py in chaos tui: at the left a list of what its tests miss, at the right the code with one mistake in it, and below that the test to write](../images/tui-file.png)

When a file has changed since its audit, the list says `edited`, as its result is of the old code. When none of what was missed is left in the code, the app says that the result is old. Press `a` to audit the file again. An audit of only some lines says `only a part`, and "nothing is missed" is then said of that part only.

## Find a file

![The start screen of chaos tui for an example project of 5,001 files: the list shows files 1 to 38, with a panel of the selected file beside it](../images/tui-large.png)

This is an example, to show a large project: I generated its files, and its results are copies of real audits with some outcomes changed.

- When not all files fit, the top of the screen gets smaller, and the title of the list says where you are, such as `1 to 38 of 5,001`. `pgup` and `pgdn` go one page, `home` and `end` to the first and the last file.
- `/` searches. `cart price` finds every file with both words in its folder or name, in any order.
- `tab` goes to the next folder.
- `f` shows only the files with weak spots: a mistake that is missed, code that no test runs, or a [possible weak spot](../concepts/outcomes.md). Press it again for only the files that changed since their audit, and then for only those without an audit. It skips a kind that has no files.
- `esc` shows all files again. While you type a search, it only clears the search.

## Run an audit

`a` audits the file you are at, `o` does it with options, and `A` audits the files in the list, one after another: at most 25 at a time, those with the most code to test first.

![An audit of 11 files in chaos tui: 385 of 603 mistakes tried, the score of each file that is done, the worst mistakes so far, and what was just found in the file that runs](../images/tui-audit.png)

What it finds shows while it runs. With several files you see how far each one is, its score when it is done, and the worst that was missed so far. In a wide terminal there is also what was just found in the file that runs.

`esc` takes you back to the other files while the audit goes on, and `p` shows it again. `x` stops it. Nothing of the file that was stopped is saved, and files that were done before keep their result.

## Settings and the rest

- `s` shows the settings of the project and your own. A change is written only after you have seen the lines that change and pressed `y`. Your comments and the order of the file stay as they are, and a file that changed in the meantime is not overwritten.
- `m` shows what this machine can run and starts `chaos setup`, which shows each file and what it adds before it asks.
- `n` shows the notes about the files, `?` lists all keys, and `q` quits.

It uses the same runs, the same `.chaos/ignored.json` and the same settings as the commands, so you can switch between them at any time. The newest audit of every file is kept, so the list stays complete in a large project. [Limits](../reference/limits.md) says when one goes.

`--light` is for a light background, `--ascii` for a terminal without the special signs. `NO_COLOR` turns the colours off.
