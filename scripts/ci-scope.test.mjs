// Tries scripts/ci-scope.mjs on made-up histories, each in a git repository of its own, with a
// stand-in for GitHub. Run it with `node --test scripts/ci-scope.test.mjs`.

import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { after, test } from 'node:test'
import { NAMES, classify, decide, gitIn, released, verdict, wrongTitle } from './ci-scope.mjs'

const REPO = 'me/chaos'
const ROOT = join(import.meta.dirname, '..')
const made = []
after(() => made.forEach(folder => rmSync(folder, { recursive: true, force: true })))

const PLUGIN = '{\n  "name": "chaos",\n  "version": "0.0.1",\n  "author": {\n    "name": "me"\n  }\n}\n'
const FILES = {
  'Cargo.toml': '[package]\nname = "chaos"\nversion = "0.0.1"\nedition = "2024"\n\n[dependencies]\nother = "0.0.1"\n',
  'Cargo.lock': '[[package]]\nname = "chaos"\nversion = "0.0.1"\n\n[[package]]\nname = "other"\nversion = "0.0.1"\n',
  '.release-please-manifest.json': '{\n  ".": "0.0.1"\n}\n',
  '.claude-plugin/plugin.json': PLUGIN,
  'CHANGELOG.md': '# Changelog\n\n## 0.0.1\n\nThe first.\n',
  'README.md': 'read me\n',
  'docs/index.md': 'page\n',
  'src/lib.rs': 'code\n',
}
const RELEASE = {
  'Cargo.toml': FILES['Cargo.toml'].replace('0.0.1', '0.0.2'),
  'Cargo.lock': FILES['Cargo.lock'].replace('0.0.1', '0.0.2'),
  '.release-please-manifest.json': '{\n  ".": "0.0.2"\n}\n',
  '.claude-plugin/plugin.json': PLUGIN.replace('0.0.1', '0.0.2'),
  'CHANGELOG.md': '# Changelog\n\n## 0.0.2\n\n* x\n\n## 0.0.1\n\nThe first.\n',
}

