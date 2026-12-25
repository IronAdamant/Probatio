//! `mutate run`. A red baseline, a missing report, a timeout, and a mutant that did not build
//! never become a kill count. A large batch with no line map stops before the first mutant.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::args::Flags;
use crate::decide::{self, Baseline, Counts, Selection, Verdict};
use crate::envelope::Envelope;
use crate::git_util::{self, Provenance};
use crate::json::{self, Value};
use crate::process::{self, TimedRun};
use crate::report;
use crate::tool_ledger::{self, LedgerEntry, ToolStatus};
use crate::worktree;

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
/// A clock taken from a measured baseline is this many times it.
const CLOCK_TIMES_BASELINE: u64 = 3;

/// The clock of each suite run, and why it is that long. Every answer says which it used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clock {
    pub ms: u64,
    pub basis: String,
}

impl Clock {
    /// Three times a measured baseline, never under the old default of 120 s; the default when
    /// nothing was measured. A suite measured at 178 s got 120 s and could not finish.
    pub fn fitted(measured: Option<(u64, String)>) -> Clock {
        match measured {
            Some((ms, by)) if ms.saturating_mul(CLOCK_TIMES_BASELINE) > DEFAULT_TIMEOUT_MS => Clock {
                ms: ms.saturating_mul(CLOCK_TIMES_BASELINE),
                basis: format!("{CLOCK_TIMES_BASELINE} times the baseline of {} s measured by {by}", ms.div_ceil(1000)),
            },
            Some((ms, by)) => Clock {
                ms: DEFAULT_TIMEOUT_MS,
                basis: format!("the default of 120 s: {CLOCK_TIMES_BASELINE} times the baseline of {} s measured by {by} is less", ms.div_ceil(1000)),
            },
            None => Clock { ms: DEFAULT_TIMEOUT_MS, basis: "the default of 120 s: no baseline measured yet".into() },
        }
    }

    pub fn value(&self) -> Value {
        Value::object(vec![
            ("timeoutMs", Value::Int(self.ms as i64)),
            ("basis", Value::String(self.basis.clone())),
        ])
    }
}

#[derive(Clone, Debug)]
struct LoadedMutant {
    id: String,
    file: String,
    start: usize,
    end: usize,
    original: String,
    replacement: String,
    tests: Vec<String>,
    /// From `mutants.json`. A hand-made mutant may leave it out.
    line: Option<i64>,
    /// The operator (`op` in `mutants.json`); empty for a hand-made mutant.
    op: String,
}

#[derive(Clone, Debug)]
struct Scored {
    kind: Verdict,
    duration_ms: u64,
    timed_out: bool,
    killed_by: Vec<String>,
    direction: String,
    reused: bool,
    mutant_hash: String,
    agent: String,
    cause: String,
    /// The last lines of a run that errored or did not build, so a refusal can show why.
    output: String,
    /// Parsed runner stats when the suite exited cleanly (used to report baseline skips).
    baseline_stats: Option<decide::BaselineStats>,
}

