// The process that runs one test file of a jest project, with one mutant or none, and then ends.
// Nothing of it can reach the next mutant. `jest_driver.mjs` starts it and tells it what to run.
//
// It gives the file to the runner of jest, as `jest --runInBand` does. The only ways in are the
// setting `runtime` of a project, for the class at the end of this file, and the events that jest
// hands to a test environment.
//
// Both sides write one JSON value per line to the channel. This side waits while it reads, and
// nothing that a test leaves running can come in between.
"use strict";
const fs = require("node:fs");
const { createRequire } = require("node:module");
const path = require("node:path");
const process = require("node:process");
const { stripVTControlCharacters } = require("node:util");
const { deserialize } = require("node:v8");
const vm = require("node:vm");

// Taken before any code of the project runs. Tests put spies on what is built in, and many
// functions of `fs` call others through the object that the spy is on. These do not.
const { closeSync, openSync, readSync, renameSync, writeSync } = fs;
const { parse, stringify } = JSON;
const { pid } = process;
const { basename } = path;
const from = Buffer.from.bind(Buffer);

const CHANNEL = 3;
const MESSAGE_LIMIT = 2000;
const short = (text) => stripVTControlCharacters(String(text ?? "")).slice(0, MESSAGE_LIMIT);

function say(message) {
  let bytes = from(`${stringify(message)}\n`);
  while (bytes.length > 0) bytes = bytes.subarray(writeSync(CHANNEL, bytes));
}

const buffer = Buffer.alloc(1 << 16);
let heard = Buffer.alloc(0);
function hear() {
  for (;;) {
    const end = heard.indexOf(10);
    if (end >= 0) {
      const line = heard.toString("utf8", 0, end);
      heard = heard.subarray(end + 1);
      return parse(line);
    }
    const size = readSync(CHANNEL, buffer);
    // The driver is gone.
    if (size === 0) process.kill(pid, "SIGKILL");
    heard = Buffer.concat([heard, buffer.subarray(0, size)]);
  }
}

const setup = deserialize(fs.readFileSync(process.argv[2]));
require("./chaos_patterns.cjs").placesOf(setup).install();
const jest = (name) => {
  const loaded = createRequire(setup.core)(name);
  return loaded.__esModule && loaded.default ? loaded.default : loaded;
};
const transform = require("./jest_transform.cjs");
const Runtime = jest("jest-runtime");
const { setGlobal } = createRequire(setup.core)("jest-util");

// What this process runs, and what it has seen of that.
const work = {
  job: undefined,
  began: 0,
  helper: undefined,
  // Every test of the file, in the order of its source, and the same by the test of jest.
  tests: [],
  known: new Map(),
  running: new Set(),
  // In the order in which they have run.
  order: [],
  files: new Set(),
  stopping: false,
};

// For programs and worker threads that the tests start. See `join` in `chaos_runtime.js`. They
// find the file with `CHAOS_MUTANT`, which stays the same: tests copy and compare the environment.
function announce(id) {
  const { job, began } = work;
  const open = openSync(`${job.now}.new`, "w");
  writeSync(open, [id, `${job.reached}/${job.id}`, pid, began, ...job.outside].join("\n"));
  closeSync(open);
  // So that nothing can read half of it.
  renameSync(`${job.now}.new`, job.now);
}

// Notes at once that the mutant is reached, for when this process does not get to its end.
function tell() {
  try {
    const open = openSync(`${work.job.reached}/${work.job.id}`, "a");
    writeSync(open, "met\n");
    closeSync(open);
  } catch {
    // The record has it as well.
  }
}

function turnOn(active = work.job.active) {
  const { helper } = work;
  if (helper.id === active) return;
  helper.active = active;
  announce(active);
}

const keyOf = (names, nth) => stringify([names, nth]);

// Every test below a group. `task` is its place in the source, since names can change.
function testsOf(root) {
  const found = [];
  const seen = new Map();
  const walk = (group, above, at) => {
    group.children.forEach((one, index) => {
      const names = [...above, String(one.name)];
      const task = [...at, index];
      if (one.type === "describeBlock") return walk(one, names, task);
      const key = stringify(names);
      const nth = seen.get(key) ?? 0;
      seen.set(key, nth + 1);
      found.push({ test: one, names, nth, task: task.join("."), reached: new Set() });
    });
  };
  walk(root, [], []);
  return found;
}

