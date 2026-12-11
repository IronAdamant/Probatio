# Agent contract

Probatio is the program in this repository. Agents run it. A person who is not going to run commands can stop after the top of `README.md`.

The shipped program is the Rust binary. `cargo build` writes it, and `cargo test` runs its suite. The TypeScript CLI was replaced by that rewrite, and the rewrite is complete. Changelog entries through 0.3.0, and the notes in `docs/` other than `docs/releasing.md`, describe the TypeScript program. Do not follow those notes as the current contract. The crate version is 0.12.0, and the MCP server reports it. Read a command from `schemas/` or `probatio schema <command>`. A changed `schemaVersion` means a field you read may have moved.

Probatio scores a test suite. It does not replace the suite, write the missing test, fetch a toolchain, or prove a change is safe. A kill is an assertion the suite already had.

## How to run it

Prefer the `probatio` MCP server when it is connected. The tools are `mutate_diff`, `mutate_patch`, `mutate_generate`, `mutate_run`, `mutate_tally`, `job_status`, and `cancel_job` (group `core`), `schema` (group `diagnostics`), and `probatio`, which runs any CLI command by argv (group `cli`). Argument names are camelCase. An unknown argument, a missing required one, or a wrong type is refused in one line that names the argument, what is expected, and the fix; fix the call rather than retrying it. An array sent as its JSON text (`"[\"a\"]"`) and an integer sent as text (`"590"`) are read as the array and the integer. The server is `probatio mcp` on stdin. `src/main.rs` handles that before dispatch. A normal command named `mcp` is a refusal, because the server is the process that reads stdin.

This checkout launches it from `.grok/config.toml` through `.grok/probatio-mcp.sh` (`cargo run --quiet --offline -- mcp`). A session that is already open does not see a server that was just added.

If the server is not connected, build once in this checkout and call the binary:

```bash
cargo build --offline
./target/debug/probatio <command>
```

Every command prints one JSON object and exits 0 only when `ok` is true. The fields are `schemaVersion` (2), `ok`, `command`, `summary`, `next`, and `nextCall`. `nextCall` is `{ "argv": [ ... ] }` or null. Run that argv as printed. Paths inside it are not rewritten to `~`. A home path in `summary` or `next` is, except on Windows, where the path of a file a command wrote (`resultFile`, `fullList`, `results`, `full`, and the same path in `summary` or `next`) is printed whole with `/`, so it opens as given; elsewhere those fields write the home as `~` too.

Extra fields do not change `schemaVersion`. On `mutate run`, `suiteCommand` is the template, before `{tests}` is filled in. A refusal omits kill counts. The words "not a kill count" may still appear in `next`.

## After an edit

Call `mutate_diff` when you have changed code and want to know whether the changed lines are tested. `package` is the project directory; it defaults to the git root of the server's working directory, and outside a git checkout the call says to pass it. Grep and coverage cannot tell you that: a line can run under a test that never checks it. It diffs the working tree against `since`, mutates only those lines, runs the suite on each mutant, and returns `survivors` with `file`, `line`, `column`, `original`, and `replacement`. Each survivor is a changed line no test checks: add a test that fails on that change and passes on your code, then call `mutate_diff` again. Each call starts from a fresh `<project root>/.probatio/diff/<package path>`, so the new test counts. The refusals below (red baseline, missing tool) apply the same way. `file` and `line` are your working-tree lines at the time of the call; the run keeps a snapshot of each mutated file, so an edit while it runs does not change what is scored.

Before a run on a large package, call `mutate_diff` with `estimate: true`. It scores nothing and returns the mutant count and `estimate`: the time for one call (`thisCallMs`) and for all of them (`allMs`), from the last call's recorded cost when the suite command is the same, else from two timed suite runs in a mutant tree. The summary says which figure it used, and, for a suite that compiles, how many builds the call takes (one per mutant, plus the tree's first build when its build folder is empty). Tell the user the numbers when the run is long.

