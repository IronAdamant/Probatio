//! Safe filesystem I/O, symlink/reparse-point confinement, advisory out-dir locking,
//! bounded deadline math, and Probatio-local Law G4 symlink/junction defense-in-depth.
//!
//! First principles:
//! - Never follow symlinks or NTFS reparse points when mutating scratch files or writing
//!   Probatio artifacts (`plan.json`, `survivors.json`, `receipt.json`, `cost.json`, `clock.json`).
//! - Never allow integer or `Instant + Duration` arithmetic to panic on extreme user inputs.
//! - Serialize concurrent `mutate diff` runs sharing an `--out` directory with an OS advisory lock.

use crate::velum::root::{normalize_separators, strip_verbatim_prefix};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Upper cap (30 days) for any user-supplied or env-supplied deadline duration so
/// `Instant::checked_add` and `Duration` conversions never overflow or panic.
pub const MAX_BOUNDED_SECS: u64 = 30 * 24 * 3600;
const MAX_BOUNDED_MILLIS: u64 = MAX_BOUNDED_SECS * 1000;

static TEMP_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Compute a deadline from `started` plus `secs`, clamped to `MAX_BOUNDED_SECS` via `checked_add`.
pub fn bounded_deadline_secs(started: Instant, secs: u64) -> Option<Instant> {
    started.checked_add(Duration::from_secs(secs.min(MAX_BOUNDED_SECS)))
}

/// Compute a deadline from `started` plus `millis`, clamped to `MAX_BOUNDED_MILLIS`.
pub fn bounded_deadline_millis(started: Instant, millis: u64) -> Option<Instant> {
    started.checked_add(Duration::from_millis(millis.min(MAX_BOUNDED_MILLIS)))
}

/// Compute a deadline from `started` plus `dur`, clamped to `MAX_BOUNDED_SECS`.
pub fn bounded_deadline_duration(started: Instant, dur: Duration) -> Option<Instant> {
    let cap = Duration::from_secs(MAX_BOUNDED_SECS);
    started.checked_add(dur.min(cap))
}

#[cfg(windows)]
fn is_windows_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    (meta.file_attributes() & 0x0400) != 0
}

#[cfg(not(windows))]
fn is_windows_reparse(_meta: &fs::Metadata) -> bool {
    false
}

/// True if `meta` (from `fs::symlink_metadata`) represents a symlink or Windows reparse point
/// (including NTFS directory junctions and mount points).
pub fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || is_windows_reparse(meta)
}

/// Case-insensitive (Windows) or case-sensitive (Unix) prefix containment on normalized `/` paths.
pub fn path_starts_with_ci(path: &Path, base: &Path) -> bool {
    let p_s = normalize_separators(&strip_verbatim_prefix(path));
    let b_s = normalize_separators(&strip_verbatim_prefix(base))
        .trim_end_matches('/')
        .to_string();
    if cfg!(windows) {
        let pl = p_s.to_ascii_lowercase();
        let bl = b_s.to_ascii_lowercase();
        pl == bl || pl.starts_with(&format!("{bl}/"))
    } else {
        p_s == b_s || p_s.starts_with(&format!("{b_s}/"))
    }
}

/// Walk every relative component from `base` down to `target` (inclusive) and refuse if any
/// existing component is a symlink or Windows reparse point.
pub fn reject_symlink_ancestors(base: &Path, target: &Path) -> Result<(), String> {
    let rel = match target.strip_prefix(base) {
        Ok(r) => r,
        Err(_) => return Ok(()),
    };
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(format!(
                    "refused path traversal '..' in {}",
                    target.display()
                ));
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&cur) {
                    if is_symlink_or_reparse(&meta) {
                        return Err(format!(
                            "refused symlink or reparse point in path: {}",
                            cur.display()
                        ));
                    }
                }
            }
            Component::RootDir | Component::Prefix(_) => {}
        }
    }
    Ok(())
}

