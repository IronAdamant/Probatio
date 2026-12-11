# Probatio

Probatio asks one question: if this code were a little bit wrong, would the tests you already have notice?

It makes one small change to the code (a mutant: `>` becomes `>=`, `&&` becomes `||`, `true` becomes `false`), runs the project's own test command, and records whether a test failed. A change no test catches is a gap, reported as `file:line`. It is built for AI agents: every command prints one short JSON object with the next step, and an MCP server exposes the same commands.

It does not write tests, and a caught mutant is not proof the code is right. If the suite is already failing, Probatio stops before the first change.

It finds lines no test checks. It does not find a design that is wrong on lines a test does check, and it does not find a test that passes only on the machine it was written on (a file write that lands late, a coarse clock, a thread that starts late, a missing font): mutation testing changes the code, not the surroundings. Review and runs on other machines find those.

## Install

```bash
npm install -g probatio      # a Node launcher plus the binary for this machine
probatio --version
```

Linux x64, macOS (Apple silicon and Intel), and Windows x64 are published. Elsewhere, build from source: `cargo build --release` writes `target/release/probatio`. It uses only the Rust standard library. At run time it needs `git` and the project's own test tools. On Windows it runs suite commands with Git for Windows' `sh`.

## Connect an MCP client

```json
{
  "mcpServers": {
    "probatio": {
      "command": "npx",
      "args": ["-y", "probatio", "mcp"]
    }
  }
}
```

In Claude Code: `claude mcp add probatio -- npx -y probatio mcp`. The MCP Registry name is `io.github.IronAdamant/probatio` ([server.json](server.json)); the `mcp registry` workflow publishes the listing (automatic on tags once `MCP_REGISTRY_PUBLISH` is set).

## Example

After editing code, an agent makes one call. It mutates only the changed lines and names the ones no test checks. This is a real run on a Rust crate after one line was edited:

```text
mutate_diff {"package": "/work/relatum"}
  -> "1 changed line in 1 file since HEAD: 4 mutants. 0 no coverage, 1 survived, 3 killed, ..."
     survivors: [{"file": "src/grammar.rs", "line": 46, "column": 50, "original": "==", "replacement": "!="}]
```

`package` is the project you edited; it defaults to the git root of the server's working directory, so `mutate_diff {}` scores the checkout the server started in. Line numbers are your working-tree lines at the time of the call. `since` is `HEAD` by default (uncommitted edits). `since: "main"` scores this branch's own changes: it diffs from the merge-base of `main` and HEAD, so lines that only changed on `main` are left out, even after `main` was merged into the branch. A range works too: `main..HEAD` starts at `main` itself, `main...HEAD` at the merge-base. Test code is not mutated: `tests/`, `benches/`, test files (`*_test.go`, `test_*.py`, `*.test.ts`, `FooTest.java`, ...), and Rust `#[cfg(test)]` and `#[test]` items. `testLinesSkipped` counts the changed lines left out, and `includeTests: true` mutates them too. Example programs (`examples/`) are left out the same way (`exampleLinesSkipped`). `paths` limits the call to the changed files under those prefixes or globs (from the package, such as `["src/storage", "src/**/*.py"]`), so a diff that also holds other people's files spends nothing on them; `pathLinesSkipped` counts the changed lines it left out. A mutant that does not build is listed under `unbuildable`, never as a survivor.

