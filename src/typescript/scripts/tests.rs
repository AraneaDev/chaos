use super::*;

fn package(scripts: &[(&str, &str)]) -> Map<String, Value> {
    let scripts = scripts.iter();
    scripts
        .map(|(name, text)| (name.to_string(), Value::from(*text)))
        .collect()
}

/// What `test` starts, as `script kind config`. The config is `-` when none is named and
/// `?` when the command is not understood. An `...` at the end says that more was not read.
fn started(scripts: &[(&str, &str)]) -> String {
    let reading = read(&package(scripts), "test");
    let mut all: Vec<String> = (reading.starts.iter())
        .map(|start| {
            let config = if start.clear {
                start.config.as_deref().unwrap_or("-")
            } else {
                "?"
            };
            format!("{} {} {config}", start.script, start.kind)
        })
        .collect();
    all.sort();
    if !reading.unread.is_empty() || reading.cut_short {
        all.push("...".to_string());
    }
    all.join(", ")
}

#[test]
fn a_command_names_its_runner_and_config() {
    for (script, expected) in [
        ("vitest", "test vitest -"),
        ("vitest run test/jest", "test vitest -"),
        ("eslint test/jest && vitest run", "test vitest -"),
        ("CI=1 npx jest@30 -c a.js", "test jest a.js"),
        (
            "cross-env A=b vitest --config=a.ts --run",
            "test vitest a.ts",
        ),
        ("tsc -c x&&jest --config a.js&&echo", "test jest a.js"),
        ("jest -c a.js;echo", "test jest a.js"),
        ("jest -c a.js|cat", "test jest a.js"),
        ("jest 2>&1 -c a.js >log", "test jest a.js"),
        ("jest -c 'a b.js'", "test jest a b.js"),
        ("jest -c \"a b.js\"", "test jest a b.js"),
        ("jest -c a\\ b.js", "test jest a b.js"),
        ("jest -c '$a.js'", "test jest $a.js"),
        (
            "node --inspect node_modules/jest/bin/jest.js",
            "test jest -",
        ),
        ("$(npm bin)/jest", "test jest -"),
        ("node $(yarn bin jest) -c a.js", "test jest a.js"),
        ("node `yarn bin jest`", "test jest -"),
        ("echo $(date +%s) && vitest run", "test vitest -"),
        ("eslint `git diff --name-only` && vitest", "test vitest -"),
        (
            "(cd fixtures && npm ci) && vitest -c a.ts",
            "test vitest a.ts",
        ),
        ("vitest run # -c $(x y)", "test vitest -"),
        ("echo \"run jest -c x\" && vitest", "test vitest -"),
        ("vitest --root . -c a.ts", "test vitest a.ts"),
        ("jest --rootDir=./", "test jest -"),
        ("vitest -c a.ts --config b.ts", "test vitest b.ts"),
        ("pnpm exec vitest", "test vitest -"),
        ("yarn vitest -c a.ts", "test vitest a.ts"),
        ("yarn run vitest -c a.ts", "test vitest a.ts"),
        ("bun run vitest --config a.ts", "test vitest a.ts"),
        ("npm install jest", ""),
        ("pnpm add vitest", ""),
        ("rm -rf .vitest", ""),
        ("", ""),
    ] {
        assert_eq!(started(&[("test", script)]), expected, "{script}");
    }
}

#[test]
fn what_is_not_understood_is_said_to_be_so() {
    for script in [
        "vitest --config=$CFG",
        "vitest -c \"${CFG:-a.ts}\"",
        "vitest -c `which x`",
        "vitest -c $(which x)",
        "vitest -c '*.ts'",
        "vitest -c",
        "vitest --no-config",
        "vitest -c '{}'",
        "cd sub && vitest",
        "cd sub&&vitest -c a.ts",
        "pushd sub; popd; vitest",
        "vitest --root sub",
        "vitest -r=sub",
        "vitest --root $ROOT",
    ] {
        assert_eq!(started(&[("test", script)]), "test vitest ?", "{script}");
    }
    for script in [
        "(vitest -c a.ts)",
        "sh -c 'vitest -c a.ts'",
        "concurrently \"vitest run\"",
    ] {
        assert_eq!(started(&[("test", script)]), "...", "{script}");
    }
}

