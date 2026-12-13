//! MC/DC compound-boolean sub-clause isolation operators (`PB-1` `#113`).
//!
//! For R2 auth/lock guards such as `if is_admin && has_lock`, swapping `&&` -> `||` does not prove
//! that each individual sub-clause independently controls the branch outcome. MC/DC isolates each
//! sub-clause by mutating it to `true` and `false` (`True` and `False` in Python):
//!   `A && B` -> `true && B`, `false && B`, `A && true`, `A && false`
//!   `A || B` -> `true || B`, `false || B`, `A || true`, `A || false`

use crate::operators::{code_mask, mutant_id, Mutant};

pub const MCDC_TRUE: &str = "mcdc-clause-true";
pub const MCDC_FALSE: &str = "mcdc-clause-false";

/// Extract MC/DC sub-clause isolation mutants for compound boolean expressions in `file`.
pub fn mcdc_mutants(file: &str, text: &str) -> Vec<Mutant> {
    let ext = std::path::Path::new(file)
        .extension()
        .and_then(|item| item.to_str())
        .map(|item| item.to_ascii_lowercase());
    let is_python = ext.as_deref() == Some("py");
    if matches!(
        ext.as_deref(),
        Some("cob" | "cbl" | "cobol" | "s" | "asm" | "nasm" | "yasm")
    ) {
        return Vec::new();
    }
    let code = code_mask(file, text);
    let ops = find_bool_ops(text, &code, is_python);
    let mut clauses: Vec<(usize, usize)> = Vec::new();
    for (op_start, op_end) in ops {
        if let Some(span) = extract_left_clause(text, &code, op_start, is_python) {
            if !clauses.contains(&span) {
                clauses.push(span);
            }
        }
        if let Some(span) = extract_right_clause(text, &code, op_end, is_python) {
            if !clauses.contains(&span) {
                clauses.push(span);
            }
        }
    }
    clauses.sort_by_key(|(start, end)| (*start, *end));
    let (true_lit, false_lit) = if is_python {
        ("True", "False")
    } else {
        ("true", "false")
    };
    let mut found = Vec::new();
    for (start, end) in clauses {
        let original = &text[start..end];
        if !valid_clause(original, is_python) {
            continue;
        }
        let line = text[..start].bytes().filter(|byte| *byte == b'\n').count() as u32 + 1;
        for (op, replacement) in [(MCDC_TRUE, true_lit), (MCDC_FALSE, false_lit)] {
            let id = mutant_id(file, start, end, op);
            found.push(Mutant {
                id,
                file: file.to_string(),
                line,
                start,
                end,
                op: op.to_string(),
                original: original.to_string(),
                replacement: replacement.to_string(),
            });
        }
    }
    found
}

fn find_bool_ops(text: &str, code: &[bool], is_python: bool) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut ops = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !code[i] {
            i += 1;
            continue;
        }
        if is_python {
            for kw in ["and", "or"] {
                if text[i..].starts_with(kw) {
                    let end = i + kw.len();
                    if word_edge(text, i, end) && code[i..end].iter().all(|bit| *bit) {
                        ops.push((i, end));
                        i = end;
                        continue;
                    }
                }
            }
            i += 1;
        } else if (text[i..].starts_with("&&") || text[i..].starts_with("||"))
            && code.get(i + 1).copied().unwrap_or(false)
            && !is_blocked_clike_op(text, i, &text[i..i + 2])
        {
            ops.push((i, i + 2));
            i += 2;
        } else {
            i += 1;
        }
    }
    ops
}