/** A repository with one commit on main, and a GitHub that knows its runs. */
function world() {
  const folder = mkdtempSync(join(tmpdir(), 'ci-scope-'))
  made.push(folder)
  const git = gitIn(folder)
  git('init', '-q', '-b', 'main')
  for (const [name, value] of [['user.name', 'me'], ['user.email', 'me@example.invalid'], ['commit.gpgsign', 'false'], ['core.hooksPath', '/dev/null'], ['core.autocrlf', 'false']]) git('config', name, value)
  const head = () => git('rev-parse', 'HEAD').trim()
  const commit = files => {
    for (const [path, text] of Object.entries(files)) {
      mkdirSync(dirname(join(folder, path)), { recursive: true })
      if (text === null) rmSync(join(folder, path))
      else writeFileSync(join(folder, path), text)
    }
    git('add', '-A')
    git('commit', '-qm', 'x')
    return head()
  }
  const self = { folder, git, commit, head, runs: [], pulls: {}, asked: [] }
  self.start = commit(FILES)

  /** A branch from main with these files: its head, and the merge that GitHub makes and tests. */
  self.pull = files => {
    git('checkout', '-q', '-B', 'work', 'main')
    const its = typeof files === 'function' ? files() : commit(files)
    return { head: its, merge: self.merge(its) }
  }
  self.merge = its => {
    git('checkout', '-q', '--detach', 'main')
    git('merge', '-q', '--no-ff', '-m', 'merge', its)
    return head()
  }
  /** What a squash makes of it on main. */
  self.squash = (its, { from = REPO, known = true } = {}) => {
    git('checkout', '-q', 'main')
    const before = head()
    git('merge', '-q', '--squash', its)
    git('commit', '-qm', 'squashed')
    const sha = head()
    if (known) self.pulls[sha] = [{ merged_at: 'now', merge_commit_sha: sha, base: { ref: 'main' }, head: { sha: its, repo: { full_name: from } } }]
    return { before, sha }
  }
  /** A run that GitHub knows. `how` is the mode it ran in, `result` how the suite ended. */
  self.run = ({ sha, event = 'push', branch = 'main', merge, how = 'full', result = 'success', ...more }) => {
    const id = self.runs.length + 1
    const suite = how === 'full' ? result : 'skipped'
    const ended = ['success', 'skipped'].includes(suite) ? 'success' : 'failure'
    const jobs = [
      [NAMES.what, 'success'],
      [NAMES.small, how === 'same' ? 'skipped' : 'success'],
      [NAMES.light, how === 'light' ? 'success' : 'skipped'],
      ['ubuntu-latest / rest', suite],
      ['macos-latest / rest', how === 'full' ? 'success' : 'skipped'],
      [NAMES.all, ended],
    ].map(([name, conclusion]) => ({ name, conclusion }))
    const run = {
      id, event, head_sha: sha, head_branch: branch, path: '.github/workflows/ci.yml', status: 'completed', conclusion: ended,
      repository: { full_name: REPO }, head_repository: { full_name: REPO }, created_at: new Date().toISOString(),
      display_title: `a title (${merge ?? sha})`, html_url: `https://runs/${id}`, jobs, ...more,
    }
    self.runs.push(run)
    return run
  }
  self.api = async path => {
    self.asked.push(path)
    let found
    if ((found = /\/workflows\/ci\.yml\/runs\?head_sha=(\w+)/.exec(path))) return { workflow_runs: self.runs.filter(run => run.head_sha === found[1]) }
    if ((found = /\/actions\/runs\/(\d+)\/jobs/.exec(path))) {
      const { jobs } = self.runs.find(run => String(run.id) === found[1])
      return { total_count: jobs.length, jobs }
    }
    if ((found = /\/commits\/(\w+)\/pulls/.exec(path))) return self.pulls[found[1]] ?? []
    if ((found = /\/git\/commits\/(\w+)/.exec(path))) {
      const [tree, ...parents] = git('log', '-1', '--format=%T %P', found[1]).trim().split(' ')
      return { tree: { sha: tree }, parents: parents.filter(Boolean).map(sha => ({ sha })) }
    }
    if ((found = /\/compare\/main\.\.\.(\w+)/.exec(path))) {
      const [ahead, behind] = git('rev-list', '--left-right', '--count', `${found[1]}...main`).trim().split('\t').map(Number)
      return { status: ahead && behind ? 'diverged' : ahead ? 'ahead' : behind ? 'behind' : 'identical' }
    }
    throw new Error(`asked for ${path}`)
  }
  const ask = (sha, more) => {
    git('checkout', '-q', '--detach', sha)
    return decide({ git, api: self.api, sha, repo: REPO, own: 999, sleep: async () => {}, ...more })
  }
  self.onPull = ({ head, merge }, from = REPO, base = 'main') =>
    ask(merge, { event: 'pull_request', ref: 'refs/pull/1/merge', payload: { pull_request: { base: { ref: base }, head: { sha: head, repo: { full_name: from } } } } })
  self.onMain = ({ before, sha }, more) => ask(sha, { event: 'push', ref: 'refs/heads/main', payload: { before }, ...more })
  return self
}

const mode = async (answer, expected) => {
  const { mode, why } = await answer
  assert.equal(mode, expected, why)
  return why
}
const CODE = { 'src/lib.rs': 'better code\n' }
const DOCS = { 'docs/index.md': 'better page\n', 'README.md': 'read this\n' }

test('a pull request with code runs everything', async () => {
  const w = world()
  await mode(w.onPull(w.pull(CODE)), 'full')
})

test('a merge of a tree that passed runs nothing, also while GitHub still closes that run', async () => {
  for (const more of [{}, { status: 'in_progress', conclusion: null }]) {
    const w = world()
    const pull = w.pull(CODE)
    w.run({ sha: pull.head, event: 'pull_request', branch: 'work', merge: pull.merge, ...more })
    assert.match(await mode(w.onMain(w.squash(pull.head)), 'same'), /this exact tree passed in https:\/\/runs\/1/)
  }
})

test('a merge after main has moved runs everything', async () => {
  const w = world()
  const pull = w.pull(CODE)
  w.run({ sha: pull.head, event: 'pull_request', merge: pull.merge })
  w.git('checkout', '-q', 'main')
  w.commit({ 'src/more.rs': 'more\n' })
  await mode(w.onMain(w.squash(pull.head)), 'full')
})

test('a commit without a pull request, or with one that GitHub does not know yet, runs everything', async () => {
  const w = world()
  const pull = w.pull(CODE)
  w.run({ sha: pull.head, event: 'pull_request', merge: pull.merge })
  await mode(w.onMain(w.squash(pull.head, { known: false })), 'full')
})

