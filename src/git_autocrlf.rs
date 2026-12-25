//! Pure-Rust Windows `core.autocrlf` system config lookup (`C2-E2E-1`).
//!
//! When `git_util::git_cmd` sets `GIT_CONFIG_NOSYSTEM=1` (to prevent system config
//! hooks/fsmonitor execution), standard Git-for-Windows CRLF checkouts lose the
//! `<GitInstallDir>/etc/gitconfig` `core.autocrlf = true` setting and falsely mismatch
//! LF blobs in the index.
//!
//! First principles:
//! - Zero external commands, zero `unsafe` code, zero execution of system config hooks.
//! - Respect explicit repo-local `core.autocrlf` first (resolving linked worktree `.git`
//!   files via `gitdir:` + `commondir`, plus `<git_dir>/config.worktree`).
//! - Only when local config does NOT set `core.autocrlf`, read `<GitInstallDir>/etc/gitconfig`
//!   adjacent to the trusted `git.exe`, refusing symlinks/reparse points and capping reads,
//!   and extract ONLY a safe value (`"true"` | `"false"` | `"input"`).

use crate::safe_io::is_symlink_or_reparse;
use crate::velum::root::strip_verbatim_prefix;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_CONFIG_BYTES: u64 = 256 * 1024;
const MAX_POINTER_BYTES: u64 = 8 * 1024;
const MAX_ANCESTOR_WALK: usize = 64;

/// Return `Some("core.autocrlf=<val>")` when `dir`'s local `.git/config` does NOT
/// explicitly configure `core.autocrlf` and `<GitInstallDir>/etc/gitconfig` (derived
/// from trusted `git_bin`) declares a safe `core.autocrlf` (`true` | `false` | `input`).
pub fn windows_system_autocrlf_arg(git_bin: &Path, dir: &Path) -> Option<String> {
    if repo_local_sets_autocrlf(dir) {
        return None;
    }
    let val = read_system_git_autocrlf(git_bin)?;
    Some(format!("core.autocrlf={val}"))
}

/// True if the repository enclosing `dir` (supporting standard `.git/` directories,
/// subdirectories, and linked worktree `.git` files via `gitdir:` + `commondir`)
/// explicitly defines `autocrlf` under `[core]` in local config.
pub fn repo_local_sets_autocrlf(dir: &Path) -> bool {
    let Some((git_dir, common_dir)) = resolve_git_dirs(dir) else {
        return false;
    };
    if read_regular_file_capped(&common_dir.join("config"), MAX_CONFIG_BYTES)
        .is_some_and(|text| parse_core_autocrlf_raw(&text).is_some())
    {
        return true;
    }
    if git_dir != common_dir
        && read_regular_file_capped(&git_dir.join("config.worktree"), MAX_CONFIG_BYTES)
            .is_some_and(|text| parse_core_autocrlf_raw(&text).is_some())
    {
        return true;
    }
    false
}

/// Read `<GitInstallDir>/etc/gitconfig` relative to a trusted `git` binary and extract
/// a safe `core.autocrlf` value (`"true"` | `"false"` | `"input"`), refusing symlinks
/// and NTFS reparse points.
pub fn read_system_git_autocrlf(git_bin: &Path) -> Option<&'static str> {
    for cfg in system_gitconfig_candidates(git_bin) {
        let Some(etc_dir) = cfg.parent() else {
            continue;
        };
        let Ok(dir_meta) = fs::symlink_metadata(etc_dir) else {
            continue;
        };
        if is_symlink_or_reparse(&dir_meta) || !dir_meta.is_dir() {
            continue;
        }
        let Some(text) = read_regular_file_capped(&cfg, MAX_CONFIG_BYTES) else {
            continue;
        };
        if let Some(val) = parse_core_autocrlf(&text) {
            return Some(val);
        }
    }
    None
}

