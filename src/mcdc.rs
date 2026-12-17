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
    let is_cpp = is_cpp_file(file);
    if matches!(
        ext.as_deref(),
        Some("cob" | "cbl" | "cobol" | "s" | "asm" | "nasm" | "yasm")
    ) {
        return Vec::new();
    }
    let code = code_mask(file, text);
    let ops = find_bool_ops(text, &code, is_python, is_cpp);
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

fn find_bool_ops(text: &str, code: &[bool], is_python: bool, is_cpp: bool) -> Vec<(usize, usize)> {
    let mut ops = Vec::new();
    let mut i = 0;
    'scan: while i < text.len() {
        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        let step = ch.len_utf8();
        if !code[i] {
            i += step;
            continue;
        }
        if is_python {
            for kw in ["and", "or"] {
                if text[i..].starts_with(kw) {
                    let end = i + kw.len();
                    if word_edge(text, i, end) && code[i..end].iter().all(|bit| *bit) {
                        ops.push((i, end));
                        i = end;
                        continue 'scan;
                    }
                }
            }
            i += step;
        } else if (text[i..].starts_with("&&") || text[i..].starts_with("||"))
            && code.get(i + 1).copied().unwrap_or(false)
            && !is_blocked_clike_op(text, code, i, &text[i..i + 2], is_cpp)
        {
            ops.push((i, i + 2));
            i += 2;
        } else {
            i += step;
        }
    }
    ops
}