#[test]
fn a_script_is_followed_into_the_scripts_it_runs() {
    for call in [
        "npm run unit",
        "npm run -s unit",
        "npm -s run unit",
        "npm run-script unit",
        "npm run unit --if-present",
        "pnpm unit",
        "pnpm run unit",
        "yarn unit",
        "yarn run -s unit",
        "bun run unit",
        "node --run unit",
        "run-s unit",
        "npm-run-all --parallel lint unit",
        "run-p \"unit -- --coverage\" lint",
        "tsc && CI=1 npm run unit",
        "nyc npm run unit",
        "npm run middle",
    ] {
        let scripts = [
            ("test", call),
            ("unit", "vitest run -c unit.ts"),
            ("lint", "eslint $(git ls-files '*.ts')"),
            ("middle", "pnpm unit"),
            ("e2e", "vitest run -c e2e.ts"),
        ];
        assert_eq!(started(&scripts), "unit vitest unit.ts", "{call}");
    }
    for (call, config) in [
        ("npm run v -- -c a.ts", "a.ts"),
        ("pnpm v -c a.ts", "a.ts"),
        ("yarn v -- -c a.ts", "a.ts"),
        ("npm run v -c a.ts", "-"),
    ] {
        let found = started(&[("test", call), ("v", "vitest run")]);
        assert_eq!(found, format!("v vitest {config}"), "{call}");
    }
    for call in [
        "pnpm -r unit",
        "npm run -w b unit",
        "npm run unit --workspace=b",
        "npm run unit --workspaces --if-present",
        "pnpm --filter=b unit",
        "cd b && npm run unit",
        "npm run gone",
        "pnpm run \"/^un.*/\"",
    ] {
        let scripts = [("test", call), ("unit", "vitest -c a.ts")];
        assert_eq!(started(&scripts), "", "{call}");
        let reading = read(&package(&scripts), "test");
        assert!(!reading.is_complete(RunnerKind::Vitest), "{call}");
    }
}

#[test]
fn scripts_that_run_each_other_end() {
    let found = started(&[
        ("test", "npm test; npm run a"),
        ("a", "npm run b; vitest"),
        ("b", "npm run a; npm run test"),
    ]);
    assert_eq!(found, "a vitest -");
    // With more arguments each time, so it is never the same call.
    let found = started(&[("test", "vitest; pnpm test x")]);
    assert!(found.ends_with("..."), "{found}");
}

/// The text of a script can be anything, and the reader may neither crash nor hang on it.
#[test]
fn any_text_is_read_to_its_end() {
    const PARTS: [&str; 40] = [
        "$(", ")", "(", "`", "'", "\"", "\\", "$", "${", "}", " ", " ", " ", "&&", "||", "|", ";",
        "&", "\n", "#", "=", "--", "-c", "--config", "--root", ".", "/", "@", "npm", "run", "yarn",
        "a", "b", "test", "vitest", "jest", "cd", "run-s", "é", "{",
    ];
    // A fixed series, so that a failure can be repeated.
    let mut state: u64 = 1;
    let mut random = |below: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as usize % below
    };
    for _ in 0..20_000 {
        let mut texts = vec![];
        for _ in 0..3 {
            let length = random(25);
            texts.push(
                (0..length)
                    .map(|_| PARTS[random(PARTS.len())])
                    .collect::<String>(),
            );
        }
        let scripts = package(&[("test", &texts[0]), ("a", &texts[1]), ("b", &texts[2])]);
        read(&scripts, "test");
    }
    for part in PARTS {
        let long = part.repeat(100_000);
        read(&package(&[("test", &long)]), "test");
    }
}

/// What the `test` script gives to its runner, as variables, flags of Node and arguments. A `?`
/// at the end says that something in it is not known.
fn given(script: &str) -> String {
    let how = read(
        &package(&[("test", script), ("called", "C=2 jest")]),
        "test",
    )
    .starts
    .remove(0)
    .how;
    let pairs = how
        .environment
        .iter()
        .map(|(name, value)| format!("{name}={value}"));
    let pairs: Vec<_> = pairs.collect();
    let parts = [
        pairs.join(","),
        how.node_flags.join(","),
        how.arguments.join(","),
    ];
    let partial = if how.is_partial { " ?" } else { "" };
    format!("{}{partial}", parts.join(" | "))
}