fn system_gitconfig_candidates(git_bin: &Path) -> Vec<PathBuf> {
    let clean = strip_verbatim_prefix(git_bin);
    let Some(p1) = clean.parent() else {
        return Vec::new();
    };
    let p2 = p1.parent().filter(|p| p.parent().is_some());
    let p3 = p2.and_then(Path::parent).filter(|p| p.parent().is_some());
    let p2_is_mingw = p2
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|n| {
            n.eq_ignore_ascii_case("mingw64")
                || n.eq_ignore_ascii_case("mingw32")
                || n.eq_ignore_ascii_case("clangarm64")
        });
    let mut out = Vec::new();
    if p2_is_mingw {
        if let Some(root) = p3 {
            out.push(root.join("etc").join("gitconfig"));
        }
        if let Some(mingw) = p2 {
            out.push(mingw.join("etc").join("gitconfig"));
        }
    } else {
        if let Some(root) = p2 {
            out.push(root.join("etc").join("gitconfig"));
            out.push(root.join("mingw64").join("etc").join("gitconfig"));
            out.push(root.join("mingw32").join("etc").join("gitconfig"));
        }
        if let Some(root) = p3 {
            out.push(root.join("etc").join("gitconfig"));
        }
    }
    out
}

fn resolve_git_dirs(start: &Path) -> Option<(PathBuf, PathBuf)> {
    let clean = strip_verbatim_prefix(start);
    let mut git_dir = None;
    for anc in clean.ancestors().take(MAX_ANCESTOR_WALK) {
        if anc.as_os_str().is_empty() {
            break;
        }
        let dot_git = anc.join(".git");
        let Ok(meta) = fs::symlink_metadata(&dot_git) else {
            continue;
        };
        if is_symlink_or_reparse(&meta) {
            return None;
        }
        if meta.is_dir() {
            git_dir = Some(dot_git);
            break;
        }
        if meta.is_file() {
            let text = read_regular_file_capped(&dot_git, MAX_POINTER_BYTES)?;
            let target = text.lines().find_map(|line| {
                let t = line.trim().trim_start_matches('\u{FEFF}');
                t.get(..7)
                    .filter(|p| p.eq_ignore_ascii_case("gitdir:"))
                    .map(|_| t[7..].trim())
                    .filter(|s| !s.is_empty() && !s.contains('\0'))
            })?;
            let resolved = resolve_rel_dir(anc, target)?;
            git_dir = Some(resolved);
            break;
        }
    }
    let git_dir = git_dir?;
    let common_dir = read_regular_file_capped(&git_dir.join("commondir"), MAX_POINTER_BYTES)
        .and_then(|text| {
            let raw = text.lines().next()?.trim();
            if raw.is_empty() || raw.contains('\0') {
                None
            } else {
                resolve_rel_dir(&git_dir, raw)
            }
        })
        .unwrap_or_else(|| git_dir.clone());
    Some((git_dir, common_dir))
}

fn resolve_rel_dir(base: &Path, raw: &str) -> Option<PathBuf> {
    let p = Path::new(raw);
    let cand = if p.is_absolute() {
        crate::safe_io::normalize_lexical(p)
    } else {
        crate::safe_io::normalize_lexical(&base.join(p))
    };
    let meta = fs::symlink_metadata(&cand).ok()?;
    (!is_symlink_or_reparse(&meta) && meta.is_dir()).then_some(cand)
}

fn read_regular_file_capped(path: &Path, max_bytes: u64) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Extract a validated safe `core.autocrlf` value (`"true"` | `"false"` | `"input"`)
/// from Git INI config text.
pub fn parse_core_autocrlf(content: &str) -> Option<&'static str> {
    let raw = parse_core_autocrlf_raw(content)?;
    match raw.to_ascii_lowercase().as_str() {
        "true" => Some("true"),
        "false" => Some("false"),
        "input" => Some("input"),
        _ => None,
    }
}

fn parse_core_autocrlf_raw(content: &str) -> Option<String> {
    let mut in_core = false;
    let mut value: Option<String> = None;
    for (idx, raw_line) in content.lines().enumerate() {
        let mut line = if idx == 0 {
            raw_line.trim_start_matches('\u{FEFF}')
        } else {
            raw_line
        }
        .trim_start();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            let Some(close) = line.find(']') else {
                in_core = false;
                continue;
            };
            let header = line[1..close].trim();
            in_core = header.eq_ignore_ascii_case("core");
            line = line[close + 1..].trim_start();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
        }
        if !in_core {
            continue;
        }
        let cleaned = strip_inline_comment(line);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim().eq_ignore_ascii_case("autocrlf") {
                value = Some(unquote_git_value(v.trim()));
            }
        } else if trimmed.eq_ignore_ascii_case("autocrlf") {
            value = Some("true".to_string());
        }
    }
    value
}

fn strip_inline_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' | ';' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn unquote_git_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            other => out.push(other),
        }
    }
    out.trim().to_string()
}
