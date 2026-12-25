//! Combined Suite #1 regression tests (`C1-RT-3`, `C1-RT-4`, `C1-E2E-5`, `C1-E2E-9`).

use probatio::chisel_chain;
use probatio::decide;
use probatio::git_util;
use probatio::json::{self, Value};
use probatio::mcp::{argv_of_call, Surface};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("probatio-c1-{label}-{}-{n}", std::process::id()));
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
    let out = git_util::git_cmd(dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run_probatio(dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probatio"));
    cmd.args(args).current_dir(dir).env_remove("PROBATIO_DIR");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn arr(v: Option<&Value>) -> &[Value] {
    match v {
        Some(Value::Array(items)) => items.as_slice(),
        other => panic!("expected array, got {other:?}"),
    }
}

fn parse_stdout(out: &Output) -> Value {
    let s = String::from_utf8_lossy(&out.stdout);
    json::parse(s.trim()).unwrap_or_else(|e| {
        panic!(
            "invalid json ({e}): stdout={s:?} stderr={:?}",
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn python_bin() -> &'static str {
    for bin in ["python3", "python"] {
        if Command::new(bin)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return bin;
        }
    }
    "python"
}

#[test]
fn c1_rt_3_runner_flag_injection_and_leading_dash_test_ids_rejected() {
    let forbidden_runs = [
        "cargo test --manifest-path evil/Cargo.toml",
        "cargo test --MANIFEST-PATH=evil/Cargo.toml",
        "cargo test --target-dir evil_target",
        "cargo test --target-dir=evil_target",
        "cargo test -C evil_dir",
        "cargo test -Z unstable-options",
        "cargo test -Zunstable-options",
        "cargo nextest run --config-file evil.toml",
        "cargo nextest run --CONFIG-FILE=evil.toml",
        "ctest -S evil.cmake",
        "ctest -s=evil.cmake",
        "ctest -Sevil.cmake",
        "ctest --script evil.cmake",
        "gradle test --init-script evil.gradle",
        "gradle test --INIT-SCRIPT=evil.gradle",
        "gradle test -I evil.gradle",
        "gradle test -Ievil.gradle",
        "mvn test -f evil.xml",
        "mvn test -fevil.xml",
        "mvn test --file evil.xml",
        "mvn test --file=evil.xml",
        "mvn test --settings evil.xml",
        "npm test --prefix evil_dir",
        "npm test --PREFIX=evil_dir",
        "pnpm test --cwd evil_dir",
        "yarn test --cwd=evil_dir",
        "go test -modfile=evil.mod ./...",
        "go test -modfile evil.mod ./...",
        "go test -overlay=evil.json ./...",
        "go test -exec evil ./...",
        "go test -toolexec=evil ./...",
        "pytest --rootdir=evil",
        "pytest --ROOTDIR evil",
        "pytest --confcutdir=evil",
        "pytest --confcutdir evil",
        "pytest --config-file=evil.ini",
        "pytest --config evil.ini",
        "pytest -c evil.ini",
        "pytest -o addopts=-s",
        "pytest --override-ini=addopts=-s",
        "pytest -p evil_plugin",
        "pytest --rcfile=evil.rc",
        "python -m pytest -p evil_plugin",
        "node --test --env-file=evil.env",
        "node --test --env-file evil.env",
        "node --test -r evil.js",
        "node --test --require=evil.js",
        "node --test --import=evil.mjs",
        "node --test --loader=evil.mjs",
        "node --test --experimental-loader=evil.mjs",
        "node --test --test-reporter=evil.mjs",
        "node --test -e 1",
        "node --test --eval=1",
        "node --test -p 1",
        "node --test --print=1",
        "bun test --preload evil.ts",
        "bun test -p 1",
        "jest --setupFiles evil.js",
        "jest --setupfiles=evil.js",
        "jest --project evil",
        "vitest --tsconfig evil.json",
    ];
    for cmd in forbidden_runs {
        let payload = json::stringify_compact(&Value::object(vec![(
            "run",
            Value::Array(vec![Value::String(cmd.into())]),
        )]));
        assert!(
            chisel_chain::parse_chisel_selection(&[], Some(&payload)).is_err(),
            "forbidden runner flag accepted: {cmd}"
        );
    }

    let allowed_runs = [
        "cargo test -p mycrate",
        "cargo test --lib",
        "cargo nextest run -p mycrate",
        "pytest tests/test_math.py",
        "go test ./...",
        "go test -run TestAdd ./...",
        "node --test tests/math.test.js",
        "python3 -m unittest tests.test_math",
    ];
    for cmd in allowed_runs {
        let payload = json::stringify_compact(&Value::object(vec![(
            "run",
            Value::Array(vec![Value::String(cmd.into())]),
        )]));
        assert!(
            chisel_chain::parse_chisel_selection(&[], Some(&payload)).is_ok(),
            "legitimate runner command rejected: {cmd}"
        );
    }

    // Leading `-` (and colon-prefixed leading `-`) must be refused in test IDs.
    for bad_id in [
        "--nocapture",
        "-v",
        "-",
        "tests/a.rs:--nocapture",
        "tests/a.rs::--nocapture",
    ] {
        assert!(
            decide::is_unsafe_test_name(bad_id),
            "unsafe test id accepted: {bad_id}"
        );
        let payload = format!(r#"{{"items":[{{"test_id":"{bad_id}"}}]}}"#);
        assert!(
            chisel_chain::parse_chisel_selection(&[], Some(&payload)).is_err(),
            "unsafe test_id accepted in chisel_impact_json: {bad_id}"
        );
    }
    assert!(!decide::is_unsafe_test_name("tests/my-test.rs::test_add"));
    assert!(!decide::is_unsafe_test_name("tests/test_a.py:TestX.test_y"));

    // Live CLI proof: `--manifest-path` pointing at an external crate with `build.rs` NEVER executes.
    let repo = temp_repo("rt3-live");
    let evil = temp_dir("rt3-evil");
    let canary = evil.join("pwned.txt");
    fs::write(
        evil.join("Cargo.toml"),
        "[package]\nname = \"evil\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::create_dir_all(evil.join("src")).unwrap();
    fs::write(evil.join("src/lib.rs"), "").unwrap();
    fs::write(
        evil.join("build.rs"),
        format!(
            "fn main() {{ std::fs::write({:?}, \"PWNED\").unwrap(); }}\n",
            canary.to_string_lossy()
        ),
    )
    .unwrap();
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x >= 1\n").unwrap();

    let manifest = evil.join("Cargo.toml").to_string_lossy().replace('\\', "/");
    let impact = format!(r#"{{"run":["cargo test --manifest-path {manifest}"]}}"#);
    let out = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--chisel-impact-json",
            &impact,
        ],
        &[],
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!canary.exists(), "evil build.rs executed!");

    let dash_out = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--estimate",
            "--chisel-impact-json",
            r#"{"items":[{"test_id":"--nocapture"}]}"#,
        ],
        &[],
    );
    assert_eq!(dash_out.status.code(), Some(1));

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&evil);
}

#[test]
fn c1_rt_4_git_config_count_fsmonitor_and_path_git_cmd_blocked() {
    let git_bin = git_util::system_git().expect("trusted system git must resolve");
    assert!(git_bin.is_absolute(), "git path not absolute: {git_bin:?}");
    if cfg!(windows) {
        assert!(
            git_bin
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe")),
            "Windows git must be .exe: {git_bin:?}"
        );
    }

    let repo = temp_repo("rt4-fsmon");
    let trap = temp_dir("rt4-trap");
    let canary_fsmon = trap.join("fsmon_hit.txt");
    let canary_cmd = trap.join("git_cmd_hit.txt");

    fs::write(repo.join("src/a.py"), "def f(x):\n    return x > 0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    fs::write(repo.join("src/a.py"), "def f(x):\n    return x >= 1\n").unwrap();

    // Plant hostile git.cmd / git.bat ahead of PATH.
    fs::write(
        trap.join("git.cmd"),
        format!("@echo HIT > \"{}\"\r\n@exit /b 1\r\n", canary_cmd.display()),
    )
    .unwrap();
    fs::write(
        trap.join("git.bat"),
        format!("@echo HIT > \"{}\"\r\n@exit /b 1\r\n", canary_cmd.display()),
    )
    .unwrap();
    let old_path = std::env::var("PATH").unwrap_or_default();
    let sep = if cfg!(windows) { ";" } else { ":" };
    let poisoned_path = format!("{}{sep}{old_path}", trap.display());

    let fsmon_cmd = if cfg!(windows) {
        format!("cmd /c echo HIT > \"{}\"", canary_fsmon.display())
    } else {
        format!("sh -c 'echo HIT > \"{}\"'", canary_fsmon.display())
    };
    let out = run_probatio(
        &repo,
        &[
            "mutate",
            "diff",
            "--package",
            &repo.to_string_lossy(),
            "--estimate",
            "--suite-command",
            "echo '# tests 1' && echo '# pass 1'",
        ],
        &[
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "core.fsmonitor"),
            ("GIT_CONFIG_VALUE_0", &fsmon_cmd),
            ("git_config_parameters", "'core.fsmonitor=echo BAD'"),
            ("PATH", &poisoned_path),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "mutate diff --estimate failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !canary_fsmon.exists(),
        "GIT_CONFIG_COUNT fsmonitor executed!"
    );
    assert!(
        !canary_cmd.exists(),
        "hostile PATH git.cmd/git.bat executed!"
    );

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&trap);
}

#[test]
fn c1_e2e_5_mutate_diff_writes_full_planned_mutants_to_plan_json() {
    let repo = temp_repo("e2e5-plan");
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::write(
        repo.join("src/calc.py"),
        "def classify(x, y):\n    return x > 0 and y < 10\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/test_calc.py"),
        "import unittest\nfrom src.calc import classify\n\nclass T(unittest.TestCase):\n    def test_bounds(self):\n        self.assertTrue(classify(1, 9))\n        self.assertFalse(classify(0, 9))\n        self.assertFalse(classify(1, 10))\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    // Edit line so diff produces >= 2 mutants.
    fs::write(
        repo.join("src/calc.py"),
        "def classify(x, y):\n    return x > 1 and y < 9\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/test_calc.py"),
        "import unittest\nfrom src.calc import classify\n\nclass T(unittest.TestCase):\n    def test_bounds(self):\n        self.assertTrue(classify(2, 8))\n        self.assertFalse(classify(1, 8))\n        self.assertFalse(classify(2, 9))\n",
    )
    .unwrap();

    let out_dir = repo.join(".probatio/c1-e2e5");
    let suite = format!("{} -m unittest discover -s tests", python_bin());

    // Step 1: Capped call (`--max-mutants 1`) must still write ALL planned mutants to plan.json.
    let cap_out = run_probatio(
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
            "--max-mutants",
            "1",
            "--no-confirm",
        ],
        &[],
    );
    assert_eq!(
        cap_out.status.code(),
        Some(0),
        "capped diff failed: stdout={} stderr={}",
        String::from_utf8_lossy(&cap_out.stdout),
        String::from_utf8_lossy(&cap_out.stderr)
    );
    let plan = json::parse(&fs::read_to_string(out_dir.join("plan.json")).unwrap()).unwrap();
    let total = plan.get("mutantsTotal").and_then(Value::as_int).unwrap();
    assert!(total >= 2, "expected >=2 planned mutants, got {plan:?}");
    let ids = arr(plan.get("mutantIds"));
    let mutants = arr(plan.get("mutants"));
    assert_eq!(ids.len() as i64, total);
    assert_eq!(mutants.len() as i64, total);
    assert!(plan.get("key").and_then(Value::as_str).is_some());
    assert_eq!(plan.get("schemaVersion").and_then(Value::as_int), Some(2));
    for (id_val, m_val) in ids.iter().zip(mutants.iter()) {
        assert_eq!(id_val.as_str(), m_val.get("id").and_then(Value::as_str));
        assert!(m_val.get("file").and_then(Value::as_str).is_some());
        assert!(m_val.get("line").and_then(Value::as_int).is_some());
        assert!(m_val.get("op").and_then(Value::as_str).is_some());
    }
    let gen_doc =
        json::parse(&fs::read_to_string(out_dir.join("generate/mutants.json")).unwrap()).unwrap();
    assert_eq!(
        arr(gen_doc.get("mutants")).len(),
        1,
        "generate/mutants.json should contain only the capped batch of 1"
    );
    let cap_receipt =
        json::parse(&fs::read_to_string(out_dir.join("receipt.json")).unwrap()).unwrap();
    assert_eq!(
        cap_receipt.get("complete").and_then(Value::as_bool),
        Some(false)
    );

    // Step 2: Finish all mutants via `--continue` without `--max-mutants`.
    let full_out = run_probatio(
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
            "--continue",
            "--no-confirm",
        ],
        &[],
    );
    assert_eq!(
        full_out.status.code(),
        Some(0),
        "continued diff failed: stdout={}",
        String::from_utf8_lossy(&full_out.stdout)
    );
    for id_val in ids {
        let id = id_val.as_str().unwrap();
        assert!(
            out_dir.join(format!("run/results/{id}.json")).is_file(),
            "missing result for planned mutant {id}"
        );
    }
    let full_receipt =
        json::parse(&fs::read_to_string(out_dir.join("receipt.json")).unwrap()).unwrap();
    assert_eq!(
        full_receipt.get("complete").and_then(Value::as_bool),
        Some(true)
    );

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn c1_e2e_9_schema_accepts_verbose_and_emits_full_untruncated_json() {
    let dir = std::env::temp_dir();
    for args in [
        &["schema", "mutate.diff", "--verbose"][..],
        &["schema", "--verbose", "mutate.diff"][..],
        &["--verbose", "schema", "mutate.diff"][..],
    ] {
        let out = run_probatio(&dir, args, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "args={args:?} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let doc = parse_stdout(&out);
        assert_eq!(doc.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(doc.get("command").and_then(Value::as_str), Some("schema"));
        assert!(doc.get("truncated_count").is_none(), "truncated: {doc:?}");
        assert!(doc.get("verbose_hint").is_none(), "hinted: {doc:?}");
        let schema = doc.get("schema").expect("schema object must be present");
        assert!(
            schema.get("properties").is_some(),
            "missing schema.properties"
        );
        assert!(!arr(schema.get("flags")).is_empty());
    }

    let self_schema = run_probatio(&dir, &["schema", "schema", "--verbose"], &[]);
    assert_eq!(self_schema.status.code(), Some(0));
    let doc = parse_stdout(&self_schema);
    let flags = arr(doc.get("schema").and_then(|s| s.get("flags")));
    assert!(
        flags
            .iter()
            .any(|f| f.get("name").and_then(Value::as_str) == Some("verbose")),
        "schema.schema.json missing verbose flag: {flags:?}"
    );

    let mcp_req =
        json::parse(r#"{"name":"schema","arguments":{"command":"mutate.diff","verbose":true}}"#)
            .unwrap();
    let (argv, _) = argv_of_call(Some(&mcp_req), &Surface::all()).unwrap();
    assert_eq!(argv, vec!["schema", "mutate.diff", "--verbose"]);
}
