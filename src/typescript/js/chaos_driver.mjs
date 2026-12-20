// What the driver of every test runner does alike: the connection with Chaos, the helper in the
// process of the driver, what the tests and what they start write down, and what the source of a
// file tells about the files that it loads. `session.rs` describes the messages.
import {
  appendFileSync,
  existsSync,
  readFileSync,
  readdirSync,
  realpathSync,
  writeFileSync,
} from "node:fs";
import net from "node:net";
import path from "node:path";
import process from "node:process";
import { stripVTControlCharacters } from "node:util";
import { fileKey } from "./chaos_tests.mjs";

// A config or a global setup runs in here and can change these.
const { Error, Map, RegExp, Set, String } = globalThis;
const { parse, stringify } = JSON;

const MESSAGE_LIMIT = 2000;

export const start = parse(readFileSync(process.argv[2], "utf8"));
export const here = import.meta.dirname;
export const folder = realpathSync(start.folder);
// A file for each test file, with what is reached in what its tests start.
export const reachedPath = path.join(folder, "reached");
// The same for what the global setup starts.
export const outsidePath = path.join(folder, "outside");
// What `CHAOS_MUTANT` names, in here and in all that is started. Tests compare the environment
// with what they had earlier, or got from a global setup, so it never changes.
export const nowPath = path.join(folder, "now");
// Only what is started looks at that, and not the processes of vitest.
const helperText = readFileSync(path.join(here, "chaos_runtime.js"), "utf8");
export const runtime = helperText.replace(/\.join\(\)\s*$/, "");

// A config, a plugin or a global setup can load the audited file in here.
(0, eval)(runtime);
export const helper = globalThis.__chaos;
helper.active = start.active;
export const noteMet = () => {
  if (existsSync(reachedPath)) appendFileSync(path.join(reachedPath, "outside"), "met\n");
};
helper.tell = noteMet;
export const noTestRuns = () => {
  writeFileSync(nowPath, `${start.active}\n${outsidePath}`);
  process.env.CHAOS_MUTANT = nowPath;
};
noTestRuns();

const socket = net.connect(start.socket);
export const send = (message) => socket.write(`${stringify(message)}\n`);
// Chaos is gone or wants everything to end. vitest starts its workers in this group.
socket.on("close", () => process.kill(0, "SIGKILL"));
socket.on("error", () => process.kill(0, "SIGKILL"));

export const short = (text) => stripVTControlCharacters(String(text ?? "")).slice(0, MESSAGE_LIMIT);
export const describe = (error) => short(error?.stack || error?.message || error);
export const said = (error) => ({ name: short(error?.name), message: short(error?.message ?? error) });

// Says `ready` with what `open` gives, and then answers one request after the other. Each is an
// object with one name in it, and `answers` has what to do for that name.
export function serve(open, answers) {
  const answer = async (request) => {
    const [name] = globalThis.Object.keys(request);
    if (name === "close") {
      await answers.close();
      process.exit(0);
    }
    try {
      send({ result: await answers[name](request[name]) });
    } catch (error) {
      const kind = { NoTests: "no_tests", NoSetup: "no_setup" }[error?.chaos] ?? "failed";
      send({ [kind]: describe(error) });
    }
  };
  // What the global setup of the project leaves behind must not end this process.
  process.on("unhandledRejection", (error) => console.error(error));
  process.on("uncaughtException", (error) => console.error(error));

  let text = "";
  let last = open().then(
    (ready) => send({ ready }),
    (error) => send({ error: describe(error) }),
  );
  socket.setEncoding("utf8");
  socket.on("data", (data) => {
    const lines = (text + data).split("\n");
    text = lines.pop();
    for (const line of lines) last = last.then(() => answer(parse(line)));
  });
}

const linesOf = (file) => (existsSync(file) ? readFileSync(file, "utf8").split("\n") : []);

// What another process or thread has written down: see `join` in `chaos_runtime.js`.
export function readLines(file) {
  const ids = new Set();
  const tokens = new Set();
  let met = false;
  for (const line of linesOf(file)) {
    const range = /^(\d+) (\d+)$/.exec(line);
    if (range) for (let id = +range[1]; id <= +range[2]; id++) ids.add(id);
    else if (line.startsWith("token ")) tokens.add(line.slice("token ".length));
    else if (line === "met") met = true;
  }
  return { ids, tokens, met };
}

