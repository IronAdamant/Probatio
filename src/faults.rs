//! `mutate patch --faults`: hand-seeded faults in one call. Each fault is a line of your tree
//! (`file`, `line` as the file stands now) and its new text (`replacement`), with the narrow tests
//! that should catch it (`tests`, else the call's). One baseline, where those tests must pass
//! with no fault; then each fault alone in the mutant tree, never in your tree. The reply names
//! the survivors first, each with a sentence a reviewer can paste.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::args::Flags;
use crate::decide::Verdict;
use crate::envelope::Envelope;
use crate::json::{self, Value};
use crate::runner::{Clock, FaultCall, FaultScore, FaultSpec};

const COMMAND: &str = "mutate.patch";
const KEYS: &[&str] = &["file", "line", "replacement", "tests", "expect"];
const LIST_FIX: &str = "Pass --faults as a JSON array of {file, line, replacement, tests?, expect?} objects (as --faults=<JSON>), or the path of a file that holds one.";
/// Survivor locations named in the summary; the rest are counted.
const NAMED: usize = 10;

/// One fault as the caller wrote it, and what became of it.
struct Row {
    id: String,
    file: String,
    line: i64,
    outcome: &'static str,
    killed_by: Vec<String>,
    says: Option<String>,
    reason: Option<String>,
    /// The line as it is and as the fault makes it, for the table.
    original: String,
    replacement: String,
}

impl Row {
    fn value(&self) -> Value {
        let mut entries = vec![
            ("id", Value::String(self.id.clone())),
            ("file", Value::String(self.file.clone())),
            ("line", Value::Int(self.line)),
            ("outcome", Value::String(self.outcome.into())),
        ];
        if !self.killed_by.is_empty() {
            entries.push((
                "killedBy",
                Value::Array(self.killed_by.iter().cloned().map(Value::String).collect()),
            ));
        }
        if let Some(says) = &self.says {
            entries.push(("says", Value::String(says.clone())));
        }
        if let Some(reason) = &self.reason {
            entries.push(("reason", Value::String(reason.clone())));
        }
        Value::object(entries)
    }

    /// Survivors first, then what is not a score, then kills.
    fn rank(&self) -> usize {
        match self.outcome {
            "survived" => 0,
            "flaky" => 1,
            "unviable" => 2,
            "timeout" => 3,
            "error" => 4,
            "refused" => 5,
            "not run" => 6,
            _ => 7,
        }
    }
}

/// A fault checked against your tree, ready to seed.
struct Resolved {
    spec: FaultSpec,
    line: i64,
    names: Vec<String>,
    /// The workspace member whose tests run for it (`cargo test -p <crate>`), when the suite is
    /// the plain `cargo test` of a workspace and the file is in a member.
    krate: Option<String>,
}

