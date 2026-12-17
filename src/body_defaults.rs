//! Polyglot whole-function `body-to-default` (`testsCannotFail`) mutation generator.
//!
//! Replaces the entire body of a changed function/method with a type-valid default return so
//! tests that reach the function without asserting its effects are exposed immediately.
//! Supports Rust, Python, TypeScript/JavaScript, Go, Java, and C#.

use crate::operators::{code_mask, mutant_id, Mutant, BODY_DEFAULT};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Python,
    TsJs,
    Go,
    Java,
    CSharp,
}

fn detect_lang(file: &str) -> Option<Lang> {
    let lower = file.to_ascii_lowercase();
    if lower.ends_with(".d.ts") {
        return None;
    }
    let ext = std::path::Path::new(&lower)
        .extension()
        .and_then(|item| item.to_str())?;
    match ext {
        "rs" => Some(Lang::Rust),
        "py" => Some(Lang::Python),
        "ts" | "tsx" | "mts" | "cts" | "js" | "mjs" | "cjs" | "jsx" => Some(Lang::TsJs),
        "go" => Some(Lang::Go),
        "java" => Some(Lang::Java),
        "cs" => Some(Lang::CSharp),
        _ => None,
    }
}

/// Generate one `body-to-default` mutant per changed function/method in supported languages.
pub fn body_defaults(file: &str, text: &str, changed: &[u32]) -> Vec<Mutant> {
    if changed.is_empty() {
        return Vec::new();
    }
    match detect_lang(file) {
        Some(Lang::Rust) => rust_body_defaults(file, text, changed),
        Some(Lang::Python) => python_body_defaults(file, text, changed),
        Some(Lang::TsJs) => ts_js_body_defaults(file, text, changed),
        Some(Lang::Go) => go_body_defaults(file, text, changed),
        Some(Lang::Java) => java_cs_body_defaults(file, text, changed, false),
        Some(Lang::CSharp) => java_cs_body_defaults(file, text, changed, true),
        None => Vec::new(),
    }
}

fn push_body_mutant(
    found: &mut Vec<Mutant>,
    file: &str,
    text: &str,
    start: usize,
    end: usize,
    replacement: &str,
) {
    if found
        .iter()
        .any(|item| item.start == start && item.end == end)
    {
        return;
    }
    if text.get(start..end).map(str::trim) == Some(replacement.trim()) {
        return;
    }
    let line = line_of(text, start);
    let id = mutant_id(file, start, end, BODY_DEFAULT);
    found.push(Mutant {
        id,
        file: file.to_string(),
        line,
        start,
        end,
        op: BODY_DEFAULT.to_string(),
        original: text[start..end].to_string(),
        replacement: replacement.to_string(),
    });
}

fn line_of(text: &str, offset: usize) -> u32 {
    text[..offset.min(text.len())]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count() as u32
        + 1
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

fn match_delim(bytes: &[u8], code: &[bool], open: usize, left: u8, right: u8) -> Option<usize> {
    let mut depth = 0i32;
    for (at, byte) in bytes.iter().enumerate().skip(open) {
        if !code.get(at).copied().unwrap_or(false) {
            continue;
        }
        if *byte == left {
            depth += 1;
        } else if *byte == right {
            depth -= 1;
            if depth == 0 {
                return Some(at);
            }
        }
    }
    None
}

fn rust_body_defaults(file: &str, text: &str, changed: &[u32]) -> Vec<Mutant> {
    let code = code_mask(file, text);
    let bytes = text.as_bytes();
    let is_code = |at: usize| code.get(at).copied().unwrap_or(false);
    let mut found = Vec::new();
    let mut index = 0;
    while let Some(offset) = text.get(index..).and_then(|rest| rest.find("fn")) {
        let at = index + offset;
        index = at + 2;
        if !is_code(at) || !word_edge(text, at, at + 2) {
            continue;
        }
        let rest = &text[at + 2..];
        let name_start = at + 2 + (rest.len() - rest.trim_start().len());
        let name_len = text[name_start..]
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if name_len == 0 {
            continue;
        }
        let name = &text[name_start..name_start + name_len];
        let Some(open) =
            (name_start + name_len..bytes.len()).find(|pos| is_code(*pos) && bytes[*pos] == b'(')
        else {
            continue;
        };
        let Some(close) = match_delim(bytes, &code, open, b'(', b')') else {
            continue;
        };
        let mut depth = 0i32;
        let mut brace = None;
        for (pos, byte) in bytes.iter().enumerate().skip(close + 1) {
            if !is_code(pos) {
                continue;
            }
            match byte {
                b'(' | b'[' | b'<' => depth += 1,
                b')' | b']' => depth -= 1,
                b'>' if pos > 0 && bytes[pos - 1] != b'-' => depth -= 1,
                b'{' if depth <= 0 => {
                    brace = Some(pos);
                    break;
                }
                b';' if depth <= 0 => break,
                _ => {}
            }
        }
        let Some(brace) = brace else { continue };
        let Some(close_brace) = match_delim(bytes, &code, brace, b'{', b'}') else {
            continue;
        };
        let end = close_brace + 1;
        let (first, last) = (line_of(text, brace), line_of(text, close_brace));
        if name == "main" || !changed.iter().any(|line| (first..=last).contains(line)) {
            continue;
        }
        let body = &text[brace..end];
        if body[1..body.len() - 1].trim().is_empty() {
            continue;
        }
        let signature = &text[close + 1..brace];
        let returns = signature
            .split_once("->")
            .map(|(_, ret)| ret.split(" where").next().unwrap_or("").trim())
            .unwrap_or("");
        let refused = ["impl ", "dyn ", "Self", "&mut", "&'a mut"];
        if returns == "!" || refused.iter().any(|word| returns.contains(word)) {
            continue;
        }
        let replacement = if returns.is_empty() || returns == "()" {
            "{}"
        } else if returns
            .split('<')
            .next()
            .unwrap_or("")
            .trim()
            .ends_with("Result")
        {
            "{ Ok(Default::default()) }"
        } else {
            "{ Default::default() }"
        };
        push_body_mutant(&mut found, file, text, brace, end, replacement);
        index = brace + 1;
    }
    found
}

fn python_mask(text: &str) -> Vec<bool> {
    let bytes = text.as_bytes();
    let mut code = vec![false; bytes.len()];
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            if bytes.get(i + 1) == Some(&q) && bytes.get(i + 2) == Some(&q) {
                i += 3;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == q && bytes.get(i + 1) == Some(&q) && bytes.get(i + 2) == Some(&q)
                    {
                        i += 3;
                        break;
                    }
                    i += 1;
                }
            } else {
                i += 1;
                while i < bytes.len() && bytes[i] != q && bytes[i] != b'\n' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i = (i + 1).min(bytes.len());
            }
            continue;
        }
        code[i] = true;
        i += 1;
    }
    code
}