On a large package, ask first what a run costs. `estimate: true` scores nothing; it times the suite twice in a mutant tree (or reads the last run's cost) and says how many mutants there are and how long one call and all of them would take. With a line map (one the baseline writes, below, or `lineMap`) one call scores every mutant, each with only the tests that ran its line, and stops starting mutants after 10 minutes. Without one, a call scores 30, spread across the changed files; `serial: true` scores them all, each with the whole suite. `maxMutants` sets the most per call either way. When some have no result, `nextCall` is the same call with `continue: true`, which scores the rest without rerunning the first. `maxMinutes` caps a call's time, and `lowPriority: true` runs the suites and builds below normal priority, so a run can go on beside other work on one machine (the numbers are an illustration):

```text
mutate_diff {"package": "/work/game/crates/engine", "since": "main", "estimate": true}
  -> "... 293 mutants, 293 still to score. One call scores 30 (maxMutants 30): about 22 min. All of them: about 3 h 20 min in 10 calls. One mutant costs about 41s (from one suite run in a mutant tree; no mutant scored yet, ...). Builds: 30 for this call (...). Clock for each suite run: 123 s (...); nextCall carries it."
mutate_diff {"package": "/work/game/crates/engine", "since": "main", "maxMinutes": 20, "lowPriority": true}
mutate_diff {"package": "/work/game/crates/engine", "since": "main", "maxMinutes": 20, "lowPriority": true, "continue": true}
```

To check that a test holds a fix, give the diff. `mutate_patch` applies it in a mutant tree (never in your tree), runs the named tests without it and with it, and says `killed` (a test failed with the diff) or `survived` (none noticed). `reverse: true` with the fix's own diff undoes the fix:

```text
mutate_patch {"package": "/work/game/crates/engine", "patch": "<git diff HEAD~1 HEAD>", "reverse": true, "tests": ["library::lock_is_released"]}
  -> "Killed: library::lock_is_released failed with the diff applied and passed without it."
```

Seeded faults written by hand go in one call: give `faults`, a list of faults, each `{file, line, replacement}` (`line` is 1-based, as the file stands now, uncommitted edits included; `replacement` is that line's new text), and optionally `tests` for that fault and `expect`, text the line must hold now, so a stale line number is refused instead of seeding the wrong line. The named tests run once with no fault (they must pass), then each fault alone in the mutant tree. Survivors come first, each with the sentence a reviewer pastes; a fault that cannot be seeded (file missing, line out of range, `expect` not there) is refused on its own and the rest still run:

```text
mutate_patch {"package": "/work/game/crates/engine", "tests": ["fuel::burn"], "faults": [
  {"file": "src/fuel.rs", "line": 25, "replacement": "    if level <= limit {", "expect": "level < limit"},
  {"file": "src/fuel.rs", "line": 40, "replacement": "    Ok(0)", "tests": ["fuel::refill"]}]}
  -> "1 of 2 seeded faults survived: src/fuel.rs:25. 1 killed."
     faults: [{"id": "fault-1", "file": "src/fuel.rs", "line": 25, "outcome": "survived", "says": "`if level < limit {` became `if level <= limit {` at src/fuel.rs:25 and no test noticed: fuel::burn passes with it."},
              {"id": "fault-2", "outcome": "killed", "killedBy": ["fuel::refill"], ...}], "resultFile": "...", "evidence": "probatio:.probatio/faults/crates/engine/run#survivors"
```

The CLI form is `probatio mutate patch --faults=<JSON array>` (or `--faults <file>` holding one), with `--tests` as for a diff.

A lane reviewer whose server runs in the main checkout passes the lane's worktree as `worktree_root` (CLI `--worktree-root`, on `mutate_diff`, `mutate_patch`, `mutate_run`, `mutate_generate`, and `mutate_tally`): the default package, relative paths, and the diff are the lane's, a `package` outside the worktree is refused, and the baseline runs in the mutant tree, so nothing is written in either checkout but the lane's `.probatio/`. For a cargo suite, `targetDir` (CLI `--target-dir`) names the lane's own target folder: each mutant tree's build folder starts as a copy of it, file times kept and `incremental/` left out, so the first build reuses the lane's work instead of starting cold. The folder is copied from and never written: a mutant built into it would be run by the lane's next `cargo test`. The copy waits while a cargo build holds the folder (not counted against any clock), is refused when the folder holds builds of another checkout of the same repository, is made again only when the lane's build changes, and is a full copy per tree on NTFS; the estimate states its files and bytes. Every scored answer starts with a table a reviewer pastes (the MCP reply's first text block; the JSON follows without it):

```text
mutate_diff {"worktree_root": "/work/lanes/fuel", "since": "main...HEAD", "targetDir": "/work/lanes/fuel/target"}
  -> | file:line | change | outcome |
     |---|---|---|
     | src/fuel.rs:25 | `<` -> `<=` | survived |
     | src/fuel.rs:40 | `x > 0` -> `x >= 0` | killed by fuel::refill |
     Totals: 2 mutants: 1 survived, 1 killed.
  -> {"ok": true, "summary": "...", "baselineIn": "mutant tree", "targetDir": {"copiedFiles": 2410, "copiedBytes": 547000000, "waitedMs": 0, ...}, ...}
```

Without `worktree_root` or `targetDir` the baseline runs in the package, as before, and a cargo suite writes the package's `target/` as `cargo test` would.

A call that runs tests answers once, when the run ends (up to six hours). Claude Code moves a long call to the background and tells the agent when it returns, so the result, or the failure, arrives without being asked for. Every answer has `status` (`completed`, `failed`, `running`, `cancelled`, or `not_found`) and a one-line `summary`; a failed run's summary starts `Failed:` and ends with `Next:` and the step to take. `waitSeconds` gives an early answer with a `job_id`; `job_status` with that id then waits for the end (start it once; do not poll), and `waitSeconds: 0` reads progress:

```text
mutate_diff {"package": "/work/game/crates/audio", "since": "main"}
  -> (when the run ends) {"status": "completed", "summary": "...", "survivors": [...], "evidence": "probatio:.probatio/diff/crates/audio/run#survivors"}
mutate_diff {"package": "/work/game/crates/audio", "since": "main", "waitSeconds": 0}
  -> {"status": "running", "job_id": "job-18a...", "progress": {"phase": "baseline", "total": 12, ...}}
job_status  {"job_id": "job-18a..."}
  -> the mutate_diff result when the run ends
cancel_job  {"job_id": "job-18a..."}
  -> stops the run and every process under it, and removes its mutant tree
```

Each suite run's clock, with no `timeoutMs`, is three times the last measured baseline (never under 120 s), and each answer says which clock it used in `clock`. A wait on another cargo's build lock does not count against it. Mutants go most suspicious first: `first` (files or `file:line`), then each changed Rust function with its body replaced by a default (when no test fails, "these tests cannot fail"), then lines in functions no test names. Each survivor has `says`, a sentence a reviewer can paste: "`<` became `<=` at src/fuel.rs:25 and no test noticed: the boundary value itself is not tested." Examples (`examples/`) are left out like test code. `cargo test {module}` in the suite command runs only the mutated module's tests per mutant.

`job_status` also answers after the job ended, and from a new server after a restart (each job has a record in the cache folder). Output goes to `.probatio/` at the project root (the top of the git checkout), never inside a workspace member, and that folder ignores itself, so it is not committed by accident. `PROBATIO_DIR` moves it.

For a whole package, three calls. The package is never edited: each mutant is applied in a git worktree, or a temp copy when the package is not a git checkout.

```text
mutate_generate {"package": "/work/app", "out": "/work/app/.probatio/generate"}
  -> "6 mutants in 1 files."
mutate_run      {"package": "/work/app", "patches": "/work/app/.probatio/generate", "out": "/work/app/.probatio/run"}
  -> "0 no coverage, 4 survived, 2 killed, 0 flaky, 0 timed out, 0 errored, of 6 finished."
mutate_tally    {"out": "/work/app/.probatio/run"}
  -> "First gap is me96bde61bf73 at src/calc.js:2. ... Add one test that fails on that mutant and passes on the code."
```

The same commands from a shell:

```bash
probatio mutate diff --package .            # changed lines since HEAD
probatio mutate generate --package . --out .probatio/generate
probatio mutate run --package . --patches .probatio/generate --out .probatio/run
probatio mutate tally --out .probatio/run
```

Each reply has `ok`, `summary`, `next`, and `nextCall` (the argv to run next, or null). `ok: false` is a stop: show `summary` and `next`.

## How it works

1. **Generate** walks `src/` (or `src` you name) and writes `mutants.json`: text operators on conditions, comparisons, and booleans, never inside strings or comments, and not in test code unless `includeTests`. It runs no tests.
2. **Run** finds the test command (your `suiteCommand`, then `.probatio.json`, then a marker such as `Cargo.toml`, `package.json`, `go.mod`, `pom.xml`, or `pytest.ini`) and runs it once on the unchanged code. A red baseline, a missing tool, or a suite that ran no tests stops here, with the last lines it printed. Then each mutant is applied in a worktree and the suite runs again.
   The mutant tree is a git worktree of the whole checkout (a workspace member builds with its workspace), made once per run in Probatio's cache folder (`PROBATIO_CACHE_DIR`, else `%LOCALAPPDATA%\probatio`, `~/Library/Caches/probatio`, or `~/.cache/probatio`), at `<cache>/<8 hex>/<slot>/t` with its build folder at `.../b`. The reply gives the tree's path and the length of the longest path in it; on Windows a tree whose longest path would reach 260 characters is refused, naming `PROBATIO_CACHE_DIR`, because builds fail there. It holds your tracked and untracked files with their mtimes, not ignored ones. After each mutant, the files it or the suite changed are restored (a mutated file from the snapshot the run took when it started, so an edit while it runs changes nothing) and what the suite added is removed. Each tree has a Cargo target directory that is kept between runs, so mutants after the first, and later runs, build only what changed; a file a mutant edited is always rebuilt from its clean text. Your own target directory is never built into, even when `CARGO_TARGET_DIR` or `--target-dir` names it; `targetDir` only copies from it. Before the first mutant the suite runs once in each tree with no mutant, which builds it, and a test that fails there stops the run (a test that needs a file git ignores can get it with `"copy": ["path"]` in `.probatio.json`). The tree is removed when the run ends, is cancelled, or, after a crash, on the next start, which also sweeps trees and target folders older versions left in the temp folder.
3. Each mutant is **killed** (a test failed), **survived** (a gap), **no coverage** (no test ran that line), **unviable** (did not build), **timeout**, **error**, or **flaky** (a kill that did not repeat). Kills are confirmed by rerunning the killing test twice unless you pass `confirm: false`.
4. **Tally** lists the tests that killed something and the gaps with `file:line`. A survivor recorded as equivalent (`findings add --status equivalent`) is labelled in `mutate_diff` and `mutate_tally` replies, so it is not read again on every run. It works while a run is still going, so a second agent can read progress. It never deletes a test.

More than 30 mutants with no line map stop before the first mutant: pass `serial: true`, or a line map that names tests per line. A `python3 -m unittest discover` baseline writes that map with the standard library (`sys.monitoring` on Python 3.12 and later, else `sys.settrace`). Pytest (`coverage.py`), Go, Node, Java (JaCoCo), and Rust (`cargo llvm-cov`) baselines write it when the tool is installed. A run that is interrupted resumes with the same call. [docs/reference.md](docs/reference.md) has the detail, and [AGENTS.md](AGENTS.md) is the contract an agent follows.

## Tool groups

| Group | Tools | Overlaps with |
| --- | --- | --- |
| `core` (always on) | `mutate_diff`, `mutate_patch`, `mutate_generate`, `mutate_run`, `mutate_tally`, `job_status`, `cancel_job` | none |
| `diagnostics` | `schema` | none |
| `cli` | `probatio` (any CLI command by argv: ledger, golden, matrix, queue, check-kill, verify-change, ...) | none |

No group overlaps another tool in the suite, so the shared names (`locks`, `notes`, `tasks`, `messages`, `history`) are not used. `tools/list` is 11398 bytes with every group on, 10705 with `cli` off, 11069 with `diagnostics` off, and 10376 with only `core` (0.10.0: 10787 with every group on; `mutate_patch`'s `faults` is the difference).

An operator sets `PROBATIO_TOOLS` (an allowlist; `core` is always added) or `PROBATIO_DISABLE` in the client's `env` block. Names are groups or tool names, commas or spaces, any case. An unknown name, or `core`, stops the server with one line on stderr and exit code 2.

```json
{ "mcpServers": { "probatio": { "command": "npx", "args": ["-y", "probatio", "mcp"], "env": { "PROBATIO_DISABLE": "cli" } } } }
```

### Choosing groups

An agent chooses the groups for a project with an `agent-tools` block in the `AGENTS.md` at the directory the server starts in. The server rereads the file when it changes and sends `notifications/tools/list_changed`, so no restart is needed. An env var wins over the file for the same key. A bad line in the file is ignored and named in the `initialize` instructions.

- Keep `core`. It is the campaign.
- Turn off `cli` when the agent only runs campaigns: no ledger, golden, matrix, queue, or check-kill work.
- Turn off `diagnostics` once the agent knows the flags; the tools' own schemas are enough for the MCP calls.

The line to add, in a fenced block whose info string is `agent-tools`:

```text
probatio: disable cli, diagnostics
```

## Benchmarks

Five runs of each command on one machine, median milliseconds with the min and max in parentheses. Rust is `target/release/probatio`. The machine was Linux 6.12, x86_64, 4 cores, Intel Xeon, 16 GB. Peak RSS is in [scripts/benchmark_results.md](scripts/benchmark_results.md). `cargo test` holds a fixed speed floor (`tests/no_legacy.rs`) far above these medians, so only a large slowdown fails it.

`--no-confirm` is on for the run rows so the clock is the suite, not the confirmation rerun. Every scored run killed the same mutants each time: JS and Python samples 2 killed and 4 survived, itsdangerous 7 killed and 3 survived. itsdangerous is Pallets itsdangerous at the depth-1 checkout used here: 10 mutants in 8 files, so `--max-mutants 20` did not drop any.

| Command | Rust |
| --- | --- |
| startup, `schema` | 11 (11–11) |
| generate, JS sample, 6 mutants | 11 (11–11) |
| generate, Python sample, 6 mutants | 11 (11–11) |
| run, JS sample, 2 killed / 4 survived | 743 (722–762) |
| run, Python sample, 2 killed / 4 survived | 1130 (1090–1171) |
| run, Python sample, `--workers 4`, same 2 killed | 491 (471–495) |
| generate, itsdangerous `src`, 10 mutants | 21 (21–21) |
| run, itsdangerous, 7 killed / 3 survived | 7003 (6995–7049) |

## More

- [AGENTS.md](AGENTS.md): the agent contract, including suite discovery, line maps, and every CLI command.
- [docs/reference.md](docs/reference.md): what each command prints, discovery, results, stops, and line maps.
- [MIGRATION.md](MIGRATION.md): differences from the TypeScript program (npm 0.3.0, frozen and unsupported).
- [CHANGELOG.md](CHANGELOG.md) and [docs/releasing.md](docs/releasing.md).

MIT licensed.
