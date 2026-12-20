// The Node process of a session with jest. It reads the config, knows the test files, does the
// global setup, and starts another process for each test file that runs: `jest_worker.cjs`.
// `session.rs` is the other side of the connection and describes the messages.
//
// Only this process stays between two runs, and no test runs in here. So what one mutant does to
// modules, mocks, timers and globals is gone before the next. Chaos puts back the files.
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { serialize } from "node:v8";
import { Copy } from "./chaos_copy.mjs";
import {
  FileGraph,
  both,
  checkFound,
  filesLeftOut,
  firstRun,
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
  refusal,
  runtime,
  said,
  send,
  serve,
  skipsOf,
  start,
  strongest,
} from "./chaos_driver.mjs";
import { fileKey } from "./chaos_tests.mjs";

// A config or a global setup runs in here and can change these.
const { Error, Map, Object, Promise, Set, clearTimeout, setTimeout } = globalThis;
const { parse, stringify } = JSON;
const { signals } = os.constants;

const WORKER = path.join(here, "jest_worker.cjs");
const TRANSFORM = path.join(here, "jest_transform.cjs");
// How long a first run waits for a process that has ended its tests and does not end itself.
const STAY_TIME = 5000;

const copy = new Copy(start.copy);
const { placesOf } = createRequire(import.meta.url)("./chaos_patterns.cjs");
const places = placesOf(start);

let installed;
let globalConfig;
// Each with its `name`, its `config`, what jest knows of its files, and its `tests`.
let projects = [];
// Why test files are left out, and how many.
const left = new Map();
// Whether plain jest would run the tests in its own process. An error that comes when they are
// over then fails the run, and so does a process that never ends.
let inBand = false;
// Where a worker reads what is the same for all of them.
const setupPath = path.join(folder, "worker");
// What is compiled goes to the folder of all sessions, or to that of this one.
let kept;

const fromJest = (name) => {
  const loaded = createRequire(installed.core)(name);
  return loaded.__esModule && loaded.default ? loaded.default : loaded;
};
const allOf = (name) => createRequire(installed.core)(name);

// Where `jest` in the project leads.
function findJest() {
  for (let at = start.root; ; at = path.dirname(at)) {
    const found = path.join(at, "node_modules/jest/package.json");
    if (existsSync(found)) {
      const manifest = realpathSync(found);
      const core = createRequire(manifest).resolve("@jest/core");
      return { folder: path.dirname(manifest), core };
    }
    if (at === path.dirname(at)) throw new Error(`jest is not in ${start.root}`);
  }
}

// What the command in the `test` script of the project says, without what is not for Chaos: which
// tests to run, what to report, and how to go on.
const NOT_OURS = `bail changedFilesWithAncestor changedSince collectCoverageFrom collectTests
  coverageDirectory coverageReporters coverageThreshold errorOnSnapshot findRelatedTests json
  lastCommit listTests onlyChanged onlyFailures outputFile reporters shard showConfig
  testResultsProcessor`.split(/\s+/);