fn python_body_defaults(file: &str, text: &str, changed: &[u32]) -> Vec<Mutant> {
    let code = python_mask(text);
    let bytes = text.as_bytes();
    let is_code = |at: usize| code.get(at).copied().unwrap_or(false);
    let mut found = Vec::new();
    let mut index = 0;
    while let Some(offset) = text.get(index..).and_then(|rest| rest.find("def")) {
        let at = index + offset;
        index = at + 3;
        if !is_code(at) || !word_edge(text, at, at + 3) {
            continue;
        }
        let line_start = text[..at].rfind('\n').map(|pos| pos + 1).unwrap_or(0);
        let prefix = &text[line_start..at];
        let trimmed_prefix = prefix.trim();
        if !trimmed_prefix.is_empty() && trimmed_prefix != "async" {
            continue;
        }
        let header_indent = indent_cols(prefix);
        let rest = &text[at + 3..];
        let name_start = at + 3 + (rest.len() - rest.trim_start().len());
        let name_len = text[name_start..]
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if name_len == 0 {
            continue;
        }
        let name = &text[name_start..name_start + name_len];
        if name == "main" {
            continue;
        }
        let Some(open) =
            (name_start + name_len..bytes.len()).find(|pos| is_code(*pos) && bytes[*pos] == b'(')
        else {
            continue;
        };
        let Some(close) = match_delim(bytes, &code, open, b'(', b')') else {
            continue;
        };
        let mut depth = 0i32;
        let mut colon = None;
        for (pos, byte) in bytes.iter().enumerate().skip(close + 1) {
            if !is_code(pos) {
                continue;
            }
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b':' if depth <= 0 => {
                    colon = Some(pos);
                    break;
                }
                _ => {}
            }
        }
        let Some(colon) = colon else { continue };
        let ret_ann = text[close + 1..colon]
            .split_once("->")
            .map(|(_, ret)| ret.trim())
            .unwrap_or("");
        let stmt = python_default_stmt(ret_ann);
        let header_eol = text[colon + 1..]
            .find('\n')
            .map(|rel| colon + 1 + rel)
            .unwrap_or(text.len());
        let inline_raw = &text[colon + 1..header_eol];
        let inline_code = inline_raw.split('#').next().unwrap_or("").trim();
        if !inline_code.is_empty() {
            let line = line_of(text, colon);
            if !changed.contains(&line) || is_trivial_python_body(inline_code) {
                continue;
            }
            let body_start = colon + 1 + (inline_raw.len() - inline_raw.trim_start().len());
            let body_end = colon + 1 + inline_raw.trim_end().len();
            push_body_mutant(&mut found, file, text, body_start, body_end, stmt);
            continue;
        }
        let mut pos = if header_eol < text.len() {
            header_eol + 1
        } else {
            continue;
        };
        let mut body_start = None;
        let mut body_indent_cols = None;
        let mut body_indent_str = String::new();
        let mut last_body_end = None;
        while pos < text.len() {
            let eol = text[pos..]
                .find('\n')
                .map(|rel| pos + rel)
                .unwrap_or(text.len());
            let raw_line = &text[pos..eol];
            let trimmed = raw_line.trim();
            let line_has_code = (pos..eol).any(is_code);
            if trimmed.is_empty() || (trimmed.starts_with('#') && !line_has_code) {
                pos = (eol + 1).min(text.len());
                continue;
            }
            if !line_has_code {
                // Continuation of a multi-line string inside the body.
                if body_start.is_some() {
                    last_body_end = Some(pos + raw_line.trim_end_matches('\r').len());
                    pos = (eol + 1).min(text.len());
                    continue;
                }
                break;
            }
            let cols = indent_cols(raw_line);
            match body_indent_cols {
                None => {
                    if cols <= header_indent {
                        break;
                    }
                    let ws_len = raw_line.len() - raw_line.trim_start().len();
                    body_indent_cols = Some(cols);
                    body_indent_str = raw_line[..ws_len].to_string();
                    body_start = Some(pos);
                    last_body_end = Some(pos + raw_line.trim_end_matches('\r').len());
                }
                Some(min_cols) => {
                    if cols < min_cols {
                        break;
                    }
                    last_body_end = Some(pos + raw_line.trim_end_matches('\r').len());
                }
            }
            if eol == text.len() {
                break;
            }
            pos = eol + 1;
        }
        let (Some(start), Some(end)) = (body_start, last_body_end) else {
            continue;
        };
        let (first, last) = (line_of(text, start), line_of(text, end.saturating_sub(1)));
        if !changed.iter().any(|line| (first..=last).contains(line)) {
            continue;
        }
        let body_text = text[start..end].trim();
        if is_trivial_python_body(body_text) {
            continue;
        }
        let replacement = format!("{body_indent_str}{stmt}");
        push_body_mutant(&mut found, file, text, start, end, &replacement);
    }
    found
}

fn indent_cols(line: &str) -> usize {
    let mut cols = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => cols += 1,
            '\t' => cols += 4,
            _ => break,
        }
    }
    cols
}

fn is_trivial_python_body(body: &str) -> bool {
    matches!(
        body,
        "pass" | "..." | "return" | "return None" | "raise NotImplementedError"
    )
}

fn python_default_stmt(ret: &str) -> &'static str {
    let base = ret.split('[').next().unwrap_or(ret).trim();
    match base {
        "None" => "pass",
        "bool" => "return False",
        "int" => "return 0",
        "float" => "return 0.0",
        "str" => "return \"\"",
        "bytes" => "return b\"\"",
        "list" | "List" => "return []",
        "dict" | "Dict" => "return {}",
        "set" | "Set" => "return set()",
        "tuple" | "Tuple" => "return ()",
        _ => "return None",
    }
}

fn backtick_clike_mask(text: &str) -> Vec<bool> {
    let bytes = text.as_bytes();
    let mut code = vec![false; bytes.len()];
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            while i < bytes.len() && bytes[i] != q {
                if bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            continue;
        }
        if bytes[i] == b'`' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'`' {
                if bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            continue;
        }
        code[i] = true;
        i += 1;
    }
    code
}