fn is_blocked_clike_op(text: &str, code: &[bool], index: usize, op: &str, is_cpp: bool) -> bool {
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
    if last.is_alphanumeric() || last == '_' {
        let start = before
            .char_indices()
            .rev()
            .find(|&(_, ch)| !(ch.is_alphanumeric() || ch == '_'))
            .map(|(at, ch)| at + ch.len_utf8())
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
    if is_cpp && op == "&&" && is_cpp_rvalue_ref(text, code, index) {
        return true;
    }
    false
}

pub(crate) fn is_cpp_file(file: &str) -> bool {
    matches!(
        std::path::Path::new(file)
            .extension()
            .and_then(|item| item.to_str())
            .map(|item| item.to_ascii_lowercase())
            .as_deref(),
        Some("cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "h" | "ipp" | "tpp" | "inl")
    )
}

/// True when `&&` at `index` in a C++ file is an rvalue/forwarding reference (`T&&`, `auto&&`,
/// `void f() &&`, `static_cast<T&&>(x)`, `for (T&& item : xs)`, `T&& ref = ...`) rather than a
/// boolean `&&` operator.
pub(crate) fn is_cpp_rvalue_ref(text: &str, code: &[bool], index: usize) -> bool {
    let bytes = text.as_bytes();
    let before = text[..index].trim_end();
    // 1. Built-in C++ type/qualifier keyword directly before `&&` (e.g. `auto&&`, `int&&`, `const&&`).
    if let Some((word, word_start)) = last_ident(before) {
        if is_cpp_type_keyword(word) {
            return true;
        }
        // Skip namespace qualification `ns::Type&&` to check leading `const`/`typename`/`struct`/etc.
        let mut head = before[..word_start].trim_end();
        while let Some(stripped) = head.strip_suffix("::") {
            let trimmed = stripped.trim_end();
            match last_ident(trimmed) {
                Some((_, prev_start)) => head = trimmed[..prev_start].trim_end(),
                None => break,
            }
        }
        if let Some((qual, _)) = last_ident(head) {
            if is_cpp_decl_prefix(qual) {
                return true;
            }
        }
    }
    // 2. Immediately after `&&`: punctuation or ref-qualifier keyword that cannot start a boolean RHS.
    let after_start = skip_ws_code(bytes, code, index + 2);
    if after_start >= bytes.len() {
        return true;
    }
    let next_byte = bytes[after_start];
    if matches!(next_byte, b')' | b',' | b'>' | b';' | b'=' | b'{')
        || (next_byte == b'-' && bytes.get(after_start + 1) == Some(&b'>'))
        || (next_byte == b'.'
            && bytes.get(after_start + 1) == Some(&b'.')
            && bytes.get(after_start + 2) == Some(&b'.'))
    {
        return true;
    }
    if let Some((word, word_end)) = first_ident(text, after_start) {
        if matches!(
            word,
            "const" | "volatile" | "noexcept" | "override" | "final" | "requires"
        ) {
            return true;
        }
        let post = skip_ws_code(bytes, code, word_end);
        // `T&& x = ...` (single `=`, not `==`): boolean `&&` result is a prvalue and cannot be assigned.
        if post < bytes.len() && bytes[post] == b'=' && bytes.get(post + 1) != Some(&b'=') {
            return true;
        }
        // Check enclosing `(...)` for parameter lists, lambdas, and range-for loops.
        if let Some(open) = enclosing_open_paren(bytes, code, index) {
            let pre_paren = text[..open].trim_end();
            // Lambda `[](T&& x)` or `[&](T&& x)`.
            if pre_paren.ends_with(']') {
                return true;
            }
            if let Some((callee, callee_start)) = last_ident(pre_paren) {
                // Range-for `for (T&& x : items)`.
                if callee == "for" && post < bytes.len() && bytes[post] == b':' {
                    return true;
                }
                // Control/expression contexts are boolean conditions, never parameter lists.
                if is_cpp_expr_paren(callee) {
                    return false;
                }
                if let Some(close) = matching_close_paren(bytes, code, open) {
                    let after_close = skip_ws_code(bytes, code, close + 1);
                    if after_close < bytes.len() {
                        let ch = bytes[after_close];
                        let is_ctor = is_inside_class_ctor(text, bytes, code, callee_start, callee)
                            || is_qualified_ctor(&text[..callee_start], callee);
                        if ch == b'{'
                            || (ch == b':' && is_ctor)
                            || (ch == b'-' && bytes.get(after_close + 1) == Some(&b'>'))
                        {
                            return true;
                        }
                        if ch == b'=' {
                            let rhs = text[after_close + 1..].trim_start();
                            if rhs.starts_with("default")
                                || rhs.starts_with("delete")
                                || rhs.starts_with('0')
                            {
                                return true;
                            }
                        }
                        if let Some((kw, _)) = first_ident(text, after_close) {
                            if matches!(
                                kw,
                                "const"
                                    | "volatile"
                                    | "noexcept"
                                    | "override"
                                    | "final"
                                    | "requires"
                            ) {
                                return true;
                            }
                        }
                        if ch == b';'
                            && (has_decl_before_name(&text[..callee_start], callee) || is_ctor)
                        {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

fn is_cpp_type_keyword(word: &str) -> bool {
    matches!(
        word,
        "auto"
            | "const"
            | "volatile"
            | "void"
            | "bool"
            | "char"
            | "char8_t"
            | "char16_t"
            | "char32_t"
            | "wchar_t"
            | "short"
            | "int"
            | "long"
            | "signed"
            | "unsigned"
            | "float"
            | "double"
            | "typename"
            | "class"
            | "struct"
            | "enum"
            | "union"
    )
}

fn is_cpp_decl_prefix(word: &str) -> bool {
    matches!(
        word,
        "const"
            | "volatile"
            | "typename"
            | "struct"
            | "class"
            | "enum"
            | "union"
            | "mutable"
            | "static"
            | "thread_local"
            | "constexpr"
            | "constinit"
            | "inline"
            | "extern"
            | "catch"
    )
}

fn is_cpp_expr_paren(word: &str) -> bool {
    matches!(
        word,
        "if" | "while"
            | "switch"
            | "return"
            | "sizeof"
            | "alignof"
            | "decltype"
            | "static_assert"
            | "assert"
            | "typeid"
            | "co_return"
            | "co_await"
            | "co_yield"
    )
}

fn has_decl_before_name(prefix: &str, callee: &str) -> bool {
    let mut trimmed = prefix.trim_end();
    // Strip `ns::Class::` qualifiers so `ns::verify(a && b);` checks what precedes `ns::`
    // (a return type like `void ns::take(T&& x);`), while `Box::Box(...)` is handled as a ctor.
    if is_qualified_ctor(trimmed, callee) {
        return true;
    }
    while let Some(stripped) = trimmed.strip_suffix("::") {
        let before_colons = stripped.trim_end();
        match last_ident(before_colons) {
            Some((_, start)) => trimmed = before_colons[..start].trim_end(),
            None => {
                trimmed = before_colons;
                break;
            }
        }
    }
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.ends_with("->") || trimmed.ends_with(">>") || trimmed.ends_with('.') {
        return false;
    }
    let last = trimmed.as_bytes()[trimmed.len() - 1];
    if matches!(last, b'*' | b'&' | b'~') {
        return true;
    }
    if last == b'>' {
        // Template return type like `std::vector<int> foo(T&& x);` (not `ptr->foo`).
        return trimmed.contains('<');
    }
    let Some((word, _)) = last_ident(trimmed) else {
        return false;
    };
    !matches!(
        word,
        "return"
            | "throw"
            | "co_return"
            | "co_yield"
            | "co_await"
            | "delete"
            | "new"
            | "case"
            | "else"
            | "do"
            | "try"
            | "goto"
    )
}

/// True when `prefix` ends with `<callee>::` (out-of-line constructor `Box::Box(...)`).
fn is_qualified_ctor(prefix: &str, callee: &str) -> bool {
    let Some(before_colons) = prefix.trim_end().strip_suffix("::") else {
        return false;
    };
    last_ident(before_colons).is_some_and(|(owner, _)| owner == callee)
}

/// True when `callee` at `callee_start` is a constructor declaration inside `class <callee>` or
/// `struct <callee>` (e.g. `struct Box { Box(Payload&& p); };` or `public: Box(Payload&& p);`).
fn is_inside_class_ctor(
    text: &str,
    bytes: &[u8],
    code: &[bool],
    callee_start: usize,
    callee: &str,
) -> bool {
    let mut depth = 0i32;
    let mut i = callee_start;
    while i > 0 {
        i -= 1;
        if !code[i] {
            continue;
        }
        match bytes[i] {
            b'}' => depth += 1,
            b'{' => {
                if depth == 0 {
                    let before_brace = text[..i].trim_end();
                    let decl_start = before_brace
                        .rfind([';', '}'])
                        .map(|pos| pos + 1)
                        .unwrap_or(0);
                    let header = before_brace[decl_start..].trim();
                    // Strip optional base-class list `: public Base` before `{`.
                    let head = header.split(':').next().unwrap_or(header).trim_end();
                    let head = head
                        .strip_suffix("final")
                        .map(str::trim_end)
                        .unwrap_or(head);
                    if let Some((class_name, name_start)) = last_ident(head) {
                        if class_name == callee {
                            let before_name = head[..name_start].trim_end();
                            if let Some((kw, _)) = last_ident(before_name) {
                                return matches!(kw, "struct" | "class");
                            }
                        }
                    }
                    return false;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    false
}

fn last_ident(text: &str) -> Option<(&str, usize)> {
    let trimmed = text.trim_end();
    let end = trimmed.len();
    if end == 0 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if !(bytes[end - 1].is_ascii_alphanumeric() || bytes[end - 1] == b'_') {
        return None;
    }
    let mut start = end;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    Some((&trimmed[start..end], start))
}

fn first_ident(text: &str, start: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    if start >= bytes.len() || !(bytes[start].is_ascii_alphabetic() || bytes[start] == b'_') {
        return None;
    }
    let mut end = start + 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    Some((&text[start..end], end))
}

fn skip_ws_code(bytes: &[u8], code: &[bool], mut at: usize) -> usize {
    while at < bytes.len() && (!code[at] || bytes[at].is_ascii_whitespace()) {
        at += 1;
    }
    at
}

fn enclosing_open_paren(bytes: &[u8], code: &[bool], from: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut i = from;
    while i > 0 {
        i -= 1;
        if !code[i] {
            continue;
        }
        match bytes[i] {
            b')' => depth += 1,
            b'(' => {
                if depth == 0 {
                    return Some(i);
                }
                depth -= 1;
            }
            b';' | b'{' | b'}' if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

fn matching_close_paren(bytes: &[u8], code: &[bool], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (i, byte) in bytes.iter().enumerate().skip(open) {
        if !code[i] {
            continue;
        }
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_left_clause(
    text: &str,
    code: &[bool],
    op_start: usize,
    is_python: bool,
) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut boundary = 0usize;
    for (i, ch) in text.get(..op_start)?.char_indices().rev() {
        if !code[i] {
            continue;
        }
        match ch {
            ')' | ']' | '}' => depth += 1,
            '(' | '[' | '{' => {
                if depth == 0 {
                    boundary = i + 1;
                    break;
                }
                depth -= 1;
            }
            ';' | ',' | '?' | ':' if depth == 0 => {
                // Allow Rust `::` path separator inside a clause!
                if ch == ':' && (i > 0 && bytes[i - 1] == b':' || bytes.get(i + 1) == Some(&b':')) {
                    continue;
                }
                boundary = i + 1;
                break;
            }
            '=' if depth == 0 => {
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
            '&' if depth == 0 && !is_python && i > 0 && bytes[i - 1] == b'&' => {
                boundary = i + 1;
                break;
            }
            '|' if depth == 0 && !is_python && i > 0 && bytes[i - 1] == b'|' => {
                boundary = i + 1;
                break;
            }
            '\n' if depth == 0 && is_python => {
                let before_nl = text[..i].trim_end();
                if !before_nl.ends_with('\\') {
                    boundary = i + 1;
                    break;
                }
            }
            _ if depth == 0 => {
                if let Some(after_kw) =
                    keyword_boundary_ending_at(text, code, i + ch.len_utf8(), is_python)
                {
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
    let mut boundary = bytes.len();
    for (rel, ch) in text.get(op_end..)?.char_indices() {
        let i = op_end + rel;
        if !code[i] {
            continue;
        }
        match ch {
            '(' | '[' | '{' => {
                // In Rust/Go/etc. `if a && b {` opens the `if` body at depth 0!
                if ch == '{' && depth == 0 {
                    boundary = i;
                    break;
                }
                depth += 1;
            }
            ')' | ']' | '}' => {
                if depth == 0 {
                    boundary = i;
                    break;
                }
                depth -= 1;
            }
            ';' | ',' | '?' if depth == 0 => {
                boundary = i;
                break;
            }
            '=' if depth == 0 && !is_python && bytes.get(i + 1) == Some(&b'>') => {
                // Stop before Rust match-arm / lambda fat arrow `=>`.
                boundary = i;
                break;
            }
            ':' if depth == 0 => {
                let is_double = bytes.get(i + 1) == Some(&b':') || (i > 0 && bytes[i - 1] == b':');
                if !is_double {
                    boundary = i;
                    break;
                }
            }
            '&' if depth == 0 && !is_python && bytes.get(i + 1) == Some(&b'&') => {
                boundary = i;
                break;
            }
            '|' if depth == 0 && !is_python && bytes.get(i + 1) == Some(&b'|') => {
                boundary = i;
                break;
            }
            '\n' if depth == 0 && is_python => {
                let before_nl = text[..i].trim_end();
                if !before_nl.ends_with('\\') {
                    boundary = i;
                    break;
                }
            }
            _ if depth == 0
                && is_python
                && (starts_kw(text, code, i, "and")
                    || starts_kw(text, code, i, "or")
                    || starts_kw(text, code, i, "if")
                    || starts_kw(text, code, i, "else")) =>
            {
                boundary = i;
                break;
            }
            _ => {}
        }
    }
    trim_span(text, op_end, boundary)
}

fn keyword_boundary_ending_at(
    text: &str,
    code: &[bool],
    end: usize,
    is_python: bool,
) -> Option<usize> {
    if !text.is_char_boundary(end) {
        return None;
    }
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
        if end >= kw.len() {
            let start = end - kw.len();
            if text.get(start..end) == Some(*kw)
                && code[start..end].iter().all(|bit| *bit)
                && word_edge(text, start, end)
            {
                return Some(end);
            }
        }
    }
    None
}

fn starts_kw(text: &str, code: &[bool], at: usize, kw: &str) -> bool {
    let end = at + kw.len();
    text.get(at..end) == Some(kw)
        && code
            .get(at..end)
            .is_some_and(|bits| bits.iter().all(|bit| *bit))
        && word_edge(text, at, end)
}

fn trim_span(text: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    if start >= end
        || end > text.len()
        || !text.is_char_boundary(start)
        || !text.is_char_boundary(end)
    {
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
    let Some(prefix) = text.get(..eq_pos) else {
        return false;
    };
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
    if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
        return false;
    }
    let ident = |ch: char| ch.is_alphanumeric() || ch == '_';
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

    #[test]
    fn handles_utf8_identifiers_and_strings_without_panicking_across_languages() {
        use crate::operators::{scan_set, OperatorSet};

        // Python: exact Round-1 crash repro + tight `and(b)or` outer-loop continue + UTF-8 string.
        let py = "def ok(café, b, c):\n    msg = \"héllo and 🚀\"\n    if café == \"café or ño\" and(b)or c:\n        return café and b\n    return False\n";
        let py_mcdc = mcdc_mutants("src/check.py", py);
        assert!(py_mcdc
            .iter()
            .any(|m| m.original == "café" && m.replacement == "True"));
        assert!(py_mcdc
            .iter()
            .any(|m| m.original == "café" && m.replacement == "False"));
        assert!(py_mcdc
            .iter()
            .any(|m| m.original == "café == \"café or ño\""));
        assert!(py_mcdc.iter().any(|m| m.original == "(b)"));
        assert!(py_mcdc.iter().any(|m| m.original == "c"));
        for m in &py_mcdc {
            let _ = apply(py, m.start, m.end, &m.replacement);
        }
        assert!(!scan_set("src/check.py", py, OperatorSet::Mcdc).is_empty());

        // Rust: Unicode identifiers ending with ASCII (`café_x`) and non-ASCII (`café`) + UTF-8 literal.
        let rust = "pub fn ok(café: bool, café_x: &str) -> bool {\n    let s = \"日本語 && 🚀\";\n    café && café_x == s\n}\n";
        let rust_all = scan_set("src/check.rs", rust, OperatorSet::Mcdc);
        assert!(rust_all
            .iter()
            .any(|m| m.op == MCDC_TRUE && m.original == "café"));
        assert!(rust_all
            .iter()
            .any(|m| m.op == MCDC_FALSE && m.original == "café_x == s"));
        for m in &rust_all {
            let _ = apply(rust, m.start, m.end, &m.replacement);
        }

        // TypeScript: Unicode identifiers + UTF-8 template string + `&&` inside string literal.
        let ts = "export function ok(café: boolean, b: boolean): boolean {\n  const tag = `café ${b}`;\n  return café && tag !== \"héllo && 🚀\";\n}\n";
        let ts_all = scan_set("src/check.ts", ts, OperatorSet::Mcdc);
        assert!(ts_all
            .iter()
            .any(|m| m.op == MCDC_TRUE && m.original == "café"));
        assert!(ts_all
            .iter()
            .any(|m| m.op == MCDC_FALSE && m.original == "tag !== \"héllo && 🚀\""));
        for m in &ts_all {
            let _ = apply(ts, m.start, m.end, &m.replacement);
        }

        // Go: Unicode identifiers + UTF-8 string literal.
        let go = "package auth\nfunc ok(café bool, b string) bool {\n\treturn café && b == \"naïve || 🚀\"\n}\n";
        let go_all = scan_set("src/check.go", go, OperatorSet::Mcdc);
        assert!(go_all
            .iter()
            .any(|m| m.op == MCDC_TRUE && m.original == "café"));
        assert!(go_all
            .iter()
            .any(|m| m.op == MCDC_FALSE && m.original == "b == \"naïve || 🚀\""));
        for m in &go_all {
            let _ = apply(go, m.start, m.end, &m.replacement);
        }
    }

    /// Finding 6 (2026-12-16): Rust match guard `Some(v) if v > 0 && allowed => v,` must stop the
    /// right clause before `=>`, and C++ `T&&` rvalue/forwarding references must not be treated as
    /// boolean `&&` while real C++ boolean `&&` conditions keep working.
    #[test]
    fn rust_match_guard_stops_before_fat_arrow_and_cpp_rvalue_refs_are_skipped() {
        let rust = "\
pub fn pick(opt: Option<i32>, allowed: bool) -> i32 {
    match opt {
        Some(v) if v > 0 && allowed => v,
        _ => 0,
    }
}
";
        let rust_mutants = mcdc_mutants("src/guard.rs", rust);
        let originals: Vec<&str> = rust_mutants.iter().map(|m| m.original.as_str()).collect();
        assert_eq!(
            originals,
            vec!["v > 0", "v > 0", "allowed", "allowed"],
            "{originals:?}"
        );
        for m in &rust_mutants {
            let mutated = apply(rust, m.start, m.end, &m.replacement);
            assert!(
                mutated.contains("=> v,"),
                "match arm fat arrow was broken: {mutated}"
            );
        }

        let cpp = "\
#include <utility>
template <typename T>
void sink(T&& value) {
    auto&& alias = std::forward<T&&>(value);
    for (auto&& item : alias) {
        (void)item;
    }
}
template <typename... Args>
void variadic(Args&&... args) {
    (void)sizeof...(args);
}
struct Mover {
    Mover(Mover&& other);
};
struct Box {
    public:
    Box(Box&& other) noexcept = default;
    Box(Mover&& payload);
    void take(const Box&& b);
    void run() const && noexcept {}
};
auto fn = [](Box&& b) { return &b; };
bool check(bool a, bool b, bool cond, Box* ptr) {
    if (a && b) {
        return true;
    } else sink_bool(a && b);
    ptr->verify(a && b);
    ns::verify(a && b);
    ok(ok && b);
    bool t = cond ? foo(a && b) : bar(a && b);
    return t && a && b;
}
";
        let cpp_mutants = mcdc_mutants("src/box.cpp", cpp);
        let cpp_lines: Vec<u32> = cpp_mutants.iter().map(|m| m.line).collect();
        // Lines 25, 27, 28 (`ptr->verify`), 29 (`ns::verify`), 30 (`ok(ok && b)`),
        // 31 (`cond ? foo(a && b) : bar(a && b)` — both sides!), and 32 (`return t && a && b;`).
        for expected in [25u32, 27, 28, 29, 30, 31, 32] {
            assert!(
                cpp_lines.contains(&expected),
                "missing MC/DC mutant on line {expected}: {cpp_lines:?}"
            );
        }
        assert!(
            cpp_lines
                .iter()
                .all(|line| matches!(*line, 25 | 27 | 28 | 29 | 30 | 31 | 32)),
            "unexpected C++ rvalue-ref mutants: {cpp_lines:?}"
        );
        // Line 31 has two `&&` calls (`foo(a && b)` and `bar(a && b)`): 4 clauses * 2 ops = 8 mutants.
        assert_eq!(
            cpp_lines.iter().filter(|l| **l == 31).count(),
            8,
            "ternary dropped one branch on line 31: {cpp_mutants:?}"
        );
        let cpp_core = crate::operators::scan("src/box.cpp", cpp, false);
        let core_and_lines: Vec<u32> = cpp_core
            .iter()
            .filter(|m| m.original == "&&")
            .map(|m| m.line)
            .collect();
        assert_eq!(
            core_and_lines,
            vec![25, 27, 28, 29, 30, 31, 31, 32, 32],
            "core && operator mismatched C++ boolean vs rvalue ref: {cpp_core:?}"
        );
    }
}
