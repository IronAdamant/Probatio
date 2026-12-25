//! Chained `chisel -> probatio` diff-scoped mutation & Law G4 working-tree denominator.
//!
//! First principles: mutating changed lines against a full workspace test suite can take
//! an hour on a large Rust workspace. Accepting `chisel diff-impact --json` output
//! (`--chisel-impact-json` / MCP `chisel_impact_json`) or explicit test targets
//! (`--chisel-tests` / MCP `tests_from_chisel`) lets Probatio mutate ONLY changed lines
//! and run ONLY the exact test binaries/targets Chisel identified — cutting 60-minute
//! workspace gates down to narrow targeted runs while keeping zero-test fail-closed honesty.

use crate::chisel_chain_guard::{
    is_recognized_runner_command, is_test_node_id_with_colon, is_unsafe_device_path_lex,
    resolve_confined_selection_file,
};
use crate::json::{self, Value};
use crate::velum::git_union::{DenominatorAccounting, DENOMINATOR_SOURCE};
use crate::velum::root::{has_ntfs_ads, strip_verbatim_prefix};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};

/// Parsed Chisel diff-impact test selection handed into `mutate diff`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChiselSelection {
    /// Deduplicated exact test names/node IDs extracted from `--chisel-tests` and/or impact JSON.
    pub tests: Vec<String>,
    /// Narrow runner commands emitted by `chisel diff-impact` (`run[]`), if provided.
    pub run_commands: Vec<String>,
}

impl ChiselSelection {
    pub fn is_empty(&self) -> bool {
        self.tests.is_empty() && self.run_commands.is_empty()
    }
}

/// Validate MCP `tests_from_chisel` and `chisel_impact_json` arguments against
/// `project_root` before dispatching the subprocess.
pub fn validate_mcp_selection_args(
    project_root: &Path,
    tests_from_chisel: &[String],
    chisel_impact_json: Option<&str>,
) -> Result<(), String> {
    if tests_from_chisel.is_empty() && chisel_impact_json.is_none() {
        return Ok(());
    }
    parse_chisel_selection_in(tests_from_chisel, chisel_impact_json, Some(project_root))?;
    Ok(())
}

/// Parse `--chisel-tests` (repeated flags, comma-separated names, or path to a newline list)
/// and/or `--chisel-impact-json` (raw JSON text or file path).
pub fn parse_chisel_selection(
    chisel_tests_args: &[String],
    chisel_impact_arg: Option<&str>,
) -> Result<ChiselSelection, String> {
    parse_chisel_selection_in(chisel_tests_args, chisel_impact_arg, None)
}

