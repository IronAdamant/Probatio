//! `mutate patch`: score one change you give as a unified diff, the way a mutant is scored.
//! The usual use is "undo this fix: the named test must fail". The diff is applied in a mutant
//! tree, never in your tree; the suite (or the named tests) runs once without it, where it must
//! pass, and once with it. A test that fails with the diff applied noticed it (killed); a suite
//! that still passes did not (survived).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::args::Flags;
use crate::decide::Verdict;
use crate::envelope::Envelope;
use crate::json::Value;

const COMMAND: &str = "mutate.patch";

pub fn patch(flags: &Flags) -> Envelope {
    if flags.bool("low-priority", false) {
        crate::process::lower_priority();
    }
    let Some(package) = flags.get("package").map(PathBuf::from) else {
        return Envelope::new(
            false,
            COMMAND,
            "missing --package",
            "Pass --package, the project whose tests should notice the diff.",
        );
    };
    if !package.is_dir() {
        return Envelope::new(
            false,
            COMMAND,
            format!("--package {} is not a directory", package.display()),
            "Pass the project directory.",
        );
    }
    let given = flags.get("patch").filter(|text| !text.trim().is_empty());
    let faults = flags.get("faults").filter(|text| !text.trim().is_empty());
    let given = match (given, faults) {
        (Some(_), Some(_)) => return Envelope::new(false, COMMAND, "both --patch and --faults given", "Pass one: --patch for a unified diff, or --faults for a list of seeded faults."),
        (None, None) => return Envelope::new(false, COMMAND, "missing --patch or --faults", "Pass --patch (a unified diff, as --patch=<text>, or a file that holds one) or --faults (a list of faults, as --faults=<JSON array>, or a file that holds one)."),
        (given, _) => given,
    };
    let explicit_ms = match flags.parse_int("timeout-ms") {
        Ok(value) => value,
        Err(message) => {
            return Envelope::new(
                false,
                COMMAND,
                message,
                "Pass --timeout-ms as a whole number of milliseconds.",
            )
        }
    };
    let template = match crate::runner::suite_command(flags, &package) {
        Ok(command) => command,
        Err(message) => {
            return Envelope::new(
                false,
                COMMAND,
                message,
                "Pass --suite-command for a layout this binary does not discover.",
            )
        }
    };
    // No timeoutMs: three times the suite's measured baseline from the package's mutate diff
    // records (the same suite command), never under the default.
    let clock = match explicit_ms {
        Some(ms) => crate::runner::Clock {
            ms: ms.max(1),
            basis: "the timeoutMs you passed".into(),
        },
        None => crate::runner::Clock::fitted(crate::diffscope::measured_baseline(
            &crate::diffscope::default_diff_out(&package),
            &template,
        )),
    };
    let timeout_ms = clock.ms;
    let names: Vec<String> = flags
        .texts("tests")
        .into_iter()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    let Some(given) = given else {
        let faults = faults.unwrap_or_default();
        return crate::faults::run(flags, &package, faults, &template, &names, clock);
    };
    let suite = match suite_with_names(&template, &names) {
        Ok(suite) => suite,
        Err((summary, next)) => {
            return Envelope::new(false, COMMAND, summary, next)
                .with_extra("suiteCommand", Value::String(template))
        }
    };
    let (patch_file, written) = match patch_path(&package, given) {
        Ok(found) => found,
        Err(message) => return Envelope::new(false, COMMAND, message, "Pass --patch as a unified diff (git diff output) or the path of a file that holds one."),
    };
    let call = crate::runner::PatchCall {
        package: &package,
        suite: suite.clone(),
        timeout: Duration::from_millis(timeout_ms),
        patch: &patch_file,
        reverse: flags.bool("reverse", false),
        confirm: flags.bool("confirm", true),
        seed: flags.get("target-dir").map(Path::new),
        strict_skips: flags.bool("strict-skips", false),
    };
    let scored = crate::runner::score_patch(&call);
    if written {
        let _ = fs::remove_file(&patch_file);
    }
    let scored = match scored {
        Ok(scored) => scored,
        Err(message) => {
            return Envelope::new(
                false,
                COMMAND,
                message,
                "Your tree was not changed. Fix the cause, then make the same call.",
            )
            .with_extra("suiteCommand", Value::String(suite));
        }
    };
    let tests = if names.is_empty() {
        "the suite".to_string()
    } else {
        format!("the named tests ({})", names.join(", "))
    };
    let (ok, outcome, summary, next) = match scored.verdict {
        Verdict::Killed => (
            true,
            "killed",
            if scored.killed_by.is_empty() {
                format!("Killed: {tests} passed without the diff and failed with it.")
            } else {
                format!("Killed: {} failed with the diff applied and passed without it.", scored.killed_by.join(", "))
            },
            "A test holds the behaviour the diff changes. The kill was rerun twice unless confirm was false.".to_string(),
        ),
        Verdict::Survived => (
            true,
            "survived",
            format!("Survived: {tests} passed with the diff applied. No test noticed it."),
            "If the diff undoes a fix, no test holds that fix: add a test that fails with this diff applied and passes without it, then make the same call.".to_string(),
        ),
        Verdict::Flaky => (
            true,
            "flaky",
            format!("Flaky: {tests} failed once with the diff applied and passed on a rerun."),
            "The failing test does not fail every time. Make the same call again, or name a test that fails every time.".to_string(),
        ),
        Verdict::Unviable => (
            false,
            "unviable",
            "The tree did not build with the diff applied. Not a score.".to_string(),
            format!("The compiler named a file the diff changes. Fix the diff so it builds. Last output: {}", scored.output),
        ),
        Verdict::Timeout => (
            false,
            "timeout",
            format!("The suite did not finish within {timeout_ms} ms with the diff applied. Not a score."),
            "A diff that makes a test hang is often a kill in practice; raise timeoutMs to tell.".to_string(),
        ),
        _ => (
            false,
            "error",
            "The suite failed with the diff applied in a way that is not a test failure. Not a score.".to_string(),
            format!("Run the suite command with the diff applied to see why. Last output: {}", scored.output),
        ),
    };
    let place = scored.files.first().cloned().unwrap_or_default();
    let more = if scored.files.len() > 1 {
        format!(" (+{} files)", scored.files.len() - 1)
    } else {
        String::new()
    };
    let change = if flags.bool("reverse", false) {
        "the diff, reversed"
    } else {
        "the diff"
    };
    let table = crate::table::render(
        vec![crate::table::Row::new(
            &format!("{place}{more}"),
            None,
            change,
            outcome,
            &scored.killed_by,
            None,
        )],
        "diff",
        None,
    );
    let mut next = next;
    let mut envelope =
        Envelope::new(ok, COMMAND, summary, "").with_extra("table", Value::String(table));
    if let Some((value, sentence)) = scored.tree.seed_parts() {
        next.push(' ');
        next.push_str(&sentence);
        envelope = envelope.with_extra("targetDir", value);
    }
    envelope.next = next;
    let envelope = crate::decide::attach_skips(envelope, scored.skipped, &scored.skipped_tests);
    envelope
        .with_extra("outcome", Value::String(outcome.into()))
        .with_extra(
            "killedBy",
            Value::Array(scored.killed_by.into_iter().map(Value::String).collect()),
        )
        .with_extra(
            "files",
            Value::Array(scored.files.into_iter().map(Value::String).collect()),
        )
        .with_extra("durationMs", Value::Int(scored.duration_ms as i64))
        .with_extra("clock", clock.value())
        .with_extra("suiteCommand", Value::String(suite))
        .with_extra(
            "treePath",
            Value::String(scored.tree.path.display().to_string()),
        )
        .with_extra("treePathLength", Value::Int(scored.tree.length as i64))
        .with_extra(
            "longestTreePathLength",
            Value::Int(scored.tree.longest as i64),
        )
}