async function open() {
  installed = findJest();
  // As its command does.
  process.env.NODE_ENV ??= "test";
  const command = path.join(installed.folder, "bin/jest.js");
  process.argv = [process.argv[0], command, ...start.arguments];
  const { buildArgv } = createRequire(command)("../build/index.js");
  const argv = await buildArgv(start.arguments);
  // Then what stands after the options are not patterns for test files.
  if (argv.findRelatedTests) argv._ = [];
  for (const name of NOT_OURS) delete argv[name];
  Object.assign(argv, {
    config: start.config ?? undefined,
    cacheDirectory: path.join(folder, "cache"),
    collectCoverage: false,
    coverage: false,
    updateSnapshot: false,
    watch: false,
    watchAll: false,
    watchman: false,
  });
  // Without one of the user it is another each time, and so is the order that it decides.
  argv.seed ??= 1;
  const listed = argv.projects?.length > 0 ? argv.projects : [process.cwd()];
  const read = await allOf("jest-config").readConfigs(argv, listed);
  places.install();
  globalConfig = { ...read.globalConfig, bail: 0, collectCoverage: false, reporters: [] };
  const isAsked = chooseProjects(argv);
  const configs = read.configs.filter(isAsked);
  const names = nameAll(configs);
  for (const [at, config] of configs.entries()) projects.push(await readProject(config, names[at]));
  const count = projects.reduce((sum, { tests }) => sum + tests.length, 0) +
    [...left.values()].reduce((sum, one) => sum + one, 0);
  const { detectOpenHandles, forceExit, maxWorkers, runInBand } = globalConfig;
  const alone = runInBand || detectOpenHandles || maxWorkers <= 1 || count === 1;
  inBand = alone && !forceExit;
  if (count === 1 && globalConfig.verbose !== false) globalConfig.verbose = true;

  // What the config has made is there from now on, and another session need not have that.
  await copy.settle();
  const isShared = !copy.isChanged && start.active === 0;
  const audited = createHash("sha256").update(readFileSync(start.audited)).digest("hex");
  kept = { folder: start.modules, state: `${start.state} ${audited}` };
  if (!isShared) keepAlone();

  const runners = {};
  for (const { config } of projects) runners[config.runner] = !isPlainRunner(config.runner);
  for (const { name, read } of projects) {
    const where = functionIn(read);
    if (!where) continue;
    const of = name ? ` of the jest project "${name}"` : "";
    throw refusal(
      `${where} in the jest config${of} is a function. Chaos runs each test file in a process of ` +
      "its own, and no function can be given to another process. Put it in a file, and name that " +
      "file in the config.",
    );
  }
  // As jest gives it to its own workers, so a RegExp stays one.
  writeFileSync(setupPath, serialize({
    core: installed.core,
    copy: start.copy,
    original: start.original,
    command,
    args: start.arguments,
    helper: runtime,
    globalConfig: parse(stringify(globalConfig)),
    runners,
    early: [...new Set(projects.flatMap(({ config }) => earlyOf(config)))],
    projects: projects.map(({ config, context }) => ({
      config,
      moduleMap: context.moduleMap.toJSON(),
    })),
  }));
  return { setup: hasSetup(), own: [] };
}

// Where a function stands in the settings of a project, as someone would write it.
function functionIn(value, where = "", met = new Set()) {
  if (typeof value === "function") return where;
  if (typeof value !== "object" || value === null || met.has(value)) return undefined;
  met.add(value);
  for (const [key, inner] of Object.entries(value)) {
    let place = /^\w+$/.test(key) ? `${where}.${key}` : `${where}[${stringify(key)}]`;
    if (!where) place = key;
    if (Array.isArray(value)) place = `${where}[${key}]`;
    // jest has made a list of these, with the pattern in front.
    const isPaired = where === "transform" || where === "moduleNameMapper";
    const found = isPaired
      ? functionIn(inner[2], `${where}[${stringify(inner[0])}][1]`, met)
      : functionIn(inner, place, met);
    if (found) return found;
  }
  return undefined;
}

// From now on this session shares nothing that it compiles.
function keepAlone() {
  kept.folder = path.join(folder, "compiled");
  mkdirSync(kept.folder, { recursive: true });
}

function chooseProjects({ selectProjects, ignoreProjects }) {
  const nameOf = (config) => config.displayName?.name;
  return (config) =>
    !(selectProjects?.length > 0 && !selectProjects.includes(nameOf(config))) &&
    !ignoreProjects?.includes(nameOf(config));
}

// A name for each project that no other has. jest itself asks for none.
function nameAll(configs) {
  const inside = (config) => path.relative(start.root, config.rootDir) || ".";
  const names = configs.map((config) => config.displayName?.name ?? "");
  if (configs.length < 2) return names;
  const isDouble = (name, all) => name === "" || all.filter((one) => one === name).length > 1;
  const longer = names.map((name, at) =>
    isDouble(name, names) ? [name, inside(configs[at])].filter(Boolean).join(" in ") : name,
  );
  return longer.map((name, at) => (isDouble(name, longer) ? `${name} (${at + 1})` : name));
}

const isOwn = (file, name) =>
  realpathSync(file) === realpathSync(createRequire(installed.core).resolve(name));
const isPlainRunner = (file) => isOwn(file, "jest-runner");

// Whether Chaos knows how this project runs its tests: with the runner of jest or one that
// extends it, and with jest-circus.
function unknownPart(config) {
  const Own = fromJest("jest-runner");
  let runner;
  try {
    const loaded = createRequire(installed.core)(config.runner);
    runner = loaded.default ?? loaded;
  } catch {
    return `the runner ${config.runner}`;
  }
  if (runner !== Own && !(runner.prototype instanceof Own)) return `the runner ${config.runner}`;
  const isCircus = /[\\/]jest-circus[\\/]/.test(config.testRunner);
  return isCircus ? undefined : `the test runner ${config.testRunner}`;
}

