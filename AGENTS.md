# Probatio — Agent Contract (`AGENTS.md`)

Probatio is the single-owner **mutation testing & seeded-fault verification** tool in the IronAdamant suite. It answers whether a project's existing test suite would actually fail if changed lines were subtly wrong, and emits commit/tree provenance (`run/run.json`, `receipt.json`) and `tool_ledger` records consumed by [Adsertio](https://github.com/IronAdamant/Adsertio) and fronted by [Mem-Harness](https://github.com/IronAdamant/Mem-Harness).

The shipped program is the Rust binary (`cargo build --locked` writes it; `cargo test --locked` runs its suite). The TypeScript CLI was replaced by this rewrite; changelog entries through 0.3.0 and notes in `docs/` other than `docs/releasing.md` describe the legacy TypeScript program and must not be treated as the current contract. The crate version is 0.13.0, and the MCP server reports it. Read any command's exact schema from `schemas/` or `probatio schema <command>`. A changed `schemaVersion` (currently `2`) means a field moved.

Probatio scores a test suite. It does not replace the suite, write the missing test, fetch a toolchain, or prove a change is safe. A kill is an assertion the suite already had.

---

## Architecture Map

Single std-only Rust crate (`src/` + `schemas/` + `embed/` + `tests/`):

| Path | Responsibility |
| --- | --- |
| `src/main.rs`, `src/lib.rs`, `src/args.rs` | CLI entrypoint, `mcp` dispatch, strict argv parsing |
| `src/commands.rs`, `src/envelope.rs`, `src/schema_cmd.rs` | Command dispatch, `schemaVersion: 2` JSON envelopes, embedded JSON schemas |
| `src/mcp.rs`, `src/jobs.rs`, `src/process.rs` | Stdio MCP server, tool groups (`AGENTS.md` + `GEMINI.md` fallback), async job table, kill-on-close process containment |
| `src/diffscope.rs`, `src/generate.rs`, `src/operators.rs`, `src/ast_ts.rs`, `src/testcode.rs` | Git diff scoping, source walking, core/wide operators, test/example exclusion |
| `src/body_defaults.rs` | Polyglot whole-function `body-to-default` (`testsCannotFail`) across Rust, Python, TS/JS, Go, Java, C# |
| `src/mcdc.rs` | MC/DC compound-boolean sub-clause isolation (`mcdc-clause-true`, `mcdc-clause-false`) |
| `src/suppressions.rs` | Optional pre-mutation diff suppression guard (`--check-suppressions` / `check_suppressions`) |
| `src/decide.rs`, `src/tool_ledger.rs` | Outcome verdicts, multi-runner baseline checks (0-test refusal, skip reporting + `--strict-skips`), 5-state `tool_ledger` |
| `src/runner.rs`, `src/run_options.rs`, `src/coverage.rs`, `src/script_line.rs` | Suite discovery, baseline execution, line-map coverage collection, mutant scoring & confirmation reruns |
| `src/git_util.rs`, `src/worktree.rs`, `src/slots.rs` | Universal `--no-optional-locks` git helpers, `run.json`/`receipt.json` provenance via private temp `GIT_INDEX_FILE` + `GIT_OBJECT_DIRECTORY`, cached worktree slots & `targetDir` copying |
| `src/patch.rs`, `src/faults.rs`, `src/table.rs`, `src/tally.rs`, `src/report.rs` | `mutate_patch` diffs and seeded `faults`, paste-ready markdown `table`, tallying |
| `src/memory.rs`, `src/equivalent.rs`, `src/ledger.rs`, `src/golden.rs`, `src/sealed.rs`, `src/matrix_cmd.rs`, `src/queue.rs`, `src/verify.rs` | 3-way survivor triage (`findings add`), equivalence matching, ledger/golden/sealed/queue/verify commands |
| `src/velum/crypto.rs`, `src/hash.rs` | Verbatim embedded Velum core SHA-256 (`velum embed-check src/velum`, pinned in `tests/velum_copy.rs`) and mutant-id hash wrappers |
| `tests/` | `cli.rs`, `jobs.rs`, `lanes.rs`, `no_legacy.rs`, `registry_listing.rs`, `section2_evolution.rs`, `velum_copy.rs` |

---

## Hard Invariants

