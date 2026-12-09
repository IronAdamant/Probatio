# Probatio reference

The detail behind [README.md](../README.md). The agent contract is [AGENTS.md](../AGENTS.md), and each command's flags and output fields are in [schemas/](../schemas/) or `probatio schema <command>`.

## What a command prints

Every command prints one JSON object and exits 0 only when `ok` is true. The object has `schemaVersion`, `ok`, `command`, `summary`, `next`, and `nextCall`. `schemaVersion` is 2. Read `summary` and `next`. Run `nextCall` as printed. It continues in the out directory it names.

Kill lists and the full list of mutants that were not started are files under the out directory. They are not required on stdout. A home directory that appears in `summary` or `next` is written as `~`. The argv inside `nextCall`, and the `suiteCommand` template, keep their real paths, because both are run as written.

```bash
probatio mutate generate --package . --out .probatio/generate
probatio mutate run --package . --patches .probatio/generate --out .probatio/runs --suite-command 'cargo test'
probatio mutate tally --out .probatio/runs
```

## Only the changed lines: mutate diff

`--package` on `mutate diff`, `mutate patch`, `mutate generate`, and `mutate run` (MCP `package`) defaults to the git root of the working directory. Outside a git checkout the command stops and says to pass it.

`mutate diff --package P` runs `git diff -U0 --relative <base>` in the package and adds every line of an untracked source file. The base comes from `--since`: `HEAD` (the default, so staged and unstaged edits); one ref, read from its merge-base with HEAD (`git merge-base <ref> HEAD`), so a branch scores only its own changes; `A..B`, from `A`; or `A...B`, from the merge-base of `A` and `B`. `B` must be HEAD, and the summary names the base. `--path` (repeatable; MCP `paths`) keeps only the changed files under those prefixes or globs, from the package (`*` and `?` stop at `/`, `**` does not), and `pathLinesSkipped` counts the changed lines it left out. Test code is dropped from those lines unless `--include-tests` (see `mutate generate`), and `testLinesSkipped` counts it. It mutates only the lines left, writes them to `<out>/generate`, and runs them like `mutate run` into `<out>/run`, where `<out>` defaults to `<project root>/.probatio/diff/<package path>` (or `PROBATIO_DIR`) and is cleared each call unless `--continue` (below). Line numbers are working-tree lines at call time. The envelope adds `changedLines`, `testLinesSkipped`, `pathLinesSkipped`, `lineMapUsed`, `mutantCount`, `mutantsTotal`, `scoredThisCall`, `notRun` (mutants with no result yet), up to ten `survivors`, each with `file`, `line`, `column`, `original`, `replacement`, `id`, and `equivalent` when a `findings add --status equivalent` record matches it, and up to ten `unbuildable` mutants with `file`, `line`, `original`, and `replacement`, which are not survivors. `survivorsLeftOut` and `unbuildableLeftOut` count the rows past ten, and `fullList` names `<out>/survivors.json`, which has them all. `nextCall` is null when every mutant has a result: the next step is a test, then the same call.

