// What Vite and vitest have compiled, and whether it still fits the files on disk.
//
// The process of a session stays, and with it the modules that Vite has compiled. Plain vitest
// starts with none. A test can write a file and then import it, and Chaos puts the files back
// after each job. So a module of an earlier run is only used again when nothing has changed that
// it was made from: its file, and the names in the folders that its imports could lead to. That is
// looked at when a worker asks for the module, since a test can have changed it just before.
//
// Sessions share what they have compiled in a folder. The same holds for that.
import { createHash } from "node:crypto";
import {
  existsSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";

// A config or a global setup runs in this process and can change these.
const { Date, Map, Number, Object, RegExp, Set, String, WeakMap } = globalThis;
const { parse, stringify } = JSON;

// The clock of a file system moves in steps of some milliseconds.
const STEP = 20;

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

const isOwn = (vite) => vite.plugins.every((plugin) => OWN_PLUGINS.has(plugin.name));

export class Modules {
  // `copy` is that of the project, `temporary` the folder for temporary files of the tests, and
  // `active` the mutant that is on from the start.
  constructor({ copy, temporary, active }) {
    Object.assign(this, { copy, temporary, startedWith: active, active });
    this.began = Date.now();
    this.graphs = [];
    this.facts = new WeakMap();
    // Where vitest keeps the text of a module, while that may not be used.
    this.places = new WeakMap();
    this.asked = new Set();
    this.names = new Map();
    this.namesBefore = new Map();
    this.unsaved = new Map();
  }

  // Every project and each of its environments has a graph.
  watch(vitest, projects) {
    this.cache ??= vitest._fsCache ?? vitest.cache?._modules;
    const environments = projects.flatMap(({ vite }) => Object.values(vite?.environments ?? {}));
    for (const environment of new Set(environments)) {
      const graph = environment.moduleGraph;
      if (!graph) continue;
      this.graphs.push({ graph, environment });
      const update = graph.updateModuleTransformResult;
      graph.updateModuleTransformResult = (module, result) => {
        update.call(graph, module, result);
        this.facts.set(module, result ? this.describe(module, environment) : undefined);
      };
    }
    const self = this;
    const resolvers = new Set([vitest, ...projects].map((one) => one._resolver).filter(Boolean));
    for (const resolver of resolvers) {
      // Asked for each module that a worker wants, before vitest looks for what it has.
      const original = resolver.shouldExternalize;
      resolver.shouldExternalize = function (id, ...rest) {
        self.check(id);
        return original.call(this, id, ...rest);
      };
    }
    this.isAsked = resolvers.size > 0;
  }

  // Before every run.
  begin(active) {
    this.active = active;
    this.began = Date.now();
    this.asked.clear();
    this.namesBefore = new Map([...this.names.keys()].map((folder) => [folder, this.namesIn(folder)]));
    for (const { graph, environment } of this.graphs) {
      for (const module of graph.idToModuleMap.values()) {
        const result = module.transformResult;
        if (!this.isAsked) this.drop(module, environment);
        else if (result?.__vitestTmp) {
          // vitest 5 hands all that has a place to a worker at once, without asking.
          this.places.set(result, result.__vitestTmp);
          result.__vitestTmp = undefined;
        }
      }
      // Vite keeps what an address without the whole name of a file led to.
      const urls = graph._unresolvedUrlToModuleMap;
      for (const [url, { file }] of urls ?? []) {
        const plain = url.replace(/^\/@fs(?=\/)/, "").replace(/\?.*$/, "");
        if (!file?.endsWith(plain) || !existsSync(file)) urls.delete(url);
      }
    }
  }

  // Forgets a module of an earlier run that does not fit any more.
  check(id) {
    for (const { graph, environment } of this.graphs) {
      const module = graph.getModuleById(id);
      if (!module || this.asked.has(module)) continue;
      this.asked.add(module);
      const result = module.transformResult;
      const place = result && this.places.get(result);
      if (result && this.fits(this.facts.get(module)) && (!place || existsSync(place))) {
        if (place) result.__vitestTmp = place;
      } else {
        this.drop(module, environment);
      }
    }
  }

  drop(module, environment) {
    module.transformResult = null;
    this.cache?.invalidateCachePath?.(environment, module.id);
  }

  fits(fact) {
    if (!fact) return false;
    for (const [file, stamp] of fact.files) if (stampOf(file).text !== stamp) return false;
    return this.sameNames(fact.folders);
  }

  sameNames(folders) {
    for (const [folder, names] of folders) if (this.namesIn(folder) !== names) return false;
    return true;
  }

  // What a module was made from. `undefined` when that can have changed while it was compiled, or
  // when nobody knows.
  describe(module, environment) {
    const isFile = (file) => file && path.isAbsolute(file) && !file.includes("\0");
    // What a plugin makes up can come from anywhere.
    if (!isFile(module.file) || !existsSync(module.file)) {
      return isOwn(environment.config) ? { files: new Map(), folders: new Map() } : undefined;
    }
    const imported = [...module.importedModules];
    // A file that a plugin said it has read.
    const read = imported.filter((one) => one.type === "asset");
    const files = this.stamps([module, ...read].map((one) => one.file).filter(isFile));
    const folders = this.foldersOf([module, ...imported].map((one) => one.file).filter(isFile));
    return files && folders && { files, folders };
  }

  stamps(files) {
    const stamps = new Map();
    for (const file of files) {
      const { text, at } = stampOf(file);
      if (at >= this.began - STEP) return undefined;
      stamps.set(file, text);
    }
    return stamps;
  }

  // The folders in which another file could take the place of one of these.
  foldersOf(files) {
    const folders = new Map();
    for (const file of files) {
      const top = [this.copy, this.temporary].find((top) => file.startsWith(top + path.sep));
      for (let at = path.dirname(file); !folders.has(at); at = path.dirname(at)) {
        const names = this.namesIn(at);
        const before = this.namesBefore.get(at);
        const isSame = before === undefined ? stampOf(at).at < this.began - STEP : before === names;
        if (!isSame) return undefined;
        folders.set(at, names);
        if (!top || at === top) break;
      }
    }
    return folders;
  }

  // The names in a folder, as a short text. Reading them again can wait until its time changes.
  namesIn(folder) {
    const { text, at } = stampOf(folder);
    const known = this.names.get(folder);
    if (known?.isOver && known.text === text) return known.names;
    const isOver = at < Date.now() - STEP;
    let names = "";
    try {
      names = hash(readdirSync(folder).sort().join("\0"));
    } catch {
      // It is gone, or nobody may read it.
    }
    this.names.set(folder, { text, names, isOver });
    return names;
  }

  // Each session would compile everything again. vitest can keep that in a folder, here one of the
  // audit. The name of what it keeps has the text of the file in it, so a file with other switches
  // is another one. What else can make a difference is not kept, or is put in the name, and beside
  // it is what its imports depend on.
  // False when this vitest does it in a way that is not known here.
  keep(cache) {
    // Older ones have nothing like it.
    if (!cache) return true;
    const { generateCachePath, saveCachedModule } = cache;
    if (!generateCachePath || !saveCachedModule || !cache.saveMemoryCache) return false;
    const self = this;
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
      if (made === undefined || self.startedWith !== 0) return never();
      // What vitest loads in its own process, such as a global setup. vitest 4 reads that back as
      // bytes, and then ends by the first error that comes with a place in the code.
      if (environment.name === "__vitest__") return never();
      if (!/\.(?:[cm]?[jt]sx?|json)$/.test(id) || CHOOSES.test(text)) return never();
      const found = generateCachePath.call(this, config, environment, id, `${text}\n${made}`);
      if (!found) return found;
      const module = environment.moduleGraph.getModuleById(id);
      if (existsSync(found)) {
        const folders = readFolders(found);
        if (folders && self.sameNames(folders)) {
          const files = self.stamps([module.file]);
          if (!module.transformResult) self.facts.set(module, files && { files, folders });
          return found;
        }
      }
      // A mutant can have made files, and then an import leads somewhere else.
      if (self.active) return never();
      rmSync(found, { force: true });
      // That would go on to speak for the one that comes in its place.
      rmSync(foldersFile(found), { force: true });
      self.unsaved.set(found, module);
      return found;
    };
    cache.saveCachedModule = async function (found, ...rest) {
      const saved = await saveCachedModule.call(this, found, ...rest);
      const fact = self.facts.get(self.unsaved.get(found));
      if (fact && self.unsaved.delete(found)) writeFolders(found, fact.folders);
      return saved;
    };
    return true;
  }
}

