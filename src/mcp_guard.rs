//! MCP path confinement and strict integer argument validation (`PR-P2-7`, `PR-P2-18`).
//!
//! First principles: every MCP tool — including the raw-argv `probatio` tool — must confine
//! file/directory reads and writes to the resolved `project_root` / `worktree_root` / repo root,
//! lexically rejecting Windows device namespaces (`\\?\CON`, `CONIN$`), NTFS ADS (`:stream`),
//! symlinks/reparse points, and out-of-repo escapes BEFORE touching the filesystem or creating
//! any output files such as `<out>/lines.json` or `<state>/sealed.json`.

use crate::chisel_chain_guard::is_unsafe_device_path_lex;
use crate::json::Value;
use crate::safe_io::{is_symlink_or_reparse, normalize_lexical, path_starts_with_ci};
use crate::velum::json::JsonValue;
use crate::velum::root::{has_ntfs_ads, strip_verbatim_prefix};
use std::fs;
use std::path::{Path, PathBuf};

/// Hard per-line byte ceiling for MCP JSON-RPC 2.0 requests (4 MiB, aligned with Velum & Mem-Harness).
pub const MAX_MCP_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum prefix bytes retained when draining an oversized JSON-RPC 2.0 line so a top-level
/// primitive `"id"` can still be echoed in the `-32600` error reply (8 KiB).
pub const OVERSIZED_ID_PREFIX_BYTES: usize = 8 * 1024;

/// Exact `2^63` as `f64` (`9223372036854775808.0`). Any finite non-negative integer float strictly
/// below this bound converts into `0..=i64::MAX` without clamping or precision overflow.
const TWO_POW_63_F64: f64 = 9_223_372_036_854_775_808.0;

/// Strict non-negative `i64` parser (`0..=i64::MAX`) for MCP integer arguments (`timeoutMs`, etc.).
/// Rejects `u64::MAX` strings, `1e30` floats, negatives, NaN/Inf, and fractional floats.
pub fn parse_strict_nonneg_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Int(n) if *n >= 0 => Some(*n),
        Value::Float(f)
            if f.is_finite() && f.fract() == 0.0 && *f >= 0.0 && *f < TWO_POW_63_F64 =>
        {
            Some(*f as i64)
        }
        Value::String(text) => text.trim().parse::<i64>().ok().filter(|n| *n >= 0),
        _ => None,
    }
}

/// True when `--patch` / `patch` holds inline unified diff text rather than a filesystem path.
pub fn looks_like_inline_diff(given: &str) -> bool {
    given.contains('\n') && (given.contains("\n@@ ") || given.starts_with("@@ "))
        || given.starts_with("diff --git")
        || given.starts_with("--- ")
}

/// True when `--faults` / `faults` holds inline JSON array text rather than a filesystem path.
pub fn looks_like_inline_json(given: &str) -> bool {
    let trimmed = given.trim_start();
    trimmed.starts_with('[') || trimmed.starts_with('{')
}

/// Reject Windows device paths and NTFS ADS lexically BEFORE any filesystem call.
pub fn check_lexical_path_safety(raw: &str, label: &str) -> Result<(), String> {
    if is_unsafe_device_path_lex(raw) {
        return Err(format!("{label}: Windows device path refused ({raw})"));
    }
    if has_ntfs_ads(Path::new(raw)) {
        return Err(format!(
            "{label}: NTFS alternate data stream path refused ({raw})"
        ));
    }
    Ok(())
}

/// Canonicalize `root` (or normalize lexically if it does not yet exist).
pub fn canonical_root(root: &Path) -> PathBuf {
    fs::canonicalize(root)
        .map(|p| strip_verbatim_prefix(&p))
        .unwrap_or_else(|_| normalize_lexical(root))
}

