// The Node process of a session: keeps vitest loaded and runs chosen tests with a chosen mutant.
// `session.rs` is the other side of the connection and describes the messages.
//
// Between two runs this process stays, with the Vite server and what it has compiled, and so
// does what the global setup of the project has made. The rest is new: vitest starts another
// process, thread or context for every run, with `isolate: false` as well, and `run` waits
// until the old ones are gone. The order of the files is that of the first run.
import { ChildProcess } from "node:child_process";
import { createHash } from "node:crypto";
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  realpathSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { stripVTControlCharacters } from "node:util";
import { fileKey, keyOf, testsOf } from "./chaos_tests.mjs";

// A config or a global setup runs in here and can change these.
const { Array, Date, Error, Map, Math, Object, Promise, Set, String } = globalThis;
const { parse, stringify } = JSON;

const MESSAGE_LIMIT = 2000;
// The ones that start processes, threads or contexts of Node itself on this machine.
const POOLS = ["forks", "threads", "vmForks", "vmThreads"];

const start = parse(readFileSync(process.argv[2], "utf8"));
const here = import.meta.dirname;
const folder = realpathSync(start.folder);
// A file for each test file, with what is reached in what its tests start.
const reachedPath = path.join(folder, "reached");
// The same for what the global setup starts.
const outsidePath = path.join(folder, "outside");
// What `CHAOS_MUTANT` names, in here and in all that is started. Tests compare the environment
// with what they had earlier, or got from a global setup, so it never changes.
const nowPath = path.join(folder, "now");
// Only what is started looks at that, and not the processes of vitest.
const helperText = readFileSync(path.join(here, "chaos_runtime.js"), "utf8");
const runtime = helperText.replace(/\.join\(\)\s*$/, "");

// A config, a plugin or a global setup can load the audited file in here.
(0, eval)(runtime);
const helper = globalThis.__chaos;
helper.active = start.active;
const noteMet = () => {
  if (existsSync(reachedPath)) appendFileSync(path.join(reachedPath, "outside"), "met\n");
};
helper.tell = noteMet;
const noTestRuns = () => {
  writeFileSync(nowPath, `${start.active}\n${outsidePath}`);
  process.env.CHAOS_MUTANT = nowPath;
};
noTestRuns();

// vitest turns a signal that stops this process into an exit code. Chaos has to know the signal.
process.once("SIGTERM", () => {
  process.removeAllListeners("SIGTERM");
  process.kill(process.pid, "SIGTERM");
});
// The signal that has stopped a worker of vitest, when vitest did not send it itself. Chaos hears
// it at once, because vitest waits forever for a worker that ends before it has begun.
let stoppedBy;
const WORKER = /[\\/]workers[\\/](?:forks|vmForks)\.js$/;
const { spawn, kill } = ChildProcess.prototype;
const { signals } = os.constants;
const ended = new WeakSet();
ChildProcess.prototype.kill = function (...args) {
  ended.add(this);
  return kill.apply(this, args);
};
ChildProcess.prototype.spawn = function (options) {
  if (options?.args?.some((arg) => WORKER.test(arg))) {
    this.prependOnceListener("exit", (_, signal) => {
      if (!signal || ended.has(this) || !current) return;
      stoppedBy = signals[signal];
      send({ signal: stoppedBy });
    });
  }
  return spawn.call(this, options);
};

const socket = net.connect(start.socket);
const send = (message) => socket.write(`${stringify(message)}\n`);
// Chaos is gone or wants everything to end. vitest starts its workers in this group.
socket.on("close", () => process.kill(0, "SIGKILL"));
socket.on("error", () => process.kill(0, "SIGKILL"));

const short = (text) => stripVTControlCharacters(String(text ?? "")).slice(0, MESSAGE_LIMIT);
const describe = (error) => short(error?.stack || error?.message || error);
const said = (error) => ({ name: short(error?.name), message: short(error?.message ?? error) });

let vitest;
let current;
// Whether `vitest run` fails when the teardown of a global setup does. vitest 4 only prints it.
let teardownCounts;