1. **Zero external crates:** `Cargo.toml` has empty `[dependencies]`, `[dev-dependencies]`, and `[build-dependencies]`; `Cargo.lock` contains strictly **1 package** (`probatio`). Std-only Rust (edition 2021).
2. **Rust-only shipping code:** Do not add shell/Python/JS runtime scripts outside the existing embedded test-runner reporters (`src/reporters/`, `embed/node/`) and npm package launchers.
3. **Universal `--no-optional-locks`:** Every production `git` subprocess MUST go through `git_util::git_cmd` (`--no-optional-locks`, `GIT_OPTIONAL_LOCKS=0`, `GIT_TERMINAL_PROMPT=0`) so concurrent readers never contend on `.git/index.lock`.
4. **Isolated temporary index and objects for provenance:** Computing working-tree `git_tree` MUST use a private temporary `GIT_INDEX_FILE` and `GIT_OBJECT_DIRECTORY` with `GIT_ALTERNATE_OBJECT_DIRECTORIES` pointing read-only at the repository's objects (`git_util::worktree_tree`), never mutating `.git/index` or writing unreachable objects into `.git/objects`.
5. **MCP surface budget & doc-parity tests:**
   - `tools/list` MUST remain strictly under `14_000` bytes (`src/mcp.rs`).
   - `src/mcp.rs` (`a_nested_agent_tools_example_switches_nothing`) parses both `README.md` and `AGENTS.md` and asserts `Surface::resolve` equals `Surface::all()` — **never put an unnested `agent-tools` fenced code block in `README.md` or `AGENTS.md`**.
   - `src/runner.rs` (`the_contract_names_the_discovery_markers`) requires `AGENTS.md` to name `Package.swift`, `.csproj`, `Makefile`, and `test_*.py`.
   - `tests/registry_listing.rs` requires `AGENTS.md` to contain `The crate version is <Cargo.toml version>` and verifies `server.json`, `npm/*/package.json`, `CHANGELOG.md`, `MIGRATION.md`, and `docs/releasing.md` stay locked to the crate version.
   - `tests/no_legacy.rs` forbids references to legacy TS artifacts and enforces a startup speed floor (`< 2s` for `--version` and `schema`).
6. **Windows path & shell safety:**
   - Resolve `sh.exe` from Git for Windows via `git.exe`, never WSL `System32\bash.exe`.
   - Refuse mutant cache trees whose longest path would reach 260 characters (guide user to set `PROBATIO_CACHE_DIR` to a short path like `C:\pb`).
   - Print output file paths on Windows with `/` separators and full paths (no `~` expansion) so downstream tools open them verbatim.
   - Never share or write into the caller's `CARGO_TARGET_DIR`; `targetDir` is read-only copied under shared locks.

---

## Features & Schemas (`v0.13.0`)

- **Baseline test checks & skipped tests (`src/decide.rs`):** `judge_baseline` refuses zero-test baselines (`NoReport`) across Cargo/libtest, Go, pytest, Jest/Vitest, and TAP. Passing baselines with skipped or ignored tests proceed to mutation and report `skipped`, `skipped_tests` (up to 10 names), and `skipped_more`; `--strict-skips` / `strict_skips: true` refuses skips (`UnexpectedSkips`).
- **Provenance in `run/run.json` and `<out>/receipt.json` (`src/git_util.rs`):** `run.json` stamps `git_commit`, `git_tree`, and `timestamp`; `<out>/receipt.json` adds `complete`, `baseline_passed`, `killed`, `survived`, and `skipped`.
- **5-state `tool_ledger` (`src/tool_ledger.rs`):** Array of `{"tool": "<=120 chars", "status": "PASS|FAIL|NOT_INSTALLED|UNSUPPORTED_ENV|NOT_RUN", "evidence": "<=300 chars single-line>"}` emitted in `run/run.json` and `mutate_run`/`mutate_diff` envelopes for the baseline runner and coverage collector (`cargo-llvm-cov`, `coverage.py`, `unittest-trace`, `jacoco`, `node:test`, `go-cover`).
- **3-way survivor triage (`findings add` in `src/memory.rs`):**
  - `--status`: `missing_test` | `redundant_code` | `proven_equivalent` (also accepts `open`, `fixed`, and `equivalent`).
  - Marking `proven_equivalent` or `equivalent` requires `--invariant` or `--domain-proof` with a substantive explanation (`>= 12` chars, `>= 2` words, not a generic placeholder).
