"""Tests for the parts of compare_typescript.py that need neither Stryker nor Chaos, and for
leaving out tests, which needs Node. Run by `cargo test` through tests/bench.rs."""

import contextlib
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import types
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import compare_typescript as compare  # noqa: E402


def stryker(line, verdict="Survived", **more):
    base = {"line": line, "column": 1, "end_line": line, "end_column": 3, "mutator": "M", "original": "a", "replacement": "b"}
    return {**base, "verdict": verdict, "seconds": None, **more}


def chaos(line, verdict="survived", **more):
    return {"line": line, "mutator": "call", "original": "a", "replacement": "b", "function": "f", "verdict": verdict, **more}


class ReadingStryker(unittest.TestCase):
    def report(self, *mutants, tests=("a.test.ts",)):
        place = {"start": {"line": 2, "column": 5}, "end": {"line": 3, "column": 4}}
        return {
            "files": {"a.ts": {"mutants": [{"mutatorName": "M", "location": place, **m} for m in mutants]}},
            "testFiles": {name: {"tests": [{"id": "0"}]} for name in tests},
        }

    def test_mutants_have_their_place_verdict_and_time(self):
        report = self.report({"status": "Killed", "duration": 1500, "replacement": "c"}, {"status": "Ignored"})
        (mutant,) = compare.with_original(compare.stryker_mutants(report, "a.ts"), "x\r\ny = a +\r\n  b;\r\n")
        self.assertEqual((mutant["line"], mutant["verdict"], mutant["seconds"]), (2, "Killed", 1.5))
        self.assertEqual((mutant["original"], mutant["replacement"]), ("a + b", "c"))

    def test_what_has_no_verdict_is_counted_apart(self):
        mutants = [stryker(1, v) for v in ("Killed", "Timeout", "Survived", "NoCoverage", "RuntimeError")]
        counts = compare.stryker_counts(mutants)
        self.assertEqual((counts["caught"], counts["survived"], counts["tested"]), (2, 2, 3))
        self.assertEqual(counts["other"], {"RuntimeError": 1})

    def problems(self, *verdicts, tests=("a.test.ts",), given=("a.test.ts",), log=""):
        report = self.report(tests=tests)
        return compare.stryker_problems(report, [stryker(1, v) for v in verdicts], list(given), log)

    def test_a_run_that_does_not_count_says_why(self):
        self.assertEqual(self.problems("Killed"), [])
        self.assertIn("did not use", self.problems("Killed", tests=())[0])
        self.assertIn("also used", self.problems("Killed", tests=("a.test.ts", "b.test.ts"))[0])
        self.assertIn("no mutants", self.problems()[0])
        self.assertIn("caught nothing", self.problems("Survived")[0])
        self.assertIn("no result", self.problems("Killed", "Pending")[0])
        log = "WARN Child process [pid 5] exited unexpectedly with exit code null (SIGKILL). "
        self.assertEqual(self.problems("Killed", log=log), ["a process of Stryker was stopped by SIGKILL"])
        # It stops by itself in some mutants.
        log = "exited unexpectedly with exit code 1 (without signal)."
        self.assertEqual(self.problems("Killed", log=log), [])

    def test_the_end_of_a_tool(self):
        self.assertIsNone(compare.exit_problem("chaos", 0, ""))
        self.assertEqual(compare.exit_problem("chaos", -9, ""), "chaos was stopped by SIGKILL")
        self.assertIn("exited with 1: no", compare.exit_problem("chaos", 1, "no\n"))
        self.assertEqual(compare.exit_problem("Stryker", 1, "INFO a\nERROR b"), "Stryker exited with 1: ERROR b")


