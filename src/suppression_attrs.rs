//! Multi-line balanced Rust attribute suppression detector for Probatio (`MR1-18`).
//!
//! Accumulates balanced `#[...]` / `#![...]` attributes across newlines (respecting
//! strings, raw strings, and line/block comments), recursively unwraps `cfg_attr`,
//! and flags `#[ignore]`, `#[allow(...)]`, `#[expect(...)]`, `#[cfg(any())]`,
//! and `#[cfg(false)]` (including always-false `cfg(...)` predicates) on test files,
//! inside `#[cfg(test)]` blocks, or attached directly to `#[test]` / `#[cfg(test)]` items.

use crate::suppression_cfg::{collect_rust_attr_item, is_test_marker_attr};
use crate::testcode;

/// One parsed Rust attribute spanning `start_line..=end_line` (1-based).
#[derive(Clone, Debug)]
pub(crate) struct ParsedAttr {
    pub start_line: u32,
    pub end_line: u32,
    pub inner: bool,
    pub is_test_attr: bool,
    pub attached_to_test: bool,
    pub in_macro_rules: bool,
    pub suppressions: Vec<&'static str>,
    pub snippet: String,
}

/// Scan a full Rust source string and return all parsed attributes with test-item attachment.
pub(crate) fn parse_rust_attributes(src: &str) -> Vec<ParsedAttr> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut attrs: Vec<ParsedAttr> = Vec::new();
    let mut block_start: Option<usize> = None;
    let mut macro_body_end: Option<usize> = None;
    let mut i = 0usize;
    let mut line = 1u32;

    while i < len {
        if macro_body_end.is_some_and(|end| i > end) {
            macro_body_end = None;
        }
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if let Some((next, nl, is_comment)) = skip_comment_or_string(bytes, i) {
            if !is_comment {
                finalize_block(&mut attrs, &mut block_start);
            }
            i = next;
            line += nl;
            continue;
        }
        if macro_body_end.is_none() && b == b'm' && src[i..].starts_with("macro_rules") {
            let before_ok =
                i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            if before_ok {
                if let Some((body_open, body_close)) = match_macro_rules_span(bytes, i) {
                    finalize_block(&mut attrs, &mut block_start);
                    macro_body_end = Some(body_close);
                    line += bytes[i..body_open].iter().filter(|&&c| c == b'\n').count() as u32;
                    i = body_open + 1;
                    continue;
                }
            }
        }
        if b == b'#' {
            if let Some((inner, open_bracket, open_nl)) = match_attr_open(bytes, i) {
                let start_line = line;
                let (close_idx, body_nl) = scan_balanced_bracket(bytes, open_bracket);
                let end_line = start_line + open_nl + body_nl;
                let clean = strip_rust_comments(&src[open_bracket + 1..close_idx]);
                let mut sups = Vec::new();
                collect_rust_attr_item(&clean, 0, &mut sups);
                if block_start.is_none() {
                    block_start = Some(attrs.len());
                }
                attrs.push(ParsedAttr {
                    start_line,
                    end_line,
                    inner,
                    is_test_attr: is_test_marker_attr(&clean),
                    attached_to_test: false,
                    in_macro_rules: macro_body_end.is_some(),
                    suppressions: sups,
                    snippet: compact_snippet(&src[i..=(close_idx.min(len - 1))]),
                });
                line = end_line;
                i = (close_idx + 1).min(len);
                continue;
            }
        }
        finalize_block(&mut attrs, &mut block_start);
        i += 1;
    }
    finalize_block(&mut attrs, &mut block_start);
    attrs
}

fn match_macro_rules_span(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut j = start + "macro_rules".len();
    if bytes
        .get(j)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return None;
    }
    skip_ws_and_comments(bytes, &mut j, &mut 0);
    if bytes.get(j) != Some(&b'!') {
        return None;
    }
    j += 1;
    skip_ws_and_comments(bytes, &mut j, &mut 0);
    // Optional macro identifier name (`macro_rules! skip_it { ... }`).
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        j += 1;
    }
    skip_ws_and_comments(bytes, &mut j, &mut 0);
    if !matches!(bytes.get(j), Some(b'{' | b'(' | b'[')) {
        return None;
    }
    let (close, _) = scan_balanced_bracket(bytes, j);
    Some((j, close))
}

/// Return `(start_line, pattern, snippet)` hits for suppression attributes in `src`
/// inside test context (or attached to a `#[test]` / `#[cfg(test)]` item).
pub(crate) fn rust_attr_hits(
    src: &str,
    in_test_file: bool,
    rust_test_ranges: &[(u32, u32)],
    touched_lines: Option<&[u32]>,
) -> Vec<(u32, &'static str, String)> {
    collect_scoped_hits(
        parse_rust_attributes(src),
        None,
        in_test_file,
        rust_test_ranges,
        touched_lines,
    )
}

