//! Regression tests for:
//! - Issue 1: CLI flag injection via MCP `build_argv` & strict `-`-prefixed `--since` validation.
//! - Issue 2: Clean plain-directory fallback when `.git` is read-only (e.g. default `legatus wrap`).

use probatio::args::Flags;
use probatio::json::{self, Value};
use probatio::mcp::{argv_of_call, Surface};
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_repo(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("probatio-fix-{label}-{}-{n}", std::process::id()));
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

fn run_mcp(dir: &Path, payload: &str, expected: usize) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_probatio"))
        .arg("mcp")
        .current_dir(dir)
        .env_remove("PROBATIO_DIR")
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
            replies.push(
                json::parse(line.trim()).unwrap_or_else(|e| panic!("invalid json ({e}): {line}")),
            );
        }
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "mcp failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    replies
}

#[test]
fn issue1_cli_and_mcp_reject_flag_injection_and_dash_prefixed_since() {
    let repo = temp_repo("since-injection");
    fs::write(
        repo.join("src/calc.py"),
        "def is_pos(x):\n    return x > 0\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    fs::write(
        repo.join("src/calc.py"),
        "def is_pos(x):\n    return x >= 1\n",
    )
    .unwrap();

    let pkg = repo.to_string_lossy().into_owned();
    let evil_out = std::env::temp_dir().join(format!("probatio-evil-out-{}", std::process::id()));
    let _ = fs::remove_dir_all(&evil_out);

    // 1. CLI: `--since=--max-minutes=999`, `--since -evil`, `--since HEAD...-evil`,
    //    `--since HEAD....-evil`, `--since --max-minutes=999`, `--since=--upload-pack=sh`, `--since=`.
    let cli_cases: &[(&str, Vec<String>)] = &[
        (
            "equals-injected-flag",
            vec![
                "mutate".into(),
                "diff".into(),
                format!("--package={pkg}"),
                "--since=--max-minutes=999".into(),
                "--estimate".into(),
            ],
        ),
        (
            "swallowed-flag",
            vec![
                "mutate".into(),
                "diff".into(),
                "--package".into(),
                pkg.clone(),
                "--since".into(),
                "--max-minutes=999".into(),
            ],
        ),
        (
            "single-dash-evil",
            vec![
                "mutate".into(),
                "diff".into(),
                "--package".into(),
                pkg.clone(),
                "--since".into(),
                "-evil".into(),
            ],
        ),
        (
            "triple-dot-dash-evil",
            vec![
                "mutate".into(),
                "diff".into(),
                "--package".into(),
                pkg.clone(),
                "--since".into(),
                "HEAD...-evil".into(),
            ],
        ),
        (
            "quad-dot-dash-evil",
            vec![
                "mutate".into(),
                "diff".into(),
                "--package".into(),
                pkg.clone(),
                "--since".into(),
                "HEAD....-evil".into(),
            ],
        ),
        (
            "upload-pack-flag",
            vec![
                "mutate".into(),
                "diff".into(),
                format!("--package={pkg}"),
                "--since=--upload-pack=sh".into(),
            ],
        ),
        (
            "empty-since",
            vec![
                "mutate".into(),
                "diff".into(),
                format!("--package={pkg}"),
                "--since=".into(),
            ],
        ),
    ];
    for (label, argv) in cli_cases {
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let out = run_probatio(&repo, &refs);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{label}: expected exit 1, stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        let doc = parse_stdout(&out);
        assert_eq!(
            doc.get("ok").and_then(Value::as_bool),
            Some(false),
            "{label}"
        );
        let summary = doc.get("summary").and_then(Value::as_str).unwrap_or("");
        assert!(
            summary.contains("--since") || summary.contains("since"),
            "{label}: expected informative --since error, got: {summary}"
        );
    }

    // 2. MCP `argv_of_call`: values starting with `--` NEVER become standalone CLI flags.
    let evil_out_str = evil_out.to_string_lossy().into_owned();
    let req_max = Value::object(vec![
        ("name", Value::String("mutate_diff".into())),
        (
            "arguments",
            Value::object(vec![
                ("package", Value::String(pkg.clone())),
                ("since", Value::String("--max-minutes=999".into())),
                ("estimate", Value::Bool(true)),
            ]),
        ),
    ]);
    let (argv_max, _) = argv_of_call(Some(&req_max), &Surface::all()).unwrap();
    let parsed_max = Flags::parse(&argv_max[2..]);
    assert_eq!(
        parsed_max.get_text("since"),
        Ok(Some("--max-minutes=999")),
        "argv={argv_max:?}"
    );
    assert_eq!(parsed_max.get_text("max-minutes"), Ok(None));

    let req_out = Value::object(vec![
        ("name", Value::String("mutate_diff".into())),
        (
            "arguments",
            Value::object(vec![
                ("package", Value::String(pkg.clone())),
                ("since", Value::String(format!("--out={evil_out_str}"))),
            ]),
        ),
    ]);
    let (argv_out, _) = argv_of_call(Some(&req_out), &Surface::all()).unwrap();
    let parsed_out = Flags::parse(&argv_out[2..]);
    assert_eq!(
        parsed_out.get_text("since"),
        Ok(Some(format!("--out={evil_out_str}").as_str()))
    );
    assert_ne!(parsed_out.get("out"), Some(evil_out_str.as_str()));

    // 3. Live MCP JSON-RPC: both payloads fail cleanly with `ok: false` and `isError: true`,
    //    never create `evil_out`, and never execute `--max-minutes=999`.
    let call1 = Value::object(vec![
        ("jsonrpc", Value::String("2.0".into())),
        ("id", Value::Int(1)),
        ("method", Value::String("tools/call".into())),
        ("params", req_max),
    ]);
    let call2 = Value::object(vec![
        ("jsonrpc", Value::String("2.0".into())),
        ("id", Value::Int(2)),
        ("method", Value::String("tools/call".into())),
        ("params", req_out),
    ]);
    let mcp_input = format!(
        "{}\n{}\n",
        json::stringify_compact(&call1),
        json::stringify_compact(&call2)
    );
    let replies = run_mcp(&repo, &mcp_input, 2);
    assert_eq!(replies.len(), 2, "replies={replies:?}");
    for reply in &replies {
        let result = reply.get("result").expect("missing MCP result");
        assert_eq!(
            result.get("isError").and_then(Value::as_bool),
            Some(true),
            "reply={reply:?}"
        );
        let structured = result
            .get("structuredContent")
            .expect("missing structuredContent");
        assert_eq!(
            structured.get("ok").and_then(Value::as_bool),
            Some(false),
            "structured={structured:?}"
        );
        let summary = structured
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(
            summary.contains("invalid --since") && summary.contains("cannot start with '-'"),
            "unexpected MCP summary: {summary}"
        );
    }
    assert!(
        !evil_out.exists(),
        "injected --out path was unexpectedly created!"
    );

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&evil_out);
}