async function readProject(read, name) {
  const real = read.transform.map(([pattern, file, options]) => [pattern, file, options ?? {}]);
  const config = places.marked({
    ...read,
    cache: false,
    collectCoverage: undefined,
    runtime: WORKER,
    transform: real.map(([pattern, file, options]) => [
      pattern,
      TRANSFORM,
      { real: file, options, config: { ...read, cache: false, transform: real } },
    ]),
  });
  const Runtime = fromJest("jest-runtime");
  await allOf("jest-resolve").preloadResolver?.(config.resolver);
  const context = await Runtime.createContext(config, {
    console,
    maxWorkers: 1,
    watch: false,
    watchman: false,
  });
  const tests = (await testsIn(config, context, context.hasteFS.getAllFiles())).sort();
  const unknown = tests.length > 0 && unknownPart(config);
  if (!unknown) return { name, read, config, context, tests };
  const what = `${name ? ` of the jest project "${name}"` : ""} left out: they use ${unknown}`;
  left.set(what, (left.get(what) ?? 0) + tests.length);
  return { name, read, config, context, tests: [] };
}

// Those of `files` that are test files. jest decides that by whole paths, so it gets the paths
// that they have in the project.
async function testsIn(config, context, files) {
  const { SearchSource } = allOf("@jest/core");
  const original = places.searched(config);
  const hasteFS = { getAllFiles: () => files.map(places.toOriginal) };
  const source = new SearchSource({ ...context, config: original, hasteFS });
  const found = await source.getTestPaths(globalConfig, original);
  return found.tests.map((test) => places.toCopy(test.path));
}

// What a worker can load before it knows what to run: nothing that a test can change.
function earlyOf(config) {
  const own = [config.testEnvironment, config.testRunner];
  return own.filter((file) => /[\\/]node_modules[\\/]/.test(file));
}

// ---- The global setup -----------------------------------------------------------------------

const HOOKS = ["globalSetup", "globalTeardown"];
const used = () => projects.filter(({ tests }) => tests.length > 0);
const hasSetup = () =>
  HOOKS.some((hook) => globalConfig[hook] || used().some(({ config }) => config[hook]));

// As jest does it, which has no function for this that others can call.
async function runHook(hook) {
  const files = new Set(used().map(({ config }) => config[hook]));
  if (globalConfig[hook]) files.add(globalConfig[hook]);
  for (const file of files) {
    if (!file) continue;
    const of = used().find(({ config }) => config[hook] === file) ?? used()[0];
    if (!of) return;
    const transformer = await allOf("@jest/transform").createScriptTransformer(of.config);
    try {
      await transformer.requireAndTranspileModule(file, async (work) => {
        if (typeof work !== "function") throw new TypeError(`${hook} file must export a function`);
        await work(globalConfig, of.config);
      });
    } catch (error) {
      throw new Error(`Got error running ${hook} - ${file}, reason: ${said(error).message}`);
    }
  }
}

// Before the first run, so that Chaos can tell what that makes from what the tests make.
let setUpDone;
let setUpError;
async function setUp() {
  setUpDone ??= runHook("globalSetup").catch((error) => {
    setUpError = error;
  });
  await setUpDone;
  // What that has made in the copy is there from now on, and only for this session.
  await copy.settle();
  if (hasSetup() && copy.isChanged) keepAlone();
  return { setup: hasSetup() };
}

// What jest does after the last test. Nothing can run after this.
let isTornDown = false;
async function tearDown() {
  if (isTornDown || !setUpDone || setUpError) return [];
  isTornDown = true;
  try {
    await runHook("globalTeardown");
    return [];
  } catch (error) {
    return [{ name: "the teardown of the global setup", message: said(error).message }];
  }
}

// ---- The workers ----------------------------------------------------------------------------

// Code of the project that each process of Node loads could do something in one that waits.
const LOADS_MORE = /(?:^|\s)(?:-r|--require|--import|--loader|--experimental-loader)\b/;

