// Stands in for each transformer of a jest project. It asks the real one, or takes what that has
// made before of the same file.
//
// Chaos starts another process for every test file and every mutant, and each would compile all
// files again. What a file is compiled to can depend on anything in the project, so it is kept
// only when nothing in the copy had changed before and after, and it is used again only while that
// is so. The driver knows that: `isClean` asks it. Until `keep` is called nothing is kept.
"use strict";
const { createHash } = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");
const process = require("node:process");

// Tests put spies on what is built in, and all files in a process share this module.
const { existsSync, readFileSync, renameSync, writeFileSync } = fs;
const { stringify, parse } = JSON;

// These are loaded when the first file has to be compiled. Any other is loaded at once, as jest
// does, since that can take an `await`.
const LAZY = /[\\/]node_modules[\\/](?:ts-jest|babel-jest|@swc[\\/]jest)[\\/]/;
const FLAGS = [
  "instrument",
  "supportsDynamicImport",
  "supportsExportNamespaceFrom",
  "supportsStaticESM",
  "supportsTopLevelAwait",
];

let kept;
// `folder` is where the results are, `state` is in the name of each, and `mayAdd` is whether
// what is compiled now may be put there.
exports.keep = (settings) => {
  kept = settings;
};

// `real` is the path of the transformer, `options` is what the project gives it, and `config` the
// settings of the project with its own transformers in them.
exports.createTransformer = async ({ real, options, config }) => {
  const isOurs = LAZY.test(real);
  // Chaos checks no types, and neither does a run with a mutant in plain jest with this option.
  const given = /[\\/]ts-jest[\\/]/.test(real) ? { ...options, diagnostics: false } : options;
  const finish = (loaded) => {
    const found = loaded?.__esModule ? loaded.default : loaded;
    return typeof found?.createTransformer === "function" ? found.createTransformer(given) : found;
  };
  let transformer = isOurs ? undefined : await finish(await load(real));
  const get = () => (transformer ??= finish(require(real)));
  const configString = stringify(config);
  const asked = (settings) => ({ ...settings, config, configString, transformerConfig: given });

  const nameOf = (text, file, settings) => {
    const flags = FLAGS.map((flag) => settings[flag] === true);
    const all = [kept.state, real, given, configString, flags, file, text];
    const name = createHash("sha256").update(stringify(all)).digest("hex").slice(0, 40);
    return path.join(kept.folder, `${name}.json`);
  };
  const find = (text, file, settings) => {
    if (!kept || !kept.isClean()) return {};
    const place = nameOf(text, file, settings);
    return { place, found: existsSync(place) ? parse(readFileSync(place, "utf8")) : undefined };
  };
  const add = (place, made) => {
    // With the audited file in here, what is made can depend on the mutant.
    const isKnown = place && kept.mayAdd && !globalThis.__chaos;
    if (!isKnown || typeof made?.code !== "string" || !kept.isClean()) return made;
    const whole = `${place}.${process.pid}`;
    writeFileSync(whole, stringify({ code: made.code, map: made.map }));
    renameSync(whole, place);
    return made;
  };

  const stand = {};
  if (isOurs || typeof transformer.process === "function") {
    stand.process = (text, file, settings) => {
      const { place, found } = find(text, file, settings);
      return found ?? add(place, get().process(text, file, asked(settings)));
    };
  }
  if (isOurs || typeof transformer.processAsync === "function") {
    stand.processAsync = async (text, file, settings) => {
      const { place, found } = find(text, file, settings);
      if (found) return found;
      const used = get();
      const work = used.processAsync ? "processAsync" : "process";
      return add(place, await used[work](text, file, asked(settings)));
    };
  }
  return stand;
};

async function load(file) {
  try {
    return require(file);
  } catch (error) {
    if (!["ERR_REQUIRE_ESM", "ERR_REQUIRE_ASYNC_MODULE"].includes(error?.code)) throw error;
    const { pathToFileURL } = require("node:url");
    return { __esModule: true, ...(await import(pathToFileURL(file).href)) };
  }
}