/// Parse `--chisel-tests` and/or `--chisel-impact-json` with lexical Windows device-path /
/// ADS guards and optional `project_root` confinement for file reads.
pub fn parse_chisel_selection_in(
    chisel_tests_args: &[String],
    chisel_impact_arg: Option<&str>,
    confine_root: Option<&Path>,
) -> Result<ChiselSelection, String> {
    let mut tests_set: BTreeSet<String> = BTreeSet::new();
    let mut tests: Vec<String> = Vec::new();
    let mut run_commands: Vec<String> = Vec::new();
    let mut add_test = |raw: &str| -> Result<(), String> {
        let clean = raw.trim();
        if clean.is_empty() {
            return Ok(());
        }
        if crate::decide::is_unsafe_test_name(clean) {
            return Err(format!(
                "refused unsafe test name (must not start with '-', allowed [A-Za-z0-9_./:-] only): {clean}"
            ));
        }
        if tests_set.insert(clean.to_string()) {
            tests.push(clean.to_string());
        }
        Ok(())
    };

    for entry in chisel_tests_args {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_unsafe_device_path_lex(trimmed) {
            return Err(format!(
                "--chisel-tests: Windows device path refused ({trimmed})"
            ));
        }
        if trimmed.starts_with('[') {
            let parsed = json::parse(trimmed)
                .map_err(|e| format!("invalid JSON array in --chisel-tests: {e}"))?;
            if let Value::Array(items) = parsed {
                for item in items {
                    if let Some(s) = item.as_str() {
                        add_test(s)?;
                    }
                }
                continue;
            }
        }
        let as_path = Path::new(trimmed);
        if has_ntfs_ads(as_path) {
            if is_test_node_id_with_colon(trimmed) {
                for part in trimmed.split(',') {
                    add_test(part)?;
                }
                continue;
            }
            return Err(format!(
                "--chisel-tests: NTFS alternate data stream path refused ({trimmed})"
            ));
        }
        let must_confine_as_path = confine_root.is_some()
            && (as_path.is_absolute()
                || as_path
                    .components()
                    .any(|c| matches!(c, Component::ParentDir)));
        let exists_as_file = if let Some(root) = confine_root {
            let base_root = crate::worktree::toplevel(root).unwrap_or_else(|| root.to_path_buf());
            let cand = if as_path.is_absolute() {
                strip_verbatim_prefix(as_path)
            } else {
                let p1 = strip_verbatim_prefix(root).join(as_path);
                if fs::symlink_metadata(&p1).is_ok() {
                    p1
                } else {
                    strip_verbatim_prefix(&base_root).join(as_path)
                }
            };
            fs::symlink_metadata(&cand)
                .map(|m| m.file_type().is_symlink() || m.is_file())
                .unwrap_or(false)
        } else {
            fs::symlink_metadata(as_path)
                .map(|m| m.file_type().is_symlink() || m.is_file())
                .unwrap_or(false)
        };
        if must_confine_as_path || exists_as_file {
            let safe = resolve_confined_selection_file(trimmed, confine_root, "--chisel-tests")?;
            let body = fs::read_to_string(&safe)
                .map_err(|e| format!("cannot read --chisel-tests file {trimmed}: {e}"))?;
            for line in body.lines() {
                let line = line.trim();
                if !line.is_empty() && !line.starts_with('#') {
                    add_test(line)?;
                }
            }
            continue;
        }
        for part in trimmed.split(',') {
            add_test(part)?;
        }
    }

    if let Some(raw_arg) = chisel_impact_arg {
        let impact_raw = raw_arg.trim();
        if impact_raw.is_empty() {
            return Err("--chisel-impact-json cannot be empty".into());
        }
        let json_text = if impact_raw.starts_with('{') || impact_raw.starts_with('[') {
            impact_raw.to_string()
        } else {
            let safe =
                resolve_confined_selection_file(impact_raw, confine_root, "--chisel-impact-json")?;
            fs::read_to_string(&safe)
                .map_err(|e| format!("cannot read --chisel-impact-json file {impact_raw}: {e}"))?
        };
        let doc = json::parse(&json_text)
            .map_err(|e| format!("invalid JSON in --chisel-impact-json: {e}"))?;
        let root = doc.get("result").unwrap_or(&doc);
        if !matches!(root, Value::Object(_) | Value::Array(_)) {
            return Err("--chisel-impact-json must be a JSON object or array".into());
        }

        let runs_before = run_commands.len();
        let mut added_tests_from_impact = 0usize;
        let mut saw_recognized_field = matches!(root, Value::Array(_));

        // Extract ready-to-run narrow commands from `run[]`.
        if let Some(raw_run) = root.get("run") {
            saw_recognized_field = true;
            let Value::Array(cmds) = raw_run else {
                return Err("--chisel-impact-json: \"run\" must be an array of commands".into());
            };
            for cmd in cmds {
                let Some(s) = cmd.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(
                        "--chisel-impact-json: every entry in \"run\" must be a non-empty string"
                            .into(),
                    );
                };
                if !is_recognized_runner_command(s) {
                    return Err(format!(
                        "--chisel-impact-json: refused unrecognized or non-test-runner command in \"run\": {s}"
                    ));
                }
                if !run_commands.iter().any(|c| c == s) {
                    run_commands.push(s.to_string());
                }
            }
        }
        // Extract impacted test IDs from `items[]` (or top-level array).
        let item_rows = match root.get("items") {
            Some(Value::Array(a)) => {
                saw_recognized_field = true;
                Some(a.as_slice())
            }
            Some(_) => {
                return Err("--chisel-impact-json: \"items\" must be an array".into());
            }
            None => match root {
                Value::Array(a) => Some(a.as_slice()),
                _ => None,
            },
        };
        if let Some(rows) = item_rows {
            for row in rows {
                if let Some(id) = row
                    .get("test_id")
                    .or_else(|| row.get("name"))
                    .and_then(Value::as_str)
                {
                    if !id.trim().is_empty() {
                        added_tests_from_impact += 1;
                    }
                    add_test(id)?;
                }
            }
        }
        // Extract guard tests from `guards[]`.
        if let Some(raw_guards) = root.get("guards") {
            saw_recognized_field = true;
            let Value::Array(guards) = raw_guards else {
                return Err("--chisel-impact-json: \"guards\" must be an array".into());
            };
            for g in guards {
                if let Some(Value::Array(gtests)) = g.get("tests") {
                    for t in gtests {
                        if let Some(s) = t.as_str() {
                            if !s.trim().is_empty() {
                                added_tests_from_impact += 1;
                            }
                            add_test(s)?;
                        }
                    }
                } else if let Some(id) = g
                    .get("test_id")
                    .or_else(|| g.get("file_path"))
                    .and_then(Value::as_str)
                {
                    if !id.trim().is_empty() {
                        added_tests_from_impact += 1;
                    }
                    add_test(id)?;
                }
            }
        }
        if !saw_recognized_field
            || (added_tests_from_impact == 0 && run_commands.len() == runs_before)
        {
            return Err(
                "--chisel-impact-json did not yield any impacted tests or runner commands (fail-closed; refusing silent full-suite fallback)"
                    .into(),
            );
        }
    }

    Ok(ChiselSelection {
        tests,
        run_commands,
    })
}