export const both = (list, set) => [...new Set([...list, ...set])];

export function outside() {
  const started = readLines(outsidePath);
  return {
    ids: both(helper.loading, started.ids),
    tokens: both(helper.tokens, started.tokens),
    met: started.met,
  };
}

const PARTS = ["tests", "errors", "unhandled", "files", "lost", "ran"];

// How many files may run only because nobody knows better. Each takes a new worker, so about a
// quarter of a second and the time of its tests: for this many half a minute, once in an audit.
const EXTRA_FILES = 100;
// How many files a note names.
const NAMES = 10;

// Says which test files do not run when there are more than that, and else nothing.
export function skipsOf(others, all) {
  if (others.length <= EXTRA_FILES) return null;
  const names = others.slice(0, NAMES);
  const more = ` and ${others.length - NAMES} more`;
  return (
    `${others.length} of ${all.length} test files did not run, because nothing in their ` +
    `source leads to ${start.audited}: ${names.join(", ")}${more}. One that reaches it ` +
    "through a package or a server can be among them. Then name the test files in the " +
    '"tests" setting, and exactly those run.'
  );
}

// An error that is told as it is, without where it comes from.
export const refusal = (text) => globalThis.Object.assign(new Error(text), { stack: text });

// For a name in the `tests` setting. The pattern of a Python project would find nothing here.
export const noTestFile = (name, file) =>
  `${name} has no test file ${file}.` +
  (/[*?{]/.test(path.relative(start.copy, file))
    ? ' The "tests" setting takes files and folders here, not patterns.'
    : "");

// A report says which mutants no test reaches, so it needs the test files that the project has.
// `count` is how many there are to run, `missing` are those that the copy does not have, and
// `looked` says how they were looked for.
export function checkFound(name, { count, missing, notes, looked }) {
  if (missing.length > 0) {
    const names = missing.slice(0, NAMES).join(", ");
    const more = missing.length > NAMES ? ` and ${missing.length - NAMES} more` : "";
    throw refusal(
      `${name} also runs test files that Chaos does not copy: ${names}${more}. They are in a ` +
      "cache, a build folder or a virtual environment. Put that folder in the `exclude` setting " +
      `to do without them. ${looked}`,
    );
  }
  if (count > 0) return;
  const why = notes.length > 0 ? ` ${notes.join(" ")}` : "";
  const text = `${name} finds no test file that can run.${why} ${looked}`;
  // Chaos has to tell this from what goes wrong.
  throw globalThis.Object.assign(refusal(text), { chaos: "NoTests" });
}

// The files in the project that are not in the copy and that no setting leaves out.
export function filesLeftOut() {
  const files = [];
  const folders = [...start.left_out];
  while (folders.length > 0) {
    const at = folders.pop();
    let entries = [];
    try {
      entries = readdirSync(at, { withFileTypes: true });
    } catch {
      // The runner cannot read it either.
    }
    for (const entry of entries) {
      const file = path.join(at, entry.name);
      if (entry.isDirectory() && entry.name !== "node_modules") folders.push(file);
      if (entry.isFile()) files.push(file);
    }
  }
  return files.sort();
}

// Runs those of `files` that load the audited file for sure, and gives the others in `rest`: first
// those of which the source does not tell, then, unless `skips`, those that do not seem to. Chaos
// asks for these one by one, so that one that hangs or breaks is left out alone.
export async function firstRun({ files, skips }, { name, run, hasSetup }) {
  const notes = [];
  const job = { active: 0, loading: false, bail: 0 };
  // Files that share a process can only run together.
  const isDoubtful = (one) => one.found === "unsure" && !one.shared;
  const likely = files.filter(isDoubtful);
  const others = files.filter((one) => one.found === "nothing");
  const sure = files.filter((one) => !likely.includes(one) && !others.includes(one));
  const unsure = files.filter((one) => one.found === "unsure");
  const result = await run(sure, job);
  let rest = [];
  let skipped = false;
  let failed = [];
  if (result.outside.tokens.length > 0) {
    // What loads it in this process can be a server that any test talks to.
    const more = await run([...likely, ...others], job);
    result.signal ??= more.signal;
    for (const part of PARTS) result[part].push(...more[part]);
    result.outside = more.outside;
  } else {
    failed = dropOthers(result, new Set(unsure.map(({ project, file }) => fileKey(project, file))));
    skipped = skips;
    const extra = [...likely, ...(skips ? [] : others)];
    rest = extra.map(({ project, file, found }) => ({ project, file, likely: found === "unsure" }));
  }
  for (const { file } of result.lost) {
    notes.push(`The tests of ${file} are not used: their process ended before they did.`);
  }
  const globalSetup = hasSetup();
  if (globalSetup) {
    notes.push(
      "The project has a global setup. What a test changes in there could still be there for " +
        `the next mutant, so each gets a new session of ${name}, which takes longer.`,
    );
  }
  const copies = both(result.files.flatMap((file) => file.others), []);
  return { ...result, others: copies, globalSetup, notes, rest, skipped, failed_files: failed };
}

// The teardown after a first run: what fails without a mutant, and what only that comes by.
export async function lastErrors(tearDown) {
  const errors = await tearDown();
  const { ids, tokens } = outside();
  return { errors, outside: { ids, tokens } };
}

// Leaves out the files that only ran because they share a process with others, when none of those
// has loaded the audited file. Gives those that failed, with what was wrong: each may have failed
// before it could load it.
function dropOthers(result, unsure) {
  const of = ({ project, file }) => fileKey(project, file);
  const used = new Set(result.files.filter((f) => f.tokens.length > 0).map(of));
  const sharing = result.files.filter((file) => file.shared && used.has(of(file)));
  const shared = new Set(sharing.map((file) => file.project));
  const drop = new Set();
  for (const file of result.files) {
    const stays = used.has(of(file)) || (file.shared && shared.has(file.project));
    if (unsure.has(of(file)) && !stays) drop.add(of(file));
  }
  const dropped = result.files.filter((file) => drop.has(of(file)));
  const failed = dropped.map((one) => [one.file, whyFailed(result, one)]).filter(([, why]) => why);
  result.files = result.files.filter((file) => !drop.has(of(file)));
  result.tests = result.tests.filter((test) => !drop.has(of(test.id)));
  result.errors = result.errors.filter((error) => !drop.has(of(error)));
  result.lost = result.lost.filter((file) => !drop.has(of(file)));
  // vitest does not say of which project such an error is, so it stays as long as the file does.
  const gone = new Set(dropped.map((one) => one.file));
  for (const { file } of result.files) gone.delete(file);
  result.unhandled = result.unhandled.filter((error) => !gone.has(error.test_file));
  return failed;
}

// What was wrong with a test file in a first run, and nothing when it passes.
function whyFailed(result, { project, file }) {
  const isIt = (one) => one.project === project && one.file === file;
  const test = result.tests.find((test) => test.state === "failed" && isIt(test.id));
  if (test) return test.message || "a test fails";
  const error =
    result.errors.find(isIt) ?? result.unhandled.find((error) => error.test_file === file);
  if (error) return `${error.name}: ${error.message}`;
  return result.lost.some(isIt) ? "its process ended" : undefined;
}

// Calls that name a file which Vite does not see as an import.
const NAMED =
  /(?:\b(?:importActual|importMock|require|requireActual|resolve)\s*(?:<[^()]*>)?|\bnew\s+URL|\bimport)\s*\(\s*(["'`])((?:(?!\1)[^\\$\n])+)\1\s*[,)]/g;
// Code that can load a file without its path being there to read. What has the path of its own
// file can make the path of any other.
const BLIND = anyOf(
  /\bcreateRequire\b|\bimport(?:Actual|Mock)\b|\brequire(?:Actual)?\s*\(|\bimport\s*\(/,
  /\bnew\s+(?:Shared)?Worker\b|\b__(?:dir|file)name\b|\bprocess\s*\.\s*cwd\b/,
  /\bimport\.meta\.(?:url|dirname|filename|resolve)\b/,
  // Packages that start programs or workers, or that build or load other files.
  /["'`](?:node:)?(?:child_process|worker_threads|cluster|vm|module)["'`]/,
  /["'`](?:zx|clet|bun|piscina|tinypool|workerpool|comlink|jiti|tsx|ts-node|proxyquire)(?:\/[^"'`\n]*)?["'`]/,
  /["'`](?:vite|rollup|rolldown|webpack|esbuild|tsup|tsdown|unbuild|parcel|bundle-require)(?:\/[^"'`\n]*)?["'`]/,
  /["'`][@\w./-]*(?:exec|spawn|shell|subprocess|run-script|cli-test|jest-worker|import-fresh)[\w./-]*["'`]/,
  // A command as a text, also as a tagged one.
  /[([,`=]\s*["'`](?:node|npx|npm|pnpm|yarn|bunx?|deno|tsx|ts-node|sh|bash|zsh|python3?)["'` ]/,
  /(?:\$|\b(?:sh|exec|execa|run|cmd))\s*(?:\([^()\n]*\)\s*)?`/,
  // Source files that are read, to run them or to put them elsewhere.
  /\b(?:readFile|createReadStream|copyFile|cp)(?:Sync)?\b[^;]*?(?:\.[cm]?[jt]sx?\b|\bsrc\b)/,
  // A mock without a factory comes from a `__mocks__` folder or is made from the module.
  /\.\s*(?:mock|doMock)\s*\(\s*(?:import\s*\(\s*)?["'`][^"'`\n]+["'`]\s*\)?\s*,?\s*[){]/,
);
// Code that runs another text in a scope of its own, where the helper cannot get to.
const CONTEXT = /["'`](?:node:)?vm["'`]|\brunIn(?:New)?Context\b/;
const DENIES = /--(?:experimental-)?permission\b/;

function anyOf(...patterns) {
  return new RegExp(patterns.map((pattern) => pattern.source).join("|"));
}

export const strongest = (a, b) => ["loads", "unsure", "nothing"].find((one) => one === a || one === b);

// What the files of a project load, as far as their source tells. What a test runner knows of that
// is in the class that extends this one: `read` gives what one file loads.
export class FileGraph {
  constructor() {
    this.modules = new Map();
    // What every test file of the project has with it.
    this.setup = "nothing";
    const { name } = path.parse(start.audited);
    const literal = name.replace(/[^\w]/g, "\\$&");
    this.mention = new RegExp(`["'\`/]${literal}(?:\\.[cm]?[jt]sx?)?["'\`]`);
  }

  // "loads", "unsure" or "nothing".
  async look(file) {
    let found = this.setup;
    const seen = new Set();
    const visit = [file];
    while (visit.length > 0) {
      const at = visit.pop();
      if (at === start.audited) return "loads";
      if (seen.has(at) || at.includes("/node_modules/")) continue;
      seen.add(at);
      const { loads, blind } = await this.module(at);
      if (blind) found = strongest(found, "unsure");
      visit.push(...loads);
    }
    return found;
  }

  module(file) {
    if (!this.modules.has(file)) this.modules.set(file, this.read(file));
    return this.modules.get(file);
  }

  // What the text of a file tells: the files that it names in a call, whether it can load others,
  // and whether it runs code where the helper is not.
  scan(text) {
    const named = [];
    const rest = text.replace(NAMED, (_, quote, name) => {
      named.push(name);
      return "";
    });
    const quoted = rest.replace(/^\s*(?:import|export)\b.*$/gm, "");
    const blind = BLIND.test(rest) || this.mention.test(quoted);
    const context = CONTEXT.test(text) && this.mention.test(text);
    return { named, blind, context, denies: DENIES.test(text) };
  }
}

// What to say about test files that run code where nothing can be noticed.
export function notesOn(file, { context, denies }) {
  const notes = [];
  if (context) {
    notes.push(
      `${file} runs code in a context of its own (node:vm). Where that is the code ` +
        `of ${start.audited}, no change is switched on in there and nothing is noticed.`,
    );
  }
  if (denies) {
    notes.push(
      `${file} starts Node with --permission. Where that may not read and write in ` +
        "the cache folder of Chaos, what it does with a change is not noticed.",
    );
  }
  return notes;
}