fn is_blocked_clike_op(text: &str, index: usize, op: &str) -> bool {
    let prev = text[..index].chars().next_back().unwrap_or(' ');
    let next = text[index + 2..].chars().next().unwrap_or(' ');
    if op == "&&" && (prev == '&' || next == '&') {
        return true;
    }
    if op == "||" && (prev == '|' || next == '|') {
        return true;
    }
    let before = text[..index].trim_end();
    let Some(last) = before.chars().next_back() else {
        return true;
    };
    if "(,={;[:!|&<>+-*/%^~".contains(last) {
        return true;
    }
    if last.is_ascii_alphanumeric() || last == '_' {
        let start = before
            .rfind(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .map(|at| at + 1)
            .unwrap_or(0);
        if matches!(
            &before[start..],
            "move"
                | "return"
                | "async"
                | "yield"
                | "in"
                | "else"
                | "break"
                | "match"
                | "if"
                | "while"
        ) {
            return true;
        }
    }
    false
}

fn extract_left_clause(
    text: &str,
    code: &[bool],
    op_start: usize,
    is_python: bool,
) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut i = op_start;
    let mut boundary = 0usize;
    while i > 0 {
        i -= 1;
        if !code[i] {
            continue;
        }
        match bytes[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' => {
                if depth == 0 {
                    boundary = i + 1;
                    break;
                }
                depth -= 1;
            }
            b';' | b',' | b'?' | b':' if depth == 0 => {
                // Allow Rust `::` path separator inside a clause!
                if bytes[i] == b':'
                    && (i > 0 && bytes[i - 1] == b':' || bytes.get(i + 1) == Some(&b':'))
                {
                    continue;
                }
                boundary = i + 1;
                break;
            }
            b'=' if depth == 0 => {
                // Stop on assignment `=`, `+=`, `=>`, NOT on comparison `==`, `!=`, `<=`, `>=`.
                let prev = if i > 0 { bytes[i - 1] } else { b' ' };
                let next = bytes.get(i + 1).copied().unwrap_or(b' ');
                let is_cmp = matches!(prev, b'=' | b'!' | b'<' | b'>') || next == b'=';
                if !is_cmp {
                    // Rust `if let Some(v) = opt && cond`: the whole left operand is a let-binding,
                    // not a boolean expression that can be replaced with `true`/`false`.
                    if !is_python && is_let_chain_lhs(text, i) {
                        return None;
                    }
                    boundary = i + 1;
                    break;
                }
            }
            b'&' if depth == 0 && !is_python && i > 0 && bytes[i - 1] == b'&' => {
                boundary = i + 1;
                break;
            }
            b'|' if depth == 0 && !is_python && i > 0 && bytes[i - 1] == b'|' => {
                boundary = i + 1;
                break;
            }
            b'\n' if depth == 0 && is_python => {
                let before_nl = text[..i].trim_end();
                if !before_nl.ends_with('\\') {
                    boundary = i + 1;
                    break;
                }
            }
            _ if depth == 0 => {
                if let Some(after_kw) = keyword_boundary_ending_at(text, i + 1, is_python) {
                    boundary = after_kw;
                    break;
                }
            }
            _ => {}
        }
    }
    trim_span(text, boundary, op_start)
}

