//! Meta-Review #2 (`MR2-S-9`, `MR2-L-11`, `MR2-S-12`, `MR2-L-4`) regression tests for Probatio.
//!
//! Verifies:
//! - `4 MiB` MCP line cap with `8 KiB` prefix retention, iterative panic-free top-level
//!   primitive `"id"` extraction (`42 -> 42`, `"s" -> "s"`, `{"obj":1} -> null`), `-32600`
//!   error response, and session survival for subsequent `ping`.
//! - Case-sensitive short-flag matching in `chisel_chain_guard` (Maven `-T` threads only,
//!   rejecting `-t` `--toolchains` and `-b` `--builder`; pytest `-k` only, rejecting `-K`;
//!   CTest `-R`/`-V` only).
//! - Universal rejection of `@...` response files across all runners (`dotnet test @evil.rsp`,
//!   `mvn @...`, `gradle @...`, etc.).
//! - Strict ASCII printable token enforcement (rejecting `U+FF0D` fullwidth dash, Unicode
//!   dashes `U+2010..U+2015`/`U+2212`, and homoglyphs).
//! - Strict `mvn` and `gradle` lifecycle goal/task allowlist (accepting safe test/compile
//!   tasks incl. `:subproj:test`/`:subproj:check` while rejecting `gradle test publish`,
//!   `gradle test runEvilTask`, `mvn test deploy`, `mvn test exec:exec`, etc.).

use probatio::chisel_chain;
use probatio::git_util;
use probatio::json::{self, Value};
use probatio::mcp_guard::{extract_oversized_id, MAX_MCP_LINE_BYTES, OVERSIZED_ID_PREFIX_BYTES};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_repo(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("probatio-mr2-{label}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    let git = |args: &[&str]| {
        let out = git_util::git_cmd(&dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "mr2@example.com"]);
    git(&["config", "user.name", "MR2"]);
    git(&["config", "core.autocrlf", "false"]);
    dir
}

fn impact_run(cmd: &str) -> String {
    json::stringify_compact(&Value::object(vec![(
        "run",
        Value::Array(vec![Value::String(cmd.into())]),
    )]))
}

fn run_probatio(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_probatio"))
        .args(args)
        .current_dir(dir)
        .env_remove("PROBATIO_DIR")
        .output()
        .unwrap()
}

