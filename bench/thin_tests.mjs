// Leaves out test functions of a vitest or jest test file, for compare_typescript.py.
//
//     node thin_tests.mjs NODE_MODULES        with the parser that Stryker brings
//
// Reads `{ name, source, keepEvery }` as JSON and writes `{ source, kept, leftOut }`: the first
// test stays, then every N after that. What goes becomes `void 0` with as many lines, so that
// every other line stays where it is. One `each` with its rows is one test function.

import path from 'node:path'
import { pathToFileURL } from 'node:url'

const parser = path.join(path.resolve(process.argv[2]), '@babel/parser/lib/index.js')
const babel = await import(pathToFileURL(parser).href)

const SAME = new Set(['only', 'concurrent', 'sequential', 'fails', 'failing', 'shuffle'])
const GIVEN = new Set(['each', 'for', 'runIf', 'skipIf'])
const NOT_RUN = new Set(['skip', 'todo'])

class NotSafe extends Error {}

function parse(source, name) {
  const typed = !/\.[cm]?jsx?$/.test(name)
  const plugins = ['decorators', 'explicitResourceManagement', ...(typed ? ['typescript'] : [])]
  if (!typed || name.endsWith('.tsx')) plugins.push('jsx')
  return babel.parse(source, { sourceType: 'unambiguous', attachComment: false, plugins }).program
}

function* children(node) {
  for (const [key, value] of Object.entries(node)) {
    if (key === 'loc' || key === 'extra') continue
    for (const each of Array.isArray(value) ? value : [value]) {
      if (typeof each?.type === 'string') yield each
    }
  }
}

const bare = (node) => (/^TS(As|Satisfies|NonNull)/.test(node.type) ? bare(node.expression) : node)

/** What stands in front of the arguments of a test or a describe: `test` for `it.only.each(..)`,
 * `skip` for one that does not run, or null for anything else. */
function kindOf(callee, names) {
  const node = bare(callee)
  if (node.type === 'Identifier') return names.get(node.name) ?? null
  if (node.type === 'MemberExpression' && !node.computed) {
    const { name } = node.property
    const kind = kindOf(node.object, names)
    if (!kind) {
      const object = bare(node.object)
      const whole = object.type === 'Identifier' && names.get(`${object.name}.*`)
      return (whole && BASE.get(name)) || null
    }
    if (NOT_RUN.has(name)) return 'skip'
    return SAME.has(name) ? kind : null
  }
  const given = node.type === 'CallExpression' ? node.callee : node.type === 'TaggedTemplateExpression' && node.tag
  if (given?.type === 'MemberExpression' && !given.computed && GIVEN.has(given.property.name)) {
    return kindOf(given.object, names)
  }
  return null
}

const BASE = new Map([
  ['it', 'test'], ['test', 'test'], ['describe', 'describe'], ['suite', 'describe'],
  ['xit', 'skip'], ['xtest', 'skip'], ['xdescribe', 'skip'], ['fit', 'test'], ['fdescribe', 'describe'],
])

/** The names that make tests in this file, also imported or extended under another one. */
function testNames(program) {
  const names = new Map(BASE)
  for (const statement of program.body) {
    if (statement.type === 'ImportDeclaration') {
      for (const each of statement.specifiers) {
        const kind = BASE.get(each.imported?.name ?? each.imported?.value)
        const runner = /^(vitest|@jest\/globals|@playwright\/test|bun:test|node:test)$/.test(statement.source.value)
        if (each.type === 'ImportNamespaceSpecifier') {
          if (runner) names.set(`${each.local.name}.*`, true)
        } else if (kind) {
          names.set(each.local.name, kind)
        }
      }
      continue
    }
    const declaration = statement.type === 'ExportNamedDeclaration' ? statement.declaration : statement
    if (declaration?.type !== 'VariableDeclaration') continue
    for (const { id, init } of declaration.declarations) {
      if (id.type !== 'Identifier' || !init) continue
      let from = bare(init)
      while (from.type === 'CallExpression' && from.callee.property?.name === 'extend') from = bare(from.callee.object)
      const kind = kindOf(from, names)
      if (kind) names.set(id.name, kind)
    }
  }
  return names
}

function titleOf(call, source) {
  const [first] = call.arguments
  if (first?.type === 'StringLiteral') return first.value
  return first ? source.slice(first.start, first.end).replace(/\s+/g, ' ').slice(0, 80) : `line ${call.loc.start.line}`
}

/** The tests and the describes around them, in the order of the file. */
function findTests(program, source) {
  const names = testNames(program)
  const tests = []
  const groups = []
  const visit = (node, above, inside) => {
    const kind = node.type === 'CallExpression' ? kindOf(node.callee, names) : null
    if (kind === 'test' || kind === 'skip') {
      const title = [...inside.map((group) => group.title), titleOf(node, source)].join(' > ')
      tests.push({ node, above, inside, title, runs: kind === 'test' })
      // What is inside of a test is no other one.
      return
    }
    let within = inside
    if (kind === 'describe') {
      const group = { node, above, title: titleOf(node, source) }
      groups.push(group)
      within = [...inside, group]
    }
    for (const child of children(node)) visit(child, [...above, node], within)
  }
  visit(program, [], [])
  return { tests, groups }
}

/** `void 0` can stand for a call whose value nothing uses. */
function checkUnused({ node, above, title }) {
  let inner = node
  for (const outer of above.toReversed()) {
    if (outer.type === 'ExpressionStatement') return
    if (outer.type === 'ArrowFunctionExpression' && outer.body === inner) return
    const passes =
      outer.type === 'AwaitExpression' ||
      (outer.type === 'LogicalExpression' && outer.right === inner) ||
      (outer.type === 'ConditionalExpression' && outer.test !== inner)
    if (outer.type === 'ReturnStatement') return
    if (!passes) break
    inner = outer
  }
  throw new NotSafe(`line ${node.loc.start.line}: the value of the test \`${title}\` is used`)
}

function thin({ name, source, keepEvery }) {
  const { tests, groups } = findTests(parse(source, name), source)
  const running = tests.filter((test) => test.runs)
  const kept = running.filter((_, at) => at % keepEvery === 0)
  const gone = new Set(running.filter((_, at) => at % keepEvery !== 0))
  // vitest and jest fail on a describe that has no test left.
  const emptied = groups.filter((group) => {
    const own = tests.filter((test) => test.inside.includes(group))
    return own.length && own.every((test) => gone.has(test))
  })
  const removed = [...emptied, ...gone]
  removed.forEach(checkUnused)
  const outer = removed.filter(
    ({ node }) => !removed.some((other) => other.node !== node && other.node.start <= node.start && node.end <= other.node.end),
  )
  let text = source
  for (const { node } of outer.sort((a, b) => b.node.start - a.node.start)) {
    const lines = source.slice(node.start, node.end).match(/\r\n|[\n\r\u2028\u2029]/g) ?? []
    text = `${text.slice(0, node.start)}void 0${lines.join('')}${text.slice(node.end)}`
  }
  const titles = (some) => some.map((test) => test.title)
  const again = titles(findTests(parse(text, name), text).tests.filter((test) => test.runs))
  if (JSON.stringify(again) !== JSON.stringify(titles(kept))) {
    throw new NotSafe('the rewritten test file does not hold exactly the tests that should stay')
  }
  return { source: text, kept: titles(kept), leftOut: titles([...gone]) }
}

let input = ''
for await (const part of process.stdin.setEncoding('utf8')) input += part
let answer
try {
  answer = thin(JSON.parse(input))
} catch (error) {
  answer = { error: error.message.split('\n')[0] }
}
process.stdout.write(JSON.stringify(answer))