const hash = (text) => createHash("sha256").update(text).digest("hex").slice(0, 32);

// Only `ctime` cannot be set by a program, and it is not in what `touch` or a copy makes.
function stampOf(file) {
  try {
    const { dev, ino, size, ctimeNs } = statSync(file, { bigint: true });
    return { text: [dev, ino, size, ctimeNs].join(" "), at: Number(ctimeNs / 1000000n) };
  } catch {
    return { text: "", at: 0 };
  }
}

const foldersFile = (found) => `${found}.folders`;

function readFolders(found) {
  try {
    return new Map(parse(readFileSync(foldersFile(found), "utf8")));
  } catch {
    return undefined;
  }
}

function writeFolders(found, folders) {
  const whole = `${foldersFile(found)}.${process.pid}`;
  writeFileSync(whole, stringify([...folders]));
  renameSync(whole, foldersFile(found));
}

// What decides how a file is compiled, and `undefined` when that cannot be told.
function describeSettings(config, vite) {
  if (!isOwn(vite)) return;
  let isPlain = true;
  const { define, oxc, esbuild, json, resolve, env, mode, assetsInclude } = vite;
  const all = { define, oxc, esbuild, json, resolve, env, mode, assetsInclude, own: config.defines };
  const text = stringify(all, (name, value) => {
    if (typeof value === "function" && name !== "assetsInclude") isPlain = false;
    return value instanceof RegExp ? String(value) : value;
  });
  return isPlain ? text : undefined;
}
