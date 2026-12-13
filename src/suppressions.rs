//! Pre-mutation diff suppression guard (`IDEA-12` C1).
//!
//! Optional check (`--check-suppressions` / `check_suppressions: true`) that inspects unified git
//! diff hunks touching test files (or Rust `#[cfg(test)]` / `#[test]` items) and flags newly added
//! skip/ignore directives (`#[ignore]`, `.skip(`, `@pytest.mark.skip`, `t.Skip`, `@Disabled`, ...)
//! or net-deleted assertions before mutation scoring begins.

use std::fs;
use std::path::Path;

use crate::json::Value;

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

const SKIP_PATTERNS: &[&str] = &[
    "xit(",
    "xtest(",
    "xdescribe(",
    "@pytest.mark.skip",
    "pytest.skip(",
    "@unittest.skip",
    "self.skipTest(",
    "t.Skip(",
    "t.Skipf(",
    "t.SkipNow(",
    "@Disabled",
    "@Ignore",
    "[Ignore",
    "Skip =",
    "Skip=",
    "--no-verify",
    "@ts-ignore",
    "@ts-expect-error",
    "eslint-disable",
];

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

/// Scan a unified diff (e.g. `git diff -U0 --no-renames --no-color --relative <base> --`) for
/// newly added test skips/ignores and net-deleted assertions in touched test files or Rust test
/// items.
pub fn scan_diff(package: &Path, diff: &str) -> Vec<SuppressionHit> {
    let mut hits = Vec::new();
    let mut current_file = String::new();
    let mut in_test_file = false;
    let mut rust_test_ranges: Vec<(u32, u32)> = Vec::new();
    let mut hunk_new_line = 0u32;
    let mut hunk_old_line = 0u32;
    let mut hunk_added_assertions = 0usize;
    let mut hunk_removed_assertions: Vec<(u32, &'static str, String)> = Vec::new();

    let flush_hunk = |hits: &mut Vec<SuppressionHit>,
                      file: &str,
                      added_asserts: usize,
                      removed_asserts: &mut Vec<(u32, &'static str, String)>| {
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

    for raw in diff.lines() {
        if let Some(rest) = raw.strip_prefix("+++ ") {
            flush_hunk(
                &mut hits,
                &current_file,
                hunk_added_assertions,
                &mut hunk_removed_assertions,
            );
            hunk_added_assertions = 0;
            let name = rest.split('\t').next().unwrap_or(rest).trim();
            current_file = if name == "/dev/null" {
                String::new()
            } else {
                name.strip_prefix("b/").unwrap_or(name).to_string()
            };
            in_test_file = !current_file.is_empty() && crate::testcode::is_test_path(&current_file);
            rust_test_ranges = if !in_test_file && current_file.ends_with(".rs") {
                fs::read_to_string(package.join(&current_file))
                    .ok()
                    .map(|body| crate::testcode::test_ranges(&current_file, &body))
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
                hunk_added_assertions,
                &mut hunk_removed_assertions,
            );
            hunk_added_assertions = 0;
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
            let is_test = in_test_file || crate::testcode::in_ranges(&rust_test_ranges, line_no);
            if !is_test {
                continue;
            }
            for pattern in find_suppression_patterns(added) {
                hits.push(SuppressionHit {
                    file: current_file.clone(),
                    line: line_no,
                    kind: "added_skip",
                    pattern,
                    snippet: trim_snippet(added),
                });
            }
            let code_line = strip_comment(added);
            if find_assertion_pattern(code_line).is_some() {
                hunk_added_assertions += 1;
            }
        } else if let Some(removed) = raw.strip_prefix('-') {
            let line_no = hunk_old_line.max(1);
            hunk_old_line = hunk_old_line.saturating_add(1);
            // For Rust files with inline #[cfg(test)], check proximity to hunk_new_line as well.
            let is_test = in_test_file
                || crate::testcode::in_ranges(&rust_test_ranges, hunk_new_line.max(1))
                || crate::testcode::in_ranges(&rust_test_ranges, line_no);
            if !is_test {
                continue;
            }
            let code_line = strip_comment(removed);
            if let Some(pattern) = find_assertion_pattern(code_line) {
                hunk_removed_assertions.push((line_no, pattern, trim_snippet(removed)));
            }
        } else if raw.starts_with(' ') {
            hunk_old_line = hunk_old_line.saturating_add(1);
            hunk_new_line = hunk_new_line.saturating_add(1);
        }
    }
    flush_hunk(
        &mut hits,
        &current_file,
        hunk_added_assertions,
        &mut hunk_removed_assertions,
    );
    hits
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

fn strip_comment(line: &str) -> &str {
    let trimmed = line.trim();
    if trimmed.starts_with("//") || trimmed.starts_with('#') && !trimmed.starts_with("#[") {
        return "";
    }
    trimmed
}

fn find_suppression_patterns(line: &str) -> Vec<&'static str> {
    if line.trim().is_empty() {
        return Vec::new();
    }
    let mut matched = Vec::new();
    if has_rust_attr(line, "ignore", b"]=(") {
        matched.push("#[ignore]");
    }
    if has_rust_attr(line, "allow", b"(") {
        matched.push("#[allow(");
    }
    let lower = line.to_ascii_lowercase();
    if has_hash_noqa(&lower) {
        matched.push("# noqa");
    }
    if lower.contains("gitleaks:allow") {
        matched.push("gitleaks:allow");
    }
    if has_type_ignore(&lower) {
        matched.push("# type: ignore");
    }
    if has_nolint(&lower) {
        matched.push("//nolint");
    }
    if has_standalone_dot_skip(line) {
        matched.push(".skip(");
    }
    for &pat in SKIP_PATTERNS {
        if line.contains(pat) {
            matched.push(pat);
        }
    }
    matched
}

fn has_rust_attr(line: &str, name: &str, allowed_next: &[u8]) -> bool {
    for (idx, _) in line.match_indices('#') {
        let mut rest = line[idx + 1..].trim_start();
        if let Some(inner) = rest.strip_prefix('!') {
            rest = inner.trim_start();
        }
        let Some(after_bracket) = rest.strip_prefix('[') else {
            continue;
        };
        let Some(after_name) = after_bracket.trim_start().strip_prefix(name) else {
            continue;
        };
        if after_name
            .chars()
            .next()
            .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
        {
            continue;
        }
        let next = after_name.trim_start().as_bytes().first().copied();
        if next.is_some_and(|byte| allowed_next.contains(&byte)) {
            return true;
        }
    }
    false
}

fn has_hash_noqa(lower: &str) -> bool {
    for (idx, _) in lower.match_indices('#') {
        let rest = lower[idx + 1..].trim_start();
        if let Some(after) = rest.strip_prefix("noqa") {
            if !after
                .chars()
                .next()
                .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
            {
                return true;
            }
        }
    }
    false
}

fn has_type_ignore(lower: &str) -> bool {
    for (idx, _) in lower.match_indices('#') {
        let rest = lower[idx + 1..].trim_start();
        let Some(after_type) = rest.strip_prefix("type") else {
            continue;
        };
        let Some(after_colon) = after_type.trim_start().strip_prefix(':') else {
            continue;
        };
        let Some(after_ignore) = after_colon.trim_start().strip_prefix("ignore") else {
            continue;
        };
        if !after_ignore
            .chars()
            .next()
            .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
        {
            return true;
        }
    }
    false
}

fn has_nolint(lower: &str) -> bool {
    for (idx, _) in lower.match_indices("//") {
        let rest = lower[idx + 2..].trim_start();
        if let Some(after) = rest.strip_prefix("nolint") {
            if !after
                .chars()
                .next()
                .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
            {
                return true;
            }
        }
    }
    false
}

fn has_standalone_dot_skip(line: &str) -> bool {
    for (idx, _) in line.match_indices(".skip(") {
        let before = &line[..idx];
        let is_py_skip = before.ends_with("@pytest.mark")
            || before.ends_with("@unittest")
            || (before.ends_with("pytest")
                && !before[..before.len() - "pytest".len()]
                    .chars()
                    .next_back()
                    .is_some_and(|ch| ch.is_alphanumeric() || ch == '_'));
        if !is_py_skip {
            return true;
        }
    }
    false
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_added_skips_and_deleted_assertions_in_test_files() {
        let dir = crate::testdir::TempDir::new("supp");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tests")).unwrap();
        let diff = "\
diff --git a/tests/auth_test.rs b/tests/auth_test.rs
--- a/tests/auth_test.rs
+++ b/tests/auth_test.rs
@@ -10,0 +11,1 @@
+#[ignore]
@@ -20,2 +21,0 @@
-    assert_eq!(check(1), true);
-    assert!(is_admin());
diff --git a/tests/ui.test.ts b/tests/ui.test.ts
--- a/tests/ui.test.ts
+++ b/tests/ui.test.ts
@@ -4,1 +4,1 @@
-test('validates token', () => { expect(ok).toBe(true); });
+test.skip('validates token', () => { expect(ok).toBe(true); });
diff --git a/tests/test_py.py b/tests/test_py.py
--- a/tests/test_py.py
+++ b/tests/test_py.py
@@ -1,0 +2,1 @@
+@pytest.mark.skip(reason='flaky')
diff --git a/src/auth.rs b/src/auth.rs
--- a/src/auth.rs
+++ b/src/auth.rs
@@ -5,1 +5,1 @@
-    assert!(x > 0);
+    x > 0
";
        let hits = scan_diff(&dir, diff);
        assert!(hits.iter().any(|h| h.file == "tests/auth_test.rs"
            && h.kind == "added_skip"
            && h.pattern == "#[ignore]"));
        assert_eq!(
            hits.iter()
                .filter(|h| h.file == "tests/auth_test.rs" && h.kind == "deleted_assertion")
                .count(),
            2
        );
        assert!(hits.iter().any(|h| h.file == "tests/ui.test.ts"
            && h.kind == "added_skip"
            && h.pattern == ".skip("));
        assert!(hits
            .iter()
            .any(|h| h.file == "tests/test_py.py" && h.kind == "added_skip"));
        // Production src/auth.rs outside #[cfg(test)] is not flagged as a test suppression.
        assert!(!hits.iter().any(|h| h.file == "src/auth.rs"), "{hits:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn modified_assertion_is_not_false_positive_deletion() {
        let dir = crate::testdir::TempDir::new("supp-edit");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let diff = "\
diff --git a/tests/math_test.rs b/tests/math_test.rs
--- a/tests/math_test.rs
+++ b/tests/math_test.rs
@@ -5,1 +5,1 @@
-    assert_eq!(add(1, 2), 3);
+    assert_eq!(add(1, 2), 3, \"sum mismatch\");
";
        assert!(scan_diff(&dir, diff).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn flags_rust_attr_whitespace_case_variants_and_all_patterns_on_one_line() {
        let dir = crate::testdir::TempDir::new("supp-adv");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tests")).unwrap();
        let diff = "\
diff --git a/tests/guard_test.rs b/tests/guard_test.rs
--- a/tests/guard_test.rs
+++ b/tests/guard_test.rs
@@ -1,0 +2,7 @@
+#[ ignore ]
+#[  ignore  ]
+#[ allow(dead_code) ]
+#![ allow ( unused ) ]
+#[ ignore ] #[ allow(dead_code) ] // GITLEAKS:ALLOW
+#[ignore] --no-verify
+#[ignore_custom]
diff --git a/tests/test_lint.py b/tests/test_lint.py
--- a/tests/test_lint.py
+++ b/tests/test_lint.py
@@ -1,0 +2,5 @@
+# NOQA
+x = bad()  # TYPE: IGNORE[arg-type]
+TOKEN = 'x'  # GITLEAKS:ALLOW
+y = bad()  # NOQA: F401  # type: ignore  # GITLEAKS:ALLOW
+# noqabar and # type: ignored should not trigger
";
        let hits = scan_diff(&dir, diff);
        let rs_at = |line: u32| -> Vec<&'static str> {
            hits.iter()
                .filter(|h| h.file == "tests/guard_test.rs" && h.line == line)
                .map(|h| h.pattern)
                .collect()
        };
        assert_eq!(rs_at(2), vec!["#[ignore]"]);
        assert_eq!(rs_at(3), vec!["#[ignore]"]);
        assert_eq!(rs_at(4), vec!["#[allow("]);
        assert_eq!(rs_at(5), vec!["#[allow("]);
        assert_eq!(rs_at(6), vec!["#[ignore]", "#[allow(", "gitleaks:allow"]);
        assert_eq!(rs_at(7), vec!["#[ignore]", "--no-verify"]);
        assert!(rs_at(8).is_empty(), "unrelated attribute must not match");

        let py_at = |line: u32| -> Vec<&'static str> {
            hits.iter()
                .filter(|h| h.file == "tests/test_lint.py" && h.line == line)
                .map(|h| h.pattern)
                .collect()
        };
        assert_eq!(py_at(2), vec!["# noqa"]);
        assert_eq!(py_at(3), vec!["# type: ignore"]);
        assert_eq!(py_at(4), vec!["gitleaks:allow"]);
        assert_eq!(py_at(5), vec!["# noqa", "gitleaks:allow", "# type: ignore"]);
        assert!(py_at(6).is_empty(), "partial word prefix must not match");
        let _ = fs::remove_dir_all(&dir);
    }
}
