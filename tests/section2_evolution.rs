//! End-to-end Section 2 evolution integration tests for Probatio v0.13.0.
//!
//! Covers:
//! - 2.9.1 + Bonus #15/#18: zero-test & skip baseline honesty, `run/run.json` commit/tree
//!   provenance via private `GIT_INDEX_FILE`, uniform 5-state `tool_ledger`, `--no-optional-locks`.
//! - 2.9.2: structured 3-way survivor triage (`missing_test` | `redundant_code` | `proven_equivalent`)
//!   with mandatory `--invariant` / `--domain-proof` + legacy backcompat, polyglot
//!   `body-to-default` across Rust/Python/TS/JS/Go/Java/C#, MC/DC sub-clause isolation (`#113`),
//!   and optional pre-mutation diff suppression guard (`--check-suppressions`).

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use probatio::decide::{judge_baseline, judge_baseline_strict, Baseline};
use probatio::git_util;
use probatio::json::{self, Value};
use probatio::operators::{self, OperatorSet, BODY_DEFAULT};
use probatio::tool_ledger::{self, ToolStatus};

fn run_probatio(args: &[&str], cwd: &Path) -> (i32, Value) {
    let cache = std::env::temp_dir().join("probatio-s2-cache");
    let output = Command::new(env!("CARGO_BIN_EXE_probatio"))
        .args(args)
        .current_dir(cwd)
        .env("PROBATIO_CACHE_DIR", &cache)
        .stdin(Stdio::null())
        .output()
        .expect("spawn probatio");
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let value = json::parse(&stdout).unwrap_or_else(|err| {
        panic!(
            "invalid json from probatio {args:?}: {err}\nstdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.code().unwrap_or(1), value)
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    git_util::git_output(dir, args).unwrap_or_else(|err| panic!("git {args:?}: {err}"))
}

fn init_repo(name: &str) -> common::TempDir {
    let dir = common::TempDir::new(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    git_ok(&dir, &["init", "-q", "-b", "main"]);
    git_ok(&dir, &["config", "user.email", "probatio@example.com"]);
    git_ok(&dir, &["config", "user.name", "probatio"]);
    git_ok(&dir, &["config", "core.autocrlf", "false"]);
    dir
}

#[test]
fn version_is_0_13_0_and_cargo_lock_has_zero_external_deps() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (code, value) = run_probatio(&["--version"], root);
    assert_eq!(code, 0);
    assert_eq!(value.get("summary").and_then(Value::as_str), Some("0.14.0"));
    let lock = fs::read_to_string(root.join("Cargo.lock")).unwrap();
    let pkg_count = lock
        .lines()
        .filter(|line| line.trim() == "[[package]]")
        .count();
    assert_eq!(
        pkg_count, 1,
        "Cargo.lock must contain strictly 1 package (zero external deps)"
    );
}

#[test]
fn baseline_honesty_rejects_zero_tests_and_reports_skips_unless_strict() {
    assert_eq!(
        judge_baseline(
            true,
            false,
            Some(0),
            "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n",
            ""
        ),
        Baseline::NoReport
    );
    // Passing suite with ignored/skipped tests is Green by default and UnexpectedSkips when strict.
    let cargo_skip = "running 2 tests\ntest ok_one ... ok\ntest slow_one ... ignored\ntest result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n";
    assert_eq!(
        judge_baseline(true, false, Some(0), cargo_skip, ""),
        Baseline::Green
    );
    assert_eq!(
        judge_baseline_strict(true, false, Some(0), cargo_skip, "", true),
        Baseline::UnexpectedSkips
    );
    assert_eq!(
        judge_baseline(true, false, Some(0), "?\texample/p\t[no test files]\n", ""),
        Baseline::NoReport
    );
    let go_skip = "=== RUN   TestOk\n--- PASS: TestOk (0.00s)\n=== RUN   TestGuard\n--- SKIP: TestGuard (0.00s)\nPASS\nok  \texample/p\t0.01s\n";
    assert_eq!(
        judge_baseline(true, false, Some(0), go_skip, ""),
        Baseline::Green
    );
    assert_eq!(
        judge_baseline_strict(true, false, Some(0), go_skip, "", true),
        Baseline::UnexpectedSkips
    );
    assert_eq!(
        judge_baseline(true, false, Some(0), "collected 0 items\n", ""),
        Baseline::NoReport
    );
    assert_eq!(
        judge_baseline(true, false, Some(0), "2 passed, 1 skipped in 0.05s\n", ""),
        Baseline::Green
    );
    assert_eq!(
        judge_baseline_strict(
            true,
            false,
            Some(0),
            "2 passed, 1 skipped in 0.05s\n",
            "",
            true
        ),
        Baseline::UnexpectedSkips
    );
    assert_eq!(
        judge_baseline(
            true,
            false,
            Some(0),
            "",
            "Tests:       1 skipped, 3 passed, 4 total\n"
        ),
        Baseline::Green
    );
    assert_eq!(
        judge_baseline_strict(
            true,
            false,
            Some(0),
            "",
            "Tests:       1 skipped, 3 passed, 4 total\n",
            true
        ),
        Baseline::UnexpectedSkips
    );
    assert_eq!(
        judge_baseline(
            true,
            false,
            Some(0),
            "",
            "No tests found, exiting with code 0\n"
        ),
        Baseline::NoReport
    );
}

#[test]
fn baseline_with_ignored_tests_is_mutated_by_default_and_refused_under_strict_skips() {
    let dir = init_repo("s2-skips-e2e");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("src/a.rs"),
        "pub fn ok(n: i32) -> bool {\n    n > 0\n}\n",
    )
    .unwrap();
    git_ok(&dir, &["add", "."]);
    git_ok(&dir, &["commit", "-q", "-m", "base"]);
    fs::write(
        dir.join("src/a.rs"),
        "pub fn ok(n: i32) -> bool {\n    n >= 1\n}\n",
    )
    .unwrap();

    // Fake cargo-like suite that passes 2 tests, ignores 1, and fails when mutated.
    let suite = "grep -q 'n >= 1' src/a.rs && { echo 'running 3 tests'; echo 'test fast_one ... ok'; echo 'test slow::ignored_case ... ignored'; echo 'test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out'; } || { echo 'test fast_one ... FAILED'; echo 'test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out'; exit 1; }";
    let out = dir.join(".probatio/skips-default");
    let (code, env) = run_probatio(
        &[
            "mutate",
            "diff",
            "--package",
            dir.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--suite-command",
            suite,
            "--no-confirm",
        ],
        &dir,
    );
    assert_eq!(code, 0, "{env:?}");
    assert_eq!(env.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(env.get("skipped").and_then(Value::as_int), Some(1));
    assert_eq!(
        env.get("skipped_tests")
            .map(json::stringify_compact)
            .as_deref(),
        Some(r#"["slow::ignored_case"]"#)
    );
    assert!(env.get("skipped_more").is_none());
    assert!(env.get("killed").and_then(Value::as_int).unwrap_or(0) > 0);

    // Same suite under --strict-skips refuses before mutating, and still reports skipped details.
    let out_strict = dir.join(".probatio/skips-strict");
    let (code_strict, env_strict) = run_probatio(
        &[
            "mutate",
            "diff",
            "--package",
            dir.to_str().unwrap(),
            "--out",
            out_strict.to_str().unwrap(),
            "--suite-command",
            suite,
            "--strict-skips",
            "--no-confirm",
        ],
        &dir,
    );
    assert_ne!(code_strict, 0, "{env_strict:?}");
    assert_eq!(env_strict.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(env_strict.get("skipped").and_then(Value::as_int), Some(1));
    let summary = env_strict
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(summary.contains("Nothing was mutated"), "{summary}");

    // `mutate patch --faults` and `--patch` must ALSO refuse 0-executed baselines (all ignored
    // or unmatched --tests filter) and write receipt.json with baseline_passed: false.
    let faults = r#"[{"file":"src/a.rs","line":2,"replacement":"    n > 999"}]"#;
    let zero_suite = "echo 'running 1 test'; echo 'test only_ignored ... ignored'; echo 'test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out'";
    let out_fault_zero = dir.join(".probatio/faults-zero");
    let (code_fz, env_fz) = run_probatio(
        &[
            "mutate",
            "patch",
            "--package",
            dir.to_str().unwrap(),
            "--out",
            out_fault_zero.to_str().unwrap(),
            "--faults",
            faults,
            "--suite-command",
            zero_suite,
            "--no-confirm",
        ],
        &dir,
    );
    assert_ne!(code_fz, 0, "{env_fz:?}");
    assert_eq!(env_fz.get("ok").and_then(Value::as_bool), Some(false));
    assert!(
        env_fz
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("ran 0 tests"),
        "{env_fz:?}"
    );
    let fz_receipt =
        json::parse(&fs::read_to_string(out_fault_zero.join("receipt.json")).unwrap()).unwrap();
    assert_eq!(
        fz_receipt.get("baseline_passed").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        fz_receipt.get("complete").and_then(Value::as_bool),
        Some(false)
    );

    let diff_text = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,3 +1,3 @@\n pub fn ok(n: i32) -> bool {\n-    n >= 1\n+    n > 999\n }\n";
    let diff_file = dir.join("seed.diff");
    fs::write(&diff_file, diff_text).unwrap();
    let (code_pz, env_pz) = run_probatio(
        &[
            "mutate",
            "patch",
            "--package",
            dir.to_str().unwrap(),
            "--patch",
            diff_file.to_str().unwrap(),
            "--suite-command",
            zero_suite,
            "--no-confirm",
        ],
        &dir,
    );
    assert_ne!(code_pz, 0, "{env_pz:?}");
    assert_eq!(env_pz.get("ok").and_then(Value::as_bool), Some(false));
    assert!(
        env_pz
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("ran 0 tests"),
        "{env_pz:?}"
    );

    // `mutate patch --faults` with passing + ignored tests succeeds and reports skipped_tests,
    // and refuses under --strict-skips.
    let out_fault_ok = dir.join(".probatio/faults-skip-ok");
    let (code_fo, env_fo) = run_probatio(
        &[
            "mutate",
            "patch",
            "--package",
            dir.to_str().unwrap(),
            "--out",
            out_fault_ok.to_str().unwrap(),
            "--faults",
            faults,
            "--suite-command",
            suite,
            "--no-confirm",
        ],
        &dir,
    );
    assert_eq!(code_fo, 0, "{env_fo:?}");
    assert_eq!(env_fo.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(env_fo.get("skipped").and_then(Value::as_int), Some(1));
    assert_eq!(
        env_fo
            .get("skipped_tests")
            .map(json::stringify_compact)
            .as_deref(),
        Some(r#"["slow::ignored_case"]"#)
    );
    let (code_fs, env_fs) = run_probatio(
        &[
            "mutate",
            "patch",
            "--package",
            dir.to_str().unwrap(),
            "--out",
            dir.join(".probatio/faults-skip-strict").to_str().unwrap(),
            "--faults",
            faults,
            "--suite-command",
            suite,
            "--strict-skips",
            "--no-confirm",
        ],
        &dir,
    );
    assert_ne!(code_fs, 0, "{env_fs:?}");
    assert_eq!(env_fs.get("ok").and_then(Value::as_bool), Some(false));

    // Per-fault 0-test filter when another fault in the same call runs a real test:
    // fault-1 runs `fast_one` (killed), fault-2 runs `nonexistent_xyz_999` (0 tests executed) ->
    // fault-2 MUST be `error` (not `survived`!).
    let mixed_suite = "case \"{tests}\" in *fast_one*) grep -q 'n >= 1' src/a.rs && { echo 'running 1 test'; echo 'test fast_one ... ok'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'; } || { echo 'test fast_one ... FAILED'; echo 'test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out'; exit 1; } ;; *) echo 'running 0 tests'; echo 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out' ;; esac";
    let mixed_faults = r#"[{"file":"src/a.rs","line":2,"replacement":"    n > 999","tests":["fast_one"]},{"file":"src/a.rs","line":2,"replacement":"    n > 888","tests":["nonexistent_xyz_999"]}]"#;
    let out_mixed = dir.join(".probatio/faults-mixed-zero");
    let (code_mx, env_mx) = run_probatio(
        &[
            "mutate",
            "patch",
            "--package",
            dir.to_str().unwrap(),
            "--out",
            out_mixed.to_str().unwrap(),
            "--faults",
            mixed_faults,
            "--suite-command",
            mixed_suite,
            "--no-confirm",
        ],
        &dir,
    );
    assert_eq!(code_mx, 0, "{env_mx:?}");
    assert_eq!(env_mx.get("survived").and_then(Value::as_int), Some(0));
    assert_eq!(env_mx.get("killed").and_then(Value::as_int), Some(1));
    assert_eq!(env_mx.get("notScored").and_then(Value::as_int), Some(1));
    let Some(Value::Array(mx_rows)) = env_mx.get("faults") else {
        panic!("missing faults array: {env_mx:?}");
    };
    let bad = mx_rows
        .iter()
        .find(|row| row.get("id").and_then(Value::as_str) == Some("fault-2"))
        .expect("fault-2 row");
    assert_eq!(
        bad.get("outcome").and_then(Value::as_str),
        Some("error"),
        "0-test per-fault filter must not score as survived: {bad:?}"
    );
    assert!(
        bad.get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("ran 0 tests"),
        "{bad:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_json_stamps_git_provenance_and_contract1_tool_ledger_end_to_end() {
    let dir = init_repo("s2-provenance");
    fs::create_dir_all(dir.join("pkg")).unwrap();
    fs::create_dir_all(dir.join("tests")).unwrap();
    fs::write(dir.join("pkg/__init__.py"), "").unwrap();
    fs::write(
        dir.join("pkg/guard.py"),
        "def allow(level: int) -> bool:\n    return level > 0\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/test_guard.py"),
        "import unittest\nfrom pkg.guard import allow\n\nclass T(unittest.TestCase):\n    def test_allow(self):\n        self.assertTrue(allow(2))\n        self.assertFalse(allow(0))\n",
    )
    .unwrap();
    git_ok(&dir, &["add", "."]);
    git_ok(&dir, &["commit", "-q", "-m", "base"]);

    // Make an uncommitted working-tree change so dirty git_tree != HEAD^{tree}.
    fs::write(
        dir.join("pkg/guard.py"),
        "def allow(level: int) -> bool:\n    return level >= 1\n",
    )
    .unwrap();
    let head = git_ok(&dir, &["rev-parse", "HEAD"]).trim().to_string();
    let head_tree = git_ok(&dir, &["rev-parse", "HEAD^{tree}"])
        .trim()
        .to_string();
    let index_before = fs::read(dir.join(".git/index")).unwrap();
    let out = dir.join(".probatio/s2-run");

    let (code, envelope) = run_probatio(
        &[
            "mutate",
            "diff",
            "--package",
            dir.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--suite-command",
            "python3 -m unittest discover -s tests",
            "--no-confirm",
        ],
        &dir,
    );
    assert_eq!(code, 0, "{envelope:?}");
    assert_eq!(envelope.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        fs::read(dir.join(".git/index")).unwrap(),
        index_before,
        "provenance must never mutate real .git/index"
    );

    // Check run/run.json provenance & Contract 1 tool_ledger.
    let run_json_path = out.join("run/run.json");
    assert!(run_json_path.is_file(), "run/run.json must exist");
    let run_json = json::parse(&fs::read_to_string(&run_json_path).unwrap()).unwrap();
    let commit = run_json
        .get("git_commit")
        .and_then(Value::as_str)
        .expect("git_commit");
    let tree = run_json
        .get("git_tree")
        .and_then(Value::as_str)
        .expect("git_tree");
    assert_eq!(commit, head);
    assert!(git_util::is_hex_oid(tree), "git_tree must be 40-char hex");
    assert_ne!(
        tree, head_tree,
        "dirty worktree git_tree must reflect uncommitted edit"
    );
    assert!(
        run_json
            .get("timestamp")
            .and_then(Value::as_int)
            .unwrap_or(0)
            > 0
    );

    let ledger_val = run_json.get("tool_ledger").expect("run.json tool_ledger");
    let ledger = tool_ledger::from_json_array(ledger_val);
    assert!(
        ledger
            .iter()
            .any(|entry| entry.status == ToolStatus::Pass && entry.tool.contains("unittest")),
        "{ledger:?}"
    );
    assert!(
        ledger
            .iter()
            .any(|entry| entry.tool == "unittest-trace" && entry.status == ToolStatus::Pass),
        "{ledger:?}"
    );
    assert!(
        envelope.get("tool_ledger").is_some(),
        "mutate_diff envelope must carry tool_ledger"
    );

    let receipt_path = out.join("receipt.json");
    assert!(receipt_path.is_file(), "out/receipt.json must exist");
    let receipt = json::parse(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
    assert_eq!(receipt.get("git_tree").and_then(Value::as_str), Some(tree));
    assert_eq!(receipt.get("complete").and_then(Value::as_bool), Some(true));
    assert_eq!(
        receipt.get("baseline_passed").and_then(Value::as_bool),
        Some(true)
    );
    assert!(receipt.get("killed").and_then(Value::as_int).unwrap_or(0) > 0);

    // Committing the exact working-tree change yields HEAD^{tree} == recorded git_tree.
    git_ok(&dir, &["add", "pkg/guard.py"]);
    git_ok(&dir, &["commit", "-q", "-m", "commit tested change"]);
    let committed_tree = git_ok(&dir, &["rev-parse", "HEAD^{tree}"])
        .trim()
        .to_string();
    assert_eq!(tree, committed_tree);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn three_way_survivor_triage_enforces_invariant_and_preserves_legacy_backcompat() {
    let dir = init_repo("s2-triage");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("src/a.rs"),
        "pub fn ok(n: u32) -> bool {\n    n > 0\n}\n",
    )
    .unwrap();
    let state = dir.join(".probatio");

    // Retired `wont-fix` is refused.
    let (code, refused) = run_probatio(
        &[
            "findings",
            "add",
            "--state",
            state.to_str().unwrap(),
            "--status",
            "wont-fix",
            "--id",
            "m1",
            "--reason",
            "not worth it",
        ],
        &dir,
    );
    assert_ne!(code, 0);
    assert_eq!(refused.get("ok").and_then(Value::as_bool), Some(false));

    // `proven_equivalent` without `--invariant` is refused.
    let (code, missing_inv) = run_probatio(
        &[
            "findings",
            "add",
            "--state",
            state.to_str().unwrap(),
            "--status",
            "proven_equivalent",
            "--id",
            "m1",
            "--reason",
            "equivalent boundary",
        ],
        &dir,
    );
    assert_ne!(code, 0);
    assert_eq!(missing_inv.get("ok").and_then(Value::as_bool), Some(false));

    // Generic fluff `--invariant` is refused.
    let (code, fluff) = run_probatio(
        &[
            "findings",
            "add",
            "--state",
            state.to_str().unwrap(),
            "--status",
            "proven_equivalent",
            "--id",
            "m1",
            "--reason",
            "equivalent boundary",
            "--invariant",
            "same behavior",
        ],
        &dir,
    );
    assert_ne!(code, 0);
    assert_eq!(fluff.get("ok").and_then(Value::as_bool), Some(false));

    // Substantive `--domain-proof` succeeds and records structured triage + invariant.
    let (code, ok_equiv) = run_probatio(
        &[
            "findings",
            "add",
            "--state",
            state.to_str().unwrap(),
            "--root",
            dir.to_str().unwrap(),
            "--status",
            "proven_equivalent",
            "--id",
            "m1",
            "--file",
            "src/a.rs",
            "--line",
            "2",
            "--reason",
            "unsigned domain equivalence",
            "--domain-proof",
            "n is u32 so n > 0 and n >= 1 partition the entire input domain identically",
        ],
        &dir,
    );
    assert_eq!(code, 0, "{ok_equiv:?}");
    assert_eq!(
        ok_equiv.get("triage").and_then(Value::as_str),
        Some("proven_equivalent")
    );
    assert!(ok_equiv.get("invariant").and_then(Value::as_str).is_some());

    // `missing_test` and `redundant_code` succeed without requiring `--invariant`.
    for (id, st) in [("m2", "missing_test"), ("m3", "redundant_code")] {
        let (code, res) = run_probatio(
            &[
                "findings",
                "add",
                "--state",
                state.to_str().unwrap(),
                "--status",
                st,
                "--id",
                id,
                "--reason",
                "triaged survivor",
            ],
            &dir,
        );
        assert_eq!(code, 0, "{res:?}");
        assert_eq!(res.get("triage").and_then(Value::as_str), Some(st));
    }

    // Legacy `findings.jsonl` line without `invariant` still loads cleanly into `equivalent::load`.
    let mut raw = fs::read_to_string(state.join("findings.jsonl")).unwrap();
    raw.push_str("{\"id\":\"m-legacy\",\"status\":\"equivalent\",\"reason\":\"old record\"}\n");
    fs::write(state.join("findings.jsonl"), raw).unwrap();
    let loaded = probatio::equivalent::load(&dir);
    let ids: Vec<&str> = loaded.iter().map(|r| r.id.as_str()).collect();
    assert!(ids.contains(&"m1") && ids.contains(&"m-legacy"), "{ids:?}");
    assert!(!ids.contains(&"m2") && !ids.contains(&"m3"), "{ids:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn polyglot_body_defaults_and_mcdc_operators_work_via_api_and_cli() {
    // Polyglot body-to-default across all 6 languages.
    assert!(
        !operators::body_defaults("a.rs", "fn f(x: u32) -> bool {\n    x > 0\n}\n", &[2])
            .is_empty()
    );
    assert!(
        !operators::body_defaults("a.py", "def f(x: int) -> bool:\n    return x > 0\n", &[2])
            .is_empty()
    );
    assert!(!operators::body_defaults(
        "a.ts",
        "export function f(x: number): boolean {\n  return x > 0;\n}\n",
        &[2]
    )
    .is_empty());
    assert!(
        !operators::body_defaults("a.js", "function f(x) {\n  return x > 0;\n}\n", &[2]).is_empty()
    );
    assert!(!operators::body_defaults(
        "a.go",
        "package p\nfunc f(x int) bool {\n  return x > 0\n}\n",
        &[3]
    )
    .is_empty());
    assert!(!operators::body_defaults(
        "A.java",
        "class A {\n  boolean f(int x) { return x > 0; }\n}\n",
        &[2]
    )
    .is_empty());
    assert!(!operators::body_defaults(
        "A.cs",
        "class A {\n  bool F(int x) { return x > 0; }\n}\n",
        &[2]
    )
    .is_empty());
    assert!(
        operators::body_defaults("a.py", "def f(x):\n    return x\n", &[2])
            .iter()
            .all(|m| m.op == BODY_DEFAULT)
    );

    // MC/DC sub-clause isolation via CLI `mutate generate --operators mcdc`.
    let dir = init_repo("s2-mcdc");
    fs::create_dir_all(dir.join("src")).unwrap();
    let guard = "pub fn auth_guard(is_admin: bool, has_lock: bool) -> bool {\n    is_admin && has_lock\n}\n";
    fs::write(dir.join("src/auth.rs"), guard).unwrap();
    let out_core = dir.join("out-core");
    let out_mcdc = dir.join("out-mcdc");

    let (code, core_env) = run_probatio(
        &[
            "mutate",
            "generate",
            "--package",
            dir.to_str().unwrap(),
            "--out",
            out_core.to_str().unwrap(),
            "--working-tree",
        ],
        &dir,
    );
    assert_eq!(code, 0, "{core_env:?}");
    let core_count = core_env.get("mutantCount").and_then(Value::as_int).unwrap();
    assert_eq!(core_count, 1, "core keeps only && -> ||");

    let (code, mcdc_env) = run_probatio(
        &[
            "mutate",
            "generate",
            "--package",
            dir.to_str().unwrap(),
            "--out",
            out_mcdc.to_str().unwrap(),
            "--working-tree",
            "--operators",
            "mcdc",
        ],
        &dir,
    );
    assert_eq!(code, 0, "{mcdc_env:?}");
    assert_eq!(
        mcdc_env.get("operators").and_then(Value::as_str),
        Some("mcdc")
    );
    let mcdc_count = mcdc_env.get("mutantCount").and_then(Value::as_int).unwrap();
    assert_eq!(
        mcdc_count, 5,
        "core (1) + 4 MC/DC sub-clause isolation mutants"
    );
    let scan = operators::scan_set("src/auth.rs", guard, OperatorSet::Mcdc);
    assert!(scan.iter().any(|m| m.op == "mcdc-clause-true"));
    assert!(scan.iter().any(|m| m.op == "mcdc-clause-false"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mcdc_cli_handles_utf8_identifiers_and_strings_across_python_rust_ts_go() {
    let dir = init_repo("s2-mcdc-utf8");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("src/check.py"),
        "def ok(café, b):\n    return café and b\n",
    )
    .unwrap();
    fs::write(
        dir.join("src/check.rs"),
        "pub fn ok(café_flag: bool, name: &str) -> bool {\n    café_flag && name == \"héllo && 🚀\"\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("src/check.ts"),
        "export function ok(café: boolean, b: boolean): boolean {\n  const msg = `café ${b}`;\n  return café && msg !== \"naïve\";\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("src/check.go"),
        "package p\nfunc ok(café bool, b string) bool {\n\treturn café && b == \"日本語\"\n}\n",
    )
    .unwrap();
    let out = dir.join("out-utf8");
    let (code, env) = run_probatio(
        &[
            "mutate",
            "generate",
            "--package",
            dir.to_str().unwrap(),
            "--src",
            "src",
            "--working-tree",
            "--operators",
            "mcdc",
            "--out",
            out.to_str().unwrap(),
        ],
        &dir,
    );
    assert_eq!(code, 0, "{env:?}");
    assert_eq!(env.get("ok").and_then(Value::as_bool), Some(true));
    let manifest = fs::read_to_string(out.join("mutants.json")).unwrap();
    for file in [
        "src/check.py",
        "src/check.rs",
        "src/check.ts",
        "src/check.go",
    ] {
        assert!(
            manifest.contains(file),
            "expected MC/DC mutants for {file} in {manifest}"
        );
    }
    assert!(manifest.contains("mcdc-clause-true"), "{manifest}");
    assert!(manifest.contains("mcdc-clause-false"), "{manifest}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn diff_suppression_guard_blocks_weakened_tests_before_mutation() {
    let dir = init_repo("s2-supp");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join("tests")).unwrap();
    fs::write(
        dir.join("src/guard.rs"),
        "pub fn ok(n: u32) -> bool {\n    n > 0\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/guard_test.rs"),
        "#[test]\nfn holds() {\n    assert_eq!(1, 1);\n    assert!(true);\n}\n",
    )
    .unwrap();
    git_ok(&dir, &["add", "."]);
    git_ok(&dir, &["commit", "-q", "-m", "base"]);

    // Edit source AND weaken test (add #[ignore] and delete assert_eq!).
    fs::write(
        dir.join("src/guard.rs"),
        "pub fn ok(n: u32) -> bool {\n    n >= 1\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/guard_test.rs"),
        "#[test]\n#[ignore]\nfn holds() {\n    assert!(true);\n}\n",
    )
    .unwrap();

    let (code, blocked) = run_probatio(
        &[
            "mutate",
            "diff",
            "--package",
            dir.to_str().unwrap(),
            "--check-suppressions",
        ],
        &dir,
    );
    assert_ne!(code, 0);
    assert_eq!(blocked.get("ok").and_then(Value::as_bool), Some(false));
    let summary = blocked.get("summary").and_then(Value::as_str).unwrap();
    assert!(summary.contains("Nothing was mutated"), "{summary}");
    let supp = blocked.get("suppressions").unwrap();
    let supp_json = json::stringify_compact(supp);
    assert!(supp_json.contains("added_skip"), "{supp_json}");
    assert!(supp_json.contains("deleted_assertion"), "{supp_json}");
    let ledger = tool_ledger::from_json_array(blocked.get("tool_ledger").unwrap());
    assert!(ledger
        .iter()
        .any(|e| e.tool == "diff_suppression_guard" && e.status == ToolStatus::Fail));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn diff_suppression_guard_catches_whitespace_case_and_same_line_multi_hits() {
    let dir = init_repo("s2-supp-adv");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join("tests")).unwrap();
    fs::write(
        dir.join("src/guard.rs"),
        "pub fn ok(n: u32) -> bool {\n    n > 0\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/guard_test.rs"),
        "#[test]\nfn holds() {\n    assert!(true);\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/test_py.py"),
        "def test_ok():\n    assert True\n",
    )
    .unwrap();
    git_ok(&dir, &["add", "."]);
    git_ok(&dir, &["commit", "-q", "-m", "base"]);

    fs::write(
        dir.join("tests/guard_test.rs"),
        "#[test]\n#[ ignore ] #[ allow(dead_code) ] // GITLEAKS:ALLOW\nfn holds() {\n    assert!(true);\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/test_py.py"),
        "def test_ok():\n    x = 1  # NOQA  # TYPE: IGNORE\n    assert x == 1\n",
    )
    .unwrap();

    let (code, blocked) = run_probatio(
        &[
            "mutate",
            "diff",
            "--package",
            dir.to_str().unwrap(),
            "--check-suppressions",
        ],
        &dir,
    );
    assert_ne!(code, 0, "{blocked:?}");
    assert_eq!(blocked.get("ok").and_then(Value::as_bool), Some(false));
    let supp_json = json::stringify_compact(blocked.get("suppressions").unwrap());
    for expected in [
        "#[ignore]",
        "#[allow(",
        "gitleaks:allow",
        "# noqa",
        "# type: ignore",
    ] {
        assert!(
            supp_json.contains(expected),
            "missing pattern {expected} in {supp_json}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mcp_server_reports_0_13_0_and_preserves_all_tools_within_budget() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_probatio"))
        .arg("mcp")
        .current_dir(root)
        .env_remove("PROBATIO_TOOLS")
        .env_remove("PROBATIO_DISABLE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn probatio mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05","capabilities":{{}},"clientInfo":{{"name":"s2","version":"0"}}}}}}"#
    )
    .unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut init_line = String::new();
    stdout.read_line(&mut init_line).unwrap();
    let init = json::parse(init_line.trim()).unwrap();
    assert_eq!(
        init.get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|s| s.get("version"))
            .and_then(Value::as_str),
        Some("0.14.0")
    );

    let mut list_line = String::new();
    stdout.read_line(&mut list_line).unwrap();
    let list = json::parse(list_line.trim()).unwrap();
    let tools = list
        .get("result")
        .and_then(|r| r.get("tools"))
        .expect("tools");
    let serialized = json::stringify_compact(tools);
    // Cap accounts for the shared standalone convention properties (`project_root`,
    // `allow_home_root`, `verbose`) across the 6 core tools plus `tests_from_chisel` / `chisel_impact_json`.
    assert!(
        serialized.len() < 15_500,
        "tools/list {} B",
        serialized.len()
    );
    for required in [
        "mutate_diff",
        "mutate_patch",
        "mutate_generate",
        "mutate_run",
        "mutate_tally",
        "job_status",
        "cancel_job",
        "schema",
        "probatio",
    ] {
        assert!(
            serialized.contains(&format!(r#""name":"{required}""#)),
            "missing tool {required}"
        );
    }
    assert!(serialized.contains("check_suppressions"));

    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
}