pub fn run(
    flags: &Flags,
    package: &Path,
    given: &str,
    template: &str,
    names: &[String],
    clock: Clock,
) -> Envelope {
    let started = Instant::now();
    let max_minutes = match flags.parse_int("max-minutes") {
        Ok(value) => value,
        Err(message) => {
            return Envelope::new(
                false,
                COMMAND,
                message,
                "Pass --max-minutes (maxMinutes) as a whole number of minutes.",
            )
        }
    };
    let deadline = max_minutes.and_then(|minutes| {
        crate::safe_io::bounded_deadline_secs(started, minutes.saturating_mul(60))
    });
    let items = match read_list(given) {
        Ok(items) if items.is_empty() => {
            return Envelope::new(false, COMMAND, "--faults is an empty list", LIST_FIX)
        }
        Ok(items) => items,
        Err(message) => return Envelope::new(false, COMMAND, message, LIST_FIX),
    };
    let mut rows: Vec<Row> = Vec::new();
    // Each resolved fault and its row.
    let mut ready: Vec<(usize, Resolved)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let id = format!("fault-{}", index + 1);
        match resolve(package, item, template, names, &id) {
            Ok(resolved) => {
                rows.push(Row {
                    id,
                    file: resolved.spec.file.clone(),
                    line: resolved.line,
                    outcome: "error",
                    killed_by: Vec::new(),
                    says: None,
                    reason: Some("not scored: the run stopped before it".into()),
                    original: resolved.spec.original.clone(),
                    replacement: resolved.spec.replacement.clone(),
                });
                ready.push((rows.len() - 1, resolved));
            }
            Err(reason) => rows.push(Row {
                id,
                file: item
                    .get("file")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .replace('\\', "/"),
                line: item.get("line").and_then(Value::as_int).unwrap_or(0),
                outcome: "refused",
                killed_by: Vec::new(),
                says: None,
                reason: Some(reason),
                original: item
                    .get("expect")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                replacement: item
                    .get("replacement")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            }),
        }
    }
    if ready.is_empty() {
        let first = rows[0].reason.clone().unwrap_or_default();
        return Envelope::new(
            false,
            COMMAND,
            format!(
                "None of the {} seeded faults could be seeded. First: {}",
                rows.len(),
                first
            ),
            "Fix each fault as its reason says, then make the same call. Nothing was run.",
        )
        .with_extra("faults", rows_value(&rows));
    }
    // One baseline for every fault: the union of their test names, or the whole suite when one
    // fault runs it; in a cargo workspace only the members the faults are in.
    let mut crates: Vec<&str> = Vec::new();
    for (_, fault) in &ready {
        if let Some(name) = fault.krate.as_deref() {
            if !crates.contains(&name) {
                crates.push(name);
            }
        }
    }
    let base_template = if ready.iter().all(|(_, fault)| fault.krate.is_some()) {
        scoped(template, &crates)
    } else {
        template.to_string()
    };
    let mut union: Vec<String> = Vec::new();
    if ready.iter().all(|(_, fault)| !fault.names.is_empty()) {
        for (_, fault) in &ready {
            for name in &fault.names {
                if !union.contains(name) {
                    union.push(name.clone());
                }
            }
        }
    }
    let baseline = match crate::patch::suite_with_names(&base_template, &union) {
        Ok(suite) => suite,
        Err((summary, next)) => {
            return Envelope::new(false, COMMAND, summary, next)
                .with_extra("suiteCommand", Value::String(template.into()))
        }
    };
    let out = flags
        .get("out")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::diffscope::default_faults_out(package));
    let run_out = out.join("run");
    let result_file = out.join("survivors.json");
    crate::diffscope::ignore_own_output(&out);
    // Each call starts fresh: results of the call before are not this one's.
    let _ = crate::slots::remove_dir_robust(&run_out);
    let _ = fs::remove_file(&result_file);
    if let Err(error) = fs::create_dir_all(run_out.join("results")) {
        return Envelope::new(
            false,
            COMMAND,
            format!("{} could not be created: {error}", run_out.display()),
            "Pass --out, a folder this process can write.",
        );
    }
    // The list a job's progress counts against.
    let planned = Value::Array(
        ready
            .iter()
            .map(|(_, fault)| {
                Value::object(vec![
                    ("id", Value::String(fault.spec.id.clone())),
                    ("file", Value::String(fault.spec.file.clone())),
                    ("line", Value::Int(fault.line)),
                ])
            })
            .collect(),
    );
    let _ = fs::write(out.join("mutants.json"), json::stringify(&planned));
    let specs: Vec<FaultSpec> = ready
        .iter()
        .map(|(_, fault)| FaultSpec {
            id: fault.spec.id.clone(),
            file: fault.spec.file.clone(),
            start: fault.spec.start,
            end: fault.spec.end,
            original: fault.spec.original.clone(),
            replacement: fault.spec.replacement.clone(),
            suite: fault.spec.suite.clone(),
        })
        .collect();
    let call = FaultCall {
        package,
        baseline: baseline.clone(),
        timeout: Duration::from_millis(clock.ms),
        confirm: flags.bool("confirm", true),
        faults: &specs,
        seed: flags.get("target-dir").map(Path::new),
        deadline,
        strict_skips: flags.bool("strict-skips", false),
    };
    let mut scores: Vec<Option<FaultScore>> = (0..specs.len()).map(|_| None).collect();
    let mut on_baseline = |ms: u64| {
        let _ = fs::write(
            run_out.join("baseline.json"),
            json::stringify(&Value::object(vec![
                ("judgement", Value::String("green".into())),
                ("durationMs", Value::Int(ms as i64)),
                ("command", Value::String(baseline.clone())),
            ])),
        );
    };
    let mut on_scored = |index: usize, score: &FaultScore| {
        let spec = &specs[index];
        let line = ready[index].1.line;
        let _ = write_result(&run_out, spec, line, score);
        scores[index] = Some(score.clone());
    };
    let finished = crate::runner::score_faults(&call, &mut on_baseline, &mut on_scored);
    let crate::runner::FaultsDone {
        tree,
        baseline_ms,
        cut,
        skipped,
        skipped_tests,
    } = match finished {
        Ok(done) => done,
        Err(message) => {
            let provenance = match crate::worktree::toplevel(package) {
                Some(top) => crate::git_util::compute_provenance(&top, None),
                None => crate::git_util::Provenance {
                    git_commit: None,
                    git_tree: None,
                    timestamp: crate::git_util::unix_timestamp(),
                },
            };
            let _ = crate::git_util::write_receipt(&out, &provenance, false, false, 0, 0, 0);
            return Envelope::new(
                false,
                COMMAND,
                message,
                "Your tree was not changed. Fix the cause, then make the same call.",
            )
            .with_extra("faults", rows_value(&rows))
            .with_extra("suiteCommand", Value::String(baseline));
        }
    };
    let mut duration = 0u64;
    for (index, (row_at, fault)) in ready.iter().enumerate() {
        let Some(score) = &scores[index] else {
            if cut {
                let row = &mut rows[*row_at];
                row.outcome = "not run";
                row.reason = Some(format!(
                    "the overall limit of {} min was reached before it finished",
                    max_minutes.unwrap_or(0)
                ));
            }
            continue;
        };
        duration += score.duration_ms;
        let row = &mut rows[*row_at];
        row.reason = None;
        row.outcome = outcome(score.verdict);
        match score.verdict {
            Verdict::Killed => row.killed_by = score.killed_by.clone(),
            Verdict::Survived => {
                row.says = Some(says(
                    &fault.spec,
                    fault.line,
                    &fault.names,
                    fault.krate.as_deref(),
                ));
            }
            Verdict::Flaky => {
                row.reason = Some("a test failed once with it and passed on a rerun".into())
            }
            Verdict::Unviable => {
                row.reason = Some(format!("did not build: {}", score.output));
            }
            Verdict::Timeout => {
                row.reason = Some(format!("the tests did not finish within {} ms", clock.ms));
            }
            _ => {
                row.reason = Some(format!(
                    "the tests failed in a way that is not a test failure: {}",
                    score.output
                ));
            }
        }
    }
    rows.sort_by_key(Row::rank);
    let count = |outcome: &str| rows.iter().filter(|row| row.outcome == outcome).count();
    let survived = count("survived");
    let killed = count("killed");
    let scored = survived + killed + count("flaky");
    let evidence = crate::diffscope::evidence_pointer(package, &run_out);
    let all = rows_value(&rows);
    let survivors = Value::Array(
        rows.iter()
            .filter(|row| row.outcome == "survived")
            .map(Row::value)
            .collect(),
    );
    let _ = fs::write(
        &result_file,
        json::stringify(&Value::object(vec![
            ("survivors", survivors),
            ("faults", all.clone()),
        ])),
    );
    let provenance = match crate::worktree::toplevel(package) {
        Some(top) => crate::git_util::compute_provenance(&top, None),
        None => crate::git_util::Provenance {
            git_commit: None,
            git_tree: None,
            timestamp: crate::git_util::unix_timestamp(),
        },
    };
    let _ = crate::git_util::write_receipt(
        &out,
        &provenance,
        !cut && count("not run") == 0,
        true,
        killed,
        survived,
        skipped,
    );
    let mut summary = format!("{survived} of {} seeded faults survived", rows.len());
    let caught: Vec<String> = rows
        .iter()
        .filter(|row| row.outcome == "killed")
        .take(NAMED)
        .map(|row| match row.killed_by.first() {
            Some(test) => format!("{}:{} by {test}", row.file, row.line),
            None => format!("{}:{}", row.file, row.line),
        })
        .collect();
    if survived > 0 {
        let places: Vec<String> = rows
            .iter()
            .filter(|row| row.outcome == "survived")
            .take(NAMED)
            .map(|row| format!("{}:{}", row.file, row.line))
            .collect();
        summary.push_str(&format!(": {}", places.join(", ")));
        if survived > NAMED {
            summary.push_str(&format!(", and {} more", survived - NAMED));
        }
    }
    summary.push('.');
    if !caught.is_empty() {
        summary.push_str(&format!(" Caught: {}", caught.join(", ")));
        if killed > NAMED {
            summary.push_str(&format!(", and {} more", killed - NAMED));
        }
        summary.push('.');
    }
    let mut rest = Vec::new();
    for (outcome, words) in [
        ("killed", "killed"),
        ("flaky", "flaky"),
        ("unviable", "did not build"),
        ("timeout", "timed out"),
        ("error", "errored"),
        ("refused", "refused"),
        ("not run", "not run (overall limit)"),
    ] {
        let n = count(outcome);
        if n > 0 {
            rest.push(format!("{n} {words}"));
        }
    }
    if !rest.is_empty() {
        summary.push_str(&format!(" {}.", rest.join(", ")));
    }
    let mut next = Vec::new();
    if survived > 0 {
        next.push("Each survivor is a seeded fault no named test catches: add a test that fails with it and passes without it, then make the same call.".to_string());
    } else if killed > 0 {
        next.push("Every seeded fault that was scored was caught by a test.".to_string());
    }
    if count("refused") > 0 {
        next.push("Refused faults were not seeded: fix each as its reason says (the line as the file stands now) and call again with those.".to_string());
    }
    if count("unviable") > 0 {
        next.push(
            "A fault that did not build is not a score: give a replacement that compiles."
                .to_string(),
        );
    }
    if count("not run") > 0 {
        next.push(format!(
            "The overall limit (maxMinutes {}) stopped the call: call again with the faults not run, or a larger maxMinutes.",
            max_minutes.unwrap_or(0)
        ));
    }
    if count("flaky") + count("timeout") + count("error") > 0 {
        next.push("A flaky, timed-out or errored fault is not a score: see its reason, then make the same call for it.".to_string());
    }
    next.push(format!(
        "Every row is in {}; adsertio_claim takes evidence {evidence}.",
        result_file.display()
    ));
    if scored == 0 {
        summary = format!("No seeded fault was scored. {summary}");
    }
    if let Some((_, sentence)) = tree.seed_parts() {
        next.push(sentence);
    }
    match flags.get("worktree-root") {
        Some(root) => next.push(format!(
            "Each fault was seeded only in a scratch copy of {}; that worktree was not changed, so a stop leaves no fault in it.",
            shown(Path::new(root))
        )),
        None => next.push(format!(
            "The faults were read from {}, the checkout this call ran in; for a lane, pass worktree_root (or absolute file paths in the lane).",
            shown(package)
        )),
    }
    let mut envelope = Envelope::new(scored > 0, COMMAND, summary, next.join(" "))
        .with_extra("table", Value::String(table_of(&rows, &result_file)));
    if let Some((value, _)) = tree.seed_parts() {
        envelope = envelope.with_extra("targetDir", value);
    }
    envelope = crate::decide::attach_skips(envelope, skipped, &skipped_tests);
    envelope
        .with_extra("faults", all)
        .with_extra("survived", Value::Int(survived as i64))
        .with_extra("killed", Value::Int(killed as i64))
        .with_extra("notScored", Value::Int((rows.len() - scored) as i64))
        .with_extra(
            "resultFile",
            Value::String(result_file.display().to_string()),
        )
        .with_extra("evidence", Value::String(evidence))
        .with_extra(
            "results",
            Value::String(run_out.join("results").display().to_string()),
        )
        .with_extra("baselineMs", Value::Int(baseline_ms as i64))
        .with_extra("durationMs", Value::Int(duration as i64))
        .with_extra("clock", clock.value())
        .with_extra("suiteCommand", Value::String(baseline))
        .with_extra("treePath", Value::String(tree.path.display().to_string()))
        .with_extra("treePathLength", Value::Int(tree.length as i64))
        .with_extra("longestTreePathLength", Value::Int(tree.longest as i64))
}