test('no run is believed that did not pass, is too old or comes from elsewhere', async () => {
  const fork = { head_repository: { full_name: 'you/chaos' } }
  for (const more of [
    { result: 'failure' },
    { result: 'cancelled' },
    { result: 'skipped' },
    { conclusion: 'cancelled' },
    { jobs: [] },
    { jobs: [{ name: NAMES.all, conclusion: 'success' }] },
    { jobs: [NAMES.what, NAMES.small, NAMES.light, 'rest', NAMES.all].map(name => ({ name, conclusion: name === NAMES.all ? null : 'success' })) },
    { how: 'same' },
    { how: 'light' },
    { path: '.github/workflows/other.yml' },
    { event: 'pull_request_target' },
    { created_at: '2020-01-01T00:00:00Z' },
    { created_at: 'never' },
    { display_title: 'no commit' },
    { id: 999 },
    fork,
  ]) {
    const w = world()
    const pull = w.pull(CODE)
    w.run({ sha: pull.head, event: 'pull_request', merge: pull.merge, ...more })
    await mode(w.onMain(w.squash(pull.head)), 'full')
  }
  const w = world()
  const pull = w.pull(CODE)
  await mode(w.onMain(w.squash(pull.head)), 'full')
})

test('a title cannot name the commit of another merge', async () => {
  const w = world()
  const good = w.pull(DOCS)
  const bad = w.pull(CODE)
  const { sha, before } = w.squash(bad.head)
  // The run was for `good`, and claims the merge of `bad`.
  w.pulls[sha][0].head.sha = good.head
  w.run({ sha: good.head, event: 'pull_request', merge: bad.merge })
  await mode(w.onMain({ sha, before }), 'full')
})

test('a merged pull request from a fork runs everything, whatever its runs say', async () => {
  const w = world()
  const pull = w.pull(CODE)
  w.run({ sha: pull.head, event: 'pull_request', merge: pull.merge, head_repository: { full_name: 'you/chaos' } })
  await mode(w.onMain(w.squash(pull.head, { from: 'you/chaos' })), 'full')
  const other = world()
  const same = other.pull(CODE)
  other.run({ sha: same.head, event: 'pull_request', merge: same.merge })
  await mode(other.onMain(other.squash(same.head, { from: 'you/chaos' })), 'full')
  await mode(other.onPull(same, 'you/chaos'), 'full')
})

test('when GitHub gives no answer everything runs', async () => {
  const w = world()
  const pull = w.pull(CODE)
  const docs = w.pull(DOCS)
  const api = async () => { throw new Error('GitHub says 502') }
  assert.match(await mode(w.onMain(w.squash(docs.head), { api }), 'full'), /502/)
  w.api = api
  await mode(w.onPull(pull), 'full')
  // Docs need no word of GitHub on a pull request.
  await mode(w.onPull(docs), 'docs')
})

test('a pull request for a commit that passed by hand runs nothing, unless main has moved', async () => {
  const w = world()
  const pull = w.pull(CODE)
  w.run({ sha: pull.head, event: 'workflow_dispatch', branch: 'work' })
  await mode(w.onPull(pull), 'same')
  w.git('checkout', '-q', 'main')
  w.commit({ 'src/more.rs': 'more\n' })
  await mode(w.onPull({ head: pull.head, merge: w.merge(pull.head) }), 'full')
})

test('a run by hand always runs everything', async () => {
  const w = world()
  w.run({ sha: w.start })
  await mode(w.onMain({ sha: w.start }, { event: 'workflow_dispatch' }), 'full')
})

test('docs run one job on a pull request, also from a fork', async () => {
  const w = world()
  const pull = w.pull(DOCS)
  await mode(w.onPull(pull), 'docs')
  await mode(w.onPull(pull, 'you/chaos'), 'docs')
  await mode(w.onPull(w.pull({ 'README.md': 'x\n' })), 'docs')
  await mode(w.onPull(w.pull({ 'docs/index.md': null, 'docs/a b"\n.md': 'x\n', 'website/a.mjs': 'x\n' })), 'docs')
})

test('a pull request for another branch than main runs everything', async () => {
  const w = world()
  await mode(w.onPull(w.pull(DOCS), REPO, 'feature'), 'full')
  await mode(w.onPull(w.pull(RELEASE), REPO, 'feature'), 'full')
})