With no `--max-mutants`, a call that has a line map (`--line-map`, or the one a unittest or pytest-with-`coverage.py` baseline writes) scores every mutant, each with the tests the map gives its line, and starts none after 10 minutes unless `--budget-ms` or `--max-minutes` is given. With no line map it scores 30, or every mutant with `--serial` (MCP `serial`), each with the whole suite; `--serial` does not pass a slip, so the baseline still writes its map. `--max-mutants` caps every call. Mutants are spread across the changed files (round-robin by file, one per changed line first), and when some have no result `nextCall` is the same call with `--continue`, which keeps the results of the last call when it scored the same mutants (same changed lines, same text) and scores the rest. `--budget-ms` or `--max-minutes` stops starting mutants once that much time has passed since the call began, the baseline included; one is always scored. `--estimate` scores nothing and returns the count and `estimate` (`thisCallMs`, `allMs`, `perMutantMs`, and the `basis`: the last call's `<out>/cost.json` for the same suite command, else two timed suite runs in a mutant tree). `--low-priority` runs the suites and builds below normal priority.

## One diff: mutate patch

`mutate patch --package P --patch <file or --patch=<text>>` applies one unified diff in a mutant tree with `git apply` (paths from the checkout top or from the package; `--reverse` applies it in reverse) and runs the suite there without it, where it must pass, and with it. `--tests NAME` (repeated) names the tests: they go at `{tests}` or `{tests,}`, after `--` for `cargo test`, or at the end for pytest. `outcome` is `killed`, `survived`, `flaky`, or (with `ok` false) `unviable`, `timeout`, or `error`; `killedBy`, `files`, and `durationMs` come with it. Your tree is never written.

`mutate patch --package P --faults=<JSON array>` (or `--faults <file>`) takes a list of seeded faults instead of a diff: each `{file, line, replacement, tests?, expect?}`, `line` 1-based as the file stands now. The tests named by every fault run once with no fault and must pass; then each fault runs alone, and the reply has one row per fault, survivors first, each survivor with `says`. A fault that cannot be seeded (file missing, line out of range, `expect` not on the line) is `refused` on its own. Rows go to `<out>/survivors.json` (`resultFile`), results to `<out>/run/results/`, and `evidence` is `probatio:<out>/run#survivors`; `--out` defaults to `<project root>/.probatio/faults/<package path>`. Exactly one of `--patch` or `--faults` is required.

## Generate, then run, then tally

`mutate generate` walks the package and writes `mutants.json`. It does not run the suite. A mutant is a text replacement in a condition, a comparison, or a boolean. Strings and comments are left alone. The id comes from the file, the offset, the operator, and the replacement. The walk skips directories named `target`, `node_modules`, and `dist`, and anything whose name starts with `.`. Test code is skipped unless `--include-tests`: files under `tests/`, `test/`, `benches/`, `__tests__/`, or `__mocks__/`, test file names (`*_test.go`, `test_*.py`, `*_test.py`, `conftest.py`, `*.test.*`, `*.spec.*`, `FooTest.java`, `FooTests.cs`, Rust `tests.rs` and `*_test.rs`), and Rust items under `#[cfg(test)]`, `#[cfg(all(test, ...))]`, `#[test]`, `#[bench]`, or another attribute whose last segment is `test` (`#[tokio::test]`), from the attribute to the closing brace. `testLinesSkipped` counts the lines left out.

`mutate run` needs `--patches` and `--out`; `--package` defaults as above. It runs the suite once on the unchanged code. That is the baseline. Then it scores mutants that do not already have a result file.

`mutate tally` reads `results/*.json`. It is safe while a run is still going: it counts the mutants that have a result against the run's patches, from `run.json`, which `mutate run` writes before its first mutant. A gap names its `file:line`. `deletedTests` is 0. `noKillsYet` lists names that saw no kill in this batch. It is not a list of tests to delete. Tally does not delete a file.

## Where the suite command comes from

The first match wins:

1. `--suite-command`
2. A non-empty `suiteCommand` string in `.probatio.json`
3. A marker file at the package root

`env` is an object of strings and is passed to the suite. `testLine` and `passLine` are regular expressions: a shell suite names a test from each `testLine` match, and a non-zero exit blames the last of those lines unless `passLine` was printed. Any other key is ignored. If the file is not valid JSON, or a pattern does not compile, the run stops and discovery is not used. The same is true of a `package.json` that is not valid JSON.

Discovery does not launch the tool. It only names the command, from the package root:

| Marker | Command |
| --- | --- |
| `go.mod` | `go test ./...` |
| `Cargo.toml` | `cargo test` |
| `pom.xml` | `mvn -B test` |
| `package.json` with a non-empty `scripts.test` string | that string, as written |
| any other `package.json` | `node --test` |
| `pytest.ini` or `pyproject.toml` | `python3 -m pytest` |
| `Package.swift` | `swift test` |
| a root `.sln`, `.csproj`, or `.fsproj` | `dotnet test` |
| `Makefile`, `makefile`, or `GNUmakefile` | `make test` |
| `.mocharc.json`, `.mocharc.js`, `.mocharc.cjs`, `.mocharc.yml`, or `.mocharc.yaml` | `mocha` |
| `CMakeLists.txt` | `ctest --output-on-failure` |
| `test_*.py` in the package root, or in a direct child directory named `tests` | `python3 -m unittest discover` |
| a root `.cob`, `.cbl`, or `.cobol` | `cobc -xj` |
| a root `.c`, `.cc`, `.cpp`, `.h`, or `.hpp` | `make test` |
| a root `.s`, `.S`, or `.asm` | `make test` |

`Cargo.toml` is checked before `package.json`, so a package with both uses `cargo test`. If none of these markers is present, the run stops and asks for `--suite-command`.

`pytest`, a path whose last component is `pytest` (including `.venv/bin/pytest`), and `python` or `python3` followed by `-m pytest` are run by a reporter shipped in the binary. Arguments after that program are passed through. `{tests}` and `{tests,}` stay tokens. The same Python programs followed by `-m unittest discover`, with an optional `-s` directory, use the unittest reporter. That run loads `test_*.py` by file path from the package root, from `tests/`, and from `test/`, including a folder with no `__init__.py`. `-s` limits the walk to the directory given. The reporter prints one JSON line, and that line decides the score. A test that ran and failed is a kill, including a failure whose exception is `ValueError`. A mutant that fails to load (`SyntaxError`, `IndentationError`, `ImportError`, or `ModuleNotFoundError`) is "did not build". On a pytest baseline, if `coverage.py` imports, Probatio writes `<out>/lines.json` and uses it as the line map. Names from that map are arguments to the reporter, and the command does not need a `{tests}` token. If `coverage.py` does not import, the map is not written, and more than 30 mutants still stop before the first mutant. On a unittest baseline the reporter writes that map itself with the standard library: `sys.monitoring` on Python 3.12 and later (each line is reported once per test, so the cost is small; about 10% on a 9 s suite), else `sys.settrace` (several times slower). A file under the package that is not a test file maps each line to the tests that ran it; a line that ran outside any one test (a module body, `setUpClass`) maps to an empty list, so a mutant there runs the whole suite. If tracing fails, the map is not written and the run goes on as before. A mutant runs every name a baseline map gives its line; `--max-selected` caps names you pass. A `--line-map` you pass is kept. `make test` stays on the process exit. It is also the command for C, COBOL, and assembly. When a mutant is scored from the process exit, a crash whose text contains `error:` can be filed as did not build.

`{tests}` puts each selected name in single quotes. `{tests,}` joins the names with commas. A name may contain ASCII letters, digits, and `_` `-` `.` `/` `:`. Anything else is refused, and so is an empty name. The `suiteCommand` field on the envelope is the template, before the names are filled in. `baseline.json` stores that same template. A result written after the suite started stores the rendered line in `command`. A no-coverage result that never started the suite has no `command` field.

When the package has `node_modules/.bin`, that directory is placed on the suite process `PATH`. The worktree or copy gets `node_modules` as a symlink to the package's (a junction on Windows when symlinks need Developer Mode), and the link is removed before the tree is deleted. That includes a mutant run from a git worktree or a copy. The worktree holds the checkout's tracked files and the untracked files git does not ignore, never `.probatio`; the copy skips `.git`, `target`, `node_modules`, `dist`, and `.probatio`. Both get a symlink to the package `node_modules` when they do not already have one. The command string itself is not rewritten. A shell exit 127 whose text says `command not found` or `: not found` means the tool is missing on the baseline, and it is an error on a mutant. The first is bash. The second is dash, which is `/bin/sh` on Ubuntu. The binary does not download a toolchain.

## What a result means

- **killed**: a test the suite already had failed an assertion.
- **survived**: a test ran the change and the suite did not notice. That is a gap.
- **no coverage**: nothing executed that line. Leave it. There is no evidence either way.
- **unviable**: the mutant failed to compile or link. The summary text says "did not build". A Node test file that no longer links counts here.
- **timeout**: the suite clock ran out. The clock is the baseline's clock.
- **error**: the suite process failed in some other way. Exit 127 with `command not found` or `: not found` is this.

A killed mutant is an assertion failure. Golden checks and contract checks are what say the expected result is still the expected result.

A red baseline, a baseline with no test report, a baseline timeout, or a missing tool stops before the first mutant. That envelope has no kill count.

## When a run stops

The suite runs in its own process group. When the deadline hits, the binary kills that group, including a grandchild that ignores `SIGTERM`. On Windows the suite runs under Git for Windows' `sh`, found from `git.exe` when `sh` is not on `PATH`, and the deadline uses `taskkill /T`. The default deadline is 120000 milliseconds. A Maven suite needs 600000 or more.

Two limits both use the number 30. They are different limits.

**Mutants in one call.** With no line map, more than 30 mutants waiting stops the run before the first mutant. A baseline under five seconds does not waive that stop. The ids go to `not-started.txt`. With a line map, one call scores every mutant that has no result yet. `--max-mutants`, `--budget-ms`, or `--max-minutes` can stop that call earlier, and `nextCall` continues in the same out directory. `--confirm-count` scores every mutant still waiting only when the number you pass equals that waiting count. The resume argv leaves `--confirm-count` off.

**Names recorded for one mutant.** One mutant records at most 30 test names unless `--max-selected` raises the cap. Names from the map a Python baseline wrote are not capped: the reporter runs all of them. The result says when the cap applied (`selectionCapped`, `selectedCount`). A line map that chooses tests still feeds every one of its names into the baseline command. The cap applies per mutant, after that.

`--workers` defaults to 1. A higher value runs that many git worktrees at once, or that many copies when the package is not a git checkout. Each worker has a slot in Probatio's cache folder (`PROBATIO_CACHE_DIR`, else `%LOCALAPPDATA%\probatio`, `~/Library/Caches/probatio`, or `~/.cache/probatio`), keyed by the checkout and locked with an OS file lock while a run holds it. The slot's tree is made once per run with your files' mtimes and used by every mutant: after each one, the files that changed are copied back and the files the suite added are removed. The slot's `target/` is the `CARGO_TARGET_DIR` of every mutant suite and is kept, so each Cargo mutant after the first, and the next run, is an incremental build; a file a mutant edited gets a new mtime in every later tree, so a mutated build is never reused. It replaces any `CARGO_TARGET_DIR` from your environment or `.probatio.json`, and the value of a `--target-dir` in the suite command: a mutant must never build into your tree's target directory, where cargo could later run a stale, mutated binary for your own code. The baseline runs in your package with your settings. The tree is removed when the run ends or is cancelled; a crashed run's tree, and 0.7's temp worktrees and target folders older than an hour, are removed by the next start.

The worktree is the whole git checkout that holds the package, and the suite runs in the package's own folder inside it. A Cargo workspace member (or a Maven module) therefore builds with its workspace, and `cargo test` in a member folder tests that member. `--repo` names a different checkout root.

A mutant whose build fails without naming the mutated file is an `error`, not `unviable`: the tree did not build, the mutant did not break it. When most mutants in one call error, the run refuses: "N of M mutants errored before any test ran. This run is not a score." `next` carries the first error, the error results are removed, and the same call scores them once the cause is fixed. A result that errored or did not build stores the last lines it printed as `output`.

The package itself is never edited. A mutant is applied in the worktree or copy, so stopping a run, even by killing the process, cannot leave a mutant in your source. The next run on the same out directory removes a leftover worktree. The MCP server stops a running call, and everything under it, when the client cancels it or closes stdin.

A green `baseline.json` is kept when its command template matches the new call. A different template runs the baseline again. A mutant that already has `results/<id>.json` is not run again. The checkout you started in is left as it was.

## Naming tests with a line map

A line map whose top-level value is a `files` object names the tests for a covered line:

```json
{
  "files": {
    "src/A.java": [
      {"start": 3, "end": 5, "tests": ["FooTest", "BarTest"]}
    ]
  }
}
```

`start` and `end` are inclusive, counting from line 1 of the unmutated file.

`{"lines":[1]}` is a permission slip. So is any other non-empty file that is not a `files` object, including a file that is not JSON. A permission slip allows a large batch. It does not choose tests. On the MCP tool, `serial: true` writes that slip at `<out>/lines.json` when you did not pass a map.

An empty `{"files":{}}` does choose tests, and it names none of them. Every mutant in that run is no coverage, and the suite is not started for them.

A line the map lists with an empty `tests` array was executed, and the report named no test. The whole suite runs for that mutant. A line the map does not list is no coverage: duration 0, the suite does not start, and the result has no `command` field.

When the map names at least one mutant, the suite command needs `{tests}` or `{tests,}`. Without a token, the run refuses after the green baseline and before it writes a result. These are the usual shapes:

```bash
mvn -B test -Dtest={tests,}
cargo test {tests}
python3 -m pytest {tests}
node --test {tests}
```

A line map written by the baseline to `<out>/lines.json` is the exception. A pytest map passes those names to the reporter, with no token in the command. A map from Go, Node, Java, or Rust runs the suite command as written when that command has no token, and records the names on the result. A line map you passed still needs the token when it names tests.

After a green baseline, and only when you did not pass `--line-map`, Probatio tries to write that file for these commands. It does not download a tool. If the report is missing, `baseline.json` records `lineMap` as an empty string, the large-batch stop still applies, and `next` names the tool. A failure of that second step leaves the baseline green.

- `go test ./...` runs `go test -coverprofile=<out>/coverage-raw.out ./...`. A span with count 0 is not a hit. A span with count above 0 and no `# test` name runs the whole suite. A profile that already has `# test Name` keeps that name.
- `node --test` runs `node --test --experimental-test-coverage`, with the report under the out directory. If Node rejects the flag, the baseline stays green and the map stays empty.
- `mvn -B test`, or that command with a `{tests}` token: if `pom.xml` contains `jacoco` and `target/site/jacoco/jacoco.xml` exists, a line with `ci` above 0 is a hit. Otherwise the suite did not write a coverage report. The binary does not add a plugin and does not fetch an agent.
- `cargo test`: if `cargo llvm-cov` is on `PATH`, its report is read. If it is not, `next` says so, and the green baseline stands.
- pytest, including a venv path: the `coverage.py` map above. That map still names tests.
- `python3 -m unittest discover` (with an optional `-s` directory): the reporter's own trace, above. No coverage tool is needed.

A map this binary writes does not stamp one list of test classes onto every line.

A command that already contains a token, and that has no names, and whose map does not choose tests, refuses before the baseline.

## The other commands

Each of these does the work its name says, and the envelope is `ok: false` when that work did not succeed. `schema` with no argument lists the commands and, with a name, returns that command's JSON Schema from inside the binary, so it works outside this checkout. `check-kill` reapplies the mutant and reruns it. `mutate sealed` runs with the hidden test removed, checks the label file for `bug_id`, `issue_id`, and `expected_fail`, and does not restore the hidden test. `verify-change` mutates the lines a commit changed. `golden record` logs plain calls from the tests you name. `golden compare` asks whether that table kills what those tests kill, and it deletes nothing. `ledger build` reverts fix commits into forward patches and defaults `--commit` to HEAD. `ledger check` runs those patches again. A red ledger is not re-recorded away. `gap fix` records the guard. It does not invent the missing test. `status` writes `PROBATIO.md`.

`git`, Maven, Go, Cargo, Node, and Python stay outside this binary.