async function open() {
  // As its command does.
  process.env.VITEST = "true";
  process.env.TEST = "true";
  process.env.NODE_ENV ??= "test";
  const installed = vitestFolder();
  process.argv = [process.argv[0], path.join(installed, "vitest.mjs"), "run"];
  const manifest = parse(readFileSync(path.join(installed, "package.json"), "utf8"));
  const { createVitest } = await import(pathToFileURL(path.join(installed, "dist/node.js")).href);
  const major = parseInt(manifest.version);
  teardownCounts = major >= 5;
  const began = Date.now();
  // A project can name a folder for what Vite keeps that every copy of it would share, and the
  // project too.
  const create = (modules) => createVitest("test", {
    ...(major >= 5 ? modules : { experimental: modules }),
    root: start.root,
    config: start.config ?? undefined,
    watch: false,
    run: true,
    coverage: { enabled: false },
    fileParallelism: false,
    maxWorkers: 1,
    update: false,
    api: false,
    ui: false,
    open: false,
    reporters: [reporter],
  }, { cacheDir: path.join(folder, "cache") });
  vitest = await create({ fsModuleCache: true, fsModuleCachePath: start.modules });
  if (!keepModules(vitest._fsCache ?? vitest.cache?._modules)) {
    await vitest.close();
    vitest = await create({ fsModuleCache: false });
  }
  for (const project of everyProject()) {
    const { config } = project;
    // Never one of the project itself.
    Object.assign((major >= 5 ? config : config.experimental) ?? {}, {
      fsModuleCachePath: start.modules,
    });
    config.runner = writeRunner(installed, config.runner);
    // Outside of CI a snapshot that is not stored is written and passes. With "all" none fails.
    const { snapshotOptions } = config;
    if (snapshotOptions.updateSnapshot === "all") snapshotOptions.updateSnapshot = "new";
    // Vite gives the files of a project with the environment of a browser only from here.
    project.vite.config.server.fs.allow.push(here);
    // Without a seed of the user it is the time, and every session would have another order.
    const { seed } = config.sequence;
    if (seed >= began && seed <= Date.now()) config.sequence.seed = 1;
  }
  keepOrder();
  return { version: manifest.version };
}

// vitest puts the files that failed or took long in the last run first. Files can share a
// process, so the order can decide what they do. The first run has the order of a project that
// was never tested, and Chaos gives the files of a job in that order.
function keepOrder() {
  const { sequence } = vitest.config;
  sequence.sequencer = class extends sequence.sequencer {
    async sort(specs) {
      if (current?.files) return specs;
      // vitest 4 sorts by size, and only looks at that in the runs of its own command.
      await vitest.cache.stats?.populateStats?.(vitest.config.root, specs);
      return super.sort(specs);
    }
  };
  const { cache } = vitest;
  // vitest 4, and then 5.
  cache.results?.cache?.clear();
  if (cache.results) {
    cache.results.updateResults = () => {};
    cache.results.writeToCache = async () => {};
  }
  if (cache._update) cache._update = async () => {};
  if (cache.getTestSpecificationResult) cache.getTestSpecificationResult = () => undefined;
}

