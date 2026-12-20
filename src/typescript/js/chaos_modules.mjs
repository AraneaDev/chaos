// What Vite and vitest have compiled, and whether it may be used again.
//
// The process of a session stays, and with it the modules that Vite has compiled. Plain vitest
// starts with none. A test can write a file and then import it, and what a module is made of can
// be anything: a `package.json` on the way, where a link leads, what a plugin reads. So nothing
// here asks what a module was made of. Chaos puts the whole copy of the project back before each
// job. A module is used again only when it was compiled while the copy was like that, and only as
// long as nothing at all has changed in there. After a change, what is asked for is compiled again.
//
// Sessions share what they have compiled in a folder. The same holds for that.
import { createHash } from "node:crypto";
import { existsSync, linkSync, readFileSync } from "node:fs";
import path from "node:path";
import { Copy } from "./chaos_copy.mjs";

// A config or a global setup runs in this process and can change these.
const { Map, Object, RegExp, Set, String, WeakMap, WeakSet } = globalThis;
const { stringify } = JSON;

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
const isOwn = (vite) => vite.plugins.every((plugin) => OWN_PLUGINS.has(plugin.name));

export class Modules {
  // `copy` is that of the project, `folder` is of this session, `here` has the files of Chaos,
  // `state` says what the copy was put back to before this session, `audited` is the file with
  // the mutants, and `active` the mutant that is on from the start.
  constructor({ copy, folder, here, state, audited, active }) {
    Object.assign(this, { folder, here, startedWith: active, active });
    this.copy = new Copy(copy);
    this.state = `${state} ${hash(readFileSync(audited))}`;
    // Counts the times that the copy was put back.
    this.turn = 0;
    this.graphs = [];
    this.resolvers = new Set();
    // Compiled while the copy was as it is put back.
    this.clean = new WeakSet();
    // Where vitest keeps the text of a module, while that may not be used.
    this.places = new WeakMap();
    this.asked = new Set();
    // What Vite knew of each `package.json` when the copy was last as it is put back.
    this.packages = new Map();
  }

  // Every project and each of its environments has a graph.
  watch(vitest, projects) {
    this.cache ??= vitest._fsCache ?? vitest.cache?._modules;
    this.servers = [...new Set(projects.map(({ vite }) => vite).filter(Boolean))];
    const environments = this.servers.flatMap((vite) => Object.values(vite.environments ?? {}));
    for (const environment of new Set(environments)) {
      const graph = environment.moduleGraph;
      if (!graph) continue;
      this.graphs.push({ graph, environment });
      const update = graph.updateModuleTransformResult;
      graph.updateModuleTransformResult = (module, result) => {
        update.call(graph, module, result);
        this.note(module, environment);
      };
    }
    const self = this;
    this.resolvers = new Set([vitest, ...projects].map((one) => one._resolver).filter(Boolean));
    for (const resolver of this.resolvers) {
      // Asked for each module that a worker wants, before vitest looks for what it has.
      const original = resolver.shouldExternalize;
      resolver.shouldExternalize = async function (id, ...rest) {
        await self.check(id);
        return original.call(this, id, ...rest);
      };
    }
  }

