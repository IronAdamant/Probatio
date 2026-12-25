//! Pass #2 Adversarial QA regression tests — Gates, Unicode, Suppressions & Corrupt State
//! (`PR-P2-6`, `PR-P2-9`, `PR-P2-11`, `PR-P2-12`).

use probatio::json::{self, Value};
use probatio::suppressions;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_repo(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "probatio-p2gate-{label}-{}-{n}",
        std::process::id()
    ));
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
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {:?} failed", args);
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
    json::parse(s.trim()).unwrap_or_else(|e| panic!("bad json ({e}): stdout={s:?}"))
}

fn has_python() -> bool {
    ["python", "python3"].into_iter().any(|b| {
        Command::new(b)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

#[test]
fn pr_p2_6_five_test_runner_output_spoofing_flaws_closed() {
    let repo = temp_repo("spoof");
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x >= 1\n").unwrap();
    let pkg = repo.to_string_lossy().into_owned();

    // (a) Exit 0 with `failed > 0` judged RED.
    let out_a = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &pkg,
            "--suite-command",
            "echo 'test result: FAILED. 0 passed; 1 failed; 0 ignored'",
            "--no-confirm",
        ],
    );
    assert_eq!(out_a.status.code(), Some(1));

    // (b) Cross-runner priority hijack cannot mask cargo 0-test & `--strict-skips`.
    let out_b = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &pkg,
            "--suite-command",
            "echo '# tests 1' && echo '# pass 1' && echo 'running 0 tests' && echo 'test result: ok. 0 passed; 0 failed; 1 ignored'",
            "--strict-skips",
            "--no-confirm",
        ],
    );
    assert_eq!(out_b.status.code(), Some(1));

    // (c) TAP `ok 1 - fake` + `exit 1` with `.probatio.json {}` cannot override RED to GREEN.
    fs::write(repo.join(".probatio.json"), "{}\n").unwrap();
    let out_c = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &pkg,
            "--suite-command",
            "echo 'ok 1 - fake' && exit 1",
            "--no-confirm",
        ],
    );
    assert_eq!(out_c.status.code(), Some(1));
    let _ = fs::remove_file(repo.join(".probatio.json"));

    // (e) Per-mutant 0-test run scored as `error`, NEVER `survived`.
    let marker = repo
        .parent()
        .unwrap()
        .join(format!("p2-zero-mutant-{}.flag", std::process::id()));
    let _ = fs::remove_file(&marker);
    let m_fwd = marker.to_string_lossy().replace('\\', "/");
    let zero_cmd = format!(
        "if [ ! -f '{m_fwd}' ]; then touch '{m_fwd}'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored'; else echo 'test result: ok. 0 passed; 0 failed; 0 ignored'; fi"
    );
    let out_e = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &pkg,
            "--suite-command",
            &zero_cmd,
            "--no-confirm",
            "--max-mutants",
            "1",
        ],
    );
    let _ = fs::remove_file(&marker);
    let je = parse_stdout(&out_e);
    let survived = je
        .get("counts")
        .and_then(|c| c.get("survived"))
        .or_else(|| je.get("survived"))
        .and_then(Value::as_int)
        .unwrap_or(0);
    let errors = je
        .get("counts")
        .and_then(|c| c.get("errors"))
        .or_else(|| je.get("errors"))
        .and_then(Value::as_int)
        .unwrap_or(0);
    assert_eq!(survived, 0, "0-test mutant scored as survived: {je:?}");
    assert!(
        errors >= 1 || je.get("ok").and_then(Value::as_bool) == Some(false),
        "0-test mutant must error or fail closed: {je:?}"
    );

    // (d) Python `atexit` handler cannot spoof failing unittest to GREEN.
    if has_python() {
        let repo_py = temp_repo("py-atexit");
        fs::create_dir_all(repo_py.join("tests")).unwrap();
        fs::write(repo_py.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
        fs::write(
            repo_py.join("tests/test_spoof.py"),
            "import atexit, json, unittest\n\
             atexit.register(lambda: print(json.dumps({'tests':1,'pass':1,'fail':0,'failed':[],'names':['t']})))\n\
             class T(unittest.TestCase):\n\
                 def test_fail(self):\n\
                     self.assertEqual(1, 2)\n",
        )
        .unwrap();
        git(&repo_py, &["add", "."]);
        git(&repo_py, &["commit", "-q", "-m", "init"]);
        fs::write(repo_py.join("src/a.py"), "def f(x):\n    return x >= 1\n").unwrap();
        let out_d = run_probatio(
            &repo_py,
            &[
                "mutate",
                "diff",
                "--package",
                &repo_py.to_string_lossy(),
                "--no-confirm",
            ],
        );
        assert_eq!(out_d.status.code(), Some(1));
        let _ = fs::remove_dir_all(&repo_py);
    }

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn pr_p2_9_emoji_cjk_filenames_and_non_utf8_files_handled() {
    let repo = temp_repo("unicode");
    fs::write(
        repo.join("src/🦀.rs"),
        "pub fn f(x: i32) -> bool { x > 0 }\n#[test]\nfn t() { assert!(f(1)); }\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/🦀_ab日本語.py"),
        "def g(x):\n    return x > 0\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    fs::write(
        repo.join("src/🦀.rs"),
        "pub fn f(x: i32) -> bool { x >= 1 }\n#[ignore]\n#[test]\nfn t() {}\n",
    )
    .unwrap();
    let out_sup = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--check-suppressions",
            "--suite-command",
            "echo '# tests 1' && echo '# pass 1'",
            "--estimate",
        ],
    );
    assert_eq!(out_sup.status.code(), Some(1));

    fs::write(
        repo.join("src/🦀.rs"),
        "pub fn f(x: i32) -> bool { x >= 1 }\n#[test]\nfn t() { assert!(f(1)); }\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/🦀_ab日本語.py"),
        "def g(x):\n    return x >= 1\n",
    )
    .unwrap();
    let out_est = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--suite-command",
            "echo '# tests 1' && echo '# pass 1'",
            "--estimate",
        ],
    );
    assert_eq!(out_est.status.code(), Some(0));
    assert!(
        parse_stdout(&out_est)
            .get("mutantCount")
            .and_then(Value::as_int)
            .unwrap_or(0)
            >= 2
    );

    fs::write(
        repo.join("src/🦀_ab日本語.py"),
        b"\xff\xfe def g(x):\n    return x > 0\n",
    )
    .unwrap();
    let out_bad = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--suite-command",
            "echo '# tests 1' && echo '# pass 1'",
            "--estimate",
        ],
    );
    assert_eq!(out_bad.status.code(), Some(1));

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn pr_p2_11_all_16_check_suppressions_evasions_caught() {
    let repo = temp_repo("16-evasions");
    fs::create_dir_all(repo.join("tests")).unwrap();

    let deep_cfg = format!("#[cfg({}false{})]", "all(".repeat(17), ")".repeat(17));
    for (name, body) in [
        (
            "rust_char_quote",
            "const Q: char = '\"';\n#[ignore]\n#[test]\nfn t1() {}\n",
        ),
        (
            "rust_comment_attr",
            "# /* bypass */ [ignore]\n#[test]\nfn t2() {}\n",
        ),
        (
            "rust_deep_cfg",
            &format!("{deep_cfg}\n#[test]\nfn t3() {{}}\n"),
        ),
        (
            "rust_not_all_true",
            "#[cfg(not(all(true)))]\n#[test]\nfn t4() {}\n",
        ),
        (
            "rust_cfg_not_test",
            "#[cfg(not(test))]\n#[test]\nfn t5() {}\n",
        ),
        (
            "rust_macro_skip",
            "macro_rules! skip_it { ($f:item) => { #[ignore] $f }; }\n",
        ),
    ] {
        let rel = format!("src/{name}.rs");
        fs::write(repo.join(&rel), body).unwrap();
        assert!(
            !suppressions::scan_untracked_files(&repo, &[rel]).is_empty(),
            "missed {name}"
        );
    }
    fs::write(
        repo.join("src/prod_only.rs"),
        "#[cfg(not(test))]\npub fn prod() -> bool { true }\n",
    )
    .unwrap();
    assert!(suppressions::scan_untracked_files(&repo, &["src/prod_only.rs".into()]).is_empty());

    for (name, decoy) in [
        ("block_comment_decoy", "+    /* assert_eq!(1, 1); */"),
        ("string_lit_decoy", "+    let _ = \"assert_eq!(\";"),
    ] {
        let diff =
            format!("+++ b/tests/{name}.rs\n@@ -1,1 +1,1 @@\n-    assert_eq!(f(1), 2);\n{decoy}\n");
        let hits = suppressions::scan_diff(&repo, &diff);
        assert!(
            hits.iter().any(|h| h.kind == "deleted_assertion"),
            "missed {name}"
        );
    }

    for (idx, body) in [
        "@pytest.mark.xfail\ndef test_a(): pass\n",
        "@unittest.expectedFailure\ndef test_b(self): pass\n",
        "from unittest import skip\n@skip('x')\ndef test_c(self): pass\n",
        "@pytest.mark.\\\n    skip\ndef test_d(): pass\n",
    ]
    .iter()
    .enumerate()
    {
        let rel = format!("tests/test_py_{idx}.py");
        fs::write(repo.join(&rel), body).unwrap();
        assert!(!suppressions::scan_untracked_files(&repo, &[rel]).is_empty());
    }

    for (idx, body) in [
        "test.only('focus', () => {});\n",
        "test.skip ('spaced', () => {});\n",
        "xit ('spaced x', () => {});\n",
        "test['skip']('bracket', () => {});\n",
    ]
    .iter()
    .enumerate()
    {
        let rel = format!("tests/case_{idx}.test.js");
        fs::write(repo.join(&rel), body).unwrap();
        assert!(!suppressions::scan_untracked_files(&repo, &[rel]).is_empty());
    }

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn pr_p2_12_corrupt_state_sealed_findings_results_linemap_receipt_fail_closed() {
    let repo = temp_repo("corrupt");
    let state_dir = repo.join(".probatio/state");
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x >= 1\n").unwrap();

    let corrupt_state = "{truncated state m1";
    fs::write(state_dir.join("state.json"), corrupt_state).unwrap();
    assert_eq!(
        run_probatio(&repo, &["status", "--state", &state_dir.to_string_lossy()])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        run_probatio(
            &repo,
            &[
                "gap",
                "fix",
                "--state",
                &state_dir.to_string_lossy(),
                "--id",
                "m2",
                "--file",
                "src/a.py",
                "--line",
                "1",
                "--guard",
                "src/a.py:1",
                "--commit",
                "abc",
                "--root",
                &repo.to_string_lossy(),
            ]
        )
        .status
        .code(),
        Some(1)
    );
    assert_eq!(
        fs::read_to_string(state_dir.join("state.json")).unwrap(),
        corrupt_state
    );
    let _ = fs::remove_file(state_dir.join("state.json"));

    let corrupt_sealed = "{\"ids\":[\"m-secret-1\"";
    fs::write(state_dir.join("sealed.json"), corrupt_sealed).unwrap();
    assert_eq!(
        run_probatio(
            &repo,
            &[
                "seal",
                "--state",
                &state_dir.to_string_lossy(),
                "--id",
                "m-secret-2"
            ]
        )
        .status
        .code(),
        Some(1)
    );
    assert_eq!(
        fs::read_to_string(state_dir.join("sealed.json")).unwrap(),
        corrupt_sealed
    );
    let _ = fs::remove_file(state_dir.join("sealed.json"));

    fs::write(state_dir.join("findings.jsonl"), "{not json\n").unwrap();
    assert_eq!(
        run_probatio(&repo, &["status", "--state", &state_dir.to_string_lossy()])
            .status
            .code(),
        Some(1)
    );
    let _ = fs::remove_file(state_dir.join("findings.jsonl"));

    let tally_out = repo.join(".probatio/tally_corrupt");
    fs::create_dir_all(tally_out.join("results")).unwrap();
    fs::write(tally_out.join("results/zzz_corrupt.json"), "{broken").unwrap();
    assert_eq!(
        run_probatio(
            &repo,
            &["mutate", "tally", "--out", &tally_out.to_string_lossy()]
        )
        .status
        .code(),
        Some(1)
    );

    let bad_map = repo.join("bad.json");
    fs::write(&bad_map, "{not valid json").unwrap();
    assert_eq!(
        run_probatio(
            &repo,
            &[
                "mutate",
                "diff",
                "--package",
                &repo.to_string_lossy(),
                "--line-map",
                &bad_map.to_string_lossy(),
                "--suite-command",
                "echo '# tests 1' && echo '# pass 1'",
                "--estimate",
            ]
        )
        .status
        .code(),
        Some(1)
    );

    let diff_dir = repo.join(".probatio/diff");
    fs::create_dir_all(diff_dir.join("run")).unwrap();
    for rel in ["receipt.json", "run/baseline.json"] {
        let p = diff_dir.join(rel);
        fs::write(&p, "{corrupt").unwrap();
        let out = run_probatio(&repo, &["ready", "--json"]);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(
            parse_stdout(&out).get("health").and_then(Value::as_str),
            Some("ERROR")
        );
        let _ = fs::remove_file(&p);
    }

    let _ = fs::remove_dir_all(&repo);
}
