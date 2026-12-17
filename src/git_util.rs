//! Git subprocess helpers with universal `--no-optional-locks` and working-tree provenance.
//!
//! Every production `git` spawn in Probatio goes through `git_cmd` so read-only queries never
//! contend on `.git/index.lock`. Provenance (`git_commit` + `git_tree`) uses a private temporary
//! `GIT_INDEX_FILE` and `GIT_OBJECT_DIRECTORY` (reading the repo's own objects via
//! `GIT_ALTERNATE_OBJECT_DIRECTORIES`) so uncommitted working-tree changes are hashed accurately
//! without modifying `.git/index` or writing unreachable objects into `.git/objects`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_INDEX_SEQ: AtomicU64 = AtomicU64::new(1);

/// Build a `git` command anchored to `dir` with `--no-optional-locks`, `GIT_OPTIONAL_LOCKS=0`,
/// `GIT_TERMINAL_PROMPT=0`, and null stdin.
pub fn git_cmd(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    command
}

/// Run a git command and capture stdout on success, or stderr's trimmed text on failure.
pub fn git_output(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = git_cmd(dir)
        .args(args)
        .output()
        .map_err(|error| format!("git did not start: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

/// Exact commit/tree provenance stamped into `run/run.json` and `receipt.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    pub git_commit: Option<String>,
    pub git_tree: Option<String>,
    pub timestamp: u64,
}

/// Write a compact single-file run receipt to `<out>/receipt.json` so downstream tools can verify
/// which git tree was tested, whether the baseline passed, whether the run completed, and how many
/// mutants or faults were killed.
pub fn write_receipt(
    out: &Path,
    provenance: &Provenance,
    complete: bool,
    baseline_passed: bool,
    killed: usize,
    survived: usize,
    skipped: u64,
) -> Result<(), String> {
    let mut entries = Vec::new();
    if let Some(commit) = &provenance.git_commit {
        entries.push(("git_commit", crate::json::Value::String(commit.clone())));
    }
    if let Some(tree) = &provenance.git_tree {
        entries.push(("git_tree", crate::json::Value::String(tree.clone())));
    }
    entries.push(("complete", crate::json::Value::Bool(complete)));
    entries.push(("baseline_passed", crate::json::Value::Bool(baseline_passed)));
    entries.push(("killed", crate::json::Value::Int(killed as i64)));
    entries.push(("survived", crate::json::Value::Int(survived as i64)));
    entries.push(("skipped", crate::json::Value::Int(skipped as i64)));
    entries.push((
        "timestamp",
        crate::json::Value::Int(provenance.timestamp as i64),
    ));
    let _ = fs::create_dir_all(out);
    fs::write(
        out.join("receipt.json"),
        crate::json::stringify(&crate::json::Value::object(entries)),
    )
    .map_err(|error| error.to_string())
}

/// Current Unix epoch seconds.
pub fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Compute Contract 3 provenance for `repo` (or pinned `commit` if explicitly passed).
///
/// - Outside a git repository: `git_commit` and `git_tree` are `None`; `timestamp` is still set.
/// - With `pinned_commit = Some(sha)`: `git_commit` is `sha` (if valid hex) and `git_tree` is
///   `<sha>^{tree}`.
/// - Otherwise (working tree): `git_commit` is `HEAD` and `git_tree` is computed via a private
///   temporary `GIT_INDEX_FILE` (`git --no-optional-locks add -A` + `write-tree`), matching
///   `HEAD^{tree}` when clean and capturing exact uncommitted edits when dirty.
pub fn compute_provenance(repo: &Path, pinned_commit: Option<&str>) -> Provenance {
    let timestamp = unix_timestamp();
    if let Some(pinned) = pinned_commit {
        let commit = rev_parse_hex(repo, &format!("{pinned}^{{commit}}"))
            .or_else(|| is_hex_oid(pinned).then(|| pinned.to_ascii_lowercase()));
        let tree = rev_parse_hex(repo, &format!("{pinned}^{{tree}}"));
        return Provenance {
            git_commit: commit,
            git_tree: tree,
            timestamp,
        };
    }
    let Some(commit) = rev_parse_hex(repo, "HEAD") else {
        return Provenance {
            git_commit: None,
            git_tree: None,
            timestamp,
        };
    };
    let tree = worktree_tree(repo).or_else(|| rev_parse_hex(repo, "HEAD^{tree}"));
    Provenance {
        git_commit: Some(commit),
        git_tree: tree,
        timestamp,
    }
}

/// Compute the 40-char lowercase hex tree OID of `repo`'s working tree using a private
/// temporary `GIT_INDEX_FILE` and `GIT_OBJECT_DIRECTORY` (with the repository's real objects dir
/// read-only via `GIT_ALTERNATE_OBJECT_DIRECTORIES`), so neither `.git/index` nor `.git/objects`
/// is modified or left with unreachable objects.
pub fn worktree_tree(repo: &Path) -> Option<String> {
    let real_index = git_path(repo, "index");
    let real_objects = git_path(repo, "objects")?;
    let temp = TempGit::fresh()?;
    if let Some(index_path) = real_index {
        if index_path.is_file() {
            fs::copy(&index_path, &temp.index).ok()?;
        }
    }
    let alternates = alternate_object_dirs(&real_objects);
    let add = git_cmd(repo)
        .env("GIT_INDEX_FILE", &temp.index)
        .env("GIT_OBJECT_DIRECTORY", &temp.objects)
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alternates)
        .args(["add", "-A"])
        .output()
        .ok()?;
    if !add.status.success() {
        return None;
    }
    let tree = git_cmd(repo)
        .env("GIT_INDEX_FILE", &temp.index)
        .env("GIT_OBJECT_DIRECTORY", &temp.objects)
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alternates)
        .arg("write-tree")
        .output()
        .ok()?;
    if !tree.status.success() {
        return None;
    }
    let oid = String::from_utf8_lossy(&tree.stdout)
        .trim()
        .to_ascii_lowercase();
    is_hex_oid(&oid).then_some(oid)
}