/// Normalize a Chisel test identifier (e.g. `tests/it.rs:test_foo`, `tests/test_a.py:TestX.test_y`)
/// for the detected suite command so runner filters match cleanly.
pub fn normalize_test_for_suite(raw: &str, suite: &str) -> String {
    let lower = suite.to_ascii_lowercase();
    if lower.contains("cargo") && lower.contains("test") {
        // Cargo test filter takes the function/module name, not `tests/foo.rs:fn_name`.
        if let Some((_, rest)) = raw.split_once(':') {
            let trimmed = rest.trim_start_matches(':');
            if !trimmed.is_empty() {
                return trimmed.replace('.', "::");
            }
        }
        return raw.to_string();
    }
    if lower.contains("pytest") {
        // Pytest takes `tests/test_a.py::Class::method`.
        if let Some((path, rest)) = raw.split_once(':') {
            if !rest.starts_with(':') && path.ends_with(".py") {
                return format!("{path}::{}", rest.replace('.', "::"));
            }
        }
        return raw.to_string();
    }
    if lower.contains("unittest") {
        if let Some((path, rest)) = raw.split_once(':') {
            let module = path
                .strip_suffix(".py")
                .unwrap_or(path)
                .trim_start_matches("./")
                .replace(['/', '\\'], ".");
            let sym = rest.trim_start_matches(':').replace("::", ".");
            if !module.is_empty() && !sym.is_empty() {
                return format!("{module}.{sym}");
            }
        }
        return raw.to_string();
    }
    raw.to_string()
}

/// Derive a narrow targeted suite command and normalized test list from `ChiselSelection`.
///
/// - When `--suite-command` is omitted and `chisel_impact_json.run` supplied narrow commands,
///   executes ONLY those exact narrow commands (chained with `&&`).
/// - When `--chisel-tests` / `tests_from_chisel` are supplied and the base suite command does
///   not yet carry `{tests}`, appends the appropriate narrow filter placeholder (`-- {tests}`
///   for `cargo test`, `{tests}` for `pytest` / `unittest`, `-run` for `go test`).
pub fn resolve_targeted_suite(
    base_suite: &str,
    explicit_suite: bool,
    selection: &ChiselSelection,
) -> (String, Vec<String>) {
    if !explicit_suite && !selection.run_commands.is_empty() {
        let joined = selection.run_commands.join(" && ");
        let normalized: Vec<String> = selection
            .tests
            .iter()
            .map(|t| normalize_test_for_suite(t, &joined))
            .collect();
        return (joined, normalized);
    }

    let normalized: Vec<String> = selection
        .tests
        .iter()
        .map(|t| normalize_test_for_suite(t, base_suite))
        .collect();

    if normalized.is_empty() || base_suite.contains("{tests}") {
        return (base_suite.to_string(), normalized);
    }

    let lower = base_suite.to_ascii_lowercase();
    let narrowed = if lower.contains("cargo") && lower.contains("test") {
        if base_suite.contains(" -- ") {
            format!("{base_suite} {{tests}}")
        } else {
            format!("{base_suite} -- {{tests}}")
        }
    } else if lower.contains("pytest") {
        format!("{base_suite} {{tests}}")
    } else if lower.contains("unittest") && lower.contains("discover") {
        let prog = base_suite.split_whitespace().next().unwrap_or("python3");
        format!("{prog} -m unittest {{tests}}")
    } else if lower.contains("go test") {
        let safe_parts: Vec<String> = normalized
            .iter()
            .filter(|t| !crate::decide::is_unsafe_test_name(t))
            .map(|t| {
                let leaf = t.rsplit([':', '.', '/']).next().unwrap_or(t);
                escape_go_regex(leaf)
            })
            .filter(|s| !s.is_empty())
            .collect();
        if safe_parts.is_empty() {
            base_suite.to_string()
        } else {
            let pattern = safe_parts.join("|");
            format!("{base_suite} -run '^({pattern})$'")
        }
    } else {
        base_suite.to_string()
    };

    (narrowed, normalized)
}

