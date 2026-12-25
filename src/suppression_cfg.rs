//! Rust `#[cfg(...)]` / `#[cfg_attr(...)]` / `#[ignore]` / `#[allow]` / `#[expect]` predicate
//! evaluation for `suppression_attrs` (`MR1-18`, `PR-P2-11`).
//!
//! Kept in a dedicated sibling module so both `suppression_attrs.rs` and `suppression_cfg.rs`
//! stay well under 500 executable lines of code.

const MAX_CFG_ATTR_DEPTH: usize = 16;

pub(crate) fn is_test_marker_attr(clean_body: &str) -> bool {
    let compact: String = clean_body.chars().filter(|c| !c.is_whitespace()).collect();
    let (path, args) = match compact.split_once('(') {
        Some((p, rest)) => (p, rest.strip_suffix(')').unwrap_or(rest)),
        None => (compact.as_str(), ""),
    };
    let raw_last = path.rsplit("::").next().unwrap_or(path);
    let last = raw_last.strip_prefix("r#").unwrap_or(raw_last);
    if last == "cfg" {
        return args == "test"
            || args
                .strip_prefix("all(")
                .and_then(|r| r.strip_suffix(')'))
                .is_some_and(|list| split_top_level_commas(list).contains(&"test"));
    }
    last == "test"
        || last == "bench"
        || last == "rstest"
        || last.starts_with("test_")
        || last.ends_with("_test")
}

pub(crate) fn collect_rust_attr_item(item: &str, depth: usize, out: &mut Vec<&'static str>) {
    let trimmed = item.trim();
    if trimmed.is_empty() {
        return;
    }
    if depth > MAX_CFG_ATTR_DEPTH {
        push_unique(out, "#[cfg_attr(");
        return;
    }
    let name_len = trimmed
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b':' | b'#'))
        .count();
    let raw_name = trimmed[..name_len]
        .rsplit("::")
        .next()
        .unwrap_or(&trimmed[..name_len]);
    let name = raw_name.strip_prefix("r#").unwrap_or(raw_name);
    let after = trimmed[name_len..].trim_start();
    match name {
        "ignore" if after.is_empty() || after.starts_with(['=', '(']) => {
            push_unique(out, "#[ignore]");
        }
        "allow" if after.starts_with('(') => push_unique(out, "#[allow("),
        "expect" if after.starts_with('(') => push_unique(out, "#[expect("),
        "cfg" if after.starts_with('(') => {
            let inner = strip_outer_parens(after);
            if let Some(pat) = always_false_cfg_pattern(inner, depth + 1) {
                push_unique(out, pat);
            } else if disables_under_test_cfg(inner, depth + 1) {
                push_unique(out, "#[cfg(not(test))]");
            }
        }
        "cfg_attr" if after.starts_with('(') => {
            for part in split_top_level_commas(strip_outer_parens(after))
                .into_iter()
                .skip(1)
            {
                collect_rust_attr_item(part, depth + 1, out);
            }
        }
        _ => {}
    }
}

fn always_false_cfg_pattern(expr: &str, depth: usize) -> Option<&'static str> {
    if depth > MAX_CFG_ATTR_DEPTH {
        // Fail closed on pathological nesting depth (`#[cfg(all(...17x...false))]`).
        return Some("#[cfg(false)]");
    }
    let compact: String = expr.chars().filter(|c| !c.is_whitespace()).collect();
    if compact == "false" {
        return Some("#[cfg(false)]");
    }
    if compact == "any()" {
        return Some("#[cfg(any())]");
    }
    if let Some(inner) = compact
        .strip_prefix("not(")
        .and_then(|s| s.strip_suffix(')'))
    {
        if always_true_cfg(inner, depth + 1) {
            return Some("#[cfg(false)]");
        }
    }
    if let Some(inner) = compact
        .strip_prefix("all(")
        .and_then(|s| s.strip_suffix(')'))
    {
        for part in split_top_level_commas(inner) {
            if let Some(pat) = always_false_cfg_pattern(part, depth + 1) {
                return Some(pat);
            }
        }
    }
    if let Some(inner) = compact
        .strip_prefix("any(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = split_top_level_commas(inner)
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty()
            || parts
                .iter()
                .all(|p| always_false_cfg_pattern(p, depth + 1).is_some())
        {
            return Some("#[cfg(any())]");
        }
    }
    None
}

fn always_true_cfg(expr: &str, depth: usize) -> bool {
    if depth > MAX_CFG_ATTR_DEPTH {
        return true;
    }
    let compact: String = expr.chars().filter(|c| !c.is_whitespace()).collect();
    if compact == "true" || compact == "all()" {
        return true;
    }
    if let Some(inner) = compact
        .strip_prefix("not(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return always_false_cfg_pattern(inner, depth + 1).is_some();
    }
    if let Some(inner) = compact
        .strip_prefix("all(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = split_top_level_commas(inner)
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        return parts.iter().all(|p| always_true_cfg(p, depth + 1));
    }
    if let Some(inner) = compact
        .strip_prefix("any(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return split_top_level_commas(inner)
            .into_iter()
            .any(|p| always_true_cfg(p, depth + 1));
    }
    false
}

/// True when a `cfg(...)` predicate evaluates to false whenever `cfg(test)` is active
/// (e.g. `#[cfg(not(test))]` or `#[cfg(all(..., not(test)))]`). Only reported in test scope.
fn disables_under_test_cfg(expr: &str, depth: usize) -> bool {
    if depth > MAX_CFG_ATTR_DEPTH {
        return true;
    }
    let compact: String = expr.chars().filter(|c| !c.is_whitespace()).collect();
    if compact == "not(test)" {
        return true;
    }
    if let Some(inner) = compact
        .strip_prefix("all(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return split_top_level_commas(inner)
            .into_iter()
            .any(|p| disables_under_test_cfg(p, depth + 1));
    }
    if let Some(inner) = compact
        .strip_prefix("any(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = split_top_level_commas(inner)
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        return !parts.is_empty() && parts.iter().all(|p| disables_under_test_cfg(p, depth + 1));
    }
    false
}

fn strip_outer_parens(s: &str) -> &str {
    s.strip_prefix('(')
        .map(|rest| rest.trim_end().strip_suffix(')').unwrap_or(rest))
        .unwrap_or("")
}

fn split_top_level_commas(inner: &str) -> Vec<&str> {
    let bytes = inner.as_bytes();
    let (mut parts, mut depth, mut in_str, mut start, mut i) = (Vec::new(), 0usize, false, 0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_str => i += 1,
            b'"' => in_str = !in_str,
            b'(' | b'[' | b'{' if !in_str => depth += 1,
            b')' | b']' | b'}' if !in_str => depth = depth.saturating_sub(1),
            b',' if !in_str && depth == 0 => {
                parts.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < inner.len() {
        parts.push(inner[start..].trim());
    }
    parts
}

fn push_unique(out: &mut Vec<&'static str>, pat: &'static str) {
    if !out.contains(&pat) {
        out.push(pat);
    }
}
