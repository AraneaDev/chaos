#!/usr/bin/env node
// Decides how much of .github/workflows/ci.yml has to run, so that nothing is tested twice and
// nothing is skipped that no run has earned. When in doubt everything runs.
//
//   scripts/ci-scope.mjs decide     the mode for this run, for the first job
//   scripts/ci-scope.mjs verdict    the answer of `all-checks`, from the results of all jobs
//   scripts/ci-scope.mjs released   fails unless this commit may be released
//   scripts/ci-scope.mjs title      fails when a change to the docs has a title that makes a release
//
// The modes:
//   full       every job
//   docs       only files that the lists below name as docs: one job with the tests that read them
//   release    only a new version, as release-please writes it: one job that builds it
//   same       this exact tree has passed already: nothing
//
// A run is only believed by what GitHub says of it: the workflow file, the repository, the commits
// and the results of its jobs. Names of branches, authors, labels and titles prove nothing.

import { execFileSync } from 'node:child_process'
import { appendFileSync, readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

const WORKFLOW = '.github/workflows/ci.yml'
// The ids of the jobs in ci.yml that are not part of the whole suite, and their names.
export const DECIDE = 'what'
export const SMALL = 'small'
export const LIGHT = 'light'
export const NAMES = { what: 'what to run', small: 'scripts and pages', light: 'docs or release', all: 'all-checks' }
// The versions on the runners move on, so an old run does not save a new one.
const DAYS = 14

// Files that no test reads, except the tests that the job `light` runs. A file that is not here
// makes everything run, so a new kind of file is safe without a change to this list.
const DOCS_FOLDERS = ['docs/', 'website/']
const DOCS_FILES = ['README.md', 'CHANGELOG.md', 'CONTRIBUTING.md', 'SECURITY.md']

const MANIFEST = '.release-please-manifest.json'
const PLUGIN = '.claude-plugin/plugin.json'
const RELEASE_FILES = [MANIFEST, PLUGIN, 'CHANGELOG.md', 'Cargo.lock', 'Cargo.toml']

const SHA = /^[0-9a-f]{40}$/

/** Git in one folder. */
export function gitIn(folder) {
  return (...args) =>
    execFileSync('git', ['-C', folder, ...args], { encoding: 'utf8', maxBuffer: 1 << 28, stdio: ['ignore', 'pipe', 'pipe'] })
}

/** The files that differ between two commits. A rename counts as both of its names. */
function changes(git, from, to) {
  const parts = git('diff', '--raw', '-z', '--no-renames', '--no-abbrev', from, to).split('\0')
  const found = []
  for (let at = 0; at + 1 < parts.length; at += 2) {
    const [before, after, , , kind] = parts[at].slice(1).split(' ')
    found.push({ path: parts[at + 1], before, after, kind })
  }
  return found
}

function isDocs({ path, before, after }) {
  // A link or a program is no page, whatever its name is.
  const plain = [before, after].every(mode => mode === '100644' || mode === '000000')
  return plain && (DOCS_FILES.includes(path) || DOCS_FOLDERS.some(folder => path.startsWith(folder)))
}

const version = text => /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.exec(text)?.slice(1).map(Number)

function isNewer(next, last) {
  const at = next.findIndex((number, index) => number !== last[index])
  return at >= 0 && next[at] > last[at]
}

/** `text` with the version in the one place where `pattern` finds it, or undefined. */
function withVersion(text, pattern, last, next) {
  const found = [...text.matchAll(pattern)]
  if (found.length !== 1 || found[0][2] !== last) return undefined
  const from = found[0].index + found[0][1].length
  return text.slice(0, from) + next + text.slice(from + last.length)
}

/** Whether `after` is `before` with one block of lines added. */
function onlyAdds(before, after) {
  const [old, now] = [before.split('\n'), after.split('\n')]
  let top = 0
  while (top < old.length && old[top] === now[top]) top++
  let end = 0
  while (end < old.length - top && old.at(-1 - end) === now.at(-1 - end)) end++
  return now.length > old.length && top + end === old.length
}

/**
 * Whether the change is a new version and nothing else. It writes the new version into the old
 * files and compares those with the new files, byte for byte.
 */
function isRelease(git, from, to, changed) {
  const paths = changed.map(({ path }) => path).sort()
  if (paths.join('\n') !== [...RELEASE_FILES].sort().join('\n')) return false
  if (changed.some(({ kind, before, after }) => kind !== 'M' || before !== '100644' || after !== '100644')) return false
  const both = path => [git('show', `${from}:${path}`), git('show', `${to}:${path}`)]
  const numbers = both(MANIFEST).map(text => JSON.parse(text)['.'])
  const [last, next] = numbers
  const [lastParts, nextParts] = numbers.map(number => version(String(number)))
  if (!lastParts || !nextParts || !isNewer(nextParts, lastParts)) return false
  const places = {
    [MANIFEST]: /^( {2}"\.": ")([^"]*)(?=",?$)/gm,
    [PLUGIN]: /^( {2}"version": ")([^"]*)(?=",?$)/gm,
    'Cargo.toml': /(^\[package\]\nname = "chaos"\nversion = ")([^"]*)(?="$)/gm,
    'Cargo.lock': /(^\[\[package\]\]\nname = "chaos"\nversion = ")([^"]*)(?="$)/gm,
  }
  for (const [path, pattern] of Object.entries(places)) {
    const [before, after] = both(path)
    if (withVersion(before, pattern, last, next) !== after) return false
  }
  return onlyAdds(...both('CHANGELOG.md'))
}

/** What kind of change it is from one commit to another: `docs`, `release` or `full`. */
export function classify(git, from, to) {
  const changed = changes(git, from, to)
  if (changed.length === 0) return { mode: 'full', why: 'nothing changed, which is odd' }
  const other = changed.find(change => !isDocs(change))
  if (!other) return { mode: 'docs', why: `only docs changed, ${changed.length} file(s)` }
  if (isRelease(git, from, to, changed)) return { mode: 'release', why: 'only the version and the changelog changed' }
  return { mode: 'full', why: `${JSON.stringify(other.path)} is not docs` }
}

/** The runs of ci.yml of this repository itself for one commit, newest first. */
async function runsOf(api, { repo, own }, commit) {
  const { workflow_runs: runs } = await api(`repos/${repo}/actions/workflows/ci.yml/runs?head_sha=${commit}&per_page=50`)
  return runs.filter(
    run =>
      String(run.id) !== String(own) &&
      run.path === WORKFLOW &&
      run.head_sha === commit &&
      // A run for a pull request from a fork has the fork here, and whoever owns it its workflow.
      run.repository?.full_name === repo &&
      run.head_repository?.full_name === repo,
  )
}

/**
 * What a run has shown: `full` when every job passed, `light` when it passed with the light job
 * only, `same` when it passed on the word of another run, undefined when it did not pass.
 */
async function shown(api, { repo }, run) {
  // The last job can be green a moment before GitHub closes the run.
  if (run.conclusion !== null && run.conclusion !== 'success') return undefined
  const { total_count: total, jobs } = await api(`repos/${repo}/actions/runs/${run.id}/jobs?per_page=100`)
  if (total !== jobs.length) return undefined
  const result = name => {
    const found = jobs.filter(job => job.name === name)
    return found.length === 1 ? found[0].conclusion : undefined
  }
  if (result(NAMES.all) !== 'success' || result(NAMES.what) !== 'success') return undefined
  const names = Object.values(NAMES)
  const rest = jobs.filter(job => !names.includes(job.name))
  const [light, small] = [result(NAMES.light), result(NAMES.small)]
  const every = conclusion => rest.length > 0 && rest.every(job => job.conclusion === conclusion)
  if (every('success') && small === 'success' && light === 'skipped') return 'full'
  if (every('skipped') && small === 'success' && light === 'success') return 'light'
  if (every('skipped') && small === 'skipped' && light === 'skipped') return 'same'
  return undefined
}

/** The commit that a run tested, with its tree and parents. */
async function tested(api, { repo }, run) {
  let commit = run.head_sha
  if (run.event === 'pull_request') {
    // It tests the merge of the head with its base. `run-name` in ci.yml ends with that commit.
    commit = / \(([0-9a-f]{40})\)$/.exec(run.display_title)?.[1]
    if (!commit) return undefined
  } else if (run.event !== 'push' && run.event !== 'workflow_dispatch') return undefined
  const found = await api(`repos/${repo}/git/commits/${commit}`)
  const parents = found.parents.map(({ sha }) => sha)
  if (run.event === 'pull_request' && (parents.length !== 2 || parents[1] !== run.head_sha)) return undefined
  return { tree: found.tree.sha, base: parents[0] }
}

/**
 * Whether a commit on main is good: `green`, `going` or `no`. A green run there may have skipped
 * the suite, but only when that was earned, so its word is enough.
 */
async function onMain(api, about, commit) {
  let state = 'no'
  for (const run of await runsOf(api, about, commit)) {
    if (run.head_branch !== 'main') continue
    if (run.event !== 'push' && run.event !== 'workflow_dispatch') continue
    if (run.status !== 'completed') state = 'going'
    if (await shown(api, about, run)) return 'green'
  }
  return state
}

/** Waits for the commit before this one, which costs less than all the tests once more. */
async function waitForMain(api, about, commit, sleep) {
  for (let times = 0; times < 85; times++) {
    const state = await onMain(api, about, commit)
    if (state !== 'going') return state
    await sleep(times < 10 ? 20 : 120)
  }
  return 'going'
}

/** A run that tested the tree of `commit`, started for one of `heads`. */
async function earned(api, about, { heads, tree, base, kind }) {
  const oldest = Date.now() - DAYS * 24 * 60 * 60 * 1000
  for (const head of heads) {
    for (const run of await runsOf(api, about, head)) {
      if (!(Date.parse(run.created_at) > oldest)) continue
      const how = await shown(api, about, run)
      if (how !== 'full' && how !== 'light') continue
      const on = await tested(api, about, run)
      if (on?.tree !== tree) continue
      if (how === 'full') return run
      // A light run looked at a difference, so it has to be the same one, on a good commit.
      if (kind !== 'full' && on.base === base && (await onMain(api, about, base)) === 'green') return run
    }
  }
  return undefined
}

/** The head of the pull request that became this commit, if its branch was in this repository. */
async function headsOfMerged(api, { repo }, commit, sleep) {
  for (let times = 0; times < 4; times++) {
    const pulls = await api(`repos/${repo}/commits/${commit}/pulls?per_page=100`)
    const merged = pulls.filter(pull => pull.merged_at && pull.merge_commit_sha === commit && pull.base?.ref === 'main')
    if (merged.length > 0) return merged.filter(pull => pull.head?.repo?.full_name === repo).map(pull => pull.head.sha)
    // GitHub can need a moment to know it.
    await sleep(5)
  }
  return []
}

/** The mode of this run and the reason. */
export async function decide({ git, api, event, payload, sha, ref, repo, own, sleep = wait }) {
  const about = { repo, own }
  try {
    if (event === 'workflow_dispatch') return { mode: 'full', why: 'started by hand' }
    const [commit, tree, ...parents] = git('log', '-1', '--format=%H %T %P', 'HEAD').trim().split(' ')
    if (commit !== sha) return { mode: 'full', why: 'this is not the commit of the event' }
    const same = run => ({ mode: 'same', why: `this exact tree passed in ${run.html_url}` })

    if (event === 'pull_request') {
      const { head } = payload.pull_request
      if (parents.length !== 2 || parents[1] !== head.sha) return { mode: 'full', why: 'this is not a merge of the pull request' }
      const change = classify(git, parents[0], commit)
      if (head.repo?.full_name !== repo) return change
      const run = await earned(api, about, { heads: [head.sha], tree, base: parents[0], kind: change.mode }).catch(() => undefined)
      return run ? same(run) : change
    }

    if (event === 'push' && ref === 'refs/heads/main') {
      if (parents.length !== 1) return { mode: 'full', why: 'this commit has no single parent' }
      const change = classify(git, parents[0], commit)
      const heads = [commit, ...(await headsOfMerged(api, about, commit, sleep))]
      const run = await earned(api, about, { heads, tree, base: parents[0], kind: change.mode })
      if (run) return same(run)
      if (change.mode === 'full') return { mode: 'full', why: `no run passed on this tree, and ${change.why}` }
      if (payload.before !== parents[0]) return { mode: 'full', why: 'more than one commit was pushed' }
      const before = await waitForMain(api, about, parents[0], sleep)
      if (before !== 'green') return { mode: 'full', why: `${change.why}, but the commit before it is not green` }
      return { mode: change.mode, why: `${change.why}, and the commit before it is green` }
    }
    return { mode: 'full', why: `nothing is known about ${event}` }
  } catch (error) {
    return { mode: 'full', why: `it could not be found out: ${message(error)}` }
  }
}

/** What is wrong with the results of the jobs, from `needs` of the last job. Empty when all is well. */
export function verdict(needs) {
  const what = needs[DECIDE]
  if (what?.result !== 'success') return [`${DECIDE}: ${what?.result}`]
  const { mode } = what.outputs ?? {}
  if (!['full', 'docs', 'release', 'same'].includes(mode)) return [`there is no mode ${JSON.stringify(mode)}`]
  const jobs = Object.entries(needs).filter(([id]) => id !== DECIDE)
  if (!needs[SMALL] || !needs[LIGHT] || jobs.length < 3) return ['there are jobs missing']
  return jobs.flatMap(([id, { result }]) => {
    let wanted = mode === 'full'
    if (id === SMALL) wanted = mode !== 'same'
    if (id === LIGHT) wanted = mode === 'docs' || mode === 'release'
    return result === (wanted ? 'success' : 'skipped') ? [] : [`${id}: ${result}`]
  })
}

/** Why a commit may not be released, or undefined. */
export async function released({ api, commit, repo, own }) {
  if (!SHA.test(commit)) return `${commit} is no commit`
  const { status } = await api(`repos/${repo}/compare/main...${commit}`)
  if (status !== 'behind' && status !== 'identical') return `${commit} is not on main`
  const state = await onMain(api, { repo, own }, commit)
  if (state === 'green') return undefined
  return `${NAMES.all} is not green for ${commit} on main${state === 'going' ? ', it still runs' : ''}`
}

/** Why the title or text of a pull request would make a release out of docs, or undefined. */
export function wrongTitle(git, from, to, title, body) {
  if (classify(git, from, to).mode !== 'docs') return undefined
  // release-please reads the text of the squashed commit too, line by line.
  const lines = `${title}\n${body}`.split(/\r?\n/)
  const line = lines.find(
    text => /^\s*(feat|fix|perf)(\([^)]*\))?!?:/i.test(text) || /^\s*\w+(\([^)]*\))?!:/.test(text) || /^\s*(BREAKING[ -]CHANGE|Release-As)\s*:/i.test(text),
  )
  return line === undefined ? undefined : `this only changes docs, but ${JSON.stringify(line)} makes a release. Use "docs: ..."`
}