- **Polyglot `body-to-default` (`src/body_defaults.rs`):** Generates whole-function default-body mutants (`testsCannotFail`) on changed functions in `.rs`, `.py`, `.ts`/`.tsx`/`.js`/`.mjs`/`.cjs`/`.jsx` (excluding `.d.ts`), `.go`, `.java`, and `.cs`.
- **MC/DC sub-clause isolation (`src/mcdc.rs`):** Pass `--operators mcdc` (CLI) or `operators: "mcdc"` (MCP) on `mutate_diff` / `mutate_generate` to emit `mcdc-clause-true` and `mcdc-clause-false` per boolean sub-clause.
- **Pre-mutation diff suppression guard (`src/suppressions.rs`):** Pass `--check-suppressions` (CLI) or `check_suppressions: true` (MCP) on `mutate_diff` to fail closed if touched test files or Rust test items add skip/ignore directives or net-delete assertions.
- **AGY `GEMINI.md` fallback (`src/mcp.rs`):** Reads `AGENTS.md` first, falling back to `GEMINI.md` in cwd for `agent-tools` group selection.

---

## Build, Lint & Test Commands

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

Key targeted suites:
- `cargo test --locked --test section2_evolution` (provenance, skips, triage, polyglot defaults, MC/DC, suppressions)
- `cargo test --locked --test velum_copy` (pinned hash of verbatim embedded `src/velum/crypto.rs`)
- `cargo test --locked --test registry_listing --test no_legacy` (version parity, no-legacy, startup speed floor)
- `cargo test --locked --lib mcp::tests` (`tools/list` budget & `AGENTS.md`/`README.md` group-block guard)

---

## How to Run It

Prefer the `probatio` MCP server when it is connected. The tools are `mutate_diff`, `seed_faults`, `mutate_patch`, `mutate_generate`, `mutate_run`, `mutate_tally`, `job_status`, and `cancel_job` (group `core`), `schema` (group `diagnostics`), and `probatio`, which runs any CLI command by argv (group `cli`). Argument names are camelCase (except `worktree_root`, `check_suppressions`, and `strict_skips`). Every tool carries `annotations` (`readOnlyHint`, and `destructiveHint: false` on non-read-only tools), and `probatio ready --json` lists `reviewer_tools` (`seed_faults`, `mutate_diff`, `mutate_patch`, `cancel_job`). An unknown argument, a missing required one, or a wrong type is refused in one line naming the argument, what is expected, and the fix; fix the call rather than retrying it. An array sent as JSON text (`"[\"a\"]"`) and an integer sent as text (`"590"`) are parsed cleanly. The server is `probatio mcp` on stdin (`src/main.rs` handles it before dispatch).

If the server is not connected, build once in this checkout and call the binary:

```bash
cargo build --offline --locked
./target/debug/probatio <command>
```

Every command prints one JSON object and exits 0 only when `ok` is true. Required fields: `schemaVersion` (`2`), `ok`, `command`, `summary`, `next`, and `nextCall` (`{ "argv": [ ... ] }` or `null`). Run `nextCall` argv as printed. Extra fields do not change `schemaVersion`. A refusal omits kill counts.

---

## After an Edit (`mutate_diff`)

Call `mutate_diff` when you have changed code and want to know whether the changed lines are tested. `package` defaults to the git root of the server's working directory. It diffs the working tree against `since`, mutates only those lines, runs the suite on each mutant, and returns `survivors` (`file`, `line`, `column`, `original`, `replacement`, `id`, `says`). Each call starts from a fresh `<project root>/.probatio/diff/<package path>` unless `continue: true`.