/// Fallback scanner for a unified-diff hunk when the full `.rs` file is absent on disk.
pub(crate) fn rust_hunk_attr_hits(
    hunk_lines: &[(u32, bool, String)],
    in_test_file: bool,
    rust_test_ranges: &[(u32, u32)],
) -> Vec<(u32, &'static str, String)> {
    if hunk_lines.is_empty() {
        return Vec::new();
    }
    let mut combined = String::new();
    let mut line_map: Vec<u32> = Vec::with_capacity(hunk_lines.len());
    let mut added: Vec<u32> = Vec::new();
    for (idx, (orig_line, is_added, text)) in hunk_lines.iter().enumerate() {
        combined.push_str(text);
        combined.push('\n');
        line_map.push(*orig_line);
        if *is_added {
            added.push((idx + 1) as u32);
        }
    }
    collect_scoped_hits(
        parse_rust_attributes(&combined),
        Some(&line_map),
        in_test_file,
        rust_test_ranges,
        Some(&added),
    )
}

fn collect_scoped_hits(
    attrs: Vec<ParsedAttr>,
    line_map: Option<&[u32]>,
    in_test_file: bool,
    rust_test_ranges: &[(u32, u32)],
    touched: Option<&[u32]>,
) -> Vec<(u32, &'static str, String)> {
    let map_line = |ln: u32| -> u32 {
        line_map
            .and_then(|m| m.get(ln.saturating_sub(1) as usize).copied())
            .unwrap_or(ln)
    };
    let mut hits = Vec::new();
    for attr in attrs {
        if attr.suppressions.is_empty() {
            continue;
        }
        if let Some(lines) = touched {
            if !lines
                .iter()
                .any(|&ln| ln >= attr.start_line && ln <= attr.end_line)
            {
                continue;
            }
        }
        let macro_test_suppression = attr.in_macro_rules
            && attr.suppressions.iter().any(|p| {
                matches!(
                    *p,
                    "#[ignore]"
                        | "#[cfg(false)]"
                        | "#[cfg(any())]"
                        | "#[cfg(not(test))]"
                        | "#[cfg_attr("
                )
            });
        let in_scope = in_test_file
            || attr.attached_to_test
            || macro_test_suppression
            || (attr.start_line..=attr.end_line)
                .any(|ln| testcode::in_ranges(rust_test_ranges, map_line(ln)));
        if !in_scope {
            continue;
        }
        let orig_start = map_line(attr.start_line);
        for pat in attr.suppressions {
            if !in_test_file
                && !attr.attached_to_test
                && !(attr.start_line..=attr.end_line)
                    .any(|ln| testcode::in_ranges(rust_test_ranges, map_line(ln)))
                && matches!(pat, "#[allow(" | "#[expect(")
            {
                continue;
            }
            hits.push((orig_start, pat, attr.snippet.clone()));
        }
    }
    hits
}

fn finalize_block(attrs: &mut [ParsedAttr], block_start: &mut Option<usize>) {
    if let Some(start) = block_start.take() {
        if attrs[start..].iter().any(|a| !a.inner && a.is_test_attr) {
            for attr in &mut attrs[start..] {
                if !attr.inner {
                    attr.attached_to_test = true;
                }
            }
        }
    }
}

fn skip_ws_and_comments(bytes: &[u8], idx: &mut usize, lines: &mut u32) {
    while *idx < bytes.len() {
        if bytes[*idx].is_ascii_whitespace() {
            if bytes[*idx] == b'\n' {
                *lines += 1;
            }
            *idx += 1;
        } else if let Some((next, nl, true)) = skip_comment_or_string(bytes, *idx) {
            *idx = next;
            *lines += nl;
        } else {
            break;
        }
    }
}

fn match_attr_open(bytes: &[u8], hash_pos: usize) -> Option<(bool, usize, u32)> {
    let mut j = hash_pos + 1;
    let mut nl = 0u32;
    skip_ws_and_comments(bytes, &mut j, &mut nl);
    let inner = bytes.get(j) == Some(&b'!');
    if inner {
        j += 1;
        skip_ws_and_comments(bytes, &mut j, &mut nl);
    }
    (bytes.get(j) == Some(&b'[')).then_some((inner, j, nl))
}

