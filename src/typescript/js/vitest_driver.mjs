// The Node process of a session: keeps vitest loaded and runs chosen tests with a chosen mutant.
// `session.rs` is the other side of the connection and describes the messages.
//
// Between two runs this process stays, with the Vite server and what it has compiled, and so
// does what the global setup of the project has made. The rest is new: vitest starts another
// process, thread or context for every run, with `isolate: false` as well, and `run` waits
// until the old ones are gone. The order of the files is that of the first run.
import { ChildProcess } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, realpathSync, renameSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import {
  FileGraph,
  both,
  checkFound,
  describe,
  filesLeftOut,
  firstRun,
  noTestFile,
  folder,
  helper,
  here,
  lastErrors,
  noTestRuns,
  notesOn,
  noteMet,
  nowPath,
  outside,
  outsidePath,
  reachedPath,
  readLines,
  runtime,
  said,
  send,
  serve,
  short,
  skipsOf,
  start,
  strongest,
} from "./chaos_driver.mjs";
import { entryFor, isKept, keepCompiled, writeCompiled } from "./chaos_compiled.mjs";
import { Modules } from "./chaos_modules.mjs";
import { fileKey, keyOf, testsOf } from "./chaos_tests.mjs";

// A config or a global setup runs in here and can change these.
const { Date, Error, Map, Math, Object, Promise, Set } = globalThis;
const { parse, stringify } = JSON;

// The ones that start processes, threads or contexts of Node itself on this machine.
const POOLS = ["forks", "threads", "vmForks", "vmThreads"];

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
    const own = (arg) => (WORKER.test(arg) ? entryFor(arg, { here, own: folder }) : arg);
    options.args = options.args.map(own);
    this.prependOnceListener("exit", (_, signal) => {
      if (!signal || ended.has(this) || !current) return;
      stoppedBy = signals[signal];
      send({ signal: stoppedBy });
    });
  }
  return spawn.call(this, options);
};

let vitest;
// The state of the copy can come of a global setup, and another config can have another one.
const state = [start.state, start.root, start.config].join(" ");
const compiled = new Modules({ ...start, state, folder, here });
let current;
// Whether `vitest run` fails when the teardown of a global setup does. vitest 4 only prints it.
let teardownCounts;

