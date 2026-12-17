# Probatio

**Probatio answers one simple question: if your code had a small bug, would your existing tests actually notice?**

## Why this matters (in plain English)

Modern AI coding assistants can write features and unit tests at remarkable speed. When the test suite turns green, it is tempting to assume the code is safe.

The problem is that a passing test does not always check whether the code actually works. A test can run through a function without verifying the result, miss an edge case (like `<` instead of `<=`), or silently skip assertions that became inconvenient. To a human or an AI looking at a green checkmark, weak tests and thorough tests look identical.

Probatio acts like a fire drill for your test suite:

1. **It makes one tiny, deliberate mistake** in an isolated copy of your code — never touching your real files. For example, it flips `>` to `>=`, swaps `&&` for `||`, turns `true` into `false`, or clears a function's body to a default return value.
2. **It runs your existing tests** against that broken copy.
3. **It reports every change no test caught** as an exact `file:line`, along with a plain sentence a reviewer can paste directly into a pull request.

### Everyday examples

- **Catching boundary bugs before customers do:** An AI edits a billing check from `balance < limit` to `balance <= limit`. Code coverage says the line was executed, so standard tools report 100%. Probatio flips `<` to `<=`, runs your tests, and flags the exact line if every test still passes.
- **Exposing "rubber-stamp" tests:** Sometimes a test calls a function and passes even if the entire function body is replaced with an empty default. Probatio checks for that first across Rust, Python, TypeScript/JavaScript, Go, Java, and C#, immediately flagging `"These tests cannot fail"`.
- **Keeping skipped tests visible without blocking green suites:** A passing baseline that has ignored or skipped tests (such as platform-gated tests) still runs mutation testing and reports `skipped` and up to ten `skipped_tests` names; pass `--strict-skips` (`strict_skips: true`) to refuse any skip, or `--check-suppressions` to block diffs that add new skips or delete assertions. Zero-test baselines still refuse.
- **Verifying a bug fix or running hand-written seeded faults (`seed_faults`):** Hand Probatio a fix (or a list of `{file, line, replacement, tests?}` faults on a lane's worktree) and it applies each fault alone on a scratch copy within per-fault and overall `maxMinutes` limits—never editing your checkout—and reports which test caught each fault and which survived.

### Key benefits — and honest boundaries

- **Zero risk to your repository:** Every experiment runs in a temporary sandbox copy; your working tree and build artifacts are never mutated.
- **Fast on real teams' branches:** Focuses strictly on the lines you changed (`mutate_diff`) rather than mutating an entire repository from scratch.
- **Works with any test runner you already use:** Rust (`cargo test`), Python (`pytest` / `unittest`), JavaScript/TypeScript (`node --test`, Jest, Vitest, Mocha), Go, Java (Maven), C#, Swift, C/C++, and custom shell suites.
- **One self-contained program:** Built in pure Rust with zero third-party dependencies.
- **Honest about what it cannot do:** Probatio does not write tests for you, does not prove a design is right on lines a test already checks, and stops immediately if your test suite is already failing.

> Everything below this line is the **Technical Reference** for engineers. If you are an AI coding agent working in or with this repository, read [AGENTS.md](AGENTS.md) first.

---

## Technical Reference

### Architecture & Zero-Dependency Guarantee

Probatio (`v0.13.0`, envelope `schemaVersion: 2`) is a single std-only Rust crate (`Cargo.lock` contains strictly 1 package and 0 third-party dependencies). It ships as one binary (`probatio`) serving both the JSON CLI and the stdio MCP server (`probatio mcp`).

- **Runtime requirements:** `git` and the target project's own test runner. On Windows, shell suite commands automatically resolve Git for Windows' `sh.exe` from `git.exe` (never WSL's `System32\bash.exe`).
- **Non-contending git operations:** Every production `git` subprocess runs via `git_util::git_cmd` with `--no-optional-locks` and `GIT_OPTIONAL_LOCKS=0`, so read-only queries never contend on `.git/index.lock`.
- **Shared Velum crypto core:** SHA-256 hashing (`src/hash.rs`) is backed by a verbatim subset copy of Velum's `crypto.rs` in `src/velum/crypto.rs` (pinned in `tests/velum_copy.rs` and checked via `velum embed-check src/velum`).
- **Isolated execution:** Mutant runs execute in reusable per-worker git worktrees (or temp copies outside git) under Probatio's cache directory (`PROBATIO_CACHE_DIR`, else `%LOCALAPPDATA%\probatio`, `~/Library/Caches/probatio`, or `~/.cache/probatio`) at `<cache>/<8 hex>/<slot>/t` with an isolated Cargo target folder at `.../b`. On Windows, paths approaching 260 characters are refused before creation with a `PROBATIO_CACHE_DIR` fix.
- **AI Agent Contract:** See [AGENTS.md](AGENTS.md) for the complete module map, invariants, schemas, and operational rules.

### Highlights (`v0.13.0`)

1. **Multi-runner baseline test checks (`decide::judge_baseline`):** Refuses zero-test baselines (`NoReport`) across Cargo/libtest, Go, pytest, Jest/Vitest, and TAP. Passing suites with skipped or ignored tests are mutated and report `skipped`, `skipped_tests` (up to 10 names), and `skipped_more`; pass `--strict-skips` (`strict_skips: true`) to refuse skips.
2. **Working-tree provenance (`git_util::compute_provenance`):** Every run stamps `git_commit`, `git_tree`, and `timestamp` into `run/run.json` and writes `<out>/receipt.json` (`git_tree`, `complete`, `baseline_passed`, `killed`, `survived`, `skipped`). For dirty working trees, `git_tree` is hashed via a private temporary `GIT_INDEX_FILE` and `GIT_OBJECT_DIRECTORY` (reading the repo's real objects via `GIT_ALTERNATE_OBJECT_DIRECTORIES`) so nothing is written to `.git/index` or `.git/objects`.
3. **Uniform 5-state `tool_ledger`:** Emits `[{"tool", "status", "evidence"}]` with exact statuses `PASS | FAIL | NOT_INSTALLED | UNSUPPORTED_ENV | NOT_RUN` in `run/run.json` and `mutate_run` / `mutate_diff` envelopes across baseline runners and coverage collectors (`cargo-llvm-cov`, `coverage.py`, `unittest-trace`, `jacoco`, `node:test`, `go-cover`).
4. **Structured 3-way survivor triage (`findings add`):** Supports `--status missing_test | redundant_code | proven_equivalent` (in addition to `open`, `fixed`, and backwards-compatible legacy `equivalent`). Marking a survivor `proven_equivalent` (or `equivalent`) requires a substantive `--invariant` or `--domain-proof` rationale (at least 12 characters and 2 words; generic hand-waving like `"equivalent"`, `"n/a"`, `"same behaviour"`, `"wont-fix"` is refused).
5. **Polyglot whole-function `body-to-default` (`testsCannotFail`):** Ported from Rust to **Python, TypeScript/JavaScript, Go, Java, and C#** (`src/body_defaults.rs`). Changed functions get a type-valid default body mutant scored first; when no test fails, the reply opens with `"These tests cannot fail"` and lists them in `testsCannotFail`.
6. **MC/DC compound-boolean sub-clause isolation (`--operators mcdc`):** Adds `mcdc-clause-true` and `mcdc-clause-false` (`src/mcdc.rs`) for `A && B` / `A || B` (and Python `and` / `or`), isolating each individual sub-clause to `true`/`false` (`True`/`False`) for high-risk R2 auth and lock guards.
7. **Pre-mutation diff suppression guard (`--check-suppressions` / MCP `check_suppressions: true`):** Inspects unified diff hunks in touched test files and Rust `#[cfg(test)]`/`#[test]` blocks (`src/suppressions.rs`) and flags newly added skip/ignore directives (`#[ignore]`, `.skip(`, `xit(`, `@pytest.mark.skip`, `@unittest.skip`, `t.Skip`, `@Disabled`, `@ts-ignore`, `eslint-disable`, `--no-verify`, etc.) or net-deleted assertions before scoring starts.
8. **Antigravity (AGY) `GEMINI.md` fallback:** When `AGENTS.md` is not present in the MCP server's working directory, Probatio falls back to `GEMINI.md` for `agent-tools` group configuration.

### Install

```bash
npm install -g probatio      # Node launcher plus prebuilt native binary
probatio --version
```

Prebuilt packages cover Linux x64, macOS (arm64 and x64), and Windows x64. To build from source (Rust 1.83+, zero external crates):

```bash
cargo build --release --locked
./target/release/probatio --version
```

### Connect an MCP Client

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

- **Claude Code:** `claude mcp add probatio -- npx -y probatio mcp`
- **Antigravity (AGY):** `agy mcp add probatio -- probatio mcp` (or front via [Mem-Harness](https://github.com/IronAdamant/Mem-Harness); do not register both or tools appear twice).
- **MCP Registry:** `io.github.IronAdamant/probatio` ([server.json](server.json)).

### CLI & MCP Quickstart

#### 1. Score only changed lines (`mutate_diff`)

```text
mutate_diff {"package": "/work/relatum"}
  -> "1 changed line in 1 file since HEAD: 4 mutants. 0 no coverage, 1 survived, 3 killed, ..."
     survivors: [{"file": "src/grammar.rs", "line": 46, "column": 50, "original": "==", "replacement": "!="}]
```

- `package` defaults to the git root of the working directory.
- `since` defaults to `HEAD` (uncommitted edits + untracked source files). Pass `"main"` to diff from the merge-base of `main` and `HEAD`, or a range `main..HEAD` / `main...HEAD`.
- Test code (`tests/`, `benches/`, `*_test.go`, `test_*.py`, `*.test.ts`, Rust `#[cfg(test)]`/`#[test]`) and `examples/` are skipped by default (`testLinesSkipped`, `exampleLinesSkipped`; override with `includeTests: true`).
- `paths` restricts scoring to changed files under prefixes/globs (`pathLinesSkipped`).
- `estimate: true` measures suite timing without scoring; `maxMutants`, `maxMinutes`, `continue: true`, `serial: true`, `lineMap`, `lowPriority: true`, `operators: "mcdc"`, `check_suppressions: true`, and `first` shape large runs.
- `worktree_root` (`--worktree-root`) + `targetDir` (`--target-dir`) enable lane reviewers to score a git worktree from a server running in the main checkout while reusing the lane's warm Cargo build artifacts read-only (copied into the mutant slot's build folder; never written back to the lane).
- Every scored answer starts with a paste-ready markdown table (`| file:line | change | outcome |`) as the first MCP text block, followed by the JSON envelope.

#### 2. Seed hand-written faults or verify a fix (`seed_faults`, `mutate_patch`)

```text
seed_faults {"worktree_root": "/work/lane", "targetDir": "/work/lane/target", "maxMinutes": 10, "faults": [
  {"file": "src/fuel.rs", "line": 25, "replacement": "    if level <= limit {", "expect": "level < limit"},
  {"file": "src/fuel.rs", "line": 40, "replacement": "    Ok(0)", "tests": ["fuel::refill"]}]}
  -> "1 of 2 seeded faults survived: src/fuel.rs:25. Caught: src/fuel.rs:40 by fuel::refill. 1 killed."
```

```text
mutate_patch {"package": "/work/game/crates/engine", "patch": "<git diff HEAD~1 HEAD>", "reverse": true, "tests": ["library::lock_is_released"]}
  -> "Killed: library::lock_is_released failed with the diff applied and passed without it."
```

#### 3. Whole-package campaign & CLI commands

```bash
probatio mutate diff --package . --since main --check-suppressions
probatio mutate diff --package . --operators mcdc
probatio mutate patch --faults faults.json --tests fuel::burn
probatio mutate generate --package . --out .probatio/generate
probatio mutate run --package . --patches .probatio/generate --out .probatio/run
probatio mutate tally --out .probatio/run
probatio findings add --state .probatio --status proven_equivalent --id <id> --file src/a.rs --line 12 --reason "clamped upstream" --invariant "caller enforces x >= 0 before entry"
probatio ready --json
```

#### 4. Background jobs & clocks

Long test-running MCP calls (`mutate_diff`, `mutate_patch`, `mutate_run`, `probatio`) answer when finished (up to 6 hours; `PROBATIO_JOB_LIMIT_SECONDS`), or return early with a `job_id` when `waitSeconds` is passed (`job_status` waits for completion; `waitSeconds: 0` reads progress; `cancel_job` stops the process tree and removes the mutant worktree). Without `timeoutMs`, each suite run receives `max(120s, 3 * last_baseline)`. Cargo build-lock waits pause the clock automatically (`buildLock`). Output lands in `<project root>/.probatio/` (self-ignored via `.gitignore`; `PROBATIO_DIR` relocates it).

#### 5. How scoring works

1. **Generate** walks source files and writes `mutants.json` (comparisons, booleans, conditions, optional `--operators wide|mcdc`, and polyglot `body-to-default` on diffs), skipping strings, comments, test code, and examples.
2. **Run** resolves the test command (`suiteCommand` -> `.probatio.json` -> project markers), checks the unchanged baseline (stopping on red, 0 tests, unexpected skips, or missing tools), collects per-line coverage maps when available (`unittest` stdlib tracing, `pytest`/`coverage.py`, Go cover, Node coverage, JaCoCo, `cargo llvm-cov`), stamps `run/run.json` provenance + `tool_ledger`, and scores mutants in isolated worktrees.
3. **Outcomes:** `killed` (confirmed by two reruns unless `confirm: false`), `survived`, `no coverage`, `unviable` (did not build), `timeout`, `error`, or `flaky`.
4. **Tally** lists killing tests and survivor gaps with `file:line`, labelling recorded equivalent findings. It never deletes tests.

### MCP Tool Groups

| Group | Tools | Overlaps with |
| --- | --- | --- |
| `core` (always on) | `mutate_diff`, `seed_faults`, `mutate_patch`, `mutate_generate`, `mutate_run`, `mutate_tally`, `job_status`, `cancel_job` | none |
| `diagnostics` | `schema` | none |
| `cli` | `probatio` (any CLI command by argv: ledger, golden, matrix, queue, check-kill, verify-change, findings, ...) | none |

`tools/list` stays under 14,000 bytes (`src/mcp.rs` test budget). Set `PROBATIO_TOOLS` (allowlist; `core` always added) or `PROBATIO_DISABLE` in MCP `env`, or configure per-project in an `agent-tools` fenced block inside `AGENTS.md` (with `GEMINI.md` fallback):

```text
probatio: disable cli, diagnostics
```

Env vars override file settings; unknown env names or disabling `core` exit 2.

### Benchmarks

Five runs of each command on Linux 6.12 x86_64 (4-core Intel Xeon, 16 GB), median milliseconds (min–max), `target/release/probatio`, `--no-confirm`. Peak RSS is recorded in [scripts/benchmark_results.md](scripts/benchmark_results.md); `tests/no_legacy.rs` guards a startup speed floor.

| Command | Rust (ms) |
| --- | --- |
| startup, `schema` | 11 (11–11) |
| generate, JS sample, 6 mutants | 11 (11–11) |
| generate, Python sample, 6 mutants | 11 (11–11) |
| run, JS sample, 2 killed / 4 survived | 743 (722–762) |
| run, Python sample, 2 killed / 4 survived | 1130 (1090–1171) |
| run, Python sample, `--workers 4`, same 2 killed | 491 (471–495) |
| generate, itsdangerous `src`, 10 mutants | 21 (21–21) |
| run, itsdangerous, 7 killed / 3 survived | 7003 (6995–7049) |

### Build, Lint & Test

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

### More

- [AGENTS.md](AGENTS.md): Complete AI agent contract, architecture map, invariants, schemas, and commands.
- [docs/reference.md](docs/reference.md): Detailed output formats, suite discovery, stops, and line maps.
- [MIGRATION.md](MIGRATION.md): Differences from the frozen, unsupported TypeScript npm `0.3.0` program.
- [CHANGELOG.md](CHANGELOG.md) and [docs/releasing.md](docs/releasing.md).

MIT licensed.
