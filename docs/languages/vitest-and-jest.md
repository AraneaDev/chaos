# vitest and jest

## Where the tests run from

For TypeScript and JavaScript, Chaos runs the tests with the vitest or jest in your `node_modules`. They run from the nearest package above the file that names one of the two in its `test` script or in a config file. When no package does, they run from the nearest one that depends on a runner, else from the nearest package. With a runner in every package, only the tests of the package of the file run, not those of other packages that use it.

## Which config in a workspace

There is one exception to that, for a vitest workspace. When a vitest config in a folder above that package lists `projects`, and the package is one of them, the tests run from there. Then the tests of its other projects count too, as they do when you run vitest there yourself. This holds only when no test of the package itself is lost: every test file that its own config runs for this file has to run there too, its tests have to pass without a change, and they have to reach the same code. They also have to check as much: a setup file that the package gives them has to be there with the same text, and `dangerouslyIgnoreUnhandledErrors` must not be set only above. A test that fails with its own config too does not count for this. A package that has no tests of its own, or whose own config does not load or has a global setup that fails, has none to lose. The same goes when its config and global setup are not ready after two minutes, or after a quarter of the time that is left when that is less. Otherwise the tests run with the config of the package, and those of other packages do not count. To find out, Chaos lets vitest load each config above the package, the nearest first, in the copy. When one lists the package, Chaos runs the tests of the package once there and once with its own config, which takes extra time. A config that does not load, or that lists only other packages, changes nothing. The report says which config was used and why. To choose the config yourself, name it in `runner_config` in the `chaos.toml` next to the `package.json` of the package. Then Chaos does not look above, so with the config of the package itself only its own tests run. vitest 4 and 5 do not read `vitest.workspace` files any more, so Chaos does not either.

The config file is the one that the `test` script gives the runner, also when it starts the runner through another script, as with `npm run unit`. A config that only another script names is not used. When the script names none, it is the one that the runner finds by itself. Chaos reads only simple commands. When a script holds more, such as a variable in the name of the config, a `cd` or another `--root`, the runner's default config is used and the report says so. A config file that is named but does not exist is an error, and so are two commands that name different ones. With `runner_config` the scripts do not choose the config or the runner. For vitest the other options of the script, such as `--project` and `--dir`, are not used.

The tests get the variables that the script sets, in front of the runner, through `cross-env` or with `export`, and the flags for Node. Chaos does not follow a program that sets more, such as `dotenv` or `env-cmd`, or a file that the script reads with `source`. The report names it, and what it sets has to be there when you start Chaos. With a vitest config above the package, this is the script next to that config, as when you run `npm test` there. What only the script of the package sets is then not there.

`npm test` first runs a `pretest` script when there is one. Chaos does not. When that script makes files that the tests need, run it yourself before the audit: the files are copied with the rest of the project.

When the runner has no test file to run, or finds test files in a folder that Chaos does not copy, such as a build folder, there is no report but a message that names them. Put such a folder in `exclude` to do without its tests.

When no test file loads the audited file and one fails before it could, the changes are not measured, rather than not reached, and they do not count for the score. The report names that test file and its error.

Node is the first one on your path that is not in the project, in the workspace or repository around it, or in any `node_modules`. The `node` key in your own settings file names another.

## jest

Chaos follows the config of jest, with its `projects`, transforms, environments and setup files, and what the `test` script gives to jest: variables, flags for Node and arguments. Native modules work when the script has `--experimental-vm-modules`, as jest itself asks for. Each test file runs in a Node process of its own, so nothing that one change leaves behind reaches the next. A few things are different from running jest yourself:

- `ts-jest` does not check types, because the switches that Chaos puts in the file are not typed as your code is.
- A change that ends the process before the tests are done is caught, also when the exit code is 0. With one test file jest itself then ends without an error and without a result. Chaos counts this the same way with vitest.
- What a change leaves open, such as a timer or a server, counts as it does in jest. With one test file or `--runInBand` jest waits for it and never ends, so the change is caught as a timeout. With more test files jest stops its worker processes, and nobody notices.
- Test files never share a process, also with `--runInBand`, and `workerThreads` becomes processes. So when one test file looks at what another one has left behind, it does not see that, and a change that only shows there survives or counts as not reached.
- A project with a `testRunner` other than `jest-circus`, or a `runner` that is not built on the one of jest, is left out, with a note.
- The option `--filter` and the setting `testSequencer` are not followed, and the report says so.
- A function in the config, such as a plugin written inside the options of `babel-jest`, cannot be given to another process. Chaos stops and names the place. In a file of its own, such as `babel.config.js`, it works. This also stops a project with a function in `globals` or `testEnvironmentOptions`, which jest drops without a word when it uses workers.
- When your project lies in a folder with glob characters in its name, such as `[id]`, jest finds nothing with `<rootDir>` in the `testMatch` of `projects`. The copy has another name, so Chaos does run those files.

Patterns such as `testPathIgnorePatterns` and `transformIgnorePatterns` see each path as it is in your project, not where the copy is.

## Limits for TypeScript and JavaScript

- Links inside an installed package are not looked for, since that would mean reading all packages. When one leads into your project, a test that goes through it reaches the original. That holds for a link to your source in a package (`node_modules/x/src`), for one in a `node_modules` below a subfolder of a package, and for a package outside the project that links back to your source. An installed package that imports a package of your workspace gets the original too.
- With vitest on Linux, a test that writes to a file of the project through a hard link outside the project can give a wrong "survived", because Chaos does not see that change and can use what was compiled before it.
- A TypeScript or JavaScript project with a global setup can take several times longer to audit, because each change then gets a new session of the runner.
- In a vitest workspace, tests are compared by name to choose the config. A test whose name is another one each time, with a random part or a full path, counts as lost there, and then the config of the package is used. Of two cases of `test.each` whose names only differ in digits, one can stand in for another that is lost. The same test on random data can make the choice differ between two audits. When the system stops the process that loads the config above, that config is not used, and the report says so. Set `runner_config` in such a project.
- For TypeScript and JavaScript only the tests of the nearest package run, unless a vitest config above it lists the package as a project and runs all of its tests too. Otherwise the tests of other packages in a workspace do not run, and the report says so. Tests that run in a browser or only check types are left out too.
- With vitest and jest, the tests of a change get three times what they usually take and 2 seconds more, or one and a half times and 5 seconds more when that is longer. After that the change counts as timed out.
- A vitest snapshot that is not stored yet is written as vitest does it, so a test passes with it, also with a change in the code. In CI it fails. Nothing is written in your own project.
- Chaos keeps what vitest has compiled for the length of one audit. It does not do that in a project with other plugins than those of Vite and vitest themselves, since their output can differ each time. Such an audit is slower.
- It uses a compiled file again only while nothing has changed in the copy of the project. After a test has written something in there, the files that are asked for next are compiled again, so an audit with such tests takes longer. What a plugin reads outside the project is not looked at, and neither is what a plugin remembers itself.
- A vitest or jest project with a global setup gets a new session for every change, since a test can leave something behind in there.

The limits for every language are on [Limits](../reference/limits.md).