// Leaves the other tests out. jest then also leaves out the hooks of groups that are empty.
function select() {
  const { only, skip } = work.job;
  const places = only && new Set(only);
  const names = new Set(skip?.map((one) => keyOf(one.names, one.nth)));
  for (const one of work.tests) {
    const runs = places ? places.has(one.task) : !names.has(keyOf(one.names, one.nth));
    if (!runs) leaveOut(one);
  }
}

function leaveOut(one) {
  one.test.mode = "skip";
  one.isLeft = true;
}

const RETRY_TIMES = Symbol.for("RETRY_TIMES");

// Whether jest can still run this test again because it has failed.
function runsAgain(test, state, global) {
  for (let group = test.parent; group; group = group.parent) {
    if (state.describeRetryOptions?.has(group)) return true;
  }
  return test.invocations <= (parseInt(global[RETRY_TIMES], 10) || 0);
}

const messageOf = (error) => {
  const one = Array.isArray(error) ? (error[0] ?? error[1]) : error;
  return short(one?.message ?? one);
};

const OURS = new Set(["run_start", "test_started", "test_done", "run_finish"]);
function onEvent({ name, test }, state, global) {
  const { helper, job, known, running } = work;
  if (name === "run_start") {
    work.tests = testsOf(state.rootDescribeBlock);
    for (const one of work.tests) known.set(one.test, one);
    select();
  } else if (name === "run_finish") {
    // A config can ask for another order each time, and the results have that one.
    work.order = testsOf(state.rootDescribeBlock).map((one) => known.get(one.test) ?? one);
  } else if (name === "test_started") {
    if (running.size === 0) helper.start();
    // It stays on until this process ends: what a test has changed while it was on can reach it
    // later, in a hook or in the next test.
    const one = known.get(test);
    // With `each` every test has a mutant of its own.
    if (!job.loading) turnOn(job.each?.[job.only.indexOf(one?.task)]);
    running.add(test);
    if (one) one.hasBegun = true;
  } else if (running.delete(test)) {
    // Tests that run at the same time share what they reach, since nothing tells them apart. Each
    // then has more than it reached itself, and never less.
    const reached = running.size === 0 ? helper.take() : helper.reached;
    const one = known.get(test);
    if (!one) return;
    reached.forEach((id) => one.reached.add(id));
    const failed = test.errors.length > 0;
    if (failed && runsAgain(test, state, global)) return;
    const message = failed ? test.errors.map(messageOf).join("\n") : "";
    const millis = Math.round(test.duration ?? 0);
    say({ test: { ...idOf(one), state: failed ? "failed" : "passed", millis, message } });
    if (!failed || !job.bail || work.stopping) return;
    work.stopping = true;
    for (const other of work.tests) if (!other.hasBegun) leaveOut(other);
  }
}

const idOf = ({ names, nth, task }) => ({ id: { names, nth, task } });

// What the driver gets at the end, from the result that jest itself goes by.
function record(result) {
  const { helper, job, order } = work;
  const states = { passed: "passed", failed: "failed" };
  const errors = [];
  const wrong = (name, message) => errors.push({ name: short(name), message: short(message) });
  const failure = result.testExecError;
  // What a hook after the tests throws has its text in the stack only.
  const text = failure && (failure.message || failure.stack || failure);
  if (failure) wrong(failure.type ?? failure.name ?? "Error", text);
  else if (result.testResults.length === 0) {
    wrong("Error", "Your test suite must contain at least one test.");
  }
  if (result.leaks) wrong("Error", "Your test suite is leaking memory.");
  const { unchecked } = result.snapshot;
  if (unchecked > 0) wrong("Error", `${unchecked} snapshot(s) are obsolete, and that fails a run.`);
  const tests = result.testResults.map((one, at) => {
    const known = order[at];
    const message = one.status === "failed" ? short(one.failureMessages.join("\n")) : "";
    const state = states[one.status] ?? "skipped";
    const reached = [...known.reached];
    // jest has no way to give a reason.
    const skip = state === "skipped" && one.status !== "todo" ? { always: true } : null;
    return { ...idOf(known), state, skip, millis: Math.round(one.duration ?? 0), message, reached };
  });
  const tokens = [...(helper?.tokens ?? [])];
  return {
    tests: tests.filter((_, at) => !order[at].isLeft),
    errors,
    loading: [...(helper?.loading ?? [])],
    tokens,
    met: helper?.met === true,
    others: tokens.length > 0 ? [] : othersLike(job.audited),
  };
}