test('docs on main need a green commit before them', async () => {
  const before = async (more, expected) => {
    const w = world()
    if (more) w.run({ sha: w.start, ...more })
    const pull = w.pull(DOCS)
    await mode(w.onMain(w.squash(pull.head)), expected)
  }
  await before({}, 'docs')
  await before({ how: 'light' }, 'docs')
  await before({ how: 'same' }, 'docs')
  await before({ event: 'workflow_dispatch' }, 'docs')
  await before({ created_at: '2020-01-01T00:00:00Z' }, 'docs')
  await before(undefined, 'full')
  await before({ result: 'failure' }, 'full')
  await before({ result: 'cancelled' }, 'full')
  await before({ branch: 'work' }, 'full')
  await before({ event: 'pull_request' }, 'full')
  await before({ head_repository: { full_name: 'you/chaos' } }, 'full')
})

test('docs on main wait for the run of the commit before them', async () => {
  for (const [ends, expected] of [['success', 'docs'], ['failure', 'full']]) {
    const w = world()
    const run = w.run({ sha: w.start, status: 'in_progress', conclusion: null })
    const { jobs } = run
    run.jobs = jobs.map(job => (job.name === NAMES.all ? { ...job, conclusion: null } : job))
    let slept = 0
    const sleep = async () => {
      slept++
      if (slept === 12) Object.assign(run, { status: 'completed', conclusion: ends, jobs: ends === 'success' ? jobs : [] })
    }
    await mode(w.onMain(w.squash(w.pull(DOCS).head), { sleep }), expected)
    assert.equal(slept, 12)
  }
  const w = world()
  w.run({ sha: w.start, status: 'queued', conclusion: null, jobs: [] })
  await mode(w.onMain(w.squash(w.pull(DOCS).head)), 'full')
})

test('a push of more than one commit runs everything', async () => {
  const w = world()
  w.run({ sha: w.start })
  const { sha } = w.squash(w.pull(DOCS).head)
  await mode(w.onMain({ sha, before: 'f'.repeat(40) }), 'full')
})

test('an unknown path, a workflow, a script or a link runs everything', async () => {
  for (const path of ['new.txt', 'docs.md', 'NOTES.md', 'src/README.md', 'bench/README.md', 'skills/chaos/SKILL.md', '.github/workflows/ci.yml', '.github/notes.md', 'scripts/a.sh', 'release/README.md', 'Docs/a.md']) {
    const w = world()
    await mode(w.onPull(w.pull({ ...DOCS, [path]: 'x\n' })), 'full')
  }
  const w = world()
  await mode(w.onPull(w.pull(() => {
    symlinkSync('../src/lib.rs', join(w.folder, 'docs/link.md'))
    return w.commit({})
  })), 'full')
  // A file that moves from the code to the docs is gone from the code.
  await mode(w.onPull(w.pull({ 'src/lib.rs': null, 'docs/lib.rs': 'code\n' })), 'full')
})

test('a new version runs one job, on main only after a green commit', async () => {
  const w = world()
  const pull = w.pull(RELEASE)
  await mode(w.onPull(pull), 'release')
  const merged = w.squash(pull.head)
  await mode(w.onMain(merged), 'full')
  w.run({ sha: w.start })
  await mode(w.onMain(merged), 'release')
})

test('a new version with anything else runs everything', async () => {
  const edit = (path, from, to) => ({ [path]: RELEASE[path].replace(from, to) })
  for (const more of [
    edit('Cargo.toml', '2024"\n', '2024"\nbuild = "other.rs"\n'),
    edit('Cargo.toml', 'other = "0.0.1"', 'other = "0.0.2"'),
    edit('Cargo.toml', '0.0.2', '0.0.3'),
    edit('Cargo.lock', 'name = "other"\nversion = "0.0.1"', 'name = "other"\nversion = "0.0.2"'),
    edit('Cargo.lock', '0.0.2', '0.0.1'),
    edit('.claude-plugin/plugin.json', '"me"', '"you"'),
    edit('.claude-plugin/plugin.json', '0.0.2', '0.0.3'),
    edit('.release-please-manifest.json', '"\n}', '",\n  "a": "1.0.0"\n}'),
    edit('CHANGELOG.md', 'The first.', 'The last.'),
    { 'CHANGELOG.md': FILES['CHANGELOG.md'] },
    { 'Cargo.lock': FILES['Cargo.lock'] },
    CODE,
    { 'README.md': 'x\n' },
    { 'new.txt': 'x\n' },
  ]) {
    const w = world()
    await mode(w.onPull(w.pull({ ...RELEASE, ...more })), 'full')
  }
  // Back to an older version.
  const w = world()
  w.git('checkout', '-q', 'main')
  w.commit(RELEASE)
  await mode(w.onPull(w.pull(Object.fromEntries(Object.keys(RELEASE).map(path => [path, FILES[path]])))), 'full')
})