  // Before every run, when the copy has been put back.
  async begin(active) {
    this.active = active;
    this.asked.clear();
    await this.copy.settle();
    // What the config has made is there from now on, and another session need not have that.
    if (this.turn === 0) this.isShared = !this.copy.isChanged;
    if (this.copy.isChanged) await this.goBack();
    for (const known of this.knownPackages()) this.packages.set(known, new Map(known));
    if (this.copy.hasChangedSettings) this.forgetSettings();
    if (this.copy.begin()) {
      // Nobody knows what has changed meanwhile, or whether that was a setting.
      this.clean = new WeakSet();
      this.forgetSettings();
    }
    this.hasForgotten = false;
    this.turn += 1;
    for (const { graph, environment } of this.graphs) {
      for (const module of graph.idToModuleMap.values()) {
        const result = module.transformResult;
        if (this.resolvers.size === 0) this.drop(module, environment);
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

  // Forgets a module that may not be used. As in plain vitest, it is compiled once in a run.
  async check(id) {
    const found = this.graphs.map((one) => ({ ...one, module: one.graph.getModuleById(id) }));
    const open = found.filter(({ module }) => module && !this.asked.has(module));
    if (open.length === 0) return;
    await this.copy.settle();
    if (this.copy.isChanged && !this.hasForgotten) this.forget();
    for (const { module } of open) this.asked.add(module);
    for (const { module, environment } of open) {
      const result = module.transformResult;
      const place = result && this.places.get(result);
      const isGood = result && !this.copy.isChanged && this.clean.has(module);
      if (isGood && (!place || existsSync(place))) {
        if (place) result.__vitestTmp = place;
      } else {
        this.drop(module, environment);
      }
    }
  }

  drop(module, environment) {
    module.transformResult = null;
    this.clean.delete(module);
    this.cache?.invalidateCachePath?.(environment, module.id);
  }

  // At the first change in a run: what Vite and vitest know of files from an earlier run. Plain
  // vitest has read the `package.json` of what it has compiled before the change, and keeps that.
  forget() {
    this.hasForgotten = true;
    const files = [...this.asked].map((module) => module.file ?? "");
    for (const known of this.knownPackages()) {
      for (const [name, data] of known) {
        if (!files.some((file) => file.startsWith(`${data?.dir}/`))) known.delete(name);
      }
    }
    for (const resolver of this.resolvers) resolver.externalizeConcurrentCache?.clear();
  }

  // After a run with a change: to what they knew before that.
  async goBack() {
    for (const { environment } of this.graphs) {
      const { packageCache: known, root } = environment.config;
      known?.clear();
      for (const [name, data] of this.packages.get(known) ?? []) known.set(name, data);
      if (this.turn > 0) continue;
      // The config was read while another session ran tests. Vite reads this one with the config,
      // and a lookup like this reads no more than that.
      await environment.pluginContainer.resolveId("#chaos", path.join(root, "x")).catch(() => null);
    }
    for (const { graph } of this.graphs) graph._unresolvedUrlToModuleMap?.clear();
    for (const resolver of this.resolvers) resolver.externalizeConcurrentCache?.clear();
  }

  knownPackages() {
    const all = this.graphs.map(({ environment }) => environment.config.packageCache);
    return new Set(all.filter(Boolean));
  }

  // What Vite has read of each `tsconfig.json`, which only Vite itself can reach. It reads one for
  // the first file that it compiles, so in plain vitest too a later change in the run does nothing.
  // For the same here it has to compile that file, and not find it in the folder of all sessions.
  forgetSettings() {
    this.isShared = false;
    for (const vite of this.servers) {
      const { logger } = vite.config;
      const { info } = logger;
      logger.info = () => {};
      vite.watcher?.emit("change", path.join(this.copy.top, "tsconfig.json"));
      logger.info = info;
    }
  }

  // Remembers that a module was compiled from the copy as it is put back, if that is so. A change
  // shows a moment later.
  async note(module, environment) {
    this.clean.delete(module);
    const { turn } = this;
    if (await this.isClean(turn)) {
      const files = [module, ...module.importedModules].map((one) => one.file);
      if (this.isKnown(module, environment) && files.every((file) => this.isWatched(file))) {
        this.clean.add(module);
      }
    }
  }

  async isClean(turn) {
    await this.copy.settle();
    return turn === this.turn && !this.copy.isChanged;
  }

  // What a plugin makes up can come from anywhere.
  isKnown(module, environment) {
    const { file } = module;
    const isFile = file && path.isAbsolute(file) && !file.includes("\0") && existsSync(file);
    return isFile || isOwn(environment.config);
  }

  // Whether a change of this file would show. Packages and the files of Chaos do not change.
  isWatched(file) {
    if (!file || !path.isAbsolute(file) || file.includes("\0")) return true;
    // The folder for temporary files is below that of Chaos.
    if (path.dirname(file) === this.here) return true;
    return file.startsWith(this.copy.top + path.sep) || /[\\/]node_modules[\\/]/.test(file);
  }

  // Each session would compile everything again. vitest can keep that in a folder, here one of the
  // audit. The name of what it keeps has the text of the file in it, so a file with other switches
  // is another one. What else can make a difference is not kept, or is put in the name. Only what
  // is known to be good gets that name: until then it has a place of this session.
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
    const unsaved = new Map();
    cache.generateCachePath = function (config, environment, id, text) {
      const never = () => {
        this.saveMemoryCache(environment, id, null);
        return null;
      };
      const made = settingsOf(config, environment.config);
      // With a mutant that was on while the config loaded, that can be another config.
      if (made === undefined || self.startedWith !== 0) return never();
      if (!self.isShared || self.copy.isChanged) return never();
      // What vitest loads in its own process, such as a global setup. vitest 4 reads that back as
      // bytes, and then ends by the first error that comes with a place in the code.
      if (environment.name === "__vitest__") return never();
      if (!/\.(?:[cm]?[jt]sx?|json)$/.test(id)) return never();
      const all = `${text}\n${made}\n${self.state}`;
      const found = generateCachePath.call(this, config, environment, id, all);
      if (!found) return found;
      const module = environment.moduleGraph.getModuleById(id);
      if (existsSync(found)) {
        self.note(module, environment);
        return found;
      }
      if (self.active) return never();
      const own = path.join(self.folder, path.basename(found));
      unsaved.set(own, { found, module, turn: self.turn });
      this.saveMemoryCache(environment, id, own);
      return own;
    };
    cache.saveCachedModule = async function (own, ...rest) {
      const saved = await saveCachedModule.call(this, own, ...rest);
      const { found, module, turn } = unsaved.get(own) ?? {};
      if (unsaved.delete(own) && (await self.isClean(turn)) && self.clean.has(module)) {
        try {
          linkSync(own, found);
        } catch {
          // Another session was first, or nothing was written.
        }
      }
      return saved;
    };
    return true;
  }
}

const hash = (text) => createHash("sha256").update(text).digest("hex").slice(0, 32);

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
