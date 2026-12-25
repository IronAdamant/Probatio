//! Runner-command allowlist and Windows device-path / ADS / `project_root`
//! confinement guards for `chisel -> probatio` selection inputs (`MR1-17`, `C2-RT-1`,
//! `MR2-S-12`, `MR2-L-4`).

use crate::runner_cmd_specs::{self as specs, DoubleDash, PositionalPolicy, RunnerSpec};
use crate::safe_io::{is_symlink_or_reparse, path_starts_with_ci};
use crate::velum::root::{has_ntfs_ads, strip_verbatim_prefix};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Strict ASCII-printable guard for runner commands: rejects ALL non-ASCII bytes (Unicode
/// fullwidth dash `U+FF0D`, Unicode dashes `U+2010..U+2015`/`U+2212`, homoglyphs, Unicode
/// invisibles), control characters (except `\t`), and shell metacharacters.
fn is_safe_ascii_cmd_byte(b: u8) -> bool {
    b == b'\t'
        || ((0x20..=0x7E).contains(&b)
            && !matches!(
                b,
                b'&' | b';' | b'|' | b'`' | b'>' | b'<' | b'$' | b'%' | b'!' | b'^' | b'(' | b')'
            ))
}

fn is_ascii_printable_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| (0x21..=0x7E).contains(&b))
}

fn strip_quotes(raw: &str) -> String {
    raw.chars().filter(|&c| c != '"' && c != '\'').collect()
}

/// Confirm a command from `--chisel-impact-json` `run[]` invokes a recognized bare test runner
/// with strictly allowlisted case-sensitive ASCII flags, zero `@...` response files, strict
/// `mvn`/`gradle` lifecycle goals, and repo-contained non-traversal targets (`C2-RT-1`, `MR2-S-12`, `MR2-L-4`).
pub(crate) fn is_recognized_runner_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(is_safe_ascii_cmd_byte) {
        return false;
    }
    let tokens: Vec<&str> = trimmed.split_ascii_whitespace().collect();
    let Some(&first) = tokens.first() else {
        return false;
    };
    // Allow ONLY bare ASCII alphanumeric runner command names (no `/`, `\`, `:`, `.`, quotes).
    if !first.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return false;
    }
    let prog = first.to_ascii_lowercase();
    let rest = &tokens[1..];
    match prog.as_str() {
        "cargo" => match rest.first().copied() {
            Some("test") => validate_args(&specs::CARGO_TEST, &rest[1..]),
            Some("nextest") if rest.get(1).copied() == Some("run") => {
                validate_args(&specs::CARGO_NEXTEST, &rest[2..])
            }
            _ => false,
        },
        "go" => rest.first().copied() == Some("test") && validate_args(&specs::GO_TEST, &rest[1..]),
        "node" => {
            rest.first().copied() == Some("--test") && validate_args(&specs::NODE_TEST, &rest[1..])
        }
        "pytest" => validate_args(&specs::PYTEST, rest),
        "python" | "python3" | "py" => match (rest.first().copied(), rest.get(1).copied()) {
            (Some("-m"), Some("pytest")) => validate_args(&specs::PYTEST, &rest[2..]),
            (Some("-m"), Some("unittest")) => {
                if rest.get(2).copied() == Some("discover") {
                    validate_args(&specs::UNITTEST_DISCOVER, &rest[3..])
                } else {
                    validate_args(&specs::UNITTEST, &rest[2..])
                }
            }
            _ => false,
        },
        "npm" | "pnpm" | "yarn" => match rest.first().copied() {
            Some("test") => validate_args(&specs::NPM_TEST, &rest[1..]),
            Some("vitest") => validate_vitest(&rest[1..]),
            Some("jest") => validate_args(&specs::JEST, &rest[1..]),
            _ => false,
        },
        "bun" => match rest.first().copied() {
            Some("test") => validate_args(&specs::BUN_TEST, &rest[1..]),
            Some("vitest") => validate_vitest(&rest[1..]),
            Some("jest") => validate_args(&specs::JEST, &rest[1..]),
            _ => false,
        },
        "npx" => match rest.first().copied() {
            Some("jest") => validate_args(&specs::JEST, &rest[1..]),
            Some("vitest") => validate_vitest(&rest[1..]),
            Some("mocha") => validate_args(&specs::MOCHA, &rest[1..]),
            Some("playwright") if rest.get(1).copied() == Some("test") => {
                validate_args(&specs::PLAYWRIGHT, &rest[2..])
            }
            _ => false,
        },
        "jest" => validate_args(&specs::JEST, rest),
        "vitest" => validate_vitest(rest),
        "mocha" => validate_args(&specs::MOCHA, rest),
        "dotnet" => {
            rest.first().copied() == Some("test") && validate_args(&specs::DOTNET_TEST, &rest[1..])
        }
        "mix" => {
            rest.first().copied() == Some("test") && validate_args(&specs::MIX_TEST, &rest[1..])
        }
        "ctest" => validate_args(&specs::CTEST, rest),
        "phpunit" => validate_args(&specs::PHPUNIT, rest),
        "rspec" => validate_args(&specs::RSPEC, rest),
        "gradle" => validate_args(&specs::GRADLE, rest),
        "mvn" => validate_args(&specs::MVN, rest),
        _ => false,
    }
}