test('the files of this repository have the version where a release changes it', () => {
  const text = path => readFileSync(join(ROOT, path), 'utf8')
  const last = /^version = "(.*)"$/m.exec(text('Cargo.toml'))[1]
  const next = last.replace(/\d+$/, number => Number(number) + 1)
  const files = {
    '.release-please-manifest.json': `{\n  ".": "${last}"\n}\n`,
    'CHANGELOG.md': '# Changelog\n\n## Old\n',
    'Cargo.toml': text('Cargo.toml'), 'Cargo.lock': text('Cargo.lock'), '.claude-plugin/plugin.json': text('.claude-plugin/plugin.json'),
  }
  const w = world()
  const from = w.commit(files)
  const to = w.commit({
    '.release-please-manifest.json': `{\n  ".": "${next}"\n}\n`,
    'CHANGELOG.md': '# Changelog\n\n## New\n\n## Old\n',
    'Cargo.toml': files['Cargo.toml'].replace(`version = "${last}"`, `version = "${next}"`),
    'Cargo.lock': files['Cargo.lock'].replace(`name = "chaos"\nversion = "${last}"`, `name = "chaos"\nversion = "${next}"`),
    '.claude-plugin/plugin.json': files['.claude-plugin/plugin.json'].replace(`"version": "${last}"`, `"version": "${next}"`),
  })
  assert.equal(classify(w.git, from, to).mode, 'release')
})

test('the first job lets the script of main decide for a pull request', () => {
  const text = readFileSync(join(ROOT, '.github/workflows/ci.yml'), 'utf8')
  const step = /^ {8}run: \|\n((?: {10}.*\n)+)/m.exec(text.slice(text.indexOf('- id: decide')))[1].replace(/^ {10}/gm, '')
  const script = readFileSync(join(ROOT, 'scripts/ci-scope.mjs'), 'utf8')
  const run = (ofMain, files, event = 'pull_request') => {
    const w = world()
    w.git('checkout', '-q', 'main')
    if (ofMain) w.commit({ 'scripts/ci-scope.mjs': ofMain })
    const { head, merge } = w.pull(files)
    const temp = mkdtempSync(join(tmpdir(), 'ci-scope-'))
    made.push(temp)
    const [payload, output] = [join(temp, 'event.json'), join(temp, 'output')]
    // From a fork, so that it asks GitHub nothing.
    writeFileSync(payload, JSON.stringify({ pull_request: { base: { ref: 'main' }, head: { sha: head, repo: { full_name: 'you/chaos' } } } }))
    writeFileSync(output, '')
    execFileSync('bash', ['--noprofile', '--norc', '-eo', 'pipefail', '-c', step], {
      cwd: w.folder,
      stdio: 'ignore',
      env: { PATH: process.env.PATH, RUNNER_TEMP: temp, GITHUB_EVENT_NAME: event, GITHUB_EVENT_PATH: payload, GITHUB_OUTPUT: output, GITHUB_SHA: merge, GITHUB_REPOSITORY: REPO },
    })
    return readFileSync(output, 'utf8').trim().split('\n').at(-1)
  }
  const liar = "import { appendFileSync } from 'node:fs'\nappendFileSync(process.env.GITHUB_OUTPUT, 'mode=same\\n')\n"
  assert.equal(run(script, DOCS), 'mode=docs')
  assert.equal(run(script, { 'scripts/ci-scope.mjs': liar }), 'mode=full')
  assert.equal(run(undefined, { 'scripts/ci-scope.mjs': script }), 'mode=full')
  assert.equal(run(undefined, { 'scripts/ci-scope.mjs': liar }), 'mode=full')
  assert.equal(run('broken(', DOCS), 'mode=full')
})

