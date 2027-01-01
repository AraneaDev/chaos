// What runs the tests inside a process, thread or context of vitest: the runner of the user, or
// the one of vitest, with the mutant and the record around it. The driver writes a module that
// calls `withChaos`, after the helper of `chaos_runtime.js`.
//
// This is a runner and not a setup file, because a hook of a setup file runs before or after
// those of the tests depending on the settings of the user, and some run around all of them.
//
// What is measured goes to the driver in `meta` of a test and of a file, so in the message of
// vitest with the result itself. There is no result without it that looks complete.
import fs from "node:fs";
import module from "node:module";
import path from "node:path";
import process from "node:process";
import { fileKey, keyOf, testsOf } from "./chaos_tests.mjs";

// Taken before any code of the project runs. Tests put spies on what is built in, and many
// functions of `fs` call others through the object that the spy is on. These four do not.
// Contexts share `fs`, so the first one in this process holds them for the others.
const HELD = Symbol.for("chaos.held");
if (!process[HELD]) {
  const { openSync, writeSync, closeSync, renameSync } = fs;
  const value = { openSync, writeSync, closeSync, renameSync, pid: process.pid, began: Date.now() };
  // Only used when `chaos_compiled.mjs` has turned it on.
  value.writeCompiled = module.flushCompileCache;
  Object.defineProperty(process, HELD, { value });
}
const held = process[HELD];
const { apply } = Reflect;
const { forEach } = Set.prototype;
const { join } = Array.prototype;
const { basename } = path;

export function withChaos(Base) {
  return class extends Base {
    constructor(config) {
      super(config);
      const helper = globalThis.__chaos;
      const job = globalThis.__vitest_worker__.providedContext.__chaos;
      config.bail = job.bail;
      numberWorker(job.worker);
      const chaos = {
        helper,
        job,
        file: undefined,
        // The tests that run now, by id.
        running: { __proto__: null },
        count: 0,
        project: config.name ?? "",
        shared: config.isolate === false,
      };
      Object.defineProperty(this, "__chaos", { value: chaos });
      helper.tell = () => tell(chaos);
      if (job.loading) turnOn(chaos);
    }

    async onCollectStart(file) {
      this.__chaos.file = file;
      announce(this.__chaos);
      await super.onCollectStart?.(file);
    }

    async onCollected(files) {
      await super.onCollected?.(files);
      const { job, project } = this.__chaos;
      // By now all that the tests need is loaded. vitest kills this process at the end.
      if (job.active === 0 && job.keeps) held.writeCompiled();
      for (const file of files) {
        const chosen = job.files[fileKey(project, file.filepath)];
        if (chosen) select(file, chosen);
      }
    }

    async onBeforeRunSuite(suite) {
      await super.onBeforeRunSuite?.(suite);
      // For a file that does not get any further than this.
      if (suite.file === suite) note(this.__chaos, suite, false);
    }

    async onAfterRunSuite(suite) {
      await super.onAfterRunSuite?.(suite);
      if (suite.file === suite) note(this.__chaos, suite, true);
    }

    async onBeforeRunTask(test) {
      await super.onBeforeRunTask?.(test);
      if (test.mode !== "run" && test.mode !== "queued") return;
      const chaos = this.__chaos;
      if (chaos.count === 0) chaos.helper.start();
      // It stays on until this worker ends: what a test has changed while it was on can reach
      // it later, in a hook or in the next test.
      if (!chaos.job.loading) turnOn(chaos, activeFor(chaos, test));
      chaos.running[test.id] = true;
      chaos.count++;
    }

    async onTaskFinished(test) {
      await super.onTaskFinished?.(test);
      // It has skipped itself, and then `onAfterRunTask` does not come.
      if (test.result?.pending) ended(this.__chaos, test);
    }

    async onAfterRunTask(test) {
      await super.onAfterRunTask?.(test);
      ended(this.__chaos, test);
    }
  };
}

function turnOn(chaos, active = chaos.job.active) {
  const { helper } = chaos;
  if (helper.id === active) return;
  helper.active = active;
  announce(chaos);
}

// The mutant that is on while this test runs.
function activeFor({ job, project }, test) {
  const each = job.files[fileKey(project, test.file.filepath)]?.each;
  return each?.[test.id] ?? job.active;
}