class ReadingChaos(unittest.TestCase):
    def verdicts(self, killed, survivors, not_reached, listed):
        def entry(line, text):
            return {"line": line, "mutator": "call", "original": "a", "replacement": text, "function": "f"}

        report = {
            "killed": killed,
            "timed_out": 0,
            "survivors": [{**entry(1, ""), "replacements": survivors}],
            "not_reached_mutants": [entry(2, text) for text in not_reached],
        }
        listing = {"mutants": [entry(*each) for each in listed]}
        return [m["verdict"] for m in compare.chaos_verdicts(listing, report)]

    def test_every_listed_mutant_gets_a_verdict(self):
        listed = [(1, "b"), (1, "c"), (2, "b"), (3, "b")]
        self.assertEqual(self.verdicts(2, ["c"], ["b"], listed), ["caught", "survived", "not reached", "caught"])
        # One of two was not measured, and the report does not say which.
        self.assertEqual(self.verdicts(1, ["c"], ["b"], listed)[0], "caught or not measured")

    def test_a_test_that_failed_in_the_first_run_is_a_problem(self):
        def entry(text):
            return {"line": 1, "mutator": "call", "original": "a", "replacements": [text]}

        report = {
            "partial": False, "stopped_at_time_limit": False, "test_files_not_tried": 0, "test_files_left_out": 0,
            "no_test_loads_file": False, "test_files_used": 2, "workers": 2, "strings": False, "survivors_hidden": 0,
            "sandbox_left_behind": None, "survivors": [entry("b")], "survived": 1, "not_reached": 0, "killed": 1,
            "timed_out": 0, "not_scored": {"total": 0, "not_measured": 0}, "mutants": 2, "unreliable_tests": [], "notes": ["A note."],
        }  # fmt: skip
        self.assertEqual(compare.chaos_problems(report, 2, 2), [])
        self.assertEqual(compare.chaos_problems(report, 2, 1), ["Chaos used 2 workers, and at most 1 were given"])
        self.assertEqual(compare.chaos_problems(report, 2, 4), [])
        self.assertIn("used 2 test files, 3 were given", compare.chaos_problems(report, 3, 2)[0])
        note = f"These {compare.FAILED}, so their results are not used: a."
        (problem,) = compare.chaos_problems({**report, "notes": [note]}, 2, 2)
        self.assertIn("did not use every test", problem)
        note = "The tests ran with the vitest config v.ts, because a is in one of the projects."
        self.assertIn("the same run", compare.chaos_problems({**report, "notes": [note]}, 2, 2)[0])
        self.assertIn("unreliable", compare.chaos_problems({**report, "unreliable_tests": ["a"]}, 2, 2)[0])
        with open(os.path.join(compare.HERE, "../src/typescript/schedule/first_run.rs")) as opened:
            self.assertIn(compare.FAILED, opened.read())
        # As `stopped_note` in src writes it.
        note = "In the first run the process of the tests was stopped by signal 9 (SIGKILL), so that part ran again."
        (problem,) = compare.chaos_problems({**report, "notes": [note]}, 2, 2)
        self.assertIn("a process of Chaos was stopped by SIGKILL, and that part ran again", problem)
        with open(os.path.join(compare.HERE, "../src/schedule.rs")) as opened:
            source = opened.read()
            self.assertIn('"was stopped by signal 9 (SIGKILL)"', source)
            self.assertIn('"was stopped by signal {number}"', source)
            self.assertIn("so that part ran again", source)
            self.assertIn(f"ended, and {compare.UNKNOWN_END}", source)
        note = "In the first run the process of the tests ended, and it is not known how, so that part ran again."
        (problem,) = compare.chaos_problems({**report, "notes": [note]}, 2, 2)
        self.assertIn("a process of Chaos ended, and it is not known how", problem)
        some = {"total": 2, "not_measured": 2, "reasons": [{"kind": "not measured", "reason": "why", "count": 2}]}
        (problem,) = compare.chaos_problems({**report, "not_scored": some, "mutants": 4}, 2, 2)
        self.assertEqual(problem, "Chaos has no result for 2 mutants: why (2)")

    def test_the_workers_of_each_tool_are_told(self):
        def ran(workers, why=None):
            return {"report": {"workers": workers, "fewer_workers_reason": why}}

        self.assertEqual(compare.workers_used(2, [ran(2), ran(2)], "stryker"), "Chaos 2, 2 (each run), Stryker 2")
        text = compare.workers_used(4, [ran(4), {}, ran(1, "more were not expected to save time")], "infection")
        self.assertIn("Chaos 4, 1 (each run), Infection 4. THE NUMBERS ARE NOT EQUAL", text)
        self.assertTrue(text.endswith("Chaos says: more were not expected to save time"), text)
        self.assertEqual(compare.workers_used(2, [{"problems": ["x"]}], "stryker"), "not known")

    def test_a_process_that_the_system_stopped_for_memory_is_a_problem(self):
        with mock.patch.object(compare, "killed_for_memory", side_effect=[3, 5]):
            run = compare.watched(lambda: {"problems": ["one"]}, "Chaos")
        self.assertEqual(run["problems"][0], "one")
        self.assertIn("stopped 2 processes for lack of memory while Chaos ran", run["problems"][1])
        with mock.patch.object(compare, "killed_for_memory", return_value=3):
            self.assertEqual(compare.watched(lambda: {"problems": []}, "Chaos"), {"problems": []})
        self.assertGreaterEqual(compare.killed_for_memory(), 0)

    def test_two_of_the_same_are_two(self):
        self.assertEqual(self.verdicts(1, ["b"], [], [(1, "b"), (1, "b")]), ["survived", "caught"])


