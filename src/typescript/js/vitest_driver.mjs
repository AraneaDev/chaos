// The Node process of a session: keeps vitest loaded and runs chosen tests with a chosen mutant.
// `session.rs` is the other side of the connection and describes the messages.
//
// Between two runs only this process stays, with the Vite server and what it has compiled.
// vitest starts a new process, thread or context for every run, with `isolate: false` as well,
// and `run` waits until the old ones are gone. So tests find the same as in a first run.
import { existsSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { stripVTControlCharacters } from "node:util";
import { fileKey, keyOf, testsOf } from "./chaos_tests.mjs";

const MESSAGE_LIMIT = 2000;
// The ones that start processes, threads or contexts of Node itself on this machine.
const POOLS = ["forks", "threads", "vmForks", "vmThreads"];

const start = JSON.parse(readFileSync(process.argv[2], "utf8"));
const here = import.meta.dirname;
const folder = realpathSync(start.folder);
const jobPath = path.join(folder, "job.json");
const recordPath = path.join(folder, "record.jsonl");
const runtime = readFileSync(path.join(here, "chaos_runtime.js"), "utf8");

// A config, a plugin or a global setup can load the audited file in here.
(0, eval)(runtime);
const helper = globalThis.__chaos;
helper.active = start.active;

const socket = net.connect(start.socket);
const send = (message) => socket.write(`${JSON.stringify(message)}\n`);
// Chaos is gone or wants everything to end. vitest starts its workers in this group.
socket.on("close", () => process.kill(0, "SIGKILL"));
socket.on("error", () => process.kill(0, "SIGKILL"));

const short = (text) => stripVTControlCharacters(String(text ?? "")).slice(0, MESSAGE_LIMIT);
const describe = (error) => short(error?.stack || error?.message || error);
const said = (error) => ({ name: short(error?.name), message: short(error?.message ?? error) });

let vitest;
let current;

async function open() {
  // As its command does.
  process.env.VITEST = "true";
  process.env.TEST = "true";
  process.env.NODE_ENV ??= "test";
  const installed = vitestFolder();
  process.argv = [process.argv[0], path.join(installed, "vitest.mjs"), "run"];
  const manifest = JSON.parse(readFileSync(path.join(installed, "package.json"), "utf8"));
  const { createVitest } = await import(pathToFileURL(path.join(installed, "dist/node.js")).href);
  const began = Date.now();
  vitest = await createVitest("test", {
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
  });
  for (const project of new Set([vitest.getRootProject?.(), ...vitest.projects])) {
    if (!project) continue;
    const { config } = project;
    config.runner = writeRunner(installed, config.runner);
    config.snapshotOptions.updateSnapshot = "none";
    // Vite gives the files of a project with the environment of a browser only from here.
    project.vite.config.server.fs.allow.push(here);
    // Without a seed of the user it is the time, and every session would have another order.
    const { seed } = config.sequence;
    if (seed >= began && seed <= Date.now()) config.sequence.seed = 1;
  }
  return { version: manifest.version };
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
  const name = own ? "default" : isOld ? "VitestTestRunner" : "TestRunner";
  const file = path.join(folder, `runner-${written.size}.mjs`);
  const text = [
    runtime,
    `import { withChaos } from ${JSON.stringify(path.join(here, "vitest_runner.mjs"))};`,
    `import { ${name} as Base } from ${JSON.stringify(base)};`,
    `export default withChaos(Base, ${JSON.stringify(jobPath)});`,
  ];
  writeFileSync(file, text.join("\n"));
  written.set(own, file);
  return file;
}

// Tells Chaos about each test as it ends, and ends the run when a whole file fails.
const reporter = {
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

// The test files to begin with, and what is left out and why.
async function choose(files) {
  const notes = [];
  const all = [];
  const left = new Map();
  for (const spec of await vitest.globTestSpecifications()) {
    if (files && !files.includes(spec.moduleId)) continue;
    if (POOLS.includes(spec.pool)) {
      all.push(spec);
      continue;
    }
    const of = JSON.stringify([spec.project.name, spec.pool]);
    left.set(of, (left.get(of) ?? 0) + 1);
  }
  for (const [of, count] of left) {
    const [name, pool] = JSON.parse(of);
    const why = {
      browser: "run in a browser",
      typescript: "only check types",
    };
    const what = why[pool] ?? `run in the pool "${pool}", which Chaos does not know`;
    const where = name ? ` of the vitest project "${name}"` : "";
    notes.push(`${count} test file${count === 1 ? "" : "s"}${where} left out: they ${what}.`);
  }
  for (const file of files ?? []) {
    const known = all.some((spec) => spec.moduleId === file) || left.size > 0;
    if (!known) notes.push(`vitest has no test file ${file}.`);
  }
  if (files) return { all, chosen: all, notes };
  const { config } = vitest;
  config.related = [start.audited];
  const related = new Set((await vitest.getRelevantTestSpecifications()).map(key));
  config.related = undefined;
  const loadedFirst = new Map();
  for (const { project } of all) {
    if (loadedFirst.has(project)) continue;
    const setup = project.config.setupFiles;
    const reach = await Promise.all(setup.map((file) => reaches(project, file)));
    loadedFirst.set(project, reach.includes(true));
  }
  const chosen = all.filter((spec) => related.has(key(spec)) || loadedFirst.get(spec.project));
  return { all, chosen, notes };
}

// Whether a setup file loads the audited file, which `related` does not look at.
async function reaches(project, file) {
  const server = project.vite.environments.ssr;
  const seen = new Set();
  const visit = [file];
  while (visit.length > 0) {
    const at = visit.pop();
    if (at === start.audited) return true;
    if (seen.has(at) || at.includes("/node_modules/") || !existsSync(at)) continue;
    seen.add(at);
    const code = await server.transformRequest(at).catch(() => null);
    for (const dep of [...(code?.deps ?? []), ...(code?.dynamicDeps ?? [])]) {
      const inside = path.join(project.config.root, dep);
      visit.push((dep.startsWith("/@fs/") ? dep.slice(4) : inside).replace(/\?.*$/, ""));
    }
  }
  return false;
}

// Runs these files. `files` says which tests of each, with the key of the file.
async function run(specs, { active, loading, bail, files }) {
  const job = { active, loading, bail, files, worker: start.worker };
  Object.assign(job, { record: recordPath, audited: start.audited });
  rmSync(recordPath, { force: true });
  writeFileSync(`${jobPath}.new`, JSON.stringify(job));
  renameSync(`${jobPath}.new`, jobPath);
  // Results of an earlier run would be counted again.
  vitest.state.filesMap.clear();
  vitest.state.idMap.clear();
  helper.active = active || start.active;
  current = job;
  let outcome;
  try {
    outcome = await vitest.runTestSpecifications(specs);
    // Until here the last worker can still be ending.
    await vitest.pool?.close?.();
  } finally {
    current = undefined;
    helper.active = start.active;
  }
  const records = existsSync(recordPath)
    ? readFileSync(recordPath, "utf8").trim().split("\n").map((line) => JSON.parse(line))
    : [];
  const byFile = new Map(records.map((record) => [fileKey(record.project, record.file), record]));
  const tests = [];
  const errors = [];
  const loaded = [];
  for (const module of outcome.testModules) {
    const { project, moduleId, task } = module;
    const record = byFile.get(fileKey(project.name, moduleId));
    const choice = files[fileKey(project.name, moduleId)] ?? {};
    const only = choice.only && new Set(choice.only);
    const skip = new Set(choice.skip?.map(keyOf));
    for (const test of testsOf(task)) {
      if (only ? !only.has(test.task.id) : skip.has(test.key)) continue;
      const result = resultOf(module, project, test);
      // After the first failure the others are left out.
      if (vitest.isCancelling && result.state !== "passed" && result.state !== "failed") continue;
      tests.push({ ...result, reached: record?.reached[test.task.id] ?? [] });
    }
    const suites = [module, ...module.children.allSuites()];
    for (const suite of suites) {
      for (const error of suite.errors()) {
        errors.push({ ...said(error), file: moduleId, project: project.name });
      }
    }
    loaded.push({
      project: project.name,
      file: moduleId,
      loading: record?.loading ?? [],
      tokens: record?.tokens ?? [],
      others: record?.others ?? [],
    });
  }
  const ignored = vitest.config.dangerouslyIgnoreUnhandledErrors;
  const unhandled = ignored ? [] : outcome.unhandledErrors.map(said);
  return { tests, errors, unhandled, files: loaded, outside: outside() };
}

const outside = () => ({ ids: [...helper.loading], tokens: [...helper.tokens] });

async function firstRun({ files }) {
  const { all, chosen, notes } = await choose(files);
  const job = { active: 0, loading: false, bail: 0, files: {} };
  const result = await run(chosen, job);
  // What loads it in this process can be a server that any test talks to.
  const rest = all.filter((spec) => !chosen.includes(spec));
  if (rest.length > 0 && result.outside.tokens.length > 0) {
    const more = await run(rest, job);
    for (const part of ["tests", "errors", "unhandled", "files"]) result[part].push(...more[part]);
    result.outside = more.outside;
  }
  return { ...result, notes };
}

async function runJob(job) {
  const specs = job.specs.map(({ project: name, file }) => {
    const project = vitest.projects.find((project) => project.name === name);
    if (!project) throw new Error(`vitest has no project "${name}"`);
    return project.createSpecification(file);
  });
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
    const result = request.first ? await firstRun(request.first) : await runJob(request.run);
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
  for (const line of lines) last = last.then(() => answer(JSON.parse(line)));
});
