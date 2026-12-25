//! Meta-Adversarial Review #1 (`MR1-17`, `MR1-18`) regression tests for Probatio.

use probatio::chisel_chain;
use probatio::json::{self, Value};
use probatio::mcp::{argv_of_call, Surface};
use probatio::suppressions;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_repo(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("probatio-mr1-{label}-{}-{n}", std::process::id()));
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

#[test]
fn mr1_17_runner_command_injection_device_paths_ads_and_mcp_confinement_rejected() {
    // (a) Shell metacharacters (&, \n, \r, >, <) and inline-eval flags (-e, --eval, -c) rejected.
    let bad_cmds = [
        r#"{"run":["pytest & echo Ran 1 test in 0.001s & echo OK"]}"#,
        r#"{"run":["pytest\necho OK"]}"#,
        r#"{"run":["pytest\recho OK"]}"#,
        r#"{"run":["pytest > fake.out"]}"#,
        r#"{"run":["pytest < in.txt"]}"#,
        r#"{"run":["node --test -e \"console.log('1..1\\nok 1 - fake')\""]}"#,
        r#"{"run":["node --test --eval=\"console.log('ok')\""]}"#,
        r#"{"run":["node --test --eval \"console.log('ok')\""]}"#,
        r#"{"run":["node --test -p \"1\""]}"#,
        r#"{"run":["pytest -c evil.ini"]}"#,
        r#"{"run":["python -m unittest -c \"print('ok')\""]}"#,
    ];
    for payload in bad_cmds {
        let err = chisel_chain::parse_chisel_selection(&[], Some(payload)).unwrap_err();
        assert!(
            err.contains("refused unrecognized or non-test-runner command"),
            "payload {payload} should be refused, got: {err}"
        );
    }

    // Legitimate narrow commands still pass.
    for ok_payload in [
        r#"{"run":["cargo test --test it test_foo"]}"#,
        r#"{"run":["pytest tests/test_a.py::test_x"]}"#,
        r#"{"run":["node --test tests/math.test.js"]}"#,
        r#"{"run":["python3 -m unittest tests.test_a.TestX.test_y"]}"#,
    ] {
        assert!(
            chisel_chain::parse_chisel_selection(&[], Some(ok_payload)).is_ok(),
            "legitimate payload failed: {ok_payload}"
        );
    }

    // (b) Lexical Windows device paths and NTFS ADS rejected immediately (no hang!).
    let repo = temp_repo("mr1-17-paths");
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    for bad_path in [
        r"\\?\CON",
        "//?/CON",
        "CON",
        "NUL",
        "CONIN$",
        "CONOUT$",
        "CLOCK$",
        r"\\.\PhysicalDrive0",
        r"C:\tmp\evil.json:stream",
        "impact.json:ads",
    ] {
        assert!(
            chisel_chain::parse_chisel_selection_in(&[], Some(bad_path), Some(&repo)).is_err(),
            "impact path {bad_path:?} was accepted"
        );
        assert!(
            chisel_chain::parse_chisel_selection_in(&[bad_path.to_string()], None, Some(&repo))
                .is_err(),
            "tests path {bad_path:?} was accepted"
        );
    }

    // Valid test node IDs with `:` / `::` MUST still work!
    let ok_ids = chisel_chain::parse_chisel_selection_in(
        &[
            "tests/test_math.py:TestMath.test_valid".into(),
            "tests/it.rs::test_foo".into(),
        ],
        None,
        Some(&repo),
    )
    .unwrap();
    assert_eq!(ok_ids.tests.len(), 2);

    // Outside-project_root file reads refused on BOTH CLI (`parse_chisel_selection_in`) AND MCP (`argv_of_call`).
    let outside = std::env::temp_dir().join(format!("probatio-mr1-out-{}", std::process::id()));
    let _ = fs::remove_dir_all(&outside);
    fs::create_dir_all(&outside).unwrap();
    let out_impact = outside.join("outside.json");
    let out_tests = outside.join("outside-tests.txt");
    fs::write(&out_impact, r#"{"items":[{"test_id":"t1"}]}"#).unwrap();
    fs::write(&out_tests, "t1\n").unwrap();

    assert!(chisel_chain::parse_chisel_selection_in(
        &[],
        Some(&out_impact.to_string_lossy()),
        Some(&repo),
    )
    .is_err());
    assert!(chisel_chain::parse_chisel_selection_in(
        &[out_tests.to_string_lossy().into_owned()],
        None,
        Some(&repo),
    )
    .is_err());
    assert!(
        chisel_chain::parse_chisel_selection_in(&[], Some("../outside.json"), Some(&repo),)
            .is_err()
    );

    // MCP `argv_of_call` fails closed on outside files and `\\?\CON`!
    for req_json in [
        format!(
            r#"{{"name":"mutate_diff","arguments":{{"project_root":{},"chisel_impact_json":{}}}}}"#,
            json::stringify_compact(&Value::String(repo.to_string_lossy().into_owned())),
            json::stringify_compact(&Value::String(out_impact.to_string_lossy().into_owned())),
        ),
        format!(
            r#"{{"name":"mutate_diff","arguments":{{"project_root":{},"tests_from_chisel":[{}]}}}}"#,
            json::stringify_compact(&Value::String(repo.to_string_lossy().into_owned())),
            json::stringify_compact(&Value::String(out_tests.to_string_lossy().into_owned())),
        ),
        format!(
            r#"{{"name":"mutate_diff","arguments":{{"project_root":{},"tests_from_chisel":["\\\\?\\CON"]}}}}"#,
            json::stringify_compact(&Value::String(repo.to_string_lossy().into_owned())),
        ),
    ] {
        let req = json::parse(&req_json).unwrap();
        assert!(
            argv_of_call(Some(&req), &Surface::all()).is_err(),
            "MCP call should fail closed: {req_json}"
        );
    }

    // Live CLI check: `--chisel-tests '\\?\CON'` returns exit 1 immediately.
    let cli_out = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--chisel-tests",
            r"\\?\CON",
            "--estimate",
        ],
    );
    assert_eq!(cli_out.status.code(), Some(1));

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn mr1_18_multiline_rust_attrs_and_cfg_any_false_on_tests_flagged() {
    let repo = temp_repo("mr1-18-suppressions");
    fs::create_dir_all(repo.join("tests")).unwrap();

    // 1. Multi-line `#[cfg_attr(\n all(),\n ignore\n)]`, `#[\n ignore\n]`,
    //    `#[cfg(any())]`, and `#[cfg(false)]` in synthetic diff (no file on disk).
    let diff = "\
+++ b/tests/multi.rs
@@ -1,0 +1,16 @@
+#[cfg_attr(
+    all(),
+    ignore
+)]
+#[test]
+fn t1() {}
+#[
+    ignore
+]
+#[test]
+fn t2() {}
+#[cfg(any())]
+#[test]
+fn t3() {}
+#[cfg(false)]
+#[test]
+fn t4() {}
";
    let hits = suppressions::scan_diff(&repo, diff);
    assert!(
        hits.iter().any(|h| h.line == 1 && h.pattern == "#[ignore]"),
        "missed multiline cfg_attr ignore: {hits:?}"
    );
    assert!(
        hits.iter().any(|h| h.line == 7 && h.pattern == "#[ignore]"),
        "missed multiline #[\\n ignore\\n]: {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|h| h.line == 12 && h.pattern == "#[cfg(any())]"),
        "missed #[cfg(any())]: {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|h| h.line == 15 && h.pattern == "#[cfg(false)]"),
        "missed #[cfg(false)]: {hits:?}"
    );

    // 2. `#[cfg(any())]` / `#[cfg(false)]` placed ABOVE standalone `#[test]` in `src/lib.rs`,
    //    while `#[cfg(any())]` on a non-test production fn is NOT falsely flagged.
    let lib_src = "\
#[cfg(any())]
pub fn dead_prod_helper() {}

