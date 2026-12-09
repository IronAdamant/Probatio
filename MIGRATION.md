# Migrating from the TypeScript version

This list is the difference between the last TypeScript program and the Rust binary in this tree.

| | |
| --- | --- |
| TypeScript | Commit `c5cd175` (full hash `c5cd1755146082282332a2f6098981917c5bc03a`). npm package `probatio` 0.3.0. That release is frozen: the TypeScript program is not part of this repository and is not supported. |
| Rust | Crate 0.10.0 on `main`. The MCP server reports that version. |

Evidence used: `src/` and `schemas/` at `c5cd175`, the same paths in this tree, pull requests 2, 3, and 5, `CHANGELOG.md`, and the benchmark notes in `README.md`. Pull request 2 is the parity pass. A row there marked fixed is listed here only when this tree still differs from `c5cd175`. Pull request 1 fixed a Rust baseline check for dash (`: not found`). The TypeScript runner already treated that phrase as a missing tool, so it is not a difference.

Each row is marked:

- **intentional change**: the Rust program does this on purpose.
- **not supported**: the TypeScript program did this, and the Rust program does not.

No row is marked **bug fixed from TypeScript**. Fixes recorded in the changelog through 0.3.0 are already in `c5cd175`.

`schemaVersion` stays 2. A new field does not change it. A renamed or removed field would.

## Install and platforms

| Item | Mark | TypeScript 0.3.0 | Rust 0.10.0 |
| --- | --- | --- | --- |
| npm package contents | intentional change | `dist/` (compiled TypeScript) and `schemas/`. Dependency `typescript`. `engines.node` is `>=22.6`. | `bin/probatio.js` and `README.md`. No `typescript` dependency. `engines.node` is `>=18`, and that bound is only for the launcher. |
| What `probatio` runs | intentional change | `node dist/cli.js`. | The launcher spawns the binary from the matching platform package. `cargo build` writes the same binary. |
| `probatio-mcp` bin | not supported | `package.json` `bin` also mapped `probatio-mcp` to `dist/mcp.js`. | The only bin name is `probatio`. The server is `probatio mcp`. |
| Node version gate | not supported | Before any command, Node older than 22.6 printed a JSON envelope and exited 1. The `mcp` schema text describes that envelope. | The binary does not check the Node version. See the leftover schema sentence at the end of this file. |
| Platform packages | intentional change | Any machine that could run Node 22.6 or newer. | npm optional dependencies: `probatio-linux-x64` (musl), `probatio-darwin-arm64`, `probatio-darwin-x64`, `@iron_adamant/probatio-win32-x64`. A `v*` tag builds `x86_64-unknown-linux-musl`, `aarch64-apple-darwin`, `x86_64-apple-darwin`, and `x86_64-pc-windows-msvc`. |
| Other platforms | not supported | Covered by Node, when Node itself ran there. | The launcher writes a plain text line to stderr and exits 1: `no binary for <platform>-<arch>`. That line is not a JSON envelope. Build from source with Cargo on a platform the launcher does not ship. |
| Windows package name | intentional change | Not a native package. | npm returned 403 for the unscoped name `probatio-win32-x64` (spam detection, pull request 5). The published name is `@iron_adamant/probatio-win32-x64`. |
| Versions between 0.3.0 and 0.5.0 | intentional change | Last published TypeScript version is 0.3.0. Git tags were not created for the TypeScript versions. | `0.4.0` was the crate version in git and was not published. npm `probatio` from 0.5.0 onward is the Rust binary. 0.5.1 adds `server.json` for the MCP Registry as `io.github.IronAdamant/probatio`. 0.6.0 adds MCP tool groups and argument checks, and the Windows fixes in the changelog. 0.7.0 adds `mutate diff` and an opt-in registry publish in the release workflow. 0.8.0 makes long MCP calls jobs, skips test code, reads `since` from the merge-base, keeps a build cache, and moves `.probatio/` to the project root. 0.9.0 adds `mutate patch`, `mutate diff --continue` and `--estimate`, a time budget on `mutate diff`, `--low-priority`, and a shorter mutant cache layout. |
| Launcher failure | intentional change | A missing Node or a failed `node` start was the process error from Node itself. | A missing platform package, a missing binary file, or a binary that does not start is a stderr line from `npm/bin/probatio.js` and exit 1. It is not the JSON envelope. |