The clock: with no `timeoutMs`, each suite run gets three times the last measured baseline (the estimate's, kept in `<out>/clock.json`; the last scored call's, in `<out>/cost.json`; or for `mutate run`, the out directory's last `baseline.json`), never less than 120 s. Every answer has `clock` (`timeoutMs` and `basis` in words), and the estimate's `nextCall` carries `--timeout-ms`. While the last line a suite printed is cargo's "Blocking waiting for file lock", the clock stops (up to an hour): another cargo holds the build folder. The answer gives the wait in `buildLock` and names a Probatio job on this machine that was running then, or says none was.

Order: mutants are scored most suspicious first. `first` (`--first`, repeat it; files, `file:line`, or `file:start-end` from the package, such as Chisel's test gaps) goes before everything; then each Rust function the diff changed with its whole body replaced by a default (`{}`, `{ Default::default() }`, or `{ Ok(Default::default()) }`): when no test fails, the tests that reach it cannot fail, and the reply starts "These tests cannot fail" and lists them in `testsCannotFail`; then lines in functions no test file names; boundary comparisons first within each. `order` says what the order was. With `maxMinutes` or `maxMutants`, the budget goes to the likeliest gaps.

Each survivor has `says`, a sentence a reviewer can paste ("`<` became `<=` at src/fuel.rs:25 and no test noticed: the boundary value itself is not tested."). `resultFile` is `<out>/survivors.json` with every row, and `evidence` (`probatio:<run out>#survivors`) is the pointer `adsertio_claim` takes.

A lane in its own git worktree: pass `worktree_root` (CLI `--worktree-root`) with the worktree and `since: main...HEAD`, from whatever checkout the server runs in (usually the main one). The call then reads the lane as if it ran there: the default package is the worktree's git root, relative paths (`package`, `out`, `patches`, `lineMap`, `targetDir`, and `mutate_run`'s `tests`) are read from it, and a `package` outside it is refused ("is outside --worktree-root ... Nothing ran"). `mutate_patch`, `mutate_run`, `mutate_generate`, and `mutate_tally` take it too. The mutant tree is in the cache, outside the worktree, and the baseline runs there (`baselineIn: "mutant tree"`), so nothing is written in the worktree but `.probatio/`. For a cargo suite add `targetDir`, the lane's own cargo target folder (`<worktree>/target`, or its `CARGO_TARGET_DIR`): each mutant tree's build folder starts as a copy of it (file times kept, `incremental/` and cargo's lock files left out), so the first mutant build reuses the lane's build instead of compiling cold. The folder is copied from and never written: a mutant built into it would be run by the lane's next `cargo test`. The copy takes a shared lock on the folder's cargo lock files, so it waits while a cargo compiles there (up to an hour, not counted against any clock, reported in `targetDir.waitedMs`); it is refused when the folder holds builds of another checkout of the same repository (cargo would take them for fresh), skipped when it holds no build of this one, and made again only when the lane's build changed (`kept: true` otherwise). On NTFS it is a full copy per tree (`workers` trees); `estimate: true` states its files and bytes in `estimate.targetDirCopy`. The answer's `targetDir` has `from`, `copiedFiles`, `copiedBytes`, `copyMs`, `waitedMs`, `kept`, and `skipped`. Without `worktree_root` or `targetDir` the baseline runs in the package, as in 0.11.0, so a cargo suite writes the package's `target/` as your `cargo test` would.

The table: every scored answer (`mutate_diff`, `mutate_patch` with `patch` or `faults`, `mutate_run`, `mutate_tally`) has `table`, a markdown table a reviewer pastes: a header `| file:line | change | outcome |`, a `|---|---|---|` line, one row per seed (survivors first, then flaky, timed out, errored, refused, killed, did not build, no coverage; at most 30 rows, then `(<n> more rows: <file>)`), and a last line `Totals: <n> mutants: 1 survived, 3 killed.` (`seeded faults` for `faults`). `change` is `` `original` -> `replacement` ``, or `fn body -> ...` for a whole body; a kill names its test (`killed by t::a`). The MCP reply gives the table as its first text block and the envelope JSON, without `table`, as the second; `structuredContent` has both.

Cheaper tests per mutant: `{file}` and `{module}` in the suite command are the mutated file and its module path (`src/fuel.rs` is `fuel`, `src/a/b/mod.rs` is `a::b`), so `cargo test {module}` runs only that module's tests for each mutant; the baseline and the tree check run the whole suite. Each mutant still builds once.

How many one call scores: with a line map (the one the baseline writes, see "Line map", or `lineMap` / `--line-map`) every mutant, each with only the tests that ran its line, and no mutant starts after 10 minutes unless `maxMinutes` says otherwise. With no line map, 30; `serial: true` (`--serial`) scores them all, each with the whole suite, and the baseline still writes its map when it can. `maxMutants` (`--max-mutants`) is the most per call in every case. Mutants are spread across the changed files (round-robin by file, one per changed line first), and `notRun` counts the ones with no result. `lineMapUsed` says whether the run had a map. `nextCall` is then the same call with `continue: true` (`--continue`): it keeps the results already written and scores the rest that have none, without rerunning the first ones. A continued call whose changed lines or text differ starts over and says so. `maxMinutes` (`--max-minutes`, or `--budget-ms`) stops starting mutants once that much time has passed since the call began, the baseline included; one mutant is always scored, and `nextCall` continues. `lowPriority: true` (`--low-priority`) runs the suites and builds below normal priority (Windows below-normal class, Unix niceness 10), so a run can go on beside other work on one machine; it does not limit build jobs, so put `-j` in the suite command for that.

The reply lists at most 10 `survivors` and 10 `unbuildable`. `survivorsLeftOut` and `unbuildableLeftOut` count the rest, and `fullList` names `<out>/survivors.json`, which has every row. Each survivor has an `id`. A survivor that cannot change behaviour (an equivalent mutant) can be recorded once with `findings add --state <project root>/.probatio --root <package> --status equivalent --id <id> --file <file> --line <line> --reason <why>` (`next` gives the call); later `mutate_diff` and `mutate_tally` replies label it with `equivalent` (the reason) and point at the first open survivor. A record matches by mutant id, or by file, line, and the line's text; a later `--status open` for the same id takes the label back.

`since`:

- `HEAD` (default): uncommitted edits. Untracked source files count whole.
- One ref, such as `main`: the lines this branch changed, diffed from the merge-base of that ref and HEAD. Lines that only changed on `main` are not scored, even after you merged `main` into the branch. Use this to score a branch.
- `A..B` starts at `A` itself (git's two dots); `A...B` starts at the merge-base of `A` and `B`. `B` must be HEAD (empty means HEAD), because mutants run on the working tree. Uncommitted edits count in every form.

`paths` (`--path`, repeat it) keeps only the changed files under those prefixes or globs, from the package (`src/storage`, `src/**/*.py`; `*` and `?` stop at `/`, `**` does not). Use it when the diff holds files you did not write, such as other agents' work since a shared seed commit. `pathLinesSkipped` counts the changed lines it left out, and the summary names them.

Test code is not mutated: files under `tests/`, `test/`, `benches/`, `__tests__/`, test file names (`*_test.go`, `test_*.py`, `*.test.ts`, `FooTest.java`, Rust `tests.rs`, ...), and Rust items under `#[cfg(test)]`, `#[test]`, or another test attribute. `testLinesSkipped` counts the changed lines left out. Example programs (files under `examples/` or `example/`) are left out the same way and counted in `exampleLinesSkipped`: no test is expected to hold them. Pass `includeTests: true` only when the user wants test code and examples mutated. A mutant that did not build is in `unbuildable`, not in `survivors`: it is not a gap and not a score.

## Check that a test holds a fix

`mutate_patch` scores one change you give as a unified diff, the way a mutant is scored. The usual use: undo a fix and check that the test written for it fails. Pass `package`, `patch` (the diff text, or the path of a file that holds it; paths from the checkout top or from the package), and `tests` (the test names; they go at `{tests}` or `{tests,}` in the suite command, after `--` for `cargo test`, or at the end for pytest; no names runs the whole suite). `reverse: true` applies the diff in reverse, so the fix's own diff (`git diff <fix>~1 <fix>`) undoes the fix. The diff is applied with `git apply` in a mutant tree, never in your tree. The tests run there once without it, where they must pass, and once with it. `outcome` is `killed` (a test failed with the diff: it holds the fix), `survived` (no test noticed: add one that fails with the diff applied), or `flaky`. `unviable` (the diff did not build), `timeout`, and `error` are not scores, and `ok` is false. A kill is rerun twice unless `confirm: false`. A diff that does not apply to your tree is refused before anything runs.

Seeded faults written by hand (a list of faults; "seed these faults and say which test fails") go in one call: `faults` instead of `patch` (exactly one of the two), an array of `{file, line, replacement, tests?, expect?}`. `file` is from the checkout top or from the package, and must be inside the package. `line` is 1-based, the line as the file stands in your working tree now (uncommitted edits count, as for `patch`). `replacement` is that line's new text (its line end is kept). `tests` replaces the call's `tests` for that fault. `expect` is text the line holds now: when it does not, that fault is refused, so a stale line number is not seeded on the wrong line. The tests run once in the mutant tree with no fault, with every fault's test names (the whole suite when a fault names none); they must pass, or nothing is scored. Then each fault alone, the tree restored after each. Your tree is never written. The reply's `faults` has one row per fault, survivors first: `id` (`fault-<n>`, n its place in your list), `file` (from the package), `line`, `outcome` (`survived` with `says`, the sentence a reviewer pastes; `killed` with `killedBy` when the suite names the test; `flaky`, `unviable` (did not build), `timeout`, or `error` with `reason`; `refused` with `reason`, for a fault that could not be seeded: file missing or outside the package, line out of range, `expect` not there, or the replacement the same as the line). One refused fault does not stop the others. The summary reads "3 of 11 seeded faults survived: src/a.rs:25, ... 7 killed, 1 refused." `survived`, `killed`, and `notScored` count them. `resultFile` is `<out>/survivors.json` (`survivors` and every row), `results` holds one `<id>.json` per scored fault, and `evidence` (`probatio:<out>/run#survivors`) is the pointer `adsertio_claim` takes. `<out>` is `<project root>/.probatio/faults/<package path>` (CLI `--out`), cleared at each call. `ok` is false only when no fault was scored. The clock, `lowPriority`, `waitSeconds`, and `confirm` work as for a diff (a cargo build-lock wait does not count against the clock), and a running job's `progress` counts faults (`done` of `total`).

## Long runs are jobs

Every MCP call that runs tests (`mutate_diff`, `mutate_patch`, `mutate_run`, `probatio`) is a job. With no `waitSeconds` the call answers when the run ends (up to six hours). Claude Code moves a long call to the background and tells you when it returns, so you start it, carry on, and the result arrives by itself. Pass `waitSeconds` for an early answer: if the run has not ended by then, the reply has `status: "running"`, a `job_id`, and `progress` (`phase`, `done` of `total`, `killed`, `survived`, and `etaSeconds` once the baseline is known), and the run goes on. Then call `job_status` once with that `job_id` and no `waitSeconds`: it answers when the run ends. Do not poll. `job_status` with `waitSeconds: 0` reads progress at once. It also answers after the server restarted.

Every job answer has a top-level `status`, one of `running`, `completed`, `failed`, `cancelled`, or `not_found`, and a one-line `summary`. A run whose answer has `ok` false is `failed`: its summary starts `Failed:`, gives the cause, and ends with `Next:` and the step to take. A job that stopped with the server that ran it is `failed` too; the results it wrote are kept. A job has an overall limit of six hours (`PROBATIO_JOB_LIMIT_SECONDS`); past it, it is `failed` and every process under it is stopped. `cancel_job` stops a run and every process under it and removes its mutant tree. Do not start the same run twice to see whether the first is still going: ask `job_status`.

`probatio ready --json` prints one line: `ready` is always true (Probatio has nothing to build), and `summary` names the last diff run's survivors, the measured baseline the next clock comes from, and the jobs running.

## A campaign

The package is the directory the user named. It can be this repo or another checkout. Do not edit that checkout's source, tests, or environment to make a suite pass. Do not install a tool the binary refused to fetch.

1. Call `mutate_generate` with `package` and `out`. Use `<project root>/.probatio/generate` unless the user named a directory. The project root is the top of the git checkout; `.probatio/` ignores itself, so it is never committed. Pass `src` when they named one directory. Pass `maxMutants` only when they asked for a slice. Generate does not run the suite. The summary states the count, and the bound when the walk stopped early.
2. Tell the user the mutant count and the suite command you will use. If the count is above 100 and they did not ask for the whole repository or a serial campaign, stop and wait.
3. Call `mutate_run` with `package`, `patches` set to the generate directory, and `out` set to `<project root>/.probatio/run` unless they named one. Set `timeoutMs` to one full suite run with room to spare. The default is three times this out directory's last baseline, at least 120000. A Maven suite needs 600000 or more.
4. For 30 mutants or fewer, omit `lineMap` and `serial`. For more than 30, pass a real line map, or set `serial` to true. See "Line map" below. With a line map, one call scores every mutant that has no result yet. Without one, more than 30 mutants stop before the first mutant. `confirmCount`, when you pass it, must equal the waiting count. `workers` (`--workers`) runs that many worktrees at once. A kill is confirmed by rerunning the killing test twice unless you pass `confirm: false` (`--no-confirm`).
5. Read the envelope. `ok` false is a stop. Show `summary` and `next`. A red baseline, a missing report, a timeout, a missing tool, or "No line map" means nothing was mutated. Do not read a kill count from that run.
6. When `ok` is true, call `mutate_tally` on the same `out`. `deletedTests` is 0. `noKillsYet` is not a deletion list. Do not delete a test.

`mutate generate` sets `nextCall` to `mutate run` with `--patches` at `<generate-out>/mutants` and `--out` at `<generate-out>/runs`. That argv has no suite command, so resolution below supplies one. A campaign that already chose `<package>/.probatio/run` should keep using that directory.

A `nextCall` from `mutate run` continues the same out dir. It keeps `--suite-command` as the template, and it omits `--confirm-count`. A finished run sets `nextCall` to null. Reusing an out dir keeps the result files already there and scores the mutants that do not have one. A new campaign uses a new out dir.

A long `mutate_run` is a job (above). Other calls are answered meanwhile, and another agent may call `mutate_tally` on the same `out`: it counts the mutants that have a result and the ones still waiting. If a run was stopped, run the same call again. Closing the server, cancelling a call that is still waiting, or `cancel_job`, stops the suite it started and removes its mutant tree. The package is never edited, so nothing needs restoring. A green `baseline.json` is kept when its `command` is the same template. A mutant that already has `results/<id>.json` is not run again.

## Suite command

Resolution order:

1. MCP `suiteCommand`, or CLI `--suite-command`. An empty string is an error.
2. A non-empty string `suiteCommand` in `<package>/.probatio.json`.
3. Discovery at the package root.

`env` must be an object of strings and is passed to the suite. `copy` must be an array of paths inside the package: files or folders git ignores that the mutant tree needs. `testLine` and `passLine` must be regular expressions. A shell suite names a test from each `testLine` match, and a non-zero exit blames the last of those lines unless `passLine` was printed. A pattern that matches nothing is not a report. Any other key is ignored. Invalid JSON, or a pattern that does not compile, stops the run. The next line says to fix the file. Discovery is not used. A flag or a `.probatio.json` command does not require `package.json` to parse.

Discovery does not launch the tool:

- `go.mod` then `go test ./...`
- else `Cargo.toml` then `cargo test` (this wins when `package.json` is also present)
- else `pom.xml` then `mvn -B test`
- else `package.json`: a non-empty string `scripts.test` is used as written, otherwise `node --test`. No other `scripts` key is read. Invalid `package.json` stops the run the same way.
- else `pytest.ini` or `pyproject.toml` then `python3 -m pytest`
- else `Package.swift` then `swift test`
- else a root `.sln`, `.csproj`, or `.fsproj` then `dotnet test`
- else `Makefile`, `makefile`, or `GNUmakefile` then `make test`
- else `.mocharc.json`, `.mocharc.js`, `.mocharc.cjs`, `.mocharc.yml`, or `.mocharc.yaml` then `mocha`
- else `CMakeLists.txt` then `ctest --output-on-failure`
- else `test_*.py` in the package root, or in a direct child directory named `tests`, then `python3 -m unittest discover`
- else a root `.cob`, `.cbl`, or `.cobol` then `cobc -xj`
- else a root `.c`, `.cc`, `.cpp`, `.h`, or `.hpp` then `make test`
- else a root `.s`, `.S`, or `.asm` then `make test`
- else stop and ask. Do not invent a command.

Pytest is `pytest`, a path whose last component is `pytest` (including `.venv/bin/pytest`), or `python` / `python3` followed by `-m pytest`. Arguments after that program are passed through. `{tests}` and `{tests,}` stay tokens. Unittest is the same Python programs followed by `-m unittest discover`, with an optional `-s` directory. The run loads `test_*.py` by file path from the package root, from `tests/`, and from `test/`, including a folder with no `__init__.py`. `-s` limits that walk. A test that ran and failed is a kill, including `ValueError`. A load failure (`SyntaxError`, `IndentationError`, `ImportError`, or `ModuleNotFoundError`) is unviable. A pytest baseline writes `<out>/lines.json` when `coverage.py` imports, and that map selects tests without a `{tests}` token. If `coverage.py` does not import, the map is not written and the large-batch stop still applies. A unittest baseline writes `<out>/lines.json` with the standard library: the reporter records which lines of the files under the package each test ran (`sys.monitoring` on Python 3.12 and later, about 10% on the suite's time; `sys.settrace` before that, several times slower). A line that ran outside any one test (a module body, `setUpClass`) runs the whole suite for a mutant there. Test files are left out. If tracing fails, no map is written, the large-batch stop applies, and `next` says so. A mutant runs every test the baseline map gave its line; the `maxSelected` cap applies to names you pass. A caller `--line-map` is not replaced. `make test` stays on the process exit. It is also the command for C, COBOL, and assembly. When a mutant is scored from the process exit, `next` says a crash whose text contains `error:` can be filed as did not build. The result file may include `killedBy`. The envelope does not.

`{tests,}` is filled in first, then `{tests}`. A command that only has `{tests,}` does not also count as `{tests}`. `{tests}` single-quotes each selected name. `{tests,}` joins names with commas. A name must be ASCII letters, digits, or `_` `-` `.` `/` `:`. An empty name, or any other character, refuses the run. `::command` is not a test id.

There is no `--only-test` flag. A keep id is a test name the suite can collect. To score names, put `{tests}` or `{tests,}` in the suite command and supply the names from a `files` map or a `--tests` file. Do not invent a flag.

When the package has `node_modules/.bin`, that directory is on the suite process PATH for the baseline and for a mutant worktree or copy. The command string is not rewritten. The worktree (git) holds your tracked files and the untracked files git does not ignore, never `.probatio`. The copy (no git) skips `.git`, `target`, `node_modules`, `dist`, and `.probatio`. Each gets a symlink to the package `node_modules` when the destination does not already have one. Removing the worktree or the copy does not delete the package `node_modules`. A shell exit 127 whose stderr contains `command not found` or `: not found` is a missing tool on the baseline (`judgement` `missing-tool`) and outcome `error` on a mutant. Bash prints the first phrase. Dash, the usual `/bin/sh` on Ubuntu, prints the second. An exit 1 whose text happens to contain those words can still be a kill. The binary does not fetch a toolchain.

A command with `{tests}` or `{tests,}`, an empty name list, and a line map that does not choose tests, refuses before the baseline.

## Line map

Pass `--line-map` only when the file exists and is non-empty. MCP `lineMap` is that path. MCP `serial: true` on `mutate_run` with no `lineMap` writes `<out>/lines.json` as `{"lines":[1]}` when that file is empty, then passes it. That file is a permission slip. On `mutate_diff`, `serial: true` is `--serial`: it lifts the stop without a slip, so the baseline can still write a map that chooses tests.

A `files` object chooses tests:

```json
{"files":{"src/A.java":[{"start":3,"end":5,"tests":["FooTest","BarTest"]}]}}
```

`start` and `end` are inclusive 1-based lines. The line of a mutant is one plus the number of newline bytes before its start offset in the unmutated package file.

Any other shape only allows the batch. That includes `{"lines":[1]}`, a non-JSON file, and `"files"` as an array. An empty `{"files":{}}` chooses, names nothing, and every mutant is `no coverage`. The empty-name refusal does not fire for that map.

Names for one mutant, in order: the mutant's own test list when it is non-empty, else the map names when the map chooses, else the `--tests` file (one name per line) when the map is absent or is a slip. `--tests` is ignored when the map chooses. The baseline command receives every name from a choosing map, with no cap. Each mutant then records at most `maxSelected` names (default 30), except names from the map the baseline wrote at `<out>/lines.json` for a Python suite: those are all run. `selectionCapped` and `selectedCount` say when the cap applied.

A line the choosing map does not list is outcome `no coverage`, duration 0, no `command` field, and the suite is not started. A line the map lists with an empty test list was executed and named no test. The whole suite runs. The outcome is killed or survived.

A choosing map that names at least one mutant in the batch, together with a suite command that has neither token, refuses after a green baseline and before any result is written. Summary: "The line map named tests and the suite command has no {tests} token." The map at `<out>/lines.json` written by the baseline is the exception, and that refusal does not apply. A pytest map passes the names to the reporter. A Go, Node, Java, or Rust map runs the command as written when it has no token, and records the names on the result. A line map passed in still needs the token when it names tests.

After a green baseline, and only when the caller passed no line map, the run collects for `go test ./...`, `node --test`, `mvn -B test` (or that command with a `{tests}` token), `cargo test`, and pytest. Go reads a cover profile. Node reads the coverage report from `--experimental-test-coverage`. Java reads `target/site/jacoco/jacoco.xml` only when `pom.xml` contains `jacoco` and that file exists. Rust reads `cargo llvm-cov` only when that program is on `PATH`. Pytest keeps the `coverage.py` map, which still names tests. Unittest traces with the standard library, as above; no coverage tool is installed. A missing tool or an empty report records `lineMap` as an empty string, leaves the large-batch stop in place, and names the tool in `next`. That second step does not turn a green baseline red. The binary does not download a tool, and it does not stamp one list of test classes onto every line.

No usable line map, and more than 30 mutants pending: stop before the first mutant. A baseline under five seconds does not waive that stop. The ids go to `not-started.txt`. With a line map, one call scores every mutant that has no result yet. `confirmCount`, when passed, must equal that waiting count or the run stops before a mutant. `--workers` above 1 runs that many worktrees or copies, each with its own suite process. A finished run that still has a survivor sets `nextCall` to `mutate tally`.

Usual commands once a map names tests:

```bash
mvn -B test -Dtest={tests,}
cargo test {tests}
python3 -m pytest {tests}
node --test {tests}
```

## What a result means

Read no coverage first, then survivors. Neither is a pass.

- `killed`: an assertion failed. A kill is not proof the change is safe.
- `survived`: the suite ran the change and did not notice. That is a gap.
- `no coverage`: nothing executed that line. Leave it.
- `unviable`: the mutant did not build or link, including a Node test file that no longer links. The summary says "did not build".
- `timeout`: the baseline clock ran out.
- `error`: the process failed in a way that is not an assertion. Exit 127 with `command not found` or `: not found` is this.
- `flaky`: a kill that did not repeat. Each kill is rerun twice (unless `confirm: false`); when a rerun passes, the mutant is `flaky`, not killed. A Python suite reruns all the killing tests together in each rerun. It is not a kill and not a gap.

A timeout, an unviable mutant, and an error are not kills and not gaps. A build failure that does not name the mutated file is an `error` (the tree did not build), and when most mutants in a call error, the run refuses with the first error: nothing was scored, which is never a pass. The mutant worktree is the whole git checkout, so a workspace member builds with its workspace; pass the member folder as `package`. It holds your tracked and untracked files, not ignored ones, and lives in Probatio's cache folder (`PROBATIO_CACHE_DIR`), at `<cache>/<8 hex>/<slot>/t`, one per worker, reused by every mutant of a run and removed when the run ends. A reply gives `treePath`, `treePathLength`, and `longestTreePathLength` (the longest file path inside it). On Windows a tree whose longest path would reach 260 characters is refused before it is made, because builds fail there (a Rust link fails with a misleading message); set `PROBATIO_CACHE_DIR` to a short folder such as `C:\pb` in the server's `env` and make the same call. Mutant builds always get their own `CARGO_TARGET_DIR`, kept between runs so a second run builds only what changed, never yours: a `--target-dir` in the suite command is pointed there for mutant runs too (`targetDir`, above, only copies from yours). Before the first mutant the suite runs once in each tree with no mutant: that builds the tree, and a test that fails there stops the run with no score ("fails in the mutant tree"). That usually means a test needs a file git ignores; list it in `.probatio.json` as `"copy": ["path"]` (from the package) and make the same call. For a ledger fix, write a hand-made mutant that keeps the API and restores the old behaviour.

Baseline judgements, and the run stops before any mutant: `green`, `red` ("already failing"), `no-report`, `timed-out`, `missing-tool`. `baseline.json` stores the judgement, `durationMs`, and the template. A baseline that looked for a coverage map also stores `lineMap`: `lines.json` when a report was written, or an empty string when it was not. The file does not store stdout or stderr.

## Commands

MCP, in preference: `mutate_diff` after an edit; `mutate_patch` to check that a test holds a fix, or with `faults` for seeded faults written by hand; `mutate_generate`, `mutate_run`, `mutate_tally` for a whole package; `job_status` and `cancel_job` for a run that answered with a `job_id`; then `schema` and `probatio`.

CLI. Flags for each one live in `schemas/<name>.schema.json`. Ask with `probatio schema mutate.generate` (dots, not spaces). Do not invent a flag the schema does not list.

- `mutate diff`: mutate the lines changed since `--since` (default `HEAD`), score them, and name the survivors. `--package` defaults to the git root of the working directory. Optional `--since`, `--out`, `--src`, `--path` (repeat it), `--suite-command`, `--timeout-ms`, `--max-mutants` (default: all with a line map, else 30), `--serial`, `--line-map`, `--workers`, `--no-confirm`, `--include-tests`, `--continue`, `--estimate`, `--budget-ms`, `--max-minutes`, `--low-priority`, `--first` (repeat it).
- `ready`: one line saying Probatio is ready (always), with the last diff run and the measured baseline; `--json` for JSON.
- `mutate patch`: apply one unified diff in a mutant tree and say whether a test noticed it, or seed a list of faults, each alone, and say which survived. Needs `--patch` (a file, or the text as `--patch=<text>`) or `--faults` (a JSON array of `{file, line, replacement, tests?, expect?}`, as `--faults=<JSON>` or a file that holds one), not both; `--package` defaults to the git root of the working directory. Optional `--tests` (repeat it, one name each), `--reverse` (a diff), `--out` (faults), `--suite-command`, `--timeout-ms`, `--no-confirm`, `--low-priority`.
- `mutate generate`: write `mutants.json`. Does not run the suite. Needs `--out`; `--package` defaults to the git root of the working directory. Optional `--src`, `--max-mutants`, `--include-tests`.
- `mutate run`: baseline, then one chunk. Needs `--patches` and `--out`; `--package` defaults to the git root of the working directory. Optional `--suite-command`, `--line-map`, `--timeout-ms` (default 120000), `--tests`, `--max-selected` (default 30), `--confirm-count`, `--budget-ms`, `--max-minutes`, `--low-priority`.
- `mutate tally`: read `results/*.json`. `deletedTests` is 0. Needs the out dir.
- `mutate sealed`: writes `sealed.json` with the hidden test still hidden and no catch recorded. It does not restore a test. If a sealed run misses, record the miss.
- `ledger build`: records a commit id in `ledger.json`. It does not rewrite the checkout. Needs `--package`, `--out`, `--commit`.
- `ledger check`: a file that is red, or whose JSON status is red, means a fixed bug is back in reach of the suite. Do not re-record it away. Find the test that stopped guarding it, or give the reason in a `Golden-Change:` line.
- `matrix report`: counts from a finished out dir. The kill list is `matrix.json`, not stdout.
- `golden check`, `golden record`, `golden compare`: presence, a note, or a comparison. `golden compare` deletes nothing. A difference needs a `Golden-Change:` line before anyone records again.
- `gap fix`: records the guard and the commit. It does not invent the missing test. Add a test that fails on that mutant and passes on the unmutated code, then rerun.
- `gap revert`: does not delete a file.
- `guard check`: reads a guard file. It does not edit the project.
- `findings add`: writes a note to `findings.json`.
- `status`: reads an out dir. It does not delete a test.
- `seal`: writes a seal. A hidden test stays hidden.
- `queue seed`, `queue claim`, `queue reap`: a list of ids. Reap does not delete a test.
- `check-kill`: reads `results/<id>.json`. A kill is still an assertion failure.
- `verify-change`: with no `--suite-command`, runs nothing and introduces no mutant. With one, runs that command as a baseline.
- `schema`: lists the commands, or confirms one schema file.
- `help`, `--help`, `-h`: a short pointer. `ok` is true.

Before calling a sealed kill a catch, check that the fix commit did not also edit the killing test. If it did, the kill came from the fix, and it is a miss.

Do not publish around the release checks. A release needs a reason in the CHANGELOG. `docs/releasing.md` is the publish path. Do not push a tag or publish from a campaign.

## Choosing groups

The MCP tools come in groups. `core` (`mutate_diff`, `mutate_patch`, `mutate_generate`, `mutate_run`, `mutate_tally`, `job_status`, `cancel_job`) is always on. Choose the rest for the project you are in, by adding one line to a fenced block whose info string is `agent-tools` in the `AGENTS.md` at the directory the server starts in:

- `diagnostics` (`schema`): a command's flags and output fields. Turn it off once you know the flags; each tool's own schema already covers the MCP calls.
- `cli` (`probatio`): every CLI command by argv, for ledger, golden, matrix, queue, check-kill, verify-change, sealed, gap, guard, findings, status, and seal. Turn it off when the work here is mutation campaigns only.

The line, inside that block: `probatio: disable cli, diagnostics`. `probatio: tools <groups>` is an allowlist instead. The server rereads the file on the next request and tells the client the tool list changed. A name it does not know is ignored and named in the `initialize` instructions. `PROBATIO_TOOLS` and `PROBATIO_DISABLE` in the client's `env` win over the file; a bad name there stops the server.

## Rules

- Start from a green suite. If the baseline has any failing test, or it returns no test report, stop. Do not read a kill count from that run.
- Do not delete a test. You may propose a deletion. You must not delete a file from a score.
- Do not treat a kill as proof the change is safe. Golden and contract checks are what say the expected result is still the expected result.
- Refuse an unmapped suite. When there is no line map and more than 30 mutants are pending, stop before the first mutant.
- Do not restore a hidden test.
- Do not patch a project's files or environment to make one repository pass. `.probatio.json` is read for `suiteCommand`, `env`, `testLine`, and `passLine`.
- A golden table that kills what a unit test kills is evidence. `golden compare` deletes nothing, and neither do you without a reason in the commit.

A trustworthy loop, after the green baseline:

- Mutate the changed lines, or a bounded batch, with a line map.
- Keep a test that killed a real mutant.
- For each survivor, add one test that fails on that mutant and passes on the unmutated code. Then rerun. A gap with no new test is still a gap.
- Leave no coverage lines alone. There is no evidence either way.
- Keep golden and contract checks.

Trust a green suite, a line map, and a small or medium diff: the caught, missed, and no coverage counts. Trust a refusal. Do not trust a kill count from a red suite, a kill count that includes compile failures, a child process started with a cleared environment, a large batch with no line map, or a tally used as permission to delete tests.
