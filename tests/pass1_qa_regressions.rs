//! Pass #1 Adversarial QA regression tests for Probatio (all 3 P0, 3 P1, 1 P2 defects).

use probatio::json::{self, Value};
use probatio::suppressions;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_repo(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("probatio-p1qa-{label}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "user.email", "test@example.com"]);
    git(&dir, &["config", "user.name", "Test"]);
    git(&dir, &["config", "core.autocrlf", "false"]);
    dir
}

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).into_owned()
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

fn run_mcp(dir: &Path, payload: &[u8]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_probatio"))
        .arg("mcp")
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(payload).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "MCP crashed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| json::parse(l).unwrap())
        .collect()
}

fn err_code(v: &Value) -> Option<i64> {
    v.get("error")
        .and_then(|e| e.get("code"))
        .and_then(Value::as_int)
}

fn python_bin() -> &'static str {
    ["python3", "python"]
        .into_iter()
        .find(|b| {
            Command::new(b)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
        .unwrap_or("python")
}

#[test]
fn p0_ready_utf8_truncation_never_panics_on_multibyte_boundary() {
    let repo = temp_repo("utf8-ready");
    // Construct a path whose error message hits byte 159 right inside multi-byte `🦀`.
    for pad in 70..135 {
        let candidate = format!("C:\\{}\\🦀🦀🦀:ads", "a".repeat(pad));
        let out = run_probatio(&repo, &["ready", "--json", "--project-root", &candidate]);
        assert_eq!(
            out.status.code(),
            Some(1),
            "pad={pad} panicked or wrong rc: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let j = parse_stdout(&out);
        assert_eq!(j.get("health").and_then(Value::as_str), Some("ERROR"));
        assert_eq!(j.get("ready").and_then(Value::as_bool), Some(false));
    }
    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn p0_json_parser_bounds_nesting_depth_in_cli_and_mcp_without_stack_overflow() {
    let deep_arr = format!("{}{}", "[".repeat(20_000), "]".repeat(20_000));
    let deep_obj = format!("{}1{}", "{\"a\":".repeat(20_000), "}".repeat(20_000));
    assert!(json::parse(&deep_arr).is_err());
    assert!(json::parse(&deep_obj).is_err());

    let repo = temp_repo("deep-json");
    fs::write(repo.join("src/calc.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    fs::write(repo.join("src/calc.py"), "def f(x):\n    return x >= 0\n").unwrap();
    let deep_file = repo.join("deep.json");
    fs::write(&deep_file, &deep_arr).unwrap();
    let out = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--chisel-impact-json",
            &deep_file.to_string_lossy(),
            "--estimate",
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        parse_stdout(&out).get("ok").and_then(Value::as_bool),
        Some(false)
    );

    let mcp_input = format!("{deep_obj}\n{{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}}\n");
    let replies = run_mcp(&repo, mcp_input.as_bytes());
    assert_eq!(replies.len(), 2);
    assert_eq!(err_code(&replies[0]), Some(-32700));
    assert_eq!(replies[1].get("id").and_then(Value::as_int), Some(7));

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn p0_mutate_diff_scratch_baseline_never_dirties_live_user_worktree() {
    let py = python_bin();
    if Command::new(py).arg("--version").output().is_err() {
        return;
    }
    let repo = temp_repo("scratch-baseline");
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::write(
        repo.join("src/calc.py"),
        "def is_pos(x):\n    return x > 0\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/test_calc.py"),
        "import sys, os, unittest\nsys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', 'src'))\nfrom calc import is_pos\nclass TestCalc(unittest.TestCase):\n    def test_pos(self):\n        self.assertTrue(is_pos(1))\n        self.assertFalse(is_pos(0))\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    fs::write(
        repo.join("src/calc.py"),
        "def is_pos(x):\n    return x >= 1\n",
    )
    .unwrap();
    let before = git(&repo, &["status", "--porcelain"]);
    let out_dir = repo
        .parent()
        .unwrap()
        .join(format!("probatio-p1qa-scratch-out-{}", std::process::id()));
    let _ = fs::remove_dir_all(&out_dir);
    let suite = format!("{py} -m unittest discover -s tests");
    let run = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--out",
            &out_dir.to_string_lossy(),
            "--suite-command",
            &suite,
            "--chisel-tests",
            "tests/test_calc.py:TestCalc.test_pos",
            "--no-confirm",
        ],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let after = git(&repo, &["status", "--porcelain"]);
    assert_eq!(
        before, after,
        "live worktree dirtied: {before:?} -> {after:?}"
    );
    assert!(!repo.join("src/__pycache__").exists());
    assert!(!repo.join("tests/__pycache__").exists());

    let _ = fs::remove_dir_all(&out_dir);
    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn p1_mcp_survives_invalid_utf8_malformed_json_and_batches() {
    let repo = temp_repo("mcp-utf8");
    let mut payload = Vec::new();
    payload.extend_from_slice(b"\xff\xfe\x00bad-utf8\n");
    payload.extend_from_slice(b"not json at all\n");
    payload.extend_from_slice(b"[1,2,3]\n");
    payload.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\"}\n");
    let replies = run_mcp(&repo, &payload);
    assert_eq!(replies.len(), 4);
    assert_eq!(err_code(&replies[0]), Some(-32700));
    assert_eq!(err_code(&replies[1]), Some(-32700));
    assert_eq!(err_code(&replies[2]), Some(-32600));
    assert_eq!(replies[3].get("id").and_then(Value::as_int), Some(99));
    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn p1_zero_tests_unittest_and_bogus_chisel_impact_json_fail_closed() {
    let py = python_bin();
    if Command::new(py).arg("--version").output().is_err() {
        return;
    }
    let repo = temp_repo("zero-tests");
    fs::write(
        repo.join("src/calc.py"),
        "def is_pos(x):\n    return x > 0\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    fs::write(
        repo.join("src/calc.py"),
        "def is_pos(x):\n    return x >= 0\n",
    )
    .unwrap();
    let pkg = repo.to_string_lossy().into_owned();

    // Repro A: unittest `Ran 0 tests` MUST fail closed.
    let zero_ut_cmd =
        format!("{py} -c \"import sys; sys.stderr.write('Ran 0 tests in 0.000s\\n\\nOK\\n')\"");
    let out_a = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &pkg,
            "--suite-command",
            &zero_ut_cmd,
            "--no-confirm",
        ],
    );
    assert_eq!(out_a.status.code(), Some(1));
    assert_eq!(
        parse_stdout(&out_a).get("ok").and_then(Value::as_bool),
        Some(false)
    );

    // Repro B + C: non-runner command in `run[]`, empty `{}`, and `{"bogus":true}` MUST fail closed.
    for payload in [
        r#"{"run":["python -c \"print('ok')\""]}"#,
        "{}",
        r#"{"bogus":true}"#,
    ] {
        let out = run_probatio(
            &repo,
            &[
                "mutate",
                "diff",
                "--package",
                &pkg,
                "--chisel-impact-json",
                payload,
                "--no-confirm",
            ],
        );
        assert_eq!(
            out.status.code(),
            Some(1),
            "payload={payload} stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert_eq!(
            parse_stdout(&out).get("ok").and_then(Value::as_bool),
            Some(false)
        );
    }
    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn p1_check_suppressions_catches_cfg_attr_ignore_untracked_tests_and_baseline_cases() {
    let repo = temp_repo("supp-cfg-attr");
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn f(x: i32) -> bool { x > 0 }\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/t.rs"),
        "#[test]\nfn t1() { assert!(true); }\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    fs::write(
        repo.join("src/lib.rs"),
        "pub fn f(x: i32) -> bool { x >= 0 }\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/t.rs"),
        "#[cfg_attr(all(), ignore)]\n#[test]\nfn t1() { assert!(true); }\n",
    )
    .unwrap();
    let pkg = repo.to_string_lossy().into_owned();
    let args = [
        "mutate",
        "diff",
        "--package",
        &pkg,
        "--check-suppressions",
        "--estimate",
        "--suite-command",
        "echo ok",
    ];
    let out = run_probatio(&repo, &args);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        parse_stdout(&out).get("ok").and_then(Value::as_bool),
        Some(false)
    );

    // Untracked test file containing `#[cfg_attr(all(), ignore)]` also fails `--check-suppressions`.
    git(&repo, &["checkout", "--", "tests/t.rs"]);
    fs::write(
        repo.join("tests/untracked_t.rs"),
        "#[cfg_attr(all(), ignore)]\n#[test]\nfn t2() { assert!(true); }\n",
    )
    .unwrap();
    let out_u = run_probatio(&repo, &args);
    assert_eq!(out_u.status.code(), Some(1));
    assert_eq!(
        parse_stdout(&out_u).get("ok").and_then(Value::as_bool),
        Some(false)
    );

    // Migrated unit coverage from src/suppressions.rs (keeps src/suppressions.rs <500 LOC).
    let diff = "\
diff --git a/tests/guard_test.rs b/tests/guard_test.rs
--- a/tests/guard_test.rs
+++ b/tests/guard_test.rs
@@ -1,0 +2,5 @@
+#[ ignore ]
+#[ allow(dead_code) ]
+#[cfg_attr(all(), ignore)]
+#[cfg_attr(unix, allow(unused))]
+#[ignore_custom]
";
    let hits = suppressions::scan_diff(&repo, diff);
    assert!(hits.iter().any(|h| h.line == 2 && h.pattern == "#[ignore]"));
    assert!(hits.iter().any(|h| h.line == 3 && h.pattern == "#[allow("));
    assert!(hits.iter().any(|h| h.line == 4 && h.pattern == "#[ignore]"));
    assert!(hits.iter().any(|h| h.line == 5 && h.pattern == "#[allow("));
    assert!(
        !hits.iter().any(|h| h.line == 6),
        "unrelated attr matched: {hits:?}"
    );

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn p2_ready_reports_error_on_corrupted_probatio_diff_artifacts() {
    for fname in ["survivors.json", "cost.json", "plan.json"] {
        let repo = temp_repo(&format!("corrupt-ready-{fname}"));
        fs::write(repo.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let diff_dir = repo.join(".probatio/diff");
        fs::create_dir_all(&diff_dir).unwrap();
        fs::write(diff_dir.join(fname), b"\xff\xfe{not valid json").unwrap();

        let out = run_probatio(&repo, &["ready", "--json"]);
        assert_eq!(
            out.status.code(),
            Some(1),
            "corrupt {fname} should exit 1: stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        let j = parse_stdout(&out);
        assert_eq!(j.get("ready").and_then(Value::as_bool), Some(false));
        assert_eq!(j.get("health").and_then(Value::as_str), Some("ERROR"));
        let _ = fs::remove_dir_all(&repo);
    }
}