/// Verify `target` is an existing regular non-symlink file whose ancestors inside `root` contain
/// no symlinks/reparse points and whose canonical path stays strictly inside canonical `root`.
pub fn verify_contained_regular_write(root: &Path, target: &Path) -> Result<(), String> {
    reject_symlink_ancestors(root, target)?;
    let meta = fs::symlink_metadata(target)
        .map_err(|e| format!("cannot inspect mutant target {}: {e}", target.display()))?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(format!(
            "refused mutating symlink, reparse point, or non-regular file: {}",
            target.display()
        ));
    }
    let canon_root = fs::canonicalize(root)
        .map(|p| strip_verbatim_prefix(&p))
        .map_err(|e| format!("cannot resolve mutant tree root {}: {e}", root.display()))?;
    let parent = target
        .parent()
        .ok_or_else(|| format!("mutant target {} has no parent", target.display()))?;
    let canon_parent = fs::canonicalize(parent)
        .map(|p| strip_verbatim_prefix(&p))
        .map_err(|e| format!("cannot resolve mutant parent {}: {e}", parent.display()))?;
    if !path_starts_with_ci(&canon_parent, &canon_root) {
        return Err(format!(
            "refused mutating file outside mutant tree root: {}",
            target.display()
        ));
    }
    let canon_target = fs::canonicalize(target)
        .map(|p| strip_verbatim_prefix(&p))
        .map_err(|e| format!("cannot resolve mutant target {}: {e}", target.display()))?;
    if !path_starts_with_ci(&canon_target, &canon_root) {
        return Err(format!(
            "refused mutating target resolving outside mutant tree root: {}",
            target.display()
        ));
    }
    Ok(())
}

/// True if a symlink at `link_in_tree` pointing to `target` is absolute or lexically escapes
/// `tree_root` (meaning recreating it in a mutant slot could target external or live-repo files).
pub fn symlink_target_escapes(link_in_tree: &Path, target: &Path, tree_root: &Path) -> bool {
    if target.is_absolute() {
        return true;
    }
    let Some(parent) = link_in_tree.parent() else {
        return true;
    };
    let joined = normalize_lexical(&parent.join(target));
    let root_norm = normalize_lexical(tree_root);
    !path_starts_with_ci(&joined, &root_norm)
}

/// Purely lexical path normalization folding `.` and `..` without touching the filesystem.
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in strip_verbatim_prefix(path).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Refuse if `path` or any existing ancestor directory (stopping at filesystem root or system
/// temp dir) is a symlink or Windows reparse point.
pub fn refuse_symlink_output(path: &Path) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if is_symlink_or_reparse(&meta) {
            return Err(format!(
                "refused symlink or reparse point at output path: {}",
                path.display()
            ));
        }
    }
    let tmp_dir = normalize_lexical(&std::env::temp_dir());
    for anc in path.ancestors().skip(1) {
        if anc.as_os_str().is_empty() || anc.parent().is_none() {
            break;
        }
        if normalize_lexical(anc) == tmp_dir {
            break;
        }
        if let Ok(meta) = fs::symlink_metadata(anc) {
            if is_symlink_or_reparse(&meta) {
                return Err(format!(
                    "refused symlink or reparse point in output directory: {}",
                    anc.display()
                ));
            }
        }
    }
    Ok(())
}

