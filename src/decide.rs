//! Outcome rules. A kill is an assertion failure. It is not a count of everything that went wrong.

use crate::json::{self, Value};

pub const LARGE_BATCH: usize = 30;
pub const DEFAULT_MAX_SELECTED: usize = 30;
pub const MAX_SKIPPED_NAMES: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Killed,
    Survived,
    NoCoverage,
    Unviable,
    Timeout,
    Flaky,
    Error,
}

impl Verdict {
    pub fn is_kill(self) -> bool {
        self == Verdict::Killed
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Killed => "killed",
            Verdict::Survived => "survived",
            Verdict::NoCoverage => "no coverage",
            Verdict::Unviable => "unviable",
            Verdict::Timeout => "timeout",
            Verdict::Flaky => "flaky",
            Verdict::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Baseline {
    Green,
    Red,
    NoReport,
    UnexpectedSkips,
    TimedOut,
    MissingTool,
}

/// Parsed baseline test counts across supported test runners (TAP, Cargo/libtest, Go,
/// pytest, Jest/Vitest). `None` fields mean the suite output did not match a known runner format.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BaselineStats {
    pub runner: Option<&'static str>,
    pub executed: Option<u64>,
    pub passed: Option<u64>,
    pub failed: Option<u64>,
    pub skipped: Option<u64>,
    pub skipped_tests: Vec<String>,
    pub ran_no_tests: bool,
}

/// Attach shared skipped-test fields (`skipped`, `skipped_tests`, `skipped_more`) to an envelope
/// when `skipped > 0`. Up to `MAX_SKIPPED_NAMES` (10) names are included in output order;
/// `skipped_tests` is omitted when the runner printed no names.
pub fn attach_skips(
    mut envelope: crate::envelope::Envelope,
    skipped: u64,
    names: &[String],
) -> crate::envelope::Envelope {
    if skipped == 0 {
        return envelope;
    }
    envelope = envelope.with_extra("skipped", Value::Int(skipped as i64));
    if !names.is_empty() {
        let shown: Vec<Value> = names
            .iter()
            .take(MAX_SKIPPED_NAMES)
            .cloned()
            .map(Value::String)
            .collect();
        let shown_len = shown.len() as u64;
        envelope = envelope.with_extra("skipped_tests", Value::Array(shown));
        if skipped > shown_len {
            envelope =
                envelope.with_extra("skipped_more", Value::Int((skipped - shown_len) as i64));
        }
    }
    envelope
}

impl BaselineStats {
    /// Concise single-line evidence string for Contract 1 `tool_ledger`.
    pub fn evidence_summary(&self) -> Option<String> {
        let skipped = self.skipped.unwrap_or(0);
        if let (Some(passed), Some(failed)) = (self.passed, self.failed) {
            let skip_label = if self.runner == Some("cargo") {
                "ignored"
            } else {
                "skipped"
            };
            return Some(format!(
                "{passed} passed, {failed} failed, {skipped} {skip_label}"
            ));
        }
        if self.ran_no_tests {
            return Some(match self.runner {
                Some(runner) => format!("{runner}: 0 tests executed"),
                None => "0 tests executed".into(),
            });
        }
        if skipped > 0 {
            return Some(match self.runner {
                Some(runner) => format!("{runner}: {skipped} skipped"),
                None => format!("{skipped} skipped"),
            });
        }
        self.executed.map(|count| match self.runner {
            Some(runner) => format!("{runner}: {count} executed, 0 skipped"),
            None => format!("{count} executed, 0 skipped"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counts {
    pub no_coverage: usize,
    pub survived: usize,
    pub killed: usize,
    pub unviable: usize,
    pub flaky: usize,
    pub timeouts: usize,
    pub errors: usize,
    pub finished: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub tests: Vec<String>,
    pub selected_count: usize,
    pub capped: bool,
}

pub fn judge_baseline(
    spawned: bool,
    timed_out: bool,
    code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> Baseline {
    judge_baseline_strict(spawned, timed_out, code, stdout, stderr, false)
}

pub fn judge_baseline_strict(
    spawned: bool,
    timed_out: bool,
    code: Option<i32>,
    stdout: &str,
    stderr: &str,
    strict_skips: bool,
) -> Baseline {
    judge_baseline_with_policy(
        spawned,
        timed_out,
        code,
        stdout,
        stderr,
        strict_skips,
        false,
    )
}

pub fn judge_baseline_with_policy(
    spawned: bool,
    timed_out: bool,
    code: Option<i32>,
    stdout: &str,
    stderr: &str,
    strict_skips: bool,
    require_test_report: bool,
) -> Baseline {
    if !spawned {
        return Baseline::MissingTool;
    }
    if timed_out {
        return Baseline::TimedOut;
    }
    if stdout.trim().is_empty() && stderr.trim().is_empty() {
        return Baseline::NoReport;
    }
    if shell_reports_missing_command(code, stderr) {
        return Baseline::MissingTool;
    }
    if code == Some(0) {
        let stats = parse_baseline_stats(stdout, stderr);
        if stats.failed.unwrap_or(0) > 0 {
            return Baseline::Red;
        }
        if strict_skips && stats.skipped.unwrap_or(0) > 0 {
            return Baseline::UnexpectedSkips;
        }
        if stats.ran_no_tests {
            return Baseline::NoReport;
        }
        if require_test_report && (stats.runner.is_none() || stats.executed.unwrap_or(0) == 0) {
            return Baseline::NoReport;
        }
        Baseline::Green
    } else {
        Baseline::Red
    }
}

pub fn baseline_refusal(kind: Baseline) -> Option<(&'static str, &'static str)> {
    let (summary, next) = match kind {
        Baseline::Green => return None,
        Baseline::Red => (
            "The baseline suite is already failing. Nothing was mutated.",
            "A red baseline is not a kill count. Fix the suite, then run again.",
        ),
        Baseline::NoReport => (
            "The baseline did not return a test report. Nothing was mutated.",
            "A run with no test report is not a kill count.",
        ),
        Baseline::UnexpectedSkips => (
            "The baseline suite skipped or ignored tests (--strict-skips). Nothing was mutated.",
            "Remove --strict-skips (strict_skips) to mutate with skips reported, or unskip the tests and run again.",
        ),
        Baseline::TimedOut => (
            "The baseline timed out. Nothing was mutated.",
            "A timeout is the baseline clock. It is not a kill and not a gap.",
        ),
        Baseline::MissingTool => (
            "The suite tool is missing. Nothing was mutated.",
            "Install the tool the suite already uses, then run again. Nothing was fetched.",
        ),
    };
    Some((summary, next))
}

/// True when a suite summary (TAP, Cargo/libtest, Go, pytest, Jest/Vitest) counted zero executed
/// tests. Exit 0 with nothing run is not a green suite: every mutant would read survived or error.
pub fn ran_no_tests(stdout: &str) -> bool {
    parse_baseline_stats(stdout, "").ran_no_tests
}

/// True when the baseline output reports unexpected skipped or ignored tests.
pub fn has_unexpected_skips(stdout: &str, stderr: &str) -> bool {
    parse_baseline_stats(stdout, stderr).skipped.unwrap_or(0) > 0
}

/// Parse denominator honesty stats (executed/passed/failed/skipped) from TAP, Cargo/libtest, Go,
/// pytest, Jest/Vitest, and Python unittest output. Evaluates ALL runner parsers and merges
/// conservatively so a spoofed TAP/secondary header cannot mask another runner's 0-test, failure,
/// or skipped count.
pub fn parse_baseline_stats(stdout: &str, stderr: &str) -> BaselineStats {
    let combined = if stderr.is_empty() {
        stdout.to_string()
    } else if stdout.is_empty() {
        stderr.to_string()
    } else {
        format!("{stdout}\n{stderr}")
    };
    let mut found: Vec<BaselineStats> = Vec::new();
    for parsed in [
        parse_tap_stats(&combined),
        parse_cargo_stats(&combined),
        parse_go_stats(&combined),
        parse_jest_stats(&combined),
        parse_pytest_stats(&combined),
        parse_unittest_stats(&combined),
    ]
    .into_iter()
    .flatten()
    {
        found.push(parsed);
    }
    if found.is_empty() {
        return BaselineStats::default();
    }
    if found.len() == 1 {
        return found.pop().unwrap();
    }
    merge_baseline_stats(found)
}

fn merge_baseline_stats(items: Vec<BaselineStats>) -> BaselineStats {
    let mut runner: Option<&'static str> = None;
    let mut executed = 0u64;
    let mut saw_executed = false;
    let mut passed = 0u64;
    let mut saw_passed = false;
    let mut failed = 0u64;
    let mut saw_failed = false;
    let mut skipped = 0u64;
    let mut saw_skipped = false;
    let mut skipped_tests = Vec::new();
    let mut ran_no_tests = false;

    for st in items {
        if st.failed.unwrap_or(0) > 0 || st.ran_no_tests || st.skipped.unwrap_or(0) > 0 {
            runner = st.runner.or(runner);
        } else if runner.is_none() {
            runner = st.runner;
        }
        if let Some(n) = st.executed {
            executed = executed.saturating_add(n);
            saw_executed = true;
        }
        if let Some(n) = st.passed {
            passed = passed.saturating_add(n);
            saw_passed = true;
        }
        if let Some(n) = st.failed {
            failed = failed.saturating_add(n);
            saw_failed = true;
        }
        if let Some(n) = st.skipped {
            skipped = skipped.saturating_add(n);
            saw_skipped = true;
        }
        for name in st.skipped_tests {
            push_unique_name(&mut skipped_tests, &name);
        }
        if st.ran_no_tests {
            ran_no_tests = true;
        }
    }
    BaselineStats {
        runner,
        executed: if ran_no_tests {
            Some(0)
        } else {
            saw_executed.then_some(executed)
        },
        passed: saw_passed.then_some(passed),
        failed: saw_failed.then_some(failed),
        skipped: saw_skipped.then_some(skipped),
        skipped_tests,
        ran_no_tests,
    }
}

/// Parse Python `unittest` summaries (`Ran <N> test(s) in <T>s`, `OK`, `OK (skipped=K)`,
/// `FAILED (failures=F, errors=E, skipped=K)`). Fails closed when `Ran 0 tests` or all skipped.
fn parse_unittest_stats(text: &str) -> Option<BaselineStats> {
    let mut saw_ran = false;
    let mut ran_total = 0u64;
    let mut failures = 0u64;
    let mut errors = 0u64;
    let mut skipped = 0u64;
    let mut skipped_tests = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Ran ") {
            let mut parts = rest.split_whitespace();
            if let (Some(num), Some(unit), Some(in_kw), Some(timing)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            {
                if matches!(unit, "test" | "tests")
                    && in_kw == "in"
                    && timing.ends_with('s')
                    && timing.chars().next().is_some_and(|c| c.is_ascii_digit())
                {
                    if let Ok(n) = num.parse::<u64>() {
                        saw_ran = true;
                        ran_total += n;
                    }
                }
            }
        }
        if let Some((head, _)) = trimmed.split_once(" ... skipped") {
            push_unique_name(&mut skipped_tests, head.trim());
        }
        if let Some(rest) = trimmed
            .strip_prefix("OK (")
            .or_else(|| trimmed.strip_prefix("FAILED ("))
        {
            let inner = rest.strip_suffix(')').unwrap_or(rest);
            for part in inner.split(',') {
                if let Some((k, v)) = part.trim().split_once('=') {
                    if let Ok(n) = v.trim().parse::<u64>() {
                        match k.trim() {
                            "failures" => failures += n,
                            "errors" => errors += n,
                            "skipped" => skipped += n,
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    if !saw_ran {
        return None;
    }
    let failed = failures + errors;
    let executed = ran_total.saturating_sub(skipped);
    let passed = executed.saturating_sub(failed);
    Some(BaselineStats {
        runner: Some("unittest"),
        executed: Some(executed),
        passed: Some(passed),
        failed: Some(failed),
        skipped: Some(skipped),
        skipped_tests,
        ran_no_tests: ran_total == 0 || executed == 0,
    })
}

fn push_unique_name(list: &mut Vec<String>, name: &str) {
    let trimmed = name.trim();
    if !trimmed.is_empty() && !list.iter().any(|item| item == trimmed) {
        list.push(trimmed.to_string());
    }
}

fn parse_tap_stats(text: &str) -> Option<BaselineStats> {
    let mut tests_total = 0u64;
    let mut saw_tests = false;
    let mut passed = 0u64;
    let mut saw_pass = false;
    let mut failed = 0u64;
    let mut saw_fail = false;
    let mut skipped = 0u64;
    let mut skipped_tests = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("# tests ") {
            if let Ok(n) = rest.trim().parse::<u64>() {
                tests_total += n;
                saw_tests = true;
            }
        } else if let Some(rest) = trimmed.strip_prefix("# pass ") {
            if let Ok(n) = rest.trim().parse::<u64>() {
                passed += n;
                saw_pass = true;
            }
        } else if let Some(rest) = trimmed.strip_prefix("# fail ") {
            if let Ok(n) = rest.trim().parse::<u64>() {
                failed += n;
                saw_fail = true;
            }
        } else if let Some(rest) = trimmed
            .strip_prefix("# skipped ")
            .or_else(|| trimmed.strip_prefix("# skip "))
        {
            if let Ok(n) = rest.trim().parse::<u64>() {
                skipped += n;
            }
        } else if let Some(name) = tap_skipped_name(trimmed) {
            push_unique_name(&mut skipped_tests, name);
        }
    }
    if !saw_tests && skipped == 0 {
        return None;
    }
    let executed = if saw_pass || saw_fail {
        Some(passed + failed)
    } else {
        saw_tests.then_some(tests_total.saturating_sub(skipped))
    };
    let ran_no_tests = executed == Some(0) || (saw_tests && tests_total == 0);
    Some(BaselineStats {
        runner: Some("tap"),
        executed,
        passed: saw_pass.then_some(passed),
        failed: saw_fail.then_some(failed),
        skipped: Some(skipped),
        skipped_tests,
        ran_no_tests,
    })
}

fn tap_skipped_name(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix("ok ")?;
    let (before_hash, directive) = rest.split_once('#')?;
    let directive = directive.trim_start().to_ascii_lowercase();
    if !directive.starts_with("skip") {
        return None;
    }
    let after_num = before_hash
        .trim_start()
        .trim_start_matches(|ch: char| ch.is_ascii_digit())
        .trim_start();
    let name = after_num.strip_prefix('-').unwrap_or(after_num).trim();
    (!name.is_empty()).then_some(name)
}

fn parse_cargo_stats(text: &str) -> Option<BaselineStats> {
    let mut saw_running = false;
    let mut running_total = 0u64;
    let mut saw_result = false;
    let mut passed = 0u64;
    let mut failed = 0u64;
    let mut ignored = 0u64;
    let mut skipped_tests = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("test ") {
            if let Some((name, status)) = rest.split_once(" ... ") {
                let status = status.trim();
                if status == "ignored"
                    || status.starts_with("ignored,")
                    || status.starts_with("ignored ")
                {
                    push_unique_name(&mut skipped_tests, name);
                }
            }
        }
        if let Some(rest) = trimmed.strip_prefix("running ") {
            let mut parts = rest.split_whitespace();
            if let (Some(num), Some(unit)) = (parts.next(), parts.next()) {
                if matches!(unit, "test" | "tests") {
                    if let Ok(n) = num.parse::<u64>() {
                        saw_running = true;
                        running_total += n;
                    }
                }
            }
        }
        if let Some(rest) = trimmed.strip_prefix("test result:") {
            saw_result = true;
            if let Some(n) = count_before_word(rest, "passed") {
                passed += n;
            }
            if let Some(n) = count_before_word(rest, "failed") {
                failed += n;
            }
            if let Some(n) = count_before_word(rest, "ignored") {
                ignored += n;
            }
        }
    }
    if !saw_running && !saw_result {
        return None;
    }
    let executed = if saw_result {
        passed + failed
    } else {
        running_total
    };
    Some(BaselineStats {
        runner: Some("cargo"),
        executed: Some(executed),
        passed: saw_result.then_some(passed),
        failed: saw_result.then_some(failed),
        skipped: Some(ignored),
        skipped_tests,
        ran_no_tests: executed == 0,
    })
}

fn parse_go_stats(text: &str) -> Option<BaselineStats> {
    let mut no_test_pkgs = 0u64;
    let mut warn_no_tests = 0u64;
    let mut ok_pkgs = 0u64;
    let mut pass_tests = 0u64;
    let mut fail_tests = 0u64;
    let mut skip_tests = 0u64;
    let mut skipped_tests = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.contains("[no test files]") || trimmed.contains("[no tests to run]") {
            no_test_pkgs += 1;
            continue;
        }
        if trimmed.contains("testing: warning: no tests to run") {
            warn_no_tests += 1;
            continue;
        }
        if trimmed.starts_with("--- PASS:") {
            pass_tests += 1;
        } else if trimmed.starts_with("--- FAIL:") {
            fail_tests += 1;
        } else if let Some(rest) = trimmed.strip_prefix("--- SKIP:") {
            skip_tests += 1;
            if let Some(name) = rest.split_whitespace().next() {
                push_unique_name(&mut skipped_tests, name);
            }
        } else if trimmed.starts_with("SKIP\t") || trimmed.starts_with("SKIP  ") {
            skip_tests += 1;
        } else if is_go_ok_pkg_line(trimmed) {
            ok_pkgs += 1;
        }
    }
    if no_test_pkgs == 0
        && warn_no_tests == 0
        && ok_pkgs == 0
        && pass_tests == 0
        && fail_tests == 0
        && skip_tests == 0
    {
        return None;
    }
    let ran_no_tests = (no_test_pkgs > 0 && ok_pkgs == 0 && pass_tests == 0 && fail_tests == 0)
        || (warn_no_tests > 0 && pass_tests == 0 && fail_tests == 0 && ok_pkgs <= warn_no_tests)
        || (skip_tests > 0 && pass_tests == 0 && fail_tests == 0);
    let executed = if ran_no_tests {
        Some(0)
    } else if pass_tests > 0 || fail_tests > 0 {
        Some(pass_tests + fail_tests)
    } else {
        Some(ok_pkgs)
    };
    Some(BaselineStats {
        runner: Some("go test"),
        executed,
        passed: (pass_tests > 0 || fail_tests > 0).then_some(pass_tests),
        failed: (pass_tests > 0 || fail_tests > 0).then_some(fail_tests),
        skipped: Some(skip_tests),
        skipped_tests,
        ran_no_tests,
    })
}

fn is_go_ok_pkg_line(trimmed: &str) -> bool {
    let Some(rest) = trimmed
        .strip_prefix("ok\t")
        .or_else(|| trimmed.strip_prefix("ok  "))
    else {
        return false;
    };
    let mut parts = rest.split_whitespace();
    let Some(pkg) = parts.next() else {
        return false;
    };
    let Some(timing) = parts.next() else {
        return false;
    };
    !pkg.is_empty()
        && (timing == "(cached)"
            || timing.ends_with('s')
            || timing.ends_with("ms")
            || timing.starts_with("coverage:"))
}

fn parse_jest_stats(text: &str) -> Option<BaselineStats> {
    let mut saw_no_tests = false;
    let mut saw_summary = false;
    let mut passed = 0u64;
    let mut failed = 0u64;
    let mut skipped = 0u64;
    let mut total: Option<u64> = None;
    let mut skipped_tests = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("no tests found") {
            saw_no_tests = true;
        }
        if let Some(rest) = trimmed
            .strip_prefix("○ skipped ")
            .or_else(|| trimmed.strip_prefix("↓ "))
            .or_else(|| trimmed.strip_prefix("SKIPPED "))
        {
            let name = rest.split(" (").next().unwrap_or(rest).trim();
            push_unique_name(&mut skipped_tests, name);
        }
        let body = trimmed
            .strip_prefix("Tests:")
            .or_else(|| trimmed.strip_prefix("Tests  "));
        if let Some(rest) = body {
            let rest_lower = rest.to_ascii_lowercase();
            if rest_lower.contains("total")
                || rest_lower.contains("passed")
                || rest_lower.contains("failed")
                || rest_lower.contains("skipped")
            {
                saw_summary = true;
                if let Some(n) = count_before_word(&rest_lower, "passed") {
                    passed += n;
                }
                if let Some(n) = count_before_word(&rest_lower, "failed") {
                    failed += n;
                }
                if let Some(n) = count_before_word(&rest_lower, "skipped") {
                    skipped += n;
                }
                if let Some(n) = count_before_word(&rest_lower, "total") {
                    total = Some(total.unwrap_or(0) + n);
                }
            }
        }
    }
    if !saw_no_tests && !saw_summary {
        return None;
    }
    let executed = if saw_summary {
        Some(passed + failed)
    } else {
        Some(0)
    };
    let ran_no_tests =
        saw_no_tests || total == Some(0) || (saw_summary && passed == 0 && failed == 0);
    Some(BaselineStats {
        runner: Some("jest"),
        executed,
        passed: saw_summary.then_some(passed),
        failed: saw_summary.then_some(failed),
        skipped: Some(skipped),
        skipped_tests,
        ran_no_tests,
    })
}

fn parse_pytest_stats(text: &str) -> Option<BaselineStats> {
    let mut saw_pytest = false;
    let mut saw_no_tests = false;
    let mut collected_zero = false;
    let mut passed = 0u64;
    let mut failed = 0u64;
    let mut skipped = 0u64;
    let mut deselected = 0u64;
    let mut skipped_tests = Vec::new();
    let mut short_skips = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some((node, _)) = trimmed.split_once(" SKIPPED") {
            let node = node.trim();
            if node.contains("::") && !node.contains(' ') {
                push_unique_name(&mut skipped_tests, node);
            }
        } else if let Some(rest) = trimmed.strip_prefix("SKIPPED ") {
            let after_count = rest
                .strip_prefix('[')
                .and_then(|s| s.split_once("] "))
                .map(|(_, tail)| tail)
                .unwrap_or(rest);
            let target = after_count
                .split_once(": ")
                .map(|(head, _)| head)
                .unwrap_or(after_count)
                .trim();
            if !target.is_empty() && !target.contains(' ') {
                push_unique_name(&mut short_skips, target);
            }
        }
        if lower.contains("no tests ran") {
            saw_pytest = true;
            saw_no_tests = true;
        }
        if lower.contains("collected 0 items") {
            saw_pytest = true;
            collected_zero = true;
        }
        if looks_like_pytest_summary(&lower) {
            saw_pytest = true;
            if let Some(n) = count_before_word(&lower, "passed") {
                passed += n;
            }
            if let Some(n) = count_before_word(&lower, "failed") {
                failed += n;
            }
            if let Some(n) = count_before_word(&lower, "skipped") {
                skipped += n;
            }
            if let Some(n) = count_before_word(&lower, "deselected") {
                deselected += n;
            }
        }
    }
    if !saw_pytest {
        return None;
    }
    if skipped_tests.is_empty() {
        skipped_tests = short_skips;
    }
    let executed = passed + failed;
    let ran_no_tests = saw_no_tests
        || executed == 0
        || (collected_zero && executed == 0)
        || (deselected > 0 && executed == 0);
    Some(BaselineStats {
        runner: Some("pytest"),
        executed: Some(executed),
        passed: Some(passed),
        failed: Some(failed),
        skipped: Some(skipped),
        skipped_tests,
        ran_no_tests,
    })
}

fn looks_like_pytest_summary(lower: &str) -> bool {
    let stripped = lower.trim_matches('=').trim();
    if stripped.is_empty() {
        return false;
    }
    let has_timing = stripped.contains(" in ")
        && (stripped.ends_with('s') || stripped.ends_with(')'))
        && stripped
            .rsplit(" in ")
            .next()
            .is_some_and(|tail| tail.chars().next().is_some_and(|ch| ch.is_ascii_digit()));
    if !has_timing {
        return false;
    }
    count_before_word(stripped, "passed").is_some()
        || count_before_word(stripped, "failed").is_some()
        || count_before_word(stripped, "skipped").is_some()
        || count_before_word(stripped, "deselected").is_some()
}

fn count_before_word(text: &str, keyword: &str) -> Option<u64> {
    let tokens: Vec<&str> = text
        .split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';' | '|' | '(' | ')' | '='))
        .filter(|part| !part.is_empty())
        .collect();
    for pair in tokens.windows(2) {
        if pair[1] == keyword {
            if let Ok(num) = pair[0].parse::<u64>() {
                return Some(num);
            }
        }
    }
    None
}

/// The names libtest marks `FAILED` (`test tests::adds ... FAILED`), in order, once each.
pub fn cargo_failures(stdout: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let Some(rest) = line.trim_end().strip_prefix("test ") else {
            continue;
        };
        let Some(name) = rest.strip_suffix(" ... FAILED") else {
            continue;
        };
        let name = name.trim();
        if !name.is_empty() && !names.iter().any(|known| known == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// A compile or link failure is unviable. An assertion failure is a kill. A timeout is neither.
pub fn classify(timed_out: bool, code: Option<i32>, stderr: &str) -> Verdict {
    if timed_out {
        return Verdict::Timeout;
    }
    if code == Some(0) {
        return Verdict::Survived;
    }
    if is_windows_loader_crash(code) {
        return Verdict::Error;
    }
    if shell_reports_missing_command(code, stderr) {
        return Verdict::Error;
    }
    if looks_unviable(stderr) {
        return Verdict::Unviable;
    }
    if code.is_none() {
        return Verdict::Error;
    }
    Verdict::Killed
}

/// Windows NTSTATUS loader/init crash exit codes (e.g. `0xC0000142` / `-1073741502`
/// `STATUS_DLL_INIT_FAILED` when MSYS2 `sh.exe` fails to initialize under a restricted token).
pub fn is_windows_loader_crash(code: Option<i32>) -> bool {
    let Some(raw) = code else {
        return false;
    };
    matches!(
        raw as u32,
        0xC000_0142 // STATUS_DLL_INIT_FAILED
            | 0xC000_0135 // STATUS_DLL_NOT_FOUND
            | 0xC000_0139 // STATUS_ENTRYPOINT_NOT_FOUND
            | 0xC000_0022 // STATUS_ACCESS_DENIED
            | 0xC000_007B // STATUS_INVALID_IMAGE_FORMAT
            | 0xC000_0143 // STATUS_MISSING_SYSTEMFILE
    )
}

/// True when a suite process ended with a Windows loader/runtime crash or an NTSTATUS `0xCxxxxxxx`
/// exit code with no test output — never a test assertion failure.
pub fn is_abnormal_crash(code: Option<i32>, stdout: &str, stderr: &str) -> bool {
    let Some(raw) = code else {
        return true;
    };
    if is_windows_loader_crash(Some(raw)) {
        return true;
    }
    let u = raw as u32;
    (u & 0xF000_0000) == 0xC000_0000 && stdout.trim().is_empty() && stderr.trim().is_empty()
}

/// `/bin/sh` exits 127 when the suite command is not on `PATH`.
/// Bash writes `command not found`. Dash, the usual `/bin/sh` on Ubuntu, writes `: not found`.
fn shell_reports_missing_command(code: Option<i32>, text: &str) -> bool {
    code == Some(127) && (text.contains("command not found") || text.contains(": not found"))
}

fn looks_unviable(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    // Cargo stopped before any test ran. The source lines rustc quotes in its error can say
    // `panic!` or `assert!`, which is not a test failing.
    if lower.contains("could not compile") && !lower.contains("test result:") {
        return true;
    }
    if lower.contains("assertion") || lower.contains("panic") {
        return false;
    }
    const MARKERS: &[&str] = &[
        "error:",
        "compilation failed",
        "could not compile",
        "cannot find symbol",
        "does not compile",
        "syntax error",
        "undefined reference",
        "undefined:",
        "[build failed]",
        "build failed",
        "linker",
        "cannot find module",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

pub fn counts_of(verdicts: &[Verdict]) -> Counts {
    let mut counts = Counts {
        no_coverage: 0,
        survived: 0,
        killed: 0,
        unviable: 0,
        flaky: 0,
        timeouts: 0,
        errors: 0,
        finished: verdicts.len(),
    };
    for verdict in verdicts {
        match verdict {
            Verdict::Killed => counts.killed += 1,
            Verdict::Survived => counts.survived += 1,
            Verdict::NoCoverage => counts.no_coverage += 1,
            Verdict::Unviable => counts.unviable += 1,
            Verdict::Timeout => counts.timeouts += 1,
            Verdict::Flaky => counts.flaky += 1,
            Verdict::Error => counts.errors += 1,
        }
    }
    counts
}

pub fn campaign_summary(counts: &Counts) -> String {
    let unviable = if counts.unviable > 0 {
        format!("{} did not build, ", counts.unviable)
    } else {
        String::new()
    };
    format!(
        "{} no coverage, {} survived, {} killed, {unviable}{} flaky, {} timed out, {} errored, of {} finished.",
        counts.no_coverage, counts.survived, counts.killed, counts.flaky, counts.timeouts, counts.errors, counts.finished
    )
}

/// No usable line map and a large batch stop before the first mutant.
/// A baseline under five seconds does not waive the stop.
pub fn scale_stop(has_line_map: bool, baseline_ms: Option<u64>, pending: usize) -> Option<String> {
    if has_line_map || pending <= LARGE_BATCH {
        return None;
    }
    let seconds = match baseline_ms {
        Some(ms) => format!("{:.1}", ms as f64 / 1000.0),
        None => "unknown".into(),
    };
    Some(format!(
        "No line map for this suite. The baseline took {seconds}s and {pending} mutants are waiting. Narrow --src or pass a patch slice. Nothing was started."
    ))
}

pub fn cap_tests(tests: &[String], max: usize) -> Selection {
    if tests.len() <= max {
        Selection {
            selected_count: tests.len(),
            capped: false,
            tests: tests.to_vec(),
        }
    } else {
        Selection {
            selected_count: max,
            capped: true,
            tests: tests.iter().take(max).cloned().collect(),
        }
    }
}

pub fn cap_note(max: usize) -> String {
    format!("Selection capped at {max} tests. The result names the cap.")
}

/// How many mutants with no result this call may score.
/// `Err` is the real pending count when `--confirm-count` does not match it.
pub fn chunk_budget(pending: usize, confirm: Option<usize>) -> Result<usize, usize> {
    match confirm {
        Some(count) if count == pending => Ok(pending),
        Some(_) => Err(pending),
        // A line map, or a batch the caller did not lock with --confirm-count, scores every mutant still waiting.
        // The unmapped stop above 30 is scale_stop, before this budget.
        None => Ok(pending),
    }
}

/// Fill `{file}` (the mutated file, from the package) and `{module}` (its module path: Rust
/// `fuel` for `src/fuel.rs`, `a::b` for `src/a/b.rs` or `src/a/b/mod.rs`; Python `pkg.mod`), so
/// a suite command can run only the tests that concern the mutated file, such as
/// `cargo test {module}`. With no file (the baseline and the tree check) the tokens are removed,
/// so those runs use the whole suite.
pub fn fill_place(command: &str, file: Option<&str>) -> String {
    if !command.contains("{file}") && !command.contains("{module}") {
        return command.to_string();
    }
    let Some(file) = file else {
        return command.replace("{file}", "").replace("{module}", "");
    };
    let safe = |text: &str| {
        if text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "_-./:".contains(ch))
        {
            text.to_string()
        } else {
            format!("'{}'", text.replace('\'', "'\\''"))
        }
    };
    command
        .replace("{file}", &safe(file))
        .replace("{module}", &safe(&module_path(file)))
}

/// `src/a/b.rs` to `a::b`, `pkg/mod.py` to `pkg.mod`; the crate root (`lib.rs`, `main.rs`) is empty.
pub fn module_path(file: &str) -> String {
    let file = file.replace('\\', "/");
    let rel = match file.rfind("src/") {
        Some(at) => &file[at + 4..],
        None => file.as_str(),
    };
    let (stem, ext) = rel.rsplit_once('.').unwrap_or((rel, ""));
    let mut parts: Vec<&str> = stem.split('/').filter(|part| !part.is_empty()).collect();
    if ext == "rs" && matches!(parts.last(), Some(&"mod" | &"lib" | &"main")) {
        parts.pop();
    }
    if ext == "py" && parts.last() == Some(&"__init__") {
        parts.pop();
    }
    parts.join(match ext {
        "rs" => "::",
        "py" => ".",
        _ => "/",
    })
}

/// Fill `{tests}` and `{tests,}`. `Ok(true)` means the command had neither token.
pub fn render_suite(command: &str, tests: &[String]) -> Result<(String, bool), String> {
    let space = command.contains("{tests}");
    let comma = command.contains("{tests,}");
    if !space && !comma {
        return Ok((command.to_string(), true));
    }
    for name in tests {
        if unsafe_test_name(name) {
            return Err(name.clone());
        }
    }
    let mut rendered = command.to_string();
    if comma {
        rendered = rendered.replace("{tests,}", &tests.join(","));
    }
    if space {
        let posix = uses_posix_shell();
        let quoted = tests
            .iter()
            .map(|name| quote_test_arg(name, posix))
            .collect::<Vec<_>>()
            .join(" ");
        rendered = rendered.replace("{tests}", &quoted);
    }
    Ok((rendered, false))
}

pub(crate) fn uses_posix_shell() -> bool {
    #[cfg(windows)]
    {
        crate::process::windows_sh().is_some()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Quote a validated test filter name for either a POSIX shell (`'name'`) or Windows `cmd.exe` /
/// direct argv (unquoted when safe, `"name"` if spaces or cmd metacharacters appear — never `'...'`).
pub fn quote_test_arg(name: &str, posix: bool) -> String {
    if posix {
        return format!("'{name}'");
    }
    let needs_quotes = name.is_empty()
        || name.chars().any(|ch| {
            ch.is_whitespace() || matches!(ch, '&' | '|' | '<' | '>' | '^' | '(' | ')' | '%' | '"')
        });
    if needs_quotes {
        format!("\"{}\"", name.replace('"', "\"\""))
    } else {
        name.to_string()
    }
}

pub fn is_unsafe_test_name(name: &str) -> bool {
    unsafe_test_name(name)
}

fn unsafe_test_name(name: &str) -> bool {
    name.is_empty()
        || name.starts_with('-')
        || name.split(':').any(|seg| seg.starts_with('-'))
        || name.chars().any(|ch| {
            !ch.is_ascii_alphanumeric()
                && ch != '_'
                && ch != '-'
                && ch != '.'
                && ch != '/'
                && ch != ':'
        })
}

/// Where one source line sits in a `files` map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineHit {
    /// The map does not choose lines. The shared test list, or the whole suite, applies.
    Unmapped,
    /// A choosing map does not list this line.
    Dark,
    /// The map lists this line. An empty vec means the suite hit it and named no test.
    Listed(Vec<String>),
}

/// A `files` map names tests. Any other text is a permission slip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestMap {
    pub chooses: bool,
    files: Vec<(String, Vec<MappedRange>)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MappedRange {
    start: usize,
    end: usize,
    tests: Vec<String>,
}

impl TestMap {
    pub fn slip() -> TestMap {
        TestMap {
            chooses: false,
            files: Vec::new(),
        }
    }

    pub fn names_for(&self, file: &str, line: usize) -> Vec<String> {
        match self.line_hit(file, line) {
            LineHit::Listed(names) => names,
            _ => Vec::new(),
        }
    }

    pub fn line_hit(&self, file: &str, line: usize) -> LineHit {
        if !self.chooses {
            return LineHit::Unmapped;
        }
        let file = normalize_path(file);
        let Some((_, ranges)) = self.files.iter().find(|(path, _)| path == &file) else {
            return LineHit::Dark;
        };
        let mut names = Vec::new();
        let mut listed = false;
        for range in ranges {
            if line >= range.start && line <= range.end {
                listed = true;
                for name in &range.tests {
                    push_unique(&mut names, name);
                }
            }
        }
        if listed {
            LineHit::Listed(names)
        } else {
            LineHit::Dark
        }
    }

    pub fn all_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for (_, ranges) in &self.files {
            for range in ranges {
                for name in &range.tests {
                    push_unique(&mut names, name);
                }
            }
        }
        names
    }
}

pub fn parse_test_map(text: &str) -> TestMap {
    let Ok(value) = json::parse(text) else {
        return TestMap::slip();
    };
    let Some(Value::Object(entries)) = value.get("files") else {
        return TestMap::slip();
    };
    let mut files = Vec::new();
    for (path, ranges) in entries {
        let mut parsed = Vec::new();
        if let Value::Array(items) = ranges {
            for item in items {
                let Some(start) = item
                    .get("start")
                    .and_then(Value::as_int)
                    .filter(|line| *line >= 1)
                else {
                    continue;
                };
                let Some(end) = item
                    .get("end")
                    .and_then(Value::as_int)
                    .filter(|line| *line >= start)
                else {
                    continue;
                };
                let tests = match item.get("tests") {
                    Some(Value::Array(names)) => names
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                    _ => Vec::new(),
                };
                parsed.push(MappedRange {
                    start: start as usize,
                    end: end as usize,
                    tests,
                });
            }
        }
        files.push((normalize_path(path), parsed));
    }
    TestMap {
        chooses: true,
        files,
    }
}

pub fn line_at(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let end = start.min(bytes.len());
    bytes[..end].iter().filter(|byte| **byte == b'\n').count() + 1
}

fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

fn push_unique(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|have| have == name) {
        names.push(name.to_string());
    }
}

/// Tally never deletes a test. The zero is the product, not a default the caller may raise.
pub fn deleted_tests() -> u64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libtest_failures_are_named() {
        let out = "running 3 tests\ntest tests::adds ... ok\ntest tests::clamps ... FAILED\ntest it::works ... FAILED\n\nfailures:\n\n---- tests::clamps stdout ----\ntest result: FAILED. 1 passed; 2 failed\n";
        assert_eq!(cargo_failures(out), ["tests::clamps", "it::works"]);
        assert!(cargo_failures("test result: ok. 3 passed\n").is_empty());
    }

    #[test]
    fn a_tap_run_with_no_tests_is_not_green() {
        let empty = "TAP version 13\n1..0\n# tests 0\n# pass 0\n# fail 0\n";
        assert_eq!(
            judge_baseline(true, false, Some(0), empty, ""),
            Baseline::NoReport
        );
        let real = "# tests 4\n# pass 4\n# fail 0\n";
        assert_eq!(
            judge_baseline(true, false, Some(0), real, ""),
            Baseline::Green
        );
        assert_eq!(
            judge_baseline(true, false, Some(0), "ok\n", ""),
            Baseline::Green
        );
    }

    #[test]
    fn red_baseline_and_missing_report_have_no_kill_count() {
        for kind in [
            Baseline::Red,
            Baseline::NoReport,
            Baseline::UnexpectedSkips,
            Baseline::TimedOut,
            Baseline::MissingTool,
        ] {
            let (summary, next) = baseline_refusal(kind).unwrap();
            assert!(!summary.contains("killed"));
            assert!(!next.contains("killed"));
        }
        assert!(baseline_refusal(Baseline::Green).is_none());
        assert_eq!(
            judge_baseline(true, false, Some(1), "fail", ""),
            Baseline::Red
        );
        assert_eq!(
            judge_baseline(true, false, Some(0), "", ""),
            Baseline::NoReport
        );
        assert_eq!(
            judge_baseline(true, true, None, "", "partial"),
            Baseline::TimedOut
        );
        assert_eq!(
            judge_baseline(false, false, None, "", ""),
            Baseline::MissingTool
        );
        assert_eq!(
            judge_baseline(
                true,
                false,
                Some(127),
                "",
                "/bin/sh: mocha: command not found\n"
            ),
            Baseline::MissingTool
        );
        assert_eq!(
            judge_baseline(true, false, Some(127), "", "sh: 1: mocha: not found\n"),
            Baseline::MissingTool
        );
        assert_eq!(
            judge_baseline(true, false, Some(127), "1 failed", "assertion failed"),
            Baseline::Red
        );
    }

    #[test]
    fn compile_failure_and_timeout_are_not_kills() {
        let unviable = classify(false, Some(1), "error: cannot find module foo");
        let timed = classify(true, None, "");
        let killed = classify(false, Some(1), "assertion failed: expected 1");
        let go_build = classify(
            false,
            Some(1),
            "./main.go:3:6: undefined: nope\nFAIL\tdemo [build failed]\n",
        );
        assert_eq!(unviable, Verdict::Unviable);
        assert!(!unviable.is_kill());
        assert_eq!(go_build, Verdict::Unviable);
        assert!(!go_build.is_kill());
        assert_eq!(timed, Verdict::Timeout);
        assert!(!timed.is_kill());
        assert!(killed.is_kill());
        let missing_bin = classify(false, Some(127), "/bin/sh: mocha: command not found\n");
        assert_eq!(missing_bin, Verdict::Error);
        assert!(!missing_bin.is_kill());
        let dash_missing = classify(false, Some(127), "sh: 1: mocha: not found\n");
        assert_eq!(dash_missing, Verdict::Error);
        assert!(!dash_missing.is_kill());
        let named_in_a_failure = classify(false, Some(1), "assertion failed: command not found");
        assert!(named_in_a_failure.is_kill());
        let dash_words_on_a_failure = classify(false, Some(1), "assertion failed: : not found");
        assert!(dash_words_on_a_failure.is_kill());
        assert!(classify(false, Some(127), "assertion failed").is_kill());
        // Windows loader/init crashes (e.g. MSYS2 sh.exe 0xC0000142 under sandbox) are Error, never Killed.
        assert_eq!(classify(false, Some(-1073741502), ""), Verdict::Error);
        assert!(is_windows_loader_crash(Some(-1073741502)));
        assert!(is_abnormal_crash(Some(-1073741502), "", ""));
        assert!(is_abnormal_crash(Some(-1073741819), "", ""));
        assert!(!is_abnormal_crash(Some(1), "", ""));
        let counts = counts_of(&[unviable, timed, killed, Verdict::Survived]);
        assert_eq!(counts.killed, 1);
        assert_eq!(counts.unviable, 1);
        assert_eq!(counts.timeouts, 1);
        let summary = campaign_summary(&counts);
        assert!(summary.contains("1 killed"));
        assert!(summary.contains("1 did not build"));
        assert!(summary.contains("1 timed out"));
    }

    #[test]
    fn unmapped_batch_stops_under_five_seconds() {
        let stop = scale_stop(false, Some(1_000), 31).unwrap();
        assert!(stop.contains("No line map"));
        assert!(stop.contains("31"));
        assert!(scale_stop(false, Some(1_000), 30).is_none());
        assert!(scale_stop(true, Some(20_000), 100).is_none());
        assert!(scale_stop(false, None, 31).is_some());
    }

    #[test]
    fn confirm_count_must_match_and_a_plain_call_stops_at_thirty() {
        assert_eq!(chunk_budget(31, None).unwrap(), 31);
        assert_eq!(chunk_budget(10, None).unwrap(), 10);
        assert_eq!(chunk_budget(31, Some(31)).unwrap(), 31);
        assert_eq!(chunk_budget(31, Some(30)).unwrap_err(), 31);
    }

    #[test]
    fn suite_tokens_quote_or_join_and_a_bad_name_refuses() {
        let names = vec!["Foo".into(), "Bar".into()];
        // One test build per mutant on a large crate is 25 minutes: a suite command can name only
        // the mutated file's tests, and the baseline still runs them all.
        assert_eq!(
            fill_place("cargo test {module}", Some("src/fuel.rs")),
            "cargo test fuel"
        );
        assert_eq!(
            fill_place("cargo test {module}", Some("crates/x/src/a/b/mod.rs")),
            "cargo test a::b"
        );
        assert_eq!(
            fill_place("cargo test {module}", Some("src/lib.rs")),
            "cargo test "
        );
        assert_eq!(
            fill_place("pytest -k x {file}", Some("pkg/my file.py")),
            "pytest -k x 'pkg/my file.py'"
        );
        assert_eq!(
            fill_place("python3 -m unittest {module}", Some("pkg/sub/__init__.py")),
            "python3 -m unittest pkg.sub"
        );
        assert_eq!(fill_place("cargo test {module}", None), "cargo test ");
        assert_eq!(fill_place("cargo test", Some("src/a.rs")), "cargo test");
        let (spaced, whole) = render_suite("echo {tests}", &names).unwrap();
        assert!(!whole);
        assert_eq!(
            spaced,
            if uses_posix_shell() {
                "echo 'Foo' 'Bar'"
            } else {
                "echo Foo Bar"
            }
        );
        assert_eq!(
            quote_test_arg("double_positive_handles_sign", true),
            "'double_positive_handles_sign'"
        );
        assert_eq!(
            quote_test_arg("double_positive_handles_sign", false),
            "double_positive_handles_sign"
        );
        assert_eq!(quote_test_arg("with space", false), "\"with space\"");
        let (comma, _) = render_suite("mvn -B test -Dtest={tests,}", &names).unwrap();
        assert_eq!(comma, "mvn -B test -Dtest=Foo,Bar");
        let (_, whole) = render_suite("echo ok", &names).unwrap();
        assert!(whole);
        assert_eq!(
            render_suite("echo {tests}", &["a'b".into()]).unwrap_err(),
            "a'b"
        );
        assert_eq!(
            render_suite("echo {tests,}", &["a,b".into()]).unwrap_err(),
            "a,b"
        );
    }

    #[test]
    fn a_files_map_names_tests_and_a_slip_does_not() {
        let slip = parse_test_map("{\"lines\":[1]}");
        assert!(!slip.chooses);
        assert!(slip.names_for("src/A.java", 3).is_empty());
        let map = parse_test_map(
            r#"{"files":{"src/A.java":[{"start":3,"end":3,"tests":["FooTest","FooTest"]},{"start":3,"end":5,"tests":["BarTest"]}],"src\\B.java":[{"start":1,"end":1,"tests":["Other"]}]}}"#,
        );
        assert!(map.chooses);
        assert_eq!(
            map.names_for("src/A.java", 3),
            vec!["FooTest".to_string(), "BarTest".to_string()]
        );
        assert!(matches!(map.line_hit("src/A.java", 6), LineHit::Dark));
        assert!(map.names_for("src/A.java", 6).is_empty());
        assert_eq!(map.names_for("src/B.java", 1), vec!["Other".to_string()]);
        let bare = parse_test_map(r#"{"files":{"src/A.java":[{"start":4,"end":4,"tests":[]}]}}"#);
        assert!(
            matches!(bare.line_hit("src/A.java", 4), LineHit::Listed(names) if names.is_empty())
        );
        assert!(matches!(bare.line_hit("src/A.java", 3), LineHit::Dark));
        assert_eq!(
            map.all_names(),
            vec![
                "FooTest".to_string(),
                "BarTest".to_string(),
                "Other".to_string()
            ]
        );
        assert_eq!(line_at("a\nb\nc", 0), 1);
        assert_eq!(line_at("a\nb\nc", 2), 2);
        assert!(!parse_test_map("not json").chooses);
        assert!(!parse_test_map("{\"files\":[]}").chooses);
    }

    #[test]
    fn selection_over_thirty_is_capped_and_marked() {
        let tests: Vec<String> = (0..40).map(|index| format!("test{index}")).collect();
        let capped = cap_tests(&tests, DEFAULT_MAX_SELECTED);
        assert!(capped.capped);
        assert_eq!(capped.selected_count, 30);
        assert_eq!(capped.tests.len(), 30);
        let exact = cap_tests(&tests[..30], 30);
        assert!(!exact.capped);
        assert_eq!(deleted_tests(), 0);
    }

    /// A large Rust workspace (one crate: 5 of 15 mutants did not build): a compile error that quotes a
    /// line with `panic!` in it was read as a test failing, so it counted as a kill.
    #[test]
    fn a_cargo_compile_error_quoting_panic_is_unviable_not_a_kill() {
        let text = "error[E0308]: mismatched types\n --> src/lib.rs:4:9\n  |\n4 |     if x || panic!(\"no\") {\n  |\nerror: could not compile `gate` (lib) due to 1 previous error\n";
        assert_eq!(classify(false, Some(101), text), Verdict::Unviable);
        let ran = "test tests::a ... FAILED\nthread 'tests::a' panicked at src/lib.rs:9:5\ntest result: FAILED. 0 passed; 1 failed\n";
        assert_eq!(classify(false, Some(101), ran), Verdict::Killed);
    }

    #[test]
    fn cargo_go_pytest_jest_and_tap_reject_zero_tests_and_report_skips_unless_strict() {
        // Cargo: 0 tests across binaries fails closed.
        let cargo_zero = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
        assert_eq!(
            judge_baseline(true, false, Some(0), cargo_zero, ""),
            Baseline::NoReport
        );
        assert!(ran_no_tests(cargo_zero));

        // Cargo: multi-binary where one binary has 0 tests and another has 3 passed is Green.
        let cargo_multi = "running 3 tests\ntest a ... ok\ntest result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\nrunning 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n";
        assert_eq!(
            judge_baseline(true, false, Some(0), cargo_multi, ""),
            Baseline::Green
        );

        // Cargo: passing suite with ignored tests is Green by default (skips reported),
        // and refuses with UnexpectedSkips only under strict_skips.
        let cargo_ignored = "running 4 tests\ntest a ... ok\ntest slow::parity ... ignored\ntest result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n";
        assert_eq!(
            judge_baseline(true, false, Some(0), cargo_ignored, ""),
            Baseline::Green
        );
        assert_eq!(
            judge_baseline_strict(true, false, Some(0), cargo_ignored, "", true),
            Baseline::UnexpectedSkips
        );
        let cargo_stats = parse_baseline_stats(cargo_ignored, "");
        assert_eq!(cargo_stats.skipped, Some(1));
        assert_eq!(cargo_stats.skipped_tests, vec!["slow::parity"]);
        // All tests ignored (0 executed): still NoReport when not strict.
        let cargo_all_ignored = "running 1 test\ntest only ... ignored\ntest result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n";
        assert_eq!(
            judge_baseline(true, false, Some(0), cargo_all_ignored, ""),
            Baseline::NoReport
        );
        assert_eq!(
            judge_baseline_strict(true, false, Some(0), cargo_all_ignored, "", true),
            Baseline::UnexpectedSkips
        );

        // Go: [no test files] and warning: no tests to run fail closed; passing + skip is Green unless strict.
        assert_eq!(
            judge_baseline(
                true,
                false,
                Some(0),
                "?   \texample.com/pkg\t[no test files]\n",
                ""
            ),
            Baseline::NoReport
        );
        assert_eq!(
            judge_baseline(
                true,
                false,
                Some(0),
                "testing: warning: no tests to run\nPASS\nok  \texample.com/pkg\t0.001s\n",
                ""
            ),
            Baseline::NoReport
        );
        let go_mixed = "=== RUN   TestOk\n--- PASS: TestOk (0.00s)\n=== RUN   TestAuth\n--- SKIP: TestAuth (0.00s)\nPASS\nok  \texample.com/pkg\t0.002s\n";
        assert_eq!(
            judge_baseline(true, false, Some(0), go_mixed, ""),
            Baseline::Green
        );
        assert_eq!(
            judge_baseline_strict(true, false, Some(0), go_mixed, "", true),
            Baseline::UnexpectedSkips
        );
        assert_eq!(
            parse_baseline_stats(go_mixed, "").skipped_tests,
            vec!["TestAuth"]
        );
        // Go where the only test skipped (0 passed): NoReport when non-strict, UnexpectedSkips when strict.
        let go_only_skip =
            "=== RUN   TestAuth\n--- SKIP: TestAuth (0.00s)\nPASS\nok  \texample.com/pkg\t0.002s\n";
        assert_eq!(
            judge_baseline(true, false, Some(0), go_only_skip, ""),
            Baseline::NoReport
        );
        assert_eq!(
            judge_baseline_strict(true, false, Some(0), go_only_skip, "", true),
            Baseline::UnexpectedSkips
        );
        assert_eq!(
            judge_baseline(
                true,
                false,
                Some(0),
                "?   \texample.com/empty\t[no test files]\nok  \texample.com/real\t0.012s\n",
                ""
            ),
            Baseline::Green
        );

        // pytest: no tests ran / collected 0 items fail closed; passing + skipped is Green unless strict.
        assert_eq!(
            judge_baseline(true, false, Some(0), "=== no tests ran in 0.01s ===\n", ""),
            Baseline::NoReport
        );
        assert_eq!(
            judge_baseline(true, false, Some(0), "collected 0 items\n", ""),
            Baseline::NoReport
        );
        let py_skip =
            "tests/test_a.py::test_plat SKIPPED (linux only)\n3 passed, 1 skipped in 0.14s\n";
        assert_eq!(
            judge_baseline(true, false, Some(0), py_skip, ""),
            Baseline::Green
        );
        assert_eq!(
            judge_baseline_strict(true, false, Some(0), py_skip, "", true),
            Baseline::UnexpectedSkips
        );
        assert_eq!(
            parse_baseline_stats(py_skip, "").skipped_tests,
            vec!["tests/test_a.py::test_plat"]
        );
        assert_eq!(
            judge_baseline(true, false, Some(0), "1 skipped in 0.05s\n", ""),
            Baseline::NoReport
        );
        assert_eq!(
            judge_baseline(true, false, Some(0), "4 passed in 0.09s\n", ""),
            Baseline::Green
        );

        // Jest/Vitest: 0 total / No tests found fail closed; passing + skipped is Green unless strict.
        assert_eq!(
            judge_baseline(
                true,
                false,
                Some(0),
                "",
                "No tests found, exiting with code 0\n"
            ),
            Baseline::NoReport
        );
        assert_eq!(
            judge_baseline(true, false, Some(0), "", "Tests:       0 total\n"),
            Baseline::NoReport
        );
        let jest_skip = "○ skipped handles win32\nTests:       1 skipped, 2 passed, 3 total\n";
        assert_eq!(
            judge_baseline(true, false, Some(0), "", jest_skip),
            Baseline::Green
        );
        assert_eq!(
            judge_baseline_strict(true, false, Some(0), "", jest_skip, true),
            Baseline::UnexpectedSkips
        );
        assert_eq!(
            parse_baseline_stats("", jest_skip).skipped_tests,
            vec!["handles win32"]
        );
        assert_eq!(
            judge_baseline(true, false, Some(0), "", "Tests:       3 passed, 3 total\n"),
            Baseline::Green
        );

        // TAP: passing + skipped is Green unless strict; 0 passed + skipped is NoReport.
        let tap_skip = "ok 1 - passes\nok 2 - slow one # SKIP linux only\n# tests 3\n# pass 2\n# fail 0\n# skipped 1\n";
        assert_eq!(
            judge_baseline(true, false, Some(0), tap_skip, ""),
            Baseline::Green
        );
        assert_eq!(
            judge_baseline_strict(true, false, Some(0), tap_skip, "", true),
            Baseline::UnexpectedSkips
        );
        assert_eq!(
            parse_baseline_stats(tap_skip, "").skipped_tests,
            vec!["slow one"]
        );

        // Shared shape 1: up to 10 names in skipped_tests + skipped_more when > 10.
        let names: Vec<String> = (1..=12).map(|n| format!("t::skip_{n}")).collect();
        let env = attach_skips(
            crate::envelope::Envelope::new(true, "mutate.run", "ok", "next"),
            12,
            &names,
        );
        let json = env.to_value("");
        assert_eq!(json.get("skipped").and_then(Value::as_int), Some(12));
        let Some(Value::Array(listed)) = json.get("skipped_tests") else {
            panic!("expected skipped_tests");
        };
        assert_eq!(listed.len(), 10);
        assert_eq!(listed[0].as_str(), Some("t::skip_1"));
        assert_eq!(listed[9].as_str(), Some("t::skip_10"));
        assert_eq!(json.get("skipped_more").and_then(Value::as_int), Some(2));
        // No names printed: skipped_tests and skipped_more omitted.
        let no_names = attach_skips(
            crate::envelope::Envelope::new(true, "mutate.run", "ok", "next"),
            3,
            &[],
        )
        .to_value("");
        assert_eq!(no_names.get("skipped").and_then(Value::as_int), Some(3));
        assert!(no_names.get("skipped_tests").is_none());
        assert!(no_names.get("skipped_more").is_none());
    }
}