fn ts_js_body_defaults(file: &str, text: &str, changed: &[u32]) -> Vec<Mutant> {
    let code = backtick_clike_mask(text);
    let bytes = text.as_bytes();
    let is_code = |at: usize| code.get(at).copied().unwrap_or(false);
    let lower = file.to_ascii_lowercase();
    let is_ts = lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".mts")
        || lower.ends_with(".cts");
    let mut found = Vec::new();

    // 1. Named `function` declarations.
    let mut index = 0;
    while let Some(offset) = text.get(index..).and_then(|rest| rest.find("function")) {
        let at = index + offset;
        index = at + 8;
        if !is_code(at) || !word_edge(text, at, at + 8) {
            continue;
        }
        let after = text[at + 8..].trim_start();
        if after.starts_with('*') {
            continue; // generator
        }
        let name_start = at + 8 + (text[at + 8..].len() - after.len());
        let name_len = text[name_start..]
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'$')
            .count();
        if name_len == 0 {
            continue;
        }
        let name = &text[name_start..name_start + name_len];
        if name == "main" {
            continue;
        }
        let is_async = prev_word(text, at) == Some("async");
        if let Some((brace, end, ret)) =
            find_ts_signature_body(text, bytes, &code, name_start + name_len)
        {
            try_push_ts_body(
                &mut found, file, text, changed, brace, end, ret, is_ts, is_async,
            );
            index = brace + 1;
        }
    }

    // 2. Named arrow functions: `(const|let|var) name = [async] (...)[: Ret] => { ... }`
    let mut pos = 0;
    while let Some(offset) = text.get(pos..).and_then(|rest| rest.find("=>")) {
        let arrow = pos + offset;
        pos = arrow + 2;
        if !is_code(arrow) {
            continue;
        }
        let after = &text[arrow + 2..];
        let ws = after.len() - after.trim_start().len();
        let brace = arrow + 2 + ws;
        if bytes.get(brace) != Some(&b'{') || !is_code(brace) {
            continue;
        }
        let Some(close_brace) = match_delim(bytes, &code, brace, b'{', b'}') else {
            continue;
        };
        if ts_after_arrow_type_literal(text, bytes, &code, close_brace + 1) {
            continue;
        }
        let Some(head) = find_named_arrow_head(text, bytes, &code, arrow) else {
            continue;
        };
        let rhs = head.split_once('=').map(|(_, r)| r.trim()).unwrap_or("");
        let is_async = rhs.starts_with("async ");
        let ret = extract_arrow_return_type(rhs);
        try_push_ts_body(
            &mut found,
            file,
            text,
            changed,
            brace,
            close_brace + 1,
            ret,
            is_ts,
            is_async,
        );
    }

    // 3. Class methods inside `class ... { ... }`.
    let mut cpos = 0;
    while let Some(offset) = text.get(cpos..).and_then(|rest| rest.find("class")) {
        let at = cpos + offset;
        cpos = at + 5;
        if !is_code(at) || !word_edge(text, at, at + 5) {
            continue;
        }
        let Some(class_open) = (at + 5..bytes.len()).find(|p| is_code(*p) && bytes[*p] == b'{')
        else {
            continue;
        };
        let Some(class_close) = match_delim(bytes, &code, class_open, b'{', b'}') else {
            continue;
        };
        scan_ts_class_methods(
            &mut found,
            file,
            text,
            bytes,
            &code,
            class_open + 1,
            class_close,
            changed,
            is_ts,
        );
    }

    found
}

#[allow(clippy::too_many_arguments)]
fn scan_ts_class_methods(
    found: &mut Vec<Mutant>,
    file: &str,
    text: &str,
    bytes: &[u8],
    code: &[bool],
    start: usize,
    end: usize,
    changed: &[u32],
    is_ts: bool,
) {
    let mut depth = 0i32;
    let mut i = start;
    while i < end {
        if !code[i] {
            i += 1;
            continue;
        }
        match bytes[i] {
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                i += 1;
            }
            b'(' if depth == 0 => {
                if let Some((name, name_start)) = ident_before(text, i) {
                    const SKIP: &[&str] = &[
                        "constructor",
                        "if",
                        "for",
                        "while",
                        "switch",
                        "catch",
                        "with",
                        "return",
                        "function",
                        "set",
                        "main",
                    ];
                    if !SKIP.contains(&name) && member_prefix_ok(text, name_start) {
                        let is_async = prev_word(text, name_start) == Some("async");
                        if let Some((brace, body_end, ret)) =
                            find_ts_signature_body(text, bytes, code, name_start + name.len())
                        {
                            if body_end <= end {
                                try_push_ts_body(
                                    found, file, text, changed, brace, body_end, ret, is_ts,
                                    is_async,
                                );
                                i = body_end;
                                continue;
                            }
                        }
                    }
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
}

fn member_prefix_ok(text: &str, name_start: usize) -> bool {
    let line_start = text[..name_start].rfind('\n').map(|p| p + 1).unwrap_or(0);
    let before = text[line_start..name_start].trim();
    if before.is_empty() {
        return true;
    }
    before.split_whitespace().all(|word| {
        matches!(
            word,
            "public"
                | "private"
                | "protected"
                | "static"
                | "async"
                | "override"
                | "readonly"
                | "get"
        )
    })
}

fn find_ts_signature_body<'a>(
    text: &'a str,
    bytes: &[u8],
    code: &[bool],
    after_name: usize,
) -> Option<(usize, usize, &'a str)> {
    let mut i = after_name;
    let mut angle = 0i32;
    let mut open = None;
    while i < bytes.len() {
        if !code[i] {
            i += 1;
            continue;
        }
        match bytes[i] {
            b'<' => angle += 1,
            b'>' if angle > 0 => angle -= 1,
            b'(' if angle == 0 => {
                open = Some(i);
                break;
            }
            b'{' | b';' if angle == 0 => return None,
            _ => {}
        }
        i += 1;
    }
    let open = open?;
    let close = match_delim(bytes, code, open, b'(', b')')?;
    let mut depth = 0i32;
    let mut brace = None;
    let mut pos = close + 1;
    while pos < bytes.len() {
        if !code[pos] {
            pos += 1;
            continue;
        }
        match bytes[pos] {
            b'(' | b'[' | b'<' => depth += 1,
            b')' | b']' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            b'>' if pos > 0 && bytes[pos - 1] != b'=' => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            b'{' if depth == 0 => {
                if ts_brace_is_type_literal(text, bytes, code, close + 1, pos) {
                    let obj_close = match_delim(bytes, code, pos, b'{', b'}')?;
                    pos = obj_close + 1;
                    continue;
                }
                brace = Some(pos);
                break;
            }
            b';' if depth == 0 => return None,
            _ => {}
        }
        pos += 1;
    }
    let brace = brace?;
    let close_brace = match_delim(bytes, code, brace, b'{', b'}')?;
    let sig = text[close + 1..brace].trim();
    let ret = sig.strip_prefix(':').map(str::trim).unwrap_or("");
    Some((brace, close_brace + 1, ret))
}

/// True when `{` at `brace_pos` inside a TypeScript signature starts an object type literal
/// (e.g. `: { name: string }`, `| { ok: boolean }`, `& { id: number }`, `? { a: number }`,
/// `=> { x: number }`) rather than the function body.
fn ts_brace_is_type_literal(
    text: &str,
    bytes: &[u8],
    code: &[bool],
    sig_start: usize,
    brace_pos: usize,
) -> bool {
    let mut back = brace_pos;
    while back > sig_start {
        back -= 1;
        if !code[back] || bytes[back].is_ascii_whitespace() {
            continue;
        }
        if matches!(bytes[back], b':' | b'|' | b'&' | b'?') {
            return true;
        }
        if bytes[back] == b'>' && back > sig_start && bytes[back - 1] == b'=' && code[back - 1] {
            return true;
        }
        if bytes[back].is_ascii_alphanumeric() || bytes[back] == b'_' {
            let mut word_start = back;
            while word_start > sig_start
                && code[word_start - 1]
                && (bytes[word_start - 1].is_ascii_alphanumeric() || bytes[word_start - 1] == b'_')
            {
                word_start -= 1;
            }
            let word = &text[word_start..=back];
            return matches!(
                word,
                "extends"
                    | "is"
                    | "asserts"
                    | "readonly"
                    | "keyof"
                    | "typeof"
                    | "infer"
                    | "unique"
                    | "new"
                    | "abstract"
            );
        }
        return false;
    }
    false
}

/// Locate the declaration header (`[export] (const|let|var) name = ...`) before `=>`,
/// walking backward across balanced `{}` / `()` / `[]` so multiline parameter lists and multiline
/// object return types (`: {\n a: number;\n} => { ... }`) stay intact while semicolon-less
/// preceding statements stop at their closing `}` or top-level newline.
fn find_named_arrow_head<'a>(
    text: &'a str,
    bytes: &[u8],
    code: &[bool],
    arrow: usize,
) -> Option<&'a str> {
    let mut depth = 0i32;
    let mut stmt_start = 0usize;
    let mut i = arrow;
    while i > 0 {
        i -= 1;
        if !code[i] {
            continue;
        }
        match bytes[i] {
            b'}' | b')' | b']' => depth += 1,
            b'{' | b'(' | b'[' => {
                if depth == 0 {
                    stmt_start = i + 1;
                    break;
                }
                depth -= 1;
            }
            b';' if depth == 0 => {
                stmt_start = i + 1;
                break;
            }
            _ => {}
        }
    }
    // Prefer the last top-level declaration line before `arrow` so semicolon-less (ASI)
    // preceding statements (`export const a = () => { ... }\nexport const b = ...`) do not
    // merge into `b`'s header.
    let mut rel_depth = 0i32;
    let mut candidate_start = None;
    for (idx, byte) in bytes[stmt_start..arrow].iter().enumerate() {
        let abs = stmt_start + idx;
        if !code[abs] {
            continue;
        }
        match byte {
            b'{' | b'(' | b'[' => rel_depth += 1,
            b'}' | b')' | b']' => rel_depth = (rel_depth - 1).max(0),
            b'\n' if rel_depth == 0 => {
                let tail = text[abs + 1..arrow].trim_start();
                if is_named_arrow_decl(tail) && tail.contains('=') {
                    candidate_start = Some(abs + 1);
                }
            }
            _ => {}
        }
    }
    if let Some(pos) = candidate_start {
        return Some(text[pos..arrow].trim());
    }
    let slice = text[stmt_start..arrow].trim();
    (is_named_arrow_decl(slice) && slice.contains('=')).then_some(slice)
}

