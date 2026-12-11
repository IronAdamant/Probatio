//! Lanes live in git worktrees. `mutate diff` on a worktree with `since: <base>...HEAD` scores the
//! lane's own changes, makes its mutant tree outside the worktree, and writes nothing into the
//! worktree but its own out folder (`.probatio/`, which ignores itself).

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::Stdio;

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

/// A main checkout and a lane worktree on branch `lane`: one committed change on the lane, one
/// still uncommitted, and one on main the lane never had.
fn make_lane(root: &Path) -> (PathBuf, PathBuf) {
    let main = root.join("main");
    let lane = root.join("lane");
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

    (main, lane)
}

#[test]
fn a_diff_in_a_lane_worktree_scores_the_lane_and_writes_only_its_out_folder() {
    let root = common::TempDir::new("lane-root");
    let _ = std::fs::remove_dir_all(&root);
    let (main, lane) = make_lane(&root);
    let cache = root.join("cache");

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

/// One `tools/call` to a `probatio mcp` server started in `dir`; the whole `result`.
fn mcp_call(dir: &Path, cache: &Path, name: &str, arguments: &Value) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_probatio"))
        .arg("mcp")
        .current_dir(dir)
        .env("PROBATIO_CACHE_DIR", cache)
        .env_remove("MEM_HARNESS_TOOL_PREFIX")
        .env_remove("PROBATIO_TOOLS")
        .env_remove("PROBATIO_DISABLE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let request = Value::object(vec![
        ("jsonrpc", Value::String("2.0".into())),
        ("id", Value::Int(1)),
        ("method", Value::String("tools/call".into())),
        (
            "params",
            Value::object(vec![
                ("name", Value::String(name.into())),
                ("arguments", arguments.clone()),
            ]),
        ),
    ]);
    writeln!(stdin, "{}", json::stringify_compact(&request)).unwrap();
    stdin.flush().unwrap();
    let result = loop {
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        assert!(!line.trim().is_empty(), "the server closed stdout");
        let reply = json::parse(line.trim()).unwrap();
        if reply.get("id").and_then(Value::as_int) == Some(1) {
            break reply
                .get("result")
                .cloned()
                .unwrap_or_else(|| panic!("{line}"));
        }
    };
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn texts(result: &Value) -> Vec<String> {
    match result.get("content") {
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Field report 2026-12-11: a lane reviewer's server runs in the main checkout. `mutate_diff`
/// with `worktree_root` scores the lane's own diff, runs the baseline in the mutant tree (a suite
/// that writes where it runs leaves the lane as it was), writes nothing in either checkout but the
/// lane's `.probatio/`, and answers with the table first. A
/// package outside the worktree (the main checkout, passed by habit) is refused.
#[test]
fn a_reviewer_in_the_main_checkout_scores_a_lane_through_mcp_with_worktree_root() {
    let root = common::TempDir::new("lane-mcp");
    let _ = std::fs::remove_dir_all(&root);
    let (main, lane) = make_lane(&root);
    let cache = root.join("cache");
    let lane_before = status_without_out(&lane);
    let main_before = status_without_out(&main);
    let arguments = |extra: Vec<(&str, Value)>| {
        let mut fields = vec![
            ("worktree_root", Value::String(lane.display().to_string())),
            ("since", Value::String("main...HEAD".into())),
            // Writes in the folder it runs in: the baseline must not run in the lane.
            (
                "suiteCommand",
                Value::String("echo x > ran.txt && echo ok".into()),
            ),
            ("confirm", Value::Bool(false)),
        ];
        fields.extend(extra);
        Value::object(fields)
    };
    // The lane's cargo target folder, as cargo leaves it, built from the lane's source.
    let target = root.join("lane-target");
    let debug = target.join("debug");
    std::fs::create_dir_all(debug.join(".fingerprint/a-1")).unwrap();
    std::fs::create_dir_all(debug.join("deps")).unwrap();
    std::fs::create_dir_all(debug.join("incremental")).unwrap();
    let source = lane.join("src/A.java").display().to_string();
    std::fs::write(
        debug.join("deps/a-1.d"),
        format!("out: {source}\n\n{source}:\n"),
    )
    .unwrap();
    std::fs::write(debug.join("deps/liba-1.rlib"), "artifact").unwrap();
    std::fs::write(debug.join(".fingerprint/a-1/lib-a"), "fp").unwrap();
    std::fs::write(debug.join("incremental/cache.bin"), "rustc cache").unwrap();
    let stamps = |dir: &Path| {
        let mut found = Vec::new();
        for sub in [
            "deps/a-1.d",
            "deps/liba-1.rlib",
            ".fingerprint/a-1/lib-a",
            "incremental/cache.bin",
        ] {
            let meta = std::fs::metadata(dir.join("debug").join(sub)).unwrap();
            found.push((sub, meta.len(), meta.modified().unwrap()));
        }
        found
    };
    let stamps_before = stamps(&target);
    let result = mcp_call(
        &main,
        &cache,
        "mutate_diff",
        &arguments(vec![(
            "targetDir",
            Value::String(target.display().to_string()),
        )]),
    );
    let blocks = texts(&result);
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert!(
        blocks[0].starts_with("| file:line | change | outcome |\n|---|---|---|\n| src/A.java:"),
        "the table comes first: {}",
        blocks[0]
    );
    assert!(blocks[0].contains("| survived |"), "{}", blocks[0]);
    assert!(
        blocks[0].lines().last().unwrap().starts_with("Totals: "),
        "{}",
        blocks[0]
    );
    let value = json::parse(&blocks[1]).unwrap();
    assert!(value.get("table").is_none(), "the JSON repeats the table");
    assert_eq!(
        value.get("ok").and_then(Value::as_bool),
        Some(true),
        "{}",
        blocks[1]
    );
    let summary = value.get("summary").and_then(Value::as_str).unwrap();
    assert!(
        summary.starts_with("2 changed lines in 1 file since main...HEAD"),
        "{summary}"
    );
    assert_eq!(
        value.get("baselineIn").and_then(Value::as_str),
        Some("mutant tree"),
        "{}",
        blocks[1]
    );
    assert!(!blocks[1].contains("B.java"), "{}", blocks[1]);
    // The mutant build folder started as a copy of the lane's target, which was only read.
    let seeded = value.get("targetDir").expect("targetDir is reported");
    assert_eq!(
        seeded.get("copiedFiles").and_then(Value::as_int),
        Some(3),
        "{}",
        blocks[1]
    );
    assert_eq!(
        stamps(&target),
        stamps_before,
        "the lane's target folder was written"
    );
    // The estimate states what the copy costs per tree, from the folder, without copying.
    let estimate = mcp_call(
        &main,
        &cache,
        "mutate_diff",
        &arguments(vec![
            ("estimate", Value::Bool(true)),
            ("targetDir", Value::String(target.display().to_string())),
        ]),
    );
    let estimate = estimate.get("structuredContent").unwrap();
    let summary = estimate.get("summary").and_then(Value::as_str).unwrap();
    assert!(
        summary.contains("targetDir: 3 files, 1 MB, copied into each mutant tree (1 here) once"),
        "{summary}"
    );
    let copy = estimate
        .get("estimate")
        .and_then(|value| value.get("targetDirCopy"))
        .expect("targetDirCopy");
    assert_eq!(copy.get("files").and_then(Value::as_int), Some(3));
    assert_eq!(stamps(&target), stamps_before);
    // The lane's out folder holds the run; the main checkout, where the server runs, has none.
    assert!(lane.join(".probatio").is_dir());
    assert!(
        !main.join(".probatio").exists(),
        "the main checkout was written"
    );
    assert_eq!(status_without_out(&lane), lane_before);
    assert_eq!(status_without_out(&main), main_before);
    assert_eq!(
        git(&main, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        2,
        "a mutant worktree is still registered"
    );

    let outside = mcp_call(
        &main,
        &cache,
        "mutate_diff",
        &arguments(vec![("package", Value::String(main.display().to_string()))]),
    );
    assert_eq!(outside.get("isError").and_then(Value::as_bool), Some(true));
    let refusal = texts(&outside).join("\n");
    assert!(refusal.contains("is outside --worktree-root"), "{refusal}");
    assert!(refusal.contains("Nothing ran"), "{refusal}");
    assert!(
        !main.join(".probatio").exists(),
        "the refusal wrote the main checkout"
    );
}