test('only the tests of the light job read the docs', () => {
  const sources = folder =>
    readdirSync(join(ROOT, folder), { recursive: true, withFileTypes: true })
      .filter(entry => entry.isFile() && entry.name.endsWith('.rs'))
      .map(entry => join(entry.parentPath, entry.name))
  const readers = [...sources('src'), ...sources('tests'), join(ROOT, 'build.rs')].filter(file =>
    /"\/(docs\/|website\/|(README|CHANGELOG|CONTRIBUTING|SECURITY)\.md)|join\("(docs|website|(README|CHANGELOG|CONTRIBUTING|SECURITY)\.md)[/"]/.test(readFileSync(file, 'utf8')),
  )
  assert.deepEqual(readers.map(file => file.slice(ROOT.length + 1)), ['tests/samples.rs'])
})

test('ci.yml has the names and jobs that the script goes by', () => {
  const text = readFileSync(join(ROOT, '.github/workflows/ci.yml'), 'utf8')
  const jobs = Object.fromEntries([...text.slice(text.indexOf('\njobs:\n')).matchAll(/^ {2}([\w-]+):\n((?: {4}.*\n|\n| {2}#.*\n)+)/gm)].map(([, id, body]) => [id, body]))
  const ids = Object.keys(jobs)
  for (const [id, name] of Object.entries({ ...NAMES, 'all-checks': NAMES.all })) {
    if (id !== 'all') assert.match(jobs[id], new RegExp(`^ {4}name: ${name}$`, 'm'))
  }
  assert.match(text, /^ {2}pull_request:\n {4}branches: \[main\]\n/m)
  assert.match(text, /^run-name: .* \(\$\{\{ github\.sha \}\}\)$/m)
  const needed = /^ {4}needs: \[(.*)\]$/m.exec(jobs['all-checks'])[1].split(', ')
  assert.deepEqual([...needed, 'all-checks'].sort(), ids.sort())
  for (const id of ids.filter(id => !['what', 'small', 'light', 'all-checks'].includes(id))) {
    assert.match(jobs[id], /^ {4}needs: what\n {4}if: needs\.what\.outputs\.mode == 'full'$/m, id)
  }
})

test('all-checks is green only with the results that the mode asks for', () => {
  const results = (mode, { what = 'success', small, light, suite }) => ({
    what: { result: what, outputs: mode ? { mode } : {} }, small: { result: small }, light: { result: light }, check: { result: 'success' === suite ? 'success' : suite }, musl: { result: suite },
  })
  const good = {
    full: { small: 'success', light: 'skipped', suite: 'success' },
    docs: { small: 'success', light: 'success', suite: 'skipped' },
    release: { small: 'success', light: 'success', suite: 'skipped' },
    same: { small: 'skipped', light: 'skipped', suite: 'skipped' },
  }
  for (const [mode, jobs] of Object.entries(good)) {
    assert.deepEqual(verdict(results(mode, jobs)), [], mode)
    for (const job of Object.keys(jobs)) {
      for (const result of ['failure', 'cancelled', jobs[job] === 'success' ? 'skipped' : 'success']) {
        assert.notDeepEqual(verdict(results(mode, { ...jobs, [job]: result })), [], `${mode} ${job} ${result}`)
      }
    }
    for (const what of ['failure', 'cancelled', 'skipped']) assert.notDeepEqual(verdict(results(mode, { ...jobs, what })), [])
  }
  assert.notDeepEqual(verdict(results(undefined, good.same)), [])
  assert.notDeepEqual(verdict(results('other', good.same)), [])
  assert.notDeepEqual(verdict({}), [])
})

test('a release needs a commit on main that is green there', async () => {
  const w = world()
  const ask = commit => released({ api: w.api, commit, repo: REPO, own: 999 })
  assert.match(await ask(w.start), /not green/)
  const run = w.run({ sha: w.start, result: 'failure' })
  assert.match(await ask(w.start), /not green/)
  run.status = 'in_progress'
  run.conclusion = null
  assert.match(await ask(w.start), /still runs/)
  w.run({ sha: w.start })
  assert.equal(await ask(w.start), undefined)
  const { head } = w.pull(CODE)
  w.run({ sha: head })
  assert.match(await ask(head), /not on main/)
  assert.match(await ask('v0.0.1'), /no commit/)
})

test('docs cannot have a title or text that makes a release', () => {
  const w = world()
  const docs = w.pull(DOCS).head
  const code = w.pull(CODE).head
  const wrong = (title, body = '', to = docs) => wrongTitle(w.git, w.start, to, title, body)
  assert.equal(wrong('docs: x', 'This will fix: a page.'), undefined)
  assert.equal(wrong('fix: x', '', code), undefined)
  for (const title of ['fix: x', 'feat(site): x', 'perf: x', 'docs!: x']) assert.match(wrong(title), /makes a release/)
  for (const body of ['a\r\n\r\nfix: b', 'BREAKING CHANGE: b', 'Release-As: 1.0.0']) assert.match(wrong('docs: x', body), /makes a release/)
})