/// The reviewer's table: one row per fault, survivors first.
fn table_of(rows: &[Row], all_in: &Path) -> String {
    let rows = rows
        .iter()
        .map(|row| {
            let reason = if row.outcome == "refused" || row.outcome == "error" {
                row.reason.as_deref()
            } else {
                None
            };
            crate::table::Row::new(
                &row.file,
                Some(row.line),
                &crate::table::change(&row.original, &row.replacement, ""),
                row.outcome,
                &row.killed_by,
                reason,
            )
        })
        .collect();
    crate::table::render(rows, "seeded fault", Some(all_in))
}

fn rows_value(rows: &[Row]) -> Value {
    Value::Array(rows.iter().map(Row::value).collect())
}

fn outcome(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::NoCoverage => "error",
        other => other.as_str(),
    }
}

/// `--faults`: a JSON array, or the path of a file that holds one.
pub(crate) fn read_list(given: &str) -> Result<Vec<Value>, String> {
    let trimmed = given.trim();
    let text = if trimmed.starts_with('[') {
        trimmed.to_string()
    } else {
        let path = Path::new(trimmed);
        if !path.is_file() {
            return Err(format!(
                "--faults {} is neither a JSON array nor a file",
                clip(trimmed)
            ));
        }
        fs::read_to_string(path)
            .map_err(|error| format!("{} could not be read: {error}", path.display()))?
    };
    match json::parse(text.trim()) {
        Ok(Value::Array(items)) => Ok(items),
        Ok(_) => Err("--faults is not a JSON array".into()),
        Err(error) => Err(format!("--faults is not valid JSON: {error}")),
    }
}