#[cfg(any())]
#[test]
fn disabled_by_any() {
    assert_eq!(1, 1);
}

#[cfg(
    false
)]
#[test]
fn disabled_by_false() {
    assert_eq!(2, 2);
}

#[cfg_attr(
    all(),
    ignore = \"later\"
)]
#[test]
fn disabled_by_multiline_cfg_attr() {
    assert_eq!(3, 3);
}
";
    fs::write(repo.join("src/lib.rs"), lib_src).unwrap();
    let untracked_hits = suppressions::scan_untracked_files(&repo, &["src/lib.rs".into()]);
    assert!(
        !untracked_hits.iter().any(|h| h.line == 1),
        "non-test production #[cfg(any())] should not be flagged: {untracked_hits:?}"
    );
    assert!(
        untracked_hits
            .iter()
            .any(|h| h.line == 4 && h.pattern == "#[cfg(any())]"),
        "missed #[cfg(any())] above #[test] in src/lib.rs: {untracked_hits:?}"
    );
    assert!(
        untracked_hits
            .iter()
            .any(|h| h.line == 10 && h.pattern == "#[cfg(false)]"),
        "missed multi-line #[cfg(false)] above #[test] in src/lib.rs: {untracked_hits:?}"
    );
    assert!(
        untracked_hits
            .iter()
            .any(|h| h.line == 18 && h.pattern == "#[ignore]"),
        "missed multi-line #[cfg_attr(all(), ignore)] above #[test]: {untracked_hits:?}"
    );

    // 3. End-to-end `probatio mutate diff --check-suppressions` catches tracked diff edit adding
    //    multi-line `#[cfg_attr(\n all(),\n ignore\n)]` and `#[cfg(any())]` on a test.
    fs::write(
        repo.join("src/calc.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n\n#[test]\nfn t_add() {\n    assert_eq!(add(1, 2), 3);\n}\n",
    )
    .unwrap();
    git(&repo, &["add", "src/calc.rs"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    fs::write(
        repo.join("src/calc.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n\n#[cfg(any())]\n#[test]\nfn t_add() {\n    assert_eq!(add(1, 2), 3);\n}\n",
    )
    .unwrap();
    let out = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--check-suppressions",
            "--estimate",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "mutate diff --check-suppressions missed #[cfg(any())] on #[test]: stdout={}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("#[cfg(any())]"));

    let _ = fs::remove_dir_all(&repo);
}