/// Resolve `raw` against `base_dir` and enforce that it:
/// 1. Contains no Windows device namespace or NTFS ADS (checked lexically first).
/// 2. Does not point to or traverse through a symlink / Windows reparse point.
/// 3. Resolves strictly inside `canon_confine_root`.
pub fn check_path_confined(
    raw: &str,
    base_dir: &Path,
    canon_confine_root: &Path,
    label: &str,
) -> Result<PathBuf, String> {
    check_lexical_path_safety(raw, label)?;
    let p = Path::new(raw);
    let candidate = if p.is_absolute() {
        strip_verbatim_prefix(p)
    } else {
        strip_verbatim_prefix(base_dir).join(p)
    };

    // Walk up to the deepest existing ancestor, collecting non-existing tail segments.
    let mut existing = candidate.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while fs::symlink_metadata(&existing).is_err() {
        let Some(name) = existing.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            break;
        };
        existing = parent.to_path_buf();
    }

    // Refuse symlink/reparse point on the existing leaf itself and on every component inside root.
    if let Ok(meta) = fs::symlink_metadata(&existing) {
        if is_symlink_or_reparse(&meta) {
            return Err(format!("{label}: symlink or reparse point refused ({raw})"));
        }
    }
    if let Ok(rel) = existing.strip_prefix(canon_confine_root) {
        let mut walk = canon_confine_root.to_path_buf();
        for comp in rel.components() {
            if let std::path::Component::Normal(seg) = comp {
                walk.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&walk) {
                    if is_symlink_or_reparse(&meta) {
                        return Err(format!(
                            "{label}: symlink or reparse point in path refused ({raw})"
                        ));
                    }
                }
            }
        }
    }

    let mut resolved = fs::canonicalize(&existing)
        .map(|c| strip_verbatim_prefix(&c))
        .unwrap_or_else(|_| normalize_lexical(&existing));
    for seg in tail.into_iter().rev() {
        resolved.push(seg);
    }
    let resolved = normalize_lexical(&resolved);
    if !path_starts_with_ci(&resolved, canon_confine_root) {
        return Err(format!(
            "{label}: path escapes project_root ({raw}). Nothing ran."
        ));
    }
    Ok(resolved)
}

/// Validate `targetDir`: always reject device paths, ADS, and symlinks/reparse points;
/// allow either paths inside `canon_confine_root` OR a verified Cargo target dir built for
/// `canon_confine_root` (`slots::target_fits`).
pub fn check_target_dir_confined(
    raw: &str,
    base_dir: &Path,
    canon_confine_root: &Path,
    label: &str,
) -> Result<(), String> {
    check_lexical_path_safety(raw, label)?;
    let p = Path::new(raw);
    let candidate = if p.is_absolute() {
        strip_verbatim_prefix(p)
    } else {
        strip_verbatim_prefix(base_dir).join(p)
    };
    if let Ok(meta) = fs::symlink_metadata(&candidate) {
        if is_symlink_or_reparse(&meta) {
            return Err(format!("{label}: symlink or reparse point refused ({raw})"));
        }
    }
    if check_path_confined(raw, base_dir, canon_confine_root, label).is_ok() {
        return Ok(());
    }
    if candidate.is_dir()
        && matches!(
            crate::slots::target_fits(&candidate, canon_confine_root),
            Ok(true)
        )
    {
        return Ok(());
    }
    Err(format!(
        "{label}: path escapes project_root and is not a verified cargo target directory for this checkout ({raw}). Nothing ran."
    ))
}

/// CLI flags on the raw-argv `probatio` MCP tool whose values are filesystem paths that must be
/// confined to `project_root`.
const RAW_ARGV_PATH_FLAGS: &[&str] = &[
    "state",
    "out",
    "package",
    "patches",
    "root",
    "page",
    "scores",
    "from",
    "repo",
    "line-map",
    "tests",
    "target-dir",
    "worktree-root",
    "project-root",
    "recorded",
    "actual",
    "golden",
    "ledger",
    "dir",
    "history",
    "skip-file",
    "patch",
    "faults",
    "chisel-tests",
    "chisel-impact-json",
    "direct",
    "kills",
];