## Commands and flags

The command names are the same 24, and Rust adds a 25th, `mutate diff` (intentional change: mutate the lines changed since a ref and name the survivors), and since 0.9.0 a 26th, `mutate patch` (score one diff you give). The 24: `mutate generate`, `mutate run`, `mutate sealed`, `mutate tally`, `ledger build`, `ledger check`, `matrix report`, `golden check`, `golden record`, `golden compare`, `gap fix`, `gap revert`, `guard check`, `findings add`, `status`, `seal`, `queue seed`, `queue claim`, `queue reap`, `check-kill`, `verify-change`, `schema`, and the no-command envelope `mutate.help`.

Flag parsing that both programs share: `--key value`, `--key=value`, a bare `--flag` stored as true, `--no-flag` stored as false, and a repeated flag keeping every value. Unknown flags are refused before work, exit 1, summary `Unknown flag --name.` (or the plural). `--human` is known on every command.

| Item | Mark | Detail |
| --- | --- | --- |
| `help`, `--help`, `-h` | intentional change | Rust exits 0. `command` is `help`. `ok` is true. TypeScript parsed `--help` as a flag and did not treat `help` as a command, so those three invocations fell through to the no-command envelope: exit 1, `command` `mutate.help`. |
| No command | same | Exit 1, `command` `mutate.help`, summary names the command groups. |
| `--version`, `-V` | intentional change | Rust prints one envelope, `command` `version`, `ok` true, `summary` the crate version, exit 0. TypeScript had no version flag. |
| `mutate run` and `mutate sealed` flags added | intentional change | `--line-map`, `--timeout-ms`, `--tests`, `--max-selected` (default 30), `--confirm-count`. TypeScript's allowlist did not include them. The other run flags (`--workers`, `--no-confirm`, `--hide`, `--only-test`, `--budget-ms`, `--max-minutes`, `--suite-timeout-ms`, `--test-timeout-ms`, `--history`, `--affected`, `--direction`, `--build`, `--agent`, `--unset`, `--concurrency`, `--timeout-multiple`, `--timeout-floor-ms`, `--repo`, `--commit`, `--tests-dir`, and the rest of that allowlist) are on both. |
| `mutate tally` | intentional change | Rust also accepts `--state` and `--root`. TypeScript accepted `--out` only. |
| `golden record` | intentional change | Rust also accepts `--out`. |
| `golden compare` | intentional change | Rust also accepts `--actual`. |
| `findings add` | intentional change | Rust also accepts `--out` and `--text`. |
| `status`, `seal` | intentional change | Rust also accepts `--out`. |
| `queue seed`, `queue claim`, `queue reap` | intentional change | Rust also accepts `--out` and `--root`. |
| `check-kill` id | intentional change | Both take the id as the word after `check-kill` (`probatio check-kill <id> --package ...`). Rust also accepts `--id`. TypeScript refused `--id` as an unknown flag. |
| `check-kill` environment | intentional change | TypeScript always removed `SOLARI_API_KEY` and `AUSPEX_LIVE` from that inner suite. Rust does not. Pass `--unset` for a name that must not be inherited. |
| `verify-change` | intentional change | Rust also accepts `--suite-command` and `--timeout-ms`. With no `--suite-command`, it runs nothing and introduces no mutant. With one, and no git diff, it runs that command as a baseline. |
| `{tests}` and `{tests,}` | intentional change | Rust fills `{tests,}` first, then `{tests}`. `{tests}` single-quotes each name. `{tests,}` joins with commas. A name must be ASCII letters, digits, or `_` `-` `.` `/` `:`. TypeScript did not have these tokens. |
| `mutate patch` (0.9.0) | intentional change | A 26th command: apply one unified diff (`--patch`, a file or `--patch=<text>`; `--reverse`) in a mutant tree, run `--tests` names (or the suite) without it and with it, and reply `outcome` `killed`, `survived`, `flaky`, `unviable`, `timeout`, or `error`. TypeScript had no equivalent. |
| `mutate patch --faults` (unreleased) | intentional change | `--faults` (a JSON array of `{file, line, replacement, tests?, expect?}`, as `--faults=<JSON>` or a file) seeds each fault alone in the mutant tree after one baseline, and replies with a row per fault, survivors first. `--patch` is no longer required: one of `--patch` or `--faults` is. `--out` names where the rows and results go (default `<project root>/.probatio/faults/<package path>`). Windows: `resultFile`, `fullList`, `results`, and `full` print the real path with `/` (no `~`), and the same path in `summary` or `next` matches. |
| `mutate diff` flags (0.9.0) | intentional change | `--continue` keeps the last call's results when it scored the same mutants and scores the next `--max-mutants`; `--estimate` scores nothing and returns the count and a time estimate; `--budget-ms` and `--max-minutes` stop starting mutants once that much time has passed since the call began; `--low-priority` (also on `mutate run` and `mutate patch`) runs the suites and builds below normal priority. |
| Schema files list flags | intentional change | Each Rust schema file has a top-level `flags` array (name and whether it is required). TypeScript schema files had no `flags` key. `probatio schema <command>` prints the embedded schema, including that array. `schemaVersion` is unchanged. |