/// Check one fault against your tree. The error is the fault's reason, ending with the fix.
fn resolve(
    package: &Path,
    item: &Value,
    template: &str,
    names: &[String],
    id: &str,
) -> Result<Resolved, String> {
    let Value::Object(entries) = item else {
        return Err("not an object: pass {file, line, replacement}".into());
    };
    if let Some((key, _)) = entries
        .iter()
        .find(|(key, _)| !KEYS.contains(&key.as_str()))
    {
        return Err(format!(
            "unknown key \"{key}\": keys are {}",
            KEYS.join(", ")
        ));
    }
    let file = item
        .get("file")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|file| !file.is_empty())
        .ok_or("missing \"file\": pass its path from the checkout top or the package")?;
    let line = match item.get("line") {
        Some(Value::String(text)) => text.trim().parse::<i64>().ok(),
        Some(value) => value.as_int(),
        None => None,
    }
    .filter(|line| *line >= 1)
    .ok_or("\"line\" must be a whole number from 1: the line as the file stands now")?;
    let replacement = item
        .get("replacement")
        .and_then(Value::as_str)
        .ok_or("missing \"replacement\": pass the new text of the line")?;
    let own_tests = match item.get("tests") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => Some(vec![name.clone()]),
        Some(Value::Array(items)) if items.iter().all(|item| item.as_str().is_some()) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>(),
        ),
        Some(_) => return Err("\"tests\" must be an array of test names".into()),
    };
    let expect = match item.get("expect") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.as_str()),
        Some(_) => return Err("\"expect\" must be a string: text the line holds now".into()),
    };
    let rel = locate(package, file)?;
    let bytes = fs::read(package.join(&rel))
        .map_err(|error| format!("{rel} could not be read: {error}"))?;
    let text = String::from_utf8(bytes).map_err(|_| {
        format!("{rel} is not UTF-8 text: seed it with patch (a unified diff) instead")
    })?;
    let (start, end) = line_span(&text, line as usize).map_err(|lines| {
        format!("line {line} is past the end of {rel} ({lines} lines): give the line as the file stands now")
    })?;
    let original = &text[start..end];
    if let Some(expect) = expect {
        if !original.contains(expect) {
            return Err(format!(
                "{rel}:{line} does not hold expect `{}`; it reads `{}`: fix line or expect",
                clip(expect),
                clip(original.trim())
            ));
        }
    }
    let replacement = replacement
        .strip_suffix("\r\n")
        .or_else(|| replacement.strip_suffix('\n'))
        .unwrap_or(replacement);
    if replacement == original {
        return Err(format!(
            "replacement is {rel}:{line} as it stands: nothing to seed; change the text"
        ));
    }
    let names: Vec<String> = own_tests
        .unwrap_or_else(|| names.to_vec())
        .into_iter()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    let krate = member_of(package, &rel, template);
    let own_template = match krate.as_deref() {
        Some(name) => scoped(template, &[name]),
        None => template.to_string(),
    };
    let suite = crate::patch::suite_with_names(&own_template, &names)
        .map_err(|(summary, next)| format!("{summary} {next}"))?;
    Ok(Resolved {
        spec: FaultSpec {
            id: id.to_string(),
            file: rel,
            start,
            end,
            original: original.to_string(),
            replacement: replacement.to_string(),
            suite,
        },
        line,
        names,
        krate,
    })
}

