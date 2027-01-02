// The part of stryker_gaps.py that needs Stryker's own instrumenter and the parser it brings.
//
//     node stryker_gaps.mjs NODE_MODULES
//
// Reads one line of JSON for each file, `{ name, source, listing }` with what `chaos audit
// --list --json` says about it, or null when Chaos cannot read it, and writes one line back: `{ gaps, counts }` or `{ error }`.
//
// What Stryker changes comes out of its instrumenter itself. A change is put into the tree of
// the file in the way Stryker does it and is written out with the printer Stryker uses. A
// change of Chaos is typed into the text of the file. Both texts are then parsed again and
// compared as trees, without places, brackets, comments and types. Only the statement of the
// file that has the change in it is compared, since the rest is the same.

import { createHash } from 'node:crypto'
import path from 'node:path'
import readline from 'node:readline'
import { pathToFileURL } from 'node:url'

const modules = path.resolve(process.argv[2])
const load = (file) => import(pathToFileURL(path.join(modules, file)).href)
const { Instrumenter } = await load('@stryker-mutator/instrumenter/dist/src/instrumenter.js')
const { createParser } = await load('@stryker-mutator/instrumenter/dist/src/parsers/index.js')
const { transformBabel } = await load('@stryker-mutator/instrumenter/dist/src/transformers/babel-transformer.js')
const { allMutators } = await load('@stryker-mutator/instrumenter/dist/src/mutators/index.js')
const babel = await load('@babel/parser/lib/index.js')
const printer = await load('@babel/generator/lib/index.js')
const generate = printer.default?.default ?? printer.default ?? printer.generate

// What each tool puts into an empty text and into an empty array. As in
// src/typescript/find/literals.rs, which a test compares.
const TEXT = { stryker: 'Stryker was here!', chaos: 'Changed the text!' }
const ITEM = { stryker: 'Stryker was here', chaos: 'Changed the item' }
// As in src/typescript/instrument.rs, which a test compares: a fault of Chaos, no exception.
const BREAKS_FILE = 'the file cannot be read with it'

// --- Reading -------------------------------------------------------------------------------

// What Stryker's parsers read by default.
const SCRIPT = [
  'doExpressions', 'exportDefaultFrom', 'functionBind', 'functionSent',
  ['pipelineOperator', { proposal: 'fsharp' }], 'throwExpressions', 'v8intrinsic',
  'partialApplication', 'decorators', 'jsx',
]
const TYPED = ['typescript', 'decorators', 'decoratorAutoAccessors', 'explicitResourceManagement']

function pluginsFor(name) {
  if (/\.[cm]?jsx?$/.test(name)) return SCRIPT
  return name.endsWith('.tsx') ? [...TYPED, 'jsx'] : TYPED
}

function parse(text, name, more = {}) {
  return babel.parse(text, {
    sourceType: 'module',
    allowUndeclaredExports: true,
    attachComment: false,
    plugins: pluginsFor(name),
    ...more,
  }).program
}

const isNode = (value) => typeof value?.type === 'string'

/** Calls `visit(node, parent, key, index)` for every node, a parent before what is in it. */
function walk(node, visit, parent, key, index) {
  visit(node, parent, key, index)
  for (const name of Object.keys(node)) {
    if (NOT_CODE.has(name)) continue
    const value = node[name]
    if (Array.isArray(value)) {
      value.forEach((each, at) => isNode(each) && walk(each, visit, node, name, at))
    } else if (isNode(value)) {
      walk(value, visit, node, name)
    }
  }
}

// --- The same program ----------------------------------------------------------------------

const NOT_CODE = new Set([
  'type', 'start', 'end', 'loc', 'range', 'extra', 'errors', 'tokens', 'comments',
  'leadingComments', 'innerComments', 'trailingComments',
])
// `{ a }` is `{ a: a }`, and the rest are types.
const SAME_WITHOUT = new Set([
  'shorthand', 'typeAnnotation', 'typeParameters', 'typeArguments', 'returnType', 'predicate',
  'superTypeParameters', 'superTypeArguments', 'implements', 'definite',
])
const ONLY_TYPED = new Set([
  'TSAsExpression', 'TSSatisfiesExpression', 'TSNonNullExpression', 'TSTypeAssertion',
  'TSInstantiationExpression',
])
const LISTS = new Set(['Program', 'BlockStatement', 'StaticBlock', 'SwitchCase', 'TSModuleBlock'])
const NOTHING = '{}'