`probatio schema` with no name lists the commands from data compiled into the binary. It does not read `schemas/` from the working directory. TypeScript read the schema files shipped next to the package.

## JSON output

The six envelope fields are the same: `schemaVersion` (2), `ok`, `command`, `summary`, `next`, `nextCall`. Exit 0 only when `ok` is true, and exit 1 otherwise, for a command the binary itself runs. The launcher failures above are the exception: they are not JSON.

| Item | Mark | Detail |
| --- | --- | --- |
| Success `if`/`then` in the schema | intentional change | At `c5cd175`, a success envelope (`ok` const true) required the command's extra fields (`mutantCount` on generate, `killed` on run, and the matching lists on the other commands). Commit `268b459` changed that `then.required` list to the six envelope fields. The message on that commit says success objects require the short envelope. The extra fields are still in `properties`, and the binary still writes them on success. A validator that required the TypeScript success list will not require it against these schema files. |
| Generate extras | same on success | `mutantCount`, `operators`, `stringLiteralMutants` (0), `filesVisited`, `budgetHit`, `mutants` (first ten), `rest`, `full` (path of `mutants.json`). `nextCall` is `mutate run` with `--patches <out>/mutants` and `--out <out>/runs`, or `runs-2`, `runs-3`, when that directory already holds results. |
| Generate `source` | intentional change | Rust adds `source` (`commit` or `working-tree`) on the generate envelope. It is not a schema property. TypeScript used `source` only to word `next`. |
| Generate summary when `--max-mutants` stops the walk | intentional change | Rust's summary and `next` say the walk was bounded by `--max-mutants`. TypeScript's summary did not add that sentence. `budgetHit` and the time-budget summary are on both. |
| Run counts | same | Flat `killed`, `survived`, `flaky`, `timeouts`, `errors`, `noCoverage`, `unviable`, plus `counts`. A refusal before any mutant omits a kill count. |
| Home paths | intentional change | `summary` and `next` may show `~`. `nextCall.argv` and the `suiteCommand` template keep the real path, because both are run as written. On Windows the home folder is `USERPROFILE` when `HOME` is unset, and a forward-slash spelling of it is scrubbed too. |
| Rust kill names | intentional change | A `cargo test` kill names the tests libtest printed as `FAILED`, and the confirm reruns `-- --exact <name>`. TypeScript named Rust kills only from an LLVM map. |
| `nextCall` paths on Windows | intentional change | A Windows path in `nextCall`, `full`, and `results` is written with `/`. A suite command is not rewritten. |
| Result files and tally | intentional change | Each `results/<id>.json` has the mutant's `file` and `line`, so a tally gap names `file:line`. The tally summary counts kills, and says how many name no test. A node kill name is relative to the package, not the temp worktree. A tally while a run is going counts the mutants still waiting, from `run.json`, which `mutate run` writes before its first mutant. |
| Result files | same | A scored mutant can store `killedBy`, `direction`, `mutantHash`, and `agent`. A history reuse stores `reused: true`, duration 0, and an empty command. Those fields are on the TypeScript result object as well. |

## Errors and exit codes