#[cfg(unix)]
#[test]
fn issue2_readonly_dot_git_supports_mutate_diff_estimate_and_full_run() {
    use std::os::unix::fs::PermissionsExt;

    struct RestoreGitPerms(PathBuf);
    impl Drop for RestoreGitPerms {
        fn drop(&mut self) {
            fn restore_all(dir: &Path) {
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
                if let Ok(entries) = fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_dir() {
                            restore_all(&path);
                        }
                    }
                }
            }
            restore_all(&self.0);
        }
    }

    let python = ["python3", "python"].into_iter().find(|bin| {
        Command::new(bin)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    });
    let Some(py) = python else {
        return;
    };

    let repo = temp_repo("readonly-git-diff");
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::write(
        repo.join("src/calc.py"),
        "def is_positive(n):\n    return n > 0\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/test_calc.py"),
        r#"import os, sys, unittest
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))
from calc import is_positive

class TestCalc(unittest.TestCase):
    def test_boundary(self):
        self.assertFalse(is_positive(-1))
        self.assertFalse(is_positive(0))
        self.assertTrue(is_positive(1))
"#,
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    // Modify line 2 so `mutate diff` has a boundary mutant on `n >= 1`.
    fs::write(
        repo.join("src/calc.py"),
        "def is_positive(n):\n    return n >= 1\n",
    )
    .unwrap();

    // Lock `.git` (mode 0555) to simulate default `legatus wrap` (read-only `.git`).
    let dot_git = repo.join(".git");
    let _restore = RestoreGitPerms(dot_git.clone());
    fs::set_permissions(&dot_git, fs::Permissions::from_mode(0o555)).unwrap();

    // Skip if running as root where chmod 0555 does not prevent directory creation.
    if fs::create_dir(dot_git.join("worktrees-probe")).is_ok() {
        let _ = fs::remove_dir(dot_git.join("worktrees-probe"));
        return;
    }

    let pkg = repo.to_string_lossy().into_owned();
    let suite = format!("{py} -m unittest discover -s tests");

    // 1. `mutate diff --estimate` succeeds cleanly without writing to `.git`.
    let est = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &pkg,
            "--suite-command",
            &suite,
            "--estimate",
        ],
    );
    assert_eq!(
        est.status.code(),
        Some(0),
        "estimate failed under read-only .git: stdout={} stderr={}",
        String::from_utf8_lossy(&est.stdout),
        String::from_utf8_lossy(&est.stderr)
    );
    let est_doc = parse_stdout(&est);
    assert_eq!(est_doc.get("ok").and_then(Value::as_bool), Some(true));
    assert!(
        est_doc
            .get("mutantsTotal")
            .and_then(Value::as_int)
            .unwrap_or(0)
            >= 1
    );

    // 2. Full `mutate diff` scores & kills mutants cleanly without writing to `.git`.
    let run = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &pkg,
            "--suite-command",
            &suite,
            "--no-confirm",
        ],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "full mutate diff failed under read-only .git: stdout={} stderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let run_doc = parse_stdout(&run);
    assert_eq!(run_doc.get("ok").and_then(Value::as_bool), Some(true));
    assert!(
        run_doc.get("killed").and_then(Value::as_int).unwrap_or(0) >= 1,
        "expected mutants killed under read-only .git: {}",
        json::stringify_compact(&run_doc)
    );
    assert_eq!(run_doc.get("survived").and_then(Value::as_int), Some(0));
    assert!(
        !dot_git.join("worktrees").exists(),
        ".git/worktrees should not have been created under read-only .git"
    );

    drop(_restore);
    let _ = fs::remove_dir_all(&repo);
}