#[test]
fn a_command_gives_its_runner_variables_flags_and_arguments() {
    for (script, expected) in [
        ("jest", " |  | "),
        ("TZ=UTC jest --ci -t 'a b'", "TZ=UTC |  | --ci,-t,a b"),
        ("cross-env A=b C= npx jest", "A=b,C= |  | "),
        (
            "NODE_OPTIONS='--experimental-vm-modules --no-warnings' jest",
            "NODE_OPTIONS=--experimental-vm-modules --no-warnings |  | ",
        ),
        (
            "A=1 node --expose-gc node_modules/jest/bin/jest.js -i",
            "A=1 | --expose-gc | -i",
        ),
        (
            "NOT_SET_HERE=\"$NOT_SET_HERE --x\" jest",
            "NOT_SET_HERE=--x |  | ",
        ),
        (
            "NOT_SET_HERE=\"${NOT_SET_HERE} --x\" jest",
            "NOT_SET_HERE=--x |  | ",
        ),
        ("A=$B jest --ci", " |  | --ci ?"),
        ("A=$AB jest", " |  |  ?"),
        ("A='$B' jest", "A=$B |  | "),
        ("jest --ci $MORE", " |  | --ci ?"),
        ("jest 2>&1 --ci >log -i", " |  | --ci,-i"),
        ("jest --ci > log -i", " |  | --ci,-i"),
        ("tsc -p x && B=1 jest --ci && echo", "B=1 |  | --ci"),
    ] {
        assert_eq!(given(script), expected, "{script}");
    }
}

#[test]
fn what_is_exported_or_set_for_a_called_script_is_there() {
    for (script, expected) in [
        ("export A=1 && jest", "A=1 |  | "),
        (
            "export A=1 B='c d'; export A=2; C=3 jest --ci",
            "A=1,B=c d,A=2,C=3 |  | --ci",
        ),
        ("export A=$B && jest", " |  |  ?"),
        ("export A && B=1; jest", " |  | "),
        ("A=1 npm run called", "A=1,C=2 |  | "),
        (
            "export A=1 && cross-env B=2 npm run called",
            "A=1,B=2,C=2 |  | ",
        ),
    ] {
        assert_eq!(given(script), expected, "{script}");
    }
}

#[test]
fn a_program_that_is_not_followed_is_named() {
    for (script, expected) in [
        ("jest", ""),
        ("A=1 cross-env B=2 npx --no-install jest --ci", ""),
        ("tsc -p x && rimraf out && yarn run jest", ""),
        ("node --expose-gc node_modules/jest/bin/jest.js", ""),
        ("c8 jest", ""),
        ("timeout 60 jest", ""),
        ("timeout -k 5s 1m jest", ""),
        ("xvfb-run -a jest", ""),
        ("yarn workspace x jest", ""),
        ("npx -p jest jest", ""),
        ("npx --package=jest jest", ""),
        ("timeout 60 dotenv -- jest", "dotenv"),
        ("dotenv -e .env.test -- jest", "dotenv"),
        ("npx env-cmd -f .env.test jest", "env-cmd"),
        (". ./.env && jest", ". ./.env"),
        ("set -a; source .env; jest", "source .env"),
        ("dotenv -- npm run called", "dotenv"),
        ("node_modules/.bin/dotenv -- jest", "dotenv"),
    ] {
        let reading = read(
            &package(&[("test", script), ("called", "C=2 jest")]),
            "test",
        );
        let found = reading.starts[0].how.not_followed.join(", ");
        assert_eq!(found, expected, "{script}");
    }
}

#[test]
fn the_package_that_npx_installs_is_not_the_runner() {
    for script in [
        "npx -p jest jest --ci",
        "npx --package jest jest --ci",
        "npx -y -p jest@30 -p ts-jest jest --ci",
        "npx --package=jest jest --ci",
    ] {
        assert_eq!(given(script), " |  | --ci", "{script}");
    }
    let scripts = package(&[("test", "npx -p vitest vitest run -c a.ts")]);
    let starts = read(&scripts, "test").starts;
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].config.as_deref(), Some("a.ts"));
}