impl Scored {
    fn new(kind: Verdict, duration_ms: u64, timed_out: bool) -> Scored {
        Scored {
            kind,
            duration_ms,
            timed_out,
            killed_by: Vec::new(),
            direction: String::new(),
            reused: false,
            mutant_hash: String::new(),
            agent: String::new(),
            cause: String::new(),
            output: String::new(),
            baseline_stats: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PythonKind {
    Pytest,
    Unittest,
}

#[derive(Clone, Debug)]
struct BaselineRun {
    kind: Baseline,
    duration_ms: Option<u64>,
    template: Option<String>,
    /// Set after a Python baseline has looked for a coverage map.
    /// `lines.json` is that map. An empty string means coverage.py wrote nothing.
    line_map: Option<String>,
    /// The last lines the baseline printed. Not stored in `baseline.json`.
    tail: String,
    /// How long the baseline waited on another cargo's build lock, and who may hold it.
    lock_note: Option<String>,
    /// Concise single-line denominator evidence for `tool_ledger`.
    evidence: Option<String>,
    /// Cached `tool_ledger` entries persisted in `baseline.json` for resumed runs.
    ledger: Vec<LedgerEntry>,
    /// Skipped or ignored test count from the baseline run (shared shape 1).
    skipped: u64,
    /// Up to ten skipped or ignored test names from the baseline output, in output order.
    skipped_tests: Vec<String>,
    /// Process exit code of the live baseline run (not stored in `baseline.json`).
    exit_code: Option<i32>,
}

/// "Waited 95 s for a cargo build lock (not counted against the clock): ..." naming the holder
/// when it is a Probatio job on this machine. None when there was no wait.
fn lock_note(wait: Duration) -> Option<String> {
    if wait < Duration::from_secs(1) {
        return None;
    }
    let me = std::env::var("PROBATIO_JOB_ID").unwrap_or_default();
    let others = crate::jobs::running_records()
        .into_iter()
        .filter(|(id, _, _)| *id != me)
        .collect::<Vec<_>>();
    let holder = match others.first() {
        Some((id, tool, source)) => format!("Probatio job {id} ({tool}, on {source}) was running at the same time and may hold it; another cargo using the same build folder could too"),
        None => "no other Probatio job was running, so another cargo using the same build folder held it (a build or test started by you or another agent)".into(),
    };
    Some(format!(
        "Waited {} s for a cargo build lock (not counted against the clock): {holder}.",
        wait.as_secs()
    ))
}

pub fn run(flags: &Flags) -> Envelope {
    let command = "mutate.run";
    // The time budget counts from here, the baseline included: it is the wall clock a caller waits.
    let call_started = Instant::now();
    if flags.bool("low-priority", false) {
        process::lower_priority();
    }
    let package = match flags.need("package") {
        Ok(value) => PathBuf::from(value),
        Err(message) => return missing(command, &message),
    };
    let patches = match flags.need("patches") {
        Ok(value) => PathBuf::from(value),
        Err(message) => return missing(command, &message),
    };
    let out = match flags.need("out") {
        Ok(value) => PathBuf::from(value),
        Err(message) => return missing(command, &message),
    };
    if !package.is_dir() {
        return missing(command, "package is not a directory");
    }
    if let Err(message) = read_project(&package) {
        return Envelope::new(
            false,
            command,
            message,
            "Fix .probatio.json and run again. Discovery was not used.",
        );
    }
    let options = match crate::run_options::RunOptions::from_flags(flags) {
        Ok(options) => options,
        Err(message) => return missing(command, &message),
    };
    let mut suite = match suite_command(flags, &package) {
        Ok(value) => value,
        Err(message) => {
            let next = if message.contains(".probatio.json") && message.contains("not valid JSON") {
                "Fix .probatio.json and run again. Discovery was not used."
            } else if message.contains("package.json") && message.contains("not valid JSON") {
                "Fix package.json and run again. Discovery was not used."
            } else {
                "Pass --suite-command for a layout this binary does not discover."
            };
            return Envelope::new(false, command, message, next);
        }
    };
    if let Some(dir) = flags.get("tests-dir") {
        let explicit = flags.get("suite-command").is_some()
            || project_suite(&package).ok().flatten().is_some();
        if !explicit && !package.join(dir).is_dir() {
            return attach_suite(
                Envelope::new(
                    false,
                    command,
                    format!("no tests in {dir}"),
                    "Pass --suite-command, or create that directory.",
                ),
                &suite,
            );
        }
    }
    if flags.get("tests-dir").is_some()
        && flags.get("suite-command").is_none()
        && parse_python(&suite).is_some()
    {
        let dir = flags.get("tests-dir").unwrap_or("tests");
        if !suite.split_whitespace().any(|word| word == dir) {
            suite.push(' ');
            suite.push_str(dir);
        }
    }
    let mutants = match load_mutants(&patches) {
        Ok(value) => value,
        Err(message) => {
            return attach_suite(
                Envelope::new(
                    false,
                    command,
                    message,
                    "generate writes mutants.json. Point --patches at that directory or file.",
                ),
                &suite,
            )
        }
    };
    if mutants.is_empty() {
        return attach_suite(
            Envelope::new(
                false,
                command,
                "No mutants in that patch set.",
                "Nothing was mutated.",
            ),
            &suite,
        );
    }
    // Refuse mutating symlinks, reparse points, or targets escaping the package upfront.
    for mutant in &mutants {
        let target = match safe_join(&package, &mutant.file) {
            Ok(p) => p,
            Err(msg) => {
                return attach_suite(
                    Envelope::new(
                        false,
                        command,
                        msg,
                        "Refused mutating a path outside the package.",
                    ),
                    &suite,
                );
            }
        };
        if let Err(msg) = crate::safe_io::verify_contained_regular_write(&package, &target) {
            return attach_suite(
                Envelope::new(
                    false,
                    command,
                    msg,
                    "Refused mutating symlinks, reparse points, or targets outside the package.",
                ),
                &suite,
            );
        }
    }
    // The text each mutated file has now: the mutant spans were read from it, so the mutant
    // trees are made and restored from this, not from a file edited while the run goes on.
    let snapshot = snapshot_files(&package, &mutants);
    crate::diffscope::ignore_own_output(&out);
    if let Err(error) = fs::create_dir_all(&out) {
        return attach_suite(
            Envelope::new(
                false,
                command,
                error.to_string(),
                "The out directory could not be created.",
            ),
            &suite,
        );
    }

    let explicit_timeout = match flags.parse_int("timeout-ms") {
        Ok(value) => value,
        Err(message) => return missing(command, &message),
    };
    let legacy_timeout = match flags.parse_int("suite-timeout-ms") {
        Ok(value) => value,
        Err(message) => return missing(command, &message),
    };
    let clock = match explicit_timeout.or(legacy_timeout) {
        Some(value) => Clock {
            ms: value.max(1),
            basis: "the timeoutMs you passed".into(),
        },
        None => {
            // A measured baseline from the caller (`mutate diff` passes the estimate's or the
            // last run's), else this out directory's last baseline.
            let passed = flags.parse_int("measured-ms").ok().flatten().map(|ms| {
                (
                    ms,
                    flags
                        .get("measured-by")
                        .unwrap_or("a measured run")
                        .to_string(),
                )
            });
            let saved = read_baseline(&out.join("baseline.json"))
                .filter(|saved| {
                    saved.template.as_deref() == Some(suite.as_str())
                        && saved.kind == Baseline::Green
                })
                .and_then(|saved| saved.duration_ms)
                .map(|ms| (ms, "the last baseline in this out directory".to_string()));
            Clock::fitted(passed.or(saved))
        }
    };
    let timeout_ms = clock.ms;
    let timeout = Duration::from_millis(timeout_ms);
    let unset = options.unset.clone();
    let project = project_env(&package);
    let max_selected = selection_cap(flags);
    if let Some(raw_map_path) = flags.get("line-map") {
        if let Err(msg) = crate::safe_io::validate_line_map_file(raw_map_path) {
            return attach_suite(
                Envelope::new(false, command, msg, "Pass a valid line map file."),
                &suite,
            );
        }
    }
    let caller_line_map = flags
        .get("line-map")
        .filter(|path| usable_line_map(path))
        .map(PathBuf::from);
    let mut has_line_map = caller_line_map.is_some();
    let mut map = match &caller_line_map {
        Some(path) => load_map_file(path),
        None => decide::TestMap::slip(),
    };
    let python = parse_python(&suite);
    if python.is_none() {
        suite = resolve_python_in_shell(&suite, &package);
    }
    let python_files = match &python {
        Some(parsed) if parsed.kind == PythonKind::Unittest => {
            unittest_files(&package, parsed.start_dir.as_deref())
        }
        _ => Vec::new(),
    };
    let python_program = python
        .as_ref()
        .map(|parsed| interpreter_for(&parsed.program, &package))
        .unwrap_or_default();
    let shared_tests = flags
        .get("tests")
        .and_then(|path| read_test_list(Path::new(path)));
    let baseline_tests = if map.chooses {
        map.all_names()
    } else {
        shared_tests.clone().unwrap_or_default()
    };
    if command_asks_for_names(&suite) && baseline_tests.is_empty() && !map.chooses {
        return attach_suite(
            Envelope::new(
                false,
                command,
                "The suite command asks for test names and none were given.",
                "Pass --tests or a files line map. Nothing was mutated.",
            ),
            &suite,
        );
    }
    let whole_suite = !command_asks_for_names(&suite);
    let baseline_suite = if python.is_some() {
        suite.clone()
    } else {
        match decide::render_suite(&suite, &baseline_tests) {
            // `{file}` and `{module}` are a mutant's; the baseline runs the whole suite.
            Ok((rendered, _)) => decide::fill_place(&rendered, None),
            Err(name) => {
                return attach_suite(
                    Envelope::new(
                        false,
                        command,
                        format!("The selected name {name} cannot be placed in the suite command."),
                        "Nothing was mutated with that command.",
                    ),
                    &suite,
                )
            }
        }
    };

    let repo = if let Some(path) = options.repo.clone() {
        if !path.is_dir() || !worktree::is_git_repo(&path) {
            return attach_suite(
                Envelope::new(
                    false,
                    command,
                    "repo is not a git repository",
                    "Pass --repo as the git root.",
                ),
                &suite,
            );
        }
        path
    } else {
        // The checkout's top, not the package: a package that is a workspace member or a module
        // needs the rest of the checkout (the workspace root manifest, sibling crates) to build.
        // The suite still runs in the package's own folder inside the worktree.
        worktree::toplevel(&package).unwrap_or_else(|| package.clone())
    };
    let git = worktree::is_git_repo(&repo);
    let pinned = if let Some(name) = options.commit.clone() {
        if !git {
            return attach_suite(
                Envelope::new(
                    false,
                    command,
                    "that commit does not resolve",
                    "Pass --commit that exists in the repository.",
                ),
                &suite,
            );
        }
        match worktree::resolve_commit(&repo, &name) {
            Ok(sha) => Some(sha),
            Err(message) => {
                return attach_suite(
                    Envelope::new(
                        false,
                        command,
                        message,
                        "Pass --commit that exists in the repository.",
                    ),
                    &suite,
                )
            }
        }
    } else {
        None
    };
    let seed = flags.get("target-dir").map(PathBuf::from);
    // Scratch-only baseline: whenever `pinned` is absent, run the baseline in the first
    // scratch mutant tree rather than the live user worktree so tests (e.g. Python
    // `__pycache__`, build caches, temp files) NEVER dirty `git status` in the user's repo.
    let in_tree = pinned.is_none();
    let workers_n = flags.int("workers", 1).unwrap_or(1).max(1) as usize;
    let place = Place {
        git,
        repo: &repo,
        package: &package,
        timeout,
        deadline: None,
        seed: seed.as_deref(),
    };
    let pinned_files: HashMap<String, Vec<u8>> = snapshot
        .into_iter()
        .map(|(file, bytes)| (tree_rel(&file, &place), bytes))
        .collect();

    if let Some(history) = &options.history {
        crate::run_options::copy_history_map(history, &out);
    }
    let baseline_saved = read_baseline(&out.join("baseline.json")).is_some_and(|saved| {
        saved.kind == Baseline::Green && saved.template.as_deref() == Some(suite.as_str())
    });
    // Where the baseline (and a coverage tool) runs, with what environment and clock.
    let mut ready: Option<Ready> = None;
    let mut run_dir = package.clone();
    let mut run_env = project.clone();
    let mut baseline_suite = baseline_suite;
    let mut baseline_clock = timeout;
    if in_tree && !baseline_saved {
        let waiting = mutants
            .iter()
            .filter(|mutant| !result_path(&out, &mutant.id).exists())
            .count();
        let slots = match prepared_slots(&place, workers_n.min(waiting.max(1)), &pinned_files) {
            Ok(slots) => slots,
            Err(message) => {
                return attach_suite(
                    Envelope::new(false, command, message, "Nothing was mutated and nothing ran in your tree. Fix the cause, then make the same call."),
                    &suite,
                )
            }
        };
        run_dir = slot_root(&slots[0], &place);
        let target = slots[0].target.clone();
        run_env.retain(|(key, _)| key != "CARGO_TARGET_DIR");
        run_env.push(("CARGO_TARGET_DIR".into(), target.display().to_string()));
        if !run_env
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case("PYTHONDONTWRITEBYTECODE"))
        {
            run_env.push(("PYTHONDONTWRITEBYTECODE".into(), "1".into()));
        }
        baseline_suite = with_target_dir(&baseline_suite, &target);
        // Stretch the first-build clock to 30 min only when the caller explicitly asked for an
        // isolated cross-worktree/target-dir build (`--worktree-root` / `--target-dir`), so
        // explicit `--timeout-ms` values on normal scratch baselines are strictly honored.
        if flags.get("worktree-root").is_some() || seed.is_some() {
            baseline_clock = timeout.saturating_mul(10).max(Duration::from_secs(1800));
        }
        ready = Some(Ready {
            slots,
            first_checked: true,
        });
    }
    let mut unset_here = unset.clone();
    if ready.is_some() {
        unset_here.retain(|key| key != "CARGO_TARGET_DIR");
    }
    if !baseline_saved {
        if let Some(message) = run_build(
            options.build.as_deref(),
            &run_dir,
            &run_dir,
            &run_env,
            &unset_here,
            baseline_clock,
            true,
        ) {
            return attach_suite(
                Envelope::new(false, command, message, "Nothing was mutated."),
                &suite,
            );
        }
    }
    let strict_skips = flags.bool("strict-skips", false);
    let require_test_report = flags.bool("require-test-report", false);
    let mut coverage_note: Option<String> = None;
    let mut baseline = if let Some(parsed) = &python {
        let python_suite = PythonSuite {
            parsed,
            program: &python_program,
            files: &python_files,
        };
        let suite_env = SuiteEnv {
            timeout: baseline_clock,
            env: &run_env,
            unset: &unset_here,
        };
        match python_baseline(
            &run_dir,
            &out,
            &suite,
            &python_suite,
            &baseline_tests,
            caller_line_map.is_none(),
            &suite_env,
            strict_skips,
        ) {
            Ok(value) => value,
            Err(envelope) => return attach_suite(*envelope, &suite),
        }
    } else {
        prepared_baseline(
            &run_dir,
            &out,
            &suite,
            &baseline_suite,
            baseline_clock,
            &run_env,
            &unset_here,
            strict_skips,
            require_test_report,
        )
    };
    let mut tool_ledger: Vec<LedgerEntry> = Vec::new();
    let baseline_entry = baseline_ledger_entry(&suite, &baseline);
    tool_ledger.push(baseline_entry);
    let mut coverage_entry: Option<LedgerEntry> = None;
    if baseline.kind == Baseline::Green && caller_line_map.is_some() {
        if let Some(name) = coverage_tool_name(&suite, python.as_ref()) {
            coverage_entry = Some(LedgerEntry::new(
                name,
                ToolStatus::NotRun,
                "skipped; caller provided --line-map",
            ));
        }
    }
    if baseline.kind == Baseline::Green && caller_line_map.is_none() {
        if python.is_some() {
            if baseline.line_map.as_deref() == Some("lines.json") {
                let path = out.join("lines.json");
                if path.to_str().is_some_and(usable_line_map) {
                    map = load_map_file(&path);
                    has_line_map = true;
                    coverage_entry = Some(python_coverage_pass_entry(python.as_ref()));
                }
            } else if baseline.line_map.is_none() {
                match adopt_coverage(&out) {
                    Some(adopted) => {
                        baseline.line_map = Some("lines.json".into());
                        map = adopted;
                        has_line_map = true;
                        coverage_entry = Some(python_coverage_pass_entry(python.as_ref()));
                    }
                    None => baseline.line_map = Some(String::new()),
                }
            }
            if baseline.line_map.as_deref() == Some("") {
                let (note, entry) =
                    python_coverage_missing(python.as_ref(), &python_program, &out, &run_dir);
                coverage_note = Some(note);
                coverage_entry = Some(entry);
            }
        } else if baseline.line_map.as_deref() == Some("lines.json") {
            let path = out.join("lines.json");
            if path.to_str().is_some_and(usable_line_map) {
                map = load_map_file(&path);
                has_line_map = true;
                coverage_entry = cached_coverage_entry(&baseline, &suite, true);
            }
        } else if baseline.line_map.as_deref() == Some("") {
            coverage_note = empty_coverage_note(&suite);
            coverage_entry = cached_coverage_entry(&baseline, &suite, false);
        } else if baseline.line_map.is_none()
            && usable_line_map(&out.join("lines.json").display().to_string())
        {
            map = load_map_file(&out.join("lines.json"));
            baseline.line_map = Some("lines.json".into());
            has_line_map = true;
            coverage_entry = cached_coverage_entry(&baseline, &suite, true);
        } else if baseline.line_map.is_none() {
            // In your package a coverage tool runs as before, with no extra environment.
            let tool_env: &[(String, String)] = if ready.is_some() { &run_env } else { &[] };
            match collect_language(&run_dir, &out, &suite, baseline_clock, tool_env) {
                Collect::Skip => {}
                Collect::Ready(adopted, entry) => {
                    baseline.line_map = Some("lines.json".into());
                    map = adopted;
                    has_line_map = true;
                    coverage_entry = Some(entry);
                }
                Collect::Empty(note, entry) => {
                    baseline.line_map = Some(String::new());
                    coverage_note = Some(note);
                    coverage_entry = Some(entry);
                }
            }
        }
    }
    if let Some(entry) = coverage_entry {
        tool_ledger.push(entry);
    }
    baseline.ledger = tool_ledger.clone();
    let caller_is_auto = caller_line_map
        .as_ref()
        .is_some_and(|path| path == &out.join("lines.json"));
    let auto_map = map.chooses
        && baseline.line_map.as_deref() == Some("lines.json")
        && (caller_line_map.is_none() || caller_is_auto);
    let launcher_selects = auto_map && python.is_some();
    if auto_map {
        has_line_map = true;
    }
    if let Err(error) = write_baseline(&out, &baseline) {
        return attach_suite(
            Envelope::new(
                false,
                command,
                error,
                "The baseline record could not be written.",
            ),
            &suite,
        );
    }
    if let Some((summary, next)) = decide::baseline_refusal(baseline.kind.clone()) {
        let mut next = next.to_string();
        if store_python_stub(&baseline.tail) {
            next.push_str(" python3 here is the Microsoft Store placeholder, not Python. Install Python, or pass suiteCommand with the full path of python.exe.");
        } else if baseline.kind == Baseline::NoReport
            && decide::ran_no_tests(&baseline.tail.replace(" | ", "\n"))
        {
            next.push_str(" The suite exited 0 and counted 0 tests (# tests 0). Check that the test runner finds the test files.");
        } else if !baseline.tail.is_empty() {
            next.push_str(&format!(" Last output: {}", baseline.tail));
        }
        let mut summary = summary.to_string();
        let isolated_build = flags.get("worktree-root").is_some() || seed.is_some();
        if baseline.kind == Baseline::TimedOut && ready.is_some() && isolated_build {
            summary = format!(
                "The baseline timed out in the mutant tree, where it also builds: the clock was {} s (10 times the suite clock, at least 30 minutes). Nothing was mutated.",
                baseline_clock.as_secs()
            );
            next = format!(
                "Pass targetDir (a cargo target folder of this checkout) so the tree starts warm, or a larger timeoutMs. {next}"
            );
        } else if baseline.kind == Baseline::TimedOut {
            summary = format!(
                "The baseline timed out: the clock was {} s ({}). Nothing was mutated.",
                clock.ms.div_ceil(1000),
                clock.basis
            );
            next = format!(
                "Make the same call with timeoutMs {} (twice this clock) or more. {next}",
                clock.ms.saturating_mul(2)
            );
        }
        if ready.is_some()
            && matches!(baseline.kind, Baseline::Red | Baseline::NoReport)
            && baseline.exit_code.is_some_and(|code| code != 0)
        {
            summary.push_str(
                " The suite fails in the mutant tree with no mutant applied; if a test needs a file git ignores, list it in .probatio.json as \"copy\": [\"path\"].",
            );
            next.push_str(" The baseline ran in the mutant tree (a copy of your tracked and untracked files outside your tree), not in your tree. If the suite passes in your tree, a test needs a file git ignores: list it in .probatio.json as \"copy\": [\"path\"].");
        }
        if let Some(lock) = &baseline.lock_note {
            summary.push(' ');
            summary.push_str(lock);
        }
        let provenance = if git {
            git_util::compute_provenance(&repo, pinned.as_deref())
        } else {
            Provenance {
                git_commit: None,
                git_tree: None,
                timestamp: git_util::unix_timestamp(),
            }
        };
        let _ = git_util::write_receipt(&out, &provenance, false, false, 0, 0, baseline.skipped);
        let envelope = attach_suite(Envelope::new(false, command, summary, next), &suite)
            .with_extra("clock", clock.value())
            .with_extra("tool_ledger", tool_ledger::to_json_array(&tool_ledger));
        return decide::attach_skips(envelope, baseline.skipped, &baseline.skipped_tests);
    }

    let pending: Vec<&LoadedMutant> = mutants
        .iter()
        .filter(|mutant| !result_path(&out, &mutant.id).exists())
        .collect();
    // `mutate diff` passes these. `--serial` allows a large batch without a map, and keeps the
    // map the baseline writes. `--unmapped-max` is the most one call scores when there is no map.
    let serial = flags.bool("serial", false);
    let unmapped_max = if has_line_map {
        None
    } else {
        flags
            .parse_int("unmapped-max")
            .unwrap_or(None)
            .map(|max| max.max(1) as usize)
    };
    let gated = unmapped_max.map_or(pending.len(), |max| pending.len().min(max));
    if let Some(message) = decide::scale_stop(has_line_map || serial, baseline.duration_ms, gated) {
        let ids = pending
            .iter()
            .map(|mutant| mutant.id.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let _ = fs::write(out.join("not-started.txt"), format!("{ids}\n"));
        let mut next = "The ids are in not-started.txt. Nothing was started.".to_string();
        if let Some(note) = &coverage_note {
            next.push(' ');
            next.push_str(note);
        }
        return attach_suite(Envelope::new(false, command, message, &next), &suite);
    }

    let confirm = match flags.get("confirm-count") {
        None => None,
        Some(text) => match text.parse::<usize>() {
            Ok(count) => Some(count),
            Err(_) => {
                return attach_suite(
                    Envelope::new(
                        false,
                        command,
                        "--confirm-count is not a count.",
                        "Pass the number of mutants that have no result yet.",
                    ),
                    &suite,
                )
            }
        },
    };
    let mut budget = match decide::chunk_budget(pending.len(), confirm) {
        Ok(budget) => budget,
        Err(real) => {
            return attach_suite(
                Envelope::new(
                    false,
                    command,
                    "--confirm-count does not match the mutants still waiting.".to_string(),
                    format!("{real} mutants have no result yet. Nothing new was started."),
                ),
                &suite,
            )
        }
    };
    if let Some(max) = flags.parse_int("max-mutants").unwrap_or(None) {
        budget = budget.min(max as usize);
    }
    if let Some(max) = unmapped_max {
        budget = budget.min(max);
    }
    let batch: Vec<&LoadedMutant> = pending.into_iter().take(budget).collect();
    if whole_suite && map.chooses && !auto_map {
        let named = batch.iter().any(|mutant| {
            mutant.tests.is_empty()
                && !names_for_mutant(&package, mutant, &map, shared_tests.as_deref()).is_empty()
        });
        if named {
            return attach_suite(
                Envelope::new(
                    false,
                    command,
                    "The line map named tests and the suite command has no {tests} token.",
                    "Put {tests} or {tests,} in the suite command. Nothing was mutated.",
                ),
                &suite,
            );
        }
    }
    if python.is_none() {
        for mutant in &batch {
            let tests = names_for_mutant(&package, mutant, &map, shared_tests.as_deref());
            let selection = decide::cap_tests(&tests, max_selected);
            if let Err(name) = decide::render_suite(&suite, &selection.tests) {
                return attach_suite(
                    Envelope::new(
                        false,
                        command,
                        format!("The selected name {name} cannot be placed in the suite command."),
                        "Nothing was mutated with that command.",
                    ),
                    &suite,
                );
            }
        }
    }

    let run_id = worktree::run_id_for(&out);
    if git {
        let _ = worktree::remove_leftovers(&repo, &run_id);
    }
    if let Err(error) = fs::create_dir_all(out.join("results")) {
        return attach_suite(
            Envelope::new(
                false,
                command,
                error.to_string(),
                "The results directory could not be created.",
            ),
            &suite,
        );
    }

    let mut verdicts = Vec::new();
    let mut any_capped = false;
    let mut started_this_call = 0usize;
    let mut scored_from_exit = false;
    let mut jobs = Vec::new();
    let budget_ms = flags
        .parse_int("budget-ms")
        .unwrap_or(None)
        .or_else(|| {
            flags
                .parse_int("max-minutes")
                .ok()
                .flatten()
                .map(|minutes| minutes.saturating_mul(60_000))
        })
        .or_else(|| {
            if has_line_map {
                flags.parse_int("mapped-budget-ms").unwrap_or(None)
            } else {
                None
            }
        });
    let deadline =
        budget_ms.and_then(|limit| crate::safe_io::bounded_deadline_millis(call_started, limit));
    let score_timeout = Duration::from_millis(if explicit_timeout.is_some() {
        timeout_ms
    } else {
        crate::run_options::mutant_timeout_ms(
            timeout_ms,
            baseline.duration_ms,
            options.timeout_multiple,
            options.timeout_floor_ms,
        )
    });
    let history = options
        .history
        .as_deref()
        .map(crate::run_options::load_history)
        .unwrap_or_default();
    let tests_dir = options.tests_dir.clone().unwrap_or_else(|| "tests".into());
    for mutant in &mutants {
        let path = result_path(&out, &mutant.id);
        if path.exists() {
            match verdict_of_file(&path) {
                Some(kind) => verdicts.push(kind),
                None => {
                    return attach_suite(
                        Envelope::new(
                            false,
                            command,
                            format!("corrupt mutant result file: {}", path.display()),
                            "Remove or regenerate the corrupt result file, then rerun.",
                        ),
                        &suite,
                    );
                }
            }
            continue;
        }
        if started_this_call >= budget {
            continue;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline && started_this_call > 0) {
            continue;
        }
        let mutant_hash = crate::run_options::patch_hash(
            &patches,
            &mutant.id,
            &mutant.file,
            mutant.start,
            mutant.end,
            &mutant.original,
            &mutant.replacement,
        );
        if let Some(entry) = history.iter().find(|entry| entry.id == mutant.id) {
            if crate::run_options::reusable(entry, &mutant_hash, &package) {
                if let Err(error) = write_reused(&path, mutant, entry, options.agent.as_deref()) {
                    return attach_suite(
                        Envelope::new(
                            false,
                            command,
                            error,
                            "A mutant result could not be written.",
                        ),
                        &suite,
                    );
                }
                if let Some(kind) = verdict_of_file(&path) {
                    verdicts.push(kind);
                }
                started_this_call += 1;
                continue;
            }
        }
        let hit = hit_for_mutant(&package, mutant, &map);
        if matches!(hit, decide::LineHit::Dark) {
            let scored = Scored::new(Verdict::NoCoverage, 0, false);
            let selection = Selection {
                tests: Vec::new(),
                selected_count: 0,
                capped: false,
            };
            if let Err(error) = write_result(&path, mutant, &scored, &selection, max_selected, None)
            {
                return attach_suite(
                    Envelope::new(
                        false,
                        command,
                        error,
                        "A mutant result could not be written.",
                    ),
                    &suite,
                );
            }
            verdicts.push(scored.kind);
            started_this_call += 1;
            continue;
        }
        let only = flags.texts("only-test");
        let tests = if !only.is_empty() {
            only
        } else {
            match &hit {
                decide::LineHit::Listed(names) => names.clone(),
                decide::LineHit::Unmapped => shared_tests.clone().unwrap_or_default(),
                decide::LineHit::Dark => Vec::new(),
            }
        };
        // The reporter runs every name a baseline map gave the line: a cap there would leave out a
        // test that ran the line and could have failed. The cap still applies to a caller's names.
        let cap = if launcher_selects && matches!(hit, decide::LineHit::Listed(_)) {
            usize::MAX
        } else {
            max_selected
        };
        let mut selection = decide::cap_tests(&tests, cap);
        let mut affected_files = Vec::new();
        if options.affected {
            let found = crate::run_options::affected_tests(&package, &tests_dir, &mutant.file);
            if !found.is_empty() {
                affected_files = found.clone();
                if selection.tests.is_empty() {
                    selection = decide::cap_tests(&found, max_selected);
                } else {
                    let hit: Vec<String> = selection
                        .tests
                        .iter()
                        .filter(|name| {
                            found.iter().any(|file| {
                                *name == file
                                    || name.ends_with(file)
                                    || file.ends_with(name.as_str())
                            })
                        })
                        .cloned()
                        .collect();
                    if !hit.is_empty() {
                        selection = decide::cap_tests(&hit, max_selected);
                    }
                }
            }
        }
        if selection.capped {
            any_capped = true;
        }
        let (rendered, launch) = if let Some(parsed) = &python {
            let pass_names = launcher_selects || command_asks_for_names(&suite);
            let mut names = if pass_names {
                selection.tests.clone()
            } else {
                Vec::new()
            };
            let mut files = python_files.clone();
            if !affected_files.is_empty() {
                if names.is_empty() {
                    names = affected_files.clone();
                }
                files = affected_files.clone();
            }
            let reporter = match ensure_reporter(&out, parsed.kind) {
                Ok(path) => path,
                Err(error) => {
                    return attach_suite(
                        Envelope::new(
                            false,
                            command,
                            error,
                            "The Python reporter could not be written.",
                        ),
                        &suite,
                    )
                }
            };
            let display = python_display(&python_program, &reporter, &names);
            (
                display,
                Some(PythonLaunch {
                    reporter,
                    program: python_program.clone(),
                    names,
                    files,
                    extra: parsed.extra.clone(),
                    kind: parsed.kind,
                }),
            )
        } else if is_node_test(&suite) {
            let reporter =
                ensure_node_reporter(&out).unwrap_or_else(|_| out.join("fail-reporter.mjs"));
            let file_timeout = crate::run_options::node_test_timeout_ms(
                &package,
                &affected_files,
                options.test_timeout_ms,
                timeout_ms,
            );
            let rendered = node_test_command(
                &reporter,
                &selection.tests,
                &affected_files,
                options.concurrency,
                file_timeout,
            );
            (rendered, None)
        } else {
            scored_from_exit = true;
            match decide::render_suite(&suite, &selection.tests) {
                Ok((rendered, _)) => (decide::fill_place(&rendered, Some(&mutant.file)), None),
                Err(name) => {
                    return attach_suite(
                        Envelope::new(
                            false,
                            command,
                            format!(
                                "The selected name {name} cannot be placed in the suite command."
                            ),
                            "Nothing was mutated with that command.",
                        ),
                        &suite,
                    )
                }
            }
        };
        let confirm = flags.bool("confirm", true);
        jobs.push(ScoreJob {
            mutant: (*mutant).clone(),
            rendered,
            launch,
            path,
            selection,
            confirm,
            hide: flags.texts("hide"),
            direction: options.direction,
            unset: unset.clone(),
            build: options.build.clone(),
            agent: options.agent.clone().unwrap_or_default(),
            commit: pinned.clone(),
            mutant_hash,
            project_env: project.clone(),
            require_test_report,
        });
        started_this_call += 1;
    }
    let provenance = if git {
        git_util::compute_provenance(&repo, pinned.as_deref())
    } else {
        Provenance {
            git_commit: None,
            git_tree: None,
            timestamp: git_util::unix_timestamp(),
        }
    };
    // Written before the first mutant, so a second agent's tally can count what is still waiting.
    let _ = write_run_json(&out, flags, &suite, &provenance, &tool_ledger);
    let place = Place {
        timeout: score_timeout,
        deadline,
        ..place
    };
    let tree = match run_jobs(
        &jobs,
        workers_n,
        &place,
        &mut verdicts,
        max_selected,
        &pinned_files,
        ready,
    ) {
        Ok(tree) => tree,
        Err(error) => {
            return attach_suite(
                Envelope::new(false, command, error, "Results written so far are kept. Fix the cause, then make the same call: it scores the mutants that have no result."),
                &suite,
            );
        }
    };
    if let Some(tree) = &tree {
        let _ = fs::write(out.join("tree.json"), json::stringify(&tree.value()));
    }
    // A job the budget stopped before it started has no result: it was not started this call.
    started_this_call -= jobs.iter().filter(|job| !job.path.exists()).count();
    let budget_hit = deadline.is_some_and(|deadline| Instant::now() >= deadline)
        && mutants
            .iter()
            .any(|mutant| !result_path(&out, &mutant.id).exists());

    let still: Vec<&str> = mutants
        .iter()
        .filter(|mutant| !result_path(&out, &mutant.id).exists())
        .map(|mutant| mutant.id.as_str())
        .collect();
    let waiting_path = out.join("not-started.txt");
    if still.is_empty() {
        let _ = fs::remove_file(&waiting_path);
    } else {
        let _ = fs::write(&waiting_path, format!("{}\n", still.join("\n")));
    }

    let counts = decide::counts_of(&verdicts);
    if counts.errors > 0 && counts.errors * 2 > counts.finished {
        return attach_suite(broken_tree(&counts, &jobs), &suite);
    }
    let summary = decide::campaign_summary(&counts);
    let waiting = if still.len() == 1 {
        "1 is still waiting".to_string()
    } else {
        format!("{} are still waiting", still.len())
    };
    let mut next = if !still.is_empty() && budget_hit {
        format!("The time budget ended this call after {started_this_call} mutants. {waiting}; nextCall continues them.")
    } else if !still.is_empty() {
        format!("{started_this_call} started this call. {waiting}.")
    } else if any_capped {
        decide::cap_note(max_selected)
    } else {
        "Each mutant is a file under results/. A kill is an assertion failure.".to_string()
    };
    if has_line_map && !map.chooses {
        next.push_str(" The line map allowed this batch. It did not choose tests.");
    } else if map.chooses && !map.all_names().is_empty() {
        next.push_str(" The line map named tests.");
    } else if map.chooses {
        next.push_str(" The line map marked covered lines.");
    }
    if whole_suite && !launcher_selects {
        next.push_str(" The suite ran whole.");
    }
    if scored_from_exit {
        next.push_str(" A crash whose text contains error: can be filed as did not build.");
    }
    if let Some(note) = &coverage_note {
        next.push(' ');
        next.push_str(note);
    }
    if still.is_empty() && counts.survived > 0 {
        next.push_str(" Run mutate tally on this out directory.");
    }
    let mut envelope = attach_suite(Envelope::new(true, command, summary, next), &suite)
        .with_extra("counts", counts_value(&counts))
        .with_extra("finished", Value::Int(counts.finished as i64))
        .with_extra("killed", Value::Int(counts.killed as i64))
        .with_extra("survived", Value::Int(counts.survived as i64))
        .with_extra("flaky", Value::Int(counts.flaky as i64))
        .with_extra("timeouts", Value::Int(counts.timeouts as i64))
        .with_extra("errors", Value::Int(counts.errors as i64))
        .with_extra("noCoverage", Value::Int(counts.no_coverage as i64))
        .with_extra("unviable", Value::Int(counts.unviable as i64))
        .with_extra("budgetHit", Value::Bool(budget_hit))
        .with_extra("lineMapUsed", Value::Bool(has_line_map))
        .with_extra("clock", clock.value());
    if let Some(lock) = &baseline.lock_note {
        envelope.next.push(' ');
        envelope.next.push_str(lock);
        envelope = envelope.with_extra("buildLock", Value::String(lock.clone()));
    }
    if let Some(tree) = &tree {
        envelope = envelope
            .with_extra("treePath", Value::String(tree.path.display().to_string()))
            .with_extra("treePathLength", Value::Int(tree.length as i64))
            .with_extra("longestTreePathLength", Value::Int(tree.longest as i64));
        if let Some(note) = tree.risk_note() {
            envelope.next.push(' ');
            envelope.next.push_str(&note);
        }
        if let Some((value, sentence)) = tree.seed_parts() {
            envelope.next.push(' ');
            envelope.next.push_str(&sentence);
            envelope = envelope.with_extra("targetDir", value);
        }
    }
    envelope = envelope.with_extra(
        "baselineIn",
        Value::String(if in_tree { "mutant tree" } else { "package" }.into()),
    );
    if let Some(table) = crate::table::from_results(&out, Some(&out.join("results"))) {
        envelope = envelope.with_extra("table", Value::String(table));
    }
    if !still.is_empty() {
        let auto = if auto_map {
            Some(out.join("lines.json"))
        } else {
            None
        };
        envelope.next_call = Some(resume_argv(
            flags,
            &suite,
            duration_ms(score_timeout),
            auto.as_deref(),
        ));
    } else if counts.survived > 0 {
        envelope.next_call = Some(vec![
            "mutate".into(),
            "tally".into(),
            "--out".into(),
            out.display().to_string(),
        ]);
    }
    let _ = write_history_file(&out, options.agent.as_deref());
    let _ = write_run_json(&out, flags, &suite, &provenance, &tool_ledger);
    let _ = git_util::write_receipt(
        &out,
        &provenance,
        still.is_empty(),
        true,
        counts.killed,
        counts.survived,
        baseline.skipped,
    );
    let envelope = decide::attach_skips(envelope, baseline.skipped, &baseline.skipped_tests);
    envelope.with_extra("tool_ledger", tool_ledger::to_json_array(&tool_ledger))
}

/// Most mutants errored before a test could judge them: the mutant tree did not build or start.
/// That is never a pass, so it is a refusal with no kill count. The error results are removed,
/// so the same call scores those mutants again once the cause is fixed.
fn broken_tree(counts: &Counts, jobs: &[ScoreJob]) -> Envelope {
    let mut first = String::new();
    for job in jobs {
        let Ok(text) = fs::read_to_string(&job.path) else {
            continue;
        };
        let Ok(value) = json::parse(&text) else {
            continue;
        };
        if value.get("outcome").and_then(Value::as_str) != Some("error") {
            continue;
        }
        if first.is_empty() {
            first = value
                .get("output")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
        let _ = fs::remove_file(&job.path);
    }
    let mut next = "The mutated tree did not build or the suite did not start, so no test judged these mutants. Run the suite command in the package to see the failure, fix it, then make the same call. The tree holds your tracked files and the untracked files git does not ignore: if the build needs an ignored file, list it in .probatio.json as \"copy\": [\"path\"].".to_string();
    if !first.is_empty() {
        next.push_str(&format!(" First error: {first}"));
    }
    Envelope::new(
        false,
        "mutate.run",
        format!(
            "{} of {} mutants errored before any test ran. This run is not a score.",
            counts.errors, counts.finished
        ),
        next,
    )
}

fn write_run_json(
    out: &Path,
    flags: &Flags,
    suite: &str,
    provenance: &Provenance,
    tool_ledger: &[LedgerEntry],
) -> Result<(), String> {
    let patches = flags.texts("patches");
    let mut entries = vec![
        (
            "package",
            Value::String(flags.get("package").unwrap_or("").into()),
        ),
        (
            "patches",
            Value::Array(patches.into_iter().map(Value::String).collect()),
        ),
        ("out", Value::String(out.display().to_string())),
        ("suiteCommand", Value::String(suite.into())),
        ("confirm", Value::Bool(flags.bool("confirm", true))),
        (
            "workers",
            Value::Int(flags.int("workers", 1).unwrap_or(1) as i64),
        ),
    ];
    if let Some(commit) = &provenance.git_commit {
        entries.push(("git_commit", Value::String(commit.clone())));
    }
    if let Some(tree) = &provenance.git_tree {
        entries.push(("git_tree", Value::String(tree.clone())));
    }
    entries.push(("timestamp", Value::Int(provenance.timestamp as i64)));
    entries.push(("tool_ledger", tool_ledger::to_json_array(tool_ledger)));
    let value = Value::object(entries);
    fs::write(out.join("run.json"), json::stringify(&value)).map_err(|error| error.to_string())
}

fn missing(command: &str, message: &str) -> Envelope {
    Envelope::new(
        false,
        command,
        message.to_string(),
        "Pass the missing flag and run the command again.",
    )
}

fn selection_cap(flags: &Flags) -> usize {
    let raw = flags
        .int("max-selected", decide::DEFAULT_MAX_SELECTED as u64)
        .unwrap_or(decide::DEFAULT_MAX_SELECTED as u64);
    if raw == 0 {
        decide::DEFAULT_MAX_SELECTED
    } else {
        raw as usize
    }
}

fn attach_suite(mut envelope: Envelope, suite: &str) -> Envelope {
    envelope.next = format!("{} The suite command was {}.", envelope.next, suite);
    envelope.with_extra("suiteCommand", Value::String(suite.to_string()))
}

fn command_asks_for_names(command: &str) -> bool {
    command.contains("{tests}") || command.contains("{tests,}")
}

fn names_for_mutant(
    package: &Path,
    mutant: &LoadedMutant,
    map: &decide::TestMap,
    shared: Option<&[String]>,
) -> Vec<String> {
    match hit_for_mutant(package, mutant, map) {
        decide::LineHit::Listed(names) => names,
        decide::LineHit::Dark => Vec::new(),
        decide::LineHit::Unmapped => shared.unwrap_or(&[]).to_vec(),
    }
}

fn hit_for_mutant(package: &Path, mutant: &LoadedMutant, map: &decide::TestMap) -> decide::LineHit {
    if !mutant.tests.is_empty() {
        return decide::LineHit::Listed(mutant.tests.clone());
    }
    if map.chooses {
        let text = fs::read_to_string(package.join(&mutant.file)).unwrap_or_default();
        return map.line_hit(&mutant.file, decide::line_at(&text, mutant.start));
    }
    decide::LineHit::Unmapped
}

/// Resume argv for the same out dir. The suite command is the template, not a rendered `{tests}` line.
/// `--confirm-count` is omitted so the next call chunks again.
fn resume_argv(
    flags: &Flags,
    suite: &str,
    timeout_ms: u64,
    auto_line_map: Option<&Path>,
) -> Vec<String> {
    let mut argv = vec![
        "mutate".into(),
        "run".into(),
        "--package".into(),
        flags.get("package").unwrap_or("").to_string(),
        "--patches".into(),
        flags.get("patches").unwrap_or("").to_string(),
        "--out".into(),
        flags.get("out").unwrap_or("").to_string(),
        "--suite-command".into(),
        suite.to_string(),
        "--timeout-ms".into(),
        timeout_ms.to_string(),
    ];
    if let Some(path) = flags.get("line-map") {
        argv.push("--line-map".into());
        argv.push(path.to_string());
    } else if let Some(path) = auto_line_map {
        argv.push("--line-map".into());
        argv.push(path.display().to_string());
    }
    if let Some(path) = flags.get("tests") {
        argv.push("--tests".into());
        argv.push(path.to_string());
    }
    if let Some(value) = flags.get("max-selected") {
        argv.push("--max-selected".into());
        argv.push(value.to_string());
    }
    forward_run_flags(&mut argv, flags);
    argv
}

pub(crate) fn forward_run_flags(argv: &mut Vec<String>, flags: &Flags) {
    for key in [
        "repo",
        "direction",
        "concurrency",
        "max-minutes",
        "max-mutants",
        "build",
        "tests-dir",
        "suite-timeout-ms",
        "test-timeout-ms",
        "agent",
        "history",
        "timeout-multiple",
        "timeout-floor-ms",
        "budget-ms",
        "commit",
        "workers",
        "worktree-root",
        "target-dir",
    ] {
        if let Some(value) = flags.get(key) {
            if value != "true" {
                argv.push(format!("--{key}"));
                argv.push(value.to_string());
            }
        }
    }
    for key in ["unset", "hide", "only-test"] {
        for value in flags.texts(key) {
            argv.push(format!("--{key}"));
            argv.push(value);
        }
    }
    if flags.bool("affected", false) {
        argv.push("--affected".into());
    }
    if flags.bool("low-priority", false) {
        argv.push("--low-priority".into());
    }
    if flags.bool("strict-skips", false) {
        argv.push("--strict-skips".into());
    }
    if !flags.bool("confirm", true) {
        argv.push("--no-confirm".into());
    }
}

/// `python3 -m unittest discover` (optional `-s dir`): the shipped reporter, which writes its own
/// line map after a green baseline.
pub fn is_unittest_suite(command: &str) -> bool {
    parse_python(command).is_some_and(|parsed| parsed.kind == PythonKind::Unittest)
}

pub fn suite_command(flags: &Flags, package: &Path) -> Result<String, String> {
    if let Some(command) = flags.get("suite-command") {
        if command.trim().is_empty() {
            return Err("missing --suite-command".into());
        }
        return Ok(command.to_string());
    }
    if let Some(command) = project_suite(package)? {
        return Ok(command);
    }
    discover(package)
}

/// A non-empty `suiteCommand` string wins over discovery.
/// `env`, `testLine`, and `passLine` are checked here. Invalid JSON is an error.
fn project_suite(package: &Path) -> Result<Option<String>, String> {
    let Some(value) = read_project(package)? else {
        return Ok(None);
    };
    match value.get("suiteCommand").and_then(Value::as_str) {
        Some(command) if !command.trim().is_empty() => Ok(Some(command.to_string())),
        _ => Ok(None),
    }
}

fn read_project(package: &Path) -> Result<Option<Value>, String> {
    let path = package.join(".probatio.json");
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let value = json::parse(&text).map_err(|_| ".probatio.json is not valid JSON".to_string())?;
    if let Some(env) = value.get("env") {
        let Value::Object(entries) = env else {
            return Err(".probatio.json env must be an object of strings".into());
        };
        for (key, item) in entries {
            if item.as_str().is_none() {
                return Err(format!(".probatio.json env.{key} must be a string"));
            }
        }
    }
    if let Some(copy) = value.get("copy") {
        let Value::Array(items) = copy else {
            return Err(".probatio.json copy must be an array of paths".into());
        };
        for item in items {
            let Some(path) = item.as_str().filter(|path| !path.trim().is_empty()) else {
                return Err(".probatio.json copy must be an array of non-empty paths".into());
            };
            if Path::new(path).is_absolute() || path.split(['/', '\\']).any(|part| part == "..") {
                return Err(format!(
                    ".probatio.json copy entry {path} must be a path inside the package"
                ));
            }
        }
    }
    for name in ["testLine", "passLine"] {
        if let Some(pattern) = value.get(name) {
            let Some(text) = pattern.as_str().filter(|text| !text.is_empty()) else {
                return Err(format!(".probatio.json {name} must be a non-empty string"));
            };
            if let Err(error) = crate::script_line::compile(text) {
                return Err(format!(
                    ".probatio.json {name} is not a regular expression ({error})"
                ));
            }
        }
    }
    Ok(Some(value))
}

/// `.probatio.json` `copy`: files or folders, from the package, copied into the mutant tree
/// though git ignores them.
fn project_copy(package: &Path) -> Vec<String> {
    let Ok(Some(value)) = read_project(package) else {
        return Vec::new();
    };
    match value.get("copy") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(|path| path.trim().replace('\\', "/"))
            .collect(),
        _ => Vec::new(),
    }
}

fn project_env(package: &Path) -> Vec<(String, String)> {
    let Ok(Some(value)) = read_project(package) else {
        return Vec::new();
    };
    let Some(Value::Object(entries)) = value.get("env") else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(key, item)| item.as_str().map(|text| (key.clone(), text.to_string())))
        .collect()
}

/// Name the suite command from marker files. This does not launch the tool.
pub fn discover(package: &Path) -> Result<String, String> {
    if package.join("go.mod").is_file() {
        Ok("go test ./...".into())
    } else if package.join("Cargo.toml").is_file() {
        Ok("cargo test".into())
    } else if package.join("pom.xml").is_file() {
        Ok("mvn -B test".into())
    } else if package.join("package.json").is_file() {
        node_suite(package)
    } else if package.join("pytest.ini").is_file() || uses_pytest(package) {
        Ok("python3 -m pytest".into())
    } else if package.join("pyproject.toml").is_file() {
        // A pyproject.toml alone does not name a runner: unittest-style tests run with unittest.
        Ok(if has_unittest(package) {
            "python3 -m unittest discover"
        } else {
            "python3 -m pytest"
        }
        .into())
    } else if package.join("Package.swift").is_file() {
        Ok("swift test".into())
    } else if root_file_ends_with(package, &[".sln", ".csproj", ".fsproj"]) {
        Ok("dotnet test".into())
    } else if package.join("Makefile").is_file()
        || package.join("makefile").is_file()
        || package.join("GNUmakefile").is_file()
    {
        Ok("make test".into())
    } else if package.join(".mocharc.json").is_file()
        || package.join(".mocharc.js").is_file()
        || package.join(".mocharc.cjs").is_file()
        || package.join(".mocharc.yml").is_file()
        || package.join(".mocharc.yaml").is_file()
    {
        Ok("mocha".into())
    } else if package.join("CMakeLists.txt").is_file() {
        Ok("ctest --output-on-failure".into())
    } else if has_unittest(package) {
        Ok("python3 -m unittest discover".into())
    } else if root_file_ends_with(package, &[".cob", ".cbl", ".cobol"]) {
        Ok("cobc -xj".into())
    } else if root_file_ends_with(
        package,
        &[".c", ".cc", ".cpp", ".h", ".hpp", ".s", ".S", ".asm"],
    ) {
        // C, C++, and assembly are all scored through the project's own `make test`.
        Ok("make test".into())
    } else {
        Err("This layout has no suite Probatio can see.".into())
    }
}

/// Regular files in the package root whose names end with one of `suffixes`.
/// `file_type` does not follow symlinks, and this does not walk child directories.
fn root_file_ends_with(package: &Path, suffixes: &[&str]) -> bool {
    let Ok(read) = fs::read_dir(package) else {
        return false;
    };
    read.flatten().any(|entry| {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            return false;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        suffixes.iter().any(|suffix| name.ends_with(suffix))
    })
}

/// Pytest is configured: `[tool.pytest...]` or a pytest dependency in pyproject.toml, `[tool:pytest]` in
/// setup.cfg, `[pytest]` in tox.ini, or a conftest.py in the root or `tests/`.
fn uses_pytest(package: &Path) -> bool {
    let has = |file: &str, needle: &str| {
        fs::read_to_string(package.join(file)).is_ok_and(|text| text.contains(needle))
    };
    has("pyproject.toml", "pytest")
        || has("setup.cfg", "[tool:pytest]")
        || has("tox.ini", "[pytest]")
        || package.join("conftest.py").is_file()
        || package.join("tests").join("conftest.py").is_file()
}

/// `test_*.py` in the package root, or in a direct child directory named `tests`.
fn has_unittest(package: &Path) -> bool {
    if dir_has_test_py(package) {
        return true;
    }
    let Ok(read) = fs::read_dir(package) else {
        return false;
    };
    for entry in read.flatten() {
        if entry.file_name().to_string_lossy() != "tests" {
            continue;
        }
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            return dir_has_test_py(&entry.path());
        }
    }
    false
}

fn dir_has_test_py(dir: &Path) -> bool {
    let Ok(read) = fs::read_dir(dir) else {
        return false;
    };
    read.flatten().any(|entry| {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            return false;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with("test_") && name.ends_with(".py")
    })
}

fn node_suite(package: &Path) -> Result<String, String> {
    let path = package.join("package.json");
    let text = fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let value = match json::parse(&text) {
        Ok(value) => value,
        Err(_) => return Err("package.json is not valid JSON".into()),
    };
    match value
        .get("scripts")
        .and_then(|scripts| scripts.get("test"))
        .and_then(Value::as_str)
    {
        Some(command) if !command.trim().is_empty() => Ok(command.to_string()),
        _ => Ok("node --test".into()),
    }
}

fn usable_line_map(path: &str) -> bool {
    fs::read_to_string(path)
        .ok()
        .is_some_and(|text| !text.trim().is_empty())
}

fn read_test_list(path: &Path) -> Option<Vec<String>> {
    let text = fs::read_to_string(path).ok()?;
    let names = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    Some(names)
}

#[allow(clippy::too_many_arguments)]
fn prepared_baseline(
    package: &Path,
    out: &Path,
    template: &str,
    rendered: &str,
    timeout: Duration,
    env: &[(String, String)],
    unset: &[String],
    strict_skips: bool,
    require_test_report: bool,
) -> BaselineRun {
    let path = out.join("baseline.json");
    if let Some(mut saved) = read_baseline(&path) {
        if saved.kind == Baseline::Green && saved.template.as_deref() == Some(template) {
            if strict_skips && saved.skipped > 0 {
                saved.kind = Baseline::UnexpectedSkips;
            }
            return saved;
        }
    }
    let pairs: Vec<(&str, &str)> = env
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let unset_ref: Vec<&str> = unset.iter().map(String::as_str).collect();
    let timed = process::run_shell_prepared(
        rendered,
        Some(package),
        Some(package),
        timeout,
        &pairs,
        &unset_ref,
    );
    let mut run = baseline_from(&timed, strict_skips, require_test_report);
    if timed.spawned && !timed.timed_out {
        if let Some(kind) = shell_baseline(&timed, package) {
            // Never allow TAP/script_line parsing to upgrade a failing/no-report/skipped
            // baseline (or non-zero exit) to GREEN.
            if !(kind == Baseline::Green
                && (run.kind != Baseline::Green || timed.status != Some(0)))
            {
                run.kind = kind;
            }
        }
        if store_python_stub(&timed.stderr) {
            run.kind = Baseline::MissingTool;
        }
    }
    run.template = Some(template.to_string());
    run
}

fn baseline_from(timed: &TimedRun, strict_skips: bool, require_test_report: bool) -> BaselineRun {
    let stats = decide::parse_baseline_stats(&timed.stdout, &timed.stderr);
    let evidence = stats.evidence_summary();
    let skipped = stats.skipped.unwrap_or(0);
    let skipped_tests = stats
        .skipped_tests
        .iter()
        .take(decide::MAX_SKIPPED_NAMES)
        .cloned()
        .collect();
    BaselineRun {
        kind: decide::judge_baseline_with_policy(
            timed.spawned,
            timed.timed_out,
            timed.status,
            &timed.stdout,
            &timed.stderr,
            strict_skips,
            require_test_report,
        ),
        // The suite's own time: a wait on another cargo's lock is not part of it.
        duration_ms: Some(duration_ms(timed.duration.saturating_sub(timed.lock_wait))),
        template: None,
        line_map: None,
        lock_note: lock_note(timed.lock_wait),
        tail: if stats.ran_no_tests && stats.runner == Some("tap") {
            "# tests 0".into()
        } else if stats.ran_no_tests || (strict_skips && skipped > 0) {
            evidence
                .clone()
                .unwrap_or_else(|| output_tail(&timed.stdout, &timed.stderr))
        } else {
            output_tail(&timed.stdout, &timed.stderr)
        },
        evidence,
        ledger: Vec::new(),
        skipped,
        skipped_tests,
        exit_code: timed.status,
    }
}

fn shell_baseline(timed: &TimedRun, package: &Path) -> Option<Baseline> {
    let config = script_config(package)?;
    match crate::script_line::report(&timed.stdout, &timed.stderr, timed.status, &config)? {
        crate::script_line::ScriptHit::Silent => Some(Baseline::NoReport),
        crate::script_line::ScriptHit::Named(failed) if failed.is_empty() => Some(Baseline::Green),
        crate::script_line::ScriptHit::Named(_) => Some(Baseline::Red),
    }
}

fn apply_shell_report(mut scored: Scored, timed: &TimedRun, package: &Path) -> Scored {
    let Some(config) = script_config(package) else {
        return scored;
    };
    match crate::script_line::report(&timed.stdout, &timed.stderr, timed.status, &config) {
        Some(crate::script_line::ScriptHit::Silent) => {
            Scored::new(Verdict::Error, scored.duration_ms, false)
        }
        Some(crate::script_line::ScriptHit::Named(failed)) if failed.is_empty() => {
            if timed.status == Some(0) {
                scored.kind = Verdict::Survived;
                scored.killed_by.clear();
            }
            scored
        }
        Some(crate::script_line::ScriptHit::Named(failed)) => {
            scored.kind = Verdict::Killed;
            scored.killed_by = failed;
            scored
        }
        None => scored,
    }
}

fn script_config(package: &Path) -> Option<crate::script_line::ScriptConfig> {
    let value = read_project(package).ok().flatten()?;
    let config = crate::script_line::config_of(&value);
    if config.test_line.is_none() && config.pass_line.is_none() {
        // TAP is still read when a shell suite prints it.
        return Some(config);
    }
    Some(config)
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn write_baseline(out: &Path, baseline: &BaselineRun) -> Result<(), String> {
    let judgement = match baseline.kind {
        Baseline::Green => "green",
        Baseline::Red => "red",
        Baseline::NoReport => "no-report",
        Baseline::UnexpectedSkips => "unexpected-skips",
        Baseline::TimedOut => "timed-out",
        Baseline::MissingTool => "missing-tool",
    };
    let duration = match baseline.duration_ms {
        Some(ms) => Value::Int(ms as i64),
        None => Value::Null,
    };
    let recorded = baseline.template.clone().unwrap_or_default();
    let mut entries = vec![
        ("judgement", Value::String(judgement.into())),
        ("durationMs", duration),
        ("command", Value::String(recorded)),
    ];
    if let Some(line_map) = &baseline.line_map {
        entries.push(("lineMap", Value::String(line_map.clone())));
    }
    if let Some(evidence) = &baseline.evidence {
        entries.push(("evidence", Value::String(evidence.clone())));
    }
    if !baseline.ledger.is_empty() {
        entries.push(("tool_ledger", tool_ledger::to_json_array(&baseline.ledger)));
    }
    if baseline.skipped > 0 {
        entries.push(("skipped", Value::Int(baseline.skipped as i64)));
        if !baseline.skipped_tests.is_empty() {
            entries.push((
                "skipped_tests",
                Value::Array(
                    baseline
                        .skipped_tests
                        .iter()
                        .take(decide::MAX_SKIPPED_NAMES)
                        .cloned()
                        .map(Value::String)
                        .collect(),
                ),
            ));
        }
    }
    let value = Value::object(entries);
    fs::write(out.join("baseline.json"), json::stringify(&value)).map_err(|error| error.to_string())
}

fn read_baseline(path: &Path) -> Option<BaselineRun> {
    let text = fs::read_to_string(path).ok()?;
    let value = json::parse(&text).ok()?;
    let judgement = value.get("judgement").and_then(Value::as_str)?;
    let kind = match judgement {
        "green" => Baseline::Green,
        "red" => Baseline::Red,
        "no-report" => Baseline::NoReport,
        "unexpected-skips" => Baseline::UnexpectedSkips,
        "timed-out" => Baseline::TimedOut,
        "missing-tool" => Baseline::MissingTool,
        _ => return None,
    };
    let duration_ms = value
        .get("durationMs")
        .and_then(Value::as_int)
        .map(|ms| ms as u64);
    let template = value
        .get("command")
        .and_then(Value::as_str)
        .map(str::to_string);
    let line_map = match value.get("lineMap") {
        Some(Value::String(text)) => Some(text.clone()),
        _ => None,
    };
    let evidence = value
        .get("evidence")
        .and_then(Value::as_str)
        .map(str::to_string);
    let ledger = value
        .get("tool_ledger")
        .map(tool_ledger::from_json_array)
        .unwrap_or_default();
    let skipped = value
        .get("skipped")
        .and_then(Value::as_int)
        .map(|n| n.max(0) as u64)
        .unwrap_or(0);
    let skipped_tests = match value.get("skipped_tests") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .take(decide::MAX_SKIPPED_NAMES)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    Some(BaselineRun {
        kind,
        duration_ms,
        template,
        line_map,
        tail: String::new(),
        lock_note: None,
        evidence,
        ledger,
        skipped,
        skipped_tests,
        exit_code: None,
    })
}

fn result_path(out: &Path, id: &str) -> PathBuf {
    out.join("results").join(format!("{id}.json"))
}

#[derive(Clone)]
struct ScoreJob {
    mutant: LoadedMutant,
    rendered: String,
    launch: Option<PythonLaunch>,
    path: PathBuf,
    selection: decide::Selection,
    confirm: bool,
    hide: Vec<String>,
    direction: crate::run_options::Direction,
    unset: Vec<String>,
    build: Option<String>,
    agent: String,
    commit: Option<String>,
    mutant_hash: String,
    project_env: Vec<(String, String)>,
    require_test_report: bool,
}

/// Where and how long each mutant runs: a git worktree of `repo`, or a copy of `package`.
struct Place<'a> {
    git: bool,
    repo: &'a Path,
    package: &'a Path,
    timeout: Duration,
    /// No mutant starts after this, once one has been scored (`--budget-ms`, `--max-minutes`).
    deadline: Option<Instant>,
    /// `--target-dir`: a cargo target folder of this checkout that each slot's build folder
    /// starts as a copy of.
    seed: Option<&'a Path>,
}

impl Place<'_> {
    fn past_deadline(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }
}