fn alternate_object_dirs(real_objects: &Path) -> std::ffi::OsString {
    let mut dirs = std::ffi::OsString::from(real_objects);
    if let Some(existing) = std::env::var_os("GIT_ALTERNATE_OBJECT_DIRECTORIES") {
        if !existing.is_empty() {
            dirs.push(if cfg!(windows) { ";" } else { ":" });
            dirs.push(existing);
        }
    }
    dirs
}

fn git_path(repo: &Path, entry: &str) -> Option<PathBuf> {
    let raw = git_output(repo, &["rev-parse", "--git-path", entry]).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(repo.join(path))
    }
}

fn rev_parse_hex(repo: &Path, spec: &str) -> Option<String> {
    let out = git_output(repo, &["rev-parse", "--verify", "--quiet", spec]).ok()?;
    let oid = out.trim().to_ascii_lowercase();
    is_hex_oid(&oid).then_some(oid)
}

pub fn is_hex_oid(text: &str) -> bool {
    text.len() == 40
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

struct TempGit {
    dir: PathBuf,
    index: PathBuf,
    objects: PathBuf,
}

impl TempGit {
    fn fresh() -> Option<TempGit> {
        let seq = TEMP_INDEX_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("probatio-git-{pid}-{seq}"));
        let _ = fs::remove_dir_all(&dir);
        let objects = dir.join("objects");
        fs::create_dir_all(&objects).ok()?;
        let index = dir.join("index");
        Some(TempGit {
            dir,
            index,
            objects,
        })
    }
}