#[test]
fn mr2_s9_extract_oversized_id_unit_cases() {
    assert_eq!(MAX_MCP_LINE_BYTES, 4 * 1024 * 1024);
    assert_eq!(OVERSIZED_ID_PREFIX_BYTES, 8 * 1024);

    assert_eq!(
        extract_oversized_id(br#"{"jsonrpc":"2.0","id":42,"method":"ping","pad":"aaa"#),
        Some(Value::Int(42))
    );
    assert_eq!(
        extract_oversized_id(br#"{"jsonrpc":"2.0","id":-9,"pad":"aaa"#),
        Some(Value::Int(-9))
    );
    assert_eq!(
        extract_oversized_id(br#"{"jsonrpc":"2.0","id":2.5,"pad":"aaa"#),
        Some(Value::Float(2.5))
    );
    assert_eq!(
        extract_oversized_id(br#"{"jsonrpc":"2.0","id":"s","pad":"aaa"#),
        Some(Value::String("s".into()))
    );
    assert_eq!(
        extract_oversized_id(br#"{"jsonrpc":"2.0","\u0069d":"esc-\"ok\"","pad":"aaa"#),
        Some(Value::String("esc-\"ok\"".into()))
    );

    for raw in [
        &br#"{"jsonrpc":"2.0","id":{"obj":1},"pad":"aaa"#[..],
        br#"{"jsonrpc":"2.0","id":[1,2],"pad":"aaa"#,
        br#"{"jsonrpc":"2.0","id":true,"pad":"aaa"#,
        br#"{"jsonrpc":"2.0","id":false,"pad":"aaa"#,
        br#"{"jsonrpc":"2.0","id":null,"pad":"aaa"#,
        br#"{"jsonrpc":"2.0","id":1e9999,"pad":"aaa"#,
        br#"{"jsonrpc":"2.0","params":{"id":999},"pad":"aaa"#,
        br#"{"jsonrpc":"2.0","id":1,"id":{"obj":2},"pad":"aaa"#,
        br#"{"jsonrpc":"2.0","id":"unterminated"#,
        br#"{"jsonrpc":"2.0","id":12345"#,
    ] {
        assert_eq!(
            extract_oversized_id(raw),
            None,
            "unexpected id for {:?}",
            String::from_utf8_lossy(raw)
        );
    }

    // Truncated multi-byte UTF-8 and deep nesting must never panic or stack-overflow.
    let mut split_utf8 = br#"{"jsonrpc":"2.0","id":42,"pad":""#.to_vec();
    split_utf8.resize(OVERSIZED_ID_PREFIX_BYTES - 1, b'a');
    split_utf8.extend_from_slice("🦀".as_bytes());
    assert_eq!(extract_oversized_id(&split_utf8), Some(Value::Int(42)));

    let mut deep = br#"{"a":"#.to_vec();
    deep.extend(std::iter::repeat_n(b'{', 4000));
    assert_eq!(extract_oversized_id(&deep), None);
}

#[test]
fn mr2_s9_l11_live_probatio_mcp_oversized_4mib_preserves_id_and_session() {
    let repo = temp_repo("mcp-4m");
    let mut child = Command::new(env!("CARGO_BIN_EXE_probatio"))
        .arg("mcp")
        .current_dir(&repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();

    let pad = "A".repeat(MAX_MCP_LINE_BYTES + 512);
    let writer = std::thread::spawn(move || {
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":42,"method":"ping","params":{{"pad":"{pad}"}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":"s","method":"ping","params":{{"pad":"{pad}"}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":{{"obj":1}},"method":"ping","params":{{"pad":"{pad}"}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":[1,2],"method":"ping","params":{{"pad":"{pad}"}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","params":{{"id":999,"pad":"{pad}"}},"method":"ping"}}"#
        )
        .unwrap();
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":77,"method":"ping"}}"#).unwrap();
        stdin.flush().unwrap();
    });

    let mut reader = BufReader::new(stdout);
    let mut replies = Vec::new();
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap() > 0 {
        if !line.trim().is_empty() {
            replies
                .push(json::parse(line.trim()).unwrap_or_else(|e| panic!("bad json {e}: {line}")));
        }
        line.clear();
    }
    writer.join().unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "probatio mcp exited with {status:?}");
    assert_eq!(replies.len(), 7, "replies={replies:?}");

    assert_eq!(replies[0].get("id"), Some(&Value::Int(1)));
    assert!(replies[0].get("result").is_some());

    for (idx, expected_id) in [
        (1, Value::Int(42)),
        (2, Value::String("s".into())),
        (3, Value::Null),
        (4, Value::Null),
        (5, Value::Null),
    ] {
        assert_eq!(
            replies[idx].get("id"),
            Some(&expected_id),
            "reply[{idx}] id mismatch: {:?}",
            replies[idx]
        );
        assert_eq!(
            replies[idx]
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_int),
            Some(-32600),
            "reply[{idx}] must return -32600: {:?}",
            replies[idx]
        );
        let msg = replies[idx]
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(
            msg.contains("4194304"),
            "reply[{idx}] should report 4 MiB cap (4194304): {msg:?}"
        );
    }

    assert_eq!(replies[6].get("id"), Some(&Value::Int(77)));
    assert!(replies[6].get("result").is_some());

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn mr2_s12_l4_runner_guard_hardening_and_live_cli_refusal() {
    let forbidden = [
        // 1. Case-sensitive short-flag bypasses (`mvn -t` toolchains, `mvn -b` builder, `pytest -K`, etc.)
        "mvn -t evil.xml test",
        "mvn -t=evil.xml test",
        "mvn -b custom-builder test",
        "mvn -x test",
        "mvn -Q test",
        "mvn -O test",
        "pytest -K expr",
        "pytest -M slow",
        "pytest -V",
        "pytest -Q",
        "pytest -X",
        "pytest -S",
        "pytest -N 2",
        "cargo test -P mycrate",
        "cargo test -J 2",
        "cargo test -Q",
        "cargo test -V",
        "go test -V ./...",
        "go test -P 2 ./...",
        "dotnet test -V minimal",
        "ctest -r math",
        "ctest -v",
        "ctest -q",
        "ctest -e foo",
        "ctest -l unit",
        "ctest -J 2",
        "gradle -Q test",
        "rspec -T focus",
        "mocha -G foo",
        "mocha -T 1000",
        "mocha -B",
        "python -m unittest -K test_a",
        // 2. `@...` response files across all runners
        "dotnet test @evil.rsp",
        "dotnet test \"@evil.rsp\"",
        "dotnet test '@evil.rsp'",
        "dotnet test --filter=@evil.rsp",
        "dotnet test --filter @evil.rsp",
        "mvn @evil.args test",
        "mvn test @evil.args",
        "mvn -T @evil test",
        "gradle @evil.args test",
        "gradle test @evil.args",
        "gradle test --tests=@evil",
        "pytest @evil.args",
        "cargo test @evil",
        "cargo test -- @evil",
        "cargo nextest run -- @evil",
        "go test @evil",
        "node --test @evil",
        "jest @evil",
        "phpunit @evil",
        "ctest @evil",
        "rspec @evil",
        "mix test @evil",
        // 3. Non-ASCII / Unicode dashes (`U+FF0D`, `U+2010..U+2015`, `U+2212`) & homoglyphs
        "pytest \u{FF0D}o addopts=x",
        "pytest \u{2010}o addopts=x",
        "pytest \u{2011}o addopts=x",
        "pytest \u{2012}o addopts=x",
        "pytest \u{2013}o addopts=x",
        "pytest \u{2014}o addopts=x",
        "pytest \u{2015}o addopts=x",
        "pytest \u{2212}o addopts=x",
        "mvn \u{FF0D}f evil.xml test",
        "gradle \u{2212}I evil.gradle test",
        "pyt\u{0435}st tests/t.py",
        "cargo test --l\u{0456}b",
        "mvn t\u{0435}st",
        // 4. Arbitrary extra `gradle` & `mvn` tasks/goals or missing test task
        "gradle test publish",
        "gradle test runEvilTask",
        "gradle publish test",
        "gradle test deploy",
        "gradle test build",
        "gradle test clean",
        "gradle :subproj:test :subproj:publish",
        "gradle :subproj:runEvilTask",
        "gradle ::test",
        "gradle :../evil:test",
        "gradle :CON:test",
        "gradle testClasses",
        "gradle --tests test",
        "gradle test -- publish",
        "mvn test deploy",
        "mvn test install",
        "mvn test exec:exec",
        "mvn test org.codehaus.mojo:exec-maven-plugin:exec",
        "mvn test clean",
        "mvn compile",
        "mvn test-compile",
        "mvn -pl test",
        "mvn TEST",
        "mvn test -- deploy",
    ];
    for cmd in forbidden {
        let payload = impact_run(cmd);
        assert!(
            chisel_chain::parse_chisel_selection(&[], Some(&payload)).is_err(),
            "MR2-S-12/MR2-L-4 bypass accepted: {cmd:?}"
        );
    }

    let allowed = [
        "mvn test",
        "mvn verify",
        "mvn compile test",
        "mvn test-compile test",
        "mvn -T 2 test",
        "mvn -T=1C verify",
        "mvn -B -X -q -o test -Dtest=com.example.MathTest#testAdd",
        "mvn -pl submod verify",
        "gradle test",
        "gradle check",
        "gradle verify",
        "gradle checkTest",
        "gradle testClasses test",
        "gradle compile test",
        "gradle :subproj:test",
        "gradle :subproj:check",
        "gradle :libs:core-api:checkTest --offline",
        "gradle --tests com.example.MathTest :app:test",
        "pytest -q -k test_add tests/test_math.py::test_add",
        "ctest --output-on-failure -V -R math -E slow -j 2",
        "jest --runInBand --testNamePattern adds",
        "dotnet test --filter TestAdd -v minimal",
    ];
    for cmd in allowed {
        let payload = impact_run(cmd);
        assert!(
            chisel_chain::parse_chisel_selection(&[], Some(&payload)).is_ok(),
            "legitimate command rejected: {cmd:?}"
        );
    }

    // Live CLI proof against `probatio mutate diff --chisel-impact-json`.
    let repo = temp_repo("cli-guard");
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
    let git = |args: &[&str]| {
        let out = git_util::git_cmd(&repo).args(args).output().unwrap();
        assert!(out.status.success());
    };
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x >= 1\n").unwrap();

    for bad_cmd in [
        "dotnet test @evil.rsp",
        "mvn -t evil.xml test",
        "mvn test deploy",
        "mvn test exec:exec",
        "gradle test publish",
        "gradle test runEvilTask",
        "pytest -K expr",
        "pytest \u{FF0D}o addopts=x",
    ] {
        let impact = impact_run(bad_cmd);
        let out_dir = repo.join(".probatio/mr2-out");
        let out = run_probatio(
            &repo,
            &[
                "mutate",
                "diff",
                "--package",
                &repo.to_string_lossy(),
                "--since",
                "HEAD",
                "--out",
                &out_dir.to_string_lossy(),
                "--chisel-impact-json",
                &impact,
            ],
        );
        assert_eq!(
            out.status.code(),
            Some(1),
            "live CLI must refuse {bad_cmd:?}: stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    let _ = fs::remove_dir_all(&repo);
}