| Item | Mark | Detail |
| --- | --- | --- |
| Exit 0 and 1 | same | 0 when `ok` is true, 1 otherwise, for the binary. |
| Unknown flag, missing required flag | same | Exit 1. Unknown flags name the flag. A missing required flag names it. |
| Red baseline, no report, timeout, missing tool | same | Stop before the first mutant. No kill count. Missing tool is exit 127 and the text `command not found` (bash) or `: not found` (dash). An exit other than 127 that happens to contain those words can still be a kill. |
| Help and version | intentional change | See the command table. TypeScript help invocations were exit 1. |
| Launcher text | intentional change | See install. Exit 1, stderr, no envelope. |
| Default `--suite-timeout-ms` on `mutate run` and `ledger check` | intentional change | TypeScript defaulted both to 600000. Rust defaults both to 120000. That value is the baseline clock. `golden record` and `golden compare` default to 600000 on both. `check-kill` defaults to 60000 on both. `--test-timeout-ms` defaults to 60000 on both. `--timeout-multiple` defaults to 5 and `--timeout-floor-ms` defaults to 20000 on both. |
| Mutant clock | intentional change | When `--timeout-ms` is omitted, both set the mutant clock to the minimum of the suite timeout and `max(floor, baseline times multiple)`. Rust adds `--timeout-ms`. When it is passed, that value is the baseline clock and the mutant clock, and the formula is not used. TypeScript had no `--timeout-ms`. `--test-timeout-ms` is Node's `--test-timeout`, raised when a test file declares a longer `timeout:`, and capped by the suite clock. |
| Process group | intentional change | On Unix the suite is a process group, and the deadline kills the group. On Windows the deadline uses `taskkill /T` so a grandchild cannot keep the output pipes open. |
| Windows shell | intentional change | A shell suite runs under `sh -c`. On Windows that is the `sh` on `PATH`, else Git for Windows' `bin/sh.exe` found from `git.exe`, else `cmd /C`. `System32\bash.exe` (WSL) is never used. Since 0.8.0 the command reaches Git's `sh` in the `PROBATIO_SUITE_SCRIPT` variable, not on the command line, where the MSYS runtime removed a level of backslashes; and a backslash outside quotes that is followed by a path character (`C:\x\target`) is kept as a path separator instead of being read as an escape. A bare `python3`/`python` skips the Microsoft Store placeholder, and that placeholder's output is a missing tool. |
| A reporter that printed nothing | intentional change | A node or Python run scored by Probatio's reporter that prints no report is `error`, not `killed`: no assertion ran. |
| A baseline that ran no tests | intentional change | `node --test` that finds no test file prints `# tests 0` and exits 0. That is a no-report baseline, not green. |
| Refusal text | intentional change | A red, no-report, or missing-tool baseline ends `next` with the last lines the suite printed. |
| `error:` on a shell-scored mutant | intentional change | When the score comes from the process exit, output containing `error:` is unviable (the summary says did not build), not a kill. TypeScript applied an `error:` check on its make and COBOL paths, not on every shell exit. |

## MCP

`probatio mcp` reads JSON-RPC on stdin and writes one JSON object per line.