- **Estimate first on large crates:** Call `mutate_diff` with `estimate: true` to measure cost (`thisCallMs`, `allMs`, builds, clock, `targetDirCopy`) without scoring.
- **Clocks & build locks:** Default clock is `max(120s, 3 * last_baseline)`, reported in `clock`. Cargo `"Blocking waiting for file lock"` pauses the clock up to 1 hour (`buildLock`).
- **Priority order:** `first` list -> polyglot whole-function `body-to-default` (`testsCannotFail`) -> lines in functions no test file names -> boundary comparisons first.
- **Lane worktrees:** Pass `worktree_root` (`--worktree-root`) + `since: "main...HEAD"` + optional `targetDir` (`--target-dir`). Baseline runs in the mutant tree (`baselineIn: "mutant tree"`), leaving the lane checkout clean except `.probatio/`. `targetDir` is copied read-only under Cargo's shared lock.
- **Output table & evidence:** Every scored answer carries a markdown `table` (first MCP text block; JSON envelope second; both in `structuredContent`), `resultFile` (`<out>/survivors.json`), and `evidence` (`probatio:<run out>#survivors`).
- **Scoping:** `since` supports `HEAD` (default), a ref like `main` (merge-base), or `A..HEAD` / `A...HEAD`. `paths` filters by prefix/glob (`pathLinesSkipped`). Test files (`tests/`, `*_test.go`, `test_*.py`, `*.test.ts`, Rust `#[cfg(test)]`/`#[test]`) and `examples/` are skipped unless `includeTests: true`.
- **Budgets & continuation:** Without a line map, scores 30 mutants round-robin across files (`serial: true` scores all); with a line map, scores all up to 10 min unless `maxMinutes` / `maxMutants` overrides. Follow `nextCall` (`continue: true`) to finish remaining mutants. Pass `lowPriority: true` beside other local work.
- **Triage:** Record survivors via `findings add --state <project root>/.probatio --root <package> --status missing_test|redundant_code|proven_equivalent --id <id> --file <file> --line <line> --reason <why> [--invariant <proof>]`.

---

## Checking Fixes & Hand-Written Faults (`seed_faults`, `mutate_patch`)

- **Seeded faults (`seed_faults` or `mutate_patch` with `faults`):** Pass `faults: [{file, line, replacement, tests?, expect?}]`, optional `worktree_root` (or absolute file paths in one lane worktree), `targetDir`, `timeoutMs` (per fault), and `maxMinutes` (overall limit; faults left past it are `"not run"`). Each fault runs alone on a scratch copy—never editing the lane—and plain `cargo test` scopes to the fault's workspace member. `expect` guards against stale line numbers. One refused fault never blocks the rest. Writes `<out>/survivors.json` and `<out>/receipt.json`, names caught faults with the killing test in the summary/table, and emits `evidence` (`probatio:<out>/run#survivors`).
- **Diff mode (`mutate_patch`):** Pass `patch` (unified diff text or file path), optional `reverse: true` (to undo a fix), and `tests`. Runs in a mutant tree without and with the diff. `outcome` is `killed`, `survived`, or `flaky`; `unviable`/`timeout`/`error` set `ok: false`.

---

## Long Runs Are Jobs

Every MCP call running tests (`mutate_diff`, `mutate_patch`, `mutate_run`, `probatio`) is a job with a 6-hour cap (`PROBATIO_JOB_LIMIT_SECONDS`). Without `waitSeconds`, it answers when done; with `waitSeconds`, it returns early with `status: "running"`, `job_id`, and `progress` (`phase`, `done`, `total`, `killed`, `survived`, `etaSeconds`). Call `job_status {job_id}` once without `waitSeconds` to wait for completion (do not poll); `waitSeconds: 0` reads progress immediately. `cancel_job` stops all descendants and removes mutant trees. `probatio ready --json` always prints `ready: true` with last diff survivors, baseline clock, and active jobs.

---

## Campaigns (`mutate_generate` -> `mutate_run` -> `mutate_tally`)

1. `mutate_generate` (`package`, `out: "<project root>/.probatio/generate"`, optional `src`, `maxMutants`, `operators`, `includeTests`). Never runs tests.
2. Confirm with the user if mutant count > 100 and they did not request a full/serial campaign.
3. `mutate_run` (`package`, `patches`, `out: "<project root>/.probatio/run"`, optional `suiteCommand`, `lineMap`, `serial`, `workers`, `timeoutMs`, `confirm`, `maxMinutes`, `lowPriority`). Without a line map, >30 pending mutants stop before the first mutant unless `serial: true`.
4. Check `ok`: `false` is a stop (`summary` + `next`); never read a kill count from a failed/red baseline.
5. `mutate_tally` on `out`. Never delete tests based on `noKillsYet`.