class NotValid extends Error {}

/** The tree of a program as text, the same for two programs only when no program can tell
 * them apart. */
function canonical(node) {
  if (ONLY_TYPED.has(node.type)) return canonical(node.expression)
  if (node.type === 'EmptyStatement') return NOTHING
  if (node.type === 'RegExpLiteral') checkRegex(node)
  if (node.type === 'LogicalExpression') return `${node.operator}(${sides(node, node.operator).map(canonical).join()})`
  if (node.type === 'SequenceExpression') return `,(${steps(node).map(canonical).join()})`
  const parts = []
  let runs = []
  if (givesUndefined(node)) {
    const params = neededParameters(node.params)
    if (params.length < node.params.length) return canonical({ ...node, params })
  }
  const keys = []
  for (const key in node) {
    const value = node[key]
    if (value === null || value === undefined || (value === false && key !== 'value')) continue
    if (!NOT_CODE.has(key) && !SAME_WITHOUT.has(key)) keys.push(key)
  }
  for (const key of keys.sort()) {
    const value = node[key]
    let text
    if (Array.isArray(value)) {
      let each = value.map((one) => (isNode(one) ? canonical(one) : JSON.stringify(one)))
      // An empty statement or block between others does nothing.
      if (LISTS.has(node.type) && (key === 'body' || key === 'consequent')) {
        runs = each = each.filter((one) => one !== NOTHING)
      }
      text = `[${each.join()}]`
    } else if (isNode(value)) {
      text = canonical(value)
      if (key === 'alternate' && text === NOTHING) continue
    } else {
      const plain = typeof value === 'string' || Number.isFinite(value) || typeof value === 'object'
      text = plain ? JSON.stringify(value) : `${typeof value} ${value}`
    }
    parts.push(`${key}:${text}`)
  }
  if (node.type === 'BlockStatement' && parts.every((part) => /^(body|directives):\[\]$/.test(part))) {
    return NOTHING
  }
  // The printer puts some single statements in a block.
  if (node.type === 'BlockStatement' && !node.directives.length && runs.length === 1) {
    if (!/^\w*Declaration\(/.test(runs[0])) return runs[0]
  }
  return `${node.type}(${parts.join()})`
}

/** The parameters that a function without a body to use them in still needs. Those from the
 * first one with a default value on do not count for its `length`, and then a name by itself,
 * with a plain value or with all that is left does nothing. */
function neededParameters(parameters) {
  const from = parameters.findIndex((each) => /^(AssignmentPattern|RestElement)$/.test(each.type))
  const idle = (each) =>
    each.type === 'Identifier' ||
    (each.type === 'RestElement' && each.argument.type === 'Identifier') ||
    (each.type === 'AssignmentPattern' && each.left.type === 'Identifier' && /^(String|Numeric|Boolean|Null)Literal$/.test(each.right.type))
  let end = parameters.length
  // With one of this name it gives something else.
  if (parameters.some((each) => canonical(each).includes('name:"undefined"'))) return parameters
  while (from >= 0 && end > from && idle(parameters[end - 1])) end--
  return parameters.slice(0, end)
}

const givesUndefined = (node) =>
  node.type === 'ArrowFunctionExpression' && node.body.type === 'Identifier' && node.body.name === 'undefined'

/** What a chain of one logical operator goes over. `a || (b || c)` and `(a || b) || c` ask the
 * same in the same order and give the same value. */
function sides(node, operator) {
  while (ONLY_TYPED.has(node.type)) node = node.expression
  if (node.type !== 'LogicalExpression' || node.operator !== operator) return [node]
  return [...sides(node.left, operator), ...sides(node.right, operator)]
}

/** `(a, b), c` and `a, (b, c)` do the same one after the other. */
const steps = (node) => (node.type === 'SequenceExpression' ? node.expressions.flatMap(steps) : [node])

/** A file with a regular expression that is not valid does not load. */
function checkRegex(node) {
  try {
    new RegExp(node.pattern, node.flags)
  } catch {
    throw new NotValid()
  }
}

/** A hash of the program `text` as `canonical` gives it, or null when it does not compile. One
 * long function can have thousands of changes, and the texts themselves do not fit in memory. */
function program(text, name) {
  try {
    // With something in front of it a text at the start is no directive.
    return createHash('sha256').update(canonical(parse(`;${text}`, name))).digest('base64')
  } catch (error) {
    if (error instanceof NotValid || error.code === 'BABEL_PARSER_SYNTAX_ERROR') return null
    throw error
  }
}

// --- The file ------------------------------------------------------------------------------

const keyOf = (node) => `${node.type}:${node.start}:${node.end}`
const isType = (type) => type.startsWith('TS') && !ONLY_TYPED.has(type)
const EXPRESSION = /Expression$|Literal$|^Identifier$|^Super$|^Import$|^JSX(Element|Fragment)$|^TSTypeAssertion$/

class File {
  constructor(source, name) {
    this.source = source
    this.name = name
    this.program = parse(source, name)
    /** Where each node stands: `[parent, key, index]`. */
    this.places = new Map()
    /** The outermost expression at `start:end`. */
    this.expressions = new Map()
    /** The statements that are an expression, by where they start. */
    this.starts = new Map()
    walk(this.program, (node, parent, key, index) => {
      if (!parent) return
      if (node.type === 'ExpressionStatement') this.starts.set(node.start, node)
      const id = keyOf(node)
      if (!this.places.has(id)) this.places.set(id, { node, parent, key, index })
      const span = `${node.start}:${node.end}`
      if (EXPRESSION.test(node.type) && !isType(node.type) && !this.expressions.has(span)) {
        this.expressions.set(span, { node, parent, key, index })
      }
    })
    this.parts = this.program.body.map((statement) => ({
      statement,
      start: statement.start,
      end: statement.end,
      made: new Map(),
      leftOut: new Map(),
      covered: new Set(),
      unchanged: program(source.slice(statement.start, statement.end), name),
    }))
  }

  /** Whether the printer gives back the same program. Where it does not, nothing that Stryker
   * changes could be compared. */
  isPrinted(part) {
    return program(print(part.statement), this.name) === part.unchanged
  }

  /** The statement of the file that has all of this in it. */
  partAt(start, end) {
    return this.parts.find((part) => part.start <= start && end <= part.end)
  }

  /** The program with `replacement` in the place of a node, as Stryker makes it. */
  replaced(part, node, replacement) {
    if (node === part.statement) return program(print(replacement), this.name)
    const { parent, key, index } = this.places.get(keyOf(node))
    const holder = index === undefined ? parent : parent[key]
    const at = index === undefined ? key : index
    holder[at] = replacement
    try {
      return program(print(part.statement), this.name)
    } finally {
      holder[at] = node
    }
  }

  /** The program with a change of Chaos typed in, with brackets where docs/languages/typescript.md says. */
  typed(part, change) {
    let { start, end, written } = change
    // A statement without a semicolon is as long as what it consists of.
    const place = written !== ';' && this.expressions.get(`${start}:${end}`)
    if (place && this.takesBrackets(place, written)) written = `(${written})`
    let before = this.source.slice(part.start, start)
    let after = this.source.slice(end, part.end)
    const statement = this.starts.get(start)
    if (statement && written.startsWith('(')) {
      // A bracket would go on with a line before it that has no semicolon.
      before += '{;'
      after = `${this.source.slice(end, statement.end)}}${this.source.slice(statement.end, part.end)}`
    }
    return program(before + written + after, this.name)
  }

  takesBrackets({ node, parent, key }, written) {
    // The name of a method and the text after a tag are no expressions of their own.
    if (key === 'key' && !parent.computed) return false
    if (key === 'quasi') return false
    // A bracket ends what a `?.` before it skips, so a link of a chain has none.
    if (!isLink(node) || !(key === 'object' || key === 'callee' || key === 'expression')) return true
    const goesOn = parent.type.startsWith('Optional') || parent.type === 'TSNonNullExpression'
    if (!goesOn || node.extra?.parenthesized) return true
    // By itself it can have an `await` or the name of a private field in a wrong place.
    const code = parse(`(${written})`, this.name, { errorRecovery: true }).body[0].expression
    return !/^(Optional)?(Member|Call)Expression$|^TSNonNull|^Identifier$/.test(code.type)
  }
}

function isLink(node) {
  return node.type.startsWith('Optional') || (node.type === 'TSNonNullExpression' && isLink(node.expression))
}

/** The text of a tree. The printer leaves out brackets that the tree does not need, and then
 * `(a < b) > (c)` would be read as a call with a type. */
function print(node) {
  const open = []
  walk(node, (each, parent, key, index) => {
    if (parent && each.type === 'BinaryExpression' && each.operator.startsWith('<')) {
      const [holder, at] = index === undefined ? [parent, key] : [parent[key], index]
      open.push({ holder, at, each })
    }
  })
  for (const { holder, at, each } of open) {
    holder[at] = { type: 'ParenthesizedExpression', expression: each }
  }
  try {
    return generate(node, { comments: false }).code
  } finally {
    for (const { holder, at, each } of open) holder[at] = each
  }
}

// --- The changes ---------------------------------------------------------------------------

const quiet = () => {}
// Stryker names a regular expression that it cannot read there, with what it expected.
console.error = quiet
const log = {
  isDebugEnabled: () => false, isInfoEnabled: () => false, isTraceEnabled: () => false,
  trace: quiet, debug: quiet, info: quiet, warn: quiet, error: quiet, fatal: quiet,
}

/** Takes every mutant and writes none of them, so that one Stryker has no place for does not
 * stop it from listing the others. */
const ANYWHERE = { name: 'anywhere', canPlace: () => true, place: quiet }

/** Every mutant of Stryker's instrumenter, with the node it changes and what it becomes. */
async function strykerChanges(source, name) {
  let mutants
  const watched = (tree, collector, context) => {
    transformBabel(tree, collector, context, allMutators, [ANYWHERE])
    mutants = collector.mutants
  }
  const options = { plugins: null, excludedMutations: [], ignorers: [], noHeader: true }
  const instrumenter = new Instrumenter(log, createParser, () => '', watched)
  try {
    await instrumenter.instrument([{ name, content: source, mutate: true }], options)
  } catch (error) {
    throw new Error(`Stryker cannot read it: ${error.message}`)
  }
  return mutants
}

/** Places in the text, which counts in UTF-16, for the bytes that Chaos counts in. */
function offsets(source) {
  const bytes = Buffer.from(source)
  if (bytes.length === source.length) return (at) => at
  const places = new Uint32Array(bytes.length + 1)
  let at = 0
  let unit = 0
  for (const character of source) {
    places[at] = unit
    at += Buffer.byteLength(character)
    unit += character.length
  }
  places[at] = unit
  return (byte) => places[byte]
}

// --- What Chaos does otherwise on purpose --------------------------------------------------

/** The same change with the text that Chaos puts into what was empty, or null. */
function withOwnText(replacement) {
  const own = structuredClone(replacement)
  if (own.type === 'ArrayExpression') {
    const [item, ...others] = own.elements
    if (others.length || item?.type !== 'StringLiteral' || item.value !== ITEM.stryker) return null
    own.elements = [{ type: 'StringLiteral', value: ITEM.chaos }]
    return own
  }
  if (own.type === 'StringLiteral' && own.value === TEXT.stryker) {
    return { type: 'StringLiteral', value: TEXT.chaos }
  }
  if (own.type === 'TemplateLiteral' && own.quasis.length === 1 && own.quasis[0].value.raw === TEXT.stryker) {
    own.quasis[0].value = { raw: TEXT.chaos, cooked: TEXT.chaos }
    return own
  }
  return null
}

function exception(file, part, mutant, node) {
  const own = withOwnText(mutant.replacement)
  if (own && part.made.has(file.replaced(part, node, own))) {
    return 'another text of the same shape in what was empty'
  }
  const parent = file.places.get(keyOf(mutant.original))?.parent
  const names = ['ExportSpecifier', 'ExportNamespaceSpecifier']
  if (names.includes(parent?.type) && node.type === 'StringLiteral') {
    return 'the name of an export, with which Stryker stops on the whole file'
  }
  return null
}

/** What Chaos says itself that it does not do here. */
function notMade(part, tree, node, listing) {
  const reason = part.leftOut.get(tree)
  if (reason) return reason
  const skipped = listing.skipped.find((each) => each.start === node.start && each.end === node.end)
  return skipped?.reason
}

/** A name for gaps that are of one sort. */
function kindOf(mutant, node) {
  if (mutant.mutatorName !== 'ArrowFunction') {
    const sign = node.operator ?? ''
    return [mutant.mutatorName, node.type, sign].filter(Boolean).join(' ')
  }
  const needed = neededParameters(node.params)
  const simple = needed.every((each) => each.type === 'Identifier')
  const parameters = !needed.length ? 'no parameters' : simple ? 'plain parameters' : 'parameters that do something'
  return `ArrowFunction ${node.async ? 'async, ' : ''}${parameters}`
}

// --- One file ------------------------------------------------------------------------------

const short = (text) => {
  const line = text.replace(/\s+/g, ' ').trim()
  return line.length > 160 ? `${line.slice(0, 157)}...` : line
}

async function compare({ name, source, listing }) {
  const mutants = await strykerChanges(source, name)
  if (!listing) throw new Error(`Chaos cannot read it and Stryker makes ${mutants.length} changes`)
  const file = new File(source, name)
  const misprinted = file.parts.find((part) => !file.isPrinted(part))
  if (misprinted) {
    throw new Error(`the printer gives another program for line ${misprinted.statement.loc.start.line}`)
  }
  const place = offsets(source)
  const covers = listing.covered.map((each) => each.covered_by)
  for (const each of [...listing.mutants, ...listing.left_out, ...listing.skipped, ...listing.covered, ...covers]) {
    each.start = place(each.start)
    each.end = place(each.end)
  }
  // Only a change that is made itself, on the same line, can cover another one.
  const hasCover = ({ line, covered_by: cover }) => cover.line === line
    && listing.mutants.some((each) => Object.keys(cover).every((key) => each[key] === cover[key]))
  const gaps = []
  const counts = {}
  const count = (what) => (counts[what] = (counts[what] ?? 0) + 1)

  const broken = (each, fault) =>
    gaps.push({
      line: each.line, kind: `${each.mutator} of Chaos ${fault}`,
      original: short(each.original), replacement: short(each.written), chaos: [],
    })
  for (const each of [...listing.mutants, ...listing.left_out, ...listing.covered]) {
    const part = file.partAt(each.start, each.end)
    const tree = part && file.typed(part, each)
    if (each.reason === BREAKS_FILE || !tree) broken(each, 'does not compile')
    else if (tree === part.unchanged) count('of Chaos that change nothing')
    else if (each.reason) part.leftOut.set(tree, each.reason)
    else if (each.covered_by) {
      if (hasCover(each)) part.covered.add(tree)
    }
    else part.made.set(tree, each)
  }

  for (const mutant of mutants) {
    const { start, end, loc } = mutant.original
    const node = file.places.get(keyOf(mutant.original))?.node
    const part = file.partAt(start, end)
    if (!node || !part) throw new Error(`no ${mutant.original.type} on line ${loc.start.line}`)
    const tree = file.replaced(part, node, mutant.replacement)
    let reason
    if (tree === null) count('does not compile')
    else if (tree === part.unchanged) count('changes nothing')
    else if (part.made.has(tree)) count('made by Chaos')
    else if (part.covered.has(tree)) count('covered by another change on the same line')
    else if ((reason = exception(file, part, mutant, node))) count(`exception: ${reason}`)
    else if ((reason = notMade(part, tree, node, listing))) count(`reported as skipped: ${reason}`)
    else {
      const inside = node.type === 'ArrowFunctionExpression' ? node.body : node
      const there = listing.mutants.filter((each) => each.start === inside.start && each.end === inside.end)
      gaps.push({
        line: loc.start.line,
        kind: kindOf(mutant, node),
        original: short(source.slice(start, end)),
        replacement: short(mutant.replacementCode),
        chaos: there.map((each) => short(`${each.original} -> ${each.written}`)),
      })
    }
  }
  return { gaps, counts }
}

for await (const line of readline.createInterface({ input: process.stdin })) {
  let answer
  try {
    answer = await compare(JSON.parse(line))
  } catch (error) {
    answer = { error: error.message.split('\n')[0] }
  }
  process.stdout.write(`${JSON.stringify(answer)}\n`)
}
