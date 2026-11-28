//! Lanes live in git worktrees. `mutate diff` on a worktree with `since: <base>...HEAD` scores the
//! lane's own changes, makes its mutant tree outside the worktree, and writes nothing into the
//! worktree but its own out folder (`.probatio/`, which ignores itself).

mod common;

use std::path::Path;
use std::process::Command;

use probatio::json::{self, Value};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Every path git reports in the tree, ignored ones included, apart from Probatio's out folder.
fn status_without_out(dir: &Path) -> Vec<String> {
    let mut lines: Vec<String> = git(
        dir,
        &[
            "status",
            "--porcelain",
            "--ignored",
            "--untracked-files=all",
        ],
    )
    .lines()
    .filter(|line| !line.contains(".probatio/"))
    .map(str::to_string)
    .collect();
    lines.sort();
    lines
}

fn normal(path: &str) -> String {
    let path = Path::new(path)
        .canonicalize()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| path.to_string());
    path.trim_start_matches(r"\\?\")
        .replace('\\', "/")
        .to_ascii_lowercase()
}

#[test]
fn a_diff_in_a_lane_worktree_scores_the_lane_and_writes_only_its_out_folder() {
    let root = common::TempDir::new("lane-root");
    let _ = std::fs::remove_dir_all(&root);
    let main = root.join("main");
    let lane = root.join("lane");
    let cache = root.join("cache");
    std::fs::create_dir_all(main.join("src")).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["config", "core.autocrlf", "false"]);
    git(&main, &["config", "user.email", "a@b.c"]);
    git(&main, &["config", "user.name", "a"]);
    std::fs::write(main.join("src/A.java"), "class A {\n  boolean g(int n) { return n == 0; }\n  boolean h(int n) { return n == 1; }\n}\n").unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "base"]);
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "lane",
            lane.to_str().unwrap(),
        ],
    );
    // One committed change on the lane, one still uncommitted, and one on main the lane never had.
    std::fs::write(lane.join("src/A.java"), "class A {\n  boolean g(int n) { return n > 0; }\n  boolean h(int n) { return n == 1; }\n}\n").unwrap();
    git(&lane, &["commit", "-q", "-am", "lane"]);
    std::fs::write(lane.join("src/A.java"), "class A {\n  boolean g(int n) { return n > 0; }\n  boolean h(int n) { return n < 1; }\n}\n").unwrap();
    std::fs::write(
        main.join("src/B.java"),
        "class B {\n  boolean k(int n) { return n == 2; }\n}\n",
    )
    .unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "main moves on"]);

    let lane_before = status_without_out(&lane);
    let main_before = status_without_out(&main);
    let output = Command::new(env!("CARGO_BIN_EXE_probatio"))
        .args([
            "mutate",
            "diff",
            "--package",
            lane.to_str().unwrap(),
            "--since",
            "main...HEAD",
            "--suite-command",
            "echo ok",
            "--no-confirm",
        ])
        .current_dir(&lane)
        .env("PROBATIO_CACHE_DIR", &cache)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value = json::parse(stdout.trim()).unwrap_or_else(|_| panic!("{stdout}"));
    assert_eq!(
        value.get("ok").and_then(Value::as_bool),
        Some(true),
        "{stdout}"
    );
    // Both lane lines (committed and uncommitted), never main's B.java.
    let summary = value.get("summary").and_then(Value::as_str).unwrap();
    assert!(
        summary.starts_with("2 changed lines in 1 file since main...HEAD"),
        "{summary}"
    );
    assert!(!stdout.contains("B.java"), "{stdout}");
    // The mutant tree is outside the worktree and outside the main checkout.
    // (A home path in an answer is written with `~`, so compare from the test folder's name on.)
    let tree = normal(
        value
            .get("treePath")
            .and_then(Value::as_str)
            .expect("treePath"),
    );
    let after_root = |path: &str| {
        path.split("lane-root")
            .nth(1)
            .map(str::to_string)
            .unwrap_or_default()
    };
    let tree_rel = after_root(&tree);
    assert!(tree_rel.contains("/cache/"), "{tree}");
    for checkout in [&lane, &main] {
        let rel = after_root(&normal(checkout.to_str().unwrap()));
        assert!(
            !tree_rel.starts_with(&format!("{rel}/")),
            "{tree} is inside {}",
            checkout.display()
        );
    }
    // Nothing was written in either checkout but the out folder, and the tree is gone again.
    assert_eq!(status_without_out(&lane), lane_before);
    assert_eq!(status_without_out(&main), main_before);
    assert!(
        lane.join(".probatio").is_dir(),
        "the out folder is in the lane: {stdout}"
    );
    assert_eq!(
        git(&main, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        2,
        "a mutant worktree is still registered"
    );
    let evidence = value.get("evidence").and_then(Value::as_str).unwrap();
    assert!(
        evidence.starts_with("probatio:.probatio/diff") && evidence.ends_with("/run#survivors"),
        "{evidence}"
    );
    let _ = std::fs::remove_dir_all(&root);
}