async function open() {
  keepCompiled(start.compiled);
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
  const create = (kept) => createVitest("test", {
    ...(major >= 5 ? kept : { experimental: kept }),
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
  if (!compiled.keep(vitest._fsCache ?? vitest.cache?._modules)) {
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
  // Which modules Node loads itself, and for which a hook of a plugin is there.
  const { seeAll } = createRequire(import.meta.url)("./chaos_patterns.cjs").placesOf(start);
  for (const { config, vite } of everyProject()) {
    seeAll(config.server?.deps);
    for (const plugin of vite.config.plugins) {
      for (const hook of ["resolveId", "load", "transform"]) seeAll(plugin[hook]?.filter);
    }
  }
  compiled.watch(vitest, everyProject());
  keepOrder();
  const own = [vitest, ...vitest.projects].flatMap((one) => [one._tmpDir, one.tmpDir]);
  writeCompiled();
  return { setup: hasSetup(), own: own.filter((one) => typeof one === "string") };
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
  // One that skips itself is `pending` and can say why. vitest does not tell `skipIf` from `skip`.
  const skip = { why: String(result?.note ?? ""), always: !result?.pending };
  const isSkipped = (states[result?.state] ?? left) === "skipped" && task.mode !== "todo";
  return {
    id: { project: project.name, file: module.moduleId, names, nth, task: task.id },
    state: states[result?.state] ?? left,
    skip: isSkipped ? skip : null,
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
    if (!known) notes.push(noTestFile("vitest", file));
  }
  const missing = files ? [] : testsLeftOut();
  checkFound("vitest", { count: all.length, missing, notes, looked: howItLooks() });
  if (files) return { all, chosen: all, unsure: new Set(), notes };
  const { config } = vitest;
  config.related = [start.audited];
  // vitest 4 stops when one file does not compile, which can need a file that the tests make.
  const found = await vitest.getRelevantTestSpecifications().catch(() => []);
  const related = new Set(found.map(key));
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
    notes.push(...notesOn(spec.moduleId, await graphs.get(spec.project).module(spec.moduleId)));
  }
  // Nothing in the source says who uses it, so ask all of them.
  if (chosen.length === unsure.size) {
    return { all, chosen: all, unsure: new Set(all.map(key)), notes };
  }
  return { all, chosen, unsure, notes };
}

// Files that share a process see what the others have done to it.
const isShared = (project) => project.config.isolate === false;

// A module that a plugin makes up, and which is in no file. vite has some of its own.
const MADE_UP = /^\/@id\/(?!(?:__x00__)?(?:vite|rolldown|commonjs|node:|bun:))/;

// What the modules of a project load, as far as their source tells. This finds what `related`
// does not: a setup file, `vi.importActual` in vitest 4, `createRequire` and other programs.
class Graph extends FileGraph {
  constructor(project) {
    super();
    this.project = project;
    this.server = project.vite.environments.ssr;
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

  async read(file) {
    if (!existsSync(file)) return { loads: [], blind: false };
    const code = await this.server.transformRequest(file).catch(() => null);
    const loads = [];
    const deps = [...(code?.deps ?? []), ...(code?.dynamicDeps ?? [])];
    for (const dep of deps) {
      const inside = path.join(this.project.config.root, dep);
      loads.push((dep.startsWith("/@fs/") ? dep.slice(4) : inside).replace(/\?.*$/, ""));
    }
    const { named, ...told } = this.scan(readFileSync(file, "utf8"));
    let blind = !code || told.blind || deps.some((dep) => MADE_UP.test(dep));
    for (const name of named) {
      if (/^(?!file:)[a-z][\w+.-]+:/i.test(name)) continue;
      const found = await this.server.pluginContainer.resolveId(name, file).catch(() => null);
      if (found?.id) loads.push(found.id.replace(/\?.*$/, ""));
      else blind = true;
    }
    return { ...told, loads, blind };
  }
}

const everyProject = () =>
  [...new Set([vitest.getRootProject?.(), ...vitest.projects])].filter(Boolean);
const hasSetup = () => everyProject().some((one) => one.config.globalSetup?.length > 0);

// In the order of the config. That of the test files is another one each time.
async function projectsWithTests() {
  const specs = await vitest.globTestSpecifications();
  return vitest.projects.filter((project) => specs.some((spec) => spec.project === project));
}

// The global setup before the first run, so that Chaos can tell what that makes from what the
// tests make. One that fails does so again in the run, which is where vitest says it.
let noSetup = false;
async function setUp() {
  if (!hasSetup()) return { setup: false };
  for (const project of await projectsWithTests()) {
    try {
      await project._initializeGlobalSetup?.();
    } catch {
      project._globalSetups = undefined;
      noSetup = true;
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

// `vitest run` does the global setup of every project with a test file, and a test can use that of
// another project. vitest itself does those of `specs`, and then an error ends the run.
let projects;
async function setUpOthers(specs) {
  if (vitest.projects.length < 2) return;
  projects ??= await projectsWithTests();
  for (const project of projects) {
    if (specs.some((spec) => spec.project === project)) continue;
    await project._initializeGlobalSetup?.().catch((error) => console.error(error));
  }
}

// What fails a test besides the test itself, for the choice between two configs.
function checks() {
  const digest = (file) =>
    existsSync(file) ? createHash("sha256").update(readFileSync(file)).digest("hex") : "";
  const setups = vitest.projects.flatMap(({ name, config }) =>
    config.setupFiles
      .map((file) => path.resolve(config.root, file))
      .map((file) => ({ project: name, file, digest: digest(file) })),
  );
  return { setups, ignores_unhandled: vitest.config.dangerouslyIgnoreUnhandledErrors === true };
}

// Runs these files. `files` says which tests of each, with the key of the file, and is not there
// in a first run. With `doubtful`, a file that gives no record is lost, and that is no error.
async function run(specs, { active, loading, bail, files, doubtful, last }) {
  const job = { active, loading, bail, files: files ?? {}, worker: start.worker };
  Object.assign(job, { reached: reachedPath, now: nowPath, audited: start.audited });
  // Chaos has deleted the one of the job before, and what that left in the temporary folder.
  mkdirSync(reachedPath, { recursive: true });
  Object.assign(job, { outside: [start.active, outsidePath], keeps: isKept() });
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
  await compiled.begin(helper.active);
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
  const result = { tests: [], errors: [], files: [], lost: [], ran: [] };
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
  const told = new Set(modules.map((module) => fileKey(module.project.name, module.moduleId)));
  for (const spec of specs) {
    const one = { project: spec.project.name, file: spec.moduleId };
    const isLost = !told.has(key(spec));
    // Its process can have ended before vitest knew of it. Without an error it did not run.
    if (isLost && outcome.unhandledErrors.length > 0 && !files) result.lost.push(one);
    if (!isLost || result.lost.includes(one)) result.ran.push(one);
  }
  const ignored = vitest.config.dangerouslyIgnoreUnhandledErrors;
  // vitest notes which test file was running.
  const uncaught = (error) => ({ ...said(error), test_file: error?.VITEST_TEST_PATH });
  const unhandled = ignored ? [] : outcome.unhandledErrors.map(uncaught);
  unhandled.push(...teardown);
  const failed = [result.errors, unhandled, result.tests.filter((test) => test.state === "failed")];
  // vitest tells nothing of tests that all fail at the same moment when that ends the run.
  const cut = vitest.isCancelling && failed.every((list) => list.length === 0);
  const { ids, tokens } = away;
  return { ...result, signal: stoppedBy, unhandled, met, cut, outside: { ids, tokens } };
}

// The test files of the project in folders that the copy does not have.
function testsLeftOut() {
  const left = filesLeftOut().map((file) => path.relative(start.original, file));
  const isTest = (file) =>
    vitest.projects.some((project) =>
      project.matchesTestGlob(path.join(start.copy, file), () =>
        readFileSync(path.join(start.original, file), "utf8"),
      ),
    );
  return left.filter(isTest);
}

// The settings that say which files are tests, for a message.
function howItLooks() {
  const settings = vitest.projects.map(({ name, config }) => {
    const { dir, root, include, exclude, includeSource } = config;
    const used = { include, exclude, includeSource };
    const all = Object.entries(used).filter(([, value]) => value?.length > 0);
    const of = name ? `the project "${name}" has ` : "";
    const at = path.relative(start.copy, dir || root) || ".";
    return `${of}folder ${at}; ${all.map(([key, value]) => `${key} ${value.join(", ")}`).join("; ")}`;
  });
  return `vitest looks for them with these settings: ${settings.join(". ")}.`;
}

// The test files of the project, and what their source tells about the audited file. vitest reads
// folders and projects side by side, so its own order is another one each time. Chaos keeps
// this list for when the first run has to start again.
async function list({ files: asked }) {
  // This compiles much of what the first run needs.
  await compiled.begin(start.active);
  const { all, chosen, unsure, notes } = await choose(asked);
  const found = (spec) => (unsure.has(key(spec)) ? "unsure" : "loads");
  const files = all.map((spec) => ({
    project: spec.project.name,
    file: spec.moduleId,
    shared: isShared(spec.project),
    found: chosen.includes(spec) ? found(spec) : "nothing",
  }));
  const others = all.filter((spec) => !chosen.includes(spec));
  const skips = skipsOf(others.map((spec) => spec.moduleId), all);
  return { files, notes, skips };
}

// Whether the config lists projects and this package is in one of them: as the folder of the
// project, or with test files that are in a project of a folder above it.
async function lists(folder) {
  const listed = vitest.projects;
  if (listed.every((project) => project.isRootProject())) return { lists: false };
  const real = (file) => (existsSync(file) ? realpathSync(file) : file);
  if (listed.some((project) => real(project.config.root) === folder)) return { lists: true };
  const specs = await vitest.globTestSpecifications();
  return {
    lists: specs.some(({ project, moduleId }) => {
      const isAbove = folder.startsWith(real(project.config.root) + path.sep);
      return isAbove && moduleId.startsWith(folder + path.sep);
    }),
  };
}

function specOf(name, file) {
  const project = vitest.projects.find((project) => project.name === name);
  if (!project) throw new Error(`vitest has no project "${name}"`);
  return project.createSpecification(file);
}

async function runJob(job) {
  const files = Object.fromEntries(
    job.specs.map(({ project, file, only, each, skip }) => [
      fileKey(project, file),
      { only, each: each && Object.fromEntries(only.map((id, at) => [id, each[at]])), skip },
    ]),
  );
  return run(specsOf(job.specs), { ...job, files });
}

const specsOf = (files) => files.map(({ project, file }) => specOf(project, file));
const runFiles = (files, job) => run(specsOf(files), job);

serve(open, {
  set_up: setUp,
  tear_down: () => lastErrors(tearDown),
  list,
  lists,
  first: async (first) => {
    const result = await firstRun(first, { name: "vitest", run: runFiles, hasSetup }).catch((error) => {
      // vitest 4 throws here what the global setup has thrown, and 5 gives it as a result.
      const text = describe(error);
      throw noSetup ? Object.assign(new Error(text), { stack: text, chaos: "NoSetup" }) : error;
    });
    return { ...result, checks: checks() };
  },
  extra: (one) => runFiles([one], { active: 0, loading: false, bail: 0, doubtful: true }),
  run: runJob,
  close: () => vitest?.close(),
});