class Comparing(unittest.TestCase):
    def test_lines_are_grouped_by_who_missed_something(self):
        groups = compare.line_groups(
            [stryker(1), stryker(2, "NoCoverage"), stryker(3, "Killed"), stryker(5, "RuntimeError")],
            [chaos(2), chaos(3, "not reached"), chaos(1, "caught"), chaos(4, "caught or not measured")],
        )
        self.assertEqual(groups, {"only_stryker": [1], "both": [2], "only_chaos": [3]})

    def test_what_chaos_missed_further_on_in_a_mutant_is_shown(self):
        there = [chaos(1), chaos(2), chaos(3, "caught"), chaos(4, "not reached"), chaos(5)]
        missed, others = compare.inside(stryker(1, end_line=4), there)
        self.assertEqual(([m["line"] for m in missed], others), ([2, 4], 1))

    def test_other_verdicts_in_other_runs_are_found(self):
        runs = [[stryker(1), stryker(2)], [stryker(1, "Killed"), stryker(2)]]
        (found,) = compare.differences(runs, compare.stryker_id)
        self.assertEqual((found["mutant"][0], found["verdicts"]), (1, ["Survived", "Killed"]))

    def test_a_run_with_a_problem_makes_the_result_not_count(self):
        counts = {"mutants": 1, "tested": 1, "caught": 0, "timed_out": 0, "survived": 1, "not_reached": 0, "other": 0}
        good = {"seconds": 2.0, "problems": [], "counts": counts}
        of_chaos = [{**good, "mutants": [chaos(1)]}]
        result = compare.compare(of_chaos, [{**good, "seconds": 4.0, "mutants": [stryker(1), stryker(7)]}])
        self.assertTrue(result["counts"])
        self.assertEqual(result["time_of_chaos_to_stryker"], 0.5)
        text = compare.render({}, result, [], [])
        self.assertIn("Only Stryker has a survivor: 1 lines\n  line 7", text)
        bad = [{"seconds": 1.0, "problems": ["it was stopped"]}]
        result = compare.compare(of_chaos, bad)
        self.assertFalse(result["counts"])
        self.assertIn("DOES NOT COUNT", compare.render({}, result, of_chaos, bad))