fn is_named_arrow_decl(head: &str) -> bool {
    head.starts_with("export const ")
        || head.starts_with("export let ")
        || head.starts_with("const ")
        || head.starts_with("let ")
        || head.starts_with("var ")
}

/// True when `close_brace + 1` after `=> { ... }` continues as a TypeScript return-type suffix
/// leading into the outer arrow's `=>` (e.g. `(): () => { ok: boolean } | null => { ... }`,
/// `(): (() => { ok: boolean }) | null =>`, `(): Promise<() => { ok: boolean }> =>`,
/// `(): [() => { ok: boolean }] =>`). Rejects bare identifiers directly after `}` so ASI
/// statements like `const a = () => { return 1; }\nx => { ... }` are never misread as types.
fn ts_after_arrow_type_literal(text: &str, bytes: &[u8], code: &[bool], mut pos: usize) -> bool {
    let mut need_sep = true;
    while pos < bytes.len() {
        while pos < bytes.len() && (!code[pos] || bytes[pos].is_ascii_whitespace()) {
            pos += 1;
        }
        if pos >= bytes.len() {
            return false;
        }
        if bytes[pos] == b'='
            && bytes.get(pos + 1) == Some(&b'>')
            && code.get(pos + 1) == Some(&true)
        {
            return true;
        }
        match bytes[pos] {
            b'|' | b'&' | b'?' | b':' | b',' => {
                need_sep = false;
                pos += 1;
            }
            b')' | b']' | b'>' => {
                need_sep = true;
                pos += 1;
            }
            b'[' => {
                let Some(close) = match_delim(bytes, code, pos, b'[', b']') else {
                    return false;
                };
                need_sep = true;
                pos = close + 1;
            }
            b'(' if !need_sep => {
                let Some(close) = match_delim(bytes, code, pos, b'(', b')') else {
                    return false;
                };
                need_sep = true;
                pos = close + 1;
            }
            b'{' if !need_sep => {
                let Some(close) = match_delim(bytes, code, pos, b'{', b'}') else {
                    return false;
                };
                need_sep = true;
                pos = close + 1;
            }
            b'<' => {
                let Some(close) = match_delim(bytes, code, pos, b'<', b'>') else {
                    return false;
                };
                need_sep = true;
                pos = close + 1;
            }
            byte if !need_sep
                && (byte.is_ascii_alphanumeric()
                    || byte == b'_'
                    || byte == b'$'
                    || byte == b'.') =>
            {
                let start = pos;
                while pos < bytes.len()
                    && code[pos]
                    && (bytes[pos].is_ascii_alphanumeric()
                        || matches!(bytes[pos], b'_' | b'$' | b'.'))
                {
                    pos += 1;
                }
                if matches!(
                    &text[start..pos],
                    "const" | "let" | "var" | "export" | "function" | "class" | "return"
                ) {
                    return false;
                }
                need_sep = true;
            }
            _ => return false,
        }
    }
    false
}

fn extract_arrow_return_type(rhs: &str) -> &str {
    let trimmed = rhs.trim_start();
    let trimmed = trimmed
        .strip_prefix("async")
        .map(str::trim_start)
        .unwrap_or(trimmed);
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    let mut angle = 0i32;
    let mut open = None;
    while i < bytes.len() {
        match bytes[i] {
            b'<' => angle += 1,
            b'>' if angle > 0 && (i == 0 || bytes[i - 1] != b'=') => angle -= 1,
            b'(' if angle == 0 => {
                open = Some(i);
                break;
            }
            _ => {}
        }
        i += 1;
    }
    let Some(open) = open else {
        return "";
    };
    let mut depth = 0i32;
    let mut close_paren = None;
    for (pos, byte) in bytes.iter().enumerate().skip(open) {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    close_paren = Some(pos);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close_paren) = close_paren else {
        return "";
    };
    let tail = trimmed[close_paren + 1..].trim();
    tail.strip_prefix(':').map(str::trim).unwrap_or("")
}

#[allow(clippy::too_many_arguments)]
fn try_push_ts_body(
    found: &mut Vec<Mutant>,
    file: &str,
    text: &str,
    changed: &[u32],
    brace: usize,
    end: usize,
    ret: &str,
    is_ts: bool,
    is_async: bool,
) {
    let (first, last) = (line_of(text, brace), line_of(text, end.saturating_sub(1)));
    if !changed.iter().any(|line| (first..=last).contains(line)) {
        return;
    }
    let inner = text[brace + 1..end - 1].trim();
    if inner.is_empty() || inner == "return;" {
        return;
    }
    let Some(replacement) = ts_js_default_body(ret, is_ts, is_async) else {
        return;
    };
    push_body_mutant(found, file, text, brace, end, replacement);
}