const message = error => (error instanceof Error ? error.message : String(error))
const wait = seconds => new Promise(done => setTimeout(done, seconds * 1000))

/** Asks GitHub, three times before it gives up. */
async function github(path) {
  const { GITHUB_API_URL: url = 'https://api.github.com', GH_TOKEN: token } = process.env
  for (let times = 1; ; times++) {
    try {
      const answer = await fetch(`${url}/${path}`, {
        headers: { accept: 'application/vnd.github+json', authorization: `Bearer ${token}`, 'x-github-api-version': '2022-11-28' },
        signal: AbortSignal.timeout(30_000),
      })
      if (!answer.ok) throw new Error(`GitHub says ${answer.status} to ${path}`)
      return await answer.json()
    } catch (error) {
      if (times === 3) throw error
      await wait(5)
    }
  }
}

/** Writes a line for the log and the page of the run. Nothing in it can be a command to the runner. */
function say(text) {
  const line = text.replace(/\s+/g, ' ')
  console.log(line)
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${line}\n`)
}

async function main(command) {
  const { GITHUB_REPOSITORY: repo, GITHUB_RUN_ID: own } = process.env
  const git = gitIn('.')
  if (command === 'decide') {
    const { GITHUB_EVENT_NAME: event, GITHUB_EVENT_PATH: file, GITHUB_SHA: sha, GITHUB_REF: ref } = process.env
    const payload = JSON.parse(readFileSync(file, 'utf8'))
    const { mode, why } = await decide({ git, api: github, event, payload, sha, ref, repo, own })
    say(`Mode ${mode}: ${why}.`)
    appendFileSync(process.env.GITHUB_OUTPUT, `mode=${mode}\n`)
  } else if (command === 'verdict') {
    const needs = JSON.parse(process.env.NEEDS)
    const wrong = verdict(needs)
    say(wrong.length > 0 ? `Not green: ${wrong.join(', ')}.` : `Green in mode ${needs[DECIDE].outputs.mode}. The job "${NAMES.what}" says why.`)
    process.exitCode = wrong.length > 0 ? 1 : 0
  } else if (command === 'released') {
    const commit = process.argv[3] ?? git('rev-parse', 'HEAD').trim()
    const wrong = await released({ api: github, commit, repo, own })
    say(wrong ? `No release: ${wrong}.` : `${commit} is on main and green.`)
    process.exitCode = wrong ? 1 : 0
  } else if (command === 'title') {
    const wrong = wrongTitle(git, 'HEAD^1', 'HEAD', process.env.TITLE ?? '', process.env.BODY ?? '')
    say(wrong ? `Wrong title: ${wrong}.` : 'The title fits the change.')
    process.exitCode = wrong ? 1 : 0
  } else {
    console.error('ci-scope: name a command, see the top of this file')
    process.exitCode = 2
  }
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main(process.argv[2]).catch(error => {
    console.error(`ci-scope: ${message(error)}`)
    process.exitCode = 1
  })
}