class Copying(unittest.TestCase):
    def test_the_packages_are_copied_and_the_package_of_a_file_is_found(self):
        with tempfile.TemporaryDirectory() as top:
            top = os.path.realpath(top)
            project = os.path.join(top, "p")
            for file, text in {
                "package.json": "{}",
                "node_modules/vitest/package.json": '{"version": "5.1.2"}',
                "node_modules/.vite/x": "",
                "packages/a/package.json": "{}",
                "packages/a/src/a.ts": "",
                "packages/a/node_modules/b/index.js": "1",
            }.items():
                path = os.path.join(project, file)
                os.makedirs(os.path.dirname(path), exist_ok=True)
                with open(path, "w") as opened:
                    opened.write(text)
            self.assertEqual(compare.package_folder(project, "packages/a/src/a.ts"), "packages/a")
            self.assertEqual(compare.package_folder(project, "b.ts"), "")
            dest = os.path.join(top, "c")
            compare.copy_packages(project, dest)
            self.assertTrue(os.path.isfile(os.path.join(dest, "packages/a/node_modules/b/index.js")))
            self.assertFalse(os.path.exists(os.path.join(dest, "node_modules/.vite")))
            self.assertEqual(compare.find_runner(dest, "packages/a")[::2], ("vitest", "5.1.2"))
            with self.assertRaisesRegex(compare.SetupError, "jest is not installed"):
                compare.find_runner(dest, "packages/a", "jest")
            with self.assertRaises(compare.SetupError):
                compare.package_folder(os.path.join(project, "node_modules/vitest/.."), "x.ts")


class Runners(unittest.TestCase):
    def project(self, top, script="jest", **versions):
        for name, version in versions.items():
            os.makedirs(os.path.join(top, "node_modules", name))
            with open(os.path.join(top, "node_modules", name, "package.json"), "w") as opened:
                json.dump({"version": version}, opened)
        with open(os.path.join(top, "package.json"), "w") as opened:
            json.dump({"scripts": {"test": script}}, opened)
        return top

    def test_the_installed_one_is_used_and_two_need_a_choice(self):
        with tempfile.TemporaryDirectory() as top:
            self.project(top, jest="30.5.2")
            self.assertEqual(compare.find_runner(top, "")[::2], ("jest", "30.5.2"))
        with tempfile.TemporaryDirectory() as top:
            self.project(top, jest="30.5.2", vitest="4.1.0")
            with self.assertRaisesRegex(compare.SetupError, "--runner"):
                compare.find_runner(top, "")
            self.assertEqual(compare.find_runner(top, "", "jest")[0], "jest")
        with tempfile.TemporaryDirectory() as top:
            with self.assertRaisesRegex(compare.SetupError, "jest 29.7.0 is not one of 30"):
                compare.find_runner(self.project(top, jest="29.7.0"), "")

    def test_stryker_gets_the_settings_of_jest(self):
        config = compare.stryker_config("a.ts", 2, "p", "r", "j.js", "jest", ["--experimental-vm-modules"])
        self.assertEqual(config["testRunner"], "jest")
        self.assertEqual(config["jest"], {"projectType": "custom", "enableFindRelatedTests": False, "configFile": "j.js"})
        self.assertEqual(config["testRunnerNodeArgs"], ["--experimental-vm-modules"])
        self.assertNotIn("vitest", config)

    def read(self, script, runner="jest", **more):
        found = compare.read_script({"test": script, **more}, runner)
        return found.text(runner), found.config, found.dropped

    def test_what_the_script_gives_the_runner(self):
        node = "node --expose-gc node_modules/jest/bin/jest.js"
        for script, text, config, dropped in (
            ("jest", "jest", None, []),
            ("mocha", "jest", None, []),
            ("LIMIT=3 jest --ci", "LIMIT=3 jest", None, ["--ci"]),
            ("tsc && export A='b c' && npx cross-env B=1 jest -w 2 --coverage=false", "A='b c' B=1 jest", None, ["-w 2", "--coverage=false"]),
            ("jest --config jest.unit.js", "jest", "jest.unit.js", []),
            ("jest -c=x.json", "jest", "x.json", []),
            ("A=1 node --expose-gc ./node_modules/.bin/jest", f"A=1 {node}", None, []),
            ("A=1 npm run unit", "A=1 B=2 jest", "u.js", []),
            ("yarn unit", "B=2 jest", "u.js", []),
        ):
            with self.subTest(script):
                self.assertEqual(self.read(script, unit="B=2 jest -c u.js"), (text, config, dropped))
        self.assertEqual(self.read("CI=1 vitest run --config=v.ts", "vitest"), ("CI=1 vitest", "v.ts", ["run"]))

    def test_a_script_that_stryker_cannot_follow_is_refused(self):
        for script, runner, why in (
            ("jest -t unit", "jest", "cannot be given `-t`"),
            ("jest tests/unit", "jest", "cannot be given `tests/unit`"),
            ("jest --env=jsdom", "jest", "cannot be given `--env=jsdom`"),
            ("vitest run --project a", "vitest", "cannot be given `--project`"),
            ("A=$B jest", "jest", "only a shell knows"),
            ("dotenv -e .env.test -- jest", "jest", "`dotenv` is not followed"),
            (". ./.env && jest", "jest", "it has `. ./.env`"),
            ("jest && jest -c b.js", "jest", "more than once"),
            ("jest | tee x", "jest", "has `|` in it"),
            ("npm run unit -- -t a", "jest", "gives `unit` more arguments"),
            ("jest --config '{}'", "jest", "its config is no file"),
        ):
            with self.subTest(script), self.assertRaisesRegex(compare.SetupError, re.escape(why)):
                self.read(script, runner, unit="jest")

    def test_the_notes_about_another_run_are_those_of_chaos(self):
        src = os.path.join(compare.HERE, "..", "src", "typescript")
        files = ("schedule/above.rs", "runner.rs", "js/jest_driver.mjs")
        text = ""
        for file in files:
            with open(os.path.join(src, file)) as opened:
                text += re.sub(r"\s+", " ", opened.read().replace('` +\n      "', "").replace("\\\n", ""))
        for part in compare.OTHER_RUN:
            self.assertIn(part, text)

    def test_chaos_gets_the_same_in_its_own_script(self):
        with tempfile.TemporaryDirectory() as top:
            top = os.path.realpath(self.project(top, "LIMIT=3 jest --ci -c u.js"))
            with self.assertRaisesRegex(compare.SetupError, "`u.js`"):
                compare.same_script(top, top, "jest")
            open(os.path.join(top, "u.js"), "w").close()
            self.assertEqual(compare.same_script(top, top, "jest").env, {"LIMIT": "3"})
            with open(os.path.join(top, "package.json")) as opened:
                self.assertEqual(json.load(opened)["scripts"]["test"], "LIMIT=3 jest")