fn ts_js_default_body(ret: &str, is_ts: bool, is_async: bool) -> Option<&'static str> {
    if !is_ts || ret.is_empty() {
        return Some("{}");
    }
    let mut ty = ret.trim();
    if is_async {
        if let Some(inner) = ty
            .strip_prefix("Promise<")
            .and_then(|s| s.strip_suffix('>'))
        {
            ty = inner.trim();
        }
    }
    match ty {
        "never" => None,
        "void" | "undefined" | "any" | "unknown" => Some("{}"),
        "boolean" => Some("{ return false; }"),
        "number" => Some("{ return 0; }"),
        "bigint" => Some("{ return 0n; }"),
        "string" => Some("{ return \"\"; }"),
        "null" => Some("{ return null; }"),
        _ if ty.ends_with("[]") || ty.starts_with("Array<") || ty.starts_with("ReadonlyArray<") => {
            Some("{ return []; }")
        }
        _ if ty.contains("| null") || ty.contains("|null") => Some("{ return null; }"),
        _ if ty.contains("| undefined") || ty.contains("|undefined") => {
            Some("{ return undefined; }")
        }
        _ if ty.starts_with("Promise<void>") => Some("{ return Promise.resolve(); }"),
        _ => Some("{ return undefined as never; }"),
    }
}

fn go_body_defaults(file: &str, text: &str, changed: &[u32]) -> Vec<Mutant> {
    let code = backtick_clike_mask(text);
    let bytes = text.as_bytes();
    let is_code = |at: usize| code.get(at).copied().unwrap_or(false);
    let mut found = Vec::new();
    let mut index = 0;
    while let Some(offset) = text.get(index..).and_then(|rest| rest.find("func")) {
        let at = index + offset;
        index = at + 4;
        if !is_code(at) || !word_edge(text, at, at + 4) {
            continue;
        }
        let mut cursor = skip_ws(bytes, at + 4);
        // Optional method receiver `(r *T)`
        if bytes.get(cursor) == Some(&b'(') && is_code(cursor) {
            let Some(recv_close) = match_delim(bytes, &code, cursor, b'(', b')') else {
                continue;
            };
            cursor = skip_ws(bytes, recv_close + 1);
        }
        let name_len = text[cursor..]
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if name_len == 0 {
            continue; // anonymous func literal
        }
        let name = &text[cursor..cursor + name_len];
        if name == "main" || name == "init" {
            continue;
        }
        cursor = skip_ws(bytes, cursor + name_len);
        // Optional Go 1.18+ type parameters `[T any]`
        if bytes.get(cursor) == Some(&b'[') && is_code(cursor) {
            let Some(tclose) = match_delim(bytes, &code, cursor, b'[', b']') else {
                continue;
            };
            cursor = skip_ws(bytes, tclose + 1);
        }
        if bytes.get(cursor) != Some(&b'(') || !is_code(cursor) {
            continue;
        }
        let Some(params_close) = match_delim(bytes, &code, cursor, b'(', b')') else {
            continue;
        };
        let mut depth = 0i32;
        let mut brace = None;
        for (pos, byte) in bytes.iter().enumerate().skip(params_close + 1) {
            if !is_code(pos) {
                continue;
            }
            match byte {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b'{' if depth <= 0 => {
                    brace = Some(pos);
                    break;
                }
                b'\n' if depth <= 0 && text[params_close + 1..pos].trim().is_empty() => break,
                _ => {}
            }
        }
        let Some(brace) = brace else { continue };
        let Some(close_brace) = match_delim(bytes, &code, brace, b'{', b'}') else {
            continue;
        };
        let end = close_brace + 1;
        let (first, last) = (line_of(text, brace), line_of(text, close_brace));
        if !changed.iter().any(|line| (first..=last).contains(line)) {
            continue;
        }
        if text[brace + 1..close_brace].trim().is_empty() {
            continue;
        }
        let ret = text[params_close + 1..brace].trim();
        let replacement = go_default_body(ret);
        push_body_mutant(&mut found, file, text, brace, end, &replacement);
        index = brace + 1;
    }
    found
}

fn go_default_body(ret: &str) -> String {
    if ret.is_empty() {
        return "{}".into();
    }
    if ret.starts_with('(') && ret.ends_with(')') {
        let inner = ret[1..ret.len() - 1].trim();
        if inner.is_empty() {
            return "{}".into();
        }
        let items = split_top_level(inner, ',');
        if go_returns_are_named(&items) {
            return "{ return }".into();
        }
        let mut decls = Vec::new();
        let mut exprs = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            let ty = item.trim();
            match go_zero_expr(ty) {
                Some(expr) => exprs.push(expr.to_string()),
                None => {
                    let var = format!("zero{idx}");
                    decls.push(format!("var {var} {ty}"));
                    exprs.push(var);
                }
            }
        }
        if decls.is_empty() {
            format!("{{ return {} }}", exprs.join(", "))
        } else {
            format!("{{ {}; return {} }}", decls.join("; "), exprs.join(", "))
        }
    } else {
        match go_zero_expr(ret) {
            Some(expr) => format!("{{ return {expr} }}"),
            None => format!("{{ var zero {ret}; return zero }}"),
        }
    }
}