/// Atomically write `content` to `path` via a sibling `create_new` temp file + rename,
/// refusing symlinks/reparse points on `path` and its output parent directories.
pub fn atomic_write_no_symlink(path: &Path, content: &str) -> Result<(), String> {
    refuse_symlink_output(path)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.is_file() {
            return Err(format!(
                "refused overwriting non-regular output path: {}",
                path.display()
            ));
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("output path {} has no parent", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("{} could not be created: {e}", parent.display()))?;
    refuse_symlink_output(path)?;

    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("probatio");
    let pid = std::process::id();
    let seq = TEMP_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.tmp.{pid}.{seq}"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("cannot create temp file {}: {e}", tmp.display()))?;
    if let Err(e) = file
        .write_all(content.as_bytes())
        .and_then(|_| file.flush())
    {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot write temp file {}: {e}", tmp.display()));
    }
    drop(file);

    // Re-check right before rename so a symlink swap cannot slip in.
    if let Ok(meta) = fs::symlink_metadata(path) {
        if is_symlink_or_reparse(&meta) || !meta.is_file() {
            let _ = fs::remove_file(&tmp);
            return Err(format!(
                "refused symlink or non-regular file at output path: {}",
                path.display()
            ));
        }
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot replace {}: {e}", path.display()));
    }
    Ok(())
}

/// Exclusive advisory lock on `<out>/lock`, automatically released by the OS on drop or crash.
pub struct OutDirLock {
    _file: File,
}

impl OutDirLock {
    pub fn acquire(out: &Path) -> Result<OutDirLock, String> {
        refuse_symlink_output(out)?;
        fs::create_dir_all(out)
            .map_err(|e| format!("{} could not be created: {e}", out.display()))?;
        let lock_path = out.join("lock");
        refuse_symlink_output(&lock_path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("{} could not be opened: {e}", lock_path.display()))?;
        file.lock()
            .map_err(|e| format!("{} could not be locked: {e}", lock_path.display()))?;
        Ok(OutDirLock { _file: file })
    }
}

/// Probatio-local Law G4 defense-in-depth (supplements embedded `velum::git_union` without
/// touching `src/velum/`):
/// 1. Walks every relative ancestor directory prefix of each file in `files` (and from
///    `repo_root` to `package`) to flag in-repo symlinks and NTFS directory junctions.
/// 2. Inspects `git ls-files --stage -z` to flag staged `120000` symlinks even when Windows
///    `core.symlinks=false` checks them out as plain text files.
///
/// Removes flagged entries from `files` and returns the count of newly flagged/skipped entries.
pub fn count_local_g4_symlinks(repo_root: &Path, package: &Path, files: &mut Vec<String>) -> usize {
    let mut skipped = 0usize;
    let mut flagged_paths: HashSet<String> = HashSet::new();

    // (a) Flag staged `120000` git symlinks via `git ls-files --stage -z`.
    if let Ok(output) = crate::git_util::git_cmd(package)
        .args(["ls-files", "--stage", "-z"])
        .output()
    {
        if output.status.success() {
            for entry in output.stdout.split(|&b| b == 0) {
                if entry.is_empty() {
                    continue;
                }
                let text = String::from_utf8_lossy(entry);
                let Some((meta_part, path_part)) = text.split_once('\t') else {
                    continue;
                };
                if meta_part.starts_with("120000 ") {
                    let norm = path_part.replace('\\', "/");
                    if flagged_paths.insert(norm) {
                        skipped += 1;
                    }
                }
            }
        }
    }

    // (b) Check every relative ancestor directory prefix from `repo_root` to `package` and from
    // `package` to every file in `files` for symlinks or Windows directory junctions.
    let mut dir_cache: HashSet<PathBuf> = HashSet::new();
    let mut bad_dirs: HashSet<PathBuf> = HashSet::new();
    let mut pkg_ancestor_bad = false;
    if let Ok(rel_pkg) = package.strip_prefix(repo_root) {
        let mut cur = repo_root.to_path_buf();
        for comp in rel_pkg.components() {
            if let Component::Normal(seg) = comp {
                cur.push(seg);
                if fs::symlink_metadata(&cur)
                    .map(|m| is_symlink_or_reparse(&m))
                    .unwrap_or(false)
                {
                    pkg_ancestor_bad = true;
                    break;
                }
            }
        }
    }
    if pkg_ancestor_bad {
        let count = files.len().max(1);
        files.clear();
        return skipped + count;
    }

    let mut kept = Vec::with_capacity(files.len());
    for rel in files.drain(..) {
        if flagged_paths.contains(&rel) {
            continue;
        }
        let mut cur = package.to_path_buf();
        let mut has_bad_ancestor = false;
        let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        for seg in &parts {
            cur.push(seg);
            if bad_dirs.contains(&cur) {
                has_bad_ancestor = true;
                break;
            }
            if dir_cache.insert(cur.clone())
                && fs::symlink_metadata(&cur)
                    .map(|m| is_symlink_or_reparse(&m))
                    .unwrap_or(false)
            {
                bad_dirs.insert(cur.clone());
                has_bad_ancestor = true;
                break;
            }
        }
        if has_bad_ancestor {
            if flagged_paths.insert(rel) {
                skipped += 1;
            }
        } else {
            kept.push(rel);
        }
    }
    *files = kept;
    skipped
}

/// Validate an explicitly supplied `--line-map` file: reject Windows device paths, NTFS ADS,
/// symlinks/reparse points, empty/unreadable files, and corrupt `.json` or JSON-like content
/// while preserving valid JSON objects, supported coverage profiles (Go/LCOV/coverage.py),
/// and plain-text permission slips (`*.txt`).
pub fn validate_line_map_file(raw_path: &str) -> Result<(), String> {
    crate::mcp_guard::check_lexical_path_safety(raw_path, "--line-map")?;
    let mp = Path::new(raw_path);
    if let Ok(meta) = fs::symlink_metadata(mp) {
        if is_symlink_or_reparse(&meta) || !meta.is_file() {
            return Err(format!(
                "--line-map {raw_path} is a symlink or non-regular file"
            ));
        }
    }
    if !mp.is_file() {
        return Err(format!("--line-map {raw_path} is not a file"));
    }
    let body = fs::read_to_string(mp)
        .map_err(|e| format!("--line-map {raw_path} could not be read: {e}"))?;
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(format!("--line-map {raw_path} is empty"));
    }
    let is_json_ext = mp
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json"));
    let looks_json = trimmed.starts_with('{') || trimmed.starts_with('[');
    if (is_json_ext || looks_json) && crate::coverage::normalize(&body).is_none() {
        match crate::json::parse(&body) {
            Ok(crate::json::Value::Object(_)) => {}
            Ok(_) => {
                return Err(format!(
                    "--line-map {raw_path} must be a JSON object or supported coverage profile"
                ));
            }
            Err(e) => {
                return Err(format!("--line-map {raw_path} is corrupt JSON: {e}"));
            }
        }
    }
    Ok(())
}