/// `cargo test` scoped to workspace members: `cargo test -p a -p b`.
fn scoped(template: &str, crates: &[&str]) -> String {
    let mut command = template.to_string();
    for name in crates {
        command.push_str(&format!(" -p {name}"));
    }
    command
}

/// The workspace member `rel` is in, when the suite is the plain `cargo test` found for a cargo
/// workspace: its tests are the ones that can notice a fault there, and building only it is what
/// a reviewer would run by hand. None for any other suite, a single crate, or a file at the
/// workspace's own package.
fn member_of(package: &Path, rel: &str, template: &str) -> Option<String> {
    if template.trim() != "cargo test" {
        return None;
    }
    let top = fs::read_to_string(package.join("Cargo.toml")).ok()?;
    if !top.lines().any(|line| line.trim() == "[workspace]") {
        return None;
    }
    let mut dir = Path::new(rel).parent();
    while let Some(at) = dir.filter(|at| !at.as_os_str().is_empty()) {
        if let Ok(text) = fs::read_to_string(package.join(at).join("Cargo.toml")) {
            return package_name(&text);
        }
        dir = at.parent();
    }
    None
}

/// `name` of a manifest's `[package]` table.
fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() == "name" {
            let name = value.trim().trim_matches('"').trim_matches('\'');
            return (!name.is_empty()
                && name
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
            .then(|| name.to_string());
        }
    }
    None
}