fn go_returns_are_named(items: &[&str]) -> bool {
    items.iter().any(|raw| {
        let s = raw.trim();
        let Some((first, rest)) = s.split_once(char::is_whitespace) else {
            return false;
        };
        let rest = rest.trim();
        !rest.is_empty()
            && !matches!(first, "chan" | "func" | "struct" | "interface" | "map")
            && first
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

fn go_zero_expr(ty: &str) -> Option<&'static str> {
    let ty = ty.trim();
    match ty {
        "bool" => Some("false"),
        "string" => Some("\"\""),
        "int" | "int8" | "int16" | "int32" | "int64" | "uint" | "uint8" | "uint16" | "uint32"
        | "uint64" | "uintptr" | "byte" | "rune" | "float32" | "float64" | "complex64"
        | "complex128" => Some("0"),
        "error" | "any" | "interface{}" => Some("nil"),
        _ if ty.starts_with('*')
            || ty.starts_with("[]")
            || ty.starts_with("map[")
            || ty.starts_with("chan ")
            || ty.starts_with("<-chan")
            || ty.starts_with("chan<-")
            || ty.starts_with("func(") =>
        {
            Some("nil")
        }
        _ => None,
    }
}

fn java_cs_body_defaults(file: &str, text: &str, changed: &[u32], csharp: bool) -> Vec<Mutant> {
    let code = code_mask(file, text);
    let bytes = text.as_bytes();
    let is_code = |at: usize| code.get(at).copied().unwrap_or(false);
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !is_code(i) || bytes[i] != b'(' {
            i += 1;
            continue;
        }
        let Some((name, name_start)) = method_name_before_paren(text, bytes, &code, i) else {
            i += 1;
            continue;
        };
        const KEYWORDS: &[&str] = &[
            "if",
            "for",
            "foreach",
            "while",
            "switch",
            "catch",
            "synchronized",
            "lock",
            "using",
            "fixed",
            "checked",
            "unchecked",
            "try",
            "else",
            "do",
            "return",
            "new",
            "throw",
            "assert",
            "super",
            "this",
            "typeof",
            "sizeof",
            "nameof",
            "default",
        ];
        if KEYWORDS.contains(&name) || name == "main" || (csharp && name == "Main") {
            i += 1;
            continue;
        }
        let Some((ret_type, is_async)) = extract_java_cs_return_type(text, name_start, csharp)
        else {
            i += 1;
            continue;
        };
        let Some(close) = match_delim(bytes, &code, i, b'(', b')') else {
            i += 1;
            continue;
        };
        let mut depth = 0i32;
        let mut brace = None;
        for (pos, byte) in bytes.iter().enumerate().skip(close + 1) {
            if !is_code(pos) {
                continue;
            }
            match byte {
                b'(' | b'[' | b'<' => depth += 1,
                b')' | b']' => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                b'>' if pos > 0 && bytes[pos - 1] != b'=' => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                b'{' if depth == 0 => {
                    brace = Some(pos);
                    break;
                }
                b';' | b'=' if depth == 0 => break,
                _ => {}
            }
        }
        let Some(brace) = brace else {
            i = close + 1;
            continue;
        };
        if !java_cs_signature_tail_ok(&text[close + 1..brace], &code[close + 1..brace], csharp) {
            i = close + 1;
            continue;
        }
        let Some(close_brace) = match_delim(bytes, &code, brace, b'{', b'}') else {
            i = brace + 1;
            continue;
        };
        let end = close_brace + 1;
        let (first, last) = (line_of(text, brace), line_of(text, close_brace));
        if changed.iter().any(|line| (first..=last).contains(line))
            && !text[brace + 1..close_brace].trim().is_empty()
        {
            let replacement = if csharp {
                csharp_default_body(&ret_type, is_async)
            } else {
                java_default_body(&ret_type)
            };
            push_body_mutant(&mut found, file, text, brace, end, replacement);
        }
        i = end;
    }
    found
}

/// Only whitespace/comments or `throws ...` (Java) / `where ...` (C#) may sit between a method's
/// parameter list `)` and its body `{`. Anything else (such as `)` from `if (a > limit()) {`)
/// means this is an expression, not a method declaration.
fn java_cs_signature_tail_ok(tail: &str, tail_code: &[bool], csharp: bool) -> bool {
    let mut visible = String::with_capacity(tail.len());
    for (idx, byte) in tail.bytes().enumerate() {
        if tail_code.get(idx).copied().unwrap_or(false) {
            visible.push(byte as char);
        } else if byte == b'\n' {
            visible.push(' ');
        }
    }
    let trimmed = visible.trim();
    if trimmed.is_empty() {
        return true;
    }
    let kw = if csharp { "where" } else { "throws" };
    let Some(rest) = trimmed.strip_prefix(kw) else {
        return false;
    };
    if !rest.starts_with(char::is_whitespace) {
        return false;
    }
    if csharp {
        !rest.contains([';', '='])
    } else {
        rest.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(
                    ch,
                    '_' | '.' | '$' | ',' | '<' | '>' | ' ' | '\t' | '\r' | '\n'
                )
        })
    }
}

fn method_name_before_paren<'a>(
    text: &'a str,
    bytes: &[u8],
    code: &[bool],
    open_paren: usize,
) -> Option<(&'a str, usize)> {
    let mut end = open_paren;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    // Optional C# generic method type arguments `Foo<T>(`
    if end > 0 && bytes[end - 1] == b'>' && code[end - 1] {
        let mut depth = 0i32;
        while end > 0 {
            end -= 1;
            if !code[end] {
                continue;
            }
            if bytes[end] == b'>' {
                depth += 1;
            } else if bytes[end] == b'<' {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
        }
        while end > 0 && bytes[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
    }
    let mut start = end;
    while start > 0
        && code[start - 1]
        && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_')
    {
        start -= 1;
    }
    if start == end {
        return None;
    }
    Some((&text[start..end], start))
}

fn extract_java_cs_return_type(
    text: &str,
    name_start: usize,
    csharp: bool,
) -> Option<(String, bool)> {
    let header_start = text[..name_start]
        .rfind([';', '{', '}'])
        .map(|pos| pos + 1)
        .unwrap_or(0);
    let prefix = text[header_start..name_start].trim();
    if prefix.is_empty() {
        return None;
    }
    // Strip leading annotations (`@Override`, `[HttpGet]`) and comments from lines.
    let mut cleaned_tokens: Vec<&str> = Vec::new();
    for line in prefix.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
            || trimmed.starts_with('@')
            || (csharp && trimmed.starts_with('[') && trimmed.ends_with(']'))
        {
            continue;
        }
        cleaned_tokens.push(trimmed);
    }
    let joined = cleaned_tokens.join(" ");
    let joined = joined.trim();
    if joined.is_empty() {
        return None;
    }
    // Reject expressions/statements (`return foo(`, `x = foo(`, `new Foo(`, `a.foo(`).
    let last_ch = joined.chars().next_back()?;
    if matches!(
        last_ch,
        '.' | '=' | '(' | ',' | '+' | '-' | '*' | '/' | '&' | '|' | '!' | ':' | '?'
    ) {
        return None;
    }
    const MODIFIERS: &[&str] = &[
        "public",
        "private",
        "protected",
        "internal",
        "static",
        "final",
        "virtual",
        "override",
        "sealed",
        "extern",
        "unsafe",
        "partial",
        "new",
        "async",
        "synchronized",
        "native",
        "strictfp",
        "default",
        "abstract",
        "readonly",
        "ref",
    ];
    let mut is_async = false;
    let mut type_parts: Vec<&str> = Vec::new();
    let mut angle = 0i32;
    for tok in joined.split_whitespace() {
        if angle == 0 && tok.starts_with('@') {
            continue;
        }
        if angle == 0 && type_parts.is_empty() && MODIFIERS.contains(&tok) {
            if tok == "async" {
                is_async = true;
            }
            if tok == "abstract" || tok == "extern" {
                return None;
            }
            continue;
        }
        // Skip Java method-level type parameters `<T extends Foo>` before return type.
        if type_parts.is_empty() && tok.starts_with('<') {
            for b in tok.bytes() {
                if b == b'<' {
                    angle += 1;
                } else if b == b'>' {
                    angle -= 1;
                }
            }
            continue;
        }
        if angle > 0 {
            for b in tok.bytes() {
                if b == b'<' {
                    angle += 1;
                } else if b == b'>' {
                    angle -= 1;
                }
            }
            continue;
        }
        type_parts.push(tok);
    }
    if type_parts.is_empty() {
        return None; // Constructor (only modifiers before name)
    }
    let ret = type_parts.join(" ");
    if !is_valid_java_cs_return_type(&ret, csharp) {
        return None;
    }
    Some((ret, is_async))
}

/// Reject control statements and expressions such as `if (a >` that can appear before a call
/// inside a method body. A Java/C# return type is one balanced type expression with no statement
/// keywords or binary operators.
fn is_valid_java_cs_return_type(ret: &str, csharp: bool) -> bool {
    let trimmed = ret.trim();
    if trimmed.is_empty() {
        return false;
    }
    let is_tuple = csharp && trimmed.starts_with('(') && trimmed.ends_with(')');
    let mut angle = 0i32;
    let mut bracket = 0i32;
    let mut paren = 0i32;
    let mut top_words = 0usize;
    let mut in_word = false;
    let mut word_start = 0usize;
    let bytes = trimmed.as_bytes();
    for (idx, ch) in trimmed.char_indices() {
        let allowed = ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '_' | '.' | '$' | '<' | '>' | '[' | ']' | ',' | '?' | ' '
            )
            || (csharp && matches!(ch, ':' | '(' | ')'));
        if !allowed {
            return false;
        }
        if matches!(ch, '(' | ')') && !is_tuple {
            return false;
        }
        let is_ident = ch.is_ascii_alphanumeric() || ch == '_' || ch == '$';
        let at_top = angle == 0 && bracket == 0 && paren == 0;
        if is_ident {
            if !in_word {
                in_word = true;
                word_start = idx;
                if at_top {
                    let prev_sig = trimmed[..idx].trim_end().as_bytes().last().copied();
                    if !matches!(prev_sig, Some(b'.' | b':')) {
                        top_words += 1;
                    }
                }
            }
        } else if in_word {
            let word = &trimmed[word_start..idx];
            if at_top && is_forbidden_return_word(word) {
                return false;
            }
            in_word = false;
        }
        match ch {
            '<' => angle += 1,
            '>' => {
                angle -= 1;
                if angle < 0 {
                    return false;
                }
            }
            '[' => bracket += 1,
            ']' => {
                bracket -= 1;
                if bracket < 0 {
                    return false;
                }
            }
            '(' => paren += 1,
            ')' => {
                paren -= 1;
                if paren < 0 {
                    return false;
                }
            }
            ':' => {
                let double =
                    (idx > 0 && bytes[idx - 1] == b':') || bytes.get(idx + 1) == Some(&b':');
                if !double {
                    return false;
                }
            }
            _ => {}
        }
    }
    if in_word && angle == 0 && bracket == 0 && paren == 0 {
        let word = &trimmed[word_start..];
        if is_forbidden_return_word(word) {
            return false;
        }
    }
    if angle != 0 || bracket != 0 || paren != 0 {
        return false;
    }
    if !is_tuple && top_words != 1 {
        return false;
    }
    true
}