fn validate_vitest(args: &[&str]) -> bool {
    if args.first().copied() == Some("run") {
        validate_args(&specs::VITEST, &args[1..])
    } else {
        validate_args(&specs::VITEST, args)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BuildTaskKind {
    Test,
    Prep,
    Denied,
}

fn classify_mvn_goal(raw: &str) -> BuildTaskKind {
    match raw {
        "test" | "verify" => BuildTaskKind::Test,
        "test-compile" | "compile" => BuildTaskKind::Prep,
        _ => BuildTaskKind::Denied,
    }
}

fn is_safe_gradle_subproj_segment(seg: &str) -> bool {
    let b = seg.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        && !is_reserved_dos_device(seg)
}

fn classify_gradle_task(raw: &str) -> BuildTaskKind {
    if !is_ascii_printable_token(raw)
        || raw.contains(['"', '\'', '/', '\\'])
        || raw.starts_with(['-', '@'])
    {
        return BuildTaskKind::Denied;
    }
    let body = raw.strip_prefix(':').unwrap_or(raw);
    if body.is_empty() {
        return BuildTaskKind::Denied;
    }
    let segs: Vec<&str> = body.split(':').collect();
    if segs.len() > 9 {
        return BuildTaskKind::Denied;
    }
    let (subprojs, leaf) = (&segs[..segs.len() - 1], segs[segs.len() - 1]);
    if !subprojs
        .iter()
        .all(|seg| is_safe_gradle_subproj_segment(seg))
    {
        return BuildTaskKind::Denied;
    }
    match leaf {
        "test" | "check" | "verify" | "checkTest" => BuildTaskKind::Test,
        "testClasses" | "compile" | "test-compile" | "compileJava" | "compileTestJava"
        | "compileKotlin" | "compileTestKotlin" => BuildTaskKind::Prep,
        _ => BuildTaskKind::Denied,
    }
}

fn validate_args(spec: &RunnerSpec, args: &[&str]) -> bool {
    let mut saw_build_test_task = false;
    let mut i = 0;
    while i < args.len() {
        let raw = args[i];
        if !is_ascii_printable_token(raw) {
            return false;
        }
        let norm = strip_quotes(raw);
        if norm.is_empty() || raw.starts_with('@') || norm.starts_with('@') {
            return false;
        }
        if raw == "--" {
            if spec.positional != PositionalPolicy::Standard {
                return false;
            }
            return match spec.double_dash {
                DoubleDash::Deny => false,
                DoubleDash::Libtest => validate_args(&specs::LIBTEST_SPEC, &args[i + 1..]),
                DoubleDash::JsRunner => validate_args(&specs::JS_PASSTHROUGH, &args[i + 1..]),
                DoubleDash::FiltersOnly => args[i + 1..]
                    .iter()
                    .all(|t| is_safe_positional(t, spec.allow_node_id)),
            };
        }
        if norm.starts_with('/') {
            return false;
        }
        if !norm.starts_with('-') {
            match spec.positional {
                PositionalPolicy::Standard => {
                    if !is_safe_positional(raw, spec.allow_node_id) {
                        return false;
                    }
                }
                PositionalPolicy::MvnGoals => match classify_mvn_goal(raw) {
                    BuildTaskKind::Test => saw_build_test_task = true,
                    BuildTaskKind::Prep => {}
                    BuildTaskKind::Denied => return false,
                },
                PositionalPolicy::GradleTasks => match classify_gradle_task(raw) {
                    BuildTaskKind::Test => saw_build_test_task = true,
                    BuildTaskKind::Prep => {}
                    BuildTaskKind::Denied => return false,
                },
            }
            i += 1;
            continue;
        }
        let (raw_key, opt_val) = raw
            .split_once('=')
            .map_or((raw, None), |(k, v)| (k, Some(v)));
        if raw_key.contains(['"', '\'']) {
            return false;
        }
        // Match flags strictly case-sensitively (`-T` vs `-t`, `-k` vs `-K`, `-R` vs `-r`).
        let key = raw_key;
        if spec.allow_mvn_dtest && key == "-Dtest" {
            let Some(val) = opt_val else { return false };
            if !val.is_empty()
                && val.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$' | b'#' | b'*')
                })
            {
                i += 1;
                continue;
            }
            return false;
        }
        if let Some(raw_val) = opt_val {
            let is_path = spec.has_path_val(key);
            if !(is_path || spec.has_val(key)) || !is_safe_flag_value(raw_val, is_path) {
                return false;
            }
            i += 1;
        } else if spec.has_bool(key) {
            i += 1;
        } else if spec.has_val(key) || spec.has_path_val(key) {
            let is_path = spec.has_path_val(key);
            let Some(&next) = args.get(i + 1) else {
                return false;
            };
            if !is_safe_flag_value(next, is_path) {
                return false;
            }
            i += 2;
        } else {
            return false;
        }
    }
    match spec.positional {
        PositionalPolicy::Standard => true,
        PositionalPolicy::MvnGoals | PositionalPolicy::GradleTasks => saw_build_test_task,
    }
}