/// Validate every path-bearing flag in a raw-argv `probatio` MCP tool call against `confine_root`.
pub fn confine_raw_argv(argv: &[String], cwd: &Path) -> Result<(), String> {
    let allow_home = argv.iter().any(|w| w == "--allow-home-root");
    let explicit_pr = extract_flag_value(argv, "project-root");
    let explicit_wt = extract_flag_value(argv, "worktree-root");
    let confine_base = if let Some(pr) = explicit_pr {
        crate::conventions::resolve_project_root(Path::new(&pr), allow_home, true)?
    } else if let Some(wt) = explicit_wt {
        check_lexical_path_safety(&wt, "probatio: --worktree-root")?;
        crate::conventions::guard_not_home_or_root(Path::new(&wt), allow_home)?;
        canonical_root(Path::new(&wt))
    } else {
        let base = crate::worktree::toplevel(cwd).unwrap_or_else(|| cwd.to_path_buf());
        canonical_root(&base)
    };
    let canon_root = canonical_root(&confine_base);

    let mut i = 0usize;
    while i < argv.len() {
        let tok = &argv[i];
        let Some(body) = tok.strip_prefix("--") else {
            i += 1;
            continue;
        };
        let (flag, inline_val) = match body.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (body, None),
        };
        if !RAW_ARGV_PATH_FLAGS.contains(&flag) {
            i += 1;
            continue;
        }
        let val = if let Some(v) = inline_val {
            v
        } else if let Some(next) = argv.get(i + 1) {
            i += 1;
            next.as_str()
        } else {
            i += 1;
            continue;
        };
        let label = format!("probatio: --{flag}");
        match flag {
            "patch" if looks_like_inline_diff(val) => {}
            "faults" if looks_like_inline_json(val) => {}
            "chisel-impact-json" => {
                crate::chisel_chain::parse_chisel_selection_in(&[], Some(val), Some(&canon_root))?;
            }
            "chisel-tests" => {
                crate::chisel_chain::parse_chisel_selection_in(
                    &[val.to_string()],
                    None,
                    Some(&canon_root),
                )?;
            }
            "target-dir" => {
                check_target_dir_confined(val, cwd, &canon_root, &label)?;
            }
            _ => {
                check_path_confined(val, cwd, &canon_root, &label)?;
            }
        }
        i += 1;
    }
    Ok(())
}

fn extract_flag_value(argv: &[String], key: &str) -> Option<String> {
    let prefix = format!("--{key}=");
    let exact = format!("--{key}");
    let mut i = 0usize;
    while i < argv.len() {
        if let Some(rest) = argv[i].strip_prefix(&prefix) {
            return Some(rest.to_string());
        }
        if argv[i] == exact {
            if let Some(next) = argv.get(i + 1) {
                return Some(next.clone());
            }
        }
        i += 1;
    }
    None
}

fn skip_json_ws(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && matches!(bytes[*pos], b' ' | b'\t' | b'\r' | b'\n') {
        *pos += 1;
    }
}

fn scan_json_string(bytes: &[u8], pos: &mut usize) -> bool {
    if bytes.get(*pos) != Some(&b'"') {
        return false;
    }
    *pos += 1;
    while *pos < bytes.len() {
        match bytes[*pos] {
            b'\\' => {
                *pos += 2;
                if *pos > bytes.len() {
                    *pos = bytes.len();
                    return false;
                }
            }
            b'"' => {
                *pos += 1;
                return true;
            }
            _ => *pos += 1,
        }
    }
    false
}

