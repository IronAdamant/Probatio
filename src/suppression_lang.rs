//! Polyglot suppression matching, comment/string stripping for assertion-delta analysis,
//! backslash line continuation joining, and git C-escaped path unquoting (`PR-P2-9`, `PR-P2-11`).

const SKIP_PATTERNS: &[&str] = &[
    "xit(",
    "xtest(",
    "xdescribe(",
    "@pytest.mark.skip",
    "@pytest.mark.xfail",
    "pytest.skip(",
    "pytest.xfail(",
    "@unittest.skip",
    "@unittest.expectedFailure",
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

/// Decode a `+++ ` path from `git diff`, handling both plain UTF-8 paths (`b/src/🦀.rs`) and
/// C-quoted paths emitted when `core.quotepath=true` (`"b/src/\360\237\246\200.rs"`).
pub fn unquote_git_path(raw: &str) -> String {
    let name = raw.split('\t').next().unwrap_or(raw).trim();
    if name == "/dev/null" {
        return String::new();
    }
    let unquoted = if name.starts_with('"') && name.ends_with('"') && name.len() >= 2 {
        decode_c_quoted(&name[1..name.len() - 1])
    } else {
        name.to_string()
    };
    unquoted
        .strip_prefix("b/")
        .or_else(|| unquoted.strip_prefix("a/"))
        .unwrap_or(&unquoted)
        .to_string()
}

fn decode_c_quoted(inner: &str) -> String {
    let bytes = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'\\' => {
                    out.push(b'\\');
                    i += 2;
                }
                b'"' => {
                    out.push(b'"');
                    i += 2;
                }
                b'n' => {
                    out.push(b'\n');
                    i += 2;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 2;
                }
                b't' => {
                    out.push(b'\t');
                    i += 2;
                }
                b'a' => {
                    out.push(0x07);
                    i += 2;
                }
                b'b' => {
                    out.push(0x08);
                    i += 2;
                }
                b'f' => {
                    out.push(0x0C);
                    i += 2;
                }
                b'v' => {
                    out.push(0x0B);
                    i += 2;
                }
                b'0'..=b'7' if i + 3 < bytes.len() => {
                    let d1 = bytes[i + 1];
                    let d2 = bytes[i + 2];
                    let d3 = bytes[i + 3];
                    if matches!(d2, b'0'..=b'7') && matches!(d3, b'0'..=b'7') {
                        let val = ((d1 - b'0') << 6) | ((d2 - b'0') << 3) | (d3 - b'0');
                        out.push(val);
                        i += 4;
                    } else {
                        out.push(bytes[i + 1]);
                        i += 2;
                    }
                }
                other => {
                    out.push(other);
                    i += 2;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Strip line comments (`//`, `#` when not `#[`), inline/multiline block comments (`/* ... */`),
/// and contents of string literals (`"..."`, `'...'`, `` `...` ``) so comment or string decoys
/// like `/* assert_eq!(1, 1); */` and `let _ = "assert_eq!(";` cannot mask deleted assertions,
/// while genuine assertions passing string args (`assert_eq!("a", "b")`) remain intact.
pub fn strip_comments_and_strings(line: &str, in_block_comment: &mut bool) -> String {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        if *in_block_comment {
            if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                *in_block_comment = false;
                out.push(' ');
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            break;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            *in_block_comment = true;
            out.push(' ');
            i += 2;
            continue;
        }
        if b == b'#' && bytes.get(i + 1) != Some(&b'[') && bytes.get(i + 1) != Some(&b'!') {
            break;
        }
        if matches!(b, b'"' | b'\'' | b'`') {
            // Rust lifetimes (`'a`, `'static`): keep intact if not a char/single-quoted string.
            if b == b'\'' && is_rust_lifetime(bytes, i) {
                out.push('\'');
                i += 1;
                continue;
            }
            let quote = b;
            out.push(quote as char);
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == quote {
                    out.push(quote as char);
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_rust_lifetime(bytes: &[u8], quote_pos: usize) -> bool {
    let mut j = quote_pos + 1;
    if j >= bytes.len() || !(bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
        return false;
    }
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        j += 1;
    }
    // Single char followed by `'` is a char literal (`'a'`), not a lifetime.
    bytes.get(j) != Some(&b'\'')
}

/// Join backslash-continued logical lines (e.g. `@pytest.mark.\` + `\n    skip`) keeping the
/// starting 1-based line number of each logical statement.
pub fn join_backslash_continuations(lines: &[(u32, String)]) -> Vec<(u32, String)> {
    let mut joined: Vec<(u32, String)> = Vec::new();
    let mut pending: Option<(u32, String)> = None;
    for (line_no, text) in lines {
        let trimmed_end = text.trim_end_matches([' ', '\t', '\r']);
        let continues = trimmed_end.ends_with('\\');
        let piece = if continues {
            &trimmed_end[..trimmed_end.len() - 1]
        } else {
            text.as_str()
        };
        match &mut pending {
            Some((_, acc)) => {
                acc.push_str(piece.trim_start());
                if !continues {
                    joined.push(pending.take().unwrap());
                }
            }
            None => {
                if continues {
                    pending = Some((*line_no, piece.to_string()));
                } else {
                    joined.push((*line_no, text.clone()));
                }
            }
        }
    }
    if let Some(rem) = pending {
        joined.push(rem);
    }
    joined
}

/// Find all non-Rust-attribute suppression patterns (Python, JS/TS, Go, Java, C#, linters) on a
/// logical line.
pub fn find_non_rust_attr_patterns(line: &str) -> Vec<&'static str> {
    if line.trim().is_empty() {
        return Vec::new();
    }
    let mut matched = Vec::new();
    let lower = line.to_ascii_lowercase();
    if has_hash_noqa(&lower) {
        push_unique(&mut matched, "# noqa");
    }
    if lower.contains("gitleaks:allow") {
        push_unique(&mut matched, "gitleaks:allow");
    }
    if has_type_ignore(&lower) {
        push_unique(&mut matched, "# type: ignore");
    }
    if has_nolint(&lower) {
        push_unique(&mut matched, "//nolint");
    }
    if has_standalone_dot_skip(line) {
        push_unique(&mut matched, ".skip(");
    }
    if has_js_only_call(line) {
        push_unique(&mut matched, ".only(");
    }
    if has_js_spaced_x_call(line) {
        push_unique(&mut matched, "xit(");
    }
    if has_js_bracket_skip_or_only(line) {
        push_unique(&mut matched, "['skip']");
    }
    if let Some(py_dec) = find_python_skip_decorator(line) {
        push_unique(&mut matched, py_dec);
    }
    for &pat in SKIP_PATTERNS {
        if line.contains(pat) {
            push_unique(&mut matched, pat);
        }
    }
    matched
}

fn push_unique(out: &mut Vec<&'static str>, pat: &'static str) {
    if !out.contains(&pat) {
        out.push(pat);
    }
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

/// Detect `.skip(` and `.skip (` (with optional whitespace before `(`) outside Python `@pytest.mark.skip` / `@unittest.skip`.
fn has_standalone_dot_skip(line: &str) -> bool {
    for (idx, _) in line.match_indices(".skip") {
        let after = line[idx + ".skip".len()..].trim_start();
        if !after.starts_with('(') {
            continue;
        }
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

/// Detect `test.only(`, `it.only(`, `describe.only(` (with optional whitespace before `(`).
fn has_js_only_call(line: &str) -> bool {
    for (idx, _) in line.match_indices(".only") {
        let after = line[idx + ".only".len()..].trim_start();
        if !after.starts_with('(') {
            continue;
        }
        let before = line[..idx].trim_end();
        for receiver in ["test", "it", "describe", "context", "suite"] {
            if let Some(pfx) = before.strip_suffix(receiver) {
                let boundary = !pfx
                    .chars()
                    .next_back()
                    .is_some_and(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$');
                if boundary {
                    return true;
                }
            }
        }
    }
    false
}

/// Detect `xit (`, `xtest (`, `xdescribe (` with whitespace between ident and `(`.
fn has_js_spaced_x_call(line: &str) -> bool {
    for kw in ["xit", "xtest", "xdescribe"] {
        for (idx, _) in line.match_indices(kw) {
            let before_ok = idx == 0
                || !line[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$' || ch == '.');
            if !before_ok {
                continue;
            }
            let after = &line[idx + kw.len()..];
            if after.starts_with(|c: char| c.is_whitespace()) && after.trim_start().starts_with('(')
            {
                return true;
            }
        }
    }
    false
}

/// Detect bracket-indexed JS/TS skips/focuses: `test['skip'](...)`, `it["skip"](...)`,
/// `describe['only'](...)`, etc.
fn has_js_bracket_skip_or_only(line: &str) -> bool {
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    for receiver in ["test", "it", "describe", "context", "suite"] {
        for prop in ["['skip']", "[\"skip\"]", "['only']", "[\"only\"]"] {
            let needle = format!("{receiver}{prop}");
            for (idx, _) in compact.match_indices(&needle) {
                let before_ok = idx == 0
                    || !compact[..idx]
                        .chars()
                        .next_back()
                        .is_some_and(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$');
                if before_ok {
                    return true;
                }
            }
        }
    }
    false
}

/// Detect imported bare Python skip/xfail decorators: `@skip(...)`, `@skipIf(...)`,
/// `@skipUnless(...)`, `@expectedFailure`, plus whitespace-separated `@pytest.mark . skip`.
fn find_python_skip_decorator(line: &str) -> Option<&'static str> {
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix('@')?;
    let compact: String = rest.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.starts_with("pytest.mark.skip") {
        return Some("@pytest.mark.skip");
    }
    if compact.starts_with("pytest.mark.xfail") {
        return Some("@pytest.mark.xfail");
    }
    if compact.starts_with("unittest.skip") {
        return Some("@unittest.skip");
    }
    if compact.starts_with("unittest.expectedFailure") {
        return Some("@unittest.expectedFailure");
    }
    for (ident, pat) in [
        ("skipIf", "@unittest.skip"),
        ("skipUnless", "@unittest.skip"),
        ("skip", "@skip"),
        ("expectedFailure", "@unittest.expectedFailure"),
        ("xfail", "@pytest.mark.xfail"),
    ] {
        if let Some(after) = compact.strip_prefix(ident) {
            if after.is_empty() || after.starts_with('(') {
                return Some(pat);
            }
        }
    }
    None
}