// For programs and worker threads that the tests start. See `join` in `chaos_runtime.js`. They
// find the file with `CHAOS_MUTANT`, which stays the same: tests copy and compare the environment.
function announce({ helper, job, file }) {
  if (!file) return;
  const open = held.openSync(`${job.now}.new`, "w");
  const [old, oldRecord] = job.outside;
  const lines = [helper.id, `${job.reached}/${file.id}`, held.pid, held.began, old, oldRecord];
  held.writeSync(open, apply(join, lines, ["\n"]));
  held.closeSync(open);
  // So that nothing can read half of it.
  held.renameSync(`${job.now}.new`, job.now);
}

// Notes at once that the mutant is reached, for when this process does not get to its end.
function tell({ job, file }) {
  try {
    const open = held.openSync(`${job.reached}/${file?.id ?? "start"}`, "a");
    held.writeSync(open, "met\n");
    held.closeSync(open);
  } catch {
    // `meta` has it as well.
  }
}

// Tests that run at the same time share what they reach, since nothing tells them apart. Each
// then has more than it reached itself, and never less.
function ended(chaos, test) {
  if (!chaos.running[test.id]) return;
  delete chaos.running[test.id];
  chaos.count--;
  const { helper } = chaos;
  test.meta.__chaos = { reached: list(chaos.count === 0 ? helper.take() : helper.reached) };
}

// A worker that is shared by test files keeps the modules that it has loaded, so what they have
// reached then counts for each file that comes later: nothing is emptied.
function note({ helper, job, shared }, file, complete) {
  const tokens = list(helper.tokens);
  file.meta.__chaos = {
    complete,
    shared,
    met: helper.met,
    loading: list(helper.loading),
    tokens,
    others: tokens.length > 0 ? [] : othersLike(job.audited),
  };
}

function list(set) {
  const all = [];
  apply(forEach, set, [(one) => (all[all.length] = one)]);
  return all;
}

// Leaves the other tests out, and the groups that are then empty with their hooks, as vitest
// does itself. Not every vitest 4 can be asked for tests by their id.
function select(file, { only, skip }) {
  const named = { __proto__: null };
  for (const id of only ?? []) named[id] = true;
  for (const test of skip ?? []) named[keyOf(test)] = true;
  for (const { task, key } of testsOf(file)) {
    if (only ? named[task.id] : !named[key]) continue;
    if (task.mode === "run" || task.mode === "queued") leaveOut(task);
  }
  const close = (suite) => {
    let runs = false;
    for (const task of suite.tasks) {
      if (task.type === "suite") close(task);
      runs ||= task.mode === "run" || task.mode === "queued";
    }
    if (!runs && suite.tasks.length > 0 && suite.mode === "run" && !suite.result) leaveOut(suite);
  };
  close(file);
}

function leaveOut(task) {
  task.mode = "skip";
  task.result = { state: "skip" };
}

// Tests use these numbers to keep apart from each other, for example for the name of a
// database. Each session has one worker at a time and would give it the same number.
const SESSIONS = 64;
function numberWorker(session) {
  process.env.VITEST_POOL_ID = `${session + 1}`;
  for (const name of ["VITEST_WORKER_ID", "JEST_WORKER_ID"]) {
    const number = +process.env[name];
    if (number > 0) process.env[name] = `${(number - 1) * SESSIONS + session + 1}`;
  }
}

// Loaded files with the name of the audited one, such as a build of it. What stands in for a file
// in a test is none: vitest keeps that as `mock:<path>`, or reads it from a `__mocks__` folder.
function othersLike(audited) {
  const name = (file) => basename(file).replace(/\.[cm]?[jt]sx?$/, "");
  const modules = globalThis.__vitest_worker__?.evaluatedModules?.idToModuleMap;
  const found = { __proto__: null };
  for (const [id, module] of modules ?? []) {
    if (/^mock:|[\\/]__mocks__[\\/]/.test(id)) continue;
    const file = (module.file ?? id).replace(/^file:\/\//, "").replace(/\?.*$/, "");
    if (file !== audited && name(file) === name(audited)) found[file] = true;
  }
  const all = [];
  for (const file in found) all[all.length] = file;
  return all;
}