/// The suite command with the test names in it: at `{tests}` or `{tests,}`, after `--` for
/// `cargo test`, or at the end for pytest. No names: the command as written.
pub(crate) fn suite_with_names(
    template: &str,
    names: &[String],
) -> Result<String, (String, String)> {
    let render = |command: &str| {
        crate::decide::render_suite(command, names)
            .map(|(rendered, _)| rendered)
            .map_err(|name| {
                (
                    format!("The test name {name} cannot be placed in the suite command."),
                    "A name may hold ASCII letters, digits, and _ - . / : only.".to_string(),
                )
            })
    };
    if template.contains("{tests}") || template.contains("{tests,}") {
        if names.is_empty() {
            return Err((
                "The suite command has a {tests} token and no tests were named.".into(),
                "Pass tests (the names to run), or a suite command without the token.".into(),
            ));
        }
        return render(template);
    }
    if names.is_empty() {
        return Ok(template.to_string());
    }
    let words: Vec<&str> = template.split_whitespace().collect();
    let program = words
        .first()
        .map(|word| word.rsplit(['/', '\\']).next().unwrap_or(word))
        .unwrap_or("");
    if matches!(program, "cargo" | "cargo.exe") && words.get(1) == Some(&"test") {
        let joiner = if words.contains(&"--") { " " } else { " -- " };
        return render(&format!("{template}{joiner}{{tests}}"));
    }
    let pytest = matches!(program, "pytest" | "pytest.exe")
        || (program.starts_with("python") && words.windows(2).any(|pair| pair == ["-m", "pytest"]));
    if pytest {
        return render(&format!("{template} {{tests}}"));
    }
    Err((
        format!("The suite command {template} has no {{tests}} token, so the named tests have nowhere to go."),
        "Put {tests} (space-separated) or {tests,} (comma-separated) in suiteCommand where the names go, or name no tests to run the whole suite.".into(),
    ))
}