| Item | Mark | Detail |
| --- | --- | --- |
| Tool `probatio` | same | `argv` is an array of strings, the CLI words and flags. `isError` is true when `ok` is not true. `structuredContent` is the envelope. |
| Tools `schema`, `mutate_generate`, `mutate_run`, `mutate_tally` | intentional change | Rust advertises these four as well. Argument names are camelCase. `mutate_generate` takes `package`, `out`, and optional `src` and `maxMutants`. `mutate_run` takes `package`, `patches`, `out`, and optional `suiteCommand`, `lineMap`, `serial`, `timeoutMs`, `workers`, `confirm`, `tests`, `maxSelected`, `confirmCount`. `schema` takes an optional `command`. `serial: true` with no `lineMap` writes `<out>/lines.json` as `{"lines":[1]}` when that file is empty. TypeScript advertised only `probatio`, and `tools/call` read `argv` without a tool name. |
| Argument checks | intentional change | An unknown argument, a missing required one, or a wrong type is one `isError` line naming the tool, the argument, and what is expected. Each `inputSchema` sets `additionalProperties: false`. Integer strings and `"true"`/`"false"` are accepted. TypeScript passed `argv` through unchecked. |
| Reply text | intentional change | The text block is the envelope as compact JSON; `structuredContent` carries the same object. `initialize` has short `instructions` and no copy of the tool list, and advertises `tools.listChanged: true`. |
| Tool groups | intentional change | `core` (the `mutate_*` tools, and since 0.8.0 `job_status` and `cancel_job`; always on), `diagnostics` (`schema`), `cli` (`probatio`). `PROBATIO_TOOLS` and `PROBATIO_DISABLE` shape the list; an unknown name or `core` exits 2 with one stderr line. A `probatio:` line in an `agent-tools` block of `AGENTS.md` in the server's directory does the same, below the env vars, and a change sends `notifications/tools/list_changed`. TypeScript had one tool. |
| Client leaves | intentional change | Closing stdin, cancelling a call that is still waiting, or `cancel_job`, stops every process under that call, including the suite's own process group, and removes its mutant trees. On Windows each call is its own kill-on-close job object, so a Git Bash `sleep` that `taskkill /T` does not reach goes too. Killing only the server does too: a kill-on-close job object on Windows, and on Unix each call's child watches for its parent to go. TypeScript's server exited and a running suite kept going. |
| `mutate_diff` | intentional change | First in the `core` group: the lines changed since `since`, scored in one call, with `survivors` returned. TypeScript had no MCP equivalent. |
| Jobs (0.8.0) | intentional change | Every tool call that runs a command is a job. The call waits `waitSeconds` (default 20, at most 600): a run that ends by then answers with its envelope plus `job_id` and `status: "completed"`; one that does not answers with `job_id`, `status: "running"`, and `progress` (`phase`, `done`, `total`, `killed`, `survived`, and the other outcomes so far), and keeps running. `job_status` (`job_id`, `waitSeconds` default 60) waits again or reads progress, and returns the final envelope after the run ends, also from a new server, from `<cache>/jobs/<job_id>.json`. `cancel_job` stops the run and removes its mutant trees. Both are in `core`. TypeScript held the call until the run ended, so a long run hit the client's idle timeout and its reply was lost. |
| 0.9.0 tools and arguments | intentional change | `mutate_patch` (group `core`: `package`, `patch`, `tests`, `reverse`, `suiteCommand`, `timeoutMs`, `confirm`, `lowPriority`). `mutate_diff` gains `continue`, `estimate`, `maxMinutes`, `lowPriority`, and `workers`; `mutate_run` gains `lowPriority`. A running job's `progress` gains `etaSeconds`. The descriptions, the `initialize` instructions, and a running job's `next` recommend `waitSeconds` about 100, because a client may cut a longer call off; the cap stays 600. |
| 0.10.0 jobs | intentional change | A call with no `waitSeconds` answers when its run ends (up to six hours; the host backgrounds a long call and says when it returns); `job_status` waits to the end by default, `waitSeconds: 0` reads progress, and the 600 s cap is now six hours. `status` is one of `running`, `completed`, `failed`, `cancelled`, `not_found`: `error` and `lost` became `failed`, an envelope with `ok` false is `failed` with a `Failed: ... Next: ...` summary, and an unknown `job_id` is a `not_found` answer instead of a tool error. A job past six hours (`PROBATIO_JOB_LIMIT_SECONDS`) is stopped. |
| 0.10.0 tools and answers | intentional change | `mutate_diff` gains `first`. Answers gain `clock`, `buildLock`, `order`, `says` per survivor, `testsCannotFail`, `resultFile`, `evidence`, `exampleLinesSkipped`; the estimate gains `figure`, `clock`, `builds`, and its `nextCall` carries `--timeout-ms`. The default clock is three times the last measured baseline, at least 120000. `examples/` is skipped like test code. Rust diffs gain `body-to-default` mutants, scored first. `readOnlyHint` on `mutate_tally`, `job_status`, `schema`. `probatio ready --json` is new. |
| Unreleased: `mutate_patch` `faults` | intentional change | `mutate_patch` takes `faults` (an array of `{file, line, replacement, tests?, expect?}`) instead of `patch`; exactly one of the two is required, so `patch` is no longer listed as required and a call with neither or both is refused in one line. One baseline, then each fault alone; the reply has `faults` rows (survivors first, with `says`), `survived`, `killed`, `notScored`, `resultFile`, `evidence`, `results`, `baselineMs`. |
| Protocol versions | same | `2024-11-05`, `2025-03-26`, `2025-06-18`. Anything else is answered as `2024-11-05`. |
| `ping`, cancel, bad JSON | same | `ping` is answered while a call runs. `notifications/cancelled` kills that call's process group and drops the reply. A line that is not JSON is skipped. An unknown method is `method not found: ...`. |
| Server version | intentional change | `serverInfo.version` is the crate version (`CARGO_PKG_VERSION`). TypeScript read `version` from `package.json` (0.3.0 at that commit). |
| Node-too-old envelope | not supported | TypeScript printed the `mcp` envelope and exited 1 when Node was older than 22.6. Rust does not. |