// The plugins of Vite and vitest, which make the same of the same file. Others can look at the
// time or at another file, and so can a transform of their own in an option of these.
const OWN_PLUGINS = new Set(
  `alias commonjs vitest builtin:oxc-runtime builtin:vite-json builtin:vite-alias builtin:vite-resolve
  vite:asset vite:asset-import-meta-url vite:build-html vite:build-metadata
  vite:bundled-dev-client-imports vite:client-inject vite:css vite:css-analysis vite:css-post
  vite:data-uri vite:define vite:dynamic-import-vars vite:esbuild vite:forward-console
  vite:html-inline-proxy vite:import-analysis vite:import-glob vite:json
  vite:modulepreload-polyfill vite:optimized-deps vite:oxc vite:pre-alias vite:resolve
  vite:resolve-builtin vite:resolve-builtin:get-environment vite:resolve-dev vite:wasm-fallback
  vite:wasm-helper vite:watch-package-data vite:worker vite:worker-import-meta-url
  vitest:automock vitest:browser:loader vitest:browser:loader:post vitest:capture-raw-test-config
  vitest:config vitest:config:append vitest:config:cli vitest:config:server
  vitest:config:server-defaults vitest:coverage-transform vitest:css-disable
  vitest:css-empty-post vitest:environments-module-runner vitest:meta-env-replacer vitest:mocks
  vitest:normalize-optimizer vitest:normalize-url vitest:resolve-builtin vitest:resolve-core
  vitest:resolve-root vitest:ssr-module-runner-fixer vitest:test-config
  vitest:ui-injector`.split(/\s+/),
);
// An import with a name that is not just text can stand for all files that fit.
const CHOOSES = /\bimport\s*\(\s*(?:\/\*[^]*?\*\/\s*)*(?!["'\s])|\bimport\.meta\.glob/;

// Each session would compile everything again. vitest can keep that in a folder, here one of the
// audit. The name of what it keeps has the text of the file in it, so a file with other switches
// is another one. What else can make a difference is not kept, or is put in the name.
// False when this vitest does it in a way that is not known here.
function keepModules(cache) {
  // Older ones have nothing like it.
  if (!cache) return true;
  const original = cache.generateCachePath;
  if (!original || !cache.saveMemoryCache) return false;
  const settings = new Map();
  const settingsOf = (config, vite) => {
    if (!settings.has(config)) settings.set(config, describeSettings(config, vite));
    return settings.get(config);
  };
  cache.generateCachePath = function (config, environment, id, text) {
    const never = () => {
      this.saveMemoryCache(environment, id, null);
      return null;
    };
    const made = settingsOf(config, environment.config);
    // With a mutant that was on while the config loaded, that can be another config.
    if (made === undefined || start.active !== 0) return never();
    // What vitest loads in its own process, such as a global setup. vitest 4 reads that back as
    // bytes, and then ends by the first error that comes with a place in the code.
    if (environment.name === "__vitest__") return never();
    if (!/\.(?:[cm]?[jt]sx?|json)$/.test(id) || CHOOSES.test(text)) return never();
    const found = original.call(this, config, environment, id, `${text}\n${made}`);
    // A mutant can make files, and then an import leads somewhere else.
    if (found && current?.active && !existsSync(found)) return never();
    return found;
  };
  return true;
}

// What decides how a file is compiled, and `undefined` when that cannot be told.
function describeSettings(config, vite) {
  if (!vite.plugins.every((plugin) => OWN_PLUGINS.has(plugin.name))) return;
  let isPlain = true;
  const { define, oxc, esbuild, json, resolve, env, mode, assetsInclude } = vite;
  const all = { define, oxc, esbuild, json, resolve, env, mode, assetsInclude, own: config.defines };
  const text = stringify(all, (name, value) => {
    if (typeof value === "function" && name !== "assetsInclude") isPlain = false;
    return value instanceof RegExp ? String(value) : value;
  });
  return isPlain ? text : undefined;
}

// Where `import "vitest"` in the project leads.
function vitestFolder() {
  for (let at = start.root; ; at = path.dirname(at)) {
    const found = path.join(at, "node_modules/vitest");
    if (existsSync(path.join(found, "package.json"))) return realpathSync(found);
    if (at === path.dirname(at)) throw new Error(`vitest is not in ${start.root}`);
  }
}

// Writes the runner for the projects that have this one, or none, and gives its path.
const written = new Map();
function writeRunner(installed, own) {
  if (written.has(own)) return written.get(own);
  const index = path.join(installed, "dist/index.js");
  // Before 4.1 the runner of vitest had a place and a name of its own.
  const isOld = !/\bas TestRunner\b/.test(readFileSync(index, "utf8"));
  const base = own ?? (isOld ? path.join(installed, "dist/runners.js") : index);
  const exported = own ? "default" : isOld ? "VitestTestRunner" : "TestRunner";
  const text = [
    runtime,
    `import { withChaos } from ${stringify(path.join(here, "vitest_runner.mjs"))};`,
    `import { ${exported} as Base } from ${stringify(base)};`,
    "export default withChaos(Base);",
  ].join("\n");
  // The same one for every session, so that what vitest has compiled fits the next one too.
  const name = createHash("sha256").update(text).digest("hex").slice(0, 16);
  const file = path.join(here, `runner-${name}.mjs`);
  if (!existsSync(file)) {
    const whole = path.join(folder, `runner-${name}.mjs`);
    writeFileSync(whole, text);
    renameSync(whole, file);
  }
  written.set(own, file);
  return file;
}

// Tells Chaos about each test as it ends, and ends the run when a whole file fails.
const reporter = {
  onTestModuleStart(module) {
    current?.order.push(fileKey(module.project.name, module.moduleId));
  },
  onTestCaseResult(test) {
    if (!current) return;
    const entry = toResult(test.module, test.project, test.task);
    if (entry.state === "passed" || entry.state === "failed") send({ test: entry });
  },
  onTestModuleEnd(module) {
    if (current?.bail && module.state() === "failed" && !vitest.isCancelling) {
      vitest.cancelCurrentRun("test-failure").catch(() => {});
    }
  },
};

function toResult(module, project, task) {
  const names = testsOf(module.task).find((test) => test.task === task);
  return resultOf(module, project, names);
}

// `passed`, `failed`, `skipped`, or `unfinished` when it was not run to its end.
function resultOf(module, project, { task, names, nth }) {
  const result = task.result;
  const states = { pass: "passed", fail: "failed", skip: "skipped", todo: "skipped" };
  const left = task.mode === "skip" || task.mode === "todo" ? "skipped" : "unfinished";
  return {
    id: { project: project.name, file: module.moduleId, names, nth, task: task.id },
    state: states[result?.state] ?? left,
    millis: Math.round(result?.duration ?? 0),
    message: result?.state === "fail" ? short(result.errors?.map((e) => e.message).join("\n")) : "",
  };
}

const key = (spec) => fileKey(spec.project.name, spec.moduleId);

// The test files to begin with, and what is left out and why. `unsure` has those that may not
// load the audited file.
async function choose(files) {
  const notes = [];
  const all = [];
  const left = new Map();
  // Each can be a folder too.
  const isIn = (file, asked) => file === asked || file.startsWith(asked + path.sep);
  for (const spec of await vitest.globTestSpecifications()) {
    if (files && !files.some((asked) => isIn(spec.moduleId, asked))) continue;
    if (POOLS.includes(spec.pool)) {
      all.push(spec);
      continue;
    }
    const of = stringify([spec.project.name, spec.pool]);
    left.set(of, (left.get(of) ?? 0) + 1);
  }
  for (const [of, count] of left) {
    const [name, pool] = parse(of);
    const why = {
      browser: "run in a browser",
      typescript: "only check types",
    };
    const what = why[pool] ?? `run in the pool "${pool}", which Chaos does not know`;
    const where = name ? ` of the vitest project "${name}"` : "";
    notes.push(`${count} test file${count === 1 ? "" : "s"}${where} left out: they ${what}.`);
  }
  for (const file of files ?? []) {
    const known = all.some((spec) => isIn(spec.moduleId, file)) || left.size > 0;
    if (!known) notes.push(`vitest has no test file ${file}.`);
  }
  if (files) return { all, chosen: all, unsure: new Set(), notes };
  const { config } = vitest;
  config.related = [start.audited];
  const related = new Set((await vitest.getRelevantTestSpecifications()).map(key));
  config.related = undefined;
  const graphs = new Map();
  for (const { project } of all) {
    if (graphs.has(project)) continue;
    const graph = new Graph(project);
    await graph.addSetup();
    graphs.set(project, graph);
  }
  const chosen = [];
  const unsure = new Set();
  for (const spec of all) {
    const graph = graphs.get(spec.project);
    const found = related.has(key(spec)) ? "loads" : await graph.look(spec.moduleId);
    if (found === "nothing" && !isShared(spec.project)) continue;
    chosen.push(spec);
    if (found !== "loads") unsure.add(key(spec));
  }
  for (const spec of chosen) {
    const { context, denies } = await graphs.get(spec.project).module(spec.moduleId);
    if (context) {
      notes.push(
        `${spec.moduleId} runs code in a context of its own (node:vm). Where that is the code ` +
          `of ${start.audited}, no change is switched on in there and nothing is noticed.`,
      );
    }
    if (denies) {
      notes.push(
        `${spec.moduleId} starts Node with --permission. Where that may not read and write in ` +
          "the cache folder of Chaos, what it does with a change is not noticed.",
      );
    }
  }
  // Nothing in the source says who uses it, so ask all of them.
  if (chosen.length === unsure.size) {
    return { all, chosen: all, unsure: new Set(all.map(key)), notes };
  }
  return { all, chosen, unsure, notes };
}

// Files that share a process see what the others have done to it.
const isShared = (project) => project.config.isolate === false;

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
// A module that a plugin makes up, and which is in no file. vite has some of its own.
const MADE_UP = /^\/@id\/(?!(?:__x00__)?(?:vite|rolldown|commonjs|node:|bun:))/;
// Code that runs another text in a scope of its own, where the helper cannot get to.
const CONTEXT = /["'`](?:node:)?vm["'`]|\brunIn(?:New)?Context\b/;
const DENIES = /--(?:experimental-)?permission\b/;

function anyOf(...patterns) {
  return new RegExp(patterns.map((pattern) => pattern.source).join("|"));
}

// What the modules of a project load, as far as their source tells. This finds what `related`
// does not: a setup file, `vi.importActual` in vitest 4, `createRequire` and other programs.
class Graph {
  constructor(project) {
    this.project = project;
    this.server = project.vite.environments.ssr;
    this.modules = new Map();
    this.setup = "nothing";
    const { name } = path.parse(start.audited);
    const literal = name.replace(/[^\w]/g, "\\$&");
    this.mention = new RegExp(`["'\`/]${literal}(?:\\.[cm]?[jt]sx?)?["'\`]`);
  }

  // What every test file of the project has with it.
  async addSetup() {
    const { config } = this.project;
    const files = [...config.setupFiles, ...(config.snapshotSerializers ?? [])];
    for (const file of [config.environment, config.diff]) {
      if (typeof file === "string") files.push(file);
    }
    const local = files.filter((file) => /^[./]/.test(file));
    const inside = (file) => path.resolve(config.root, file);
    for (const file of local) this.setup = strongest(this.setup, await this.look(inside(file)));
    // A test can use what a global setup has made without a trace of that in its source.
    for (const file of config.globalSetup ?? []) {
      const found = await this.look(inside(file));
      if (found !== "nothing") this.setup = strongest(this.setup, "unsure");
    }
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

  async read(file) {
    if (!existsSync(file)) return { loads: [], blind: false };
    const code = await this.server.transformRequest(file).catch(() => null);
    const loads = [];
    const deps = [...(code?.deps ?? []), ...(code?.dynamicDeps ?? [])];
    for (const dep of deps) {
      const inside = path.join(this.project.config.root, dep);
      loads.push((dep.startsWith("/@fs/") ? dep.slice(4) : inside).replace(/\?.*$/, ""));
    }
    const named = [];
    const text = readFileSync(file, "utf8");
    const rest = text.replace(NAMED, (_, quote, name) => {
      named.push(name);
      return "";
    });
    const quoted = rest.replace(/^\s*(?:import|export)\b.*$/gm, "");
    const isMadeUp = deps.some((dep) => MADE_UP.test(dep));
    let blind = !code || isMadeUp || BLIND.test(rest) || this.mention.test(quoted);
    for (const name of named) {
      if (/^(?!file:)[a-z][\w+.-]+:/i.test(name)) continue;
      const found = await this.server.pluginContainer.resolveId(name, file).catch(() => null);
      if (found?.id) loads.push(found.id.replace(/\?.*$/, ""));
      else blind = true;
    }
    const context = CONTEXT.test(text) && this.mention.test(text);
    return { loads, blind, context, denies: DENIES.test(text) };
  }
}

const strongest = (a, b) => ["loads", "unsure", "nothing"].find((one) => one === a || one === b);

const linesOf = (file) => (existsSync(file) ? readFileSync(file, "utf8").split("\n") : []);

// What another process or thread has written down: see `join` in `chaos_runtime.js`.
function readLines(file) {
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

// What was in the temporary folder before any test ran, so also what the config has put there.
const temporary = os.tmpdir();
let keptTemporary;

// A test can find there what an earlier mutant has made it write. With a global setup each mutant
// has a session of its own, and what that setup is using has to stay.
function emptyTemporary() {
  if (hasSetup() || !realpathSync(temporary).startsWith(folder)) return;
  const all = () => readdirSync(temporary, { recursive: true }).map(String);
  // vitest has files of its own in there, which it writes once.
  const own = [vitest, ...vitest.projects].flatMap((one) => [one._tmpDir, one.tmpDir]);
  const isOwn = (name) =>
    own.some((one) => one && path.join(temporary, name, path.sep).startsWith(one + path.sep));
  if (!keptTemporary) {
    keptTemporary = new Set(all());
    return;
  }
  for (const name of all()) {
    if (keptTemporary.has(name) || isOwn(name)) continue;
    try {
      rmSync(path.join(temporary, name), { recursive: true, force: true });
    } catch (error) {
      console.error(error);
    }
  }
}

const everyProject = () =>
  [...new Set([vitest.getRootProject?.(), ...vitest.projects])].filter(Boolean);
const hasSetup = () => everyProject().some((one) => one.config.globalSetup?.length > 0);

// The global setup before the first run, so that Chaos can tell what that makes from what the
// tests make. One that fails does so again in the run, which is where vitest says it.
async function setUp() {
  if (!hasSetup()) return { setup: false };
  const specs = await vitest.globTestSpecifications();
  for (const project of new Set(specs.map((spec) => spec.project))) {
    try {
      await project._initializeGlobalSetup?.();
    } catch {
      project._globalSetups = undefined;
    }
  }
  return { setup: true };
}

// What `vitest run` does after the last test. Nothing can run after this.
async function tearDown() {
  const errors = [];
  if (!teardownCounts || vitest.config.dangerouslyIgnoreUnhandledErrors) return errors;
  const work = async () => {
    for (const project of everyProject().reverse()) {
      try {
        await project._teardownGlobalSetup?.();
      } catch (error) {
        errors.push({ name: "the teardown of the global setup", message: said(error).message });
      }
      // `close` would do it again.
      project._globalSetups = [];
    }
  };
  // vitest waits this long, and then ends as if nothing had failed.
  let timer;
  const time = new Promise((ok) => (timer = setTimeout(ok, vitest.config.teardownTimeout)));
  await Promise.race([work(), time]);
  clearTimeout(timer);
  return errors;
}

const both = (list, set) => [...new Set([...list, ...set])];

// `vitest run` does the global setup of every project with a test file, and a test can use that of
// another project. vitest itself does those of `specs`, and then an error ends the run.
let projects;
async function setUpOthers(specs) {
  if (vitest.projects.length < 2) return;
  projects ??= new Set((await vitest.globTestSpecifications()).map((spec) => spec.project));
  for (const project of projects) {
    if (specs.some((spec) => spec.project === project)) continue;
    await project._initializeGlobalSetup?.().catch((error) => console.error(error));
  }
}

// Runs these files. `files` says which tests of each, with the key of the file, and is not there
// in a first run. With `doubtful`, a file that gives no record is lost, and that is no error.
async function run(specs, { active, loading, bail, files, doubtful, last }) {
  const job = { active, loading, bail, files: files ?? {}, worker: start.worker };
  Object.assign(job, { reached: reachedPath, now: nowPath, audited: start.audited });
  rmSync(reachedPath, { recursive: true, force: true });
  mkdirSync(reachedPath);
  Object.assign(job, { outside: [start.active, outsidePath] });
  // The runner writes there what is on, once a worker is there.
  noTestRuns();
  vitest.provide("__chaos", job);
  // Results of an earlier run would be counted again.
  vitest.state.filesMap.clear();
  vitest.state.idMap.clear();
  // What was on from the start can have been reached long ago.
  if (start.active === 0) helper.met = false;
  else if (helper.met) noteMet();
  helper.active = active || start.active;
  emptyTemporary();
  current = { active, files, bail, order: [] };
  const { order } = current;
  let outcome = { testModules: [], unhandledErrors: [] };
  let teardown = [];
  stoppedBy = undefined;
  try {
    await setUpOthers(specs);
    if (specs.length > 0) outcome = await vitest.runTestSpecifications(specs);
    // Until here the last worker can still be ending.
    await vitest.pool?.close?.();
    const isRed = outcome.unhandledErrors.length > 0 ||
      outcome.testModules.some((module) => module.state() === "failed");
    if (last && !isRed) teardown = await tearDown();
  } finally {
    current = undefined;
    helper.active = start.active;
  }
  const place = (module) => {
    const at = order.indexOf(fileKey(module.project.name, module.moduleId));
    return at === -1 ? order.length : at;
  };
  const modules = [...outcome.testModules].sort((a, b) => place(a) - place(b));
  const result = { tests: [], errors: [], files: [], lost: [] };
  const away = outside();
  let met = helper.met || away.met;
  for (const module of modules) {
    const { project, moduleId, task } = module;
    const started = readLines(path.join(reachedPath, task.id));
    const record = task.meta?.__chaos;
    met ||= started.met || record?.met === true;
    const stopped = vitest.isCancelling && !record?.complete;
    // Without the record nobody knows what the tests of this file have reached. vitest can
    // fail a file before anything in it runs, and then there is none.
    const failed = module.state() === "failed";
    const isOver = record?.complete || task.mode !== "run" || failed;
    const isLost = !isOver && !stopped;
    if (isLost && !doubtful && outcome.unhandledErrors.length === 0) {
      throw new Error(`vitest gave no record of ${moduleId}`);
    }
    if (isLost) result.lost.push({ project: project.name, file: moduleId });
    const choice = files?.[fileKey(project.name, moduleId)] ?? {};
    const only = choice.only && new Set(choice.only);
    const skip = new Set(choice.skip?.map(keyOf));
    for (const test of testsOf(task)) {
      if (only ? !only.has(test.task.id) : skip.has(test.key)) continue;
      const one = resultOf(module, project, test);
      const ran = one.state === "passed" || one.state === "failed";
      // After the first failure the others are left out.
      if (vitest.isCancelling && !ran) continue;
      const reached = test.task.meta?.__chaos?.reached;
      if (one.state === "passed" && !reached && !isLost && !doubtful) {
        throw new Error(`vitest gave no record of "${test.names.join(" > ")}" in ${moduleId}`);
      }
      if (isLost && !files) one.state = "unfinished";
      result.tests.push({ ...one, reached: reached ?? [] });
    }
    for (const suite of [module, ...module.children.allSuites()]) {
      for (const error of suite.errors()) {
        result.errors.push({ ...said(error), file: moduleId, project: project.name });
      }
    }
    result.files.push({
      project: project.name,
      file: moduleId,
      shared: isShared(project),
      loading: both(record?.loading ?? [], started.ids),
      tokens: both(record?.tokens ?? [], started.tokens),
      others: record?.others ?? [],
    });
  }
  const ignored = vitest.config.dangerouslyIgnoreUnhandledErrors;
  const unhandled = ignored ? [] : outcome.unhandledErrors.map(said);
  unhandled.push(...teardown);
  const failed = [result.errors, unhandled, result.tests.filter((test) => test.state === "failed")];
  // vitest tells nothing of tests that all fail at the same moment when that ends the run.
  const cut = vitest.isCancelling && failed.every((list) => list.length === 0);
  const { ids, tokens } = away;
  return { ...result, signal: stoppedBy, unhandled, met, cut, outside: { ids, tokens } };
}

function outside() {
  const started = readLines(outsidePath);
  return {
    ids: both(helper.loading, started.ids),
    tokens: both(helper.tokens, started.tokens),
    met: started.met,
  };
}

const PARTS = ["tests", "errors", "unhandled", "files", "lost"];

// How many files may run only because nobody knows better. Each takes a new worker, so about a
// quarter of a second and the time of its tests: for this many half a minute, once in an audit.
const EXTRA_FILES = 100;
// How many files a note names.
const NAMES = 10;

// Runs the files that load the audited file for sure, and gives the others in `rest`: first those
// of which the source does not tell, then, when there are few, those that do not seem to. Chaos
// asks for these one by one, so that one that hangs or breaks is left out alone.
async function firstRun({ files, part: [number, count] }) {
  const { all, chosen, unsure, notes } = await choose(files);
  const job = { active: 0, loading: false, bail: 0 };
  // Files that share a process can only run together.
  const isDoubtful = (spec) => unsure.has(key(spec)) && !isShared(spec.project);
  const likely = chosen.filter(isDoubtful);
  const others = all.filter((spec) => !chosen.includes(spec));
  // Several sessions can share the files. Those that share a process have to stay together.
  const isMine = (spec, at) => (isShared(spec.project) ? 0 : at % count) === number;
  const sure = chosen.filter((spec) => !isDoubtful(spec));
  const result = await run(sure.filter(isMine), job);
  const rest = [];
  if (result.outside.tokens.length > 0) {
    // What loads it in this process can be a server that any test talks to.
    const more = await run([...likely, ...others].filter(isMine), job);
    result.signal ??= more.signal;
    for (const part of PARTS) result[part].push(...more[part]);
    result.outside = more.outside;
  } else {
    dropOthers(result, unsure);
    const extra = others.length <= EXTRA_FILES ? others : [];
    for (const spec of [...likely, ...extra].filter(isMine)) {
      const { project, moduleId } = spec;
      rest.push({ project: project.name, file: moduleId, likely: likely.includes(spec) });
    }
    if (extra.length < others.length) {
      const names = others.slice(0, NAMES).map((spec) => spec.moduleId);
      const more = others.length > NAMES ? ` and ${others.length - NAMES} more` : "";
      notes.push(
        `${others.length} of ${all.length} test files did not run, because nothing in their ` +
          `source leads to ${start.audited}: ${names.join(", ")}${more}. One that reaches it ` +
          "through a package or a server can be among them. Then name the test files in the " +
          '"tests" setting, and exactly those run.',
      );
    }
  }
  for (const { file } of result.lost) {
    notes.push(`The tests of ${file} are not used: their process ended before they did.`);
  }
  const globalSetup = hasSetup();
  if (globalSetup) {
    notes.push(
      "The project has a global setup. What a test changes in there could still be there for " +
        "the next mutant, so each gets a new session of vitest, which takes longer.",
    );
  }
  const copies = both(result.files.flatMap((file) => file.others), []);
  return { ...result, others: copies, globalSetup, notes, rest };
}

// The teardown after a first run: what fails without a mutant, and what only that comes by.
async function lastErrors() {
  const errors = await tearDown();
  const { ids, tokens } = outside();
  return { errors, outside: { ids, tokens } };
}

async function runExtra({ project, file }) {
  return run([specOf(project, file)], { active: 0, loading: false, bail: 0, doubtful: true });
}

// Leaves out the files that only ran because they share a process with others, when none of those
// has loaded the audited file.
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
  result.files = result.files.filter((file) => !drop.has(of(file)));
  result.tests = result.tests.filter((test) => !drop.has(of(test.id)));
  result.errors = result.errors.filter((error) => !drop.has(of(error)));
  result.lost = result.lost.filter((file) => !drop.has(of(file)));
}

function specOf(name, file) {
  const project = vitest.projects.find((project) => project.name === name);
  if (!project) throw new Error(`vitest has no project "${name}"`);
  return project.createSpecification(file);
}

async function runJob(job) {
  const specs = job.specs.map(({ project, file }) => specOf(project, file));
  const files = Object.fromEntries(
    job.specs.map(({ project, file, only, skip }) => [fileKey(project, file), { only, skip }]),
  );
  return run(specs, { ...job, files });
}

async function answer(request) {
  if (request.close) {
    await vitest?.close();
    process.exit(0);
  }
  try {
    const { first, extra } = request;
    const result = await (request.set_up
      ? setUp()
      : request.tear_down
        ? lastErrors()
        : first
          ? firstRun(first)
          : extra
            ? runExtra(extra)
            : runJob(request.run));
    send({ result });
  } catch (error) {
    send({ failed: describe(error) });
  }
}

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