/// The diff's file: the path given, or the text written to `<probatio dir>/patch/`. The bool
/// says the file was written here and is removed after the call.
fn patch_path(package: &Path, given: &str) -> Result<(PathBuf, bool), String> {
    let looks_like_diff = given.contains('\n')
        && (given.contains("\n@@ ") || given.starts_with("@@ "))
        || given.starts_with("diff --git")
        || given.starts_with("--- ");
    if !looks_like_diff {
        crate::mcp_guard::check_lexical_path_safety(given, "--patch")?;
        let path = PathBuf::from(given);
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if crate::safe_io::is_symlink_or_reparse(&meta) {
                return Err(format!(
                    "--patch {given} is a symlink or reparse point, which is refused"
                ));
            }
        }
        if !path.is_file() {
            return Err(format!(
                "--patch {given} is neither a unified diff nor a file"
            ));
        }
        let path = path.canonicalize().unwrap_or(path);
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
        if !text.contains("@@") {
            return Err(format!(
                "{} holds no unified diff hunk (@@)",
                path.display()
            ));
        }
        return Ok((plain(path), false));
    }
    let dir = crate::diffscope::probatio_dir(package).join("patch");
    crate::diffscope::ignore_own_output(&dir);
    fs::create_dir_all(&dir)
        .map_err(|error| format!("{} could not be created: {error}", dir.display()))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!("{}-{nanos:x}.diff", std::process::id()));
    let mut text = given.to_string();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    fs::write(&path, text)
        .map_err(|error| format!("{} could not be written: {error}", path.display()))?;
    Ok((path, true))
}