## Config and files

| Item | Mark | Detail |
| --- | --- | --- |
| `.probatio.json` | same | Since 0.8.0 also `copy`: an array of paths inside the package, copied into the mutant tree though git ignores them. `suiteCommand` (non-empty string) wins over discovery. `env` must be an object of strings and is passed to the suite. `testLine` and `passLine` must be regular expressions and apply to a shell suite. Any other key is ignored. Invalid JSON, or a pattern that does not compile, stops the run. Discovery is not used. |
| Dropped environment | intentional change | Both drop `NODE_TEST_*` and a `child-lines.mjs` entry in `NODE_OPTIONS`. Rust also always drops `PROBATIO_COVERAGE_MAP`, `PROBATIO_PACKAGE_ROOT`, and `PROBATIO_CHILD_DIR`. `--unset` removes further keys. |
| `mutants.json` and `mutants/<id>.patch` | same | Under the generate out directory. The id is `m` plus the first 12 hex digits of SHA-256 over `file`, start, end, and operator, separated by NUL. Seed default is 20261003. Default `--src` is `src`. Default source is the commit (`HEAD` unless `--commit`), unless `--working-tree` or the tree is not a git checkout. |
| `baseline.json`, `results/<id>.json`, `run.json`, `history.json` | same names | A green `baseline.json` is kept when its command template matches. A mutant that already has a result file is not run again. |
| `lines.json`, `not-started.txt` | intentional change | Rust writes `lines.json` from Go, Node, JaCoCo, `cargo llvm-cov`, or pytest `coverage.py` when that report exists and you did not pass `--line-map`. It does not download a tool. `not-started.txt` receives the ids when the unmapped large-batch stop fires. |
| `node_modules` | intentional change | Both symlink `node_modules` into a worktree and do not rewrite the command string. TypeScript symlinked each `node_modules` it found under the package, including a nested one, and also looked beside the main checkout when the run started in a worktree. Rust links the package-root `node_modules` when the worktree or copy does not already have one, and puts `node_modules/.bin` on the suite `PATH`. Removing the worktree or the copy does not delete the package `node_modules`. |
| Non-git package | intentional change | Rust scores a package that is not a git checkout by copying it. TypeScript's run path was built around git worktrees. |
| Output folder (0.8.0) | intentional change | `mutate diff` writes to `<project root>/.probatio/diff/<package path>`, where the root is the top of the git checkout; 0.7 wrote `<package>/.probatio/diff`. `PROBATIO_DIR` moves the folder (a relative value is read from the root), and `--out` still wins. Every `.probatio` folder Probatio writes to gets a `.gitignore` of `*`. TypeScript wrote where `--out` said. |
| Mutant tree and build cache (0.8.0) | intentional change | One git worktree per worker per run, in `<cache>/<checkout key>/<slot>/tree` (`PROBATIO_CACHE_DIR`, else `%LOCALAPPDATA%\probatio`, `~/Library/Caches/probatio`, `~/.cache/probatio`). It is filled with your tracked and untracked files, mtimes kept; ignored files are not copied. After each mutant, changed files are copied back and files the suite added are removed. Each slot keeps `target/` as `CARGO_TARGET_DIR` between runs, and a file a mutant edited is given a new mtime in every later tree, so cargo never reuses a mutated build. The value of a `--target-dir` in the suite command is replaced with that directory for mutant runs, not for the baseline. Before the first mutant the suite runs once in each tree with no mutant (clock: ten times the mutant clock, at least 30 minutes); a test that fails there stops the run with no score, and `.probatio.json` `copy` lists ignored files the tree needs. A slot is locked with an OS file lock, so a killed run frees it at once, and the next start removes trees of free slots and 0.7's `probatio-<hex>-<n>`, `probatio-copy-*`, and `probatio-cargo-*` temp folders older than an hour. 0.7 made a fresh worktree in the temp folder for every mutant and deleted the target directory at the end of the run. TypeScript made a worktree per mutant. |
| Mutant cache layout (0.9.0) | intentional change | `<cache>/<8 hex>/<slot>/t` for the tree and `.../b` for the build folder (`.../p` for a run pinned to `--commit`), 11 characters shorter than 0.8's `<16 hex>/<slot>/tree` and `target`, for Windows' 260-character limit. On Windows a tree whose longest file path would reach 260 characters is refused before it is made, naming `PROBATIO_CACHE_DIR`. Replies give `treePath`, `treePathLength`, and `longestTreePathLength`. 0.8's folders are removed by the next sweep once no run holds them, so the first 0.9 run on a checkout builds its cache again. |