fn extract_right_clause(
    text: &str,
    code: &[bool],
    op_end: usize,
    is_python: bool,
) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut i = op_end;
    let mut boundary = bytes.len();
    while i < bytes.len() {
        if !code[i] {
            i += 1;
            continue;
        }
        match bytes[i] {
            b'(' | b'[' | b'{' => {
                // In Rust/Go/etc. `if a && b {` opens the `if` body at depth 0!
                if bytes[i] == b'{' && depth == 0 {
                    boundary = i;
                    break;
                }
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                if depth == 0 {
                    boundary = i;
                    break;
                }
                depth -= 1;
                i += 1;
            }
            b';' | b',' | b'?' if depth == 0 => {
                boundary = i;
                break;
            }
            b':' if depth == 0 => {
                let is_double = bytes.get(i + 1) == Some(&b':') || (i > 0 && bytes[i - 1] == b':');
                if !is_double {
                    boundary = i;
                    break;
                }
                i += 1;
            }
            b'&' if depth == 0 && !is_python && bytes.get(i + 1) == Some(&b'&') => {
                boundary = i;
                break;
            }
            b'|' if depth == 0 && !is_python && bytes.get(i + 1) == Some(&b'|') => {
                boundary = i;
                break;
            }
            b'\n' if depth == 0 && is_python => {
                let before_nl = text[..i].trim_end();
                if !before_nl.ends_with('\\') {
                    boundary = i;
                    break;
                }
                i += 1;
            }
            _ if depth == 0 => {
                if is_python
                    && (starts_kw(text, i, "and")
                        || starts_kw(text, i, "or")
                        || starts_kw(text, i, "if")
                        || starts_kw(text, i, "else"))
                {
                    boundary = i;
                    break;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    trim_span(text, op_end, boundary)
}

fn keyword_boundary_ending_at(text: &str, end: usize, is_python: bool) -> Option<usize> {
    let keywords: &[&str] = if is_python {
        &[
            "and", "or", "if", "elif", "while", "return", "assert", "else", "yield", "lambda",
        ]
    } else {
        &[
            "if", "while", "return", "else", "match", "case", "yield", "throw", "assert",
        ]
    };
    for kw in keywords {
        if end >= kw.len() && &text[end - kw.len()..end] == *kw {
            let start = end - kw.len();
            if word_edge(text, start, end) {
                return Some(end);
            }
        }
    }
    None
}

fn starts_kw(text: &str, at: usize, kw: &str) -> bool {
    text[at..].starts_with(kw) && word_edge(text, at, at + kw.len())
}

fn trim_span(text: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    if start >= end || end > text.len() {
        return None;
    }
    let slice = &text[start..end];
    let lead = slice.len() - slice.trim_start().len();
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        return None;
    }
    let real_start = start + lead;
    let real_end = real_start + trimmed.len();
    Some((real_start, real_end))
}

fn valid_clause(clause: &str, is_python: bool) -> bool {
    let trimmed = clause.trim();
    if trimmed.is_empty() {
        return false;
    }
    if matches!(trimmed, "true" | "false" | "True" | "False") {
        return false;
    }
    // Never replace Rust `let pat = expr` inside `if let Some(x) = y && cond`.
    if !is_python && (trimmed.starts_with("let ") || trimmed.starts_with("let\t")) {
        return false;
    }
    true
}

fn is_let_chain_lhs(text: &str, eq_pos: usize) -> bool {
    let prefix = &text[..eq_pos];
    let stmt_start = prefix
        .rfind([';', '{', '}', '\n'])
        .map(|pos| pos + 1)
        .unwrap_or(0);
    let mut slice = &prefix[stmt_start..];
    if let Some(pos) = slice.rfind("&&") {
        slice = &slice[pos + 2..];
    }
    if let Some(pos) = slice.rfind("||") {
        slice = &slice[pos + 2..];
    }
    let trimmed = slice.trim_start();
    let trimmed = trimmed
        .strip_prefix("if")
        .or_else(|| trimmed.strip_prefix("while"))
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map(str::trim_start)
        .unwrap_or(trimmed);
    trimmed.starts_with("let")
        && trimmed
            .get(3..)
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

fn word_edge(text: &str, start: usize, end: usize) -> bool {
    let ident = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
    let before = if start == 0 {
        None
    } else {
        text[..start].chars().next_back()
    };
    let after = text[end..].chars().next();
    !before.is_some_and(ident) && !after.is_some_and(ident)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operators::apply;

    #[test]
    fn isolates_both_sub_clauses_of_and_and_or_guards() {
        let rust = "fn authorize(is_admin: bool, has_lock: bool) -> bool {\n    if is_admin && has_lock {\n        return true;\n    }\n    is_admin || has_lock\n}\n";
        let mutants = mcdc_mutants("src/auth/guard.rs", rust);
        let applied: Vec<String> = mutants
            .iter()
            .map(|m| apply(rust, m.start, m.end, &m.replacement))
            .collect();
        assert!(applied.iter().any(|s| s.contains("if true && has_lock")));
        assert!(applied.iter().any(|s| s.contains("if false && has_lock")));
        assert!(applied.iter().any(|s| s.contains("if is_admin && true")));
        assert!(applied.iter().any(|s| s.contains("if is_admin && false")));
        assert!(applied.iter().any(|s| s.contains("true || has_lock")));
        assert!(applied.iter().any(|s| s.contains("false || has_lock")));
        assert!(applied.iter().any(|s| s.contains("is_admin || true")));
        assert!(applied.iter().any(|s| s.contains("is_admin || false")));
        assert_eq!(mutants.len(), 8);
    }

    #[test]
    fn deduplicates_three_clause_chains_and_skips_let_chains_and_closures() {
        let rust = "fn guard(a: bool, b: bool, c: bool, opt: Option<u32>) -> bool {\n    let f = || a;\n    if let Some(v) = opt && v > 0 {\n        return a && b && c;\n    }\n    f()\n}\n";
        let mutants = mcdc_mutants("src/lock.rs", rust);
        assert!(
            !mutants.iter().any(|m| m.original.starts_with("let ")),
            "let-chain binding must not be replaced: {mutants:?}"
        );
        assert!(mutants
            .iter()
            .any(|m| m.original == "v > 0" && m.replacement == "true"));
        assert!(mutants
            .iter()
            .any(|m| m.original == "v > 0" && m.replacement == "false"));
        let b_true = mutants
            .iter()
            .filter(|m| m.original == "b" && m.op == MCDC_TRUE)
            .count();
        assert_eq!(b_true, 1, "middle clause must not duplicate");
        assert_eq!(mutants.len(), 8, "{mutants:?}");
    }

    #[test]
    fn supports_python_and_or_guards() {
        let py = "def can_write(is_owner, locked):\n    if is_owner and not locked:\n        return True\n    return False\n";
        let mutants = mcdc_mutants("auth/lock.py", py);
        let applied: Vec<String> = mutants
            .iter()
            .map(|m| apply(py, m.start, m.end, &m.replacement))
            .collect();
        assert!(applied
            .iter()
            .any(|s| s.contains("if True and not locked:")));
        assert!(applied
            .iter()
            .any(|s| s.contains("if False and not locked:")));
        assert!(applied.iter().any(|s| s.contains("if is_owner and True:")));
        assert!(applied.iter().any(|s| s.contains("if is_owner and False:")));
        assert_eq!(mutants.len(), 4);
    }
}
