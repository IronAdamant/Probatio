# Changelog

The Rust binary is the program. `README.md` and `AGENTS.md` are the contract. Entries from 0.3.0 down describe the TypeScript program.

Versions on npm, newest first. `0.4.0` was the crate version in git and was not published. `0.1.1` was committed and was not published. Git tags were not created for the TypeScript versions. A `v*` tag publishes the version named in that commit.

The version in git moved `0.1.0` at `922a301`, back to `0.0.5` at `c786540`, then `0.1.0` again at `4e0bd47`. npm never published the in-between `0.1.0` at `922a301`.

## Unreleased (2026-12-28)

### Fixed & Updated
- **`--since` Flag-Injection Guard, Read-Only `.git` Fallback & `Velum v0.3.7` (`b17fb69`):** Blocked `--since` flag injection across `src/args.rs`, `src/diffscope.rs`, and `src/mcp.rs`; added a read-only `.git` fallback in `src/slots.rs` (covered by `tests/flag_injection_and_readonly_git.rs`) so `probatio_mutate_diff` succeeds inside `legatus wrap` sessions without `--allow-git-write`; and synced embedded 9-file `src/velum/` (`root.rs`) to **`Velum v0.3.7`** (`stamp=083e17c3...`, **337/337** tests).
- **Cross-OS CI & Hardened `Velum` Root Guard (`802b13d`, `a71b716`, `6626e85`):** Cleared Unix `clippy::needless_bool` in `safe_io::is_symlink_or_reparse`, aligned `seed_faults` smoke & Unix scratch-baseline tests, and synced hardened `Velum v0.3.6` root guard.

## Unreleased (2026-12-26)

### Added
- **Chisel Impact Chaining & Shared Suite Conventions (`src/chisel_chain_guard.rs`, `src/runner_cmd_specs.rs`, `src/conventions.rs`):** Added `--chisel-impact-json` guarded runner chaining with per-runner flag allowlists, 5-state `health` in `ready --json`, per-call `project_root` refusal of `$HOME`/system/drive-relative roots, and compact-by-default MCP output.
- **Embedded `Velum v0.3.6` subset (`src/velum/`, 9 files, `stamp=dee839c5...`):** Synced verbatim `git_union.rs`, `git_config.rs`, and sibling modules verified via `velum embed-check src/velum`.

### Security & Hardening (QA Passes #1/#2, Combined Suites #1/#2, Meta-Reviews #1/#2)
- **Strict Runner Command Guard (`src/chisel_chain_guard.rs`, `src/runner_cmd_specs.rs`):** Requires bare ASCII runner names, requires `node --test` as first arg (blocking `node <script.js> --test`), enforces case-sensitive per-runner flag allowlists (blocking `mvn -t` toolchains, `pytest -K`, `go -ldflags`/`-gcflags`, `dotnet -p:`/`/p:`, `gradle -b`/`-p`, `npm --script-shell`, etc.), universally rejects `@...` response files (`dotnet test @evil.rsp`), rejects non-ASCII/homoglyph dashes (`U+FF0D`), and allowlists only safe `mvn`/`gradle` test goals/tasks.
- **MCP Framing & Windows CRLF (`src/mcp_guard.rs`, `src/mcp.rs`, `src/git_autocrlf.rs`, `src/git_util.rs`):** Aligned MCP max line cap to `4 MiB` retaining an `8 KiB` prefix to echo top-level primitive `"id"` on `-32600`, rejected non-primitive `id` with `-32600` + `"id": null`, and added pure-Rust local-first Windows `core.autocrlf` with trusted OS `git` & case-insensitive `GIT_*` scrubbing (`331` tests).

## 0.14.0 (2026-12-18)

From field reports and code review: lane reviewers now have a dedicated `seed_faults` tool that runs seeded faults on a scratch copy without editing the lane's tree, `ready --json` advertises reviewer tools and annotations so hosts expose them, baselines with skipped or ignored tests are mutated with skips reported instead of refused, polyglot `body-to-default` and MC/DC avoid false positives, and working-tree provenance writes nothing to `.git/objects`. `schemaVersion` stays 2.

Added:

- `seed_faults` MCP tool (group `core`): reviewer-facing entry point for `mutate patch --faults`, seeding each fault alone on a scratch copy of a lane's worktree (auto-detecting the lane when given absolute file paths in one other worktree, scoping plain `cargo test` to the fault's workspace member), with per-fault `timeoutMs` and overall `maxMinutes` limits (`--max-minutes`), and a summary/table naming each caught fault and the test that caught it.
- `ready --json` `reviewer_tools` array (`tool`, `writes`, `needs` for `seed_faults`, `mutate_diff`, `mutate_patch`, `cancel_job`) and `annotations` (`readOnlyHint` on all tools, `destructiveHint: false` on non-read-only tools).
- `--strict-skips` / MCP `strict_skips` opt-in on `mutate diff`, `mutate run`, `mutate patch`, and `seed_faults`, plus top-level `skipped`, `skipped_tests` (up to 10 names in output order), and `skipped_more` fields when a passing baseline skips or ignores tests.
- `<out>/receipt.json` (`git_commit`, `git_tree`, `complete`, `baseline_passed`, `killed`, `survived`, `skipped`, `timestamp`) written alongside `run.json` / `survivors.json` for `mutate run`, `mutate diff`, and `seed_faults`.

Changed:

- Baselines that pass with skipped or ignored tests (at least one test executed) now proceed to mutation by default and report `skipped` / `skipped_tests` / `skipped_more` rather than refusing; passing `--strict-skips` (`strict_skips: true`) restores strict skip refusal. Zero-test baselines (`0 passed, 0 failed`) still refuse across `mutate diff`, `mutate run`, `seed_faults`, and `mutate patch`.
- SHA-256 hashing (`src/hash.rs`) now delegates to the verbatim embedded Velum core module `src/velum/crypto.rs`, verified by `tests/velum_copy.rs` and `velum embed-check src/velum`.

Fixed:

- TypeScript whole-function `body-to-default` (`src/body_defaults.rs`): skips object return-type literals (`: { name: string }`, unions/intersections, and function return types) so the function body is mutated instead of the type annotation, eliminating false `"These tests cannot fail"` findings under type-stripping runners.
- Java and C# whole-function `body-to-default` (`src/body_defaults.rs`): validates return types and `throws`/`where` signature tails and skips over matched method bodies so control-flow calls such as `if (a > limit()) { ... }` are never misread as method declarations.
- Working-tree provenance (`src/git_util.rs`): runs `git add -A` and `git write-tree` against a temporary `GIT_OBJECT_DIRECTORY` with the repository's real objects passed read-only via `GIT_ALTERNATE_OBJECT_DIRECTORIES`, writing nothing into the user's `.git/objects`.
- MC/DC and boolean operator splitting (`src/mcdc.rs`, `src/operators.rs`): stops right-hand clauses before Rust match-arm fat arrows (`=>`) and skips C++ rvalue/forwarding references (`T&&`, `auto&&`, `const T&&`, move constructors, lambdas, range-for loops, ref-qualified methods).
- Windows restricted-token / sandbox suite execution (`src/process.rs`, `src/decide.rs`, `src/runner.rs`): probes Git `sh.exe` once (`sh -c true`) before using it, falling back to direct argv / `cmd /D /S /C` with Windows-safe quoting (never POSIX `'...'` around test filter names) when `sh.exe` cannot initialize, and classifies Windows loader crashes (`0xC0000142` etc.) as `Verdict::Error` rather than test failures.