## Discovery and scoring

TypeScript `discoverSuite` walked the tree and required test files before it named most commands. The order started with `run_tests.sh`, then Cargo (only with a Rust test), Go (only with a `_test.go`, and a `go.mod` at or above the package), Swift, Maven (only with a Java test), dotnet, pytest, unittest, Node test files, Mocha, and a Makefile `test` target that linked COBOL tests.

Rust names a command from a marker at the package root and does not launch the tool. Order: `go.mod`, `Cargo.toml` (this wins over `package.json`), `pom.xml`, `package.json` (`scripts.test` when that string is non-empty, otherwise `node --test`), `pytest.ini` or `pyproject.toml`, `Package.swift`, a root `.sln`, `.csproj`, or `.fsproj`, `Makefile` or `makefile` or `GNUmakefile`, a Mocha rc file, `CMakeLists.txt`, `test_*.py` in the root or in a direct child `tests/`, a root COBOL file, a root C or C++ file, a root assembly file.

| Item | Mark | Detail |
| --- | --- | --- |
| `run_tests.sh` | not supported | TypeScript ran `bash run_tests.sh` when that file was at the package root. Rust does not look for it. Pass `--suite-command`. |
| Parent `go.mod` | not supported | TypeScript accepted a `go.mod` above the package and skipped a nested module. Rust only sees `go.mod` in the package root. The discovered command is `go test ./...`, not `go test -json ./...`. The coverage step is `go test -coverprofile=<out>/coverage-raw.out ./...`, and only for that discovery string. |
| `package.json` `scripts.test` | intentional change | Rust uses that string as the suite command. TypeScript discovery did not read `scripts.test`. |
| `ctest`, `cobc -xj`, `make test` for C and assembly | intentional change | Rust discovery names `ctest --output-on-failure`, `cobc -xj`, and `make test` for a root C, C++, or assembly file. TypeScript did not name those from a marker alone. |
| Pytest and unittest commands | intentional change | Rust discovery is `python3 -m pytest` and `python3 -m unittest discover`. A reporter shipped in the binary scores them. TypeScript's discovered command strings were `python3 pytest` and `python3 unittest`, with reporters shipped as files under `dist/mutate/`. |
| `dotnet run` | not supported | TypeScript could name `dotnet run` for an Exe project under a test directory. Rust names `dotnet test` from a root `.sln`, `.csproj`, or `.fsproj`. |
| Marker without test files | intentional change | Rust names the command from the marker even when no test file is present. TypeScript returned no suite until it found tests. |
| Makefile that would `curl` or `wget` a missing file | not supported | TypeScript refused that `make test` before the suite ran. Rust has no such refusal. |
| More than 30 mutants and no line map | intentional change | Rust stops before the first mutant. A baseline under five seconds does not waive the stop. The ids go to `not-started.txt`. TypeScript waived that stop when the baseline was under 5000 ms, and also skipped it for suite kinds it treated as mapped (`node`, `pytest`, `c`, `go`, `maven`, `cargo`, `dotnet`, `mocha`) before a map file existed. |
| One call with a line map | same outcome, different gate | Both score the mutants that have no result yet in that call, until a budget stops the call. Rust's budget flags are `--budget-ms`, or `--max-minutes` when `--budget-ms` is omitted, and `--max-mutants`. `--confirm-count` must equal the waiting count or the run stops before a mutant. TypeScript did not have `--confirm-count`. |
| `--workers` | intentional change | Default 1 on both. A higher value runs that many worktrees, or copies when there is no git checkout. TypeScript refused a value below 1. Rust uses 1 for a value below 1. A kill is rerun twice unless `--no-confirm`. A rerun that passes is `flaky`. A rerun that errors is not treated as a pass. |
| Test code (0.8.0) | intentional change | `mutate generate` and `mutate diff` skip test code unless `--include-tests` (MCP `includeTests`): files under `tests/`, `test/`, `benches/`, `__tests__/`, test file names (`*_test.go`, `test_*.py`, `*_test.py`, `conftest.py`, `*.test.*`, `*.spec.*`, `FooTest.java`, `FooTests.cs`, Rust `tests.rs`), and Rust items under `#[cfg(test)]`, `#[test]`, or another test attribute. `testLinesSkipped` counts the lines left out. TypeScript mutated them. |
| `mutate diff --since` (0.8.0) | intentional change | One ref other than `HEAD` is read from its merge-base with HEAD. `A..B` starts at `A`, `A...B` at the merge-base of `A` and `B`, and `B` must be HEAD. 0.7 diffed against the ref itself, so after `main` moved on, its new lines were scored as the branch's changes. |
| Mutants that do not build (0.8.0) | intentional change | `mutate diff` lists them under `unbuildable`; they are never survivors. A cargo `could not compile` before any test ran is unviable even when the quoted source says `panic!` or `assert!`. A Rust `||` or `&&` with no left operand (a closure such as `move || x`, a double reference such as `&&str`) is not mutated, and a lifetime (`'a`, `'static`) or a raw string is masked correctly. 0.7 read `&'static str` as the start of a char literal and left the code after it unmutated. |
| A capped `mutate diff` (0.9.0) | intentional change | More mutants than `--max-mutants` are spread across the changed files (round-robin by file, one per changed line first), and `nextCall` is the same call with `--continue`. 0.8 sorted by file and line and cut the list, so the first files took the whole budget, and a larger cap reran the first mutants. |
| Time budget (0.9.0) | intentional change | `--budget-ms` and `--max-minutes` stop a run before the next mutant once the time has passed since the call began, the baseline included. 0.8 checked them only while it listed the mutants, so a budget that passed during scoring stopped nothing. |
| Snapshot of mutated files (0.9.0) | intentional change | The mutant tree is restored from the text each mutated file had when the run started. 0.8 restored it from your tree, so an edit during a run changed what later mutants were applied to and failed them with "patch does not apply". |
| Equivalent survivors (0.9.0) | intentional change | A survivor that matches a `findings add --status equivalent` record in `<project root>/.probatio` (by mutant id, or by file, line, and line text) carries `equivalent` with the reason in `mutate diff` and `mutate tally`. 0.8 never read those records. |
| `flaky` | intentional change | A kill that does not repeat on both confirmation reruns is `flaky`. Earlier AGENTS.md text said the scorer never assigns it; the scorer did. |
| Strings and comments | same on the success path | The scanner does not emit a mutant inside a string or a comment. The generate summary says `No string-literal mutant.` and `stringLiteralMutants` is 0. |
| Generate refusal for a string or comment hit | not supported | If the TypeScript scanner reported a point inside a string or a comment, generate exited 1 and did not write the batch. `stringLiteralMutants` was the violation count. Rust does not have that refusal. |

