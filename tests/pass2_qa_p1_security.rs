//! Pass #2 Adversarial QA regression tests — P1 Security, Confinement & Law G4
//! (`PR-P2-4`, `PR-P2-5`, `PR-P2-7`, `PR-P2-8`, `PR-P2-10`).

use probatio::chisel_chain;
use probatio::json::{self, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("probatio-p2sec-{label}-{}-{n}", std::process::id()));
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

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {:?} failed", args);
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_probatio(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probatio"));
    cmd.args(args).current_dir(dir).env_remove("PROBATIO_DIR");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn parse_stdout(out: &Output) -> Value {
    let s = String::from_utf8_lossy(&out.stdout);
    json::parse(s.trim()).unwrap_or_else(|e| panic!("bad json ({e}): stdout={s:?}"))
}

fn run_mcp(dir: &Path, payload: &str, expected: usize) -> Vec<Value> {
    use std::io::BufRead;
    let mut child = Command::new(env!("CARGO_BIN_EXE_probatio"))
        .arg("mcp")
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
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
            replies.push(json::parse(line.trim()).unwrap());
        }
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "mcp failed");
    replies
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
fn pr_p2_4_windows_junction_and_staged_120000_symlink_fail_law_g4() {
    let repo_staged = temp_repo("staged-120000");
    fs::write(
        repo_staged.join("src/a.py"),
        "def f(x):\n    return x > 0\n",
    )
    .unwrap();
    git(&repo_staged, &["add", "."]);
    git(&repo_staged, &["commit", "-q", "-m", "init"]);

    fs::write(repo_staged.join("src/staged_link.py"), "src/a.py").unwrap();
    let oid = git(&repo_staged, &["hash-object", "-w", "src/staged_link.py"])
        .trim()
        .to_string();
    git(
        &repo_staged,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{oid},src/staged_link.py"),
        ],
    );
    let out = run_probatio(
        &repo_staged,
        &[
            "mutate",
            "diff",
            "--package",
            &repo_staged.to_string_lossy(),
            "--suite-command",
            "echo '# tests 1' && echo '# pass 1'",
            "--estimate",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    let j = parse_stdout(&out);
    assert!(
        j.get("skipped_file_count")
            .and_then(Value::as_int)
            .unwrap_or(0)
            >= 1
    );
    assert!(j
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .contains("incomplete_scan"));
    let _ = fs::remove_dir_all(&repo_staged);

    #[cfg(windows)]
    {
        let repo_junc = temp_repo("dir-junc");
        fs::write(
            repo_junc.join("src/calc.py"),
            "def f(x):\n    return x > 0\n",
        )
        .unwrap();
        git(&repo_junc, &["add", "."]);
        git(&repo_junc, &["commit", "-q", "-m", "init"]);
        let junc = repo_junc.join("src_junc");
        let mk = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc.to_string_lossy(),
                &repo_junc.join("src").to_string_lossy(),
            ])
            .output()
            .unwrap();
        assert!(mk.status.success());
        let out_j = run_probatio(
            &repo_junc,
            &[
                "mutate",
                "diff",
                "--package",
                &repo_junc.to_string_lossy(),
                "--suite-command",
                "echo '# tests 1' && echo '# pass 1'",
                "--estimate",
            ],
            &[],
        );
        let _ = fs::remove_dir(&junc);
        assert_eq!(out_j.status.code(), Some(1));
        let jj = parse_stdout(&out_j);
        assert!(
            jj.get("skipped_file_count")
                .and_then(Value::as_int)
                .unwrap_or(0)
                >= 1
        );
        let _ = fs::remove_dir_all(&repo_junc);
    }
}