/// The first worker's tree: where it is, and how long its paths are.
pub(crate) struct TreeInfo {
    pub path: PathBuf,
    pub length: usize,
    pub longest: usize,
    /// How long the unmutated suite run in the tree took (it builds what the kept cache lacks).
    pub check_ms: Option<u64>,
    pub target: PathBuf,
    /// What starting the build folders from `--target-dir` did (every slot's, added).
    pub seeded: Option<crate::slots::Seeded>,
}

impl TreeInfo {
    fn of(slot: &crate::slots::Slot) -> TreeInfo {
        let length = crate::slots::path_chars(&slot.tree);
        let longest = if slot.longest.is_empty() {
            length
        } else {
            length + 1 + slot.longest.chars().count()
        };
        TreeInfo {
            path: slot.tree.clone(),
            length,
            longest,
            check_ms: None,
            target: slot.target.clone(),
            seeded: slot.seeded.clone(),
        }
    }

    /// `targetDir` for an answer, and its sentence, when the build folder was started from one.
    pub fn seed_parts(&self) -> Option<(Value, String)> {
        self.seeded
            .as_ref()
            .map(|seeded| (seeded.value(), seeded.sentence()))
    }

    pub fn value(&self) -> Value {
        let mut entries = vec![
            ("path", Value::String(self.path.display().to_string())),
            ("length", Value::Int(self.length as i64)),
            ("longest", Value::Int(self.longest as i64)),
        ];
        if let Some(ms) = self.check_ms {
            entries.push(("checkMs", Value::Int(ms as i64)));
        }
        Value::object(entries)
    }

    /// Windows: a build folder so deep that Cargo's own folders inside it may reach the limit.
    pub fn risk_note(&self) -> Option<String> {
        let target = crate::slots::path_chars(&self.target);
        if !cfg!(windows)
            || target + crate::slots::TARGET_HEADROOM < crate::slots::WINDOWS_PATH_LIMIT
        {
            return None;
        }
        Some(format!(
            "The mutant build folder {} is {target} characters long; Cargo's folders inside it may reach Windows' {} limit. If a build fails to link, set PROBATIO_CACHE_DIR to a shorter folder.",
            self.target.display(),
            crate::slots::WINDOWS_PATH_LIMIT
        ))
    }
}

/// The bytes of every file a mutant edits, read once, keyed by the mutant's `file`.
fn snapshot_files(package: &Path, mutants: &[LoadedMutant]) -> Vec<(String, Vec<u8>)> {
    let mut seen: Vec<(String, Vec<u8>)> = Vec::new();
    for mutant in mutants {
        if seen.iter().any(|(file, _)| *file == mutant.file) {
            continue;
        }
        if let Ok(path) = safe_join(package, &mutant.file) {
            if let Ok(bytes) = fs::read(path) {
                seen.push((mutant.file.clone(), bytes));
            }
        }
    }
    seen
}

/// Trees made before the baseline (`--worktree-root`, `--target-dir`), and whether the first one
/// already ran the suite unmutated (the baseline ran there).
struct Ready {
    slots: Vec<crate::slots::Slot>,
    first_checked: bool,
}

fn run_jobs(
    jobs: &[ScoreJob],
    workers: usize,
    place: &Place,
    verdicts: &mut Vec<Verdict>,
    max_selected: usize,
    snapshot: &HashMap<String, Vec<u8>>,
    ready: Option<Ready>,
) -> Result<Option<TreeInfo>, String> {
    if jobs.is_empty() {
        return Ok(None);
    }
    let count = workers.max(1).min(jobs.len());
    let source = if place.git { place.repo } else { place.package };
    let pinned = jobs.iter().any(|job| job.commit.is_some());
    let (mut slots, first_checked, made) = match ready {
        Some(ready) if !pinned => (ready.slots, ready.first_checked, true),
        _ => (
            crate::slots::acquire(source, place.git, count)?,
            false,
            false,
        ),
    };
    let mut tree = None;
    if !pinned {
        if !made {
            let extra: Vec<String> = project_copy(place.package)
                .iter()
                .map(|rel| tree_rel(rel, place))
                .collect();
            for slot in &mut slots {
                seed_slot(slot, place)?;
                slot.snapshot = snapshot.clone();
                slot.prepare(&extra)
                    .map_err(|error| format!("The mutant tree could not be made: {error}"))?;
                let root = slot_root(slot, place);
                link_node_modules(place.package, &root)?;
            }
        }
        let mut info = TreeInfo::of(&slots[0]);
        let mut seeded: Option<crate::slots::Seeded> = None;
        for slot in &slots {
            if let Some(each) = &slot.seeded {
                match &mut seeded {
                    Some(total) => total.add(each),
                    None => seeded = Some(each.clone()),
                }
            }
        }
        info.seeded = seeded;
        let check_started = Instant::now();
        // One unmutated run in each tree, at once: it builds what the kept target directory does not
        // have yet (a first run, or files a mutant edited last time), so no mutant's clock is spent
        // on that, and it shows the suite passes in the tree as it does in your package. A tree the
        // baseline already ran in needs no second run.
        let checks: Vec<Result<(), String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = slots
                .iter_mut()
                .enumerate()
                .filter(|(index, _)| !(first_checked && *index == 0))
                .map(|(_, slot)| scope.spawn(|| check_tree(&jobs[0], slot, place)))
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| Err("the tree check stopped".into()))
                })
                .collect()
        });
        if let Some(Err(message)) = checks.into_iter().find(Result::is_err) {
            return Err(message);
        }
        info.check_ms = Some(duration_ms(check_started.elapsed()));
        tree = Some(info);
    }
    let result = if count <= 1 {
        let slot = &mut slots[0];
        let mut outcome = Ok(());
        for (index, job) in jobs.iter().enumerate() {
            if index > 0 && place.past_deadline() {
                break;
            }
            let scored = match score_in_slot(job, slot, place) {
                Ok(scored) => scored,
                Err(error) => {
                    outcome = Err(error);
                    break;
                }
            };
            if let Err(error) = write_result(
                &job.path,
                &job.mutant,
                &scored,
                &job.selection,
                max_selected,
                Some(&ran_command(job, slot)),
            ) {
                outcome = Err(error);
                break;
            }
            verdicts.push(scored.kind);
        }
        outcome
    } else {
        let next = std::sync::Mutex::new(0usize);
        let found = std::sync::Mutex::new(Vec::new());
        let error = std::sync::Mutex::new(None);
        std::thread::scope(|scope| {
            for slot in slots.iter_mut() {
                let next = &next;
                let found = &found;
                let error = &error;
                scope.spawn(move || loop {
                    let index = {
                        let mut cursor = next.lock().unwrap_or_else(|poison| poison.into_inner());
                        if *cursor >= jobs.len()
                            || error
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner())
                                .is_some()
                        {
                            return;
                        }
                        if *cursor > 0 && place.past_deadline() {
                            return;
                        }
                        let index = *cursor;
                        *cursor += 1;
                        index
                    };
                    let job = &jobs[index];
                    let written = score_in_slot(job, slot, place).and_then(|scored| {
                        write_result(
                            &job.path,
                            &job.mutant,
                            &scored,
                            &job.selection,
                            max_selected,
                            Some(&ran_command(job, slot)),
                        )
                        .map(|_| scored.kind)
                    });
                    match written {
                        Ok(kind) => found
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .push(kind),
                        Err(message) => {
                            *error.lock().unwrap_or_else(|poison| poison.into_inner()) =
                                Some(message);
                            return;
                        }
                    }
                });
            }
        });
        verdicts.extend(
            found
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .iter()
                .copied(),
        );
        let failed = error
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        match failed {
            Some(message) => Err(message),
            None => Ok(()),
        }
    };
    if pinned {
        // A pinned commit's tree is checked out fresh for each mutant, so its build output is not
        // reusable by a run of the working tree: it goes with the run.
        for slot in &slots {
            let _ = crate::slots::remove_dir_robust(&pinned_target(slot));
        }
    }
    // Dropping the slots removes each tree and frees its lock. `b/` stays for the next run.
    drop(slots);
    result.map(|()| tree)
}

/// The suite once in a fresh tree, with no mutant, and a long clock: the first build into a cold
/// target directory can take far longer than the baseline did in your warm one. A tree where the
/// suite fails or does not build would score every mutant wrong, so that stops the run.
fn check_tree(job: &ScoreJob, slot: &mut crate::slots::Slot, place: &Place) -> Result<(), String> {
    check_tree_stats(job, slot, place).map(|_| ())
}

fn check_tree_stats(
    job: &ScoreJob,
    slot: &mut crate::slots::Slot,
    place: &Place,
) -> Result<Option<decide::BaselineStats>, String> {
    let mut job = job.clone();
    // An empty edit at the start of the file: the same text, in either direction.
    job.mutant.start = 0;
    job.mutant.end = 0;
    job.mutant.original = String::new();
    job.mutant.replacement = String::new();
    job.confirm = false;
    let clock = place
        .timeout
        .saturating_mul(10)
        .max(Duration::from_secs(1800));
    let check = Place {
        timeout: clock,
        ..*place
    };
    let scored = score_in_slot(&job, slot, &check)?;
    // A test that fails with no mutant would make every mutant read as killed. A tree that does not
    // build, or a selection that runs no test, errors every mutant too, and the most-errored
    // refusal after the mutants says so with the first error; this check does not stop for it.
    match scored.kind {
        Verdict::Killed => Err(format!(
            "The suite passes in your package but fails in the mutant tree, with no mutant applied, so no mutant can be scored.{} The tree holds your tracked files and the untracked files git does not ignore. If a test needs an ignored file or folder, list it in .probatio.json as \"copy\": [\"path\"] (from the package), then make the same call. If the same call passes, the test is flaky.",
            if scored.killed_by.is_empty() { String::new() } else { format!(" Failing: {}.", scored.killed_by.join(", ")) }
        )),
        Verdict::Error if scored.cause == "shell" => Err(format!(
            "The suite runner crashed with no mutant applied, so no mutant can be scored. {}",
            scored.output
        )),
        _ => Ok(scored.baseline_stats),
    }
}

/// A job that edits nothing: the suite as written, in a slot tree, with `file` (from the
/// package) rewritten unchanged so its crate is rebuilt the way a mutant's would be.
fn plain_job(package: &Path, suite: &str, file: &str) -> Result<ScoreJob, String> {
    let resolved_suite = resolve_python_in_shell(suite, package);
    let rendered = decide::render_suite(&resolved_suite, &[])
        .map(|(rendered, _)| decide::fill_place(&rendered, None))
        .map_err(|name| format!("The test name {name} cannot be placed in the suite command."))?;
    Ok(ScoreJob {
        mutant: LoadedMutant {
            id: "unmutated".into(),
            file: file.to_string(),
            start: 0,
            end: 0,
            original: String::new(),
            replacement: String::new(),
            tests: Vec::new(),
            line: None,
            op: String::new(),
        },
        rendered,
        launch: None,
        path: PathBuf::new(),
        selection: Selection {
            tests: Vec::new(),
            selected_count: 0,
            capped: false,
        },
        confirm: true,
        hide: Vec::new(),
        direction: crate::run_options::Direction::Forward,
        unset: Vec::new(),
        build: None,
        agent: String::new(),
        commit: None,
        mutant_hash: String::new(),
        project_env: project_env(package),
        require_test_report: false,
    })
}

/// The checkout a package's trees are made from, and whether it is a git checkout.
fn tree_source(package: &Path) -> (PathBuf, bool) {
    let repo = worktree::toplevel(package).unwrap_or_else(|| package.to_path_buf());
    let git = worktree::is_git_repo(&repo);
    (repo, git)
}

/// One slot with its tree made from your tree, `snapshot` files pinned, and node_modules linked.
fn ready_slot(
    place: &Place,
    snapshot: HashMap<String, Vec<u8>>,
) -> Result<Vec<crate::slots::Slot>, String> {
    let source = if place.git { place.repo } else { place.package };
    let mut slots = crate::slots::acquire(source, place.git, 1)?;
    let extra: Vec<String> = project_copy(place.package)
        .iter()
        .map(|rel| tree_rel(rel, place))
        .collect();
    let slot = &mut slots[0];
    seed_slot(slot, place)?;
    slot.snapshot = snapshot;
    slot.prepare(&extra)
        .map_err(|error| format!("The mutant tree could not be made: {error}"))?;
    link_node_modules(place.package, &slot_root(slot, place))?;
    Ok(slots)
}

/// Start a slot's build folder from `--target-dir`, when the call named one.
fn seed_slot(slot: &mut crate::slots::Slot, place: &Place) -> Result<(), String> {
    let Some(from) = place.seed else {
        return Ok(());
    };
    let checkout = if place.git { place.repo } else { place.package };
    let seeded = slot.seed(from, checkout)?;
    slot.seeded = Some(seeded);
    Ok(())
}

/// `count` slots with their trees made (and their build folders started from `--target-dir`),
/// before the baseline, so the baseline can run in the first tree.
fn prepared_slots(
    place: &Place,
    count: usize,
    snapshot: &HashMap<String, Vec<u8>>,
) -> Result<Vec<crate::slots::Slot>, String> {
    let source = if place.git { place.repo } else { place.package };
    let mut slots = crate::slots::acquire(source, place.git, count.max(1))?;
    let extra: Vec<String> = project_copy(place.package)
        .iter()
        .map(|rel| tree_rel(rel, place))
        .collect();
    for slot in &mut slots {
        seed_slot(slot, place)?;
        slot.snapshot = snapshot.clone();
        slot.prepare(&extra)
            .map_err(|error| format!("The mutant tree could not be made: {error}"))?;
        link_node_modules(place.package, &slot_root(slot, place))?;
    }
    Ok(slots)
}

/// What `mutate diff --estimate` measured in a mutant tree.
pub(crate) struct TreeTiming {
    /// The first unmutated run: it builds what the kept build folder lacks.
    pub setup_ms: u64,
    /// The second, after `file` was rewritten: the rebuild and suite run one mutant costs.
    pub per_mutant_ms: u64,
    /// The build folder was empty before the first run.
    pub cold: bool,
    pub tree: TreeInfo,
}

/// Time the suite twice in a mutant tree with no mutant. Nothing is scored and nothing is
/// written to the package; the kept build folder is warmer after it.
pub(crate) fn time_tree(
    package: &Path,
    suite: &str,
    timeout: Duration,
    file: &str,
    seed: Option<&Path>,
) -> Result<TreeTiming, String> {
    let mut job = plain_job(package, suite, file)?;
    let (repo, git) = tree_source(package);
    let place = Place {
        git,
        repo: &repo,
        package,
        timeout,
        deadline: None,
        seed,
    };
    let snapshot = snapshot_files(package, std::slice::from_ref(&job.mutant))
        .into_iter()
        .map(|(file, bytes)| (tree_rel(&file, &place), bytes))
        .collect();
    let mut slots = ready_slot(&place, snapshot)?;
    let slot = &mut slots[0];
    if let Some(parsed) = parse_python(suite) {
        let reporter = ensure_reporter(&slot.dir, parsed.kind)?;
        let files = if parsed.kind == PythonKind::Unittest {
            unittest_files(package, parsed.start_dir.as_deref())
        } else {
            Vec::new()
        };
        let program = interpreter_for(&parsed.program, package);
        job.launch = Some(PythonLaunch {
            reporter,
            program,
            names: Vec::new(),
            files,
            extra: parsed.extra,
            kind: parsed.kind,
        });
    }
    let cold = fs::read_dir(&slot.target)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(true);
    let tree = TreeInfo::of(slot);
    let first = Instant::now();
    check_tree(&job, slot, &place)?;
    let setup_ms = duration_ms(first.elapsed());
    let second = Instant::now();
    check_tree(&job, slot, &place)?;
    let per_mutant_ms = duration_ms(second.elapsed());
    drop(slots);
    Ok(TreeTiming {
        setup_ms,
        per_mutant_ms,
        cold,
        tree,
    })
}

/// `mutate patch`: one change given as a unified diff, scored like a mutant.
pub(crate) struct PatchCall<'a> {
    pub package: &'a Path,
    /// The suite command with the test names already in it.
    pub suite: String,
    pub timeout: Duration,
    /// The diff file, outside the tree.
    pub patch: &'a Path,
    pub reverse: bool,
    pub confirm: bool,
    /// `--target-dir`: the build folder starts as a copy of it.
    pub seed: Option<&'a Path>,
    /// `--strict-skips`: fail the baseline if any test is skipped or ignored.
    pub strict_skips: bool,
}

pub(crate) struct PatchScore {
    pub verdict: Verdict,
    pub killed_by: Vec<String>,
    pub duration_ms: u64,
    /// The last lines of a run that errored or did not build.
    pub output: String,
    /// Files the patch changed, from the top of the tree.
    pub files: Vec<String>,
    pub tree: TreeInfo,
    pub skipped: u64,
    pub skipped_tests: Vec<String>,
}

/// Make a tree, run the suite once with no change (it must pass), apply the diff there with
/// `git apply`, run the suite again, and restore the tree. Your tree is never written.
pub(crate) fn score_patch(call: &PatchCall) -> Result<PatchScore, String> {
    let (repo, git) = tree_source(call.package);
    let place = Place {
        git,
        repo: &repo,
        package: call.package,
        timeout: call.timeout,
        deadline: None,
        seed: call.seed,
    };
    let package_rel = tree_rel("", &place).trim_end_matches('/').to_string();
    // The diff's paths are from the top of the checkout (`git diff`), or from the package
    // (`git diff --relative` there): whichever applies.
    let mut prefixes = vec![String::new()];
    if !package_rel.is_empty() {
        prefixes.push(package_rel.clone());
    }
    let source = if git {
        repo.clone()
    } else {
        call.package.to_path_buf()
    };
    let mut chosen = None;
    let mut errors: Vec<String> = Vec::new();
    'search: for prefix in &prefixes {
        for loose in [false, true] {
            match patch_files(&source, call.patch, call.reverse, prefix, loose) {
                Ok(files) if !files.is_empty() => {
                    chosen = Some((prefix.clone(), loose, files));
                    break 'search;
                }
                Ok(_) => errors.push("the diff changes no file".into()),
                Err(error) => errors.push(error),
            }
        }
    }
    let Some((prefix, loose, files)) = chosen else {
        errors.dedup();
        return Err(format!("The diff does not apply to your tree ({}). Nothing was run. Make it with git diff against the files as they are now, from the top of the checkout or from the package.", errors.join("; ")));
    };
    let inside: Vec<String> = files
        .iter()
        .filter_map(|file| {
            if package_rel.is_empty() {
                Some(file.clone())
            } else {
                file.strip_prefix(&format!("{package_rel}/"))
                    .map(str::to_string)
            }
        })
        .filter(|file| call.package.join(file).is_file())
        .collect();
    let Some(first) = inside.first() else {
        return Err("The diff changes no existing file inside the package. Pass the package whose tests should notice it (a workspace root holds its members).".into());
    };
    let mut job = plain_job(call.package, &call.suite, first)?;
    job.confirm = call.confirm;
    let snapshot: HashMap<String, Vec<u8>> = files
        .iter()
        .filter_map(|rel| {
            fs::read(source.join(rel))
                .ok()
                .map(|bytes| (rel.clone(), bytes))
        })
        .collect();
    let mut slots = ready_slot(&place, snapshot)?;
    let slot = &mut slots[0];
    let tree = TreeInfo::of(slot);
    let base_stats = check_tree_stats(&job, slot, &place).map_err(|message| {
        message.replace(
            "no mutant applied, so no mutant can be scored",
            "the diff not applied yet, so the diff cannot be scored",
        )
    })?;
    let (skipped, skipped_tests) = match base_stats {
        Some(stats) => {
            let count = stats.skipped.unwrap_or(0);
            if call.strict_skips && count > 0 {
                return Err("The baseline suite skipped or ignored tests (--strict-skips). Nothing was scored. Remove --strict-skips (strict_skips) to score with skips reported, or unskip the tests.".into());
            }
            if stats.ran_no_tests {
                return Err("The suite ran 0 tests with the diff not applied yet, so the diff cannot be scored. Check --tests names or unskip tests, then make the same call.".into());
            }
            (count, stats.skipped_tests)
        }
        None => (0, Vec::new()),
    };
    for rel in &files {
        slot.mark_dirty(rel);
    }
    let mut apply = vec!["apply".to_string(), "--whitespace=nowarn".into()];
    apply.extend(patch_options(call.reverse, &prefix, loose));
    apply.push(call.patch.display().to_string());
    let words: Vec<&str> = apply.iter().map(String::as_str).collect();
    let applied = git_util::git_cmd(&slot.tree)
        .args(&words)
        .output()
        .map_err(|error| format!("git did not start: {error}"))?;
    if !applied.status.success() {
        let text = String::from_utf8_lossy(&applied.stderr)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        let _ = slot.refresh();
        return Err(format!(
            "git apply failed in the mutant tree: {text}. Nothing was scored."
        ));
    }
    let scored = score_in_slot(&job, slot, &place)?;
    let mut verdict = scored.kind;
    let mut output = scored.output;
    if verdict == Verdict::Survived
        && scored
            .baseline_stats
            .as_ref()
            .is_some_and(|stats| stats.ran_no_tests)
    {
        verdict = Verdict::Error;
        output = "The suite ran 0 tests with the diff applied.".into();
    }
    if verdict == Verdict::Error
        && scored.cause == "build"
        && files.iter().any(|file| names_the_file_text(&output, file))
    {
        verdict = Verdict::Unviable;
    }
    drop(slots);
    Ok(PatchScore {
        verdict,
        killed_by: scored.killed_by,
        duration_ms: scored.duration_ms,
        output,
        files,
        tree,
        skipped,
        skipped_tests,
    })
}

/// One seeded fault of `mutate patch --faults`, already checked against your tree: `file` from
/// the package, the byte span of the line (its line end left out), and the suite with the
/// fault's test names in it.
pub(crate) struct FaultSpec {
    /// `fault-<n>`, n its place in the caller's list.
    pub id: String,
    pub file: String,
    pub start: usize,
    pub end: usize,
    pub original: String,
    pub replacement: String,
    pub suite: String,
}

/// A list of seeded faults: one baseline, then each fault alone in the same tree.
pub(crate) struct FaultCall<'a> {
    pub package: &'a Path,
    /// The suite with every fault's test names in it: the baseline, which must pass.
    pub baseline: String,
    pub timeout: Duration,
    pub confirm: bool,
    pub faults: &'a [FaultSpec],
    /// `--target-dir`: the build folder starts as a copy of it.
    pub seed: Option<&'a Path>,
    /// `--max-minutes`: no run (the baseline included) goes past this; a fault whose turn comes
    /// after it is not run.
    pub deadline: Option<Instant>,
    /// `--strict-skips`: fail the baseline if any test is skipped or ignored.
    pub strict_skips: bool,
}