class Links(unittest.TestCase):
    """The whole comparison with tools that fail and that write where the real ones can, on a
    project where something is a link to a place outside of it."""

    VITEST = """import { readdirSync } from "node:fs";
const files = readdirSync("src").filter((file) => file.includes(".test."));
console.log(JSON.stringify(files.map((file) => ({ file: `${process.cwd()}/src/${file}` }))));
"""
    WRITES = """mkdir -p .stryker-tmp node_modules/.vite node_modules/.stryker
for file in .stryker-tmp/x node_modules/.vite/x node_modules/.stryker/x node_modules/dep/index.js src/a.ts chaos.toml $PWD/pwd $INIT_CWD/init $npm_package_json/npm
do echo written >> $file; done
"""

    def project(self, top):
        fakes = os.path.join(top, "fakes")
        for file, text in {
            "p/package.json": "{}",
            "p/node_modules/vitest/package.json": '{"version": "5.1.2"}',
            "p/node_modules/vitest/vitest.mjs": self.VITEST,
            "p/packages/a/package.json": "{}",
            "p/packages/a/chaos.toml": "workers = 9\n",
            "p/packages/a/stryker.compare.json": "{}",
            "p/packages/a/src/a.ts": "export const a = 1;\n",
            "p/packages/a/src/a.test.ts": "test('one', () => {});\ntest('two', () => {});\n",
            "p/packages/a/src/other.test.ts": "test('other', () => {});\n",
            "p/packages/a/node_modules/dep/index.js": "1\n",
            "fakes/chaos": f"#!/bin/sh\n[ $1 = audit ] || exit 0\n{self.WRITES}exit 1\n",
            "fakes/modules/@stryker-mutator/core/bin/stryker.js": "import { execFileSync } from 'node:child_process';\n"
            f"execFileSync('sh', ['-c', {json.dumps(self.WRITES)}]);\nprocess.exit(1);\n",
            "fakes/modules/@stryker-mutator/core/package.json": '{"type": "module"}',
        }.items():
            path = os.path.join(top, file)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as opened:
                opened.write(text)
        os.chmod(os.path.join(fakes, "chaos"), 0o755)
        return os.path.join(top, "p"), fakes

    def everything(self, top):
        """Every file with its bytes and every link with its target, without what git keeps."""
        found = {}
        for folder, names, files in os.walk(top):
            names[:] = [name for name in names if name != ".git"]
            for path in (os.path.join(folder, name) for name in names + files):
                if os.path.islink(path):
                    found[path] = os.readlink(path)
                elif os.path.isfile(path):
                    with open(path, "rb") as opened:
                        found[path] = (os.stat(path).st_mode, opened.read())
                else:
                    found[path] = None
        return found

    def run_in(self, top, away, project, fakes, *more):
        """Runs the whole comparison as if started in the project: `(what it refused, its output)`."""
        installed = compare.stryker_gaps.installed
        modules = os.path.join(fakes, "modules")
        fake = mock.patch.object(
            compare.stryker_gaps, "installed",
            lambda name, *flags: modules if name in ("stryker-vitest", "stryker-jest") else installed(name, *flags),
        )  # fmt: skip
        arguments = [project, "packages/a/src/a.ts", "--tests", "packages/a/src/a.test.ts", "--keep-every", "2"]
        arguments += ["--runs", "1", "--chaos", os.path.join(fakes, "chaos"), "--out", os.path.join(away, "out")]
        started = mock.patch.dict(os.environ, {"PWD": project, "INIT_CWD": project, "npm_package_json": project})
        said, quiet = None, io.StringIO()
        with fake, started, contextlib.redirect_stdout(quiet), contextlib.redirect_stderr(quiet):
            try:
                compare.main([*arguments, "--tmp-base", away, *more])
            except compare.SetupError as error:
                said = str(error)
        return said, quiet.getvalue()

    def check(self, linked, refused, relative=False, git=False):
        with tempfile.TemporaryDirectory() as top, tempfile.TemporaryDirectory(dir="/tmp") as away:
            top = os.path.realpath(top)
            project, fakes = self.project(top)
            if linked:
                path, real = os.path.join(project, linked), os.path.join(top, "real")
                os.rename(path, real)
                os.symlink(os.path.relpath(real, os.path.dirname(path)) if relative else real, path)
            if git:
                for command in (["init", "-q"], ["add", "-A", "-f"]):
                    subprocess.run(["git", "-C", project, *command], check=True, capture_output=True)
            before = self.everything(top)
            said, output = self.run_in(top, away, project, fakes)
            self.assertEqual(self.everything(top), before)
            if refused:
                self.assertIn("leads out of the copy", said or "nothing")
                self.assertIn(linked, said)
                self.assertNotIn("run 1", output)
            else:
                self.assertIsNone(said)
                self.assertIn("run 1 of 1: stryker", output)
                self.assertNotIn("project was changed", output)

    def check_all(self, linked, refused=True):
        for relative in (False, True):
            for git in (False, True):
                with self.subTest(linked=linked, relative=relative, git=git):
                    self.check(linked, refused, relative, git)

    def test_a_project_without_links_stays_as_it_was(self):
        self.check_all(None, refused=False)

    def test_the_package_is_a_link(self):
        self.check_all("packages/a")

    def test_a_folder_above_the_package_is_a_link(self):
        self.check_all("packages")

    def test_the_settings_of_chaos_are_a_link(self):
        self.check_all("packages/a/chaos.toml")

    def test_the_settings_for_stryker_are_a_link(self):
        self.check_all("packages/a/stryker.compare.json")

    def test_the_file_or_a_test_file_is_a_link(self):
        for file in ("a.ts", "a.test.ts", "other.test.ts"):
            self.check_all(f"packages/a/src/{file}")

    def test_the_packages_are_a_link(self):
        for folder in ("packages/a/node_modules", "node_modules"):
            self.check_all(folder, refused=False)

    def test_one_package_is_a_link(self):
        self.check_all("packages/a/node_modules/dep")

    def test_a_change_of_the_project_is_told(self):
        with tempfile.TemporaryDirectory() as top, tempfile.TemporaryDirectory(dir="/tmp") as away:
            project, fakes = self.project(os.path.realpath(top))
            with open(os.path.join(fakes, "chaos"), "w") as opened:
                opened.write(f"#!/bin/sh\n[ $1 = audit ] && echo x > {project}/node_modules/new\nexit 1\n")
            said, output = self.run_in(top, away, project, fakes)
            self.assertIsNone(said)
            self.assertIn("THIS RESULT DOES NOT COUNT", output)
            self.assertIn("the project was changed: node_modules/new", output)
            # Also when it goes wrong before the first run.
            with open(os.path.join(project, "node_modules/vitest/vitest.mjs"), "w") as opened:
                opened.write(f"import fs from 'node:fs'; fs.writeFileSync('{project}/other', '');")
            said, _ = self.run_in(top, away, project, fakes)
            self.assertIn("vitest does not list", said)
            self.assertIn("the project was changed: other", said)

    def test_the_config_of_vitest_stays_in_the_project(self):
        with tempfile.TemporaryDirectory() as top, tempfile.TemporaryDirectory(dir="/tmp") as away:
            project, fakes = self.project(os.path.realpath(top))
            for path in ("p/packages/a/c.ts", "p/c.ts", "c.ts"):
                open(os.path.join(top, path), "w").close()
            for config in (f"{project}/packages/a/c.ts", "../../../c.ts", "src/../../../../c.ts", "none.ts"):
                with self.assertRaises(SystemExit, msg=config):
                    self.run_in(top, away, project, fakes, "--vitest-config", config)
            for config in ("c.ts", "src/../c.ts", "../../c.ts"):
                said, output = self.run_in(top, away, project, fakes, "--vitest-config", config)
                self.assertIsNone(said)
                self.assertIn("run 1 of 1: stryker", output)
            os.remove(os.path.join(project, "c.ts"))
            os.symlink(os.path.join(os.path.realpath(top), "c.ts"), os.path.join(project, "c.ts"))
            said, _ = self.run_in(top, away, project, fakes, "--vitest-config", "../../c.ts")
            self.assertIn("leads out of the copy", said)

    def test_links_inside_the_project_are_fine(self):
        with tempfile.TemporaryDirectory() as top:
            top = os.path.realpath(top)
            for path in ("w/k/real", "away"):
                os.makedirs(os.path.join(top, path))
            copy = os.path.join(top, "w/k")
            os.symlink("real", os.path.join(copy, "link"))
            os.symlink("link/missing", os.path.join(copy, "broken"))
            compare.shared.refuse_links(copy)
            # In the work folder, and not in the copy.
            os.symlink("../../away", os.path.join(copy, "real/out"))
            os.symlink("real/out", os.path.join(copy, "twice"))
            with self.assertRaisesRegex(compare.SetupError, "leads out of the copy"):
                compare.shared.refuse_links(copy)
            with self.assertRaises(compare.SetupError):
                compare.shared.inside(copy, os.path.join(copy, "twice/new.txt"))
            self.assertEqual(os.listdir(os.path.join(top, "away")), [])