/// The file's path from the package, `/`-separated. `given` is from the package or from the top of
/// the checkout; a file outside the package is refused, because its tests would not run.
fn locate(package: &Path, given: &str) -> Result<String, String> {
    let given = given.replace('\\', "/");
    let given = given.strip_prefix("./").unwrap_or(&given);
    let inside = package
        .canonicalize()
        .unwrap_or_else(|_| package.to_path_buf());
    let mut candidates = vec![package.join(given)];
    if let Some(top) = crate::worktree::toplevel(package) {
        candidates.push(top.join(given));
    }
    for candidate in candidates {
        if !candidate.is_file() {
            continue;
        }
        let real = candidate.canonicalize().unwrap_or(candidate);
        return match real.strip_prefix(&inside) {
            Ok(rel) => Ok(rel.to_string_lossy().replace('\\', "/")),
            Err(_) => Err(format!(
                "{given} is outside the package {}: pass the package whose tests should notice it",
                package.display()
            )),
        };
    }
    Err(format!(
        "{given} is not a file: give its path from the package or the checkout top"
    ))
}

/// The byte span of 1-based `line`, its line end (`\n` or `\r\n`) left out. Past the end: the
/// file's line count.
pub(crate) fn line_span(text: &str, line: usize) -> Result<(usize, usize), usize> {
    let mut start = 0;
    let mut number = 1;
    loop {
        let newline = text[start..].find('\n').map(|at| start + at);
        if number == line {
            if start == text.len() {
                break;
            }
            let mut end = newline.unwrap_or(text.len());
            if end > start && text.as_bytes()[end - 1] == b'\r' {
                end -= 1;
            }
            return Ok((start, end));
        }
        match newline {
            Some(at) => {
                start = at + 1;
                number += 1;
            }
            None => break,
        }
    }
    Err(text.lines().count())
}