impl Drop for TempGit {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        git_output(dir, args).unwrap_or_else(|error| panic!("git {args:?}: {error}"))
    }

    #[test]
    fn provenance_matches_head_when_clean_and_tracks_dirty_worktree_without_touching_index() {
        let dir = crate::testdir::TempDir::new("provenance");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        git_ok(&dir, &["init", "-q"]);
        git_ok(&dir, &["config", "user.email", "a@b.c"]);
        git_ok(&dir, &["config", "user.name", "a"]);
        git_ok(&dir, &["config", "core.autocrlf", "false"]);
        fs::write(
            dir.join("src/a.rs"),
            "pub fn ok(n: i32) -> bool { n > 0 }\n",
        )
        .unwrap();
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "init"]);

        let head = git_ok(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        let head_tree = git_ok(&dir, &["rev-parse", "HEAD^{tree}"])
            .trim()
            .to_string();
        let clean = compute_provenance(&dir, None);
        assert_eq!(clean.git_commit.as_deref(), Some(head.as_str()));
        assert_eq!(clean.git_tree.as_deref(), Some(head_tree.as_str()));
        assert!(clean.timestamp > 0);

        // Make an uncommitted edit and an untracked file, and verify real .git/index AND
        // .git/objects stay completely untouched (Finding 12) while git_tree changes.
        let index_before = fs::read(dir.join(".git/index")).unwrap();
        let objects_before = list_files_recursive(&dir.join(".git/objects"));
        fs::write(
            dir.join("src/a.rs"),
            "pub fn ok(n: i32) -> bool { n >= 1 }\n",
        )
        .unwrap();
        fs::write(dir.join("src/new_file.rs"), "pub fn extra() -> i32 { 7 }\n").unwrap();
        let dirty = compute_provenance(&dir, None);
        assert_eq!(dirty.git_commit.as_deref(), Some(head.as_str()));
        assert_ne!(dirty.git_tree.as_deref(), Some(head_tree.as_str()));
        assert_eq!(
            fs::read(dir.join(".git/index")).unwrap(),
            index_before,
            "real .git/index must not be modified"
        );
        assert_eq!(
            list_files_recursive(&dir.join(".git/objects")),
            objects_before,
            "real .git/objects must not receive unreachable blobs or trees"
        );
        // Once committed, HEAD^{tree} equals the dirty git_tree captured before commit!
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "edit"]);
        let new_tree = git_ok(&dir, &["rev-parse", "HEAD^{tree}"])
            .trim()
            .to_string();
        assert_eq!(dirty.git_tree.as_deref(), Some(new_tree.as_str()));

        // Linked worktree: shared .git/objects must also stay untouched.
        let wt_dir = crate::testdir::TempDir::new("provenance-wt");
        let _ = fs::remove_dir_all(&wt_dir);
        git_ok(
            &dir,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane",
                wt_dir.to_str().unwrap(),
            ],
        );
        let objects_before_wt = list_files_recursive(&dir.join(".git/objects"));
        fs::write(
            wt_dir.join("src/a.rs"),
            "pub fn ok(n: i32) -> bool { n > 2 }\n",
        )
        .unwrap();
        let wt_dirty = compute_provenance(&wt_dir, None);
        assert_ne!(wt_dirty.git_tree.as_deref(), Some(new_tree.as_str()));
        assert_eq!(
            list_files_recursive(&dir.join(".git/objects")),
            objects_before_wt,
            "linked worktree provenance must not write into shared .git/objects"
        );
        let _ = git_output(
            &dir,
            &["worktree", "remove", "--force", wt_dir.to_str().unwrap()],
        );
        let _ = fs::remove_dir_all(&wt_dir);
        let _ = fs::remove_dir_all(&dir);
    }

    fn list_files_recursive(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let Ok(entries) = fs::read_dir(root) else {
            return out;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(list_files_recursive(&path));
            } else {
                out.push(path);
            }
        }
        out.sort();
        out
    }

    #[test]
    fn provenance_outside_git_omits_commit_and_tree() {
        let dir = crate::testdir::TempDir::new("provenance-nogit");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let prov = compute_provenance(&dir, None);
        assert!(prov.git_commit.is_none());
        assert!(prov.git_tree.is_none());
        assert!(prov.timestamp > 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_production_source_spawns_git_without_git_util() {
        let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in fs::read_dir(&src_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "git_util.rs" {
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            let prod = text.split("#[cfg(test)]").next().unwrap_or(&text);
            assert!(
                !prod.contains("Command::new(\"git\")"),
                "{name} spawns git directly instead of using git_util::git_cmd"
            );
        }
    }
}