fn is_forbidden_return_word(word: &str) -> bool {
    matches!(
        word,
        "if" | "else"
            | "for"
            | "foreach"
            | "while"
            | "do"
            | "switch"
            | "case"
            | "catch"
            | "try"
            | "finally"
            | "return"
            | "throw"
            | "new"
            | "yield"
            | "await"
            | "lock"
            | "using"
            | "fixed"
            | "checked"
            | "unchecked"
            | "synchronized"
            | "assert"
            | "class"
            | "interface"
            | "enum"
            | "record"
            | "struct"
            | "namespace"
            | "package"
            | "import"
            | "extends"
            | "implements"
            | "throws"
            | "where"
            | "instanceof"
            | "is"
            | "as"
            | "typeof"
            | "sizeof"
            | "nameof"
    )
}

fn java_default_body(ret: &str) -> &'static str {
    match ret.trim() {
        "void" => "{}",
        "boolean" => "{ return false; }",
        "byte" | "short" | "int" | "long" | "float" | "double" | "char" => "{ return 0; }",
        "String" => "{ return \"\"; }",
        _ => "{ return null; }",
    }
}

fn csharp_default_body(ret: &str, is_async: bool) -> &'static str {
    let ty = ret.trim();
    if ty == "void" {
        return "{}";
    }
    if ty == "Task" || ty == "System.Threading.Tasks.Task" {
        return if is_async {
            "{ return; }"
        } else {
            "{ return System.Threading.Tasks.Task.CompletedTask; }"
        };
    }
    match ty {
        "bool" => "{ return false; }",
        "byte" | "sbyte" | "short" | "ushort" | "int" | "uint" | "long" | "ulong" | "nint"
        | "nuint" | "float" | "double" | "decimal" | "char" => "{ return 0; }",
        "string" => "{ return \"\"; }",
        _ => "{ return default!; }",
    }
}

fn skip_ws(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    at
}

fn prev_word(text: &str, at: usize) -> Option<&str> {
    let before = text[..at].trim_end();
    before.split_whitespace().next_back()
}

fn ident_before(text: &str, open: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let mut end = open;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0
        && (bytes[start - 1].is_ascii_alphanumeric()
            || bytes[start - 1] == b'_'
            || bytes[start - 1] == b'$')
    {
        start -= 1;
    }
    (start < end).then_some((&text[start..end], start))
}