/// Hardened Law G4 working-tree denominator (`tracked + untracked - deleted`) routed strictly
/// through `crate::git_util::git_cmd` (trusted OS `git.exe`, full `GIT_*` env scrubbing,
/// `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=NUL`/`/dev/null`, `-c core.fsmonitor=false`)
/// while reusing `velum::root` and `velum::git_union` parsers without modifying `src/velum/`.
pub fn collect_git_union_hardened(
    repo_root: &Path,
    allow_home_root: bool,
) -> Result<
    (
        PathBuf,
        Vec<String>,
        crate::velum::git_union::DenominatorAccounting,
    ),
    (i32, String),
> {
    use crate::velum::git_union::{
        compute_union_paths, parse_staged_symlinks, DenominatorAccounting, DENOMINATOR_SOURCE,
    };
    let validated = crate::velum::root::validate_root_path(repo_root, allow_home_root)
        .map_err(|e| (-1, format!("invalid repository root: {e}")))?;
    let canon_root = fs::canonicalize(&validated)
        .map(|p| strip_verbatim_prefix(&p))
        .unwrap_or(validated);
    let run_ls = |args: &[&str]| -> Result<Vec<u8>, (i32, String)> {
        let out = crate::git_util::git_cmd(&canon_root)
            .args(args)
            .output()
            .map_err(|e| (-1, format!("failed to invoke git: {e}")))?;
        let code = out.status.code().unwrap_or(-1);
        if !out.status.success() {
            return Err((
                code,
                format!(
                    "git denominator command 'git {}' exited {code}: {}",
                    args.join(" "),
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            ));
        }
        Ok(out.stdout)
    };
    let union_z = run_ls(&[
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
    ])?;
    let deleted_z = run_ls(&["ls-files", "--deleted", "-z"])?;
    let stage_z = run_ls(&["ls-files", "--cached", "--stage", "-z"])?;
    let staged_syms = parse_staged_symlinks(&stage_z);
    let (candidates, mut skipped_entries) = compute_union_paths(&union_z, &deleted_z);
    let mut files = Vec::with_capacity(candidates.len());
    for rel in candidates {
        if rel.is_empty()
            || rel.contains('\0')
            || rel.starts_with('/')
            || rel
                .split('/')
                .any(|s| s.is_empty() || s == "." || s == "..")
        {
            skipped_entries.push(rel);
            continue;
        }
        let full = canon_root.join(&rel);
        let meta = match fs::symlink_metadata(&full) {
            Ok(m) => m,
            Err(_) => {
                skipped_entries.push(rel);
                continue;
            }
        };
        if is_symlink_or_reparse(&meta) || staged_syms.contains(&rel) {
            skipped_entries.push(rel);
            continue;
        }
        if meta.is_dir() {
            continue;
        }
        if !meta.is_file() {
            skipped_entries.push(rel);
            continue;
        }
        match fs::canonicalize(&full) {
            Ok(cf) if path_starts_with_ci(&cf, &canon_root) => files.push(rel),
            _ => skipped_entries.push(rel),
        }
    }
    let accounting = DenominatorAccounting {
        source: DENOMINATOR_SOURCE,
        scanned_file_count: files.len(),
        skipped_file_count: skipped_entries.len(),
        skipped_rule_count: 0,
        subprocess_exit_code: 0,
        headers_included: true,
        tests_and_gates_included: true,
    };
    Ok((canon_root, files, accounting))
}