fn skip_json_value(bytes: &[u8], pos: &mut usize) -> bool {
    match bytes.get(*pos) {
        None => false,
        Some(b'"') => scan_json_string(bytes, pos),
        Some(b'{' | b'[') => {
            let mut depth = 1usize;
            *pos += 1;
            while *pos < bytes.len() && depth > 0 {
                match bytes[*pos] {
                    b'"' => {
                        if !scan_json_string(bytes, pos) {
                            return false;
                        }
                    }
                    b'{' | b'[' => {
                        depth += 1;
                        *pos += 1;
                    }
                    b'}' | b']' => {
                        depth -= 1;
                        *pos += 1;
                    }
                    _ => *pos += 1,
                }
            }
            depth == 0
        }
        Some(_) => {
            while *pos < bytes.len()
                && !matches!(
                    bytes[*pos],
                    b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']'
                )
            {
                *pos += 1;
            }
            *pos < bytes.len()
        }
    }
}

/// Extract a top-level primitive `"id"` (`String` or finite `Number`; never object, array,
/// boolean, `null`, nested `"id"`, or truncated literal) from the retained prefix of an
/// oversized JSON-RPC 2.0 line (`MR2-S-9`, `MR2-L-11`). Pure `std`, iterative O(n), zero panics.
pub fn extract_oversized_id(prefix: &[u8]) -> Option<Value> {
    let bounded = &prefix[..prefix.len().min(OVERSIZED_ID_PREFIX_BYTES)];
    let text = match std::str::from_utf8(bounded) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&bounded[..e.valid_up_to()]).ok()?,
    };
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    skip_json_ws(bytes, &mut pos);
    if bytes.get(pos) != Some(&b'{') {
        return None;
    }
    pos += 1;

    let mut found: Option<Value> = None;
    loop {
        skip_json_ws(bytes, &mut pos);
        match bytes.get(pos) {
            Some(b'"') => {}
            _ => break,
        }
        let key_start = pos;
        if !scan_json_string(bytes, &mut pos) {
            break;
        }
        let Some(key_slice) = text.get(key_start..pos) else {
            break;
        };
        let Ok(JsonValue::Str(key)) = JsonValue::parse(key_slice) else {
            break;
        };
        skip_json_ws(bytes, &mut pos);
        if bytes.get(pos) != Some(&b':') {
            break;
        }
        pos += 1;
        skip_json_ws(bytes, &mut pos);
        if pos >= bytes.len() {
            break;
        }

        if key == "id" {
            match bytes[pos] {
                b'"' => {
                    let v_start = pos;
                    if !scan_json_string(bytes, &mut pos) {
                        found = None;
                        break;
                    }
                    let Some(val_slice) = text.get(v_start..pos) else {
                        found = None;
                        break;
                    };
                    match JsonValue::parse(val_slice) {
                        Ok(JsonValue::Str(s)) => found = Some(Value::String(s)),
                        _ => {
                            found = None;
                            break;
                        }
                    }
                }
                b'-' | b'0'..=b'9' => {
                    let v_start = pos;
                    while pos < bytes.len()
                        && matches!(bytes[pos], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
                    {
                        pos += 1;
                    }
                    if !matches!(
                        bytes.get(pos),
                        Some(b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}')
                    ) {
                        found = None;
                        break;
                    }
                    let Some(val_slice) = text.get(v_start..pos) else {
                        found = None;
                        break;
                    };
                    match JsonValue::parse(val_slice) {
                        Ok(JsonValue::Int(n)) => found = Some(Value::Int(n)),
                        Ok(JsonValue::Float(f)) if f.is_finite() => found = Some(Value::Float(f)),
                        _ => {
                            found = None;
                            break;
                        }
                    }
                }
                _ => {
                    found = None;
                    if !skip_json_value(bytes, &mut pos) {
                        break;
                    }
                }
            }
        } else if !skip_json_value(bytes, &mut pos) {
            break;
        }

        skip_json_ws(bytes, &mut pos);
        match bytes.get(pos) {
            Some(b',') => pos += 1,
            _ => break,
        }
    }
    found
}