/// Windows: git does not read a `\\?\` path.
fn plain(path: PathBuf) -> PathBuf {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;
    use std::time::Instant;

    #[test]
    fn named_tests_go_where_the_runner_takes_them() {
        let names = vec!["a::b".to_string(), "c".to_string()];
        let posix = crate::decide::uses_posix_shell();
        let pair = if posix { "'a::b' 'c'" } else { "a::b c" };
        assert_eq!(
            suite_with_names("cargo test -p x", &names).unwrap(),
            format!("cargo test -p x -- {pair}")
        );
        assert_eq!(
            suite_with_names("cargo test -- --test-threads 1", &names).unwrap(),
            format!("cargo test -- --test-threads 1 {pair}")
        );
        assert_eq!(
            suite_with_names("python3 -m pytest -q", &names).unwrap(),
            format!("python3 -m pytest -q {pair}")
        );
        assert_eq!(
            suite_with_names("mvn -B test -Dtest={tests,}", &names).unwrap(),
            "mvn -B test -Dtest=a::b,c"
        );
        assert_eq!(
            suite_with_names("go test ./...", &[]).unwrap(),
            "go test ./..."
        );
        let (summary, next) = suite_with_names("go test ./...", &names).unwrap_err();
        assert!(
            summary.contains("no {tests} token") && next.contains("{tests}"),
            "{summary} {next}"
        );
        assert!(suite_with_names("cargo test {tests}", &[]).is_err());
        assert!(suite_with_names("cargo test", &["bad name".to_string()]).is_err());
    }

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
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

    const FIXED: &str = "class A {\n  boolean ok(int n) { return n > 0; }\n  // note\n}\n";

    /// A checkout whose fix is the last commit, and a suite that fails when the fix is undone.
    fn fixed_repo(name: &str) -> (crate::testdir::TempDir, String) {
        let dir = crate::testdir::TempDir::new(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("member/src")).unwrap();
        git_ok(&dir, &["init", "-q"]);
        git_ok(&dir, &["config", "user.email", "a@b.c"]);
        git_ok(&dir, &["config", "user.name", "a"]);
        git_ok(&dir, &["config", "core.autocrlf", "false"]);
        fs::write(
            dir.join("member/src/A.java"),
            FIXED.replace("n > 0", "n >= 0"),
        )
        .unwrap();
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "bug"]);
        fs::write(dir.join("member/src/A.java"), FIXED).unwrap();
        git_ok(&dir, &["commit", "-q", "-am", "fix"]);
        let fix = git_ok(&dir, &["diff", "HEAD~1", "HEAD"]);
        (dir, fix)
    }

    fn call(package: &Path, patch: &str, extra: &[&str]) -> Envelope {
        // `name` stands for the test: it fails when the fix is gone, and records that it ran.
        let suite = "echo ran {tests} >> ../ran.txt; grep -q 'n > 0' src/A.java && echo 'test name ok' || { echo 'test name FAILED'; exit 1; }";
        let mut argv: Vec<String> = vec![
            "--package".into(),
            package.display().to_string(),
            format!("--patch={patch}"),
            "--suite-command".into(),
            suite.into(),
            "--tests".into(),
            "name".into(),
        ];
        argv.extend(extra.iter().map(|item| item.to_string()));
        super::patch(&Flags::parse(&argv))
    }

    /// A large Rust workspace: more than twenty "undo this fix, the named test must fail" checks were made by
    /// hand. `mutate patch` takes the diff, applies it in a mutant tree, runs the named tests
    /// without it and with it, and leaves your tree as it was.
    #[test]
    fn a_patch_that_undoes_a_fix_is_killed_and_your_tree_is_untouched() {
        let (dir, fix) = fixed_repo("patch-kill");
        let member = dir.join("member");
        let killed = call(&member, &fix, &["--reverse", "--no-confirm"]);
        assert!(killed.ok, "{} {}", killed.summary, killed.next);
        let value = killed.to_value("");
        assert_eq!(
            value.get("outcome").and_then(Value::as_str),
            Some("killed"),
            "{}",
            killed.summary
        );
        assert_eq!(
            json::stringify_compact(value.get("files").unwrap()),
            r#"["member/src/A.java"]"#
        );
        assert!(value
            .get("suiteCommand")
            .and_then(Value::as_str)
            .unwrap()
            .contains("echo ran 'name'"));
        assert_eq!(
            fs::read_to_string(member.join("src/A.java")).unwrap(),
            FIXED,
            "your tree was edited"
        );
        assert_eq!(
            git_ok(&dir, &["status", "--porcelain", "--untracked-files=no"]),
            ""
        );
        // The same undo, written by hand from inside the package (`git diff --relative` paths).
        let undo = "--- a/src/A.java\n+++ b/src/A.java\n@@ -2 +2 @@\n-  boolean ok(int n) { return n > 0; }\n+  boolean ok(int n) { return n >= 0; }\n";
        let relative = call(&member, undo, &["--no-confirm"]);
        assert_eq!(
            relative.to_value("").get("outcome").and_then(Value::as_str),
            Some("killed"),
            "{} {}",
            relative.summary,
            relative.next
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// `RAN` in the suite is the checkout's `ran.txt`, outside the mutant tree.
    fn faults_call(package: &Path, faults: &str, suite: &str) -> Envelope {
        let ran = package.parent().unwrap().join("ran.txt");
        let suite = suite.replace("RAN", &ran.display().to_string().replace('\\', "/"));
        let argv: Vec<String> = vec![
            "--package".into(),
            package.display().to_string(),
            format!("--faults={faults}"),
            "--suite-command".into(),
            suite,
            "--tests".into(),
            "name".into(),
            "--no-confirm".into(),
        ];
        super::patch(&Flags::parse(&argv))
    }

    const FAULT_SUITE: &str = "echo ran {tests} >> 'RAN'; grep -q 'n > 0' src/A.java && echo 'test name ok' || { echo 'test name FAILED'; exit 1; }";

    /// Field report 2026-12-09: reviewers seeded faults by hand (sed a wrong line in, run one
    /// narrow test, check the file out, repeat). One call takes the list: one baseline, then each
    /// fault alone in the mutant tree; survivors first with a reviewer's sentence; a bad fault is
    /// refused on its own and the rest still run; your tree is untouched.
    #[test]
    fn a_list_of_seeded_faults_says_which_survived_and_which_test_failed() {
        let (dir, _) = fixed_repo("patch-faults");
        let member = dir.join("member");
        // Uncommitted: the line numbers are the working tree's, so line 4 is the note now.
        fs::write(
            member.join("src/A.java"),
            FIXED.replace("class A {\n", "class A {\n  // added\n"),
        )
        .unwrap();
        // The suite's failure line names the test that caught a fault.
        fs::write(
            member.join(".probatio.json"),
            r#"{"testLine":"^test (name|other) "}"#,
        )
        .unwrap();
        let faults = r#"[
            {"file":"src/A.java","line":3,"replacement":"  boolean ok(int n) { return n >= 0; }","expect":"n > 0"},
            {"file":"src/A.java","line":4,"replacement":"  // changed note"},
            {"file":"src/A.java","line":99,"replacement":"x"},
            {"file":"src/A.java","line":3,"replacement":"x","expect":"n < 0"},
            {"file":"member/src/A.java","line":4,"replacement":"","tests":["other"]},
            {"file":"src/Gone.java","line":1,"replacement":"x"},
            {"file":"src/A.java","line":4,"replacement":"  // note"}
        ]"#;
        let envelope = faults_call(&member, faults, FAULT_SUITE);
        assert!(envelope.ok, "{} {}", envelope.summary, envelope.next);
        assert_eq!(
            envelope.summary,
            "2 of 7 seeded faults survived: src/A.java:4, src/A.java:4. Caught: src/A.java:3 by name. 1 killed, 4 refused.",
            "{}",
            envelope.next
        );
        let value = envelope.to_value("");
        let Some(Value::Array(rows)) = value.get("faults") else {
            panic!("no faults rows");
        };
        let field = |row: &Value, key: &str| {
            row.get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let outcomes: Vec<String> = rows.iter().map(|row| field(row, "outcome")).collect();
        assert_eq!(
            outcomes,
            ["survived", "survived", "refused", "refused", "refused", "refused", "killed"]
        );
        assert_eq!(
            field(&rows[0], "says"),
            "`// note` became `// changed note` at src/A.java:4 and no test noticed: name passes with it."
        );
        assert_eq!(field(&rows[1], "id"), "fault-5");
        assert!(field(&rows[1], "says").ends_with("other passes with it."));
        let reasons: Vec<String> = rows[2..6].iter().map(|row| field(row, "reason")).collect();
        assert!(
            reasons[0].starts_with("line 99 is past the end of src/A.java (5 lines)"),
            "{reasons:?}"
        );
        assert!(
            reasons[1].starts_with("src/A.java:3 does not hold expect `n < 0`"),
            "{reasons:?}"
        );
        assert!(
            reasons[2].starts_with("src/Gone.java is not a file"),
            "{reasons:?}"
        );
        assert!(
            reasons[3].starts_with("replacement is src/A.java:4 as it stands"),
            "{reasons:?}"
        );
        assert_eq!(
            json::stringify_compact(rows[6].get("killedBy").unwrap()),
            r#"["name"]"#
        );
        // One baseline with every fault's names, then each fault with its own.
        let ran = fs::read_to_string(dir.join("ran.txt")).unwrap();
        assert_eq!(
            ran.lines().collect::<Vec<_>>(),
            ["ran name other", "ran name", "ran name", "ran other"]
        );
        let result_file = value.get("resultFile").and_then(Value::as_str).unwrap();
        let written = json::parse(&fs::read_to_string(result_file).unwrap()).unwrap();
        let Some(Value::Array(survivors)) = written.get("survivors") else {
            panic!("no survivors in {result_file}");
        };
        assert_eq!(survivors.len(), 2);
        let evidence = value.get("evidence").and_then(Value::as_str).unwrap();
        assert_eq!(evidence, "probatio:.probatio/faults/member/run#survivors");
        assert!(dir
            .join(".probatio/faults/member/run/results/fault-1.json")
            .is_file());
        assert!(!dir
            .join(".probatio/faults/member/run/results/fault-3.json")
            .exists());
        assert!(envelope.next.contains("adsertio_claim takes evidence"));
        assert_eq!(
            fs::read_to_string(member.join("src/A.java")).unwrap(),
            FIXED.replace("class A {\n", "class A {\n  // added\n"),
            "your tree was edited"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// The named tests must pass with no fault; a list with no fault that can be seeded runs nothing.
    #[test]
    fn faults_need_a_green_baseline_and_one_fault_that_can_be_seeded() {
        let (dir, _) = fixed_repo("patch-faults-red");
        let member = dir.join("member");
        let red = faults_call(
            &member,
            r#"[{"file":"src/A.java","line":3,"replacement":"// x"}]"#,
            "echo {tests}; echo 'test name FAILED'; exit 1",
        );
        assert!(!red.ok);
        assert!(
            red.summary
                .starts_with("The tests fail with no fault seeded, so no fault can be scored."),
            "{}",
            red.summary
        );
        let none = faults_call(
            &member,
            r#"[{"file":"src/A.java","line":0,"replacement":"x"},{"file":"src/A.java","line":2,"replacement":"x","colour":"red"}]"#,
            FAULT_SUITE,
        );
        assert!(!none.ok);
        assert!(
            none.summary.starts_with(
                "None of the 2 seeded faults could be seeded. First: \"line\" must be a whole number from 1"
            ),
            "{}",
            none.summary
        );
        assert!(!dir.join("ran.txt").exists(), "a suite ran");
        let bad = faults_call(&member, "src/A.java:3", FAULT_SUITE);
        assert!(!bad.ok);
        assert_eq!(
            bad.summary,
            "--faults src/A.java:3 is neither a JSON array nor a file"
        );
        assert!(bad.next.starts_with("Pass --faults as a JSON array"));
        let both = super::patch(&Flags::parse(&[
            "--package".to_string(),
            member.display().to_string(),
            "--patch=x.diff".to_string(),
            "--faults=[]".to_string(),
        ]));
        assert_eq!(both.summary, "both --patch and --faults given");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Field report 2026-12-17: a seeds run needs an overall limit a reviewer can set. No run goes
    /// past it: a fault whose run it cuts is not scored (it is "not run", never a timeout), and a
    /// baseline it cuts says the limit stopped it.
    #[test]
    fn the_overall_limit_cuts_a_fault_run_and_scores_nothing_past_it() {
        let (dir, _) = fixed_repo("faults-limit");
        let member = dir.join("member");
        let text = fs::read_to_string(member.join("src/A.java")).unwrap();
        let (start, end) = crate::faults::line_span(&text, 3).unwrap();
        // Fast with no fault; with the fault in, far longer than the limit.
        let suite = "grep -q FAULT src/A.java && sleep 120; echo 'test name ok'".to_string();
        let faults = vec![crate::runner::FaultSpec {
            id: "fault-1".into(),
            file: "src/A.java".into(),
            start,
            end,
            original: text[start..end].to_string(),
            replacement: "  // FAULT".into(),
            suite: suite.clone(),
        }];
        let call = |deadline: Instant| crate::runner::FaultCall {
            package: &member,
            baseline: suite.clone(),
            timeout: Duration::from_secs(300),
            confirm: false,
            faults: &faults,
            seed: None,
            deadline: Some(deadline),
            strict_skips: false,
        };
        let started = Instant::now();
        let mut baselines = 0;
        let mut scores = 0;
        let done = crate::runner::score_faults(
            &call(started + Duration::from_secs(20)),
            &mut |_| baselines += 1,
            &mut |_, _| scores += 1,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert!(done.cut, "the limit did not stop the run");
        assert_eq!((baselines, scores), (1, 0));
        assert!(
            started.elapsed() < Duration::from_secs(100),
            "the run went past the limit: {:?}",
            started.elapsed()
        );
        let error = crate::runner::score_faults(&call(Instant::now()), &mut |_| {}, &mut |_, _| {
            panic!("scored past the limit")
        })
        .err()
        .expect("a baseline past the limit is not a pass");
        assert!(error.contains("overall limit (maxMinutes"), "{error}");
        assert_eq!(fs::read_to_string(member.join("src/A.java")).unwrap(), text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fault_line_is_the_line_as_the_file_stands_without_its_line_end() {
        let text = "a\r\nbb\nccc";
        assert_eq!(crate::faults::line_span(text, 1), Ok((0, 1)));
        assert_eq!(crate::faults::line_span(text, 2), Ok((3, 5)));
        assert_eq!(crate::faults::line_span(text, 3), Ok((6, 9)));
        assert_eq!(crate::faults::line_span(text, 4), Err(3));
        assert_eq!(crate::faults::line_span("a\n", 2), Err(1));
        assert_eq!(crate::faults::line_span("", 1), Err(0));
    }

    #[test]
    fn a_patch_no_test_notices_survives_and_one_that_does_not_apply_is_refused() {
        let (dir, _) = fixed_repo("patch-survive");
        let member = dir.join("member");
        let comment = "--- a/member/src/A.java\n+++ b/member/src/A.java\n@@ -3 +3 @@\n-  // note\n+  // changed note\n";
        let survived = call(&member, comment, &[]);
        assert!(survived.ok, "{} {}", survived.summary, survived.next);
        assert_eq!(
            survived.to_value("").get("outcome").and_then(Value::as_str),
            Some("survived")
        );
        assert!(
            survived
                .next
                .contains("add a test that fails with this diff applied"),
            "{}",
            survived.next
        );
        let stale = "--- a/member/src/A.java\n+++ b/member/src/A.java\n@@ -3 +3 @@\n-  // not there\n+  // x\n";
        let refused = call(&member, stale, &[]);
        assert!(!refused.ok);
        assert!(
            refused
                .summary
                .starts_with("The diff does not apply to your tree"),
            "{}",
            refused.summary
        );
        let missing = super::patch(&Flags::parse(&[
            "--package".to_string(),
            member.display().to_string(),
        ]));
        assert!(
            !missing.ok && missing.summary == "missing --patch or --faults",
            "{}",
            missing.summary
        );
        assert_eq!(
            fs::read_to_string(member.join("src/A.java")).unwrap(),
            FIXED
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