// A process that runs one test file. It loads jest, and then waits until `tell`.
class Worker {
  constructor() {
    const args = [...process.execArgv, WORKER, setupPath];
    this.process = spawn(process.execPath, args, { stdio: ["ignore", "inherit", "inherit", "pipe"] });
    this.channel = this.process.stdio[3];
    this.text = "";
    this.channel.setEncoding("utf8");
    this.channel.on("data", (data) => {
      const lines = (this.text + data).split("\n");
      this.text = lines.pop();
      for (const line of lines) this.hear?.(parse(line));
    });
    this.channel.on("error", () => {});
    const closed = new Promise((ok) => this.channel.once("close", ok));
    this.ended = new Promise((ok) => {
      this.process.once("error", (error) => ok({ error }));
      this.process.once("exit", async (code, signal) => {
        this.isOver = true;
        // What a test has started can hold the other side open.
        let timer;
        await Promise.race([closed, new Promise((late) => (timer = setTimeout(late, 200)))]);
        clearTimeout(timer);
        ok({ code, signal });
      });
    });
  }

  tell(message) {
    this.channel.write(`${stringify(message)}\n`);
  }

  async end() {
    this.process.kill("SIGKILL");
    await this.ended;
  }
}

let spare;
function nextWorker() {
  const worker = spare && !spare.isOver ? spare : new Worker();
  const all = `${process.execArgv.join(" ")} ${process.env.NODE_OPTIONS ?? ""}`;
  spare = LOADS_MORE.test(all) ? undefined : new Worker();
  return worker;
}

// A test file after which the process does not end by itself, also without a mutant.
const staysPath = (key) => {
  const name = createHash("sha256").update(key).digest("hex").slice(0, 32);
  return path.join(start.modules, `stays-${name}`);
};

// Runs one test file. Gives what its worker has told, and how that has ended.
async function runFile({ project, file }, at, job) {
  const index = projects.findIndex((one) => one.name === project);
  if (index === -1) throw new Error(`jest has no project "${project}"`);
  const stays = staysPath(fileKey(project, file));
  const waits = inBand && !existsSync(stays);
  const worker = nextWorker();
  const seen = { live: [], over: undefined, failures: [] };
  const over = new Promise((ok) => {
    worker.hear = async (message) => {
      if (message.ask) {
        await copy.settle();
        worker.tell({ clean: !copy.isChanged });
      } else if (message.test) {
        const { id, ...rest } = message.test;
        const test = { id: { project, file, ...id }, ...rest };
        seen.live.push(test);
        send({ test });
      } else if (message.over) {
        seen.over = message.over;
        ok();
      }
    };
  });
  const choice = job.files?.[fileKey(project, file)] ?? {};
  worker.tell({
    ...choice,
    project: index,
    file,
    id: `${at}`,
    active: job.active,
    loading: job.loading,
    bail: job.bail,
    worker: start.worker,
    audited: start.audited,
    reached: reachedPath,
    now: nowPath,
    outside: [start.active, outsidePath],
    inBand: waits,
    kept: { ...kept, mayAdd: job.active === 0 },
  });
  let end = await Promise.race([over, worker.ended]);
  if (seen.over && waits) {
    let timer;
    const late = new Promise((ok) => (timer = setTimeout(ok, STAY_TIME)));
    // With a mutant the limit of the job ends this.
    end = await (job.active === 0 ? Promise.race([worker.ended, late]) : worker.ended);
    clearTimeout(timer);
    if (!end) writeFileSync(stays, "");
  }
  if (!end) await worker.end();
  if (end?.error) throw end.error;
  if (end?.signal) {
    seen.signal = signals[end.signal];
    send({ signal: seen.signal });
  } else if (!seen.over) {
    const message = `The process of ${file} ended before its tests did (exit code ${end.code}).`;
    seen.failures.push({ name: "jest", message });
  } else if (end?.code) {
    const message = `Something failed after the tests of ${file} were over (exit code ${end.code}).`;
    seen.failures.push({ name: "jest", message });
  }
  return seen;
}

// ---- The runs -------------------------------------------------------------------------------

