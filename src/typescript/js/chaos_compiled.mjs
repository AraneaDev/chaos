// Node keeps what it has compiled of vitest and of the packages of the project, for the processes
// of the same audit. Each worker loads the same thousands of functions again.
//
// Node looks at the text of a file before it uses what it has kept, so a file that has changed is
// compiled again. A test must not see any of this. So it is turned on by a call and not by a
// variable, in a small file that then loads the worker of vitest. Chaos gives no folder for it when
// code of the project works with this itself, see `own_cache.rs`.
import { createHash } from "node:crypto";
import { existsSync, renameSync, writeFileSync } from "node:fs";
import module from "node:module";
import path from "node:path";
import process from "node:process";
import { pathToFileURL } from "node:url";

const { stringify } = JSON;
const { flushCompileCache } = module;

// With one of these the user or a tool has a say in it.
const SETTINGS = ["NODE_COMPILE_CACHE", "NODE_DISABLE_COMPILE_CACHE", "NODE_V8_COVERAGE"];

let folder;

// Turns it on in this process. Call this before anything of the project is loaded. Node has all
// that this needs from 22.10 on.
export function keepCompiled(at) {
  if (!at || !module.enableCompileCache || !flushCompileCache) return;
  if (SETTINGS.some((name) => process.env[name] !== undefined)) return;
  module.enableCompileCache(at);
  if (module.getCompileCacheDir()) folder = at;
}

// Whether it is on. With a setting of the user it is not, and then Chaos writes nothing there.
export const isKept = () => folder !== undefined;

// Writes down what this process has compiled so far. It can be killed at any time.
export function writeCompiled() {
  if (folder) flushCompileCache();
}

// The file to start in the place of `entry`, a module that vitest starts a process with.
const written = new Map();
export function entryFor(entry, { here, own }) {
  if (!folder) return entry;
  if (written.has(entry)) return written.get(entry);
  const text = [
    'import module from "node:module";',
    'import process from "node:process";',
    `process.argv[1] = ${stringify(entry)};`,
    `module.enableCompileCache(${stringify(folder)});`,
    `await import(${stringify(pathToFileURL(entry).href)});`,
  ].join("\n");
  const name = createHash("sha256").update(text).digest("hex").slice(0, 16);
  const file = path.join(here, `worker-${name}.mjs`);
  if (!existsSync(file)) {
    const whole = path.join(own, `worker-${name}.mjs`);
    writeFileSync(whole, text);
    renameSync(whole, file);
  }
  written.set(entry, file);
  return file;
}
