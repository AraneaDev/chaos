# MCP server

`chaos mcp` offers the four commands and `check` as MCP tools over stdin and stdout, so an AI agent can run the same loop. `chaos setup` adds it to the clients it finds. To add it yourself, give the full path of the binary, or `chaos` when it is on the path your client runs with. In Claude Code:

```text
claude mcp add chaos -- chaos mcp
```

Other clients take the same command in their config:

```json
{ "mcpServers": { "chaos": { "command": "chaos", "args": ["mcp"] } } }
```

The server runs in the folder your client starts it in, and a relative `file` is resolved from there. The allowed folders are the same as for `chaos audit`: without `allowed_folders` in your settings file, only the git root of that folder, or the folder itself outside git.

There are five tools, `audit`, `verify`, `ignore`, `triage` and `check`. The inputs of `audit` use the same limits as the command line:

| Input | Meaning |
|---|---|
| `file` | The Python, TypeScript, JavaScript, PHP or Rust file to audit. Required. |
| `lines` | `{"start": 10, "end": 40}`. Both start at 1, and `end` is not before `start`. |
| `diffBase` | A commit, such as `"main"`: only the lines that changed since then, as `--diff-base`. |
| `strings` | Also change string literals. |
| `maxSurvivors` | Show at most this many places with survivors, and for Rust at most as many patterns with values that no test uses. |
| `timeLimit` | Seconds for the whole audit, 1 to 86400. |
| `fresh` | Test every change again, as `--fresh`. |

`verify` takes `runId`, the id from the first line of the audit, and optionally `timeLimit`.

`triage` takes `paths`, a list of files and folders, or `diffBase`, or both, and optionally `maxFiles` (25), `timeLimit` (3600 seconds for the whole triage), `strings` and `fresh`, as the command line does. Its result has `files`, the rows weakest first, each with its `run`, and `failed`, `not_run`, `not_run_reason`, `left_out`, `nothing_to_change` and `error`. With an error after the first file the call is a tool error that still carries this result.

`ignore` takes `runId`, the numbers of the changes in `mutants`, and either `reason` or `remove: true`. It waits for its turn like an audit, so an audit never reads `.chaos/ignored.json` while it is written.

`check` takes an optional `folder` and answers what `chaos check --json` prints. The machine is checked once, when the server starts, and the server writes the result to stderr. Every audit of that server goes by it, so restart the server after you install Python, Node, PHP or Rust.

Inputs that are left out come from the project's `chaos.toml`, else the defaults: no string changes, 20 places with survivors, 900 seconds. Unknown inputs are refused with a message that names them. The result is the same text as the command line, plus the same numbers as structured data. An audit that cannot run comes back as a tool error with its message.

- Calls run one after the other. A call that waits for another one does not use up its `timeLimit` while it waits.
- Progress is sent when the client asks for it with a progress token, at most four times a second.
- Cancelling a call stops the tests and deletes the copy. So do SIGINT, SIGTERM and SIGHUP, and then the server exits. When the client closes stdin, the call that runs stops at once, without waiting for an answer that nobody would read, and the server exits once its tests have ended and its copy is gone. So a script that talks to the server keeps stdin open until it has every answer it waits for: piping in the requests and closing stdin stops the call before it answers.
- stdout only carries MCP messages. Anything else goes to stderr.