fn has_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn is_safe_flag_value(raw: &str, is_path: bool) -> bool {
    if !is_ascii_printable_token(raw) {
        return false;
    }
    let val = if !is_path
        && raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };
    !(val.is_empty()
        || val.contains(['"', '\''])
        || val.starts_with(['-', '/', '\\', '@'])
        || has_drive_prefix(val)
        || val.split(['/', '\\']).any(|seg| seg == "..")
        || is_unsafe_device_path_lex(val)
        || (is_path && val.contains(':')))
}

fn is_safe_positional(raw: &str, allow_node_id: bool) -> bool {
    if !is_ascii_printable_token(raw)
        || raw.contains(['"', '\''])
        || raw.starts_with(['-', '/', '\\', '@'])
        || has_drive_prefix(raw)
        || raw.split(['/', '\\']).any(|seg| seg == "..")
        || is_unsafe_device_path_lex(raw)
    {
        return false;
    }
    !(has_ntfs_ads(Path::new(raw)) && !(allow_node_id && is_test_node_id_with_colon(raw)))
}

/// Lexical guard rejecting Windows device namespaces (`\\?\CON`, `\\.\...`),
/// interior NUL bytes, and reserved DOS device names (`CON`, `NUL`, `CONIN$`,
/// `CONOUT$`, `CLOCK$`, `PRN`, `AUX`, `COM1..9`, `LPT1..9`) BEFORE any filesystem call.
pub(crate) fn is_unsafe_device_path_lex(raw: &str) -> bool {
    if raw.contains('\0') {
        return true;
    }
    let b = raw.as_bytes();
    let has_ns = |pfx_bs: &[u8; 3], pfx_fs: &[u8; 3]| {
        b.len() >= 3
            && (&b[..3] == pfx_bs || &b[..3] == pfx_fs)
            && (b.len() == 3 || b[3] == b'\\' || b[3] == b'/')
    };
    if has_ns(br"\\.", b"//.") {
        return true;
    }
    if has_ns(br"\\?", b"//?") {
        let is_unc =
            b.len() >= 8 && b[4..7].eq_ignore_ascii_case(b"UNC") && (b[7] == b'\\' || b[7] == b'/');
        let is_drive = b.len() >= 6
            && b[4].is_ascii_alphabetic()
            && b[5] == b':'
            && (b.len() == 6 || b[6] == b'\\' || b[6] == b'/');
        if !is_unc && !is_drive {
            return true;
        }
    }
    let stripped = strip_verbatim_prefix(Path::new(raw))
        .to_string_lossy()
        .into_owned();
    let sb = stripped.as_bytes();
    let rest = if sb.len() >= 2 && sb[0].is_ascii_alphabetic() && sb[1] == b':' {
        &stripped[2..]
    } else {
        &stripped[..]
    };
    rest.split(['\\', '/']).any(|seg| {
        let base = seg
            .split(':')
            .next()
            .unwrap_or("")
            .trim_end_matches([' ', '.']);
        let stem = base.split('.').next().unwrap_or("");
        is_reserved_dos_device(stem)
    })
}

