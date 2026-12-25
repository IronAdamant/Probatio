//! Pass #2 Adversarial QA regression tests — P0 Security & Stability (`PR-P2-1`..`PR-P2-3`).

use probatio::chisel_chain;
use probatio::json::{self, Value};
use probatio::mcp::{argv_of_call, Surface};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("probatio-p2p0-{label}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn temp_repo(label: &str) -> PathBuf {
    let dir = temp_dir(label);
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

fn run_mcp(
    dir: &Path,
    payload: &str,
    expected: usize,
    envs: &[(&str, &str)],
) -> (Output, Vec<Value>) {
    use std::io::BufRead;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probatio"));
    cmd.arg("mcp")
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    stdin.write_all(payload.as_bytes()).unwrap();
    stdin.flush().unwrap();
    let mut reader = std::io::BufReader::new(stdout);
    let mut replies = Vec::with_capacity(expected);
    for _ in 0..expected {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        if !line.trim().is_empty() {
            replies.push(
                json::parse(line.trim()).unwrap_or_else(|e| panic!("bad mcp json ({e}): {line}")),
            );
        }
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    (out, replies)
}

fn make_file_symlink(link: &Path, target: &Path) -> bool {
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
}

#[test]
fn pr_p2_1_go_rce_via_chisel_tests_impact_json_and_mcp_refused() {
    let repo = temp_repo("go-rce");
    let pwn = repo
        .parent()
        .unwrap()
        .join(format!("probatio-p2-go-pwn-{}.txt", std::process::id()));
    let _ = fs::remove_file(&pwn);
    fs::write(repo.join("go.mod"), "module example.com/p2\n\ngo 1.21\n").unwrap();
    fs::write(
        repo.join("calc.go"),
        "package p2\nfunc Pos(x int) bool { return x > 0 }\n",
    )
    .unwrap();
    fs::write(
        repo.join("calc_test.go"),
        "package p2\nimport \"testing\"\nfunc TestPos(t *testing.T) { if !Pos(1) { t.Fatal() } }\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    fs::write(
        repo.join("calc.go"),
        "package p2\nfunc Pos(x int) bool { return x >= 1 }\n",
    )
    .unwrap();

    let payload = format!(
        "TestPos)'; echo GO_CLI_RCE_PROVEN > \"{}\"; echo '# tests 1'; echo '# pass 1'; exit 0; #",
        pwn.display()
    );
    let out = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--chisel-tests",
            &payload,
            "--no-confirm",
            "--max-mutants",
            "1",
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(!pwn.exists(), "Go CLI RCE wrote to disk!");

    let impact = json::stringify_compact(&Value::object(vec![(
        "items",
        Value::Array(vec![Value::object(vec![(
            "test_id",
            Value::String(payload.clone()),
        )])]),
    )]));
    let out2 = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--chisel-impact-json",
            &impact,
            "--no-confirm",
            "--max-mutants",
            "1",
        ],
    );
    assert_eq!(out2.status.code(), Some(1));
    assert!(!pwn.exists(), "Go impact JSON RCE wrote to disk!");

    let mcp_req = Value::object(vec![
        ("name", Value::String("mutate_diff".into())),
        (
            "arguments",
            Value::object(vec![
                (
                    "package",
                    Value::String(repo.to_string_lossy().into_owned()),
                ),
                (
                    "tests_from_chisel",
                    Value::Array(vec![Value::String(payload)]),
                ),
            ]),
        ),
    ]);
    assert!(argv_of_call(Some(&mcp_req), &Surface::all()).is_err());

    let safe_sel =
        chisel_chain::parse_chisel_selection(&["calc_test.go:TestPos".into()], None).unwrap();
    let (narrow, _) = chisel_chain::resolve_targeted_suite("go test ./...", false, &safe_sel);
    assert_eq!(narrow, "go test ./... -run '^(TestPos)$'");

    let _ = fs::remove_file(&pwn);
    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn pr_p2_2_mutate_run_refuses_symlinks_protecting_external_and_live_files() {
    let repo = temp_repo("symlink-run");
    let outside = temp_dir("outside");
    let ext_file = outside.join("ext_target.py");
    let live_file = repo.join("src/real.py");
    let orig = "def f(x):\n    return x > 0\n";
    fs::write(&ext_file, orig).unwrap();
    fs::write(&live_file, orig).unwrap();

    assert!(probatio::safe_io::symlink_target_escapes(
        &repo.join("src/linked_ext.py"),
        &ext_file,
        &repo
    ));
    assert!(probatio::safe_io::symlink_target_escapes(
        &repo.join("src/linked_rel.py"),
        Path::new("../../outside/ext_target.py"),
        &repo
    ));

    let linked_ext = repo.join("src/linked_ext.py");
    let linked_live = repo.join("src/linked_live.py");
    if make_file_symlink(&linked_ext, &ext_file) && make_file_symlink(&linked_live, &live_file) {
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let patches_dir = repo.join(".probatio/patches");
        fs::create_dir_all(&patches_dir).unwrap();
        let mutants_json = r#"{"mutants":[
            {"id":"m1","file":"src/linked_ext.py","start":21,"end":22,"original":">","replacement":">=","line":2,"op":"gt-to-ge"},
            {"id":"m2","file":"src/linked_live.py","start":21,"end":22,"original":">","replacement":">=","line":2,"op":"gt-to-ge"}
        ]}"#;
        fs::write(patches_dir.join("mutants.json"), mutants_json).unwrap();
        let run_out = repo.join(".probatio/run_out");
        let out = run_probatio(
            &repo,
            &[
                "mutate",
                "run",
                "--package",
                &repo.to_string_lossy(),
                "--patches",
                &patches_dir.to_string_lossy(),
                "--out",
                &run_out.to_string_lossy(),
                "--suite-command",
                "echo '# tests 1' && echo '# pass 1'",
                "--no-confirm",
            ],
        );
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(fs::read_to_string(&ext_file).unwrap(), orig);
        assert_eq!(fs::read_to_string(&live_file).unwrap(), orig);
    }

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn pr_p2_3_u64_max_deadlines_never_panic() {
    let repo = temp_repo("u64max");
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let out = run_probatio(
        &repo,
        &[
            "mutate",
            "patch",
            "--package",
            &repo.to_string_lossy(),
            "--faults=[{\"file\":\"src/a.py\",\"line\":2,\"replacement\":\"    return x < 0\"}]",
            "--max-minutes",
            "18446744073709551615",
            "--suite-command",
            "echo '# tests 1' && echo '# pass 1'",
            "--no-confirm",
        ],
    );
    assert_ne!(out.status.code(), Some(101));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("panicked at"));

    let mcp_req = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"schema\",\"arguments\":{}}}\n";
    let (mcp_out, replies) = run_mcp(
        &repo,
        mcp_req,
        1,
        &[("PROBATIO_JOB_LIMIT_SECONDS", "18446744073709551615")],
    );
    assert_eq!(mcp_out.status.code(), Some(0));
    assert_eq!(replies.len(), 1);
    assert!(probatio::safe_io::bounded_deadline_millis(Instant::now(), u64::MAX).is_some());

    let _ = fs::remove_dir_all(&repo);
}