// Runs these files one after the other. `files` says which tests of each, with the key of the
// file, and is not there in a first run.
async function run(list, job) {
  // Chaos has deleted the one of the job before, and what that left in the temporary folder.
  mkdirSync(reachedPath, { recursive: true });
  noTestRuns();
  // What was on from the start can have been reached long ago.
  if (start.active === 0) helper.met = false;
  else if (helper.met) noteMet();
  helper.active = job.active || start.active;
  await copy.settle();
  const result = { tests: [], errors: [], files: [], lost: [], ran: [], unhandled: [] };
  result.cut = false;
  let met = false;
  try {
    await setUp();
    copy.begin();
    if (setUpError) result.unhandled.push(said(setUpError));
    const isRed = () =>
      result.errors.length + result.unhandled.length > 0 ||
      result.signal !== undefined ||
      result.tests.some((test) => test.state === "failed");
    for (const [at, one] of list.entries()) {
      const { project, file } = one;
      result.ran.push({ project, file });
      if (setUpError || (job.bail && isRed())) continue;
      const { live, over, signal, failures } = await runFile(one, at, job);
      noTestRuns();
      const written = readLines(path.join(reachedPath, `${at}`));
      met ||= written.met || over?.met === true;
      result.signal ??= signal;
      result.unhandled.push(...failures);
      const lost = live.map((test) => ({
        ...test,
        state: job.files ? test.state : "unfinished",
        reached: [],
      }));
      if (!over) result.lost.push({ project, file });
      const tests = over?.tests ?? [];
      const named = tests.map(({ id, ...rest }) => ({ id: { project, file, ...id }, ...rest }));
      result.tests.push(...(over ? named : lost));
      for (const error of over?.errors ?? []) result.errors.push({ ...error, project, file });
      result.files.push({
        project,
        file,
        shared: false,
        loading: both(over?.loading ?? [], written.ids),
        tokens: both(over?.tokens ?? [], written.tokens),
        others: over?.others ?? [],
      });
    }
    if (job.last && !isRed()) result.unhandled.push(...(await tearDown()));
  } finally {
    helper.active = start.active;
  }
  const away = outside();
  met ||= helper.met || away.met;
  return { ...result, met, outside: { ids: away.ids, tokens: away.tokens } };
}

const runJob = (job) => {
  const choices = job.specs.map(({ project, file, only, skip }) => [
    fileKey(project, file),
    { only, skip },
  ]);
  return run(job.specs, { ...job, files: Object.fromEntries(choices) });
};

// ---- Which test files use the audited file --------------------------------------------------

// What the files of a project load, as far as jest and their source tell.
class Graph extends FileGraph {
  constructor({ config, context }) {
    super();
    Object.assign(this, { config, context });
    const { DependencyResolver } = allOf("jest-resolve-dependencies");
    this.resolver = new DependencyResolver(context.resolver, context.hasteFS, null);
  }

  // What every test file of the project has with it.
  async addSetup() {
    const { config } = this;
    const inScope = [config.setupFiles, config.setupFilesAfterEnv, config.snapshotSerializers];
    for (const file of inScope.flat()) {
      if (file) this.setup = strongest(this.setup, await this.look(file));
    }
    // These run in the process around the tests, or before them.
    const around = [config.testEnvironment, config.resolver, config.runner, globalConfig.globalSetup];
    around.push(config.globalSetup, ...config.transform.map(([, , { real }]) => real));
    for (const file of around) {
      if (!file || file.includes("/node_modules/")) continue;
      const found = await this.look(file);
      if (found !== "nothing") this.setup = strongest(this.setup, "unsure");
    }
  }

  // What a comment at the top of a test file names, as jest looks for it.
  environment(testEnvironment) {
    return allOf("jest-resolve").resolveTestEnvironment({
      rootDir: this.config.rootDir,
      testEnvironment,
      requireResolveFunction: (name) => createRequire(installed.core).resolve(name),
    });
  }

  async read(file) {
    if (!existsSync(file)) return { loads: [], blind: false };
    const { resolver: places, hasteFS } = this.context;
    const text = readFileSync(file, "utf8");
    const { named, ...told } = this.scan(text);
    const names = hasteFS.getDependencies(file);
    const loads = this.resolver.resolve(file);
    // A file in `__mocks__` with the name of a package stands in for it without a call.
    for (const name of new Set([...named, ...(names ?? [])])) {
      const mock = this.context.moduleMap.getMockModule(name);
      if (mock) loads.push(mock);
    }
    // jest does not know the files that are outside of its folders.
    let blind = told.blind || !names;
    for (const name of new Set([...named, ...(names ?? []).filter((one) => /^[./]/.test(one))])) {
      if (/^(?!file:)[a-z][\w+.-]+:/i.test(name)) continue;
      try {
        loads.push(places.resolveModule(file, name, { conditions: undefined }));
      } catch {
        blind = true;
      }
    }
    const [, environment] = /@jest-environment\s+(\S+)/.exec(text) ?? [];
    if (environment) {
      try {
        loads.push(this.environment(environment));
      } catch {
        blind = true;
      }
    }
    return { ...told, loads, blind };
  }
}