#[test]
fn pr_p2_5_chisel_impact_run_allowlist_blocks_code_loaders_and_vars() {
    for payload in [
        r#"{"run":["node --test --test-reporter=./evil_loader.mjs"]}"#,
        r#"{"run":["node --test --loader=./evil_loader.mjs"]}"#,
        r#"{"run":["node --test --experimental-loader=./evil_loader.mjs"]}"#,
        r#"{"run":["go test -exec echo ./..."]}"#,
        r#"{"run":["go test -toolexec echo ./..."]}"#,
        r#"{"run":["cargo test --config target.x86_64-pc-windows-msvc.runner=\"echo\""]}"#,
        r#"{"run":["pytest -cevil.ini"]}"#,
        r#"{"run":["pytest -o addopts=--version"]}"#,
        r#"{"run":["pytest -p evil_plugin"]}"#,
        r#"{"run":["mocha --require ./evil.js"]}"#,
        r#"{"run":["npx mocha -r ./evil.js"]}"#,
        r#"{"run":["pytest $HOME"]}"#,
        r#"{"run":["pytest %TEMP%"]}"#,
        r#"{"run":["pytest (echo hi)"]}"#,
    ] {
        assert!(
            chisel_chain::parse_chisel_selection(&[], Some(payload)).is_err(),
            "bypass accepted: {payload}"
        );
    }
    assert!(chisel_chain::parse_chisel_selection(
        &[],
        Some(r#"{"run":["cargo test -p mycrate"]}"#)
    )
    .is_ok());
}

#[test]
fn pr_p2_7_mcp_out_of_repo_escapes_refused_live() {
    let repo = temp_repo("mcp-escape");
    let outside = temp_dir("mcp-outside");
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let out_map = outside.join("outside_map.json");
    fs::write(&out_map, r#"{"files":{}}"#).unwrap();
    let out_diff = outside.join("outside.diff");
    fs::write(
        &out_diff,
        "--- a/src/a.py\n+++ b/src/a.py\n@@ -1 +1 @@\n-x\n+y\n",
    )
    .unwrap();
    let out_run_dir = outside.join("serial_out");
    let out_seal_dir = outside.join("seal_state");

    let s = |p: &Path| Value::String(p.to_string_lossy().into_owned());
    let reqs = [
        (
            1,
            "mutate_diff",
            Value::object(vec![("package", s(&repo)), ("lineMap", s(&out_map))]),
        ),
        (
            2,
            "mutate_patch",
            Value::object(vec![("package", s(&repo)), ("patch", s(&out_diff))]),
        ),
        (
            3,
            "mutate_run",
            Value::object(vec![
                ("package", s(&repo)),
                ("patches", s(&repo.join(".probatio/patches"))),
                ("out", s(&out_run_dir)),
                ("serial", Value::Bool(true)),
            ]),
        ),
        (
            4,
            "probatio",
            Value::object(vec![(
                "argv",
                Value::Array(vec![
                    Value::String("seal".into()),
                    Value::String("--state".into()),
                    s(&out_seal_dir),
                    Value::String("--id".into()),
                    Value::String("x1".into()),
                ]),
            )]),
        ),
        (
            5,
            "mutate_diff",
            Value::object(vec![
                ("package", s(&repo)),
                ("lineMap", Value::String(r"\\?\CON".into())),
            ]),
        ),
    ];
    let mut payload = String::new();
    for (id, name, args) in reqs {
        let msg = Value::object(vec![
            ("jsonrpc", Value::String("2.0".into())),
            ("id", Value::Int(id)),
            ("method", Value::String("tools/call".into())),
            (
                "params",
                Value::object(vec![
                    ("name", Value::String(name.into())),
                    ("arguments", args),
                ]),
            ),
        ]);
        payload.push_str(&json::stringify_compact(&msg));
        payload.push('\n');
    }
    let replies = run_mcp(&repo, &payload, 5);
    assert_eq!(replies.len(), 5);
    for r in &replies {
        let is_err = r
            .get("result")
            .and_then(|res| res.get("isError"))
            .and_then(Value::as_bool);
        assert_eq!(is_err, Some(true), "MCP escape was not refused: {r:?}");
    }
    assert!(!out_run_dir.join("lines.json").exists());
    assert!(!out_seal_dir.join("sealed.json").exists());

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn pr_p2_8_symlinked_plan_json_refused_without_overwriting_external() {
    let repo = temp_repo("plan-symlink");
    let outside = temp_dir("plan-outside");
    let victim = outside.join("target.txt");
    fs::write(&victim, "ORIGINAL_SECRET").unwrap();
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x >= 1\n").unwrap();

    let diff_dir = repo.join(".probatio/diff");
    fs::create_dir_all(&diff_dir).unwrap();
    fs::write(repo.join(".probatio/.gitignore"), "*\n").unwrap();
    if make_file_symlink(&diff_dir.join("plan.json"), &victim) {
        let out = run_probatio(
            &repo,
            &[
                "mutate",
                "diff",
                "--package",
                &repo.to_string_lossy(),
                "--suite-command",
                "echo '# tests 1' && echo '# pass 1'",
                "--no-confirm",
                "--max-mutants",
                "1",
            ],
            &[],
        );
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(fs::read_to_string(&victim).unwrap(), "ORIGINAL_SECRET");
    }
    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn pr_p2_10_git_dir_work_tree_env_hijack_ignored() {
    let repo_a = temp_repo("repo-a");
    let repo_b = temp_repo("repo-b");

    fs::write(repo_a.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo_a, &["add", "."]);
    git(&repo_a, &["commit", "-q", "-m", "init"]);
    fs::write(repo_a.join("src/a.py"), "def f(x):\n    return x >= 1\n").unwrap();

    fs::write(
        repo_b.join("src/b.py"),
        "def g(x):\n    a = x > 0\n    b = x < 5\n    return a and b\n",
    )
    .unwrap();
    git(&repo_b, &["add", "."]);
    git(&repo_b, &["commit", "-q", "-m", "init"]);
    fs::write(
        repo_b.join("src/b.py"),
        "def g(x):\n    a = x >= 1\n    b = x <= 4\n    return a or b\n",
    )
    .unwrap();

    let git_dir_b = repo_b.join(".git").to_string_lossy().into_owned();
    let wt_b = repo_b.to_string_lossy().into_owned();
    let idx_b = repo_b.join(".git/index").to_string_lossy().into_owned();
    let out = run_probatio(
        &repo_a,
        &[
            "mutate",
            "diff",
            "--package",
            &repo_a.to_string_lossy(),
            "--suite-command",
            "echo '# tests 1' && echo '# pass 1'",
            "--estimate",
        ],
        &[
            ("GIT_DIR", &git_dir_b),
            ("GIT_WORK_TREE", &wt_b),
            ("GIT_INDEX_FILE", &idx_b),
        ],
    );
    assert_eq!(out.status.code(), Some(0));
    let j = parse_stdout(&out);
    let summary = j.get("summary").and_then(Value::as_str).unwrap_or("");
    assert!(
        summary.starts_with("1 changed line in 1 file"),
        "GIT_DIR hijacked diff into repo_b: {j:?}"
    );

    let _ = fs::remove_dir_all(&repo_a);
    let _ = fs::remove_dir_all(&repo_b);
}