## Operators

Core operators stay the default, so earlier ids do not move for a core run. Wide operators (`--operators wide`) are the arithmetic, integer-constant, and dropped-statement set from 0.3.0. String concatenation is left alone. `.ts`, `.tsx`, and `.jsx` also get `negate-condition`, `negate-ternary`, and `drop-not` from the standard-library scan. `.d.ts` is not scanned as TypeScript.

| Item | Mark | Detail |
| --- | --- | --- |
| `.jsx` | intentional change | Rust scans `.jsx` with the text operators and those three AST operators. TypeScript's text scanner did not list `.jsx`. |
| `.mjs`, `.cjs`, `.cxx`, `.hpp`, `.hh`, `.hxx` | same | Both scanners accept them. |

## Benchmarks

The TypeScript timings were measured once, on one machine, and are recorded in `CHANGELOG.md` under 0.5.0 (five runs per command, TypeScript `c5cd175` under Node 22.23.4, Linux 6.12, x86_64, 4 cores, Intel Xeon, 16 GB). Kill counts matched on every scored run. Nothing in this repository runs the TypeScript program, so those figures are not repeated. Current Rust figures are in the `README.md` benchmark table. That table is a measurement of those commands on that machine. It is not a claim about any other suite.

## Schema text that was not updated

`schemas/mcp.schema.json` still says the envelope is printed when Node is too old to run the server. The Rust binary does not print that envelope. `probatio mcp` starts the stdin server. This file records that mismatch. The schema text was not changed in the same edit.