fn is_reserved_dos_device(stem: &str) -> bool {
    let b = stem.as_bytes();
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || (b.len() == 4
        && (b[..3].eq_ignore_ascii_case(b"COM") || b[..3].eq_ignore_ascii_case(b"LPT"))
        && matches!(b[3], b'1'..=b'9'))
}

/// True ONLY for relative forward-slash test node IDs (`tests/test_a.py:TestX.test_y`
/// or `tests/a.rs::test_foo`), never Windows paths, `:$DATA`, or ADS file paths.
pub(crate) fn is_test_node_id_with_colon(raw: &str) -> bool {
    if raw.contains('\\') || raw.starts_with('/') || raw.to_ascii_lowercase().contains(":$data") {
        return false;
    }
    let b = raw.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return false;
    }
    if raw.contains("::") {
        return true;
    }
    let Some((lhs, _)) = raw.split_once(':') else {
        return false;
    };
    let ext = lhs
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "py" | "rs"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "go"
            | "java"
            | "cs"
            | "rb"
            | "php"
            | "kt"
            | "swift"
            | "c"
            | "cc"
            | "cpp"
            | "exs"
    )
}

/// Resolve and validate a `--chisel-tests` or `--chisel-impact-json` file path:
/// rejects Windows device paths, NTFS ADS, symlinks/reparse points, `..` traversal,
/// and paths escaping `confine_root` (when supplied).
pub(crate) fn resolve_confined_selection_file(
    raw: &str,
    confine_root: Option<&Path>,
    label: &str,
) -> Result<PathBuf, String> {
    if is_unsafe_device_path_lex(raw) {
        return Err(format!("{label}: Windows device path refused ({raw})"));
    }
    let p = Path::new(raw);
    if has_ntfs_ads(p) {
        return Err(format!(
            "{label}: NTFS alternate data stream path refused ({raw})"
        ));
    }
    let Some(root) = confine_root else {
        let meta =
            fs::symlink_metadata(p).map_err(|e| format!("cannot read {label} file {raw}: {e}"))?;
        if is_symlink_or_reparse(&meta) || !meta.is_file() {
            return Err(format!(
                "{label}: symlink or non-regular file refused ({raw})"
            ));
        }
        return Ok(p.to_path_buf());
    };
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!(
            "{label}: path traversal '..' outside project_root is refused ({raw})"
        ));
    }
    let base_root = crate::worktree::toplevel(root).unwrap_or_else(|| root.to_path_buf());
    let canon_root = fs::canonicalize(&base_root)
        .map(|c| strip_verbatim_prefix(&c))
        .unwrap_or_else(|_| strip_verbatim_prefix(&base_root));
    let candidate = if p.is_absolute() {
        strip_verbatim_prefix(p)
    } else {
        let pkg_cand = strip_verbatim_prefix(root).join(p);
        if fs::symlink_metadata(&pkg_cand).is_ok() {
            pkg_cand
        } else {
            canon_root.join(p)
        }
    };
    let meta = fs::symlink_metadata(&candidate)
        .map_err(|e| format!("cannot read {label} file {raw}: {e}"))?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(format!(
            "{label}: symlink or non-regular file refused ({raw})"
        ));
    }
    let canon = fs::canonicalize(&candidate)
        .map(|c| strip_verbatim_prefix(&c))
        .map_err(|e| format!("cannot resolve {label} file {raw}: {e}"))?;
    if !path_starts_with_ci(&canon, &canon_root) {
        return Err(format!("{label}: file path escapes project_root ({raw})"));
    }
    Ok(canon)
}
