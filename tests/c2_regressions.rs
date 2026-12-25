//! Combined Suite #2 regression tests (`C2-RT-1`, `C2-CB-7`, `C2-E2E-1`).

use probatio::chisel_chain;
use probatio::git_autocrlf;
use probatio::git_util;
use probatio::json::{self, Value};
use probatio::mcp::{reply_message, Surface};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("probatio-c2-{label}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn temp_repo(label: &str, set_local_autocrlf_false: bool) -> PathBuf {
    let dir = temp_dir(label);
    fs::create_dir_all(dir.join("src")).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "user.email", "test@example.com"]);
    git(&dir, &["config", "user.name", "Test"]);
    if set_local_autocrlf_false {
        git(&dir, &["config", "core.autocrlf", "false"]);
    }
    dir
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_util::git_cmd(dir).args(args).output().unwrap();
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

fn run_mcp(dir: &Path, payload: &str, expected: usize) -> Vec<Value> {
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
    let mut reader = BufReader::new(stdout);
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
        "mcp failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    replies
}

fn impact_run(cmd: &str) -> String {
    json::stringify_compact(&Value::object(vec![(
        "run",
        Value::Array(vec![Value::String(cmd.into())]),
    )]))
}

#[test]
fn c2_rt_1_runner_paths_obfuscation_node_and_all_exec_flags_rejected() {
    let forbidden_runs = [
        // 1. Non-bare runner paths, drive prefixes, extensions, quotes, invisibles
        "C:/evil/pytest.exe",
        r"C:\evil\pytest.exe",
        "C:pytest",
        "/usr/bin/pytest",
        "./pytest",
        "../pytest",
        "pytest.exe",
        "cargo.cmd test",
        "\"pytest\"",
        "py\"test\"",
        "pytest\u{200b}",
        // 2. Inner-quote and Unicode 15.1.0 invisible-char flag obfuscation
        "cargo test --con\"fig\"=build.rustc-wrapper=evil",
        "cargo test --con'fig'=build.rustc-wrapper=evil",
        "cargo test --con\u{200b}fig=x",
        "cargo test --con\u{feff}fig=x",
        "cargo test --con\u{202e}fig=x",
        "cargo test --con\u{00ad}fig=x",
        "cargo test --l\u{200b}ib",
        "cargo\u{00a0}test --lib",
        // 3. `node` must put `--test` FIRST and block unsafe flags & escaping paths
        "node canary.js --test",
        "node C:/evil/canary.js --test",
        "node --test ../outside.js",
        "node --test C:/evil/test.js",
        "node --test /tmp/test.js",
        "node --test --test-global-setup=evil.js",
        "node --test --test-global-setup evil.js",
        "node --test --TEST-GLOBAL-SETUP=evil.js",
        "node --test --test-reporter=evil.mjs",
        "node --test --test-reporter-destination=out.txt",
        "node --test --env-file=evil.env",
        "node --test --loader=evil.mjs",
        "node --test --import=evil.mjs",
        "node --test --require=evil.js",
        "node --test -r evil.js",
        "node --test -e 1",
        "node --test --eval=1",
        "node --test -p 1",
        "node --test --print=1",
        // 4. Go build/linker/vcs flags
        "go test -ldflags=-extld=evil.exe ./...",
        "go test -ldflags -extld=evil.exe ./...",
        "go test -LDFLAGS=-extld=evil.exe ./...",
        "go test -gcflags=all=-N",
        "go test -gcflags all=-N ./...",
        "go test -asmflags=all=-S ./...",
        "go test -buildvcs=true ./...",
        "go test --ldflags=-extld=evil.exe ./...",
        // 5. npm/pnpm/yarn script-shell & userconfig
        "npm test --script-shell=cmd.exe",
        "npm test --script-shell cmd.exe",
        "npm test --userconfig=evil.npmrc",
        "npm test --USERCONFIG evil.npmrc",
        // 6. gradle build-file & project-dir
        "gradle -b evil.gradle test",
        "gradle -bevil.gradle test",
        "gradle --build-file=evil.gradle test",
        "gradle --BUILD-FILE evil.gradle test",
        "gradle -p ../other test",
        "gradle -p../other test",
        "gradle --project-dir ../other test",
        "gradle --project-dir=../other test",
        // 7. mvn global-settings & settings
        "mvn -gs evil.xml test",
        "mvn -gsevil.xml test",
        "mvn --global-settings=evil.xml test",
        "mvn -s evil.xml test",
        "mvn -sevil.xml test",
        "mvn --settings=evil.xml test",
        "mvn -DargLine=-javaagent:evil.jar test",
        // 8. phpunit bootstrap & ini override
        "phpunit --bootstrap evil.php",
        "phpunit --bootstrap=evil.php",
        "phpunit -d auto_prepend_file=evil.php",
        "phpunit -dauto_prepend_file=evil.php",
        // 9. dotnet MSBuild properties (`-p:*`, `/p:*`, `--property`, `/property`)
        "dotnet test -p:PreBuildEvent=evil",
        "dotnet test /p:PreBuildEvent=evil",
        "dotnet test /P:PreBuildEvent=evil",
        "dotnet test --property:PreBuildEvent=evil",
        "dotnet test --property PreBuildEvent=evil",
        "dotnet test /property:PreBuildEvent=evil",
        "dotnet test -- /p:PreBuildEvent=evil",
        // 10. ctest test-dir & build-config
        "ctest --test-dir ../other",
        "ctest --test-dir=../other",
        "ctest -C Debug",
        "ctest -CDebug",
        "ctest -C=Debug",
        // 11. pytest warning/basetemp/import-mode/pyargs
        "pytest -W error",
        "pytest -Werror",
        "pytest --basetemp=../evil",
        "pytest --basetemp ../evil",
        "pytest --import-mode=importlib",
        "pytest --import-mode importlib",
        "pytest --pyargs evil",
    ];
    for cmd in forbidden_runs {
        let payload = impact_run(cmd);
        assert!(
            chisel_chain::parse_chisel_selection(&[], Some(&payload)).is_err(),
            "C2-RT-1 bypass accepted: {cmd}"
        );
    }

    let allowed_runs = [
        "cargo test -p mycrate",
        "cargo test --lib -- --nocapture test_add",
        "cargo nextest run -p mycrate",
        "node --test tests/math.test.js",
        "node --test --test-name-pattern=adds --test-only tests/math.test.js",
        "go test -v -run TestAdd ./...",
        "pytest -q -k test_add tests/test_math.py::test_add",
        "python3 -m unittest tests.test_math",
        "npm test -- --run",
        "dotnet test --filter TestAdd",
        "gradle test --tests com.example.MathTest",
        "mvn test -Dtest=MathTest",
        "phpunit --filter testAdd tests/MathTest.php",
        "ctest --output-on-failure -R math",
    ];
    for cmd in allowed_runs {
        let payload = impact_run(cmd);
        assert!(
            chisel_chain::parse_chisel_selection(&[], Some(&payload)).is_ok(),
            "legitimate runner command rejected: {cmd}"
        );
    }

    // LIVE CLI PROOF: `node <script.js> --test` NEVER executes arbitrary JS!
    let repo = temp_repo("rt1-live-node", true);
    let outside = temp_dir("rt1-live-outside");
    let marker = outside.join("canary_fired.txt");
    let js_body = format!(
        "const fs = require('fs'); fs.writeFileSync({}, 'CANARY_FIRED');\n",
        json::stringify_compact(&Value::String(marker.to_string_lossy().into_owned()))
    );
    let in_repo_canary = repo.join("canary.js");
    let abs_canary = outside.join("canary.js");
    fs::write(&in_repo_canary, &js_body).unwrap();
    fs::write(&abs_canary, &js_body).unwrap();
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x >= 1\n").unwrap();

    let abs_js = abs_canary.to_string_lossy().replace('\\', "/");
    for bad_cmd in [
        "node canary.js --test".to_string(),
        format!("node {abs_js} --test"),
        "node --test --test-global-setup=canary.js".to_string(),
        "C:/evil/pytest.exe".to_string(),
        "cargo test --con\"fig\"=build.rustc-wrapper=evil".to_string(),
        "cargo test --con\u{200b}fig=x".to_string(),
    ] {
        let impact = impact_run(&bad_cmd);
        let out_dir = repo.join(".probatio/rt1-out");
        let out = run_probatio(
            &repo,
            &[
                "mutate",
                "diff",
                "--package",
                &repo.to_string_lossy(),
                "--out",
                &out_dir.to_string_lossy(),
                "--chisel-impact-json",
                &impact,
            ],
        );
        assert_eq!(
            out.status.code(),
            Some(1),
            "live mutate diff must refuse {bad_cmd:?}: stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(!marker.exists(), "canary JS executed for {bad_cmd:?}!");
    }

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn c2_cb_7_mcp_rejects_non_primitive_jsonrpc_id_with_invalid_request() {
    let surface = Surface::all();
    for raw in [
        r#"{"jsonrpc":"2.0","id":{"obj":1},"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":[1,2],"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
    ] {
        let msg = json::parse(raw).unwrap();
        let line = reply_message(&msg, &surface).expect("must reply with error");
        let resp = json::parse(&line).unwrap();
        assert_eq!(resp.get("id"), Some(&Value::Null), "resp={line}");
        assert!(resp.get("result").is_none(), "resp={line}");
        assert_eq!(
            resp.get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_int),
            Some(-32600),
            "resp={line}"
        );
    }

    // Live stdio MCP server test: initialize + invalid object/array/bool IDs + valid follow-up.
    let repo = temp_repo("cb7-mcp", true);
    let payload = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":{\"obj\":1},\"method\":\"tools/list\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":[1,2],\"method\":\"tools/list\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":false,\"method\":\"ping\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":{\"obj\":2},\"method\":\"tools/call\",\"params\":{\"name\":\"schema\",\"arguments\":{}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":\"ok-str\",\"method\":\"ping\"}\n"
    );
    let replies = run_mcp(&repo, payload, 6);
    assert_eq!(replies.len(), 6, "replies={replies:?}");
    assert_eq!(replies[0].get("id").and_then(Value::as_int), Some(1));
    assert!(replies[0].get("result").is_some());

    for (idx, resp) in replies[1..5].iter().enumerate() {
        assert_eq!(
            resp.get("id"),
            Some(&Value::Null),
            "invalid id reply #{idx} must echo id:null: {resp:?}"
        );
        assert!(
            resp.get("result").is_none(),
            "invalid id reply #{idx} must not return result: {resp:?}"
        );
        assert_eq!(
            resp.get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_int),
            Some(-32600),
            "invalid id reply #{idx} must return -32600: {resp:?}"
        );
    }
    assert_eq!(replies[5].get("id").and_then(Value::as_str), Some("ok-str"));
    assert!(replies[5].get("result").is_some());

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn c2_e2e_1_windows_autocrlf_lookup_respects_local_config_worktrees_and_crlf_checkout() {
    // 1. Pure-Rust lookup unit proof (fake Git install dir + repo + linked worktree).
    let root = temp_dir("e2e1-unit");
    let fake_git_dir = root.join("FakeGit");
    fs::create_dir_all(fake_git_dir.join("cmd")).unwrap();
    fs::create_dir_all(fake_git_dir.join("mingw64/bin")).unwrap();
    fs::create_dir_all(fake_git_dir.join("etc")).unwrap();
    let fake_cmd_git = fake_git_dir.join("cmd/git.exe");
    let fake_mingw_git = fake_git_dir.join("mingw64/bin/git.exe");
    fs::write(&fake_cmd_git, b"").unwrap();
    fs::write(&fake_mingw_git, b"").unwrap();
    fs::write(
        fake_git_dir.join("etc/gitconfig"),
        "[core]\n\tautocrlf = true # windows default\n\tfscache = true\n",
    )
    .unwrap();

    let fake_repo = root.join("repo");
    fs::create_dir_all(fake_repo.join(".git/worktrees/wt1")).unwrap();
    fs::create_dir_all(fake_repo.join("src/nested")).unwrap();
    fs::write(
        fake_repo.join(".git/config"),
        "[core]\n\tfilemode = false\n",
    )
    .unwrap();
    let fake_wt = root.join("wt1");
    fs::create_dir_all(fake_wt.join("sub")).unwrap();
    fs::write(
        fake_wt.join(".git"),
        format!(
            "gitdir: {}\n",
            fake_repo
                .join(".git/worktrees/wt1")
                .to_string_lossy()
                .replace('\\', "/")
        ),
    )
    .unwrap();
    fs::write(fake_repo.join(".git/worktrees/wt1/commondir"), "../..\n").unwrap();

    // Unset locally -> inherits system `core.autocrlf=true` for repo, subdir, and linked worktree.
    assert_eq!(
        git_autocrlf::windows_system_autocrlf_arg(&fake_cmd_git, &fake_repo).as_deref(),
        Some("core.autocrlf=true")
    );
    assert_eq!(
        git_autocrlf::windows_system_autocrlf_arg(&fake_mingw_git, &fake_repo.join("src/nested"))
            .as_deref(),
        Some("core.autocrlf=true")
    );
    assert_eq!(
        git_autocrlf::windows_system_autocrlf_arg(&fake_cmd_git, &fake_wt.join("sub")).as_deref(),
        Some("core.autocrlf=true")
    );

    // Explicit local `core.autocrlf = false` wins in BOTH main repo AND linked worktree!
    fs::write(
        fake_repo.join(".git/config"),
        "[core]\n\tautocrlf = false\n",
    )
    .unwrap();
    assert_eq!(
        git_autocrlf::windows_system_autocrlf_arg(&fake_cmd_git, &fake_repo),
        None
    );
    assert_eq!(
        git_autocrlf::windows_system_autocrlf_arg(&fake_cmd_git, &fake_wt.join("sub")),
        None
    );

    // Unsafe value in system gitconfig is rejected.
    assert_eq!(
        git_autocrlf::parse_core_autocrlf("[core]\n\tautocrlf = !evil\n"),
        None
    );
    assert_eq!(
        git_autocrlf::parse_core_autocrlf("[core]\n\tautocrlf = input\n"),
        Some("input")
    );

    // 2. Live Windows CRLF checkout provenance & mutate diff receipt check (no local autocrlf).
    let live_repo = temp_repo("e2e1-live", false);
    let _ = git_util::git_output(&live_repo, &["config", "--unset-all", "core.autocrlf"]);
    fs::write(
        live_repo.join("src/calc.py"),
        "def add(a, b):\n    return a > 0\n",
    )
    .unwrap();
    git(&live_repo, &["add", "."]);
    git(&live_repo, &["commit", "-q", "-m", "base"]);
    fs::write(
        live_repo.join("src/calc.py"),
        "def add(a, b):\n    return a >= 1\n",
    )
    .unwrap();
    git(&live_repo, &["add", "."]);
    git(&live_repo, &["commit", "-q", "-m", "head"]);
    let head_tree = git(&live_repo, &["rev-parse", "HEAD^{tree}"])
        .trim()
        .to_string();

    let sys_git = git_util::system_git().expect("trusted system git must resolve");
    let sys_autocrlf = git_autocrlf::read_system_git_autocrlf(&sys_git);
    if cfg!(windows) && sys_autocrlf == Some("true") {
        // Real Windows CRLF checkout (`rm && git checkout -- .`), matching `C2-E2E-1`.
        fs::remove_file(live_repo.join("src/calc.py")).unwrap();
        git(&live_repo, &["checkout", "--", "."]);
        let disk_bytes = fs::read(live_repo.join("src/calc.py")).unwrap();
        assert!(
            disk_bytes.windows(2).any(|w| w == b"\r\n"),
            "expected CRLF bytes after Windows checkout"
        );
        // Rewrite identical CRLF bytes so mtime changes while content stays CRLF.
        fs::write(live_repo.join("src/calc.py"), &disk_bytes).unwrap();
        let status = git(&live_repo, &["status", "--porcelain"]);
        assert!(
            status.trim().is_empty(),
            "CRLF checkout must be clean under system core.autocrlf=true: {status:?}"
        );
        let prov = git_util::compute_provenance(&live_repo, None);
        assert_eq!(
            prov.git_tree.as_deref(),
            Some(head_tree.as_str()),
            "CRLF checkout git_tree must match HEAD^{{tree}}"
        );
        // Live `probatio mutate diff --since HEAD~1...HEAD` writes exact HEAD^{tree} receipt.
        let diff_out = live_repo.join(".probatio/e2e1-diff");
        let run = run_probatio(
            &live_repo,
            &[
                "mutate",
                "diff",
                "--package",
                &live_repo.to_string_lossy(),
                "--since",
                "HEAD~1...HEAD",
                "--out",
                &diff_out.to_string_lossy(),
                "--suite-command",
                "echo '# tests 1' && echo '# pass 1'",
                "--no-confirm",
            ],
        );
        assert_eq!(run.status.code(), Some(0));
        let receipt =
            json::parse(&fs::read_to_string(diff_out.join("receipt.json")).unwrap()).unwrap();
        assert_eq!(
            receipt.get("git_tree").and_then(Value::as_str),
            Some(head_tree.as_str())
        );

        // Linked worktree with CRLF checkout must ALSO match HEAD^{tree}.
        let wt_dir = temp_dir("e2e1-live-wt");
        let _ = fs::remove_dir_all(&wt_dir);
        git(
            &live_repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "crlf-wt",
                wt_dir.to_str().unwrap(),
            ],
        );
        let wt_bytes = fs::read(wt_dir.join("src/calc.py")).unwrap();
        assert!(wt_bytes.windows(2).any(|w| w == b"\r\n"));
        let wt_prov = git_util::compute_provenance(&wt_dir, None);
        assert_eq!(
            wt_prov.git_tree.as_deref(),
            Some(head_tree.as_str()),
            "linked worktree CRLF checkout git_tree must match HEAD^{{tree}}"
        );
        let _ = git_util::git_output(
            &live_repo,
            &["worktree", "remove", "--force", wt_dir.to_str().unwrap()],
        );
        let _ = fs::remove_dir_all(&wt_dir);

        // Setting local `core.autocrlf = false` must NOT be overridden by system `true`.
        git(&live_repo, &["config", "core.autocrlf", "false"]);
        assert_eq!(
            git_autocrlf::windows_system_autocrlf_arg(&sys_git, &live_repo),
            None
        );
        let effective = git(&live_repo, &["config", "--get", "core.autocrlf"]);
        assert_eq!(effective.trim(), "false");
    }

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&live_repo);
}