/// How a list of faults ended: the tree, the baseline's time, and whether the overall limit
/// stopped it before every fault was scored.
pub(crate) struct FaultsDone {
    pub tree: TreeInfo,
    pub baseline_ms: u64,
    pub cut: bool,
    pub skipped: u64,
    pub skipped_tests: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct FaultScore {
    pub verdict: Verdict,
    pub killed_by: Vec<String>,
    pub duration_ms: u64,
    pub output: String,
}

/// Make a tree, run the baseline suite there with no fault (it must pass), then each fault
/// alone, restoring the tree after each. `scored` is told each result as it lands. Your tree is
/// never written: a fault exists only in the tree, which the next call makes afresh, so a run
/// stopped half-way leaves nothing applied anywhere you work. With a deadline no run goes past
/// it: a clock is cut to the time left, and a fault cut by it is not scored.
pub(crate) fn score_faults(
    call: &FaultCall,
    baseline_done: &mut dyn FnMut(u64),
    scored: &mut dyn FnMut(usize, &FaultScore),
) -> Result<FaultsDone, String> {
    let Some(first) = call.faults.first() else {
        return Err("No fault to seed.".into());
    };
    let (repo, git) = tree_source(call.package);
    let place = Place {
        git,
        repo: &repo,
        package: call.package,
        timeout: call.timeout,
        deadline: None,
        seed: call.seed,
    };
    let left = || {
        call.deadline
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    };
    let mut snapshot: HashMap<String, Vec<u8>> = HashMap::new();
    for fault in call.faults {
        if let Ok(bytes) = fs::read(call.package.join(&fault.file)) {
            snapshot.insert(tree_rel(&fault.file, &place), bytes);
        }
    }
    let mut slots = ready_slot(&place, snapshot)?;
    let slot = &mut slots[0];
    let tree = TreeInfo::of(slot);
    let job = plain_job(call.package, &call.baseline, &first.file)?;
    let clock = place
        .timeout
        .saturating_mul(10)
        .max(Duration::from_secs(1800));
    let (clock, baseline_cut) = match left() {
        Some(left) if left.is_zero() => {
            return Err(
                "The tests with no fault seeded did not finish within the overall limit (maxMinutes; 0 s were left). Nothing was scored. Raise maxMinutes, or name fewer tests."
                    .into(),
            );
        }
        Some(left) if left < clock => (left, true),
        _ => (clock, false),
    };
    let check = Place {
        timeout: clock.max(Duration::from_millis(1)),
        ..place
    };
    let started = Instant::now();
    let base = score_in_slot(
        &ScoreJob {
            confirm: false,
            ..job
        },
        slot,
        &check,
    )?;
    let baseline_ms = duration_ms(started.elapsed());
    match base.kind {
        Verdict::Survived => {}
        Verdict::Killed => {
            return Err(format!(
                "The tests fail with no fault seeded, so no fault can be scored.{} Fix them or name tests that pass, then make the same call.",
                if base.killed_by.is_empty() { String::new() } else { format!(" Failing: {}.", base.killed_by.join(", ")) }
            ))
        }
        Verdict::Timeout if baseline_cut => {
            return Err(format!(
                "The tests with no fault seeded did not finish within the overall limit (maxMinutes; {} s were left). Nothing was scored. Raise maxMinutes, or name fewer tests.",
                clock.as_secs()
            ))
        }
        Verdict::Timeout => {
            return Err(format!(
                "The tests did not finish within {} s with no fault seeded. Nothing was scored. Raise timeoutMs, or name fewer tests.",
                clock.as_secs()
            ))
        }
        other => {
            return Err(format!(
                "The tests did not run cleanly with no fault seeded ({}). Nothing was scored. Last output: {}",
                other.as_str(),
                base.output
            ))
        }
    }
    let (skipped, skipped_tests) = match base.baseline_stats {
        Some(stats) => {
            let count = stats.skipped.unwrap_or(0);
            if call.strict_skips && count > 0 {
                return Err("The tests skipped or ignored tests with no fault seeded (--strict-skips). Nothing was scored. Remove --strict-skips (strict_skips) to score with skips reported, or unskip the tests.".into());
            }
            if stats.ran_no_tests {
                return Err("The tests ran 0 tests with no fault seeded. Nothing was scored. Check --tests names or unskip tests, then make the same call.".into());
            }
            (count, stats.skipped_tests)
        }
        None => (0, Vec::new()),
    };
    baseline_done(baseline_ms);
    let mut cut = false;
    for (index, fault) in call.faults.iter().enumerate() {
        let (timeout, capped) = match left() {
            Some(left) if left.is_zero() => {
                cut = true;
                break;
            }
            Some(left) if left < place.timeout => (left, true),
            _ => (place.timeout, false),
        };
        let mut job = plain_job(call.package, &fault.suite, &fault.file)?;
        job.confirm = call.confirm;
        job.mutant.id = fault.id.clone();
        job.mutant.start = fault.start;
        job.mutant.end = fault.end;
        job.mutant.original = fault.original.clone();
        job.mutant.replacement = fault.replacement.clone();
        let result = score_in_slot(&job, slot, &Place { timeout, ..place })?;
        let mut verdict = result.kind;
        let mut output = result.output;
        if capped && verdict == Verdict::Timeout {
            // The overall limit ended it, not its own clock: not a score.
            cut = true;
            break;
        }
        if verdict == Verdict::Survived
            && result
                .baseline_stats
                .as_ref()
                .is_some_and(|stats| stats.ran_no_tests)
        {
            verdict = Verdict::Error;
            output = "The tests for this fault ran 0 tests (nothing executed to judge it). Check its tests filter.".into();
        }
        if verdict == Verdict::Error
            && result.cause == "build"
            && names_the_file_text(&output, &fault.file)
        {
            verdict = Verdict::Unviable;
        }
        scored(
            index,
            &FaultScore {
                verdict,
                killed_by: result.killed_by,
                duration_ms: result.duration_ms,
                output,
            },
        );
    }
    drop(slots);
    Ok(FaultsDone {
        tree,
        baseline_ms,
        cut,
        skipped,
        skipped_tests,
    })
}

fn patch_options(reverse: bool, prefix: &str, loose: bool) -> Vec<String> {
    let mut options = Vec::new();
    if reverse {
        options.push("-R".to_string());
    }
    if !prefix.is_empty() {
        options.push(format!("--directory={prefix}"));
    }
    // Second try: a diff written by hand may have no context lines, or other line ends.
    if loose {
        options.push("--ignore-whitespace".into());
        options.push("--unidiff-zero".into());
    }
    options
}

/// The files the diff changes, from the top of `source`, when it applies there cleanly.
fn patch_files(
    source: &Path,
    patch: &Path,
    reverse: bool,
    prefix: &str,
    loose: bool,
) -> Result<Vec<String>, String> {
    let mut args = vec!["apply".to_string(), "--check".into(), "--numstat".into()];
    args.extend(patch_options(reverse, prefix, loose));
    args.push(patch.display().to_string());
    let output = git_util::git_cmd(source)
        .args(&args)
        .output()
        .map_err(|error| format!("git did not start: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split('\t').nth(2))
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
        .collect())
}

fn names_the_file_text(output: &str, file: &str) -> bool {
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    !name.is_empty() && output.contains(name)
}

/// Where the suite runs inside a slot: the package's folder inside the tree.
fn slot_root(slot: &crate::slots::Slot, place: &Place) -> PathBuf {
    if place.git {
        suite_root(&slot.tree, place.repo, place.package)
    } else {
        slot.tree.clone()
    }
}

/// The command a mutant ran, as its result records it: `--target-dir` pointed at the slot.
fn ran_command(job: &ScoreJob, slot: &crate::slots::Slot) -> String {
    with_target_dir(&job.rendered, &slot_target(job, slot))
}

fn slot_target(job: &ScoreJob, slot: &crate::slots::Slot) -> PathBuf {
    if job.commit.is_some() {
        pinned_target(slot)
    } else {
        slot.target.clone()
    }
}

fn pinned_target(slot: &crate::slots::Slot) -> PathBuf {
    slot.dir.join("p")
}

/// The mutated file's path from the top of the slot tree.
fn tree_rel(file: &str, place: &Place) -> String {
    let file = file.replace('\\', "/");
    if !place.git {
        return file;
    }
    let repo = place
        .repo
        .canonicalize()
        .unwrap_or_else(|_| place.repo.to_path_buf());
    let package = place
        .package
        .canonicalize()
        .unwrap_or_else(|_| place.package.to_path_buf());
    match package.strip_prefix(&repo) {
        Ok(rel) if !rel.as_os_str().is_empty() => {
            format!("{}/{file}", rel.display().to_string().replace('\\', "/"))
        }
        _ => file,
    }
}

/// Score one mutant in a slot. Every mutant build gets the slot's own Cargo target directory: it
/// is set for every suite, including a script that calls cargo, and it replaces any
/// `CARGO_TARGET_DIR` from the environment or `.probatio.json`, and the value of a
/// `--target-dir` in the suite command. A mutant built into your target directory would leave
/// mutated artifacts there, which cargo could later reuse for your own tree.
fn score_in_slot(
    job: &ScoreJob,
    slot: &mut crate::slots::Slot,
    place: &Place,
) -> Result<Scored, String> {
    let target = slot_target(job, slot);
    let mut job = job.clone();
    job.project_env.retain(|(key, _)| key != "CARGO_TARGET_DIR");
    job.unset.retain(|key| key != "CARGO_TARGET_DIR");
    job.project_env
        .push(("CARGO_TARGET_DIR".into(), target.display().to_string()));
    job.rendered = with_target_dir(&job.rendered, &target);
    if let Some(commit) = job.commit.as_deref() {
        // A named commit: a fresh checkout for each mutant, nothing copied over it.
        if let Err(message) = slot.checkout(commit) {
            return Ok(error_scored(message));
        }
        let root = slot_root(slot, place);
        if let Err(message) = link_node_modules(place.package, &root) {
            return Ok(error_scored(message));
        }
        return Ok(apply_and_run(&job, &root, place.package, place.timeout));
    }
    slot.mark_dirty(&tree_rel(&job.mutant.file, place));
    let root = slot_root(slot, place);
    let scored = apply_and_run(&job, &root, place.package, place.timeout);
    slot.refresh().map_err(|error| {
        format!(
            "The mutant tree could not be restored after {}: {error}",
            job.mutant.id
        )
    })?;
    Ok(scored)
}

/// Replace the value of every `--target-dir` (`--target-dir X` or `--target-dir=X`) with `dir`.
fn with_target_dir(command: &str, dir: &Path) -> String {
    const FLAG: &str = "--target-dir";
    let mut out = String::new();
    let mut rest = command;
    while let Some(at) = rest.find(FLAG) {
        let before_ok = at == 0 || rest[..at].ends_with(|ch: char| ch.is_whitespace());
        let after = &rest[at + FLAG.len()..];
        let joined = after.starts_with('=');
        let spaced = after.starts_with([' ', '\t']);
        if !before_ok || !(joined || spaced) {
            out.push_str(&rest[..at + FLAG.len()]);
            rest = after;
            continue;
        }
        out.push_str(&rest[..at + FLAG.len()]);
        let value_start = if joined {
            1
        } else {
            after.len() - after.trim_start().len()
        };
        out.push_str(&after[..value_start]);
        let value = &after[value_start..];
        let length = shell_word_len(value);
        out.push_str(&shell_quote(dir));
        rest = &value[length..];
    }
    out.push_str(rest);
    out
}

/// Bytes in the shell word at the start of `text`: quotes and backslash escapes included.
fn shell_word_len(text: &str) -> usize {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (at, ch) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some(open) if ch == open => quote = None,
            Some(_) => {}
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if ch == '\\' => escaped = true,
            None if ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | ')') => return at,
            None => {}
        }
    }
    text.len()
}

fn suite_root(dest: &Path, repo: &Path, package: &Path) -> PathBuf {
    let repo_c = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    let package_c = package
        .canonicalize()
        .unwrap_or_else(|_| package.to_path_buf());
    match package_c.strip_prefix(&repo_c) {
        Ok(rel) if !rel.as_os_str().is_empty() => dest.join(rel),
        _ => dest.to_path_buf(),
    }
}

fn apply_and_run(job: &ScoreJob, root: &Path, package: &Path, timeout: Duration) -> Scored {
    for rel in &job.hide {
        if rel.is_empty() || rel.split(['/', '\\']).any(|part| part == "..") {
            continue;
        }
        let target = root.join(rel);
        if target.is_file() {
            let _ = fs::remove_file(&target);
        }
    }
    let file = match safe_join(root, &job.mutant.file) {
        Ok(path) => path,
        Err(message) => return error_scored(message),
    };
    if let Err(message) = crate::safe_io::verify_contained_regular_write(root, &file) {
        return error_scored(message);
    }
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) => return error_scored(error.to_string()),
    };
    let (updated, chosen) = match crate::run_options::apply_span(
        &text,
        job.mutant.start,
        job.mutant.end,
        &job.mutant.original,
        &job.mutant.replacement,
        job.direction,
    ) {
        Ok(applied) => applied,
        Err(message) => return error_scored(message),
    };
    if let Err(message) = crate::safe_io::verify_contained_regular_write(root, &file) {
        return error_scored(message);
    }
    if let Err(error) = fs::write(&file, updated) {
        return error_scored(error.to_string());
    }
    if let Some(message) = run_build(
        job.build.as_deref(),
        root,
        package,
        &job.project_env,
        &job.unset,
        timeout,
        false,
    ) {
        let mut scored = if message.contains("timed out") {
            Scored::new(Verdict::Timeout, timeout.as_millis() as u64, true)
        } else {
            let mut scored = Scored::new(Verdict::Unviable, 0, false);
            scored.cause = "build".into();
            scored
        };
        scored.direction = chosen.into();
        scored.mutant_hash = job.mutant_hash.clone();
        scored.agent = job.agent.clone();
        return scored;
    }
    let suite = &job.rendered;
    let (timed, py_report) = if let Some(launch) = &job.launch {
        let (t, rep) = launch_python(
            root,
            package,
            launch,
            None,
            None,
            &SuiteEnv {
                timeout,
                env: &job.project_env,
                unset: &job.unset,
            },
        );
        (t, Some(rep))
    } else {
        let pairs: Vec<(&str, &str)> = job
            .project_env
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let unset: Vec<&str> = job.unset.iter().map(String::as_str).collect();
        (
            process::run_shell_prepared(suite, Some(root), Some(package), timeout, &pairs, &unset),
            None,
        )
    };
    let mut scored = score_timed_with_report(
        &timed,
        job.launch.is_some() || suite.contains("--test-reporter="),
        py_report.as_deref(),
    );
    if job.launch.is_none() && !suite.contains("--test-reporter=") {
        scored = apply_shell_report(scored, &timed, package);
        name_cargo_kills(&mut scored, suite, &timed);
        if scored.kind == Verdict::Unviable && !names_the_file(&timed, &job.mutant.file) {
            // A compiler rejecting the mutant names the mutated file. An error that does not
            // (cargo's "failed to find a workspace root") is the tree, and it is not a score.
            scored.kind = Verdict::Error;
            scored.cause = "build".into();
        }
    }
    if scored.kind == Verdict::Survived && !timed.timed_out && timed.status == Some(0) {
        let stats = decide::parse_baseline_stats(&timed.stdout, &timed.stderr);
        if stats.runner.is_some() {
            if job.mutant.id != "unmutated" && stats.ran_no_tests {
                scored.kind = Verdict::Error;
                scored.output = match stats.evidence_summary() {
                    Some(ev) => format!("The suite ran 0 tests for this mutant ({ev})."),
                    None => "The suite ran 0 tests for this mutant.".into(),
                };
            } else if stats.failed.unwrap_or(0) > 0 {
                scored.kind = Verdict::Error;
                scored.output = stats
                    .evidence_summary()
                    .unwrap_or_else(|| "The suite exited 0 but reported failed tests.".into());
            }
            scored.baseline_stats = Some(stats);
        } else if job.mutant.id != "unmutated"
            && job.require_test_report
            && job.launch.is_none()
            && !suite.contains("--test-reporter=")
        {
            scored.kind = Verdict::Error;
            scored.output =
                "The suite exited 0 without a recognized test report (--require-test-report)."
                    .into();
        }
    }
    if matches!(scored.kind, Verdict::Error | Verdict::Unviable) && scored.output.is_empty() {
        scored.output = output_tail(&timed.stdout, &timed.stderr);
    }
    scored.direction = chosen.into();
    scored.mutant_hash = job.mutant_hash.clone();
    scored.agent = job.agent.clone();
    if job.confirm && scored.kind == Verdict::Killed {
        scored = confirm_kill(job, root, package, timeout, scored);
        scored.direction = chosen.into();
        scored.mutant_hash = job.mutant_hash.clone();
        scored.agent = job.agent.clone();
    }
    scored.killed_by = relative_names(&scored.killed_by, root);
    scored
}

/// The node reporter names a test by its absolute file, which is inside this mutant's worktree
/// or temp copy. That path changes per run and per worker, so the name is kept relative to it.
fn relative_names(names: &[String], root: &Path) -> Vec<String> {
    let mut prefixes = vec![root.display().to_string().replace('\\', "/")];
    if let Ok(real) = root.canonicalize() {
        let real = real.display().to_string().replace('\\', "/");
        prefixes.push(real.strip_prefix("//?/").unwrap_or(&real).to_string());
    }
    names
        .iter()
        .map(|name| {
            let forward = name.replace('\\', "/");
            let bare = forward
                .strip_prefix("file:///")
                .or_else(|| forward.strip_prefix("file://"))
                .unwrap_or(&forward);
            for prefix in &prefixes {
                let prefix = prefix.trim_start_matches('/').trim_end_matches('/');
                let body = bare.trim_start_matches('/');
                // Windows paths compare without case: node may print `c:` where Rust has `C:`.
                let same = body.len() > prefix.len()
                    && body.is_char_boundary(prefix.len())
                    && if cfg!(windows) {
                        body[..prefix.len()].eq_ignore_ascii_case(prefix)
                    } else {
                        &body[..prefix.len()] == prefix
                    };
                if same {
                    if let Some(rest) = body[prefix.len()..].strip_prefix('/') {
                        return rest.to_string();
                    }
                }
            }
            name.clone()
        })
        .collect()
}

fn confirm_kill(
    job: &ScoreJob,
    root: &Path,
    package: &Path,
    timeout: Duration,
    scored: Scored,
) -> Scored {
    if job.launch.is_some() && !scored.killed_by.is_empty() {
        return confirm_python_kill(job, root, package, timeout, scored);
    }
    let targets = if scored.killed_by.is_empty() {
        vec![String::new()]
    } else {
        scored.killed_by.clone()
    };
    let mut kept = Vec::new();
    for name in &targets {
        let mut hits = 0;
        for _ in 0..2 {
            let again = rerun_one(job, root, package, timeout, name);
            let matched = if name.is_empty() {
                again.kind == Verdict::Killed
            } else {
                again
                    .killed_by
                    .iter()
                    .any(|item| item == name || item.ends_with(&format!("::{name}")))
            };
            // A rerun that passes is the flake. A rerun that errors is not evidence the kill was a flake.
            if matched || again.kind != Verdict::Survived {
                hits += 1;
            }
        }
        if hits == 2 {
            if !name.is_empty() {
                kept.push(name.clone());
            } else {
                kept.push(String::new());
            }
        }
    }
    let mut scored = scored;
    if kept.iter().any(|name| !name.is_empty()) || (scored.killed_by.is_empty() && kept.len() == 1)
    {
        scored.killed_by = kept.into_iter().filter(|name| !name.is_empty()).collect();
        scored.kind = Verdict::Killed;
    } else {
        scored.kind = Verdict::Flaky;
        scored.killed_by.clear();
    }
    scored
}

/// The Python reporter takes every killing name in one launch, so the two confirming reruns are
/// two processes, not two per name (a line 198 tests ran cost 396 launches). A name is kept when
/// it failed in both reruns; a rerun that errored, timed out, or did not load counts for every name,
/// as it does one name at a time.
fn confirm_python_kill(
    job: &ScoreJob,
    root: &Path,
    package: &Path,
    timeout: Duration,
    scored: Scored,
) -> Scored {
    let Some(launch) = &job.launch else {
        return scored;
    };
    let suite = SuiteEnv {
        timeout,
        env: &job.project_env,
        unset: &job.unset,
    };
    let mut hits = vec![0usize; scored.killed_by.len()];
    for _ in 0..2 {
        let (again_timed, again_rep) =
            launch_python(root, package, launch, Some(&scored.killed_by), None, &suite);
        let again = score_timed_with_report(&again_timed, true, Some(&again_rep));
        for (index, name) in scored.killed_by.iter().enumerate() {
            let matched = again
                .killed_by
                .iter()
                .any(|item| item == name || item.ends_with(&format!("::{name}")));
            if matched || !matches!(again.kind, Verdict::Survived | Verdict::Killed) {
                hits[index] += 1;
            }
        }
    }
    let mut scored = scored;
    let kept: Vec<String> = scored
        .killed_by
        .iter()
        .zip(&hits)
        .filter(|(_, hit)| **hit == 2)
        .map(|(name, _)| name.clone())
        .collect();
    if kept.is_empty() {
        scored.kind = Verdict::Flaky;
        scored.killed_by.clear();
    } else {
        scored.killed_by = kept;
        scored.kind = Verdict::Killed;
    }
    scored
}

fn rerun_one(job: &ScoreJob, root: &Path, package: &Path, timeout: Duration, name: &str) -> Scored {
    if let Some(launch) = &job.launch {
        let names = if name.is_empty() {
            launch.names.clone()
        } else {
            vec![name.to_string()]
        };
        let suite = SuiteEnv {
            timeout,
            env: &job.project_env,
            unset: &job.unset,
        };
        let (timed, rep) = launch_python(root, package, launch, Some(&names), None, &suite);
        return score_timed_with_report(&timed, true, Some(&rep));
    }
    let suite = &job.rendered;
    let command = if !name.is_empty() && suite.contains("--test-reporter=") {
        with_concurrency(&node_pattern_command(suite, &[name.to_string()]), 1)
    } else if !name.is_empty() && is_cargo_test(suite) && !suite.contains(" -- ") {
        // Only the killing test, in every test binary: a confirm costs one test, not the suite.
        format!("{suite} -- --exact {}", shell_quote(Path::new(name)))
    } else {
        with_concurrency(suite, 1)
    };
    let pairs: Vec<(&str, &str)> = job
        .project_env
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let unset: Vec<&str> = job.unset.iter().map(String::as_str).collect();
    let timed =
        process::run_shell_prepared(&command, Some(root), Some(package), timeout, &pairs, &unset);
    let mut scored = score_timed(&timed, command.contains("--test-reporter="));
    name_cargo_kills(&mut scored, &command, &timed);
    scored
}

/// True when the suite's output names the mutated file, by its file name.
fn names_the_file(timed: &TimedRun, file: &str) -> bool {
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    !name.is_empty() && (timed.stdout.contains(name) || timed.stderr.contains(name))
}

/// `cargo test`, with or without more arguments or a `{tests}` token.
/// A suite that builds with cargo (a `targetDir` can start its build folder warm).
pub(crate) fn is_cargo_suite(command: &str) -> bool {
    command.split_whitespace().any(|word| {
        matches!(
            word.rsplit(['/', '\\']).next().unwrap_or(word),
            "cargo" | "cargo.exe"
        )
    })
}

fn is_cargo_test(command: &str) -> bool {
    let words = command_words(command);
    words.len() >= 2 && matches!(file_name(&words[0]), "cargo" | "cargo.exe") && words[1] == "test"
}

/// libtest prints `test <name> ... FAILED` for each failing test. Those are the kill's names,
/// with no coverage tool needed.
fn name_cargo_kills(scored: &mut Scored, command: &str, timed: &TimedRun) {
    if scored.kind == Verdict::Killed && scored.killed_by.is_empty() && is_cargo_test(command) {
        scored.killed_by = decide::cargo_failures(&timed.stdout);
    }
}

fn with_concurrency(command: &str, value: u64) -> String {
    let Some(start) = command.find("--test-concurrency=") else {
        return command.to_string();
    };
    let end = command[start..]
        .find(' ')
        .map(|index| start + index)
        .unwrap_or(command.len());
    format!(
        "{}--test-concurrency={value}{}",
        &command[..start],
        &command[end..]
    )
}

fn node_pattern_command(suite: &str, names: &[String]) -> String {
    let pattern = names
        .iter()
        .map(|name| regex_escape(name.rsplit("::").next().unwrap_or(name)))
        .collect::<Vec<_>>()
        .join("|");
    if let Some((head, _)) = suite.split_once("--test-name-pattern=") {
        format!("{head}--test-name-pattern=^({pattern})$")
    } else if let Some(reporter) = suite.find("--test-reporter=") {
        let at = suite[reporter..]
            .find(' ')
            .map(|end| reporter + end)
            .unwrap_or(suite.len());
        format!(
            "{} --test-name-pattern=^({pattern})${}",
            &suite[..at],
            &suite[at..]
        )
    } else {
        suite.to_string()
    }
}

fn error_scored(message: String) -> Scored {
    let mut scored = Scored::new(Verdict::Error, 0, false);
    scored.output = message;
    scored
}

fn safe_join(root: &Path, file: &str) -> Result<PathBuf, String> {
    let path = Path::new(file);
    if file.contains("..") || path.is_absolute() {
        return Err("mutant path leaves the package".into());
    }
    Ok(root.join(path))
}

/// The copy and the git worktree skip `node_modules`. Point at the package tree so a
/// suite can resolve the dependencies it already has. The link is removed with the tree.
fn link_node_modules(package: &Path, dest: &Path) -> Result<(), String> {
    let source = package.join("node_modules");
    let linked = dest.join("node_modules");
    if !source.is_dir() || linked.exists() {
        return Ok(());
    }
    link_dir(&source, &linked)
}

#[cfg(unix)]
fn link_dir(source: &Path, linked: &Path) -> Result<(), String> {
    std::os::unix::fs::symlink(source, linked).map_err(|error| error.to_string())
}

/// A directory symlink needs Developer Mode or admin on Windows. A junction does not, so it is
/// the fallback. Either is removed as a link (`worktree::unlink_links`) before its tree is deleted.
#[cfg(windows)]
fn link_dir(source: &Path, linked: &Path) -> Result<(), String> {
    if std::os::windows::fs::symlink_dir(source, linked).is_ok() {
        return Ok(());
    }
    let status = std::process::Command::new("cmd")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(linked)
        .arg(source)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "node_modules could not be linked into {}",
            linked.display()
        ))
    }
}

#[cfg(not(any(unix, windows)))]
fn link_dir(_source: &Path, _linked: &Path) -> Result<(), String> {
    Ok(())
}

/// Never copied into a mutant's worktree or copy. `.probatio` is this tool's own output, which a
/// campaign usually writes inside the package. Copying it grew with every result.
pub(crate) fn skipped_in_copy(name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | "node_modules" | "dist" | ".probatio"
    )
}

fn run_build(
    build: Option<&str>,
    dir: &Path,
    bin_root: &Path,
    env: &[(String, String)],
    unset: &[String],
    timeout: Duration,
    baseline: bool,
) -> Option<String> {
    let command = build?;
    let argv = crate::run_options::split_argv(command);
    let (program, args) = argv.split_first()?;
    let limit = timeout.min(Duration::from_millis(120_000));
    let pairs: Vec<(&str, &str)> = env
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let unset_ref: Vec<&str> = unset.iter().map(String::as_str).collect();
    let timed = process::run_argv_prepared(
        program,
        args,
        Some(dir),
        Some(bin_root),
        limit,
        &pairs,
        &unset_ref,
    );
    if timed.timed_out {
        return Some(if baseline {
            "baseline build timed out".into()
        } else {
            "build timed out".into()
        });
    }
    if !timed.spawned || timed.status != Some(0) {
        if baseline {
            let detail = clip_text(&format!("{}{}", timed.stderr, timed.stdout));
            return Some(format!("baseline build failed ({detail})"));
        }
        return Some("build failed".into());
    }
    None
}

fn clip_text(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(180).collect()
}

fn write_reused(
    path: &Path,
    mutant: &LoadedMutant,
    entry: &crate::run_options::HistoryEntry,
    agent: Option<&str>,
) -> Result<(), String> {
    let mut scored = Scored::new(
        parse_verdict(&entry.outcome).unwrap_or(Verdict::Error),
        0,
        false,
    );
    scored.killed_by = entry.killed_by.clone();
    scored.direction = entry.direction.clone().unwrap_or_default();
    scored.reused = true;
    scored.mutant_hash = entry.mutant_hash.clone();
    scored.agent = agent.unwrap_or("").to_string();
    let selection = Selection {
        tests: Vec::new(),
        selected_count: 0,
        capped: false,
    };
    write_result(
        path,
        mutant,
        &scored,
        &selection,
        decide::DEFAULT_MAX_SELECTED,
        Some(""),
    )
}

fn write_history_file(out: &Path, agent: Option<&str>) -> Result<(), String> {
    let mut files = Vec::new();
    if let Ok(read) = fs::read_dir(out.join("results")) {
        files.extend(
            read.filter_map(|entry| entry.ok())
                .map(|entry| entry.path()),
        );
    }
    files.sort();
    let mut entries = Vec::new();
    for path in files {
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = json::parse(&text) else {
            continue;
        };
        let mut row = Vec::new();
        for key in [
            "id",
            "outcome",
            "direction",
            "mutantHash",
            "agent",
            "command",
            "cause",
        ] {
            if let Some(item) = value.get(key) {
                row.push((key.to_string(), item.clone()));
            }
        }
        if let Some(item) = value.get("killedBy") {
            row.push(("killedBy".into(), item.clone()));
        }
        if value.get("agent").is_none() {
            if let Some(agent) = agent {
                row.push(("agent".into(), Value::String(agent.into())));
            }
        }
        entries.push(Value::Object(row));
    }
    fs::write(
        out.join("history.json"),
        json::stringify(&Value::object(vec![("entries", Value::Array(entries))])),
    )
    .map_err(|error| error.to_string())
}