class LeavingOutTests(unittest.TestCase):
    def thin(self, source, keep_every=2, name="a.test.ts"):
        with tempfile.TemporaryDirectory() as top:
            top = os.path.realpath(top)
            path = os.path.join(top, name)
            with open(path, "wb") as opened:
                opened.write(source.encode())
            args = types.SimpleNamespace(tests=[name], names=[top], keep_every=keep_every)
            chosen = compare.thin(args, top, write=True)[name]
            with open(path, "rb") as opened:
                return opened.read().decode(), chosen["kept"], chosen["left_out"]

    def test_every_nth_test_stays_also_in_a_describe(self):
        source = "test('a', f);\ndescribe('d', () => {\n  it('b', () => {\n    g();\n  });\n  it('c', f);\n});\nit('e', f)\n"
        text, kept, left = self.thin(source)
        self.assertEqual((kept, left), (["a", "d > c"], ["d > b", "e"]))
        self.assertEqual(text, "test('a', f);\ndescribe('d', () => {\n  void 0\n\n;\n  it('c', f);\n});\nvoid 0\n")
        self.assertEqual(self.thin(source, 3)[1], ["a", "e"])

    def test_the_variants_of_a_test_are_tests(self):
        for variant in [
            "it.only('b', f)",
            "test.concurrent.each([1, 2])('b', f)",
            "it.each`a\n${1}`('b', f)",
            "test.for([1])('b', f)",
            "it.skipIf(x)('b', f)",
            "test.runIf(x).each([1])('b', f)",
            "it.fails('b', f)",
            "t('b', f)",
            "mine('b', f)",
            "v.test('b', f)",
        ]:
            before = (
                "import { test as t } from 'vitest';\nimport * as v from 'vitest';\n"
                "const mine = test.extend({ a: 1 }).extend({});\nit('a', f);\n"
            )
            text, kept, left = self.thin(f"{before}{variant};\n")
            self.assertEqual((kept, left), (["a"], ["b"]), variant)
            self.assertEqual(text, before + "void 0" + "\n" * variant.count("\n") + ";\n")

    def test_what_is_no_test_or_does_not_run_stays(self):
        source = "a.it('x', f); test.beforeEach(f); it.skip('y', f); it.todo('z'); it('b', () => { it('c', f); }); fit;\n"
        self.assertEqual(self.thin(source), (source, ["b"], []))

    def test_a_describe_without_tests_goes_as_well(self):
        source = "it('a', f);\ndescribe('d', () => {\n  describe('e', () => { it('b', f); });\n});\nit('c', f);\n"
        text, kept, _ = self.thin(source)
        self.assertEqual((text, kept), ("it('a', f);\nvoid 0\n\n;\nit('c', f);\n", ["a", "c"]))
        source = "it('a', f); describe('d', () => { it('b', f); it.todo('c'); });\n"
        self.assertEqual(self.thin(source)[0], "it('a', f); describe('d', () => { void 0; it.todo('c'); });\n")

    def test_tests_that_a_loop_or_a_function_makes(self):
        source = "it('a', f);\nfor (const x of y) it(x, f);\ny.forEach((x) => it(`${x}`, f));\ny && it('d', f);\n"
        text, kept, _ = self.thin(source, 9)
        self.assertEqual(text, "it('a', f);\nfor (const x of y) void 0;\ny.forEach((x) => void 0);\ny && void 0;\n")
        self.assertEqual(kept, ["a"])

    def test_a_test_whose_value_is_used_is_refused(self):
        with self.assertRaisesRegex(compare.SetupError, "line 2: the value of the test `b` is used"):
            self.thin("it('a', f);\nconst x = it('b', f);\n")
        with self.assertRaisesRegex(compare.SetupError, "a.test.ts: "):
            self.thin("it('a', ;")

    def test_scripts_and_jsx_are_read(self):
        source = "it('a', () => <b>{é}</b>); it('b', f);\r\n"
        self.assertEqual(self.thin(source, name="a.test.jsx")[0], "it('a', () => <b>{é}</b>); void 0;\r\n")
        self.assertEqual(self.thin("\ufeffit('a', <T>(x: T) => x); it('b', f);")[1], ["a"])


if __name__ == "__main__":
    unittest.main()