// Loaded files with the name of the audited one, such as a build of it. What stands in for a file
// in a test is none.
function othersLike(audited) {
  const name = (file) => basename(file).replace(/\.[cm]?[jt]sx?$/, "");
  const isLike = (file) => file !== audited && name(file) === name(audited);
  return [...work.files].filter((file) => isLike(file) && !/[\\/]__mocks__[\\/]/.test(file));
}

// The runtime of jest, which loads the modules of one test file, with the helper in its scope.
class ChaosRuntime extends Runtime {
  constructor(config, environment, resolver, transformer, ...rest) {
    super(config, environment, resolver, transformer, ...rest);
    const { job } = work;
    for (const name of ["transform", "transformAsync"]) {
      const original = transformer[name];
      transformer[name] = function (file, ...more) {
        work.files.add(file);
        return original.call(this, file, ...more);
      };
    }
    const context = environment.getVmContext();
    const script = new vm.Script(setup.helper, { filename: "chaos_runtime.js" });
    const helper = context ? script.runInContext(context) : script.runInThisContext();
    // jest empties the scope at the end, and what a test has left running can still come by.
    setGlobal(environment.global, "__chaos", helper, "retain");
    helper.tell = tell;
    work.helper = helper;
    if (job.loading) turnOn();
    const own = environment.handleTestEvent;
    environment.handleTestEvent = function (event, state) {
      const told = own?.call(this, event, state);
      if (!OURS.has(event.name)) return told;
      const { global } = environment;
      if (typeof told?.then === "function") return told.then(() => onEvent(event, state, global));
      onEvent(event, state, global);
      return told;
    };
  }
}
Object.assign(exports, { __esModule: true, default: ChaosRuntime });

// Loads what takes long and is the same for every file. `setup.early` has no file of the project.
function warmUp() {
  for (const file of setup.early) {
    try {
      require(file);
    } catch {
      // jest says what is wrong with it.
    }
  }
}

async function main() {
  const Runner = jest("jest-runner");
  const HasteMap = jest("jest-haste-map");
  const { preloadResolver } = createRequire(setup.core)("jest-resolve");
  const { TestWatcher } = createRequire(setup.core)("jest-watcher");
  warmUp();
  const job = hear();
  process.argv = [process.argv[0], setup.command, ...setup.args];
  Object.assign(work, { job, began: Date.now() });
  announce(job.loading ? job.active : 0);
  const isClean = () => {
    say({ ask: true });
    return hear().clean;
  };
  transform.keep({ ...job.kept, isClean });
  const { globalConfig } = setup;
  const { config, moduleMap } = setup.projects[job.project];
  const modules = HasteMap.getStatic(config).getModuleMapFromJSON(moduleMap);
  await preloadResolver?.(config.resolver);
  const resolver = Runtime.createResolver(config, modules);
  const own = config.runner && setup.runners[config.runner] ? require(config.runner) : Runner;
  const runner = new (own.default ?? own)(globalConfig, {});
  runner.on("test-file-start", () => {
    process.env.JEST_WORKER_ID = `${job.worker + 1}`;
  });
  let over;
  runner.on("test-file-success", ([, result]) => {
    over = record(result);
  });
  runner.on("test-file-failure", ([, error]) => {
    over = record({ testExecError: error, testResults: [], snapshot: { unchecked: 0 } });
  });
  const context = { config, hasteFS: undefined, moduleMap: modules, resolver };
  const watcher = new TestWatcher({ isWatchMode: false });
  await runner.runTests([{ context, path: job.file }], watcher, { serial: true });
  return over;
}

if (require.main === module) {
  main()
    .catch((error) => ({
      ...{ tests: [], loading: [], tokens: [], others: [], met: work.helper?.met === true },
      errors: [{ name: short(error?.name), message: short(error?.stack ?? error) }],
    }))
    .then((over) => {
      say({ over });
      // What a test has left running would go on. Where plain jest runs the tests in its own
      // process that counts, and the driver waits for the end. Else it ends this one.
      if (!work.job?.inBand) hear();
    });
}