---

## Suite Command & Discovery

Resolution order: (1) MCP `suiteCommand` / CLI `--suite-command`, (2) `<package>/.probatio.json` (`suiteCommand`, `env`, `copy`, `testLine`, `passLine`), (3) root discovery:

- `go.mod` -> `go test ./...`
- `Cargo.toml` -> `cargo test` (wins over `package.json`)
- `pom.xml` -> `mvn -B test`
- `package.json` -> `scripts.test` if non-empty, else `node --test`
- `pytest.ini`, pytest in `pyproject.toml`/`setup.cfg`/`tox.ini`, or `conftest.py` -> `python3 -m pytest`
- `Package.swift` -> `swift test`
- root `.sln`, `.csproj`, or `.fsproj` -> `dotnet test`
- `Makefile`, `makefile`, or `GNUmakefile` -> `make test`
- `.mocharc.*` -> `mocha`
- `CMakeLists.txt` -> `ctest --output-on-failure`
- `test_*.py` in root or `tests/` -> `python3 -m unittest discover`
- root `.cob`/`.cbl`/`.cobol` -> `cobc -xj`
- root `.c`/`.cc`/`.cpp`/`.h`/`.hpp` or `.s`/`.S`/`.asm` -> `make test`
- otherwise stop and ask; never invent a command.

Tokens: `{tests}` (single-quoted), `{tests,}` (comma-joined), `{file}`, `{module}` (e.g. `cargo test {module}`). No `--only-test` flag exists.

---

## Line Maps & Outcomes

- Choosing map format: `{"files":{"src/A.java":[{"start":3,"end":5,"tests":["FooTest","BarTest"]}]}}` (1-based inclusive lines).
- Automatic baseline map collection (when no `--line-map` passed): `unittest` (stdlib `sys.monitoring` / `sys.settrace`), `pytest` (`coverage.py`), Go cover profile, Node `--experimental-test-coverage`, Java JaCoCo, Rust `cargo llvm-cov`. Collector outcomes are recorded in `tool_ledger`.
- **Outcomes:** `killed` (confirmed twice unless `confirm: false`), `survived` (gap), `no coverage`, `unviable` (compile/link error), `timeout`, `error` (non-assertion crash or missing tool exit 127), `flaky` (kill did not repeat).
- **Baseline judgements:** `green`, `red`, `no-report`, `unexpected-skips`, `timed-out`, `missing-tool`.

---

## Commands Summary

MCP: `mutate_diff`, `mutate_patch`, `mutate_generate`, `mutate_run`, `mutate_tally`, `job_status`, `cancel_job` (`core`); `schema` (`diagnostics`); `probatio` (`cli`).

CLI (`probatio schema <dot.name>` lists exact flags): `mutate diff`, `mutate patch`, `mutate generate`, `mutate run`, `mutate tally`, `mutate sealed`, `ready`, `ledger build`, `ledger check`, `matrix report`, `golden check|record|compare`, `gap fix|revert`, `guard check`, `findings add`, `status`, `seal`, `queue seed|claim|reap`, `check-kill`, `verify-change`, `schema`, `help`.

---

## Choosing MCP Tool Groups

Configure in a project's `AGENTS.md` (or `GEMINI.md` fallback) inside a fenced block whose info string is `agent-tools` (note: do not place an unnested `agent-tools` fence inside this file):

- `core`: always on.
- `diagnostics` (`schema`): disable once flags are known.
- `cli` (`probatio`): disable when running mutation campaigns only.

Example line inside the block: `probatio: disable cli, diagnostics` (or `probatio: tools diagnostics`). `PROBATIO_TOOLS` and `PROBATIO_DISABLE` env vars override file settings.

---

## Rules & Safety Notes

- Start from a green baseline with honest test counts. Never read a kill count from a red, zero-test, or skipped baseline.
- Never delete a test from a Probatio score or restore a hidden sealed test.
- Never treat a kill as proof a change is safe; pair with golden/contract checks.
- Do not patch a target project's files or environment to force a suite green; use `.probatio.json` (`copy`, `env`, `suiteCommand`).
- Do not bypass release checks or push tags from a campaign (`docs/releasing.md` is the release path).