fn escape_go_regex(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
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

/// Law G4 working-tree denominator collection for `mutate diff`.
///
/// Uses `velum::git_union::collect_git_union_with_home_override` (tracked + untracked minus
/// deleted, `-z` NUL-safe, `/` normalized, regular-file no-symlink-escape) and returns the
/// package-relative file list plus mandatory `DenominatorAccounting`.
pub struct DiffDenominator {
    pub files: Vec<String>,
    pub accounting: DenominatorAccounting,
    pub error: Option<String>,
}

pub fn collect_diff_denominator(package: &Path, allow_home_root: bool) -> DiffDenominator {
    match crate::safe_io::collect_git_union_hardened(package, allow_home_root) {
        Ok((repo_root, union_files, mut acc)) => {
            let pkg_canon = fs::canonicalize(package)
                .map(|p| crate::velum::root::strip_verbatim_prefix(&p))
                .unwrap_or_else(|_| crate::velum::root::strip_verbatim_prefix(package));
            let rel_prefix = pkg_canon
                .strip_prefix(&repo_root)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .filter(|s| !s.is_empty());

            let mut files: Vec<String> = union_files
                .into_iter()
                .filter_map(|f| match &rel_prefix {
                    None => Some(f),
                    Some(pref) => f.strip_prefix(&format!("{pref}/")).map(str::to_string),
                })
                .collect();

            let local_skipped =
                crate::safe_io::count_local_g4_symlinks(&repo_root, &pkg_canon, &mut files);
            acc.skipped_file_count = acc.skipped_file_count.saturating_add(local_skipped);
            acc.scanned_file_count = files.len();
            DiffDenominator {
                files,
                accounting: acc,
                error: None,
            }
        }
        Err((exit_code, err)) => DiffDenominator {
            files: Vec::new(),
            accounting: DenominatorAccounting {
                source: DENOMINATOR_SOURCE,
                scanned_file_count: 0,
                skipped_file_count: 0,
                skipped_rule_count: 0,
                subprocess_exit_code: exit_code,
                headers_included: true,
                tests_and_gates_included: true,
            },
            error: Some(err),
        },
    }
}

/// Attach mandatory Law G4 accounting fields (`denominator`, `scanned_file_count`,
/// `skipped_file_count`, `subprocess_exit_code`) to an `Envelope`.
pub fn attach_denominator(
    envelope: crate::envelope::Envelope,
    acc: &DenominatorAccounting,
) -> crate::envelope::Envelope {
    let denom_val = crate::conventions::velum_to_value(&acc.to_json());
    let denom_obj = denom_val.get("denominator").cloned().unwrap_or(Value::Null);
    envelope
        .with_extra("denominator", denom_obj)
        .with_extra(
            "scanned_file_count",
            Value::Int(acc.scanned_file_count as i64),
        )
        .with_extra(
            "skipped_file_count",
            Value::Int(acc.skipped_file_count as i64),
        )
        .with_extra(
            "subprocess_exit_code",
            Value::Int(i64::from(acc.subprocess_exit_code)),
        )
}
