//! Pre-mutation diff suppression guard (`IDEA-12` C1, `MR1-18`, `PR-P2-9`, `PR-P2-11`).
//!
//! Optional check (`--check-suppressions` / `check_suppressions: true`) that inspects unified git
//! diff hunks touching test files (or Rust `#[cfg(test)]` / `#[test]` / `macro_rules!` items) and
//! flags newly added skip/ignore directives or net-deleted assertions before mutation scoring.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::json::Value;
use crate::suppression_attrs;
use crate::suppression_lang::{
    find_non_rust_attr_patterns, join_backslash_continuations, strip_comments_and_strings,
    unquote_git_path,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuppressionHit {
    pub file: String,
    pub line: u32,
    pub kind: &'static str,
    pub pattern: &'static str,
    pub snippet: String,
}

impl SuppressionHit {
    pub fn to_value(&self) -> Value {
        Value::object(vec![
            ("file", Value::String(self.file.clone())),
            ("line", Value::Int(self.line as i64)),
            ("kind", Value::String(self.kind.into())),
            ("pattern", Value::String(self.pattern.into())),
            ("snippet", Value::String(self.snippet.clone())),
        ])
    }
}

const ASSERTION_PATTERNS: &[&str] = &[
    "assert!(",
    "assert_eq!(",
    "assert_ne!(",
    "debug_assert!(",
    "debug_assert_eq!(",
    "debug_assert_ne!(",
    "assert ",
    "self.assert",
    "pytest.raises(",
    "expect(",
    "assert.",
    "assert(",
    "assertEquals(",
    "assertStrictEqual(",
    "assertTrue(",
    "assertFalse(",
    "assertNotNull(",
    "assertNull(",
    "assertThrows(",
    "assertThat(",
    "Assert.",
    "t.Error(",
    "t.Errorf(",
    "t.Fatal(",
    "t.Fatalf(",
    "t.Fail(",
    "t.FailNow(",
    "require.",
];

/// Scan a unified diff for newly added test skips/ignores and net-deleted assertions.
pub fn scan_diff(package: &Path, diff: &str) -> Vec<SuppressionHit> {
    scan_diff_checked(package, diff).unwrap_or_default()
}

/// Fail-closed variant of `scan_diff` that surfaces non-UTF-8 / unreadable changed test/Rust files.
pub fn scan_diff_checked(package: &Path, diff: &str) -> Result<Vec<SuppressionHit>, String> {
    let mut hits = Vec::new();
    let mut current_file = String::new();
    let mut in_test_file = false;
    let mut file_body: Option<String> = None;
    let mut rust_test_ranges: Vec<(u32, u32)> = Vec::new();
    let mut file_added_lines: Vec<u32> = Vec::new();
    let mut hunk_rust_lines: Vec<(u32, bool, String)> = Vec::new();
    let mut hunk_added_test_lines: Vec<(u32, String)> = Vec::new();
    let mut hunk_new_line = 0u32;
    let mut hunk_old_line = 0u32;
    let mut hunk_added_assertions = 0usize;
    let mut hunk_removed_assertions: Vec<(u32, &'static str, String)> = Vec::new();
    let mut in_added_block_comment = false;
    let mut in_removed_block_comment = false;

    let flush_hunk = |hits: &mut Vec<SuppressionHit>,
                      file: &str,
                      in_test: bool,
                      has_body: bool,
                      ranges: &[(u32, u32)],
                      hunk_rust: &mut Vec<(u32, bool, String)>,
                      hunk_added_tests: &mut Vec<(u32, String)>,
                      added_asserts: usize,
                      removed_asserts: &mut Vec<(u32, &'static str, String)>| {
        for (line_no, logical_line) in join_backslash_continuations(hunk_added_tests) {
            for pattern in find_non_rust_attr_patterns(&logical_line) {
                hits.push(SuppressionHit {
                    file: file.to_string(),
                    line: line_no,
                    kind: "added_skip",
                    pattern,
                    snippet: trim_snippet(&logical_line),
                });
            }
        }
        hunk_added_tests.clear();
        if !has_body && file.ends_with(".rs") && !hunk_rust.is_empty() {
            for (line, pattern, snippet) in
                suppression_attrs::rust_hunk_attr_hits(hunk_rust, in_test, ranges)
            {
                hits.push(SuppressionHit {
                    file: file.to_string(),
                    line,
                    kind: "added_skip",
                    pattern,
                    snippet,
                });
            }
        }
        hunk_rust.clear();
        if removed_asserts.len() > added_asserts {
            for (line, pattern, snippet) in removed_asserts.drain(added_asserts..) {
                hits.push(SuppressionHit {
                    file: file.to_string(),
                    line,
                    kind: "deleted_assertion",
                    pattern,
                    snippet,
                });
            }
        }
        removed_asserts.clear();
    };

    let flush_rust_file = |hits: &mut Vec<SuppressionHit>,
                           file: &str,
                           in_test: bool,
                           body: &Option<String>,
                           ranges: &[(u32, u32)],
                           added_lines: &mut Vec<u32>| {
        if file.ends_with(".rs") && !added_lines.is_empty() {
            if let Some(text) = body.as_deref() {
                for (line, pattern, snippet) in
                    suppression_attrs::rust_attr_hits(text, in_test, ranges, Some(added_lines))
                {
                    hits.push(SuppressionHit {
                        file: file.to_string(),
                        line,
                        kind: "added_skip",
                        pattern,
                        snippet,
                    });
                }
            }
        }
        added_lines.clear();
    };

    for raw in diff.lines() {
        if let Some(rest) = raw.strip_prefix("+++ ") {
            flush_hunk(
                &mut hits,
                &current_file,
                in_test_file,
                file_body.is_some(),
                &rust_test_ranges,
                &mut hunk_rust_lines,
                &mut hunk_added_test_lines,
                hunk_added_assertions,
                &mut hunk_removed_assertions,
            );
            flush_rust_file(
                &mut hits,
                &current_file,
                in_test_file,
                &file_body,
                &rust_test_ranges,
                &mut file_added_lines,
            );
            hunk_added_assertions = 0;
            in_added_block_comment = false;
            in_removed_block_comment = false;
            current_file = unquote_git_path(rest);
            in_test_file = !current_file.is_empty() && crate::testcode::is_test_path(&current_file);
            file_body = if !current_file.is_empty()
                && (current_file.ends_with(".rs") || in_test_file)
            {
                match fs::read_to_string(package.join(&current_file)) {
                    Ok(text) => Some(text),
                    Err(e) if e.kind() == ErrorKind::NotFound => None,
                    Err(e) => {
                        return Err(format!(
                            "changed file {current_file} cannot be read as UTF-8 for suppression scan: {e}"
                        ));
                    }
                }
            } else {
                None
            };
            rust_test_ranges = if !in_test_file && current_file.ends_with(".rs") {
                file_body
                    .as_deref()
                    .map(|body| crate::testcode::test_ranges(&current_file, body))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            continue;
        }
        if raw.starts_with("--- ") {
            continue;
        }
        if let Some(rest) = raw.strip_prefix("@@ ") {
            flush_hunk(
                &mut hits,
                &current_file,
                in_test_file,
                file_body.is_some(),
                &rust_test_ranges,
                &mut hunk_rust_lines,
                &mut hunk_added_test_lines,
                hunk_added_assertions,
                &mut hunk_removed_assertions,
            );
            hunk_added_assertions = 0;
            in_added_block_comment = false;
            in_removed_block_comment = false;
            let (old_start, new_start) = parse_hunk_starts(rest);
            hunk_old_line = old_start;
            hunk_new_line = new_start;
            continue;
        }
        if current_file.is_empty() {
            continue;
        }
        if let Some(added) = raw.strip_prefix('+') {
            let line_no = hunk_new_line.max(1);
            hunk_new_line = hunk_new_line.saturating_add(1);
            if current_file.ends_with(".rs") {
                file_added_lines.push(line_no);
                hunk_rust_lines.push((line_no, true, added.to_string()));
            }
            let is_test = in_test_file || crate::testcode::in_ranges(&rust_test_ranges, line_no);
            if !is_test {
                continue;
            }
            hunk_added_test_lines.push((line_no, added.to_string()));
            let code_line = strip_comments_and_strings(added, &mut in_added_block_comment);
            if find_assertion_pattern(code_line.trim()).is_some() {
                hunk_added_assertions += 1;
            }
        } else if let Some(removed) = raw.strip_prefix('-') {
            let line_no = hunk_old_line.max(1);
            hunk_old_line = hunk_old_line.saturating_add(1);
            let is_test = in_test_file
                || crate::testcode::in_ranges(&rust_test_ranges, hunk_new_line.max(1))
                || crate::testcode::in_ranges(&rust_test_ranges, line_no);
            if !is_test {
                continue;
            }
            let code_line = strip_comments_and_strings(removed, &mut in_removed_block_comment);
            if let Some(pattern) = find_assertion_pattern(code_line.trim()) {
                hunk_removed_assertions.push((line_no, pattern, trim_snippet(removed)));
            }
        } else if let Some(ctx) = raw.strip_prefix(' ') {
            let line_no = hunk_new_line.max(1);
            if current_file.ends_with(".rs") {
                hunk_rust_lines.push((line_no, false, ctx.to_string()));
            }
            hunk_old_line = hunk_old_line.saturating_add(1);
            hunk_new_line = hunk_new_line.saturating_add(1);
        }
    }
    flush_hunk(
        &mut hits,
        &current_file,
        in_test_file,
        file_body.is_some(),
        &rust_test_ranges,
        &mut hunk_rust_lines,
        &mut hunk_added_test_lines,
        hunk_added_assertions,
        &mut hunk_removed_assertions,
    );
    flush_rust_file(
        &mut hits,
        &current_file,
        in_test_file,
        &file_body,
        &rust_test_ranges,
        &mut file_added_lines,
    );
    Ok(dedup_hits(hits))
}

/// Scan newly created untracked test files (or `#[cfg(test)]` / `#[test]` / `macro_rules!` items
/// inside untracked `.rs` files) discovered via `velum::git_union`.
pub fn scan_untracked_files(package: &Path, untracked_files: &[String]) -> Vec<SuppressionHit> {
    scan_untracked_files_checked(package, untracked_files).unwrap_or_default()
}

/// Fail-closed variant of `scan_untracked_files` surfacing non-UTF-8 untracked test/Rust files.
pub fn scan_untracked_files_checked(
    package: &Path,
    untracked_files: &[String],
) -> Result<Vec<SuppressionHit>, String> {
    let mut hits = Vec::new();
    for file in untracked_files {
        if file.starts_with(".probatio/") {
            continue;
        }
        let in_test_file = crate::testcode::is_test_path(file);
        if !in_test_file && !file.ends_with(".rs") {
            continue;
        }
        let body = match fs::read_to_string(package.join(file)) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "untracked file {file} cannot be read as UTF-8 for suppression scan: {e}"
                ));
            }
        };
        let rust_test_ranges = if !in_test_file && file.ends_with(".rs") {
            crate::testcode::test_ranges(file, &body)
        } else {
            Vec::new()
        };
        if file.ends_with(".rs") {
            for (line, pattern, snippet) in
                suppression_attrs::rust_attr_hits(&body, in_test_file, &rust_test_ranges, None)
            {
                hits.push(SuppressionHit {
                    file: file.clone(),
                    line,
                    kind: "added_skip",
                    pattern,
                    snippet,
                });
            }
        }
        let numbered: Vec<(u32, String)> = body
            .lines()
            .enumerate()
            .map(|(idx, l)| ((idx + 1) as u32, l.to_string()))
            .collect();
        for (line_no, logical_line) in join_backslash_continuations(&numbered) {
            if !(in_test_file || crate::testcode::in_ranges(&rust_test_ranges, line_no)) {
                continue;
            }
            for pattern in find_non_rust_attr_patterns(&logical_line) {
                hits.push(SuppressionHit {
                    file: file.clone(),
                    line: line_no,
                    kind: "added_skip",
                    pattern,
                    snippet: trim_snippet(&logical_line),
                });
            }
        }
    }
    Ok(dedup_hits(hits))
}

fn dedup_hits(hits: Vec<SuppressionHit>) -> Vec<SuppressionHit> {
    let mut seen = BTreeSet::new();
    hits.into_iter()
        .filter(|h| seen.insert((h.file.clone(), h.line, h.kind, h.pattern)))
        .collect()
}

fn parse_hunk_starts(header: &str) -> (u32, u32) {
    let parse_num = |token: &str| -> u32 {
        token
            .split(',')
            .next()
            .unwrap_or("")
            .parse::<u32>()
            .unwrap_or(1)
    };
    let mut old_start = 1u32;
    let mut new_start = 1u32;
    for part in header.split_whitespace() {
        if let Some(rest) = part.strip_prefix('-') {
            old_start = parse_num(rest);
        } else if let Some(rest) = part.strip_prefix('+') {
            new_start = parse_num(rest);
        }
    }
    (old_start, new_start)
}

fn find_assertion_pattern(line: &str) -> Option<&'static str> {
    if line.is_empty() {
        return None;
    }
    ASSERTION_PATTERNS
        .iter()
        .copied()
        .find(|pat| line.contains(pat))
}

fn trim_snippet(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.chars().count() <= 160 {
        trimmed.to_string()
    } else {
        trimmed.chars().take(160).collect()
    }
}