/// A survivor in a reviewer's words, as `mutate diff` writes them.
fn says(spec: &FaultSpec, line: i64, names: &[String], krate: Option<&str>) -> String {
    let tests = match names {
        [] => match krate {
            Some(name) => format!("the tests of {name} pass"),
            None => "the suite passes".to_string(),
        },
        [one] => format!("{one} passes"),
        many => format!("{} pass", many.join(", ")),
    };
    format!(
        "`{}` became `{}` at {}:{line} and no test noticed: {tests} with it.",
        clip(spec.original.trim()),
        clip(spec.replacement.trim()),
        spec.file
    )
}

/// A folder as a reply names it: `/` throughout, so it opens as given on Windows too.
fn shown(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\")
        .unwrap_or(&text)
        .replace('\\', "/")
}

fn clip(text: &str) -> String {
    const MOST: usize = 80;
    if text.chars().count() <= MOST {
        return text.to_string();
    }
    format!("{}...", text.chars().take(MOST).collect::<String>())
}

/// `<run out>/results/<id>.json`, whole or not at all, as `mutate run` writes its results.
fn write_result(
    run_out: &Path,
    spec: &FaultSpec,
    line: i64,
    score: &FaultScore,
) -> Result<(), String> {
    let path = run_out.join("results").join(format!("{}.json", spec.id));
    let mut entries = vec![
        ("id", Value::String(spec.id.clone())),
        ("file", Value::String(spec.file.clone())),
        ("line", Value::Int(line)),
        ("outcome", Value::String(outcome(score.verdict).into())),
        ("original", Value::String(spec.original.clone())),
        ("replacement", Value::String(spec.replacement.clone())),
        ("command", Value::String(spec.suite.clone())),
        ("durationMs", Value::Int(score.duration_ms as i64)),
    ];
    if !score.killed_by.is_empty() {
        entries.push((
            "killedBy",
            Value::Array(score.killed_by.iter().cloned().map(Value::String).collect()),
        ));
    }
    if !score.output.is_empty() {
        entries.push(("output", Value::String(score.output.clone())));
    }
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, json::stringify(&Value::object(entries)))
        .map_err(|error| error.to_string())?;
    fs::rename(&temp, &path).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Field report 2026-12-17: with no test named, a fault's own crate is what a reviewer runs by
    /// hand. In a cargo workspace whose suite is the plain `cargo test`, a fault in a member runs
    /// `cargo test -p <member>`; any other suite, or a single crate, is left as it is.
    #[test]
    fn a_fault_in_a_workspace_member_runs_that_members_tests() {
        let dir = crate::testdir::TempDir::new("faults-member");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("crates/alpha/src/deep")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n",
        )
        .unwrap();
        fs::write(
            dir.join("crates/alpha/Cargo.toml"),
            "[package]\nname = \"alpha-core\"\nversion = \"0.1.0\"\n\n[dependencies]\nname = \"x\"\n",
        )
        .unwrap();
        assert_eq!(
            member_of(&dir, "crates/alpha/src/deep/a.rs", "cargo test").as_deref(),
            Some("alpha-core")
        );
        assert_eq!(
            member_of(&dir, "crates/alpha/src/a.rs", "cargo test -p x"),
            None
        );
        assert_eq!(member_of(&dir, "build.rs", "cargo test"), None);
        assert_eq!(
            scoped("cargo test", &["alpha-core", "beta"]),
            "cargo test -p alpha-core -p beta"
        );
        // A single crate: the suite is already its tests.
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"one\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        assert_eq!(member_of(&dir, "crates/alpha/src/a.rs", "cargo test"), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