fn write_result(
    path: &Path,
    mutant: &LoadedMutant,
    scored: &Scored,
    selection: &Selection,
    max_selected: usize,
    command: Option<&str>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut entries = vec![
        ("id", Value::String(mutant.id.clone())),
        ("file", Value::String(mutant.file.clone())),
    ];
    if let Some(line) = mutant.line {
        entries.push(("line", Value::Int(line)));
    }
    // What the mutant changed, for the table a reply starts with. A whole body is not copied.
    if !mutant.op.is_empty() {
        entries.push(("op", Value::String(mutant.op.clone())));
    }
    if mutant.op != crate::operators::BODY_DEFAULT {
        entries.push(("original", Value::String(mutant.original.clone())));
    }
    entries.push(("replacement", Value::String(mutant.replacement.clone())));
    entries.extend([
        ("outcome", Value::String(scored.kind.as_str().into())),
        ("selectedCount", Value::Int(selection.selected_count as i64)),
        ("selectionCapped", Value::Bool(selection.capped)),
        ("durationMs", Value::Int(scored.duration_ms as i64)),
        ("timedOut", Value::Bool(scored.timed_out)),
        (
            "tests",
            Value::Array(selection.tests.iter().cloned().map(Value::String).collect()),
        ),
    ]);
    if let Some(command) = command {
        entries.push(("command", Value::String(command.to_string())));
    }
    if selection.capped {
        entries.push(("capNote", Value::String(decide::cap_note(max_selected))));
    }
    if !scored.direction.is_empty() {
        entries.push(("direction", Value::String(scored.direction.clone())));
    }
    if !scored.agent.is_empty() {
        entries.push(("agent", Value::String(scored.agent.clone())));
    }
    if !scored.mutant_hash.is_empty() {
        entries.push(("mutantHash", Value::String(scored.mutant_hash.clone())));
    }
    if scored.reused {
        entries.push(("reused", Value::Bool(true)));
    }
    if !scored.cause.is_empty() {
        entries.push(("cause", Value::String(scored.cause.clone())));
    }
    if !scored.output.is_empty() {
        entries.push(("output", Value::String(scored.output.clone())));
    }
    if !scored.killed_by.is_empty() {
        entries.push((
            "killedBy",
            Value::Array(
                scored
                    .killed_by
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        ));
    }
    // Whole or not at all: a status call or a tally reading the results while the run writes them
    // never sees half a file, and an interrupted write leaves no result, so resume reruns it.
    let temp = path.with_extension("json.tmp");
    fs::write(
        &temp,
        json::stringify(&Value::Object(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )),
    )
    .map_err(|error| error.to_string())?;
    fs::rename(&temp, path).map_err(|error| error.to_string())
}

fn verdict_of_file(path: &Path) -> Option<Verdict> {
    let text = fs::read_to_string(path).ok()?;
    let value = json::parse(&text).ok()?;
    match value.get("outcome").and_then(Value::as_str)? {
        "killed" => Some(Verdict::Killed),
        "survived" => Some(Verdict::Survived),
        "no coverage" => Some(Verdict::NoCoverage),
        "unviable" => Some(Verdict::Unviable),
        "timeout" => Some(Verdict::Timeout),
        "flaky" => Some(Verdict::Flaky),
        "error" => Some(Verdict::Error),
        _ => None,
    }
}

pub fn verdicts_in(out: &Path) -> Vec<(Verdict, Vec<String>)> {
    let dir = out.join("results");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    files.sort();
    let mut found = Vec::new();
    for path in files {
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = json::parse(&text) else {
            continue;
        };
        let Some(kind) = value
            .get("outcome")
            .and_then(Value::as_str)
            .and_then(parse_verdict)
        else {
            continue;
        };
        let tests = match value.get("tests") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        found.push((kind, tests));
    }
    found
}

fn parse_verdict(text: &str) -> Option<Verdict> {
    match text {
        "killed" => Some(Verdict::Killed),
        "survived" => Some(Verdict::Survived),
        "no coverage" => Some(Verdict::NoCoverage),
        "unviable" => Some(Verdict::Unviable),
        "timeout" => Some(Verdict::Timeout),
        "flaky" => Some(Verdict::Flaky),
        "error" => Some(Verdict::Error),
        _ => None,
    }
}

fn counts_value(counts: &Counts) -> Value {
    Value::object(vec![
        ("noCoverage", Value::Int(counts.no_coverage as i64)),
        ("survived", Value::Int(counts.survived as i64)),
        ("killed", Value::Int(counts.killed as i64)),
        ("unviable", Value::Int(counts.unviable as i64)),
        ("flaky", Value::Int(counts.flaky as i64)),
        ("timedOut", Value::Int(counts.timeouts as i64)),
        ("errored", Value::Int(counts.errors as i64)),
        ("finished", Value::Int(counts.finished as i64)),
    ])
}

/// The ids a patches path holds, for a reader that only counts what is still waiting.
pub(crate) fn mutant_ids(patches: &Path) -> Option<Vec<String>> {
    load_mutants(patches)
        .ok()
        .map(|mutants| mutants.into_iter().map(|mutant| mutant.id).collect())
}

fn load_mutants(patches: &Path) -> Result<Vec<LoadedMutant>, String> {
    if patches.is_file() {
        return load_file(patches);
    }
    if !patches.is_dir() {
        return Err("patches is not a file or directory".into());
    }
    let combined = patches.join("mutants.json");
    if combined.is_file() {
        return load_file(&combined);
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(patches).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.path().extension().and_then(|ext| ext.to_str()) == Some("json") {
            files.push(entry.path());
        }
    }
    files.sort();
    let mut mutants = Vec::new();
    for file in files {
        mutants.extend(load_file(&file)?);
    }
    Ok(mutants)
}

fn load_file(path: &Path) -> Result<Vec<LoadedMutant>, String> {
    let text = fs::read_to_string(path).map_err(|error| error.to_string())?;
    let value = json::parse(&text).map_err(|error| format!("{}: {error}", path.display()))?;
    let items = match &value {
        Value::Array(_) => &value,
        Value::Object(_) => value
            .get("mutants")
            .ok_or_else(|| format!("{} has no mutants", path.display()))?,
        _ => return Err(format!("{} is not a mutant list", path.display())),
    };
    let Value::Array(items) = items else {
        return Err(format!("{} mutants is not a list", path.display()));
    };
    items.iter().map(load_one).collect()
}

fn load_one(value: &Value) -> Result<LoadedMutant, String> {
    let field = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("mutant is missing {key}"))
    };
    let number = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_int)
            .ok_or_else(|| format!("mutant is missing {key}"))
            .and_then(|raw| usize::try_from(raw).map_err(|_| format!("mutant {key} is negative")))
    };
    let tests = match value.get("tests") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    Ok(LoadedMutant {
        id: field("id")?.to_string(),
        file: field("file")?.to_string(),
        start: number("start")?,
        end: number("end")?,
        original: value
            .get("original")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        replacement: field("replacement")?.to_string(),
        tests,
        line: value.get("line").and_then(Value::as_int),
        op: value
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

const PYTEST_REPORTER: &str = include_str!("reporters/pytest_reporter.py");
const UNITTEST_REPORTER: &str = include_str!("reporters/unittest_reporter.py");

struct ParsedPython {
    kind: PythonKind,
    program: String,
    extra: Vec<String>,
    start_dir: Option<String>,
}

#[derive(Clone)]
struct PythonLaunch {
    reporter: PathBuf,
    program: String,
    names: Vec<String>,
    files: Vec<String>,
    extra: Vec<String>,
    kind: PythonKind,
}

enum Collect {
    Skip,
    Ready(decide::TestMap, LedgerEntry),
    Empty(String, LedgerEntry),
}

#[cfg(test)]
fn python_kind(command: &str) -> Option<PythonKind> {
    parse_python(command).map(|parsed| parsed.kind)
}

/// Pytest is the program `pytest`, or `python`/`python3 -m pytest`, plus any later arguments.
/// Unittest is `python`/`python3 -m unittest discover`, plus an optional `-s` directory.
/// `{tests}` and `{tests,}` are tokens, not arguments. `make test` is neither.
fn parse_python(command: &str) -> Option<ParsedPython> {
    let words = command_words(command);
    if words.is_empty() {
        return None;
    }
    let base = file_name(&words[0]);
    if base == "pytest" {
        return Some(ParsedPython {
            kind: PythonKind::Pytest,
            program: words[0].clone(),
            extra: words[1..].to_vec(),
            start_dir: None,
        });
    }
    let python = base == "python" || base == "python3";
    if python && words.len() >= 3 && words[1] == "-m" && words[2] == "pytest" {
        return Some(ParsedPython {
            kind: PythonKind::Pytest,
            program: words[0].clone(),
            extra: words[3..].to_vec(),
            start_dir: None,
        });
    }
    if python && words.len() >= 3 && words[1] == "-m" && words[2] == "unittest" {
        if words.len() == 3 && command_asks_for_names(command) {
            return Some(ParsedPython {
                kind: PythonKind::Unittest,
                program: words[0].clone(),
                extra: Vec::new(),
                start_dir: None,
            });
        }
        if words.get(3).map(String::as_str) == Some("discover") {
            let start_dir = match &words[4..] {
                [] => None,
                [flag, dir] if flag == "-s" => Some(dir.clone()),
                _ => return None,
            };
            return Some(ParsedPython {
                kind: PythonKind::Unittest,
                program: words[0].clone(),
                extra: Vec::new(),
                start_dir,
            });
        }
    }
    None
}

/// Rewrite a leading bare `python` / `python3` in a shell suite command to the resolved
/// non-WindowsApps interpreter (`interpreter_for`), preventing Windows MS Store stub failures in
/// `time_tree` (`mutate diff --estimate`) and non-reporter shell commands.
fn resolve_python_in_shell(suite: &str, package: &Path) -> String {
    let trimmed = suite.trim_start();
    let Some(first) = trimmed.split_whitespace().next() else {
        return suite.to_string();
    };
    if first != "python3" && first != "python" {
        return suite.to_string();
    }
    let resolved = interpreter_for(first, package);
    if resolved == first {
        return suite.to_string();
    }
    let resolved = if cfg!(windows) {
        resolved.replace('\\', "/")
    } else {
        resolved
    };
    let rest = &trimmed[first.len()..];
    let quoted = if resolved.contains(char::is_whitespace) {
        format!("\"{resolved}\"")
    } else {
        resolved
    };
    format!("{quoted}{rest}")
}

fn file_name(program: &str) -> &str {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
}

fn command_words(command: &str) -> Vec<String> {
    command
        .replace("{tests,}", " ")
        .replace("{tests}", " ")
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

fn same_words(command: &str, expected: &[&str]) -> bool {
    let words = command_words(command);
    words.len() == expected.len() && words.iter().zip(expected).all(|(have, want)| have == want)
}

fn is_node_test(command: &str) -> bool {
    let words = command_words(command);
    words.first().is_some_and(|word| file_name(word) == "node")
        && words.iter().any(|word| word == "--test")
}

fn ensure_node_reporter(out: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(out).map_err(|error| error.to_string())?;
    let reporter = out.join("fail-reporter.mjs");
    fs::write(&reporter, include_str!("../embed/node/fail-reporter.mjs"))
        .map_err(|error| error.to_string())?;
    fs::write(
        out.join("load-failure.mjs"),
        include_str!("../embed/node/load-failure.mjs"),
    )
    .map_err(|error| error.to_string())?;
    Ok(reporter)
}

/// Node loads `--test-reporter` as an ES module. On Windows an absolute `C:` path is read as a
/// URL scheme and refused (ERR_UNSUPPORTED_ESM_URL_SCHEME), so it is passed as a `file:` URL.
fn reporter_arg(reporter: &Path) -> String {
    if cfg!(windows) && reporter.is_absolute() {
        let text = reporter.display().to_string().replace('\\', "/");
        let text = text.strip_prefix("//?/").unwrap_or(&text).to_string();
        return format!(
            "'file:///{}'",
            text.replace(' ', "%20").replace('\'', "%27")
        );
    }
    shell_quote(reporter)
}

fn node_test_command(
    reporter: &Path,
    names: &[String],
    files: &[String],
    concurrency: u64,
    test_timeout_ms: u64,
) -> String {
    let mut command = format!(
        "node --test --test-reporter={} --test-concurrency={concurrency} --test-timeout={test_timeout_ms}",
        reporter_arg(reporter)
    );
    if !names.is_empty() {
        let pattern = names
            .iter()
            .map(|name| regex_escape(name))
            .collect::<Vec<_>>()
            .join("|");
        command.push_str(&format!(" --test-name-pattern=^({pattern})$"));
    }
    for file in files {
        command.push(' ');
        command.push_str(&shell_quote(Path::new(file)));
    }
    command
}

fn is_go_coverage(command: &str) -> bool {
    same_words(command, &["go", "test", "./..."])
}

fn is_node_coverage(command: &str) -> bool {
    same_words(command, &["node", "--test"])
}

fn is_rust_coverage(command: &str) -> bool {
    same_words(command, &["cargo", "test"])
}

fn is_java_coverage(command: &str) -> bool {
    let words = command_words(command);
    words.len() >= 3
        && words[0] == "mvn"
        && words[1] == "-B"
        && words[2] == "test"
        && (words.len() == 3 || command_asks_for_names(command))
}

/// What the Python baseline runs: the parsed command, its interpreter, and the files it walks.
struct PythonSuite<'a> {
    parsed: &'a ParsedPython,
    program: &'a str,
    files: &'a [String],
}

#[allow(clippy::too_many_arguments)]
fn python_baseline(
    package: &Path,
    out: &Path,
    template: &str,
    python: &PythonSuite,
    baseline_tests: &[String],
    collect: bool,
    suite: &SuiteEnv,
    strict_skips: bool,
) -> Result<BaselineRun, Box<Envelope>> {
    let parsed = python.parsed;
    let path = out.join("baseline.json");
    if let Some(mut saved) = read_baseline(&path) {
        let same = saved.kind == Baseline::Green && saved.template.as_deref() == Some(template);
        if same && (!collect || saved.line_map.is_some()) {
            if strict_skips && saved.skipped > 0 {
                saved.kind = Baseline::UnexpectedSkips;
            }
            return Ok(saved);
        }
    }
    let reporter = ensure_reporter(out, parsed.kind).map_err(|error| {
        Box::new(Envelope::new(
            false,
            "mutate.run",
            error,
            "The Python reporter could not be written.".to_string(),
        ))
    })?;
    let names: Vec<String> = if command_asks_for_names(template) {
        baseline_tests.to_vec()
    } else {
        Vec::new()
    };
    let coverage_path = out.join("coverage-raw.json");
    // Pytest reads coverage.py; unittest traces with the standard library (sys.monitoring, else sys.settrace).
    let coverage = if collect {
        Some(coverage_path.as_path())
    } else {
        None
    };
    let launch = PythonLaunch {
        reporter,
        program: python.program.to_string(),
        names,
        files: python.files.to_vec(),
        extra: parsed.extra.clone(),
        kind: parsed.kind,
    };
    let (timed, report_body) = launch_python(package, package, &launch, None, coverage, suite);
    let kind = judge_python_baseline_with_report(&timed, Some(&report_body), strict_skips);
    let parsed_report = report::parse(&report_body);
    let text_stats = decide::parse_baseline_stats(&timed.stdout, &timed.stderr);
    let (skipped, skipped_tests) = if let Some(rep) = &parsed_report {
        let rep_skips = rep.skipped.max(0) as u64;
        if rep_skips > 0 {
            let names = if !rep.skipped_tests.is_empty() {
                rep.skipped_tests
                    .iter()
                    .take(decide::MAX_SKIPPED_NAMES)
                    .cloned()
                    .collect()
            } else {
                text_stats
                    .skipped_tests
                    .iter()
                    .take(decide::MAX_SKIPPED_NAMES)
                    .cloned()
                    .collect()
            };
            (rep_skips, names)
        } else {
            (
                text_stats.skipped.unwrap_or(0),
                text_stats
                    .skipped_tests
                    .iter()
                    .take(decide::MAX_SKIPPED_NAMES)
                    .cloned()
                    .collect(),
            )
        }
    } else {
        (
            text_stats.skipped.unwrap_or(0),
            text_stats
                .skipped_tests
                .iter()
                .take(decide::MAX_SKIPPED_NAMES)
                .cloned()
                .collect(),
        )
    };
    let evidence = parsed_report
        .map(|rep| {
            let passed = rep.tests.saturating_sub(rep.fail);
            format!("{passed} passed, {} failed, {skipped} skipped", rep.fail)
        })
        .or_else(|| text_stats.evidence_summary());
    Ok(BaselineRun {
        kind,
        duration_ms: Some(duration_ms(timed.duration)),
        template: Some(template.to_string()),
        line_map: None,
        tail: output_tail(&timed.stdout, &timed.stderr),
        lock_note: None,
        evidence,
        ledger: Vec::new(),
        skipped,
        skipped_tests,
        exit_code: timed.status,
    })
}

#[allow(dead_code)]
fn judge_python_baseline(timed: &TimedRun, strict_skips: bool) -> Baseline {
    judge_python_baseline_with_report(timed, None, strict_skips)
}

fn judge_python_baseline_with_report(
    timed: &TimedRun,
    private_report: Option<&str>,
    strict_skips: bool,
) -> Baseline {
    if !timed.spawned {
        return Baseline::MissingTool;
    }
    if timed.timed_out {
        return Baseline::TimedOut;
    }
    if timed.status == Some(127) && timed.stderr.contains("command not found") {
        return Baseline::MissingTool;
    }
    if store_python_stub(&timed.stderr) || store_python_stub(&timed.stdout) {
        return Baseline::MissingTool;
    }
    let report_src = private_report.unwrap_or(&timed.stdout);
    match report::parse(report_src) {
        Some(report) => {
            if timed.status != Some(0) && report.fail == 0 && report.failures.is_empty() {
                return Baseline::Red;
            }
            let judged = report::judge_baseline_strict(&report, strict_skips);
            if strict_skips
                && judged == Baseline::Green
                && decide::has_unexpected_skips(&timed.stdout, &timed.stderr)
            {
                Baseline::UnexpectedSkips
            } else {
                judged
            }
        }
        None => Baseline::NoReport,
    }
}

/// The clock and environment one suite process gets.
struct SuiteEnv<'a> {
    timeout: Duration,
    env: &'a [(String, String)],
    unset: &'a [String],
}

static PY_REPORT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Run the Python reporter in `root` with a private `PROBATIO_REPORT_FILE` so user stdout or
/// `atexit` handlers cannot spoof the JSON report. Returns `(TimedRun, private_report_text)`.
fn launch_python(
    root: &Path,
    bin_root: &Path,
    launch: &PythonLaunch,
    names: Option<&[String]>,
    coverage: Option<&Path>,
    suite: &SuiteEnv,
) -> (TimedRun, String) {
    let names = names.unwrap_or(&launch.names);
    let args = reporter_args(
        &launch.reporter,
        launch.kind,
        names,
        &launch.files,
        &launch.extra,
    );
    let seq = PY_REPORT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let report_file =
        std::env::temp_dir().join(format!("probatio-pyrep-{}-{seq}.json", std::process::id()));
    let _ = fs::remove_file(&report_file);
    let mut owned = python_env(root, coverage);
    owned.push((
        "PROBATIO_REPORT_FILE".to_string(),
        report_file.display().to_string(),
    ));
    owned.extend(suite.env.iter().cloned());
    let env: Vec<(&str, &str)> = owned
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let unset_ref: Vec<&str> = suite.unset.iter().map(String::as_str).collect();
    let timed = process::run_argv_prepared(
        &launch.program,
        &args,
        Some(root),
        Some(bin_root),
        suite.timeout,
        &env,
        &unset_ref,
    );
    let body = fs::read_to_string(&report_file).unwrap_or_default();
    let _ = fs::remove_file(&report_file);
    (timed, body)
}

fn python_env(root: &Path, coverage: Option<&Path>) -> Vec<(String, String)> {
    let mut env = vec![("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string())];
    let src = root.join("src");
    if src.is_dir() {
        let mut dirs = vec![src];
        if let Some(existing) = std::env::var_os("PYTHONPATH") {
            dirs.extend(std::env::split_paths(&existing).filter(|dir| !dir.as_os_str().is_empty()));
        }
        // `;` on Windows. A `:` there splits `C:\src` into two entries.
        let pythonpath = std::env::join_paths(dirs)
            .map(|joined| joined.to_string_lossy().into_owned())
            .unwrap_or_default();
        env.push(("PYTHONPATH".to_string(), pythonpath));
    }
    if let Some(path) = coverage {
        env.push((
            "PROBATIO_COVERAGE_MAP".to_string(),
            path.display().to_string(),
        ));
        env.push(("COVERAGE_CORE".to_string(), "ctrace".to_string()));
    }
    env
}

fn reporter_args(
    reporter: &Path,
    kind: PythonKind,
    names: &[String],
    files: &[String],
    extra: &[String],
) -> Vec<String> {
    let mut args = vec![reporter.display().to_string()];
    match kind {
        PythonKind::Pytest => {
            args.extend(extra.iter().cloned());
            args.extend(names.iter().cloned());
        }
        PythonKind::Unittest => {
            args.push("--walked".into());
            args.extend(files.iter().cloned());
            if !names.is_empty() {
                args.push("--pattern".into());
                args.push(unittest_pattern(names));
            }
        }
    }
    args
}

fn unittest_pattern(names: &[String]) -> String {
    let alts = names
        .iter()
        .map(|name| regex_escape(name))
        .collect::<Vec<_>>()
        .join("|");
    format!("^(?:{alts})$")
}

fn regex_escape(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if matches!(
            ch,
            '\\' | '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn python_display(program: &str, reporter: &Path, names: &[String]) -> String {
    let mut text = format!("{program} {}", reporter.display());
    for name in names {
        text.push(' ');
        text.push_str(name);
    }
    text
}

/// `test_*.py` one directory deep: the package root, `tests/`, and `test/`.
/// `-s` limits the walk to that directory. A folder does not need `__init__.py`.
fn unittest_files(package: &Path, start: Option<&str>) -> Vec<String> {
    let dirs = if let Some(start) = start {
        if start.is_empty() || start.contains("..") || Path::new(start).is_absolute() {
            return Vec::new();
        }
        vec![package.join(start)]
    } else {
        vec![
            package.to_path_buf(),
            package.join("tests"),
            package.join("test"),
        ]
    };
    let mut files = Vec::new();
    for dir in dirs {
        collect_unittest_files(package, &dir, &mut files, 0);
    }
    files.sort();
    files.dedup();
    files
}

/// Test files in `dir`, and in every package folder below it (one with `__init__.py`), the way
/// `unittest discover` recurses. sqlglot keeps most of its suite in `tests/dialects/`.
fn collect_unittest_files(package: &Path, dir: &Path, files: &mut Vec<String>, depth: usize) {
    let Ok(read) = fs::read_dir(dir) else { return };
    for entry in read.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if depth < 16 && !name.starts_with('.') && path.join("__init__.py").is_file() {
                collect_unittest_files(package, &path, files, depth + 1);
            }
            continue;
        }
        if !kind.is_file() || !(name.starts_with("test_") && name.ends_with(".py")) {
            continue;
        }
        let Ok(relative) = path.strip_prefix(package) else {
            continue;
        };
        files.push(relative.to_string_lossy().replace('\\', "/"));
    }
}

fn interpreter_for(program: &str, package: &Path) -> String {
    let path = Path::new(program);
    let base = file_name(program);
    if base == "python" || base == "python3" {
        if path.components().count() > 1 {
            let joined = if path.is_absolute() {
                path.to_path_buf()
            } else {
                package.join(path)
            };
            if joined.is_file() {
                return joined.display().to_string();
            }
        }
        return bare_python(program);
    }
    let parent = if path.is_absolute() {
        path.parent().map(|dir| dir.to_path_buf())
    } else if path.components().count() > 1 {
        path.parent().map(|dir| package.join(dir))
    } else {
        None
    };
    if let Some(parent) = parent {
        for name in ["python3", "python"] {
            let candidate = parent.join(name);
            if candidate.is_file() {
                return candidate.display().to_string();
            }
        }
    }
    bare_python("python3")
}

/// A bare `python3` or `python`. On Windows the Microsoft Store placeholder in `WindowsApps`
/// prints "Python was not found" and exits, so a real interpreter elsewhere on `PATH` wins.
/// With none, the name is returned unchanged and the baseline reports the missing tool.
fn bare_python(program: &str) -> String {
    #[cfg(windows)]
    {
        let order: [&str; 2] = if program == "python" {
            ["python", "python3"]
        } else {
            ["python3", "python"]
        };
        let Some(path) = std::env::var_os("PATH") else {
            return program.to_string();
        };
        for name in order {
            for dir in std::env::split_paths(&path) {
                if dir
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .contains("windowsapps")
                {
                    continue;
                }
                let candidate = dir.join(format!("{name}.exe"));
                if candidate.is_file() {
                    return candidate.display().to_string();
                }
            }
        }
    }
    program.to_string()
}

/// The Microsoft Store placeholder for `python`/`python3` on Windows. It is not an interpreter.
fn store_python_stub(text: &str) -> bool {
    text.contains("Python was not found; run without arguments to install from the Microsoft Store")
}

/// The last few lines the suite printed, for a refusal's `next`. Stderr first, since that is
/// where a crash or a missing module is written.
fn output_tail(stdout: &str, stderr: &str) -> String {
    let source = if stderr.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    let lines: Vec<&str> = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let start = lines.len().saturating_sub(3);
    let mut tail = lines[start..].join(" | ");
    if tail.chars().count() > 300 {
        let skip = tail.chars().count() - 300;
        tail = format!("...{}", tail.chars().skip(skip).collect::<String>());
    }
    crate::output_redact::redact_secrets_and_tags(&tail)
}

fn ensure_reporter(out: &Path, kind: PythonKind) -> Result<PathBuf, String> {
    fs::create_dir_all(out).map_err(|error| error.to_string())?;
    let path = out.join("reporter.py");
    let text = match kind {
        PythonKind::Pytest => PYTEST_REPORTER,
        PythonKind::Unittest => UNITTEST_REPORTER,
    };
    fs::write(&path, text).map_err(|error| error.to_string())?;
    Ok(path)
}

fn score_timed(timed: &TimedRun, python: bool) -> Scored {
    score_timed_with_report(timed, python, None)
}

fn score_timed_with_report(timed: &TimedRun, python: bool, private_report: Option<&str>) -> Scored {
    let duration_ms = duration_ms(timed.duration);
    if timed.timed_out {
        return Scored::new(Verdict::Timeout, duration_ms, true);
    }
    if !timed.spawned {
        let mut scored = Scored::new(Verdict::Error, duration_ms, false);
        scored.cause = "shell".into();
        scored.output = if timed.stderr.trim().is_empty() {
            "Suite runner process failed to start.".into()
        } else {
            format!("Suite runner failed to start: {}", timed.stderr.trim())
        };
        return scored;
    }
    if decide::is_abnormal_crash(timed.status, &timed.stdout, &timed.stderr) {
        let mut scored = Scored::new(Verdict::Error, duration_ms, false);
        scored.cause = "shell".into();
        let detail = output_tail(&timed.stdout, &timed.stderr);
        scored.output = match timed.status {
            Some(code) if detail.is_empty() => format!(
                "Suite runner exited abnormally with code {code} (0x{:08X}); shell or runtime failed to initialize.",
                code as u32
            ),
            Some(code) => format!(
                "Suite runner exited abnormally with code {code} (0x{:08X}): {detail}",
                code as u32
            ),
            None => format!("Suite runner terminated without an exit code. {detail}"),
        };
        return scored;
    }
    if python {
        let report_src = private_report.unwrap_or(&timed.stdout);
        if let Some(report) = report::parse(report_src) {
            let judged = report::judge_mutant(&report);
            let mut scored = Scored::new(judged.verdict, duration_ms, false);
            scored.killed_by = judged.killed_by;
            return scored;
        }
        // The reporter always prints its report. Without one, the reporter never ran, so no
        // assertion was checked. Counting that exit as a kill scored a broken launch as a catch.
        return Scored::new(Verdict::Error, duration_ms, false);
    }
    let text = format!("{}\n{}", timed.stdout, timed.stderr);
    Scored::new(
        decide::classify(false, timed.status, &text),
        duration_ms,
        false,
    )
}

fn load_map_file(path: &Path) -> decide::TestMap {
    let raw = fs::read_to_string(path).unwrap_or_default();
    let text = crate::coverage::normalize(&raw).unwrap_or(raw);
    decide::parse_test_map(&text)
}

fn adopt_coverage(out: &Path) -> Option<decide::TestMap> {
    let raw = fs::read_to_string(out.join("coverage-raw.json")).ok()?;
    let text = crate::coverage::normalize(&raw)?;
    store_lines(out, &text)
}

fn store_lines(out: &Path, text: &str) -> Option<decide::TestMap> {
    let map = decide::parse_test_map(text);
    if !map.chooses {
        return None;
    }
    fs::write(out.join("lines.json"), text).ok()?;
    Some(map)
}

/// A second look after a green baseline. A failure here does not change that baseline.
fn collect_language(
    package: &Path,
    out: &Path,
    suite: &str,
    timeout: Duration,
    env: &[(String, String)],
) -> Collect {
    if is_go_coverage(suite) {
        collect_go(package, out, timeout, env)
    } else if is_node_coverage(suite) {
        collect_node(package, out, timeout, env)
    } else if is_java_coverage(suite) {
        collect_java(package, out)
    } else if is_rust_coverage(suite) {
        collect_rust(package, out, timeout, env)
    } else {
        Collect::Skip
    }
}

/// A coverage tool's command, in `dir`, with the suite's environment (in a mutant tree that
/// includes its own `CARGO_TARGET_DIR`).
fn run_tool(script: &str, dir: &Path, timeout: Duration, env: &[(String, String)]) -> TimedRun {
    let pairs: Vec<(&str, &str)> = env
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    process::run_shell_prepared(script, Some(dir), Some(dir), timeout, &pairs, &[])
}

fn baseline_ledger_entry(suite: &str, baseline: &BaselineRun) -> LedgerEntry {
    match baseline.kind {
        Baseline::Green => LedgerEntry::new(
            suite,
            ToolStatus::Pass,
            baseline.evidence.as_deref().unwrap_or("baseline exited 0"),
        ),
        Baseline::Red => {
            let reason = if baseline.tail.is_empty() {
                "baseline exited non-zero".to_string()
            } else {
                format!("baseline failed: {}", baseline.tail)
            };
            LedgerEntry::new(suite, ToolStatus::Fail, reason)
        }
        Baseline::NoReport => LedgerEntry::new(
            suite,
            ToolStatus::Fail,
            baseline
                .evidence
                .as_deref()
                .unwrap_or("baseline returned 0 executed tests or no report"),
        ),
        Baseline::UnexpectedSkips => LedgerEntry::new(
            suite,
            ToolStatus::Fail,
            baseline
                .evidence
                .as_deref()
                .unwrap_or("baseline had unexpected skipped or ignored tests"),
        ),
        Baseline::TimedOut => LedgerEntry::new(suite, ToolStatus::Fail, "baseline timed out"),
        Baseline::MissingTool => {
            let reason = if baseline.tail.is_empty() {
                "suite runner not found on PATH".to_string()
            } else {
                format!("suite runner missing: {}", baseline.tail)
            };
            LedgerEntry::new(suite, ToolStatus::NotInstalled, reason)
        }
    }
}

fn coverage_tool_name(suite: &str, python: Option<&ParsedPython>) -> Option<&'static str> {
    if let Some(parsed) = python {
        return Some(match parsed.kind {
            PythonKind::Pytest => "coverage.py",
            PythonKind::Unittest => "unittest-trace",
        });
    }
    if is_rust_coverage(suite) {
        Some("cargo-llvm-cov")
    } else if is_java_coverage(suite) {
        Some("jacoco")
    } else if is_node_coverage(suite) {
        Some("node:test")
    } else if is_go_coverage(suite) {
        Some("go-cover")
    } else {
        None
    }
}

fn python_coverage_pass_entry(python: Option<&ParsedPython>) -> LedgerEntry {
    match python.map(|parsed| parsed.kind) {
        Some(PythonKind::Unittest) => LedgerEntry::new(
            "unittest-trace",
            ToolStatus::Pass,
            "wrote per-test line map via stdlib tracing",
        ),
        _ => LedgerEntry::new("coverage.py", ToolStatus::Pass, "wrote per-test line map"),
    }
}

fn python_coverage_missing(
    python: Option<&ParsedPython>,
    program: &str,
    out: &Path,
    run_dir: &Path,
) -> (String, LedgerEntry) {
    if matches!(python.map(|p| p.kind), Some(PythonKind::Unittest)) {
        let note = "The unittest reporter did not write a line map (tracing failed or no package line ran).".to_string();
        let entry = LedgerEntry::new("unittest-trace", ToolStatus::Fail, &note);
        return (note, entry);
    }
    let note = "coverage.py did not write a map.".to_string();
    let data_file = out.join("coverage-raw.json.data");
    if data_file.is_file() {
        return (
            note,
            LedgerEntry::new(
                "coverage.py",
                ToolStatus::Fail,
                "coverage.py ran but recorded no covered package lines",
            ),
        );
    }
    let probe = process::run_argv(
        program,
        &["-c".into(), "import coverage".into()],
        Some(run_dir),
        Some(run_dir),
        Duration::from_secs(5),
        &[],
    );
    if !probe.spawned {
        return (
            note,
            LedgerEntry::new(
                "coverage.py",
                ToolStatus::NotInstalled,
                "python interpreter not found on PATH; running without line-coverage filter",
            ),
        );
    }
    if probe.status != Some(0) {
        let detail = output_tail(&probe.stdout, &probe.stderr);
        let lower = detail.to_ascii_lowercase();
        if lower.contains("no module named") || lower.contains("modulenotfounderror") {
            return (
                note,
                LedgerEntry::new(
                    "coverage.py",
                    ToolStatus::NotInstalled,
                    "coverage module not installed; running without line-coverage filter",
                ),
            );
        }
        return (
            note,
            LedgerEntry::new(
                "coverage.py",
                ToolStatus::UnsupportedEnv,
                if detail.is_empty() {
                    "probe failed: import coverage exited non-zero".to_string()
                } else {
                    format!("probe failed: {detail}")
                },
            ),
        );
    }
    (
        note,
        LedgerEntry::new(
            "coverage.py",
            ToolStatus::Fail,
            "coverage.py is installed but did not write a coverage map",
        ),
    )
}

fn cached_coverage_entry(baseline: &BaselineRun, suite: &str, ready: bool) -> Option<LedgerEntry> {
    let name = coverage_tool_name(suite, None)?;
    if let Some(found) = baseline.ledger.iter().find(|item| item.tool == name) {
        return Some(found.clone());
    }
    if ready {
        return Some(LedgerEntry::new(
            name,
            ToolStatus::Pass,
            "reused line map from cached baseline",
        ));
    }
    if name == "cargo-llvm-cov" && !tool_on_path("cargo-llvm-cov") {
        return Some(LedgerEntry::new(
            name,
            ToolStatus::NotInstalled,
            "not found on PATH; running without line-coverage filter",
        ));
    }
    Some(LedgerEntry::new(
        name,
        ToolStatus::Fail,
        empty_coverage_note(suite).unwrap_or_else(|| "coverage collector wrote no map".into()),
    ))
}

fn empty_coverage_note(suite: &str) -> Option<String> {
    if is_go_coverage(suite) {
        Some("go did not write a coverage map.".into())
    } else if is_node_coverage(suite) {
        Some("node did not write a coverage map.".into())
    } else if is_java_coverage(suite) {
        Some("The suite did not write a coverage report.".into())
    } else if is_rust_coverage(suite) {
        if tool_on_path("cargo-llvm-cov") {
            Some("cargo llvm-cov did not write a coverage map.".into())
        } else {
            Some("cargo llvm-cov is not on PATH.".into())
        }
    } else {
        None
    }
}

fn collect_go(package: &Path, out: &Path, timeout: Duration, env: &[(String, String)]) -> Collect {
    if !tool_on_path("go") {
        let note = "go is not on PATH.".to_string();
        return Collect::Empty(
            note,
            LedgerEntry::new(
                "go-cover",
                ToolStatus::NotInstalled,
                "go not found on PATH; running without line-coverage filter",
            ),
        );
    }
    let dest = out.join("coverage-raw.out");
    let script = format!("go test -coverprofile={} ./...", shell_quote(&dest));
    let timed = run_tool(&script, package, timeout, env);
    match fs::read_to_string(&dest)
        .ok()
        .and_then(|text| crate::coverage::normalize(&text))
        .and_then(|json| store_lines(out, &json))
    {
        Some(map) => Collect::Ready(
            map,
            LedgerEntry::new(
                "go-cover",
                ToolStatus::Pass,
                "wrote go test -coverprofile line map",
            ),
        ),
        None => {
            let tail = output_tail(&timed.stdout, &timed.stderr);
            let evidence = if tail.is_empty() {
                "go test -coverprofile did not write a coverage map".to_string()
            } else {
                format!("go test -coverprofile wrote no map: {tail}")
            };
            Collect::Empty(
                "go did not write a coverage map.".into(),
                LedgerEntry::new("go-cover", ToolStatus::Fail, evidence),
            )
        }
    }
}

fn collect_node(
    package: &Path,
    out: &Path,
    timeout: Duration,
    env: &[(String, String)],
) -> Collect {
    if !tool_on_path("node") {
        return Collect::Empty(
            "node did not write a coverage map.".into(),
            LedgerEntry::new(
                "node:test",
                ToolStatus::NotInstalled,
                "node not found on PATH; running without line-coverage filter",
            ),
        );
    }
    let dir = out.join("v8-coverage");
    let _ = fs::create_dir_all(&dir);
    let lcov = out.join("coverage-raw.lcov");
    let script = format!(
        "NODE_V8_COVERAGE={} node --test --experimental-test-coverage --test-reporter=lcov --test-reporter-destination={}",
        shell_quote(&dir),
        shell_quote(&lcov)
    );
    let timed = run_tool(&script, package, timeout, env);
    if let Some(map) = fs::read_to_string(&lcov)
        .ok()
        .and_then(|text| crate::coverage::lcov_lines(&text))
        .and_then(|json| store_lines(out, &json))
    {
        return Collect::Ready(
            map,
            LedgerEntry::new("node:test", ToolStatus::Pass, "wrote lcov line map"),
        );
    }
    if let Some(map) =
        crate::coverage::v8_lines(&dir, package).and_then(|json| store_lines(out, &json))
    {
        return Collect::Ready(
            map,
            LedgerEntry::new("node:test", ToolStatus::Pass, "wrote v8 coverage line map"),
        );
    }
    let tail = output_tail(&timed.stdout, &timed.stderr);
    let lower = tail.to_ascii_lowercase();
    let (status, evidence) = if lower.contains("bad option")
        || lower.contains("unknown option")
        || lower.contains("unsupported")
    {
        (ToolStatus::UnsupportedEnv, format!("probe failed: {tail}"))
    } else if tail.is_empty() {
        (
            ToolStatus::Fail,
            "node --test did not write a coverage map".to_string(),
        )
    } else {
        (
            ToolStatus::Fail,
            format!("node --test wrote no coverage map: {tail}"),
        )
    };
    Collect::Empty(
        "node did not write a coverage map.".into(),
        LedgerEntry::new("node:test", status, evidence),
    )
}

fn collect_java(package: &Path, out: &Path) -> Collect {
    let note = "The suite did not write a coverage report.".to_string();
    let pom = fs::read_to_string(package.join("pom.xml")).unwrap_or_default();
    if !pom.to_ascii_lowercase().contains("jacoco") {
        return Collect::Empty(
            note,
            LedgerEntry::new(
                "jacoco",
                ToolStatus::NotInstalled,
                "jacoco plugin not configured in pom.xml; running without line-coverage filter",
            ),
        );
    }
    let xml = match fs::read_to_string(package.join("target/site/jacoco/jacoco.xml")) {
        Ok(text) if !text.trim().is_empty() => text,
        _ => return Collect::Empty(
            note,
            LedgerEntry::new(
                "jacoco",
                ToolStatus::Fail,
                "jacoco configured in pom.xml but target/site/jacoco/jacoco.xml missing or empty",
            ),
        ),
    };
    match crate::coverage::jacoco_lines(&xml, package).and_then(|json| store_lines(out, &json)) {
        Some(map) => Collect::Ready(
            map,
            LedgerEntry::new(
                "jacoco",
                ToolStatus::Pass,
                "parsed target/site/jacoco/jacoco.xml line map",
            ),
        ),
        None => Collect::Empty(
            note,
            LedgerEntry::new(
                "jacoco",
                ToolStatus::Fail,
                "jacoco.xml contained no parseable line coverage",
            ),
        ),
    }
}

fn collect_rust(
    package: &Path,
    out: &Path,
    timeout: Duration,
    env: &[(String, String)],
) -> Collect {
    if !tool_on_path("cargo-llvm-cov") {
        return Collect::Empty(
            "cargo llvm-cov is not on PATH.".into(),
            LedgerEntry::new(
                "cargo-llvm-cov",
                ToolStatus::NotInstalled,
                "not found on PATH; running without line-coverage filter",
            ),
        );
    }
    let lcov = out.join("coverage-raw.lcov");
    let script = format!("cargo llvm-cov --lcov --output-path {}", shell_quote(&lcov));
    let timed = run_tool(&script, package, timeout, env);
    match fs::read_to_string(&lcov)
        .ok()
        .and_then(|text| crate::coverage::lcov_lines(&text))
        .and_then(|json| store_lines(out, &json))
    {
        Some(map) => Collect::Ready(
            map,
            LedgerEntry::new("cargo-llvm-cov", ToolStatus::Pass, "wrote lcov line map"),
        ),
        None => {
            let tail = output_tail(&timed.stdout, &timed.stderr);
            let lower = tail.to_ascii_lowercase();
            let (status, evidence) = if lower.contains("llvm-tools")
                || lower.contains("unsupported")
                || lower.contains("component")
            {
                (ToolStatus::UnsupportedEnv, format!("probe failed: {tail}"))
            } else if tail.is_empty() {
                (
                    ToolStatus::Fail,
                    "cargo llvm-cov did not write a coverage map".to_string(),
                )
            } else {
                (
                    ToolStatus::Fail,
                    format!("cargo llvm-cov wrote no map: {tail}"),
                )
            };
            Collect::Empty(
                "cargo llvm-cov did not write a coverage map.".into(),
                LedgerEntry::new("cargo-llvm-cov", status, evidence),
            )
        }
    }
}

fn tool_on_path(name: &str) -> bool {
    process::find_on_path(name).is_some()
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate;
    use std::process::Command;

    fn temp(name: &str) -> crate::testdir::TempDir {
        let path = crate::testdir::TempDir::new(name);
        fs::create_dir_all(path.join("src")).unwrap();
        path
    }

    fn write_source(package: &Path, body: &str) {
        fs::write(package.join("src/A.java"), body).unwrap();
    }

    fn one_and() -> &'static str {
        "class A {\n  boolean f(boolean a, boolean b) { return a && b; }\n}\n"
    }

    fn many_ands(count: usize) -> String {
        let mut body = String::from("class A {\n  boolean f(boolean a, boolean b) {\n");
        for index in 0..count {
            body.push_str(&format!("    boolean x{index} = a && b;\n"));
        }
        body.push_str("    return a;\n  }\n}\n");
        body
    }

    fn generate_into(package: &Path) -> PathBuf {
        generate_with(package, &[])
    }

    fn generate_with(package: &Path, extra: &[&str]) -> PathBuf {
        let patches = package.join("patches");
        let mut args = vec![
            "--package".into(),
            package.display().to_string(),
            "--out".into(),
            patches.display().to_string(),
        ];
        args.extend(extra.iter().map(|item| (*item).to_string()));
        let envelope = generate::generate(&Flags::parse(&args));
        assert!(envelope.ok, "{}", envelope.summary);
        patches
    }

    fn run_with(package: &Path, patches: &Path, out: &Path, extra: &[&str]) -> Envelope {
        let mut args = vec![
            "--package".into(),
            package.display().to_string(),
            "--patches".into(),
            patches.display().to_string(),
            "--out".into(),
            out.display().to_string(),
            // Windows runners start python while the rest of the suite is also
            // spawning it. 10s was inside that cold start, so the baseline was
            // reported as timed out and the run never reached "No line map".
            "--timeout-ms".into(),
            "60000".into(),
        ];
        args.extend(extra.iter().map(|arg| (*arg).to_string()));
        run(&Flags::parse(&args))
    }

    fn parsed(envelope: &Envelope) -> Value {
        json::parse(&envelope.render("")).unwrap()
    }

    fn assert_no_kill_count(envelope: &Envelope) {
        assert!(!envelope.ok);
        assert!(!envelope.summary.contains("killed"), "{}", envelope.summary);
        assert!(!envelope.next.contains("killed"), "{}", envelope.next);
        let value = parsed(envelope);
        assert!(value.get("counts").is_none());
        assert!(value.get("killed").is_none());
        assert!(value.get("kills").is_none());
    }

    #[test]
    fn discovery_names_a_suite_without_launching_it() {
        let package = temp("discover");
        fs::write(package.join("pom.xml"), "<project/>").unwrap();
        assert_eq!(discover(&package).unwrap(), "mvn -B test");
        fs::write(package.join("go.mod"), "module example\n").unwrap();
        assert_eq!(discover(&package).unwrap(), "go test ./...");
        let _ = fs::remove_dir_all(&package);
    }

    /// Brownfield A/B run, 2026-11-22: sqlglot has a pyproject.toml (no pytest config) and unittest
    /// tests, and every mutant failed on `python3 -m pytest` with pytest not installed.
    #[test]
    fn unittest_files_recurse_into_test_packages_like_discover() {
        let package = temp("unittest-subpackages");
        for (rel, body) in [
            ("tests/__init__.py", ""),
            ("tests/test_top.py", "import unittest\n"),
            ("tests/dialects/__init__.py", ""),
            ("tests/dialects/test_duckdb.py", "import unittest\n"),
            ("tests/fixtures/test_data.py", "x = 1\n"),
            ("tests/.hidden/__init__.py", ""),
            ("tests/.hidden/test_skip.py", "import unittest\n"),
        ] {
            let path = package.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        // fixtures/ has no __init__.py, so discover does not enter it; neither does a hidden folder.
        assert_eq!(
            unittest_files(&package, None),
            vec![
                "tests/dialects/test_duckdb.py".to_string(),
                "tests/test_top.py".to_string()
            ]
        );
        assert_eq!(
            unittest_files(&package, Some("tests")),
            vec![
                "tests/dialects/test_duckdb.py".to_string(),
                "tests/test_top.py".to_string()
            ]
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_pyproject_alone_does_not_mean_pytest() {
        let root = temp("discover-pyproject");
        let cases: [(&[(&str, &str)], &str); 6] = [
            (
                &[
                    ("pyproject.toml", "[project]\nname = \"ex\"\n"),
                    ("tests/test_widget.py", ""),
                ],
                "python3 -m unittest discover",
            ),
            (
                &[
                    ("pyproject.toml", "[project]\nname = \"ex\"\n"),
                    ("test_widget.py", ""),
                ],
                "python3 -m unittest discover",
            ),
            (
                &[
                    ("pyproject.toml", "[tool.pytest.ini_options]\n"),
                    ("tests/test_widget.py", ""),
                ],
                "python3 -m pytest",
            ),
            (
                &[
                    (
                        "pyproject.toml",
                        "[project.optional-dependencies]\ndev = [\"pytest\"]\n",
                    ),
                    ("tests/test_widget.py", ""),
                ],
                "python3 -m pytest",
            ),
            (
                &[
                    ("pyproject.toml", "[project]\n"),
                    ("setup.cfg", "[tool:pytest]\n"),
                    ("tests/test_widget.py", ""),
                ],
                "python3 -m pytest",
            ),
            (
                &[
                    ("pyproject.toml", "[project]\n"),
                    ("tests/conftest.py", ""),
                    ("tests/test_widget.py", ""),
                ],
                "python3 -m pytest",
            ),
        ];
        for (index, (files, command)) in cases.iter().enumerate() {
            let package = root.join(index.to_string());
            for (name, body) in files.iter() {
                let path = package.join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, body).unwrap();
            }
            assert_eq!(
                discover(&package).unwrap(),
                *command,
                "case {index}: {files:?}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discovery_names_each_marker_without_launching_it() {
        let root = temp("discover-markers");
        let cases = [
            ("go.mod", "module example\n", "go test ./..."),
            ("Cargo.toml", "[package]\nname = \"ex\"\n", "cargo test"),
            ("pom.xml", "<project/>", "mvn -B test"),
            (
                "package.json",
                "{\"scripts\":{\"test\":\"npm test\"}}\n",
                "npm test",
            ),
            ("package.json", "{}\n", "node --test"),
            ("pytest.ini", "[pytest]\n", "python3 -m pytest"),
            (
                "pyproject.toml",
                "[project]\nname = \"ex\"\n",
                "python3 -m pytest",
            ),
            ("Package.swift", "", "swift test"),
            ("App.sln", "", "dotnet test"),
            ("Demo.csproj", "", "dotnet test"),
            ("Lib.fsproj", "", "dotnet test"),
            ("Makefile", "test:\n\ttrue\n", "make test"),
            ("makefile", "test:\n\ttrue\n", "make test"),
            ("GNUmakefile", "test:\n\ttrue\n", "make test"),
            (".mocharc.json", "{}\n", "mocha"),
            (".mocharc.js", "", "mocha"),
            (".mocharc.cjs", "", "mocha"),
            (".mocharc.yml", "", "mocha"),
            (".mocharc.yaml", "", "mocha"),
            ("CMakeLists.txt", "", "ctest --output-on-failure"),
            ("test_widget.py", "", "python3 -m unittest discover"),
            ("tests/test_widget.py", "", "python3 -m unittest discover"),
            ("prog.cob", "", "cobc -xj"),
            ("prog.cbl", "", "cobc -xj"),
            ("prog.cobol", "", "cobc -xj"),
            ("widget.c", "", "make test"),
            ("widget.cc", "", "make test"),
            ("widget.cpp", "", "make test"),
            ("widget.h", "", "make test"),
            ("widget.hpp", "", "make test"),
            ("add.s", "", "make test"),
            ("add.S", "", "make test"),
            ("routine.asm", "", "make test"),
        ];
        for (index, (marker, body, command)) in cases.iter().enumerate() {
            let package = root.join(index.to_string());
            fs::create_dir_all(&package).unwrap();
            let path = package.join(marker);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, body).unwrap();
            let found = discover(&package).unwrap_or_else(|error| panic!("{marker}: {error}"));
            assert_eq!(found, *command, "{marker}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discovery_names_go_mod_ahead_of_a_makefile() {
        let package = temp("discover-go-make");
        fs::write(package.join("go.mod"), "module example\n").unwrap();
        fs::write(package.join("Makefile"), "test:\n\ttrue\n").unwrap();
        assert_eq!(discover(&package).unwrap(), "go test ./...");
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn discovery_names_invalid_package_json_does_not_fall_through() {
        let package = temp("discover-bad-json");
        fs::write(package.join("package.json"), "{\n").unwrap();
        fs::write(package.join("Makefile"), "test:\n\ttrue\n").unwrap();
        assert_eq!(
            discover(&package).unwrap_err(),
            "package.json is not valid JSON"
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[cfg(unix)]
    #[test]
    fn discovery_names_unmarked_layout_errors_without_launching() {
        let package = temp("discover-none");
        fs::write(package.join("README"), "no suite\n").unwrap();
        fs::write(package.join("src/widget.c"), "int x;\n").unwrap();
        fs::write(package.join("src/test_widget.py"), "").unwrap();
        fs::create_dir_all(package.join("tests/nested")).unwrap();
        fs::write(package.join("tests/nested/test_widget.py"), "").unwrap();
        fs::create_dir(package.join("widget.c")).unwrap();
        std::os::unix::fs::symlink(package.join("src/widget.c"), package.join("linked.c")).unwrap();
        std::os::unix::fs::symlink(
            package.join("src/test_widget.py"),
            package.join("tests/test_widget.py"),
        )
        .unwrap();
        assert_eq!(
            discover(&package).unwrap_err(),
            "This layout has no suite Probatio can see."
        );
        let outside = package.join("outside-tests");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("test_widget.py"), "").unwrap();
        let via = package.join("via");
        fs::create_dir(&via).unwrap();
        std::os::unix::fs::symlink(&outside, via.join("tests")).unwrap();
        assert_eq!(
            discover(&via).unwrap_err(),
            "This layout has no suite Probatio can see."
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn run_refuses_a_red_baseline_with_no_kill_count() {
        let package = temp("red");
        write_source(&package, one_and());
        let patches = generate_into(&package);
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &["--suite-command", "echo fail; exit 1"],
        );
        assert_no_kill_count(&envelope);
        assert!(envelope.summary.contains("already failing"));
        assert_eq!(
            parsed(&envelope)
                .get("suiteCommand")
                .and_then(Value::as_str),
            Some("echo fail; exit 1")
        );
        assert!(envelope.next.contains("echo fail; exit 1"));
        assert!(
            fs::read_dir(out.join("results")).is_err()
                || fs::read_dir(out.join("results")).unwrap().next().is_none()
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn run_refuses_a_missing_test_report() {
        let package = temp("noreport");
        write_source(&package, one_and());
        let patches = generate_into(&package);
        let out = package.join("out");
        let envelope = run_with(&package, &patches, &out, &["--suite-command", "exit 0"]);
        assert_no_kill_count(&envelope);
        assert!(
            envelope.summary.contains("test report"),
            "{}",
            envelope.summary
        );
        let empty = run_with(
            &package,
            &patches,
            &package.join("empty"),
            &[
                "--suite-command",
                "printf 'TAP version 13\\n# tests 0\\n# pass 0\\n# duration_ms 1\\n'",
            ],
        );
        assert_no_kill_count(&empty);
        assert!(empty.next.contains("counted 0 tests"), "{}", empty.next);
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn run_compile_failure_is_not_a_kill() {
        let package = temp("unviable");
        write_source(&package, one_and());
        let patches = generate_into(&package);
        let out = package.join("out");
        let script = "if grep -q '||' src/A.java; then echo 'src/A.java:2: error: cannot find symbol Widget' >&2; exit 1; else echo ok; fi";
        let envelope = run_with(&package, &patches, &out, &["--suite-command", script]);
        assert!(envelope.ok, "{}", envelope.summary);
        let value = parsed(&envelope);
        assert_eq!(
            value
                .get("counts")
                .and_then(|counts| counts.get("killed"))
                .and_then(Value::as_int),
            Some(0)
        );
        assert_eq!(
            value
                .get("counts")
                .and_then(|counts| counts.get("unviable"))
                .and_then(Value::as_int),
            Some(1)
        );
        let result = fs::read_dir(out.join("results"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let body = json::parse(&fs::read_to_string(result).unwrap()).unwrap();
        assert_eq!(
            body.get("outcome").and_then(Value::as_str),
            Some("unviable")
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn run_go_build_failure_is_not_a_kill() {
        let package = temp("gobuild");
        write_source(&package, one_and());
        let patches = generate_into(&package);
        let out = package.join("out");
        let script = "if grep -q '||' src/A.java; then printf '%s\\n' './src/A.java:3:6: undefined: nope' 'FAIL demo [build failed]' >&2; exit 1; else echo ok; fi";
        let envelope = run_with(&package, &patches, &out, &["--suite-command", script]);
        assert!(envelope.ok, "{}", envelope.summary);
        let value = parsed(&envelope);
        assert_eq!(
            value
                .get("counts")
                .and_then(|counts| counts.get("killed"))
                .and_then(Value::as_int),
            Some(0)
        );
        assert_eq!(
            value
                .get("counts")
                .and_then(|counts| counts.get("unviable"))
                .and_then(Value::as_int),
            Some(1)
        );
        let result = fs::read_dir(out.join("results"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let body = json::parse(&fs::read_to_string(result).unwrap()).unwrap();
        assert_eq!(
            body.get("outcome").and_then(Value::as_str),
            Some("unviable")
        );
        assert_ne!(body.get("outcome").and_then(Value::as_str), Some("killed"));
        let _ = fs::remove_dir_all(&package);
    }

    /// A large Rust workspace: a tree that does not build makes every mutant fail the same way, with an error
    /// that does not name the mutated file. That is a refusal, never a clean score, and the error
    /// results are removed so the same call scores them once the cause is fixed.
    #[test]
    fn a_tree_that_does_not_build_is_a_refusal_not_a_score() {
        let package = temp("broken-tree");
        write_source(&package, &many_ands(3));
        let patches = generate_into(&package);
        let out = package.join("out");
        let script = "if grep -q '||' src/A.java; then echo 'error: failed to find a workspace root' >&2; exit 101; else echo ok; fi";
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &["--suite-command", script, "--no-confirm"],
        );
        assert_no_kill_count(&envelope);
        assert!(
            envelope
                .summary
                .contains("errored before any test ran. This run is not a score."),
            "{}",
            envelope.summary
        );
        assert!(
            envelope.next.contains("failed to find a workspace root"),
            "{}",
            envelope.next
        );
        assert_eq!(
            fs::read_dir(out.join("results"))
                .map(|entries| entries.count())
                .unwrap_or(0),
            0
        );
        let _ = fs::remove_dir_all(&package);
    }

    /// A large Rust workspace: a Cargo workspace member as the package. The mutant tree holds the whole
    /// checkout, so the member finds its workspace root, and the suite runs in the member folder.
    #[test]
    fn a_workspace_member_builds_with_its_workspace() {
        if Command::new("cargo").arg("--version").output().is_err() {
            return;
        }
        let root = temp("workspace");
        fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/gate\"]\nresolver = \"2\"\n\n[workspace.package]\nedition = \"2021\"\n").unwrap();
        let member = root.join("crates/gate");
        fs::create_dir_all(member.join("src")).unwrap();
        fs::write(
            member.join("Cargo.toml"),
            "[package]\nname = \"gate\"\nversion = \"0.0.0\"\nedition.workspace = true\n",
        )
        .unwrap();
        fs::write(
            member.join("src/lib.rs"),
            "pub fn open(n: i32) -> bool {\n    n > 0\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn zero_stays_shut() {\n        assert!(!super::open(0));\n    }\n}\n",
        )
        .unwrap();
        fs::write(root.join(".gitignore"), "target/\nout/\n").unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["config", "user.email", "a@b.c"]);
        git(&root, &["config", "user.name", "a"]);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "init"]);
        let patches = generate_into(&member);
        let out = root.join("out");
        let envelope = run_with(&member, &patches, &out, &["--timeout-ms", "300000"]);
        assert!(envelope.ok, "{} {}", envelope.summary, envelope.next);
        let body = one_result(&out);
        assert_eq!(
            body.get("outcome").and_then(Value::as_str),
            Some("killed"),
            "{body:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn run_timeout_is_not_a_kill() {
        let package = temp("timeout");
        write_source(&package, one_and());
        let patches = generate_into(&package);
        let out = package.join("out");
        let script = "if grep -q '||' src/A.java; then sleep 30; else echo ok; fi";
        let args = vec![
            "--package".into(),
            package.display().to_string(),
            "--patches".into(),
            patches.display().to_string(),
            "--out".into(),
            out.display().to_string(),
            "--timeout-ms".into(),
            "2000".into(),
            "--suite-command".into(),
            script.into(),
        ];
        let started = std::time::Instant::now();
        let envelope = run(&Flags::parse(&args));
        // The mutant's suite sleeps 30 s: well under that means it was stopped at the deadline.
        // (8 s was exceeded twice on a loaded Windows machine running the whole suite at once.)
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "the suite process was still alive after the deadline: {:?}",
            started.elapsed()
        );
        assert!(envelope.ok, "{}", envelope.summary);
        let value = parsed(&envelope);
        assert_eq!(
            value
                .get("counts")
                .and_then(|counts| counts.get("killed"))
                .and_then(Value::as_int),
            Some(0)
        );
        assert_eq!(
            value
                .get("counts")
                .and_then(|counts| counts.get("timedOut"))
                .and_then(Value::as_int),
            Some(1)
        );
        let result = fs::read_dir(out.join("results"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let body = json::parse(&fs::read_to_string(&result).unwrap()).unwrap();
        assert_eq!(body.get("outcome").and_then(Value::as_str), Some("timeout"));
        let duration = body.get("durationMs").and_then(Value::as_int).unwrap() as u64;
        assert!(
            process::within_grace(Duration::from_millis(duration), Duration::from_millis(2000)),
            "{duration}"
        );
        drop(args);
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn run_caps_a_selection_over_thirty() {
        let package = temp("cap");
        write_source(&package, one_and());
        let patches = generate_into(&package);
        let tests = package.join("tests.txt");
        let names = (0..40)
            .map(|index| format!("test{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&tests, names).unwrap();
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                "echo ok",
                "--tests",
                &tests.display().to_string(),
            ],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        assert!(envelope.next.contains("capped"), "{}", envelope.next);
        let result = fs::read_dir(out.join("results"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let body = json::parse(&fs::read_to_string(result).unwrap()).unwrap();
        assert_eq!(
            body.get("selectionCapped").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(body.get("selectedCount").and_then(Value::as_int), Some(30));
        assert!(body
            .get("capNote")
            .and_then(Value::as_str)
            .unwrap()
            .contains("30"));
        let rendered = envelope.render("");
        assert!(!rendered.contains("test39"));
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn run_stops_an_unmapped_batch_before_the_first_mutant() {
        let package = temp("unmap");
        write_source(&package, &many_ands(31));
        let patches = generate_into(&package);
        let log = package.join("runs.log");
        let script = format!("echo ran >> '{}'; echo ok", log.display());
        let out = package.join("out");
        let started = std::time::Instant::now();
        let envelope = run_with(&package, &patches, &out, &["--suite-command", &script]);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "baseline took {:?}",
            started.elapsed()
        );
        assert_no_kill_count(&envelope);
        assert!(
            envelope.summary.contains("No line map"),
            "{}",
            envelope.summary
        );
        assert!(envelope.summary.contains("31"), "{}", envelope.summary);
        assert!(envelope.next.contains("not-started.txt"));
        assert!(envelope.next.contains(&script), "{}", envelope.next);
        assert_eq!(
            parsed(&envelope)
                .get("suiteCommand")
                .and_then(Value::as_str),
            Some(script.as_str())
        );
        assert!(!envelope.render("").contains("\"notStarted\""));
        let ids = fs::read_to_string(out.join("not-started.txt")).unwrap();
        assert_eq!(ids.lines().count(), 31);
        assert!(fs::read_dir(out.join("results")).is_err());
        let ran = fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(ran.lines().count(), 1, "a mutant ran: {ran}");
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_line_map_lets_a_large_batch_start() {
        let package = temp("mapped");
        write_source(&package, &many_ands(31));
        let patches = generate_into(&package);
        let map = package.join("lines.json");
        fs::write(&map, "{\"lines\":[1]}\n").unwrap();
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                "echo ok",
                "--line-map",
                &map.display().to_string(),
            ],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        assert_eq!(fs::read_dir(out.join("results")).unwrap().count(), 31);
        assert!(
            envelope.next.contains("did not choose tests"),
            "{}",
            envelope.next
        );
        assert!(envelope.next.contains("tally"), "{}", envelope.next);
        assert_eq!(
            parsed(&envelope)
                .get("suiteCommand")
                .and_then(Value::as_str),
            Some("echo ok")
        );
        let argv = parsed(&envelope)
            .get("nextCall")
            .and_then(|call| call.get("argv"))
            .cloned();
        let argv = match argv {
            Some(Value::Array(items)) => items,
            other => panic!("missing nextCall argv: {other:?}"),
        };
        assert!(argv.iter().any(|item| item.as_str() == Some("tally")));
        assert!(!out.join("not-started.txt").exists());
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn confirm_count_mismatch_writes_no_result_and_a_match_scores_the_batch() {
        let package = temp("confirm");
        write_source(&package, &many_ands(31));
        let patches = generate_into(&package);
        let map = package.join("lines.json");
        fs::write(&map, "{\"lines\":[1]}\n").unwrap();
        let map_arg = map.display().to_string();
        let refused = package.join("refused");
        let wrong = run_with(
            &package,
            &patches,
            &refused,
            &[
                "--suite-command",
                "echo ok",
                "--line-map",
                &map_arg,
                "--confirm-count",
                "30",
            ],
        );
        assert_no_kill_count(&wrong);
        assert!(wrong.next.contains("31"), "{}", wrong.next);
        assert!(wrong.next.contains("echo ok"), "{}", wrong.next);
        assert!(fs::read_dir(refused.join("results")).is_err());
        let out = package.join("out");
        let all = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                "echo ok",
                "--line-map",
                &map_arg,
                "--confirm-count",
                "31",
            ],
        );
        assert!(all.ok, "{}", all.summary);
        assert!(
            all.next_call
                .as_ref()
                .is_some_and(|argv| argv.iter().any(|item| item == "tally")),
            "{}",
            all.next
        );
        assert_eq!(fs::read_dir(out.join("results")).unwrap().count(), 31);
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn project_file_suite_loses_to_the_flag_and_invalid_json_refuses() {
        let package = temp("projfile");
        fs::write(package.join("package.json"), "{}\n").unwrap();
        fs::write(
            package.join(".probatio.json"),
            "{\n  \"suiteCommand\": \"echo from-file\",\n  \"env\": {\"A\": \"1\"},\n  \"testLine\": \"x\",\n  \"passLine\": \"y\"\n}\n",
        )
        .unwrap();
        let bare = Flags::parse(&[]);
        assert_eq!(suite_command(&bare, &package).unwrap(), "echo from-file");
        let flagged = Flags::parse(&["--suite-command".into(), "echo from-flag".into()]);
        assert_eq!(suite_command(&flagged, &package).unwrap(), "echo from-flag");
        fs::write(package.join(".probatio.json"), "{\"suiteCommand\":\"\"}\n").unwrap();
        assert_eq!(suite_command(&bare, &package).unwrap(), "node --test");
        fs::write(package.join(".probatio.json"), "{\"env\":[]}\n").unwrap();
        let env_err = suite_command(&bare, &package).unwrap_err();
        assert!(env_err.contains("env must be an object"), "{env_err}");
        fs::write(package.join(".probatio.json"), "{\n").unwrap();
        let err = suite_command(&bare, &package).unwrap_err();
        assert!(err.contains("not valid JSON"), "{err}");
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_test_token_runs_the_names_and_a_metacharacter_starts_nothing() {
        let package = temp("tokens");
        write_source(&package, one_and());
        let patches = generate_into(&package);
        let tests = package.join("tests.txt");
        fs::write(&tests, "Foo\nBar\n").unwrap();
        let log = package.join("ran.log");
        let command = format!(
            "printf '%s\\n' {{tests}} >> '{}'; printf '%s\\n' {{tests}}",
            log.display()
        );
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                &command,
                "--tests",
                &tests.display().to_string(),
            ],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        assert!(!envelope.next.contains("ran whole"), "{}", envelope.next);
        let ran = fs::read_to_string(&log).unwrap();
        assert!(ran.contains("Foo"), "{ran}");
        assert!(ran.contains("Bar"), "{ran}");
        let comma_log = package.join("comma.log");
        let comma = format!(
            "printf '%s\\n' {{tests,}} >> '{}'; echo reported",
            comma_log.display()
        );
        let comma_out = package.join("comma-out");
        let comma_envelope = run_with(
            &package,
            &patches,
            &comma_out,
            &[
                "--suite-command",
                &comma,
                "--tests",
                &tests.display().to_string(),
            ],
        );
        assert!(comma_envelope.ok, "{}", comma_envelope.summary);
        assert!(fs::read_to_string(&comma_log).unwrap().contains("Foo,Bar"));
        let whole = run_with(
            &package,
            &patches,
            &package.join("whole"),
            &["--suite-command", "echo ok"],
        );
        assert!(
            whole.next.contains("The suite ran whole."),
            "{}",
            whole.next
        );
        fs::write(&tests, "a'b\n").unwrap();
        let bad_out = package.join("bad");
        let bad = run_with(
            &package,
            &patches,
            &bad_out,
            &[
                "--suite-command",
                &command,
                "--tests",
                &tests.display().to_string(),
            ],
        );
        assert_no_kill_count(&bad);
        assert!(bad.summary.contains("a'b"), "{}", bad.summary);
        assert!(fs::read_dir(bad_out.join("results")).is_err());
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn resume_skips_a_finished_mutant_and_a_green_baseline() {
        let package = temp("resume");
        write_source(&package, one_and());
        let patches = generate_into(&package);
        let out = package.join("out");
        let log = package.join("runs.log");
        let script = format!("echo ran >> '{}'; echo ok", log.display());
        let first = run_with(&package, &patches, &out, &["--suite-command", &script]);
        assert!(first.ok, "{}", first.summary);
        // The scratch-tree baseline and the mutant (no redundant live-worktree baseline).
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 2);
        let second = run_with(&package, &patches, &out, &["--suite-command", &script]);
        assert!(second.ok, "{}", second.summary);
        assert_eq!(
            fs::read_to_string(&log).unwrap().lines().count(),
            2,
            "resume ran the suite again"
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn run_removes_a_leftover_worktree_before_the_mutant() {
        let package = temp("wt");
        write_source(&package, one_and());
        git(&package, &["init"]);
        git(&package, &["add", "src/A.java"]);
        git_commit(&package, &["commit", "-m", "init"]);
        let patches = generate_into(&package);
        let out = package.join("out");
        fs::create_dir_all(&out).unwrap();
        let run_id = worktree::run_id_for(&out);
        let dest = worktree::worktree_dest(&run_id);
        let _ = fs::remove_dir_all(&dest);
        git(
            &package,
            &[
                "worktree",
                "add",
                "--detach",
                &dest.display().to_string(),
                "HEAD",
            ],
        );
        fs::write(dest.join("LEFTOVER"), "stale\n").unwrap();
        assert!(dest.join("LEFTOVER").exists());
        let envelope = run_with(&package, &patches, &out, &["--suite-command", "echo ok"]);
        assert!(envelope.ok, "{}", envelope.summary);
        assert!(!dest.join("LEFTOVER").exists());
        assert!(!dest.exists());
        let source = fs::read_to_string(package.join("src/A.java")).unwrap();
        assert!(source.contains("&&"), "{source}");
        assert!(!source.contains("||"));
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn run_scores_the_uncommitted_line() {
        let package = temp("dirty");
        write_source(&package, one_and());
        git(&package, &["init"]);
        git(&package, &["add", "src/A.java"]);
        git_commit(&package, &["commit", "-m", "init"]);
        let dirty = "class A {\n  boolean f(boolean a, boolean b) { return a && b && c; } // UNCOMMITTED\n}\n";
        write_source(&package, dirty);
        let committed = generate_with(&package, &[]);
        let committed_count =
            match json::parse(&fs::read_to_string(committed.join("mutants.json")).unwrap())
                .unwrap()
                .get("mutants")
            {
                Some(Value::Array(items)) => items.len(),
                _ => 0,
            };
        assert_eq!(
            committed_count, 1,
            "generate reads the commit unless --working-tree is set"
        );
        let patches = generate_with(&package, &["--working-tree"]);
        let listed =
            json::parse(&fs::read_to_string(patches.join("mutants.json")).unwrap()).unwrap();
        let count = match listed.get("mutants") {
            Some(Value::Array(items)) => items.len(),
            _ => 0,
        };
        assert_eq!(
            count, 2,
            "generate --working-tree should see both && operators"
        );
        let out = package.join("out");
        let script = "grep -q UNCOMMITTED src/A.java && echo ok";
        let envelope = run_with(&package, &patches, &out, &["--suite-command", script]);
        assert!(envelope.ok, "{}", envelope.summary);
        let value = parsed(&envelope);
        assert_eq!(
            value
                .get("counts")
                .and_then(|counts| counts.get("killed"))
                .and_then(Value::as_int),
            Some(0)
        );
        assert_eq!(
            value
                .get("counts")
                .and_then(|counts| counts.get("errored"))
                .and_then(Value::as_int),
            Some(0)
        );
        assert_eq!(
            value
                .get("counts")
                .and_then(|counts| counts.get("survived"))
                .and_then(Value::as_int),
            Some(2)
        );
        for entry in fs::read_dir(out.join("results")).unwrap() {
            let body = json::parse(&fs::read_to_string(entry.unwrap().path()).unwrap()).unwrap();
            assert_eq!(
                body.get("outcome").and_then(Value::as_str),
                Some("survived")
            );
        }
        let source = fs::read_to_string(package.join("src/A.java")).unwrap();
        assert!(source.contains("UNCOMMITTED"), "{source}");
        assert!(source.contains("&& c"), "{source}");
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn package_json_scripts_test_is_the_suite_and_invalid_json_refuses() {
        let package = temp("nodetest");
        fs::write(
            package.join("package.json"),
            "{\"scripts\":{\"test\":\"echo from-script\",\"lint\":\"nope\"}}\n",
        )
        .unwrap();
        assert_eq!(discover(&package).unwrap(), "echo from-script");
        fs::write(
            package.join("package.json"),
            "{\"scripts\":{\"test\":\"  \"}}\n",
        )
        .unwrap();
        assert_eq!(discover(&package).unwrap(), "node --test");
        fs::write(package.join("package.json"), "{\"scripts\":{\"test\":1}}\n").unwrap();
        assert_eq!(discover(&package).unwrap(), "node --test");
        fs::write(package.join("package.json"), "{}\n").unwrap();
        assert_eq!(discover(&package).unwrap(), "node --test");
        fs::write(package.join("package.json"), "{\n").unwrap();
        let err = discover(&package).unwrap_err();
        assert!(err.contains("package.json"), "{err}");
        assert!(err.contains("not valid JSON"), "{err}");
        assert!(!err.contains("node --test"), "{err}");
        let flagged = Flags::parse(&["--suite-command".into(), "echo from-flag".into()]);
        assert_eq!(suite_command(&flagged, &package).unwrap(), "echo from-flag");
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_changed_suite_template_reruns_the_baseline() {
        let package = temp("template");
        write_source(&package, one_and());
        let patches = generate_into(&package);
        let out = package.join("out");
        let first = run_with(&package, &patches, &out, &["--suite-command", "echo ok"]);
        assert!(first.ok, "{}", first.summary);
        let saved = json::parse(&fs::read_to_string(out.join("baseline.json")).unwrap()).unwrap();
        assert_eq!(
            saved.get("command").and_then(Value::as_str),
            Some("echo ok")
        );
        let second = run_with(
            &package,
            &patches,
            &out,
            &["--suite-command", "echo fail; exit 1"],
        );
        assert_no_kill_count(&second);
        assert!(
            second.summary.contains("already failing"),
            "{}",
            second.summary
        );
        let saved = json::parse(&fs::read_to_string(out.join("baseline.json")).unwrap()).unwrap();
        assert_eq!(
            saved.get("command").and_then(Value::as_str),
            Some("echo fail; exit 1")
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_files_map_records_the_spawned_command_and_skips_an_uncovered_line() {
        let package = temp("filesmap");
        let source = many_ands(2);
        write_source(&package, &source);
        let patches = generate_into(&package);
        let listed =
            json::parse(&fs::read_to_string(patches.join("mutants.json")).unwrap()).unwrap();
        let items = match listed.get("mutants") {
            Some(Value::Array(items)) => items.clone(),
            other => panic!("mutants was {other:?}"),
        };
        let mut lines = Vec::new();
        for item in &items {
            let start = item.get("start").and_then(Value::as_int).unwrap() as usize;
            lines.push(decide::line_at(&source, start));
        }
        let covered = *lines.iter().min().unwrap();
        assert!(lines.iter().any(|line| *line != covered));
        let map = package.join("map.json");
        fs::write(
            &map,
            format!(
                r#"{{"files":{{"src/A.java":[{{"start":{covered},"end":{covered},"tests":["FooTest"]}}]}}}}"#
            ),
        )
        .unwrap();
        let tests = package.join("tests.txt");
        fs::write(&tests, "Bar\n").unwrap();
        let log = package.join("ran.log");
        let command = format!(
            "printf '%s\\n' {{tests}} >> '{}'; printf '%s\\n' {{tests}}",
            log.display()
        );
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                &command,
                "--line-map",
                &map.display().to_string(),
                "--tests",
                &tests.display().to_string(),
            ],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        assert!(
            envelope.next.contains("The line map named tests."),
            "{}",
            envelope.next
        );
        assert!(
            !envelope.next.contains("did not choose tests"),
            "{}",
            envelope.next
        );
        let baseline =
            json::parse(&fs::read_to_string(out.join("baseline.json")).unwrap()).unwrap();
        assert_eq!(
            baseline.get("command").and_then(Value::as_str),
            Some(command.as_str())
        );
        let mut spawned = 0usize;
        let mut uncovered = 0usize;
        for entry in fs::read_dir(out.join("results")).unwrap() {
            let body = json::parse(&fs::read_to_string(entry.unwrap().path()).unwrap()).unwrap();
            match body.get("command").and_then(Value::as_str) {
                Some(rendered) => {
                    assert!(rendered.contains("FooTest"), "{rendered}");
                    assert!(!rendered.contains("Bar"), "{rendered}");
                    spawned += 1;
                }
                None => {
                    assert_eq!(
                        body.get("outcome").and_then(Value::as_str),
                        Some("no coverage")
                    );
                    uncovered += 1;
                }
            }
        }
        assert!(spawned >= 1);
        assert!(uncovered >= 1);
        // The scratch-tree baseline and each spawned mutant.
        assert_eq!(
            fs::read_to_string(&log).unwrap().lines().count(),
            spawned + 1
        );
        let stopped = package.join("stopped");
        let refusal = run_with(
            &package,
            &patches,
            &stopped,
            &[
                "--suite-command",
                "echo ok",
                "--line-map",
                &map.display().to_string(),
            ],
        );
        assert_no_kill_count(&refusal);
        assert!(refusal.next.contains("{tests}"), "{}", refusal.next);
        assert!(fs::read_dir(stopped.join("results")).is_err());
        let bad_map = package.join("bad-map.json");
        fs::write(
            &bad_map,
            format!(r#"{{"files":{{"src/A.java":[{{"start":{covered},"end":{covered},"tests":["a'b"]}}]}}}}"#),
        )
        .unwrap();
        let bad_out = package.join("bad");
        let bad = run_with(
            &package,
            &patches,
            &bad_out,
            &[
                "--suite-command",
                &command,
                "--line-map",
                &bad_map.display().to_string(),
            ],
        );
        assert_no_kill_count(&bad);
        assert!(bad.summary.contains("a'b"), "{}", bad.summary);
        assert!(fs::read_dir(bad_out.join("results")).is_err());
        let unnamed = run_with(
            &package,
            &patches,
            &package.join("unnamed"),
            &["--suite-command", &command],
        );
        assert_no_kill_count(&unnamed);
        assert!(
            unnamed.summary.contains("asks for test names"),
            "{}",
            unnamed.summary
        );
        assert!(!log.exists() || fs::read_to_string(&log).unwrap().lines().count() == spawned + 1);
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn python_commands_are_recognized_only_when_they_are_the_discovery_strings() {
        assert_eq!(python_kind("python3 -m pytest"), Some(PythonKind::Pytest));
        assert_eq!(
            python_kind("python3 -m pytest {tests}"),
            Some(PythonKind::Pytest)
        );
        assert_eq!(
            python_kind("python3 -m unittest discover"),
            Some(PythonKind::Unittest)
        );
        assert_eq!(
            python_kind("python3 -m unittest discover {tests,}"),
            Some(PythonKind::Unittest)
        );
        assert_eq!(python_kind(".venv/bin/pytest"), Some(PythonKind::Pytest));
        assert_eq!(
            python_kind("python3 -m pytest -q"),
            Some(PythonKind::Pytest)
        );
        assert_eq!(python_kind("make test"), None);
        let quiet = parse_python("python3 -m pytest -q {tests}").unwrap();
        assert_eq!(quiet.extra, vec!["-q".to_string()]);
        let limited = parse_python("python3 -m unittest discover -s tests").unwrap();
        assert_eq!(limited.start_dir.as_deref(), Some("tests"));
        assert!(parse_python("python3 -m unittest tests.test_gate").is_none());
    }

    fn py_package(name: &str, gate: &str, methods: &str) -> crate::testdir::TempDir {
        let package = temp(name);
        fs::write(package.join("src/gate.py"), gate).unwrap();
        fs::create_dir_all(package.join("tests")).unwrap();
        fs::write(package.join("tests/__init__.py"), "").unwrap();
        let body = format!(
            "import sys\nfrom pathlib import Path\nsys.path.insert(0, str(Path(__file__).resolve().parents[1] / \"src\"))\nimport unittest\nimport gate\n\nclass GateTests(unittest.TestCase):\n{methods}\n"
        );
        fs::write(package.join("tests/test_gate.py"), body).unwrap();
        package
    }

    fn hand_mutant(package: &Path, original: &str, replacement: &str) -> PathBuf {
        let text = fs::read_to_string(package.join("src/gate.py")).unwrap();
        let start = text.find(original).unwrap();
        let patches = package.join("patches");
        fs::create_dir_all(&patches).unwrap();
        let body = format!(
            "{{\"mutants\":[{{\"id\":\"mhand\",\"file\":\"src/gate.py\",\"start\":{start},\"end\":{},\"original\":{},\"replacement\":{}}}]}}\n",
            start + original.len(),
            json_string(original),
            json_string(replacement),
        );
        fs::write(patches.join("mutants.json"), body).unwrap();
        patches
    }

    #[test]
    fn a_kill_name_is_relative_to_the_worktree() {
        let root = Path::new("/tmp/probatio-abc-0");
        let names = vec![
            "/tmp/probatio-abc-0/test/a.test.js::adds".to_string(),
            "file:///tmp/probatio-abc-0/test/b.test.js::subtracts".to_string(),
            "tests/test_gate.py::test_zero".to_string(),
        ];
        assert_eq!(
            relative_names(&names, root),
            [
                "test/a.test.js::adds",
                "test/b.test.js::subtracts",
                "tests/test_gate.py::test_zero"
            ]
        );
        if cfg!(windows) {
            let names = vec!["c:/Temp/probatio-abc-0/test/a.test.js::adds".to_string()];
            assert_eq!(
                relative_names(&names, Path::new(r"C:\Temp\probatio-abc-0")),
                ["test/a.test.js::adds"]
            );
        }
    }

    /// A Rust kill names the failing test from libtest's output, without `cargo llvm-cov`, and the
    /// confirm reruns only that test.
    #[test]
    fn a_rust_kill_names_its_test() {
        if Command::new("cargo").arg("--version").output().is_err() {
            return;
        }
        let package = temp("cargo-named");
        fs::write(package.join("Cargo.toml"), "[package]\nname = \"gate\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[dependencies]\n").unwrap();
        fs::write(
            package.join("src/lib.rs"),
            "pub fn open(n: i32) -> bool {\n    n > 0\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn zero_stays_shut() {\n        assert!(!super::open(0));\n    }\n}\n",
        )
        .unwrap();
        let patches = generate_into(&package);
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &["--suite-command", "cargo test", "--timeout-ms", "300000"],
        );
        assert!(envelope.ok, "{} {}", envelope.summary, envelope.next);
        let body = one_result(&out);
        assert_eq!(
            body.get("outcome").and_then(Value::as_str),
            Some("killed"),
            "{body:?}"
        );
        assert_eq!(
            json::stringify_compact(body.get("killedBy").unwrap_or(&Value::Null)),
            r#"["tests::zero_stays_shut"]"#
        );
        let _ = fs::remove_dir_all(&package);
    }

    /// A mutant never builds into the user's target directory, even when one is set in the
    /// environment, in `.probatio.json`, or as `--target-dir` in the suite command.
    #[test]
    fn a_mutant_build_never_shares_the_users_target_directory() {
        let package = temp("target-env");
        write_source(&package, one_and());
        let patches = generate_into(&package);
        let out = package.join("out");
        let seen = package
            .join("seen.txt")
            .display()
            .to_string()
            .replace('\\', "/");
        fs::write(
            package.join(".probatio.json"),
            "{\"env\":{\"CARGO_TARGET_DIR\":\"/user/target\"}}\n",
        )
        .unwrap();
        let script = format!(
            "printf '%s|%s\\n' \"$CARGO_TARGET_DIR\" --target-dir='/user/x' >> '{seen}'; echo ok"
        );
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &["--suite-command", &script, "--no-confirm"],
        );
        assert!(envelope.ok, "{} {}", envelope.summary, envelope.next);
        let text = fs::read_to_string(package.join("seen.txt")).unwrap_or_default();
        // Both the scratch baseline and every mutant run inside the slot's isolated target dir
        // and never write into the user's target directory (`/user/`).
        let slot = crate::slots::cache_root().join(crate::slots::key_for(&package));
        let slot = slot.display().to_string().replace('\\', "/");
        assert!(text.lines().count() >= 2, "{text}");
        for line in text.lines() {
            let norm = line.replace('\\', "/");
            let (env_dir, flag) = norm.split_once('|').unwrap_or_default();
            assert!(
                env_dir.starts_with(&slot) && env_dir.ends_with("/b"),
                "{norm} {slot}"
            );
            assert_eq!(flag, format!("--target-dir={env_dir}"), "{norm}");
        }
        assert!(!text.contains("/user/"), "{text}");
        let recorded = one_result(&out);
        let command = recorded
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(
            !command.contains("/user/x") && command.contains("--target-dir="),
            "the result records the command as run: {command}"
        );
        let _ = fs::remove_dir_all(&package);
    }

    /// The mutant tree holds what git tracks, not ignored files. A suite that needs an ignored
    /// file fails there with no mutant applied; that stops the run before any mutant is scored
    /// (every mutant would read as killed), and `.probatio.json` `copy` brings the file along.
    #[test]
    fn a_tree_that_fails_unmutated_stops_the_run_and_copy_fixes_it() {
        let package = temp("tree-check");
        write_source(&package, one_and());
        fs::write(package.join(".gitignore"), "fixture.txt\npatches/\nout*/\n").unwrap();
        fs::write(package.join("fixture.txt"), "needed\n").unwrap();
        git(&package, &["init", "-q"]);
        git(&package, &["add", "src/A.java", ".gitignore"]);
        git_commit(&package, &["commit", "-q", "-m", "init"]);
        let patches = generate_into(&package);
        let suite = "test -f fixture.txt || exit 1; echo ok";
        let refused = run_with(
            &package,
            &patches,
            &package.join("out1"),
            &["--suite-command", suite, "--no-confirm"],
        );
        assert!(!refused.ok, "{}", refused.summary);
        assert!(
            refused.summary.contains("fails in the mutant tree"),
            "{}",
            refused.summary
        );
        assert!(refused.summary.contains("\"copy\""), "{}", refused.summary);
        assert_no_kill_count(&refused);
        assert!(
            fs::read_dir(package.join("out1/results"))
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(true),
            "a result was written"
        );
        fs::write(
            package.join(".probatio.json"),
            "{\"copy\":[\"fixture.txt\"]}\n",
        )
        .unwrap();
        let scored = run_with(
            &package,
            &patches,
            &package.join("out2"),
            &["--suite-command", suite, "--no-confirm"],
        );
        assert!(scored.ok, "{} {}", scored.summary, scored.next);
        assert_eq!(
            parsed(&scored)
                .get("counts")
                .and_then(|counts| counts.get("survived"))
                .and_then(Value::as_int),
            Some(1)
        );
        fs::write(
            package.join(".probatio.json"),
            "{\"copy\":[\"../outside\"]}\n",
        )
        .unwrap();
        let bad = run_with(
            &package,
            &patches,
            &package.join("out3"),
            &["--suite-command", suite],
        );
        assert!(
            !bad.ok && bad.summary.contains("must be a path inside the package"),
            "{}",
            bad.summary
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_target_dir_flag_is_pointed_at_the_slot() {
        let dir = Path::new("/c/slot/target");
        assert_eq!(
            with_target_dir(r"cargo test --target-dir C:\x\t -p a", dir),
            "cargo test --target-dir '/c/slot/target' -p a"
        );
        assert_eq!(
            with_target_dir("cargo test --target-dir=\"a b\" && x", dir),
            "cargo test --target-dir='/c/slot/target' && x"
        );
        assert_eq!(
            with_target_dir("cargo test --target-directory x", dir),
            "cargo test --target-directory x"
        );
        assert_eq!(with_target_dir("cargo test", dir), "cargo test");
    }

    /// Windows linked no `node_modules` at all, so a Node suite in a worktree could not resolve its
    /// dependencies. It is a junction there now. Deleting the copy must not reach the package.
    #[test]
    fn node_modules_is_linked_into_a_copy_and_survives_its_removal() {
        let package = temp("nm-link");
        fs::create_dir_all(package.join("node_modules/dep")).unwrap();
        fs::write(
            package.join("node_modules/dep/index.js"),
            "module.exports = 1;\n",
        )
        .unwrap();
        let dest = temp("nm-link-dest");
        link_node_modules(&package, &dest).unwrap();
        assert_eq!(
            fs::read_to_string(dest.join("node_modules/dep/index.js")).unwrap(),
            "module.exports = 1;\n"
        );
        worktree::unlink_links(&dest);
        assert!(!dest.join("node_modules").exists());
        let _ = fs::remove_dir_all(&dest);
        assert!(
            package.join("node_modules/dep/index.js").is_file(),
            "the package node_modules was deleted"
        );
        let _ = fs::remove_dir_all(&package);
    }

    fn shell_python() -> String {
        bare_python("python3").replace('\\', "/")
    }

    #[test]
    fn the_store_placeholder_is_a_missing_tool_and_a_red_baseline_shows_its_output() {
        let stub = TimedRun {
            spawned: true,
            status: Some(9009),
            timed_out: false,
            duration: Duration::from_millis(5),
            stdout: String::new(),
            stderr: "Python was not found; run without arguments to install from the Microsoft Store, or disable this shortcut from Settings > Apps > Advanced app settings > App execution aliases.\n".into(),
            lock_wait: Duration::ZERO,
        };
        assert!(judge_python_baseline(&stub, false) == Baseline::MissingTool);
        let package = temp("red-tail");
        write_source(&package, one_and());
        let patches = generate_into(&package);
        let envelope = run_with(
            &package,
            &patches,
            &package.join("out"),
            &[
                "--suite-command",
                "echo first; echo ModuleNotFoundError: no module named gate >&2; exit 1",
            ],
        );
        assert_no_kill_count(&envelope);
        assert!(
            envelope
                .next
                .contains("Last output: ModuleNotFoundError: no module named gate"),
            "{}",
            envelope.next
        );
        assert_eq!(output_tail("a\n\nb\nc\nd\n", ""), "b | c | d");
        assert!(output_tail("", &"x".repeat(900)).chars().count() <= 303);
        let _ = fs::remove_dir_all(&package);
    }

    fn json_string(text: &str) -> String {
        json::stringify_compact(&Value::String(text.to_string()))
    }

    fn one_result(out: &Path) -> Value {
        let mut files = fs::read_dir(out.join("results"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        files.sort();
        assert_eq!(files.len(), 1, "{files:?}");
        json::parse(&fs::read_to_string(&files[0]).unwrap()).unwrap()
    }

    #[test]
    fn a_python_assertion_is_a_kill_and_the_name_stays_off_the_envelope() {
        let package = py_package(
            "py-kill",
            "def gate(n):\n    return n > 0\n",
            "    def test_zero(self):\n        self.assertFalse(gate.gate(0))\n    def test_one(self):\n        self.assertTrue(gate.gate(1))\n",
        );
        let patches = generate_into(&package);
        let out = package.join("out");
        let envelope = run_with(&package, &patches, &out, &[]);
        assert!(envelope.ok, "{}", envelope.summary);
        assert!(
            !envelope.render("").contains("killedBy"),
            "{}",
            envelope.render("")
        );
        assert!(
            !envelope.summary.contains("test_zero"),
            "{}",
            envelope.summary
        );
        let body = one_result(&out);
        assert_eq!(body.get("outcome").and_then(Value::as_str), Some("killed"));
        let names = match body.get("killedBy") {
            Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect::<Vec<_>>(),
            other => panic!("killedBy was {other:?}"),
        };
        assert!(
            names.iter().any(|name| name.contains("test_zero")),
            "{names:?}"
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_python_load_failure_does_not_build_and_a_value_error_is_a_kill() {
        let gate = "def gate(n):\n    return n > 0\n";
        let methods = "    def test_zero(self):\n        self.assertFalse(gate.gate(0))\n    def test_one(self):\n        self.assertTrue(gate.gate(1))\n";
        let package = py_package("py-load", gate, methods);
        let patches = hand_mutant(&package, "return n > 0", "return n >");
        let out = package.join("out");
        let envelope = run_with(&package, &patches, &out, &[]);
        assert!(envelope.ok, "{}", envelope.summary);
        assert!(
            envelope.summary.contains("did not build"),
            "{}",
            envelope.summary
        );
        assert_eq!(
            one_result(&out).get("outcome").and_then(Value::as_str),
            Some("unviable")
        );

        let value_patches = hand_mutant(&package, "return n > 0", "raise ValueError(\"boom\")");
        let value_out = package.join("value");
        let value = run_with(&package, &value_patches, &value_out, &[]);
        assert!(value.ok, "{}", value.summary);
        assert_eq!(
            one_result(&value_out)
                .get("outcome")
                .and_then(Value::as_str),
            Some("killed")
        );

        let shell_out = package.join("shell");
        let shell = run_with(
            &package,
            &value_patches,
            &shell_out,
            &[
                "--suite-command",
                &format!("{} -m unittest tests.test_gate", shell_python()),
            ],
        );
        assert!(shell.ok, "{}", shell.summary);
        assert_eq!(
            one_result(&shell_out)
                .get("outcome")
                .and_then(Value::as_str),
            Some("unviable")
        );
        let _ = fs::remove_dir_all(&package);
    }

    /// unittest has no coverage tool, so the reporter traces with the standard library and the
    /// baseline writes `<out>/lines.json`: more than 30 mutants run in one call, each with only
    /// the tests that ran its line, and a module-level line runs the whole suite.
    #[test]
    fn a_large_unittest_suite_writes_its_own_line_map_and_runs() {
        let mut expr = String::new();
        for index in 0..20 {
            if index > 0 {
                expr.push_str(" and ");
            }
            expr.push_str(&format!("n > {index}"));
        }
        let package = py_package(
            "py-large",
            &format!("LIMIT = 3 > 2\n\ndef gate(n):\n    return {expr}\n\ndef other(n):\n    return n < 0\n"),
            "    def test_high(self):\n        self.assertTrue(gate.gate(100))\n    def test_low(self):\n        self.assertFalse(gate.gate(-1))\n    def test_limit(self):\n        self.assertTrue(gate.LIMIT)\n",
        );
        let patches = generate_into(&package);
        let count = match json::parse(&fs::read_to_string(patches.join("mutants.json")).unwrap())
            .unwrap()
            .get("mutants")
        {
            Some(Value::Array(items)) => items.len(),
            other => panic!("mutants was {other:?}"),
        };
        assert!(count > 30, "{count}");
        let out = package.join("out");
        let envelope = run_with(&package, &patches, &out, &[]);
        assert!(envelope.ok, "{} {}", envelope.summary, envelope.next);
        assert!(out.join("lines.json").is_file());
        assert_eq!(fs::read_dir(out.join("results")).unwrap().count(), count);
        let text = fs::read_to_string(package.join("src/gate.py")).unwrap();
        let line_of = |needle: &str| decide::line_at(&text, text.find(needle).unwrap());
        let map = load_map_file(&out.join("lines.json"));
        assert!(
            matches!(map.line_hit("src/gate.py", line_of("LIMIT")), decide::LineHit::Listed(names) if names.is_empty())
        );
        let gate_names = map.names_for("src/gate.py", line_of("return n > 0"));
        assert!(
            gate_names
                .iter()
                .any(|name| name.ends_with("GateTests.test_high")),
            "{gate_names:?}"
        );
        assert!(
            !gate_names.iter().any(|name| name.ends_with("test_limit")),
            "{gate_names:?}"
        );
        assert!(matches!(
            map.line_hit("src/gate.py", line_of("return n < 0")),
            decide::LineHit::Dark
        ));
        let mut saw = (false, false, false);
        for entry in fs::read_dir(out.join("results")).unwrap() {
            let body = json::parse(&fs::read_to_string(entry.unwrap().path()).unwrap()).unwrap();
            let line = body.get("line").and_then(Value::as_int).unwrap_or(0) as usize;
            let command = body
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let outcome = body.get("outcome").and_then(Value::as_str).unwrap_or("");
            if line == line_of("LIMIT") {
                assert!(
                    !command.contains("GateTests"),
                    "a module line runs the whole suite: {command}"
                );
                saw.0 = true;
            } else if line == line_of("return n < 0") {
                assert_eq!(outcome, "no coverage");
                saw.1 = true;
            } else {
                assert!(
                    command.contains("GateTests.test_") && !command.contains("test_limit"),
                    "{command}"
                );
                saw.2 = true;
            }
        }
        assert!(saw.0 && saw.1 && saw.2, "{saw:?}");
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_unittest_line_map_selects_python_tests_and_a_caller_map_wins() {
        let gate = "def low(n):\n    return n > 0\n\ndef high(n):\n    return n > 10\n";
        let methods = "    def test_low(self):\n        self.assertFalse(gate.low(0))\n        self.assertTrue(gate.low(1))\n    def test_high(self):\n        self.assertFalse(gate.high(10))\n        self.assertTrue(gate.high(11))\n";
        let package = py_package("py-map", gate, methods);
        let text = fs::read_to_string(package.join("src/gate.py")).unwrap();
        let low_line = decide::line_at(&text, text.find("return n > 0").unwrap());
        let high_line = decide::line_at(&text, text.find("return n > 10").unwrap());
        let patches = generate_into(&package);
        let out = package.join("out");
        let envelope = run_with(&package, &patches, &out, &[]);
        assert!(envelope.ok, "{}", envelope.summary);
        let listed =
            json::parse(&fs::read_to_string(patches.join("mutants.json")).unwrap()).unwrap();
        let items = match listed.get("mutants") {
            Some(Value::Array(items)) => items.clone(),
            other => panic!("mutants was {other:?}"),
        };
        let mut saw_low = false;
        let mut saw_high = false;
        for item in &items {
            let id = item.get("id").and_then(Value::as_str).unwrap();
            let start = item.get("start").and_then(Value::as_int).unwrap() as usize;
            let line = decide::line_at(&text, start);
            let body = json::parse(
                &fs::read_to_string(out.join("results").join(format!("{id}.json"))).unwrap(),
            )
            .unwrap();
            let command = body.get("command").and_then(Value::as_str).unwrap_or("");
            // The baseline traced each test: a mutant runs only the test that ran its line.
            if line == low_line {
                assert!(
                    command.contains("GateTests.test_low") && !command.contains("test_high"),
                    "{command}"
                );
                saw_low = true;
            } else if line == high_line {
                assert!(
                    command.contains("GateTests.test_high") && !command.contains("test_low"),
                    "{command}"
                );
                saw_high = true;
            }
            assert_eq!(
                body.get("outcome").and_then(Value::as_str),
                Some("killed"),
                "{body:?}"
            );
        }
        assert!(saw_low && saw_high);

        let caller = package.join("caller.json");
        fs::write(&caller, "{\"files\":{}}\n").unwrap();
        let caller_out = package.join("caller");
        fs::create_dir_all(&caller_out).unwrap();
        fs::write(
            caller_out.join("coverage-raw.json"),
            format!(r#"{{"files":{{"src/gate.py":{{"{low_line}":["tests.test_gate.GateTests.test_low"]}}}}}}"#),
        )
        .unwrap();
        let kept = run_with(
            &package,
            &patches,
            &caller_out,
            &[
                "--suite-command",
                "python3 -m unittest discover",
                "--line-map",
                &caller.display().to_string(),
            ],
        );
        assert!(kept.ok, "{}", kept.summary);
        assert!(!caller_out.join("lines.json").exists());
        for entry in fs::read_dir(caller_out.join("results")).unwrap() {
            let body = json::parse(&fs::read_to_string(entry.unwrap().path()).unwrap()).unwrap();
            assert_eq!(
                body.get("outcome").and_then(Value::as_str),
                Some("no coverage")
            );
        }

        let named = package.join("named.json");
        fs::write(
            &named,
            format!(r#"{{"files":{{"src/gate.py":[{{"start":{low_line},"end":{low_line},"tests":["tests.test_gate.GateTests.test_low"]}}]}}}}"#),
        )
        .unwrap();
        let refused = run_with(
            &package,
            &patches,
            &package.join("refused"),
            &[
                "--suite-command",
                "python3 -m unittest discover",
                "--line-map",
                &named.display().to_string(),
            ],
        );
        assert_no_kill_count(&refused);
        assert!(
            refused.summary.contains("no {{tests}} token")
                || refused.summary.contains("no {tests} token"),
            "{}",
            refused.summary
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn pytest_coverage_writes_a_line_map_when_the_module_imports() {
        let pytest = Command::new(bare_python("python3"))
            .args(["-c", "import pytest, coverage"])
            .status();
        if !pytest.map(|status| status.success()).unwrap_or(false) {
            return;
        }
        let package = temp("py-cov");
        fs::write(package.join("pytest.ini"), "[pytest]\n").unwrap();
        fs::write(
            package.join("src/gate.py"),
            "def gate(n):\n    return n > 0\n",
        )
        .unwrap();
        fs::create_dir_all(package.join("tests")).unwrap();
        fs::write(
            package.join("tests/test_gate.py"),
            "import sys\nfrom pathlib import Path\nsys.path.insert(0, str(Path(__file__).resolve().parents[1] / \"src\"))\nimport gate\n\ndef test_zero():\n    assert gate.gate(0) is False\n\ndef test_one():\n    assert gate.gate(1) is True\n",
        )
        .unwrap();
        let patches = generate_into(&package);
        let out = package.join("out");
        let envelope = run_with(&package, &patches, &out, &[]);
        assert!(envelope.ok, "{}", envelope.summary);
        assert!(out.join("lines.json").is_file());
        let body = one_result(&out);
        assert_ne!(
            body.get("outcome").and_then(Value::as_str),
            Some("no coverage")
        );
        let command = body.get("command").and_then(Value::as_str).unwrap_or("");
        assert!(command.contains("test_"), "{command}");
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_tests_folder_without_init_kills_a_comparison() {
        let package = temp("py-widget");
        fs::write(
            package.join("src/widget.py"),
            "def gate(n):\n    return n > 0\n",
        )
        .unwrap();
        fs::create_dir_all(package.join("tests")).unwrap();
        fs::write(
            package.join("tests/test_widget.py"),
            "import sys\nfrom pathlib import Path\nsys.path.insert(0, str(Path(__file__).resolve().parents[1] / \"src\"))\nimport unittest\nimport widget\n\nclass WidgetTests(unittest.TestCase):\n    def test_zero(self):\n        self.assertFalse(widget.gate(0))\n    def test_one(self):\n        self.assertTrue(widget.gate(1))\n",
        )
        .unwrap();
        assert!(!package.join("tests/__init__.py").exists());
        let patches = generate_into(&package);
        let out = package.join("out");
        let envelope = run_with(&package, &patches, &out, &[]);
        assert!(envelope.ok, "{}", envelope.summary);
        assert_eq!(
            one_result(&out).get("outcome").and_then(Value::as_str),
            Some("killed")
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_go_profile_marks_a_dark_line_and_runs_a_hit_with_no_name() {
        let package = temp("goprofile");
        let source = many_ands(2);
        write_source(&package, &source);
        let patches = generate_into(&package);
        let listed =
            json::parse(&fs::read_to_string(patches.join("mutants.json")).unwrap()).unwrap();
        let items = match listed.get("mutants") {
            Some(Value::Array(items)) => items.clone(),
            other => panic!("mutants was {other:?}"),
        };
        let mut lines = Vec::new();
        for item in &items {
            let start = item.get("start").and_then(Value::as_int).unwrap() as usize;
            lines.push(decide::line_at(&source, start));
        }
        lines.sort();
        lines.dedup();
        assert!(lines.len() >= 2, "{lines:?}");
        let dark = lines[0];
        let hit = lines[1];
        let profile = format!(
            "mode: set\nsrc/A.java:{dark}.1,{dark}.8 1 0\nsrc/A.java:{hit}.1,{hit}.8 1 1\n"
        );
        let map = package.join("cover.out");
        fs::write(&map, profile).unwrap();
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                "echo ok",
                "--line-map",
                &map.display().to_string(),
            ],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        assert!(envelope.next.contains("error:"), "{}", envelope.next);
        let mut saw_dark = false;
        let mut saw_hit = false;
        for item in &items {
            let id = item.get("id").and_then(Value::as_str).unwrap();
            let start = item.get("start").and_then(Value::as_int).unwrap() as usize;
            let line = decide::line_at(&source, start);
            let body = json::parse(
                &fs::read_to_string(out.join("results").join(format!("{id}.json"))).unwrap(),
            )
            .unwrap();
            if line == dark {
                assert_eq!(
                    body.get("outcome").and_then(Value::as_str),
                    Some("no coverage")
                );
                assert!(body.get("command").is_none(), "{body:?}");
                saw_dark = true;
            }
            if line == hit {
                assert_eq!(body.get("command").and_then(Value::as_str), Some("echo ok"));
                saw_hit = true;
            }
        }
        assert!(saw_dark && saw_hit);
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn an_empty_test_list_runs_the_suite_and_a_missing_line_does_not() {
        let package = temp("empty-names");
        let source = many_ands(2);
        write_source(&package, &source);
        let patches = generate_into(&package);
        let listed =
            json::parse(&fs::read_to_string(patches.join("mutants.json")).unwrap()).unwrap();
        let items = match listed.get("mutants") {
            Some(Value::Array(items)) => items.clone(),
            other => panic!("mutants was {other:?}"),
        };
        let mut lines = Vec::new();
        for item in &items {
            let start = item.get("start").and_then(Value::as_int).unwrap() as usize;
            lines.push(decide::line_at(&source, start));
        }
        lines.sort();
        lines.dedup();
        let covered = lines[0];
        let map = package.join("map.json");
        fs::write(
            &map,
            format!(
                r#"{{"files":{{"src/A.java":[{{"start":{covered},"end":{covered},"tests":[]}}]}}}}"#
            ),
        )
        .unwrap();
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                "echo ok",
                "--line-map",
                &map.display().to_string(),
            ],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        let mut ran = 0usize;
        let mut dark = 0usize;
        for item in &items {
            let id = item.get("id").and_then(Value::as_str).unwrap();
            let start = item.get("start").and_then(Value::as_int).unwrap() as usize;
            let line = decide::line_at(&source, start);
            let body = json::parse(
                &fs::read_to_string(out.join("results").join(format!("{id}.json"))).unwrap(),
            )
            .unwrap();
            if line == covered {
                assert_eq!(body.get("command").and_then(Value::as_str), Some("echo ok"));
                ran += 1;
            } else {
                assert_eq!(
                    body.get("outcome").and_then(Value::as_str),
                    Some("no coverage")
                );
                assert!(body.get("command").is_none(), "{body:?}");
                dark += 1;
            }
        }
        assert!(ran >= 1 && dark >= 1);
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_pom_without_jacoco_does_not_create_lines_json() {
        let package = temp("pom");
        fs::write(
            package.join("pom.xml"),
            "<project><build></build></project>\n",
        )
        .unwrap();
        fs::create_dir_all(package.join("target/site/jacoco")).unwrap();
        fs::write(package.join("target/site/jacoco/jacoco.xml"), "<report/>\n").unwrap();
        let out = package.join("out");
        fs::create_dir_all(&out).unwrap();
        let collected = collect_java(&package, &out);
        assert!(
            matches!(collected, Collect::Empty(note, entry) if note.contains("did not write a coverage report") && entry.tool == "jacoco" && entry.status == ToolStatus::NotInstalled)
        );
        assert!(!out.join("lines.json").exists());
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn coverage_commands_match_the_discovery_shapes() {
        assert!(is_go_coverage("go test ./..."));
        assert!(!is_go_coverage("go test"));
        assert!(is_node_coverage("node --test"));
        assert!(!is_node_coverage("node --test --watch"));
        assert!(is_java_coverage("mvn -B test"));
        assert!(is_java_coverage("mvn -B test -Dtest={tests,}"));
        assert!(!is_java_coverage("mvn test"));
        assert!(is_rust_coverage("cargo test"));
        assert!(!is_rust_coverage("cargo test --offline"));
    }

    #[test]
    fn rust_coverage_stays_empty_when_llvm_cov_is_absent() {
        if tool_on_path("cargo-llvm-cov") {
            return;
        }
        let package = temp("llvm");
        fs::write(
            package.join("Cargo.toml"),
            "[package]\nname = \"t\"\nversion = \"0.0.0\"\n",
        )
        .unwrap();
        let out = package.join("out");
        fs::create_dir_all(&out).unwrap();
        let collected = collect_rust(&package, &out, Duration::from_secs(1), &[]);
        assert!(
            matches!(collected, Collect::Empty(note, entry) if note.contains("not on PATH") && entry.tool == "cargo-llvm-cov" && entry.status == ToolStatus::NotInstalled)
        );
        assert!(!out.join("lines.json").exists());
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn the_contract_names_the_discovery_markers() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        // The README points newcomers at docs/reference.md, which carries the discovery table.
        let readme = fs::read_to_string(root.join("docs/reference.md")).unwrap();
        let agents = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        for text in [&readme, &agents] {
            assert!(text.contains("Package.swift"), "{text}");
            assert!(text.contains(".csproj"));
            assert!(text.contains("Makefile"));
            assert!(text.contains("test_*.py"));
        }
    }

    fn git(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn git_commit(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .arg("-c")
            .arg("user.email=probatio@example.com")
            .arg("-c")
            .arg("user.name=probatio")
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn js_mutant(package: &Path, body: &str, original: &str, replacement: &str) -> PathBuf {
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(package.join("src/a.js"), body).unwrap();
        let start = body.find(original).unwrap();
        let patches = package.join("patches");
        fs::create_dir_all(&patches).unwrap();
        let listed = format!(
            "{{\"mutants\":[{{\"id\":\"m1\",\"file\":\"src/a.js\",\"start\":{start},\"end\":{},\"original\":{},\"replacement\":{}}}]}}\n",
            start + original.len(),
            json_string(original),
            json_string(replacement),
        );
        fs::write(patches.join("mutants.json"), listed).unwrap();
        patches
    }

    #[test]
    fn reverse_direction_puts_the_original_text_back() {
        let package = temp("reverse");
        let body = "return a || b;\n";
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(package.join("src/a.js"), body).unwrap();
        let start = body.find("||").unwrap();
        let patches = package.join("patches");
        fs::create_dir_all(&patches).unwrap();
        fs::write(
            patches.join("mutants.json"),
            format!(
                "{{\"mutants\":[{{\"id\":\"m1\",\"file\":\"src/a.js\",\"start\":{start},\"end\":{},\"original\":\"&&\",\"replacement\":\"||\"}}]}}\n",
                start + 2
            ),
        )
        .unwrap();
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                &format!("{} -c 'import pathlib,sys; t=pathlib.Path(\"src/a.js\").read_text(); print(\"ok\"); sys.exit(0 if \"||\" in t else 1)'", shell_python()),
                "--direction",
                "reverse",
                "--no-confirm",
            ],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        let body = one_result(&out);
        assert_eq!(body.get("outcome").and_then(Value::as_str), Some("killed"));
        assert_eq!(
            body.get("direction").and_then(Value::as_str),
            Some("reverse")
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn history_reuses_a_row_when_the_mutant_and_tests_are_unchanged() {
        let package = temp("history");
        let patches = js_mutant(&package, "return a && b;\n", "&&", "||");
        let first = package.join("first");
        let envelope = run_with(
            &package,
            &patches,
            &first,
            &["--suite-command", "echo ok", "--no-confirm"],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        assert!(first.join("history.json").is_file());
        let mut history =
            json::parse(&fs::read_to_string(first.join("history.json")).unwrap()).unwrap();
        if let Value::Object(entries) = &mut history {
            if let Some((_, Value::Array(items))) =
                entries.iter_mut().find(|(key, _)| key == "entries")
            {
                if let Some(Value::Object(row)) = items.first_mut() {
                    if let Some((_, outcome)) = row.iter_mut().find(|(key, _)| key == "outcome") {
                        *outcome = Value::String("killed".into());
                    }
                }
            }
        }
        fs::write(first.join("history.json"), json::stringify(&history)).unwrap();
        let second = package.join("second");
        let again = run_with(
            &package,
            &patches,
            &second,
            &[
                "--suite-command",
                "echo ok",
                "--no-confirm",
                "--history",
                &first.display().to_string(),
            ],
        );
        assert!(again.ok, "{}", again.summary);
        let body = one_result(&second);
        assert_eq!(body.get("outcome").and_then(Value::as_str), Some("killed"));
        assert_eq!(body.get("reused").and_then(Value::as_bool), Some(true));
        assert_eq!(body.get("durationMs").and_then(Value::as_int), Some(0));
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn affected_keeps_only_the_test_that_imports_the_file() {
        let package = temp("affected");
        fs::create_dir_all(package.join("src")).unwrap();
        fs::create_dir_all(package.join("tests")).unwrap();
        fs::write(package.join("src/calc.py"), "VALUE = 1\n").unwrap();
        fs::write(package.join("tests/test_calc.py"), "import calc\n").unwrap();
        fs::write(package.join("tests/test_other.py"), "import other\n").unwrap();
        let text = fs::read_to_string(package.join("src/calc.py")).unwrap();
        let start = text.find('1').unwrap();
        let patches = package.join("patches");
        fs::create_dir_all(&patches).unwrap();
        fs::write(
            patches.join("mutants.json"),
            format!(
                "{{\"mutants\":[{{\"id\":\"m1\",\"file\":\"src/calc.py\",\"start\":{start},\"end\":{},\"original\":\"1\",\"replacement\":\"0\"}}]}}\n",
                start + 1
            ),
        )
        .unwrap();
        fs::write(
            package.join("names.txt"),
            "tests/test_calc.py\ntests/test_other.py\n",
        )
        .unwrap();
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                "echo {tests}",
                "--tests",
                &package.join("names.txt").display().to_string(),
                "--affected",
                "--no-confirm",
            ],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        let body = one_result(&out);
        let command = body.get("command").and_then(Value::as_str).unwrap_or("");
        assert!(command.contains("test_calc.py"), "{command}");
        assert!(!command.contains("test_other.py"), "{command}");
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_failing_build_stops_the_baseline_and_a_mutant_that_no_longer_builds_is_unviable() {
        let package = temp("build");
        let patches = js_mutant(&package, "MARK\n", "MARK", "GONE");
        fs::write(
            package.join("build.sh"),
            "#!/bin/sh\ncase \"$(cat src/a.js)\" in *MARK*) exit 0 ;; *) exit 1 ;; esac\n",
        )
        .unwrap();
        let failed = package.join("failed");
        let stopped = run_with(
            &package,
            &patches,
            &failed,
            &[
                "--suite-command",
                "echo ok",
                "--build",
                "false",
                "--no-confirm",
            ],
        );
        assert!(!stopped.ok, "{}", stopped.summary);
        assert!(
            stopped.summary.contains("baseline build failed"),
            "{}",
            stopped.summary
        );
        assert!(
            fs::read_dir(failed.join("results")).is_err()
                || fs::read_dir(failed.join("results")).unwrap().count() == 0
        );
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                "echo ok",
                "--build",
                "sh build.sh",
                "--no-confirm",
            ],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        let body = one_result(&out);
        assert_eq!(
            body.get("outcome").and_then(Value::as_str),
            Some("unviable")
        );
        assert_eq!(body.get("cause").and_then(Value::as_str), Some("build"));
        let _ = fs::remove_dir_all(&package);
    }

    static UNSET_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn unset_removes_the_named_variable_before_the_suite() {
        let _guard = UNSET_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        std::env::set_var("PROBATIO_UNSET_PROBE", "1");
        let package = temp("unset");
        let patches = js_mutant(&package, "return 1;\n", "1", "0");
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                "test -z \"$PROBATIO_UNSET_PROBE\" && echo ok",
                "--unset",
                "PROBATIO_UNSET_PROBE",
                "--no-confirm",
            ],
        );
        std::env::remove_var("PROBATIO_UNSET_PROBE");
        assert!(envelope.ok, "{}", envelope.summary);
        assert_eq!(
            one_result(&out).get("outcome").and_then(Value::as_str),
            Some("survived")
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn agent_is_stored_on_the_result_and_a_bad_direction_is_refused() {
        let package = temp("agent");
        let patches = js_mutant(&package, "return 1;\n", "1", "0");
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                "echo ok",
                "--agent",
                "ada",
                "--no-confirm",
            ],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        assert_eq!(
            one_result(&out).get("agent").and_then(Value::as_str),
            Some("ada")
        );
        let refused = run_with(
            &package,
            &patches,
            &package.join("bad"),
            &["--suite-command", "echo ok", "--direction", "sideways"],
        );
        assert!(!refused.ok, "{}", refused.summary);
        assert!(
            refused.summary.contains("--direction"),
            "{}",
            refused.summary
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn repo_commit_and_tests_dir_change_the_run() {
        let package = temp("pins");
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(package.join("src/a.js"), "return 1;\n").unwrap();
        fs::write(package.join("pytest.ini"), "[pytest]\n").unwrap();
        let missing = run(&Flags::parse(&[
            "--package".into(),
            package.display().to_string(),
            "--patches".into(),
            package.display().to_string(),
            "--out".into(),
            package.join("out").display().to_string(),
            "--tests-dir".into(),
            "missing".into(),
        ]));
        assert!(!missing.ok, "{}", missing.summary);
        assert!(
            missing.summary.contains("no tests in missing"),
            "{}",
            missing.summary
        );
        let repo = package.join("not-a-repo");
        fs::create_dir_all(&repo).unwrap();
        let patches = js_mutant(&package, "return 1;\n", "1", "0");
        let bad_repo = run_with(
            &package,
            &patches,
            &package.join("repo-out"),
            &[
                "--suite-command",
                "echo ok",
                "--repo",
                &repo.display().to_string(),
            ],
        );
        assert!(!bad_repo.ok, "{}", bad_repo.summary);
        assert!(bad_repo.summary.contains("git"), "{}", bad_repo.summary);
        git(&package, &["init"]);
        git_commit(&package, &["add", "."]);
        git_commit(&package, &["commit", "-m", "base"]);
        let bad_commit = run_with(
            &package,
            &patches,
            &package.join("commit-out"),
            &["--suite-command", "echo ok", "--commit", "deadbeef"],
        );
        assert!(!bad_commit.ok, "{}", bad_commit.summary);
        assert!(
            bad_commit.summary.contains("does not resolve"),
            "{}",
            bad_commit.summary
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn max_minutes_stops_after_the_first_mutant() {
        let package = temp("minutes");
        fs::create_dir_all(package.join("src")).unwrap();
        let body = "return a && b && c;\n";
        fs::write(package.join("src/a.js"), body).unwrap();
        let mut rows = Vec::new();
        for (index, needle) in ["a", "b", "c"].iter().enumerate() {
            let start = body.find(needle).unwrap();
            rows.push(format!(
                "{{\"id\":\"m{index}\",\"file\":\"src/a.js\",\"start\":{start},\"end\":{},\"original\":{},\"replacement\":\"x\"}}",
                start + 1,
                json_string(needle),
            ));
        }
        let patches = package.join("patches");
        fs::create_dir_all(&patches).unwrap();
        fs::write(
            patches.join("mutants.json"),
            format!("{{\"mutants\":[{}]}}\n", rows.join(",")),
        )
        .unwrap();
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &[
                "--suite-command",
                "echo ok",
                "--max-minutes",
                "0",
                "--no-confirm",
            ],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        assert_eq!(fs::read_dir(out.join("results")).unwrap().count(), 1);
        let waiting = fs::read_to_string(out.join("not-started.txt")).unwrap();
        assert_eq!(waiting.lines().count(), 2, "{waiting}");
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn a_test_line_names_the_shell_failure_and_a_bad_pattern_is_refused() {
        let package = temp("script-line");
        let patches = js_mutant(&package, "return 1;\n", "1", "0");
        fs::write(
            package.join(".probatio.json"),
            "{\"testLine\":\"^Testing .+$\"}\n",
        )
        .unwrap();
        fs::write(
            package.join("suite.sh"),
            "#!/bin/sh\ntext=$(cat src/a.js)\ncase \"$text\" in\n*1*) printf '%s\\n' 'Testing one' ;;\n*) printf '%s\\n%s\\n' 'Testing one' 'Testing two'; exit 1 ;;\nesac\n",
        )
        .unwrap();
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &["--suite-command", "sh suite.sh", "--no-confirm"],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        let body = one_result(&out);
        assert_eq!(
            body.get("outcome").and_then(Value::as_str),
            Some("killed"),
            "{body:?}"
        );
        let killed = match body.get("killedBy") {
            Some(Value::Array(items)) => items.first().and_then(Value::as_str),
            _ => None,
        };
        assert_eq!(killed, Some("Testing two"));
        fs::write(package.join(".probatio.json"), "{\"testLine\":\"([\"}\n").unwrap();
        let refused = run_with(
            &package,
            &patches,
            &package.join("bad"),
            &["--suite-command", "echo ok"],
        );
        assert!(!refused.ok, "{}", refused.summary);
        assert!(
            refused.summary.contains(".probatio.json testLine"),
            "{}",
            refused.summary
        );
        let _ = fs::remove_dir_all(&package);
    }

    #[test]
    fn node_commands_carry_concurrency_and_the_test_timeout() {
        let command = node_test_command(
            Path::new("rep.mjs"),
            &["adds".into()],
            &["test/a.test.js".into()],
            3,
            60_000,
        );
        assert!(command.contains("--test-concurrency=3"), "{command}");
        assert!(command.contains("--test-timeout=60000"), "{command}");
        assert!(command.contains("test/a.test.js"), "{command}");
        assert_eq!(
            with_concurrency(&command, 1)
                .matches("--test-concurrency=1")
                .count(),
            1
        );
    }

    /// Windows node refused `--test-reporter='C:\...'`, every mutant exited 7, and each exit was
    /// counted as a kill. The reporter is a `file:` URL there, and a run with no report is an error.
    #[test]
    fn a_node_mutant_runs_the_reporter_and_a_missing_report_is_not_a_kill() {
        let reporter = std::env::temp_dir()
            .join("probatio dir")
            .join("fail-reporter.mjs");
        let command = node_test_command(&reporter, &[], &[], 1, 60_000);
        if cfg!(windows) {
            assert!(command.contains("--test-reporter='file:///"), "{command}");
            assert!(
                command.contains("probatio%20dir/fail-reporter.mjs'"),
                "{command}"
            );
        }
        let crashed = TimedRun {
            spawned: true,
            status: Some(7),
            timed_out: false,
            duration: Duration::from_millis(100),
            stdout: String::new(),
            stderr: "Error [ERR_UNSUPPORTED_ESM_URL_SCHEME]".into(),
            lock_wait: Duration::ZERO,
        };
        assert!(score_timed(&crashed, true).kind == Verdict::Error);
        if Command::new("node").arg("--version").output().is_err() {
            return;
        }
        let package = temp("node-reporter");
        fs::create_dir_all(package.join("test")).unwrap();
        fs::write(
            package.join("src/calc.js"),
            "export function both(a, b) { return a && b; }\n",
        )
        .unwrap();
        fs::write(package.join("package.json"), "{\"type\":\"module\"}\n").unwrap();
        fs::write(
            package.join("test/calc.test.js"),
            "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { both } from '../src/calc.js';\ntest('both', () => { assert.equal(both(true, false), false); });\n",
        )
        .unwrap();
        let patches = generate_into(&package);
        let out = package.join("out");
        let envelope = run_with(
            &package,
            &patches,
            &out,
            &["--suite-command", "node --test", "--no-confirm"],
        );
        assert!(envelope.ok, "{}", envelope.summary);
        let body = one_result(&out);
        assert_eq!(
            body.get("outcome").and_then(Value::as_str),
            Some("killed"),
            "{body:?}"
        );
        let names = json::stringify_compact(body.get("killedBy").unwrap_or(&Value::Null));
        assert_eq!(names, r#"["test/calc.test.js::both"]"#);
        let _ = fs::remove_dir_all(&package);
    }
}
