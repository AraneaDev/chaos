// What runs the tests inside a process, thread or context of vitest: the runner of the user, or
// the one of vitest, with the mutant and the record around it. The driver writes a module that
// calls `withChaos`, after the helper of `chaos_runtime.js`.
//
// This is a runner and not a setup file, because a hook of a setup file runs before or after
// those of the tests depending on the settings of the user, and some run around all of them.
import fs from "node:fs";
import path from "node:path";
import { fileKey, keyOf, testsOf } from "./chaos_tests.mjs";

// Held here, because tests put spies on `fs`.
const { appendFileSync, readFileSync } = fs;
const { basename } = path;

export function withChaos(Base, jobPath) {
  return class extends Base {
    constructor(config) {
      super(config);
      const helper = globalThis.__chaos;
      const job = JSON.parse(readFileSync(jobPath, "utf8"));
      // A worker that is shared by test files keeps the modules that it has loaded, so what
      // they have reached then counts for each file that comes later: nothing is emptied.
      helper.active = job.loading ? job.active : 0;
      config.bail = job.bail;
      config.snapshotOptions.updateSnapshot = "none";
      numberWorker(job.worker);
      Object.defineProperty(this, "__chaos", {
        value: { helper, job, running: new Set(), reached: {}, project: config.name ?? "" },
      });
    }

    async onCollected(files) {
      await super.onCollected?.(files);
      const { job, project } = this.__chaos;
      for (const file of files) {
        const chosen = job.files[fileKey(project, file.filepath)];
        if (chosen) select(file, chosen);
      }
    }

    async onBeforeRunTask(test) {
      await super.onBeforeRunTask?.(test);
      if (test.mode !== "run" && test.mode !== "queued") return;
      const { helper, job, running } = this.__chaos;
      if (running.size === 0) {
        helper.start();
        if (!job.loading) helper.active = job.active;
      }
      running.add(test);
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

    async onAfterRunFiles(files) {
      await super.onAfterRunFiles?.(files);
      const { helper, job, project, reached } = this.__chaos;
      const tokens = [...helper.tokens];
      for (const file of files) {
        const line = {
          project,
          file: file.filepath,
          reached,
          loading: [...helper.loading],
          tokens,
          others: tokens.length > 0 ? [] : othersLike(job.audited),
        };
        appendFileSync(job.record, `${JSON.stringify(line)}\n`);
      }
      this.__chaos.reached = {};
    }
  };
}

// Tests that run at the same time share what they reach, since nothing tells them apart. Each
// then has more than it reached itself, and never less.
function ended(chaos, test) {
  const { helper, job, running, reached } = chaos;
  if (!running.delete(test)) return;
  const ids = running.size === 0 ? helper.take() : helper.reached;
  reached[test.id] = [...ids];
  if (running.size === 0 && !job.loading) helper.active = 0;
}

// Leaves the other tests out, and the groups that are then empty with their hooks, as vitest
// does itself. Not every vitest 4 can be asked for tests by their id.
function select(file, { only, skip }) {
  const wanted = only && new Set(only);
  const unwanted = new Set(skip?.map(keyOf));
  for (const { task, key } of testsOf(file)) {
    if (wanted ? wanted.has(task.id) : !unwanted.has(key)) continue;
    if (task.mode === "run" || task.mode === "queued") leaveOut(task);
  }
  const close = (suite) => {
    for (const task of suite.tasks) if (task.type === "suite") close(task);
    const runs = suite.tasks.some((task) => task.mode === "run" || task.mode === "queued");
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
  process.env.VITEST_POOL_ID = String(session + 1);
  for (const name of ["VITEST_WORKER_ID", "JEST_WORKER_ID"]) {
    const number = Number(process.env[name]);
    if (number > 0) process.env[name] = String((number - 1) * SESSIONS + session + 1);
  }
}

// Loaded files with the name of the audited one, such as a build of it.
function othersLike(audited) {
  const name = (file) => basename(file).replace(/\.[cm]?[jt]sx?$/, "");
  const modules = globalThis.__vitest_worker__?.evaluatedModules?.idToModuleMap;
  const found = new Set();
  for (const [id, module] of modules ?? []) {
    const file = (module.file ?? id).replace(/^file:\/\//, "").replace(/\?.*$/, "");
    if (file !== audited && name(file) === name(audited)) found.add(file);
  }
  return [...found];
}