fn split_top_level(text: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (idx, ch) in text.char_indices() {
        match ch {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' | '>' => depth -= 1,
            c if c == sep && depth == 0 => {
                parts.push(&text[start..idx]);
                start = idx + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_body_defaults_cover_typed_untyped_async_and_inline() {
        let src = "\
def check(x: int) -> bool:
    return x > 0

async def fetch(url: str) -> list[str]:
    return [url]

def log_event(msg: str) -> None:
    print(msg)

def untyped(n):
    return n + 1

def main():
    check(1)

def inline_ok(x: int) -> int: return x + 1
";
        let changed: Vec<u32> = (1..=17).collect();
        let found = body_defaults("src/app.py", src, &changed);
        let reps: Vec<(u32, &str)> = found
            .iter()
            .map(|m| (m.line, m.replacement.as_str()))
            .collect();
        assert_eq!(
            reps,
            vec![
                (2, "    return False"),
                (5, "    return []"),
                (8, "    pass"),
                (11, "    return None"),
                (16, "return 0"),
            ]
        );
    }

    #[test]
    fn ts_js_body_defaults_cover_functions_methods_and_arrows() {
        let ts = "\
export function isAllowed(role: string): boolean {
  return role === 'admin';
}
export async function loadCount(): Promise<number> {
  return 42;
}
export const formatTag = (name: string): string => {
  return `[${name}]`;
};
class Gate {
  check(n: number): string[] {
    return [String(n)];
  }
}
function die(): never {
  throw new Error('boom');
}
";
        let changed: Vec<u32> = (1..=18).collect();
        let found = body_defaults("src/auth.ts", ts, &changed);
        let reps: Vec<&str> = found.iter().map(|m| m.replacement.as_str()).collect();
        assert!(reps.contains(&"{ return false; }"), "{reps:?}");
        assert!(reps.contains(&"{ return 0; }"), "{reps:?}");
        assert!(reps.contains(&"{ return \"\"; }"), "{reps:?}");
        assert!(reps.contains(&"{ return []; }"), "{reps:?}");
        assert_eq!(found.len(), 4, "never function skipped: {found:?}");

        let js = "function add(a, b) {\n  return a + b;\n}\n";
        let js_found = body_defaults("src/add.js", js, &[2]);
        assert_eq!(js_found.len(), 1);
        assert_eq!(js_found[0].replacement, "{}");
    }

    #[test]
    fn go_body_defaults_cover_void_single_multi_named_and_struct() {
        let go = "\
package auth

func Check(n int) bool {
    return n > 0
}
func (s *Store) Load(id string) (int, error) {
    return len(id), nil
}
func Named(x int) (out int, err error) {
    out = x + 1
    return
}
func Build() Config {
    return Config{On: true}
}
func Reset() {
    global = 0
}
func main() {
    Reset()
}
";
        let changed: Vec<u32> = (1..=22).collect();
        let found = body_defaults("auth/gate.go", go, &changed);
        let reps: Vec<&str> = found.iter().map(|m| m.replacement.as_str()).collect();
        assert_eq!(
            reps,
            vec![
                "{ return false }",
                "{ return 0, nil }",
                "{ return }",
                "{ var zero Config; return zero }",
                "{}",
            ]
        );
    }

    #[test]
    fn java_and_csharp_body_defaults_skip_constructors_and_main() {
        let java = "\
class Auth {
  Auth() { init(); }
  public boolean allow(int n) {
    return n > 0;
  }
  public int score() { return 5; }
  public String label() { return \"ok\"; }
  public Object get() { return this; }
  public void reset() { count = 0; }
  public static void main(String[] args) { reset(); }
}
";
        let jfound = body_defaults("src/Auth.java", java, &(1..=12).collect::<Vec<_>>());
        let jreps: Vec<&str> = jfound.iter().map(|m| m.replacement.as_str()).collect();
        assert_eq!(
            jreps,
            vec![
                "{ return false; }",
                "{ return 0; }",
                "{ return \"\"; }",
                "{ return null; }",
                "{}",
            ]
        );

        let cs = "\
public class Auth {
  public Auth() { Init(); }
  public bool Allow(int n) { return n > 0; }
  public int Score() { return 5; }
  public string Label() { return \"ok\"; }
  public async Task RunAsync() { await Work(); }
  public Task<int> FetchAsync() { return Task.FromResult(1); }
  public void Reset() { count = 0; }
  public static void Main(string[] args) { Reset(); }
}
";
        let csfound = body_defaults("src/Auth.cs", cs, &(1..=12).collect::<Vec<_>>());
        let csreps: Vec<&str> = csfound.iter().map(|m| m.replacement.as_str()).collect();
        assert_eq!(
            csreps,
            vec![
                "{ return false; }",
                "{ return 0; }",
                "{ return \"\"; }",
                "{ return; }",
                "{ return default!; }",
                "{}",
            ]
        );
    }

    /// Finding 4 (2026-12-16): TypeScript object return-type literal `{ name: string; age: number }`
    /// must be skipped so the function body is mutated instead of the type annotation.
    #[test]
    fn ts_object_return_type_literal_mutates_body_not_return_type() {
        let ts = "\
export function getUser(id: string): { name: string; age: number } {
  return { name: id, age: 42 };
}
export function maybeUser(id: string): { name: string } | null {
  return { name: id };
}
export function makeGetter(): () => { ok: boolean } {
  return () => ({ ok: true });
}
export function declOnly(id: string): { name: string };
class Repo {
  load(id: string): { id: string } & { active: boolean } {
    return { id, active: true };
  }
}
export const arrowUser = (id: string): () => { name: string } => {
  return () => ({ name: id });
};
export function getConditional<T>(x: T): T extends string ? { a: number } : { b: string } {
  return (typeof x === 'string' ? { a: 1 } : { b: 'x' }) as never;
}
export const arrowFnUnion = (): () => { ok: boolean } | null => {
  return () => ({ ok: true });
};
export const parenFnArrow = (): (() => { ok: boolean }) | null => {
  return () => ({ ok: true });
};
export const promiseFnArrow = (): Promise<() => { ok: boolean }> => {
  return Promise.resolve(() => ({ ok: true }));
};
export const tupleFnArrow = (): [() => { ok: boolean }] => {
  return [() => ({ ok: true })];
};
export const constrainedGeneric = <T extends (f: () => void) => (y: number) => void>(x: T): { v: T } => {
  return { v: x };
};
export const multiArrow = (x: number): {
  a: number;
  b: string;
} => {
  return { a: x, b: String(x) };
};
export const noSemi = () => { return 1; }
export const nextTypedArrow = (x: number): { v: number } => { return { v: x }; }
const noSemiCall = helper(1)
export const typedAfterCall = (x: number): number => { return x + 2; }
";
        let changed: Vec<u32> = (1..=50).collect();
        let found = body_defaults("src/user.ts", ts, &changed);
        assert_eq!(found.len(), 15, "{found:?}");
        for m in &found {
            assert!(
                m.original.contains("return "),
                "mutated non-body span: {}",
                m.original
            );
            assert!(
                !m.original.contains("name: string")
                    && !m.original.contains("a: number")
                    && !m.original.contains("ok: boolean")
                    && !m.original.contains("v: T")
                    && !m.original.contains("v: number"),
                "mutated return type instead of body: {}",
                m.original
            );
        }
        assert_eq!(found[0].replacement, "{ return undefined as never; }");
        assert_eq!(found[1].replacement, "{ return null; }");
        // constrainedGeneric must use typed default, not untyped `{}`.
        let cg = found
            .iter()
            .find(|m| m.original.contains("{ v: x }"))
            .unwrap();
        assert_eq!(cg.replacement, "{ return undefined as never; }");
        // multiArrow must be detected and use typed default.
        let ma = found
            .iter()
            .find(|m| m.original.contains("String(x)"))
            .unwrap();
        assert_eq!(ma.replacement, "{ return undefined as never; }");
        // ASI: noSemi, nextTypedArrow, and typedAfterCall must each keep their own return-type default.
        assert!(found.iter().any(|m| m.original.contains("return 1;")));
        let nt = found
            .iter()
            .filter(|m| m.original.contains("{ v: x }"))
            .nth(1)
            .expect("nextTypedArrow body mutant");
        assert_eq!(nt.replacement, "{ return undefined as never; }");
        let tc = found
            .iter()
            .find(|m| m.original.contains("return x + 2;"))
            .expect("typedAfterCall body mutant");
        assert_eq!(tc.replacement, "{ return 0; }");
    }

    /// Finding 5 (2026-12-16): Java and C# `if (a > limit()) { ... }` inside a method or snippet
    /// must never be mistaken for a method declaration.
    #[test]
    fn java_and_csharp_control_flow_calls_are_not_mistaken_for_methods() {
        let java = "\
class Billing {
  public int charge(int a) throws IllegalStateException {
    if (a > limit()) {
      return a - 1;
    }
    while (ready()) {
      a++;
    }
    return a;
  }
}
";
        // Only line 4 inside `if (a > limit()) {` changed: only `charge` is a method, never `if`/`limit`.
        let jfound = body_defaults("src/Billing.java", java, &[4]);
        assert_eq!(jfound.len(), 1, "{jfound:?}");
        assert!(
            jfound[0].original.contains("if (a > limit())"),
            "expected whole charge() body, got {}",
            jfound[0].original
        );
        assert_eq!(jfound[0].replacement, "{ return 0; }");

        // Even a bare snippet with no enclosing method must produce 0 mutants.
        let bare = "if (a > limit()) {\n  doWork();\n}\n";
        assert!(body_defaults("src/Snippet.java", bare, &[1, 2]).is_empty());
        assert!(body_defaults("src/Snippet.cs", bare, &[1, 2]).is_empty());

        let cs = "\
public class Billing {
  public T Charge<T>(int a) where T : struct {
    if (a > Limit()) {
      return default;
    }
    return default;
  }
}
";
        let csfound = body_defaults("src/Billing.cs", cs, &[4]);
        assert_eq!(csfound.len(), 1, "{csfound:?}");
        assert!(
            csfound[0].original.contains("if (a > Limit())"),
            "expected whole Charge() body, got {}",
            csfound[0].original
        );
    }
}