## 0.13.0 (2026-12-14)

Section 2 evolution: baseline denominator honesty across runners, commit/tree provenance in `run.json`, uniform 5-state `tool_ledger`, universal `--no-optional-locks` on git subprocesses, structured 3-way survivor triage, polyglot `body-to-default`, MC/DC sub-clause isolation operators, and optional pre-mutation diff suppression guard. `schemaVersion` stays 2.

Added:

- Multi-runner baseline zero-test and skip honesty (`decide::judge_baseline`): fails closed on 0 executed tests or unexpected skips/ignores across Cargo/libtest (`running 0 tests`, `ignored`), Go (`[no test files]`, `testing: warning: no tests to run`, `--- SKIP:`), pytest (`no tests ran`, `collected 0 items`, `skipped`), Jest/Vitest (`No tests found`, `0 total`, `skipped`), and TAP.
- `run/run.json` commit/tree provenance (`git_commit`, `git_tree`, `timestamp`): computed via private temporary `GIT_INDEX_FILE` + `--no-optional-locks` so uncommitted worktrees record their exact tested tree without modifying `.git/index`.
- Uniform 5-state `tool_ledger` (`PASS | FAIL | NOT_INSTALLED | UNSUPPORTED_ENV | NOT_RUN`) in `run/run.json` and `mutate_run`/`mutate_diff` envelopes covering baseline runners and coverage collectors (`cargo-llvm-cov`, `coverage.py`, `unittest-trace`, `jacoco`, `node:test`, `go-cover`).
- Universal `--no-optional-locks` + `GIT_OPTIONAL_LOCKS=0` across all production `git` spawns (`git_util::git_cmd`).
- Structured 3-way survivor triage on `findings add` (`missing_test` | `redundant_code` | `proven_equivalent`) requiring a substantive `--invariant` / `--domain-proof` rationale whenever marking equivalence, while retaining backwards compatibility for legacy finding files.
- Polyglot whole-function `body-to-default` (`testsCannotFail`) ported from Rust to Python, TypeScript/JavaScript, Go, Java, and C#.
- MC/DC compound-boolean sub-clause isolation operators (`--operators mcdc`, `mcdc-clause-true` / `mcdc-clause-false`) for R2 auth/lock guards.
- Optional pre-mutation diff suppression guard (`--check-suppressions` / MCP `check_suppressions: true`) flagging newly added `#[ignore]` / `.skip()` / `@pytest.mark.skip` / `t.Skip` directives and net-deleted assertions in touched test files before mutating.

## 0.12.0 (2026-12-11)

From a field report of 2026-12-11 by the lead of a multi-agent session: seeded faults were the most valuable review technique of the session, and every lane reviewer built its own seeded binary by hand, because Probatio read the main checkout and was not on the reviewers' allowed list. A lane reviewer now gives a worktree and a target folder, the seeds run over the lane's diff, and the answer starts with the table of which survived. `schemaVersion` stays 2: fields and arguments were added, none renamed or removed.

Added:

- `worktree_root` on `mutate_diff`, `mutate_patch`, `mutate_run`, `mutate_generate` and `mutate_tally` (CLI `--worktree-root`): a lane's worktree, read as if the call ran there, from a server that runs in another checkout. The default package is the worktree's git root; relative paths (`package`, `out`, `patches`, `lineMap`, `targetDir`, `mutate_run`'s `tests`) are read from it; the CLI child moves into it; a `package` outside it is refused before anything runs ("--package ... is outside --worktree-root ... Nothing ran.").
- `targetDir` on `mutate_diff`, `mutate_patch` and `mutate_run` (CLI `--target-dir`): the lane's cargo target folder. Each mutant tree's build folder starts as a copy of it, file times kept and `incremental/` and cargo's lock files left out, so the first mutant build reuses the lane's build instead of compiling cold (measured on an 8-crate workspace: a cold `cargo test --no-run` took 63 s; the tree with the copied target finished in 0.16 s, nothing rebuilt). The folder is copied from and never written: building into it was tried and the lane's next `cargo test` then ran a mutant. The copy holds a shared lock on the folder's `.cargo-build-lock` and `.cargo-lock`, so it waits while a cargo compiles there (up to an hour, never counted against a clock, reported as `waitedMs`); it is refused when the folder holds builds of another checkout of the same repository (cargo judges freshness by file times and would take them for this one's), skipped when it holds no build of this checkout, and made again only when the lane's `.fingerprint` state changed. Which checkout built the folder is read from the dep-info files (absolute sources) and, for a workspace member whose dep-info names its sources relative to the workspace (`src\lib.rs`, as cargo has rustc write them), from the crate's `.rmeta`, which holds the absolute paths (each resolved before it is matched, since rustc writes the folder as cargo was started in it: `/var` for `/private/var` on macOS, a short name on Windows); `--worktree-root`, `worktree_root` and the relative paths read from them are resolved (`../lane` prints as the folder), and a refusal names the other checkout's resolved folder. `estimate: true` refuses such a folder too, before stating its cost. Both cargo layouts are read: `.fingerprint/` and `deps/` (cargo up to 1.99) and `build/<package>/<hash>/fingerprint` and `out/` (cargo 1.100). Answers carry `targetDir` (`from`, `copiedFiles`, `copiedBytes`, `copyMs`, `waitedMs`, `kept`, `skipped`) and a sentence in `next`. On NTFS it is a full copy per tree; the estimate states its files and bytes (`estimate.targetDirCopy`: `files`, `bytes`, `trees`) and in its summary.
- With `worktree_root` or `targetDir` the baseline (and `--build`, and a coverage tool) runs in the first mutant tree with that tree's build folder, and is that tree's check too, so nothing runs in the lane and one suite run is saved. Its clock is ten times the suite clock, at least 30 minutes, as for a tree check (it is the tree's first build). Answers carry `baselineIn` (`mutant tree` or `package`); a red baseline there says it ran outside your tree and names `"copy"` for an ignored file a test needs. The estimate counts no separate tree check then.
- `table` on every scored answer (`mutate diff`, `mutate patch` with a diff or faults, `mutate run`, `mutate tally`): a markdown table a reviewer pastes, `| file:line | change | outcome |`, survivors first, then flaky, timed out, errored, refused, killed, did not build, no coverage, at most 30 rows (then `(<n> more rows: <file>)`), and a `Totals:` line. The MCP reply gives the table as its first text block and the envelope JSON, without `table`, as the second; `structuredContent` keeps it. Result files gain `op`, `original` (not for a whole body) and `replacement`, which the table reads; results written before 0.12.0 show as `mutant <id>`.
- Each `mutate_*` tool description ends with "Writes:", what the call writes and where. `tools/list` grows from 11398 to 13919 bytes (the test that holds it under 14000 still passes).

Fixed:

- A mutant tree's removal ran `git worktree prune`, which also drops the entry of every other worktree whose folder is missing at that moment (a lane on an unmounted drive, a folder being moved). Removal now deletes only that tree's own `.git/worktrees/<name>` entry, after checking its `gitdir` names the tree (both paths resolved through their nearest existing folder, since git writes the real path: macOS `/private/var`, Windows long names).
- `runner::tests::run_timeout_is_not_a_kill` allowed 8 s and twice took longer on a loaded Windows machine running the whole suite; it allows 20 s, still well under the 30 s its mutant sleeps.
- `tests/cli.rs` reads the envelope from the reply's JSON text block, not the first block, which is now the table when there is one.

Upgrading: old calls behave as in 0.11.0. Without `worktree_root` or `targetDir` the baseline still runs in the package, and a cargo suite writes the package's `target/` as `cargo test` would. A client that read the MCP reply's first text block as the envelope JSON should read `structuredContent`, or the last text block, when a reply has two. A possible later change, not in this release: make the in-tree baseline the default for every call (one suite run fewer, and nothing ever runs in the package).

## 0.11.0 (2026-12-10)

From a field report of 2026-12-09 by the lead of a multi-agent session on a large Rust workspace: reviewers' hand-seeded faults were the most valuable check of the day (5 of 5 and 11 of 11 passed every test before the fix rounds), all run by hand with `sed`, one narrow test, and a checkout. `mutate_patch` now seeds a list of faults in one call, and result paths on Windows open as given. `schemaVersion` stays 2: fields were added, none renamed or removed. The earlier unreleased entries (the TypeScript comparison removed) follow and are part of this version.

Added:

- `mutate_patch` takes `faults`, a list of faults to seed: `[{file, line, replacement, tests?, expect?}]` (CLI `mutate patch --faults=<JSON>`, or a file that holds the array). `line` is 1-based, as the file stands in the working tree now, as `patch` reads uncommitted edits. `tests` replaces the call's `tests` for that fault; `expect` is text the line must hold now, so a stale line number is refused for that fault instead of seeding the wrong line. One baseline in the mutant tree with every fault's test names (they must pass), then each fault alone; the package is never edited. The reply lists a row per fault, survivors first, each with `says` ("`x < y` became `x <= y` at src/a.rs:25 and no test noticed: t::a passes with it."), kills with `killedBy`, and `did not build`, `timeout`, `error`, `flaky` and `refused` rows with a `reason`; the summary reads "3 of 11 seeded faults survived: src/a.rs:25, ... 7 killed, 1 refused." A fault that cannot be seeded (file missing or outside the package, line out of range, `expect` not there, replacement the same as the line) is refused on its own and the rest still run. `resultFile` (`<out>/survivors.json`), `evidence` (`probatio:<out>/run#survivors`), and job progress work as for `mutate_diff`. Exactly one of `patch` or `faults` is required; `patch` is no longer marked required in the tool schema. The tool description and the server instructions name "seeded faults", "a list of faults", and "seed these faults and say which test fails". `tools/list` grows from 10787 to 11398 bytes.

Fixed:

- Windows: `resultFile` (and `fullList`, `results`, `full`) printed the home folder as `~` and mixed `/` and `\` (`~/proj\.probatio\diff\survivors.json`), which a tool could not open as given. On Windows those fields now print the real path with `/` throughout, and the same path in `summary` or `next` is printed the same way. Elsewhere they are unchanged. Open since 0.10.0.

### Also in 0.11.0: no legacy

Changed (documents and tests only):

- The TypeScript comparison is gone. `scripts/benchmark.rs` (the `benchmark` example, which started the old program under Node) and `docs/builders.md` (how to build the TypeScript program) are deleted. The README Benchmarks table and `scripts/benchmark_results.md` show the recorded Rust numbers only.
- `MIGRATION.md` and the README no longer name the `typescript-legacy` branch; the TypeScript releases on npm are described as frozen and unsupported. The 0.5.0 entry below keeps its recorded TypeScript timings as history.
- `tests/no_legacy.rs` fails if a workflow, script, example or test names the old tag or branch or starts the old program, and holds a fixed startup speed floor that starts only the Rust binary.

## 0.10.0 (2026-11-29)

From a field report by the lead of a two-day session with up to sixty agents on a large Rust workspace. A failed run sat finished for half an hour because nothing reached the agent; the owner's requirement was "Probatio must automatically tell you." `schemaVersion` stays 2: fields were added; `job_status` statuses changed (below). The earlier unreleased entries (A/B runs on Python projects) follow and are part of this version.

Changed:

- MCP calls that run tests (`mutate_diff`, `mutate_patch`, `mutate_run`, `probatio`) answer when the run ends, up to six hours. A host such as Claude Code moves a long call to the background itself and tells the agent when it returns, so the result reaches the agent without being asked for. `waitSeconds` gives the old early answer with a `job_id`. `job_status` waits to the end by default (up to six hours); `waitSeconds: 0` reads progress. The old default waits (20 s for a call, 60 s for `job_status`) and the 600 s cap are gone.
- Every job answer has a top-level `status` (`running`, `completed`, `failed`, `cancelled`, or `not_found`) and `summary`. A run that ended with `ok` false is `failed`, and its summary starts `Failed:` and ends with `Next:` and the step to take. The statuses `error` and `lost` became `failed`; an unknown `job_id` is `not_found` (it was a tool error).
- A call with no `timeoutMs` takes three times the last measured baseline (the estimate's, the last run's on this diff, or this out directory's last baseline), never under 120 s. Every answer carries `clock` (`timeoutMs` and `basis`, in words). A baseline that times out says which clock it had and suggests twice it. `mutate_patch` takes its clock the same way. (An estimate measured a 178 s baseline; the next call used 120 s and could not finish.)
- Files under `examples/` (and `example/`) are left out of `mutate_diff` by default, as test code is, and counted in `exampleLinesSkipped`; `includeTests` brings them back. (Two of five survivors on one run were in an example program.)
- Mutants on a diff are ordered most suspicious first, with or without a budget: the caller's `first` list, then whole-function defaults, then lines in functions no test file names, with boundary comparisons first within each. The reply's `order` says so.
- The estimate says which per-mutant figure it used ("measured: the middle of N mutants scored in the last run", or "from one suite run in a mutant tree; no mutant scored yet"), how many builds a call takes (for compiled suites), and the clock; its `nextCall` carries `--timeout-ms`. It keeps its measurement in `<out>/clock.json`.
- Tool descriptions lead with the question an agent asks ("Would a test fail if a changed line were wrong?", "Does a test hold this fix?") and use "seeded faults" and "tests that cannot fail".

Added:

- A whole-function default for each Rust function a diff changes: the body becomes `{}`, `{ Default::default() }`, or `{ Ok(Default::default()) }` (op `body-to-default`), scored first. When no test fails, the reply starts "These tests cannot fail" and lists them in `testsCannotFail`. Functions returning `impl`, `dyn`, `Self`, `&mut`, or `!`, and `main`, test functions, and examples get none.
- `first` (`--first`, repeatable): files, `file:line`, or `file:start-end` to score first, for example the lines Chisel's `test_gaps` names.
- Each survivor has `says`, a reviewer's sentence: "`<` became `<=` at src/fuel.rs:25 and no test noticed: the boundary value itself is not tested." `survivors.json` is always written and named in `resultFile`, and `evidence` is the `probatio:<run out>#survivors` pointer `adsertio_claim` accepts.
- `{file}` and `{module}` in a suite command: the mutated file, and its module path (`src/fuel.rs` is `fuel`, `src/a/b/mod.rs` is `a::b`, `pkg/mod.py` is `pkg.mod`), so `cargo test {module}` runs only that module's tests for each mutant. The baseline and the tree check run the whole suite.
- While the last line a suite printed is cargo's "Blocking waiting for file lock", the clock stops (up to an hour). The answer says how long the wait was, in `buildLock`, and names a Probatio job on this machine that was running at the time, or says none was, so another cargo held it.
- A job has an overall limit of six hours (`PROBATIO_JOB_LIMIT_SECONDS`); past it the job is `failed` and every process under it is stopped.
- `probatio ready --json`: one line, always `ready: true`; the summary names the last diff run's survivors, the measured baseline, and the jobs running.
- `readOnlyHint` on `mutate_tally`, `job_status`, and `schema`. Behind Mem-Harness, hints name tools with `MEM_HARNESS_TOOL_PREFIX` (`probatio_job_status`).

Checked, no change needed:

- A lane in a git worktree: `mutate_diff` there with `since: main...HEAD` scores the lane's committed and uncommitted lines and not main's, makes its mutant tree in the cache outside both checkouts, and writes nothing in the worktree or the main checkout except `.probatio/` (test `tests/lanes.rs`). The baseline runs your suite as written in the package, so a cargo suite writes its own `target/` there, as your own `cargo test` would.
- The estimate already used the last run's measured cost when the suite command was the same; it now says so in words.
- The build lock in the report was not held by the estimate: an estimate runs the suite in a mutant tree with its own build folder, and the baseline runs in the package's. Another cargo in the same worktree held it.

### Also in 0.10.0: A/B runs on Python projects

From an A/B run in which agents used `mutate_diff` on a small stdlib-unittest Python project (about 4,000 lines, a 5-20 s suite). Probatio was the largest remaining turn cost: 12 calls, 14.5% of the run's cost, mostly spent on calls that scored nothing or 30 mutants at a time. `schemaVersion` stays 2: fields were added, none renamed or removed.

Added:

- A unittest line map with the standard library. When the suite is `python3 -m unittest discover` and no line map was passed, the shipped reporter records which lines of the package's files each test ran (`sys.monitoring` on Python 3.12 and later, else `sys.settrace`) and the baseline writes `<out>/lines.json` in the `files` format. The 30-mutant stop no longer applies, and each mutant runs only the tests that ran its line. A line that ran outside any one test (a module body, `setUpClass`) runs the whole suite. Test files are left out. If tracing fails, no map is written and the run behaves as before. On a 291-test, 9 s suite the trace added about 1 s with `sys.monitoring`.
- `serial` and `lineMap` on MCP `mutate_diff`, and `--serial` and `--line-map` on `mutate diff`. Agents told to pass `serial: true` were refused for an unknown argument. On a diff, `serial` lifts the 30-mutant stop without writing a slip, so the baseline can still write its own map.
- `paths` on MCP `mutate_diff` (`--path`, repeatable): only the changed files under those prefixes or globs (from the package) get mutants. `pathLinesSkipped` counts the changed lines left out, and the summary names them. A diff since a shared seed commit held other agents' files, and the mutant budget went to them.
- `lineMapUsed` on `mutate run` and `mutate diff`: whether the run had a line map.
- `package` is optional on MCP `mutate_diff`, `mutate_patch`, `mutate_generate`, and `mutate_run`, and `--package` on the same CLI commands. The default is the git root of the working directory (the server's, for MCP). Outside a git checkout the call is refused in one line that says to pass it. Agents called `mutate_diff` without `package` and spent two turns on the refusal.

Changed:

- `mutate diff` with no `maxMutants` scores every mutant in one call when the run has a line map (passed, or written by the baseline) or `serial`, and starts no mutant after 10 minutes unless `maxMinutes` or `--budget-ms` is given. With no map and no `serial` it still scores 30 per call. `maxMutants` caps every call as before. `estimate` counts one call for all of them when a map is expected (unittest, `lineMap`, or `serial`).
- A mutant whose line a baseline map lists runs every test the map names for that line. The `maxSelected` cap (default 30) had cut that list, so a line many tests ran was checked by only the first 30. The cap still applies to names you pass.
- A Python kill is confirmed with two reporter runs of all its killing tests together. It was two runs per killing test, so a mutant on a line 198 tests ran started 396 processes; on the A/B project that was most of each mutant's time. A name is still kept only when it failed in both reruns.
- An MCP array argument sent as the JSON text of an array (`"[\"a\",\"b\"]"`) is read as that array. An integer sent as text (`"590"`) was already read. Any other wrong type is still refused in one line, which now ends with the fix, such as `send a number such as 590`.
- A `coverage-raw.json` line with an empty test list counts as a line that ran and named no test (the whole suite runs for it). It was dropped, which made the line no coverage.


From a brownfield A/B run on sqlglot (88k lines, unittest tests in a `tests` package, a `pyproject.toml` with no pytest config). Probatio scored nothing there.

Fixed:

- A `pyproject.toml` alone no longer means pytest. Pytest is the suite when pytest.ini, a pytest mention in pyproject.toml (`[tool.pytest...]` or a dependency), `[tool:pytest]` in setup.cfg, `[pytest]` in tox.ini, or a conftest.py in the root or `tests/` says so. Otherwise a project with `test_*.py` files runs `python3 -m unittest discover`. Before, every mutant failed on `python3 -m pytest` with pytest not installed.
- The unittest reporter loads a test file inside a package under its real dotted name (`tests.test_optimizer`), through `sys.path`, so it comes from the tree under test. It was loaded as `probatio_<stem>`, and a test that runs work in a spawn-based process pool failed in every child, which re-imports the module by name, so the baseline was red. Files outside a package keep the old name.
- The unittest file walk recurses into package folders (those with `__init__.py`), as `unittest discover` does. It read only the root, `tests/` and `test/`, so sqlglot's `tests/dialects/` (most of its suite) never ran: the line map named 633 of about 1,700 tests, mutants that only dialect tests reach scored as no coverage, and others ran with too few tests. On one sqlglot diff, 16 of 16 mutants were no coverage before and 0 after (13 killed, 3 survived).

## 0.9.0 - 2026-11-15

Fixes from a week of Probatio 0.8.1 on a large Rust workspace. Every run there found untested behaviour, but it was never run on the big crate: nothing said what a run would cost, it competed with the gate for one machine, a capped run could not be continued, and the agent made more than twenty "undo this fix, the named test must fail" checks by hand. `schemaVersion` stays 2: fields were added, none renamed or removed. MIGRATION.md has a row for each behaviour change.

Added:

- `mutate patch` (MCP `mutate_patch`, group `core`): one change given as a unified diff, scored like a mutant. `patch` is the diff text or a path to one (paths from the checkout top or from the package); `reverse` applies it in reverse, so a fix's own diff undoes the fix; `tests` names the tests to run (at `{tests}` in the suite command, after `--` for `cargo test`, at the end for pytest; none runs the whole suite). It applies the diff with `git apply` in a mutant tree, runs the tests there once without it (they must pass) and once with it, and replies `outcome` `killed` (a test failed with the diff), `survived` (none noticed), `flaky`, or, with `ok` false, `unviable`, `timeout`, or `error`, plus `killedBy` and `files`. Your tree is never written.
- `mutate diff --continue` (MCP `continue: true`): keeps the last call's results when it scored the same mutants (same changed lines, same text) and scores the next `maxMutants` that have none. A capped reply's `nextCall` is that call. A changed tree starts over and says so.
- `mutate diff --estimate` (MCP `estimate: true`): scores nothing and returns the mutant count and `estimate` (`basis`, `perMutantMs`, `baselineMs`, `treeCheckMs`, `thisCallMs`, `allMs`, `calls`, `workers`). The time comes from `<out>/cost.json`, which each call writes, when it used the same suite command; otherwise from two timed suite runs in a mutant tree with no mutant (the first builds what the kept build folder lacks and is reported as `setupMs`).
- A time budget on `mutate diff`: `--budget-ms` or `--max-minutes` (MCP `maxMinutes`). No mutant starts once that much time has passed since the call began, the baseline included; one is always scored. The reply says the budget ended the call, and `nextCall` continues.
- `etaSeconds` in a running job's `progress` once the baseline is known: the mutants still waiting, at the mean time of those scored so far (else the baseline time), over the workers. `job_status` shows it as "about N left".
- `--low-priority` on `mutate diff`, `mutate run`, and `mutate patch` (MCP `lowPriority`): the suites, builds, and git processes Probatio starts run below normal priority (the below-normal priority class on Windows, niceness 10 on Unix, both inherited by what they start). It does not limit build jobs; put `-j` in the suite command for that.
- `mutate diff`: `mutantsTotal`, `scoredThisCall`, `continued`, `survivorsLeftOut`, `unbuildableLeftOut`, `fullList` (`<out>/survivors.json`, every survivor and did-not-build row, when the reply lists only 10 of either), `equivalent`, and `id` on each survivor.
- `treePath`, `treePathLength`, and `longestTreePathLength` on `mutate run`, `mutate diff`, and `mutate patch`.
- `workers` on MCP `mutate_diff` (the CLI flag was already there).
- A survivor that matches a `findings add --status equivalent` record (in `<project root>/.probatio`, by mutant id, or by file, line, and that line's text) carries `equivalent` with the recorded reason in `mutate diff` and `mutate tally`, and `next` points at the first open one. `mutate diff`'s `next` gives the exact `findings add` call that records one.

Changed:

- A capped `mutate diff` spreads its budget across the changed files: round-robin by file, and inside a file one mutant per changed line before a second on any line. 0.8 sorted by file and line and cut the list, so the alphabetically first files took the whole budget (one lane ran 24 of 293 mutants, all from the first files).
- The mutant cache layout is shorter, for Windows' 260-character limit (a Rust 1.100 link fails when its argument file's path reaches it, with a misleading message): `<cache>/<8 hex>/<slot>/t` for the tree and `.../b` for the build folder, 11 characters less than 0.8's `<16 hex>/<slot>/tree` and `target`. 0.8's folders, build caches included, are removed by the next sweep once no run holds them, so the first 0.9 run on a checkout builds its cache again.
- Windows: a mutant tree whose longest file path would reach 260 characters is refused before it is made, naming `PROBATIO_CACHE_DIR`, and a build folder deep enough that Cargo's own folders may reach the limit is named in `next`.
- The mutant trees are restored from a snapshot of each mutated file taken when the run starts, not from your tree. An edit during a job no longer changes what is scored or fails the next mutant with "patch does not apply". Line numbers are your working-tree lines at call time.
- Tool descriptions, the `initialize` instructions, and a running job's `next` recommend `waitSeconds` about 100 and say a longer wait may be cut by the client (Claude Code cut a 600 s wait at 120 s and turned it into a background task). The cap stays 600.

Fixed:

- `--budget-ms` and `--max-minutes` on `mutate run` were checked only while the mutants were listed, before any ran, so a budget that passed during scoring stopped nothing. The check is now made before each mutant starts.
- AGENTS.md said the scorer never assigns `flaky`. It does: a kill that does not repeat on both confirmation reruns is `flaky`.

## 0.8.1 - 2026-11-12

0.8.0's code, released. The `v0.8.0` tag has no GitHub release and nothing was published from it: the release workflow's macOS builds were cancelled with "The configuration 'macos-14-arm64-us-default' is not supported", so the release and publish jobs did not run.

Fixed:

- The release workflow builds both Apple targets on `macos-latest` (the image `test.yml` runs on) instead of `macos-14`, which GitHub no longer runs.

## 0.8.0 - 2026-11-11

Fixes from a large Rust workspace, where Probatio found real gaps but `mutate_diff` died at Claude Code's 30-minute MCP timeout on large crates (about five times), scored test code and unrelated lines, and left worktrees and `.probatio/` folders behind. `schemaVersion` stays 2: fields were added, none renamed or removed. MIGRATION.md has a row for each behaviour change.

Added:

- MCP jobs. Every tool call that runs a command is a job, and no call is held long enough to be cut off. The call waits `waitSeconds` (default 20, at most 600): a run that ends by then answers with its envelope, plus `job_id` and `status: "completed"`. Otherwise the reply has `job_id`, `status: "running"`, `progress_pct`, and `progress` (`phase`, mutants `done` of `total`, `killed`, `survived`, and the other outcomes so far), and the run goes on. `job_status {job_id, waitSeconds}` (default 60) waits again, or reads progress with 0, and returns the final envelope once the run ends; it also answers after the job ended and from a new server, from `<cache>/jobs/<job_id>.json` (records older than a week are removed). `cancel_job {job_id}` stops the run and every process under it and removes its mutant trees. Both tools are in `core`; the shape follows Chisel's `start_job` / `job_status` / `cancel_job`. A result file is written whole (temp name, then rename), so a status call or a tally that reads results while they are written never counts half of one.
- `includeTests` / `--include-tests` on `mutate_diff` and `mutate_generate`. Test code is skipped by default (below); this mutates it too.
- `testLinesSkipped` on `mutate diff` and `mutate generate`, and `unbuildable` (file, line, original, replacement) on `mutate diff`.
- `out` on MCP `mutate_diff`.
- `PROBATIO_DIR` (where `.probatio/` goes) and `PROBATIO_CACHE_DIR` (where mutant trees and build caches go).
- `.probatio.json` `copy`: files or folders, from the package, copied into the mutant tree though git ignores them.

Changed:

- Test code is not mutated by default (on a large Rust workspace, one crate's 6 survivors and another's 10 were all test assertions). Skipped: files under `tests/`, `test/`, `benches/`, `__tests__/`, `__mocks__/`; test file names (`*_test.go`, `test_*.py`, `*_test.py`, `conftest.py`, `*.test.*`, `*.spec.*`, `FooTest.java`, `FooTests.cs`, Rust `tests.rs` and `*_test.rs`); and in Rust source, every item under `#[cfg(test)]` (or `#[cfg(all(test, ...))]`), `#[test]`, `#[bench]`, `#[tokio::test]`, and similar test attributes, from the attribute to its closing brace. `#![cfg(test)]` marks a whole file.
- `since` with one ref is read from its merge-base with HEAD, so `since: "main"` scores the branch's own changes and not lines that only moved on `main` (on a large Rust workspace, one lane scored 5,979 lines after merging main). A range works: `A..B` starts at `A`, `A...B` at the merge-base of `A` and `B`; `B` must be HEAD, because mutants run on the working tree, and a range that ends elsewhere is refused with what to pass instead. The summary names the base (`since main (merge-base 1a2b3c4d5e)`). A shallow clone with no merge-base falls back to the ref and says so.
- `mutate diff` writes to `<project root>/.probatio/diff/<package path>`, where the root is the top of the git checkout, not `<package>/.probatio/diff` (on a large Rust workspace, lanes committed `crates/example/.probatio/` twice). `PROBATIO_DIR` moves it. Every `.probatio` folder Probatio writes to gets a `.gitignore` of `*`, so it is never committed by accident.
- One mutant tree per worker per run, reused by every mutant, and a build cache kept between runs (on a large Rust workspace, each mutant's fresh worktree compiled the large crate again). The tree is a git worktree in `<cache>/<checkout key>/<slot>/tree` (`PROBATIO_CACHE_DIR`, else `%LOCALAPPDATA%\probatio`, `~/Library/Caches/probatio`, or `~/.cache/probatio`), filled with your tracked and untracked files with their mtimes; ignored files (build output, caches, local state) are not copied, and an embedded checkout such as another worktree inside yours is skipped. After each mutant, the files it or the suite changed are copied back with the current time and files the suite added are removed. Each slot's `target/` is the `CARGO_TARGET_DIR` for every mutant suite and is kept, so later mutants and later runs build only what changed. A file a mutant edited is recorded before the edit and given a new mtime in every later tree, so cargo never reuses a mutated build. Slots are locked with an OS file lock (`File::try_lock`), so parallel runs on one checkout take different slots and a killed run frees its slot at once. A run pinned to a commit (`--commit`) still checks out each mutant fresh and keeps its build output apart.
- Before the first mutant, the suite runs once in each tree with no mutant and a long clock (ten times the mutant clock, at least 30 minutes). It builds what the kept target directory lacks (a first run, or files a mutant edited last time), so no mutant's clock is spent on that (on a large Rust workspace, the first cold run: every mutant timed out at 67 s, a clock set by a baseline built in the warm target of the package). A test that fails there, with no mutant applied, stops the run before any mutant is scored, since every mutant would read as killed; the message names the failing tests. A file the tests need that git ignores is not in the tree: `.probatio.json` `copy` (paths from the package) brings it along.
- A `--target-dir` in the suite command is pointed at the slot's target directory for mutant runs (the baseline runs as written), so a mutant never builds into your directory and the cache is used even when you pass one.
- Windows: a suite command reaches Git's `sh` in `PROBATIO_SUITE_SCRIPT`, not on the command line, where the MSYS runtime removed a level of backslashes; and a backslash outside quotes followed by a path character is kept as a path separator. `cargo test --target-dir C:\x\target` works (on a large Rust workspace, `sh` ate the backslashes and the baseline went red). A backslash that escapes a space, a quote, `$`, or `\`, and everything in quotes, is unchanged.
- Windows: each command the MCP server starts runs in its own kill-on-close job object, so stopping it also ends MSYS processes (Git Bash's `sleep`) that `taskkill /T` does not reach, and nothing holds the mutant tree after a cancel.
- Tool descriptions say when to use each tool (after editing code, to find changed lines no test checks, which grep and coverage cannot) and how the job form works.

Fixed:

- A cancelled, aborted, or crashed run left its worktree in `%TEMP%\probatio-*`, still registered with git, and its target directory (on a large Rust workspace: about 78 MB, and `git worktree remove --force` failed with "Permission denied"). A tree is removed when its run ends or is cancelled: `git worktree remove --force`, then a delete that clears read-only attributes and retries with a growing pause, then `git worktree prune`. A tree something still holds is left for the next start, which removes trees of free slots, caches of checkouts unused for two weeks or gone, and 0.7's `probatio-<hex>-<n>` worktrees, `probatio-copy-*` copies, and `probatio-cargo-*` target folders older than an hour.
- Rust: `&'static str` and other lifetimes were read as the start of a char literal, so the code after one was treated as a string and not mutated (on a large Rust workspace, the new lines of one repro got no mutant). Lifetimes, labels, raw strings (`r#"..."#`), and byte chars are masked correctly.
- Rust: a closure with no arguments (`move || x`, `from_fn(|| next())`) and a double reference (`&&str`) were mutated as boolean operators, which never builds (on a large Rust workspace, one crate, 5 of 15 mutants did not build). A `||` or `&&` with no left operand is not mutated.
- A cargo `could not compile` that quoted a source line with `panic!` or `assert!` was read as a test failing and counted as a kill. It is unviable when no test ran.
- The test suite, the benchmark, and the npm and `server.json` scripts left their folders in the temp folder (about 50 `probatio-*` folders on one machine). A test folder is now `probatio-test-<name>-<pid>-<n>`, removed with its mutant cache when the test passes (a failing test keeps it); the scripts remove theirs. The start-of-run sweep matches only 0.7's exact leftover names, never a test folder.

## 0.7.1 - 2026-11-05

Fixes from a live run on a large Rust workspace.

Fixed:

- A false green on a workspace member. With `package` set to `crates/member`, each mutant tree held only that crate's files, cargo failed with "failed to find a workspace root", every mutant read "did not build", and `mutate diff` said there was no survivor. The mutant worktree is now the whole git checkout that holds the package, and the suite runs in the package folder inside it, where `cargo test` tests that member. On that workspace, with a one-line edit to `src/geom.rs`, `mutate_diff` with the crate folder as `package` now scores 1 killed and 2 survived in 50 s, the same result as the repo-root workaround.
- A tree that does not build is no longer a score. A build failure that does not name the mutated file is an `error`, and when most mutants in a call error, `mutate run` and `mutate diff` refuse with "N of M mutants errored before any test ran. This run is not a score.", the first error in `next`, and no kill count. Those results are removed so the same call retries them. Results that errored or did not build keep their last output lines in `output`.
- `mutate diff` counted survivors as changed lines: "2 changed lines are not tested" for one line with two survivors. It now says "1 changed line is not tested: 2 mutants survived there", and the summary pluralises ("1 changed line in 1 file").
- Mutant builds never share a Cargo target directory with your tree. Each mutant suite gets Probatio's own `CARGO_TARGET_DIR`, replacing one from the environment or `.probatio.json`; before, a caller's value won, and mutated artifacts could land where cargo would later treat them as fresh for your own code.

## 0.7.0 - 2026-11-05

`mutate diff` answers the question an agent has right after an edit, in one call: are the lines I changed tested? `schemaVersion` stays 2.

Added:

- `mutate diff` (MCP `mutate_diff`, first in the `core` group): diffs the working tree against `--since` (default `HEAD`, so uncommitted edits; untracked source files count whole), mutates only the changed lines, runs the suite on each, and returns `survivors` with `file`, `line`, `column`, `original`, and `replacement`. Each call clears `<package>/.probatio/diff`, so a test added since the last call is scored. Measured through MCP on Windows: a one-line edit to a JS sample, 3 mutants, 1.5 s; a one-line edit to the Relatum crate, 4 mutants, 38 s with confirm, 36 s without. The Relatum survivor was the `==` the edit added, at column 50.
- Rust kills are named from libtest's `test <name> ... FAILED` lines, with no `cargo llvm-cov`. The confirm reruns `-- --exact <name>` instead of the whole suite twice. A per-line test map for Rust still needs llvm-cov: libtest reports no coverage.
- `.github/workflows/mcp-registry.yml` publishes the tag's `server.json` to the MCP Registry with GitHub Actions OIDC. It runs after npm only when the repository variable `MCP_REGISTRY_PUBLISH` is `true`, and can be run by hand for a tag already on npm. The registry had no Probatio listing: nothing had published `server.json`.

Fixed:

- Killing only the MCP server process left its call's suite running. On Windows the server joins a kill-on-close job object (std-only FFI to kernel32), so the job ends every process under it. On Unix each call's child checks for its parent every 200 ms and, when the server is gone, kills the suite groups it started and exits.
- Windows: a worktree or copy got no `node_modules`, so a Node suite there could not resolve its dependencies. It is a directory symlink, or a junction, and every such link is removed as a link before its tree is deleted.
- Windows: `nextCall`, `full`, and `results` paths mixed `/` and `\`. Windows paths there use `/`; a suite command is not rewritten.
- Every clippy warning, including the old ones; CI now runs clippy with `-D warnings`.

## 0.6.0 - 2026-11-05

Windows now works end to end, the MCP surface checks its arguments and comes in groups, and Cargo campaigns are faster. Verified on Windows 11 through the MCP server against `examples/pytest`, a JavaScript sample, and a copy of a std-only Rust crate (Relatum). `schemaVersion` stays 2: fields were added, none renamed or removed.

Added:

- MCP tool groups. `core` (`mutate_generate`, `mutate_run`, `mutate_tally`) is always on, `diagnostics` is `schema`, `cli` is `probatio`. `PROBATIO_TOOLS` and `PROBATIO_DISABLE` shape the list; an unknown name, or `core`, exits 2 with one stderr line. A `probatio: tools ...` or `probatio: disable ...` line in an `agent-tools` block of `AGENTS.md` in the server's directory does the same per key, below the env vars. A bad line there is a warning in the `initialize` instructions. The file is restatted on each request, and a changed tool set sends `notifications/tools/list_changed`. `tools/list` is 3553 bytes with every group on and 2815 with only `core`.
- MCP argument checks: an unknown argument, a missing required one, or a wrong type is one `isError` line naming the tool, the argument, and what is expected. `mutate_run` gains `workers` and `confirm`; `schema` gains `command`.
- `mutate tally` during a run: it counts the mutants that have a result and the ones still waiting, so a second agent can read progress cold.
- `initialize` carries short instructions and the active groups.

Changed:

- MCP text replies are compact JSON, about a third smaller. `initialize` no longer repeats the tool list.
- `mutate generate` reads the commit through one `git cat-file --batch` process and stops walking at `--max-mutants`. On a copy of Relatum on Windows, through MCP: 2786 ms to 35 ms.
- A `cargo` suite shares one `CARGO_TARGET_DIR` per worker for the run, so mutants after the first are incremental builds. Relatum, 4 mutants with confirm on: 113 s to 105 s, 13-20 s per mutant (was 16-28 s). A `CARGO_TARGET_DIR` you set wins.
- Worktrees and copies skip `.probatio`.
- A refused baseline ends `next` with the last lines the suite printed.
- `suiteCommand` on the envelope is no longer home-scrubbed; it is run as written.
- `scripts/benchmark.py` is now `scripts/benchmark.rs`, run with `cargo run --release --example benchmark`. The rows and report format are the same.

Fixed:

- Windows: shell suites ran only when Git Bash's `sh` was already on `PATH`. Git for Windows' `sh.exe` is now found from `git.exe`; WSL's `System32\bash.exe` is never used.
- Windows: `PATH` and `PYTHONPATH` were joined with `:`, which splits `C:\`, so `node_modules/.bin` and `src/` were lost.
- Windows: a bare `python3` ran the Microsoft Store placeholder, and the baseline read "no test report". A real interpreter on `PATH` is used, and the placeholder is reported as a missing tool.
- Windows: with `core.autocrlf` (Git's default there), mutant offsets read from the commit did not match the `\r\n` checkout. They are mapped.
- Windows: `node --test` refused the reporter path (`ERR_UNSUPPORTED_ESM_URL_SCHEME`), and each refusal counted as a kill: every JS mutant read killed. The reporter is a `file:` URL, and a reporter run that prints no report is an error, not a kill.
- Windows: `scripts/validate-server-json.js` and the npm pack smoke could not start `npm`/`npx` (`.cmd` shims). `scripts/npm-pack-local.sh` packs the Windows package too.
- `NODE_OPTIONS` scrubbing left a dangling `--import` behind the removed coverage hook.
- A `node --test` baseline that ran no tests (`# tests 0`) was green.
- A tally gap read `at :0`: result files did not carry the mutant's file and line.
- A node kill was named by its path in the temp worktree.
- Closing the MCP server, or cancelling a call, left the suite running; on Unix a cancel did not reach the suite's own process group.

## 0.5.1

`server.json` is the MCP Registry listing. The name is `io.github.IronAdamant/probatio`, and the npm package records that same name in `mcpName`. A client starts the server over stdin with `npx -y probatio mcp`. The crate version, the four platform packages, and the version the MCP server reports are 0.5.1.

## 0.5.0

The npm package installs the Rust binary. `npm install probatio` runs a Node launcher, which starts the binary in the matching platform package: `probatio-linux-x64`, `probatio-darwin-arm64`, `probatio-darwin-x64`, or `@iron_adamant/probatio-win32-x64`. A `v*` tag builds the GitHub release assets and publishes those packages. The MCP server reports this crate version.

Five runs of each command on one machine, median milliseconds with the min and max in parentheses. TypeScript is commit `c5cd175` (`node /tmp/probatio-ts/dist/cli.js`, Node 22.23.4). Rust is `target/release/probatio` from this checkout. The machine was Linux 6.12, x86_64, 4 cores, Intel Xeon, 16 GB.

Kill counts matched on every scored run. `--no-confirm` is on for the run rows so the clock is the suite, not the confirmation rerun. The JS run was measured again after that command gained `--test-concurrency` and `--test-timeout`; the count stayed 2 killed and 4 survived. itsdangerous is Pallets itsdangerous at the depth-1 checkout used here: 10 mutants in 8 files, so `--max-mutants 20` did not drop any.

| Command | TypeScript | Rust |
| --- | --- | --- |
| startup, `schema` | 287 (287–297) | 11 (11–11) |
| generate, JS sample, 6 mutants | 307 (307–308) | 11 (11–11) |
| generate, Python sample, 6 mutants | 307 (297–308) | 11 (11–11) |
| run, JS sample, 2 killed / 4 survived | 832 (823–853) | 743 (722–762) |
| run, Python sample, 2 killed / 4 survived | 1429 (1418–1450) | 1130 (1090–1171) |
| run, Python sample, `--workers 4`, same 2 killed | 805 (796–851) | 491 (471–495) |
| generate, itsdangerous `src`, 10 mutants | 369 (360–371) | 21 (21–21) |
| run, itsdangerous, 7 killed / 3 survived | 7568 (7528–7625) | 7003 (6995–7049) |

## 0.3.0

- Published 2026-10-08. gitHead `f969b984b9aeb35dcec383b48db36e11ac65d680`, tagged `v0.3.0`. The first version cut through `docs/releasing.md`: `test` (run `37742850434`) and `self-score` (run `37742850444`, 3 of 3 ledger bugs caught) were green on that commit before the tag.
- The first `npm publish` was refused. Pushing the tag started a third `test` run on the same commit, and its `core` job hung until its 20-minute limit. The check read that newest run. The failed job was rerun green, and the publish went through. Since then the check reads the run from the push to `main`, and every CLI call in the tests has a 300-second limit, so a hang fails one named test instead of the job.
- `npx probatio@0.3.0` from an empty folder: `schema` lists 24 commands, and generate (`--operators wide`), run, and tally work on `examples/node-ts`.

Read before upgrading an agent:

- `schemaVersion` is 2. 0.2.0 renamed `drop` to `noKillsYet` and moved compile and link failures from `killed` to `unviable` without bumping it. Every envelope now says 2.
- `schemas/` has one JSON Schema per command, shipped in the package, and `probatio schema <command>` prints one. A new field does not change `schemaVersion`. A renamed or removed one does.

Added:

- `ledger check`: runs every ledger bug against the suite and compares each outcome with `ledger/<id>.golden.json`. A caught bug that is no longer caught fails it. Re-recording a changed outcome needs `Golden-Change: <id>: <why>`.
- `.github/workflows/self-score.yml`: Probatio runs `ledger check` on its own ledger on every push to `main` and nightly.
- A hand-made ledger mutant whose header names its fix (`source=hand fix=<commit>`) replaces that fix's history revert. Probatio's own `950dea0` revert did not build, and its hand-made mutant keeps `surefireArg`.
- `golden record`: records the plain-data calls a module's unit tests make into a golden table and a self-contained replay test. `golden compare`: scores the same mutants with only the unit tests and with only the replay. Nothing is deleted.
- `--operators wide` on `generate`, `verify-change`, and `golden compare`: arithmetic, integer constants, and a dropped statement (TypeScript calls; in Java, C, C++, C#, JavaScript, and Rust, a call, assignment, or increment alone on its line). String concatenation is left alone. `core` stays the default, so earlier ids and counts do not move.
- `mutate sealed --fix <commit>`: the fix commit whose diff the fix-edited check reads, when later commits sit on top of it.
- `docs/demo-commons-csv.md`: a blind run of gaps, new tests, and a hidden bug on Commons CSV. The result is negative and says why.
- `scripts/release-check.mjs` runs as `prepublishOnly`. `npm publish` needs a clean `main`, a CHANGELOG entry, a pushed `v<version>` tag on HEAD, and green `test` and `self-score` runs on that commit. See `docs/releasing.md`.

Fixed:

- A kill in a nested test folder (`tests/unit/x.test.ts`) was confirmed against `tests/x.test.ts` on macOS, because `/var` and `/private/var` did not compare equal, so it read as flaky. Confirm now compares real paths.

## 0.2.0

- Published 2026-10-08. gitHead `405d15bb2ab1421cebc2295c828916f3c48d4f94`.
- GitHub Actions is green on `4c5f205` (run `37715743205`) and on `405d15b` (run `37717510566`): core, pack on Node 22, pack on Node 24, toolchain, and macos.
- `npx probatio@0.2.0` from an empty folder ran generate, run, and tally on `examples/node-ts`: 1 killed, the keep id listed once, and `nextCall` writing to `<out>.rescore`.

Changed output (schema 1, read before upgrading an agent):

- `mutate tally`: `drop` is renamed `noKillsYet`, and `pruning.advice` is always empty. One batch is not evidence for a deletion.
- `mutate tally`: `nextCall` writes to a fresh out dir (`<out>.rescore` or `<out>.after-gaps`). Before, it reused the old out dir, skipped every finished mutant, and repeated the old result.
- `mutate tally`: a Node test is kept once, not once per spelling.
- A mutant the compiler rejects is `unviable`, not `killed`. `mutate run` adds `unviable` and `unviableIds`, and the summary says `N did not build` when N is not 0. `verify-change` lists it under `other`, not `caught`. `check-kill` closes it with `cause: "build"` and no test asked for. Old result files that stored a compile failure as `killed` with cause `build` are read as `unviable`.

Fixed:

- Node: covered mutants ran every test in the file, because `run()` with `isolation: "none"` ignores `testNamePatterns` on Node 22. Only the requested tests, and their subtests, can kill now. A name that matches no test is an error, not a survivor. `--only-test` accepts `tests/gate.test.ts::title`.
- Node: a test file that failed before any test ran was dropped on the batch path, so the mutant read as survived. Both paths now split it. A file that does not link or parse (removed export, missing module) ran no code, so the mutant is `unviable`, the same verdict a compiled language gives. A file whose top-level code throws is a kill by that file, and confirm reruns the whole file.
- Node batch: a TypeScript source that imports a sibling as `./x.js` (the NodeNext convention) did not load, so every test file that reached it was dropped. The batch loader now resolves `./x.js` to `./x.ts` the way tsx does. Probatio's own sources are written that way.
- A kill id compares real paths, so a macOS `/var` and `/private/var` pair no longer falls back to the basename.
- MCP: a tool call no longer blocks the server. `ping` and other calls are answered while it runs. `notifications/cancelled` stops the command and its suite and removes its worktrees. `protocolVersion` follows the client when it is supported.
- A Node child process started by a test is mapped under that test with no import in the child, and its lines are written even after `process.exit`. Each test process has its own child dump dir.
- An inner Probatio run no longer inherits an outer run's coverage env.
- Discovery leaves out a nested Go module or Python project. Go needs a `go.mod` at or above the package. Probatio's own suite was discovered as Go because of `examples/go`.
- `ledger build` does not call a version-bump commit a fix unless it has `Fixes-bug:`.
- A run removes its worktrees on SIGTERM and SIGINT.

Removed:

- The tini-only Docker shim that rewrote `ci/install_deps.sh` pip pins, the tini-only `ARCH_NATIVE=1`, the tini-only shell test-line format, and the Swift overlay that renamed Foundation's `Predicate`. A project that needs an env flag or a test-line format puts it in `.probatio.json`. A project that does not build on this toolchain is a refusal.

Added:

- `.probatio.json`: `env`, `testLine`, `passLine`. A shell suite with no `testLine` is read as TAP, or as one command.

## 0.1.3

- Published 2026-10-06. gitHead `760c672914e069d10b6a5a71575a5ad1209f3075`.
- Actions run `37440425701` on `950dea0` is green: core, pack on Node 22, pack on Node 24, toolchain, and macos.
- Surefire reads the method name when `classname` comes first, reruns a parameterized method as `method*`, and joins methods of one class with `+`.

## 0.1.2

- Published 2026-10-06. gitHead `29301bc3839d3012fb2009222cef768bccd27a6b`.
- Four runner limits, a tracked ledger, and goldens for two history patches that are honest `no coverage`.

## 0.1.1

- Not on npm. `ea65193` set this version in git. The next published version is `0.1.2`.

## 0.1.0

- Published 2026-10-06. gitHead `4e0bd4736fbdaed6895e61fc7d8bc955f6bb6e4e`.
- First version an agent can install and believe. The packed README in that tarball still says the npm copy is `0.0.5`.

## 0.0.5

- Published 2026-10-05. gitHead `595793e04e1e4281c4ce4bac656bc0813b10b255`.
- Fit for an agent to try on a green suite and a small diff.

## 0.0.4

- Published 2026-10-05. gitHead `96e4a072738f123d003d00a57706895d26c231ba`.

## 0.0.3

- Published 2026-10-05. gitHead `e801fac405635ddbb56e35049fe50c65f7d2fa4d`.

## 0.0.2

- Published 2026-10-05. gitHead `e776699ffb90f146e54c0394e58f96b2e929e94b`.

## 0.0.1

- Published 2026-10-05. gitHead `4617a7e7cf3217432a54e7223ad3171ce1f83ffc`.

## 0.0.0-stage

- Published 2026-10-05. npm recorded no gitHead.