async function list({ files: asked }) {
  const notes = [...left].map(([what, count]) => {
    return `${count} test file${count === 1 ? "" : "s"}${what}, which Chaos does not know.`;
  });
  const { filter, testSequencer } = globalConfig;
  if (!isOwn(testSequencer, "@jest/test-sequencer")) {
    notes.push(
      `The testSequencer ${testSequencer} is not used. Chaos runs each test file in a process of ` +
      "its own, so files that it would leave out ran too.",
    );
  }
  if (filter) {
    notes.push(`The filter ${filter} is not used, so test files that it would leave out ran too.`);
  }
  // Each can be a folder too.
  const isIn = (file, one) => file === one || file.startsWith(one + path.sep);
  const isAsked = (file) => !asked || asked.some((one) => isIn(file, one));
  const files = [];
  for (const one of used()) {
    const graph = new Graph(one);
    if (!asked) await graph.addSetup();
    for (const file of one.tests.filter(isAsked)) {
      const found = asked ? "loads" : await graph.look(file);
      files.push({ project: one.name, file, shared: false, found });
      if (!asked && found !== "nothing") notes.push(...notesOn(file, await graph.module(file)));
    }
  }
  for (const one of asked ?? []) {
    const isKnown = files.some(({ file }) => isIn(file, one)) || left.size > 0;
    if (!isKnown) notes.push(`jest has no test file ${one}.`);
  }
  const missing = asked ? [] : await testsLeftOut();
  checkFound("jest", { count: files.length, missing, notes, looked: howItLooks() });
  // Nothing in the source says who uses it, so ask all of them.
  if (files.every(({ found }) => found !== "loads")) {
    for (const file of files) file.found = "unsure";
  }
  const others = files.filter(({ found }) => found === "nothing");
  return { files, notes, skips: skipsOf(others.map(({ file }) => file), files) };
}

// The test files of the project in folders that the copy does not have.
async function testsLeftOut() {
  const left = filesLeftOut();
  const missing = new Set();
  for (const { config, context } of left.length > 0 ? projects : []) {
    const known = new Set(config.moduleFileExtensions.map((extension) => `.${extension}`));
    const ignored = config.modulePathIgnorePatterns.map((pattern) => new RegExp(pattern));
    const isKnown = (file) =>
      known.has(path.extname(file)) && !ignored.some((pattern) => pattern.test(file));
    for (const file of await testsIn(config, context, left.filter(isKnown))) missing.add(file);
  }
  return [...missing].map((file) => path.relative(start.copy, file));
}

// The settings that say which files are tests, for a message.
function howItLooks() {
  const given = start.arguments.length > 0 ? ` with the arguments ${start.arguments.join(" ")}` : "";
  const settings = projects.map(({ name, config, read }) => {
    const { roots, testMatch, testRegex, testPathIgnorePatterns } = places.searched(config);
    const { modulePathIgnorePatterns } = read;
    const used = { roots, testMatch, testRegex, testPathIgnorePatterns, modulePathIgnorePatterns };
    const all = Object.entries(used).filter(([, value]) => value.length > 0);
    const of = name ? `the project "${name}" has ` : "";
    return of + all.map(([key, value]) => `${key} ${value.join(", ")}`).join("; ");
  });
  return `jest looks for them${given} with these settings: ${settings.join(". ")}.`;
}

// Whether the config lists projects and this package is in one of them.
function lists(of) {
  const isIn = ({ config, tests }) =>
    realpathSync(config.rootDir) === of || tests.some((file) => file.startsWith(of + path.sep));
  return { lists: projects.length > 1 && projects.some(isIn) };
}

serve(open, {
  set_up: setUp,
  tear_down: () => lastErrors(tearDown),
  list,
  lists,
  first: (first) => firstRun(first, { name: "jest", run, hasSetup }),
  extra: (one) => run([one], { active: 0, loading: false, bail: 0, doubtful: true }),
  run: runJob,
  close: tearDown,
});
