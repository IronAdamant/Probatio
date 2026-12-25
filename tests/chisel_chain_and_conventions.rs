//! Integration tests for Probatio Velum v0.3.6 Shared Standalone Conventions,
//! Law G4 `velum::git_union` denominator accounting, and the Field Review P2
//! chained `chisel -> probatio` diff-scoped mutation workflow.

use probatio::json::{self, Value};
use probatio::mcp::{argv_of_call, Surface};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_repo(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("probatio-chain-{label}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "user.email", "test@example.com"]);
    git(&dir, &["config", "user.name", "Test"]);
    git(&dir, &["config", "core.autocrlf", "false"]);
    dir
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run_probatio(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_probatio"))
        .args(args)
        .current_dir(dir)
        .env_remove("PROBATIO_DIR")
        .output()
        .unwrap()
}

fn parse_stdout(out: &Output) -> Value {
    let s = String::from_utf8_lossy(&out.stdout);
    json::parse(s.trim()).unwrap_or_else(|e| {
        panic!(
            "bad json ({e}): stdout={s:?} stderr={:?}",
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn python_bin() -> &'static str {
    for bin in ["python3", "python"] {
        if Command::new(bin)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return bin;
        }
    }
    "python"
}

#[test]
fn shared_conventions_home_refusal_project_root_and_ready_five_state_health() {
    let repo = temp_repo("conventions");
    fs::create_dir_all(repo.join("src/nested")).unwrap();
    fs::write(
        repo.join("src/calc.py"),
        "def is_pos(x):\n    return x > 0\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    // 1. ready --json on fresh repo emits health = READY_EMPTY (never PASS).
    let r1 = run_probatio(
        &repo,
        &[
            "ready",
            "--project-root",
            &repo.join("src/nested").to_string_lossy(),
            "--json",
        ],
    );
    assert_eq!(r1.status.code(), Some(0));
    let j1 = parse_stdout(&r1);
    assert_eq!(j1.get("ready").and_then(Value::as_bool), Some(true));
    assert_eq!(
        j1.get("health").and_then(Value::as_str),
        Some("READY_EMPTY")
    );

    // 2. Hard-refusal of $HOME on ready, CLI mutate diff --project-root, and MCP project_root.
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap();
    let r_home = run_probatio(&repo, &["ready", "--project-root", &home, "--json"]);
    assert_eq!(r_home.status.code(), Some(1));
    let jh = parse_stdout(&r_home);
    assert_eq!(jh.get("ready").and_then(Value::as_bool), Some(false));
    assert_eq!(jh.get("health").and_then(Value::as_str), Some("ERROR"));

    let diff_home = run_probatio(&repo, &["mutate", "diff", "--project-root", &home]);
    assert_eq!(diff_home.status.code(), Some(1));
    let dh = parse_stdout(&diff_home);
    assert_eq!(dh.get("ok").and_then(Value::as_bool), Some(false));

    let mcp_call = json::parse(&format!(
        r#"{{"name":"mutate_diff","arguments":{{"project_root":{}}}}}"#,
        json::stringify_compact(&Value::String(home))
    ))
    .unwrap();
    let mcp_err = argv_of_call(Some(&mcp_call), &Surface::all()).unwrap_err();
    assert!(
        mcp_err.to_ascii_lowercase().contains("home"),
        "expected home refusal, got: {mcp_err}"
    );

    // 3. Run a real mutate diff via --project-root <nested>; ready transitions to READY.
    fs::write(
        repo.join("src/calc.py"),
        "def is_pos(x):\n    return x >= 0\n",
    )
    .unwrap();
    let diff = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--project-root",
            &repo.join("src/nested").to_string_lossy(),
            "--suite-command",
            "echo ok",
            "--no-confirm",
        ],
    );
    assert_eq!(
        diff.status.code(),
        Some(0),
        "stdout={}",
        String::from_utf8_lossy(&diff.stdout)
    );
    let dj = parse_stdout(&diff);
    assert_eq!(dj.get("ok").and_then(Value::as_bool), Some(true));

    let r2 = run_probatio(
        &repo,
        &["ready", "--project-root", &repo.to_string_lossy(), "--json"],
    );
    assert_eq!(r2.status.code(), Some(0));
    let j2 = parse_stdout(&r2);
    assert_eq!(j2.get("health").and_then(Value::as_str), Some("READY"));

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn law_g4_denominator_untracked_discovery_and_fail_closed_zero_tests() {
    let repo = temp_repo("g4-denom");
    fs::write(repo.join("src/base.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    // Untracked source file (discovered via velum::git_union) is included in changed lines & accounting.
    fs::write(
        repo.join("src/new file.py"),
        "def guard(n):\n    return n >= 5\n",
    )
    .unwrap();

    let ok_out = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--suite-command",
            "echo ok",
            "--no-confirm",
        ],
    );
    assert_eq!(
        ok_out.status.code(),
        Some(0),
        "stdout={}",
        String::from_utf8_lossy(&ok_out.stdout)
    );
    let oj = parse_stdout(&ok_out);
    assert_eq!(oj.get("ok").and_then(Value::as_bool), Some(true));
    assert!(
        oj.get("scanned_file_count")
            .and_then(Value::as_int)
            .unwrap_or(0)
            >= 2
    );
    assert_eq!(
        oj.get("skipped_file_count").and_then(Value::as_int),
        Some(0)
    );
    assert_eq!(
        oj.get("subprocess_exit_code").and_then(Value::as_int),
        Some(0)
    );
    assert!(oj.get("denominator").is_some());
    assert!(oj.get("changedLines").and_then(Value::as_int).unwrap_or(0) >= 2);

    // Fail-closed on 0 executed tests (runner reports 0 ran) or non-zero exit code.
    let zero_out = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--suite-command",
            "echo \"running 0 tests\"",
            "--no-confirm",
        ],
    );
    assert_eq!(zero_out.status.code(), Some(1));
    let zj = parse_stdout(&zero_out);
    assert_eq!(zj.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        zj.get("subprocess_exit_code").and_then(Value::as_int),
        Some(1)
    );

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn chained_chisel_to_probatio_runs_only_impacted_tests_and_kills_mutants() {
    let py = python_bin();
    if Command::new(py).arg("--version").output().is_err() {
        return;
    }
    let repo = temp_repo("chisel-chain");
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::write(
        repo.join("src/math_ops.py"),
        "def is_valid(n):\n    return n > 10\n",
    )
    .unwrap();
    // Two unittest test cases:
    // - test_valid_boundary tests `is_valid` and kills mutants on line 2.
    // - test_unrelated_explodes ALWAYS FAILS — proving Probatio NEVER runs unselected tests!
    fs::write(
        repo.join("tests/test_math.py"),
        r#"import sys, os, unittest
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))
from math_ops import is_valid

class TestMath(unittest.TestCase):
    def test_valid_boundary(self):
        self.assertFalse(is_valid(9))
        self.assertFalse(is_valid(10))
        self.assertTrue(is_valid(11))

    def test_unrelated_explodes(self):
        self.fail("unrelated workspace test must NOT run under Chisel scoping")
"#,
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    // Edit line 2: `n > 10` -> `n > 10` (change boundary to trigger diff mutant on line 2).
    fs::write(
        repo.join("src/math_ops.py"),
        "def is_valid(n):\n    return n >= 11\n",
    )
    .unwrap();

    // 1. Explicit `--chisel-tests` narrows unittest strictly to `test_valid_boundary`.
    let suite_tpl = format!("{py} -m unittest {{tests}}");
    let out1 = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--suite-command",
            &suite_tpl,
            "--chisel-tests",
            "tests/test_math.py:TestMath.test_valid_boundary",
            "--no-confirm",
        ],
    );
    assert_eq!(
        out1.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    let j1 = parse_stdout(&out1);
    assert_eq!(j1.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(j1.get("chiselScoped").and_then(Value::as_bool), Some(true));
    assert!(
        j1.get("killed").and_then(Value::as_int).unwrap_or(0) >= 1,
        "expected impacted test to kill changed-line mutant: {}",
        json::stringify_compact(&j1)
    );
    assert_eq!(j1.get("survived").and_then(Value::as_int), Some(0));

    // 2. `--chisel-impact-json` matching real `chisel diff-impact --json` (`run[]` + `items[]`).
    let impact_path = repo.join("chisel-impact.json");
    let impact_json = format!(
        r#"{{"run":["{py} -m unittest tests.test_math.TestMath.test_valid_boundary"],"items":[{{"test_id":"tests/test_math.py:TestMath.test_valid_boundary","score":1.0}}]}}"#
    );
    fs::write(&impact_path, &impact_json).unwrap();

    let out2 = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--chisel-impact-json",
            &impact_path.to_string_lossy(),
            "--no-confirm",
        ],
    );
    assert_eq!(
        out2.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    let j2 = parse_stdout(&out2);
    assert_eq!(j2.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(j2.get("chiselScoped").and_then(Value::as_bool), Some(true));
    assert!(j2.get("killed").and_then(Value::as_int).unwrap_or(0) >= 1);

    // 3. MCP `mutate_diff` accepts `tests_from_chisel`, inline `chisel_impact_json` object, and `verbose`.
    let mcp_req = json::parse(
        r#"{"name":"mutate_diff","arguments":{"package":"p","out":"o","tests_from_chisel":["tests/a.rs:test_one"],"chisel_impact_json":{"run":["cargo test --test a test_one"]},"verbose":true}}"#,
    )
    .unwrap();
    let (argv, _) = argv_of_call(Some(&mcp_req), &Surface::all()).unwrap();
    assert!(argv.contains(&"--chisel-tests".to_string()));
    assert!(argv.contains(&"tests/a.rs:test_one".to_string()));
    assert!(argv.iter().any(|a| a.starts_with("--chisel-impact-json=")));
    assert!(argv.contains(&"--verbose".to_string()));

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn compact_default_caps_large_envelope_and_verbose_returns_full() {
    let repo = temp_repo("compact");
    fs::write(repo.join("src/many.py"), "def base(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let mut body = String::from("def base(x):\n    return x > 0\n");
    for idx in 0..18 {
        body.push_str(&format!(
            "def long_business_logic_validation_function_number_{idx:02}(val):\n    return val >= {idx} and val < {}\n",
            idx + 100
        ));
    }
    fs::write(repo.join("src/many.py"), body).unwrap();

    let compact = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--suite-command",
            "echo ok",
            "--no-confirm",
        ],
    );
    assert_eq!(compact.status.code(), Some(0));
    let compact_s = String::from_utf8_lossy(&compact.stdout);
    assert!(
        compact_s.len() <= 4096,
        "compact CLI envelope exceeded 4KB: {}",
        compact_s.len()
    );
    let cj = parse_stdout(&compact);
    assert!(cj.get("ok").and_then(Value::as_bool) == Some(true));

    let verbose = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--suite-command",
            "echo ok",
            "--no-confirm",
            "--verbose",
        ],
    );
    assert_eq!(verbose.status.code(), Some(0));
    let verbose_s = String::from_utf8_lossy(&verbose.stdout);
    assert!(
        verbose_s.len() > compact_s.len(),
        "verbose ({}) should exceed compact ({})",
        verbose_s.len(),
        compact_s.len()
    );

    let _ = fs::remove_dir_all(&repo);
}
