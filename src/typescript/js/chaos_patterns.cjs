// Runners match many settings against whole paths: which files are tests, what is ignored, what is
// compiled and what is left alone. The copy lies somewhere else than the project, in a folder with
// other names, so `\\.cache` or `/p/` would match every file of the copy and none of the project.
// With this file those patterns see each path as it is in the project.
//
// jest makes a RegExp of such a setting itself, from a text, and sometimes joins several or adds
// to them. So each pattern gets a piece that matches nothing and changes nothing, and a RegExp
// that is made with it looks at the path in the project. A config for vitest has RegExps itself.
"use strict";
const { Object, Proxy, Reflect, RegExp, Set, String } = globalThis;

const MARK = "(?:chaos){0}";
const SEPARATOR = require("node:path").sep;

const ESCAPES = [
  (text) => text,
  (text) => text.replaceAll(/[$()*+.?[\\\]^{|}]/g, "\\$&"),
  (text) => text.replaceAll(/[$()*+.?[\\\]^{|}/]/g, "\\$&"),
  (text) => text.replaceAll("/", "\\/"),
  // In a glob, as jest writes the folder of a project.
  (text) => text.replaceAll(/[!()*?[\\\]{}]/g, "\\$&"),
  (text) => RegExp.escape?.(text) ?? text,
];

// `copy` is the folder that stands in for the folder `original`.
exports.placesOf = ({ copy, original }) => {
  const swap = (from, to) => (file) =>
    file === from || file.startsWith(from + SEPARATOR) ? to + file.slice(from.length) : file;
  const toOriginal = swap(copy, original);
  const toCopy = swap(original, copy);
  // The folder of the copy can stand in a pattern, as it is or escaped.
  const named = (text) =>
    ESCAPES.reduce((now, escape) => now.replaceAll(escape(copy), () => escape(original)), text);
  const inOriginal = (pattern) =>
    typeof pattern === "string" ? named(pattern) : new RegExp(named(pattern.source), pattern.flags);
  const mark = (pattern) => named(pattern) + MARK;

  // The settings of a project as they are for jest in the original project, as far as they say
  // which files are tests.
  const searched = (config) => ({
    ...config,
    rootDir: toOriginal(config.rootDir),
    cwd: toOriginal(config.cwd),
    roots: config.roots.map(toOriginal),
    testMatch: config.testMatch.map(inOriginal),
    testPathIgnorePatterns: config.testPathIgnorePatterns.map(inOriginal),
    testRegex: config.testRegex.map(inOriginal),
  });
  // The settings with which jest runs in the copy.
  const marked = (config) => ({
    ...config,
    modulePathIgnorePatterns: config.modulePathIgnorePatterns.map(mark),
    moduleNameMapper: config.moduleNameMapper.map(([pattern, ...rest]) => [mark(pattern), ...rest]),
    transform: config.transform.map(([pattern, ...rest]) => [mark(pattern), ...rest]),
    transformIgnorePatterns: config.transformIgnorePatterns.map(mark),
    unmockedModulePathPatterns: config.unmockedModulePathPatterns?.map(mark),
  });

  // A RegExp with the mark in it looks at the path in the project. What it has found of that is
  // given as it is in the copy.
  const see = (made) => {
    const { exec } = made;
    return Object.defineProperty(made, "exec", {
      value(text) {
        const given = String(text);
        const seen = toOriginal(given);
        const found = Reflect.apply(exec, this, [seen]);
        if (!found || seen === given) return found;
        for (const [at, part] of found.entries()) if (part) found[at] = toCopy(part);
        for (const name of Object.keys(found.groups ?? {})) {
          if (found.groups[name]) found.groups[name] = toCopy(found.groups[name]);
        }
        found.input = given;
        return found;
      },
    });
  };
  const look = (made) => (made.source.includes(MARK) ? see(made) : made);
  // From now on, for all code outside of the tests, which have a RegExp of their own.
  const install = () => {
    const Looking = new Proxy(RegExp, {
      construct: (target, given, made) => look(Reflect.construct(target, given, made)),
      apply: (target, self, given) => look(Reflect.apply(target, self, given)),
    });
    RegExp.prototype.constructor = Looking;
    globalThis.RegExp = Looking;
  };
  // Every RegExp in `value`, which is one or has some in it.
  const seeAll = (value, met = new Set()) => {
    if (typeof value !== "object" || value === null || met.has(value)) return;
    met.add(value);
    if (!(value instanceof RegExp)) return Object.values(value).forEach((one) => seeAll(one, met));
    if (!Object.hasOwn(value, "exec") && Object.isExtensible(value)) see(value);
  };
  return { install, marked, searched, seeAll, toCopy, toOriginal };
};