fn scan_balanced_bracket(bytes: &[u8], open_bracket: usize) -> (usize, u32) {
    let mut k = open_bracket + 1;
    let mut depth = 1usize;
    let mut nl = 0u32;
    while k < bytes.len() && depth > 0 {
        if let Some((next, added_nl, _)) = skip_comment_or_string(bytes, k) {
            k = next;
            nl += added_nl;
            continue;
        }
        match bytes[k] {
            b'\n' => nl += 1,
            b'[' | b'(' | b'{' => depth += 1,
            b']' | b')' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return (k, nl);
                }
            }
            _ => {}
        }
        k += 1;
    }
    (bytes.len(), nl)
}

/// Skip a Rust line comment, nested block comment, raw string (`r#"..."#`), or
/// normal quoted string starting at `start`. Returns `(next_idx, newlines, is_comment)`.
fn skip_comment_or_string(bytes: &[u8], start: usize) -> Option<(usize, u32, bool)> {
    let len = bytes.len();
    if bytes[start] == b'/' && bytes.get(start + 1) == Some(&b'/') {
        let mut k = start + 2;
        while k < len && bytes[k] != b'\n' {
            k += 1;
        }
        return Some((k, 0, true));
    }
    if bytes[start] == b'/' && bytes.get(start + 1) == Some(&b'*') {
        let (mut k, mut depth, mut nl) = (start + 2, 1usize, 0u32);
        while k < len && depth > 0 {
            if bytes[k] == b'\n' {
                nl += 1;
                k += 1;
            } else if bytes[k] == b'/' && bytes.get(k + 1) == Some(&b'*') {
                depth += 1;
                k += 2;
            } else if bytes[k] == b'*' && bytes.get(k + 1) == Some(&b'/') {
                depth -= 1;
                k += 2;
            } else {
                k += 1;
            }
        }
        return Some((k, nl, true));
    }
    if bytes[start] == b'"' {
        let (mut k, mut nl) = (start + 1, 0u32);
        while k < len {
            match bytes[k] {
                b'\\' => k += 2,
                b'"' => return Some((k + 1, nl, false)),
                b'\n' => {
                    nl += 1;
                    k += 1;
                }
                _ => k += 1,
            }
        }
        return Some((len, nl, false));
    }
    // Rust char / byte-char literal (`'"'`, `'\''`, `b'"'`, `'\u{1F600}'`), distinct from lifetimes (`'a`).
    let char_quote = if bytes[start] == b'\'' {
        Some(start)
    } else if bytes[start] == b'b'
        && bytes.get(start + 1) == Some(&b'\'')
        && (start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_'))
    {
        Some(start + 1)
    } else {
        None
    };
    if let Some(q) = char_quote {
        if let Some(end) = rust_char_literal_end(bytes, q) {
            return Some((end, 0, false));
        }
    }
    let mut k = start + usize::from(bytes.get(start) == Some(&b'b'));
    if bytes.get(k) != Some(&b'r')
        || (start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_'))
    {
        return None;
    }
    k += 1;
    let mut hashes = 0usize;
    while bytes.get(k) == Some(&b'#') {
        hashes += 1;
        k += 1;
    }
    if bytes.get(k) != Some(&b'"') {
        return None;
    }
    k += 1;
    let mut nl = 0u32;
    while k < len {
        if bytes[k] == b'\n' {
            nl += 1;
        } else if bytes[k] == b'"' && (0..hashes).all(|h| bytes.get(k + 1 + h) == Some(&b'#')) {
            return Some((k + 1 + hashes, nl, false));
        }
        k += 1;
    }
    Some((len, nl, false))
}

fn rust_char_literal_end(bytes: &[u8], quote_pos: usize) -> Option<usize> {
    let first = *bytes.get(quote_pos + 1)?;
    if first == b'\n' || first == b'\'' {
        return None;
    }
    if first == b'\\' {
        // Escaped char (`'\''`, `'\"'`, `'\x7f'`, `'\u{1F600}'`).
        let mut k = quote_pos + 3;
        let max_k = (quote_pos + 16).min(bytes.len());
        while k < max_k {
            if bytes[k] == b'\n' {
                return None;
            }
            if bytes[k] == b'\'' {
                return Some(k + 1);
            }
            k += 1;
        }
        return None;
    }
    // Single UTF-8 scalar followed immediately by `'`.
    let slice = std::str::from_utf8(&bytes[quote_pos + 1..]).ok()?;
    let ch = slice.chars().next()?;
    let close = quote_pos + 1 + ch.len_utf8();
    (bytes.get(close) == Some(&b'\'')).then_some(close + 1)
}

fn strip_rust_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some((next, _, is_comment)) = skip_comment_or_string(bytes, i) {
            if is_comment {
                out.push(' ');
            } else {
                out.push_str(&text[i..next]);
            }
            i = next;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn compact_snippet(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= 160 {
        collapsed
    } else {
        collapsed.chars().take(160).collect()
    }
}
