//! Resume removes leftover probatio worktrees for this run before adding a new one.

use std::path::{Path, PathBuf};
use std::process::Command;

pub fn worktree_name(run_id: &str) -> String {
    format!("probatio-{run_id}-0")
}

pub fn leftover_paths(list_porcelain: &str, run_id: &str) -> Vec<String> {
    let needle = worktree_name(run_id);
    let mut paths = Vec::new();
    for line in list_porcelain.lines() {
        let Some(path) = line.strip_prefix("worktree ") else {
            continue;
        };
        if path.contains(&needle) {
            paths.push(path.to_string());
        }
    }
    paths
}

pub fn remove_leftovers(repo: &Path, run_id: &str) -> Result<Vec<String>, String> {
    let list = git(repo, &["worktree", "list", "--porcelain"])?;
    let paths = leftover_paths(&list, run_id);
    for path in &paths {
        unlink_links(Path::new(path));
        let remove = git(repo, &["worktree", "remove", "--force", path]);
        if remove.is_err() {
            let _ = git(repo, &["worktree", "remove", "--force", path]);
        }
        // This leftover's own entry only: `git worktree prune` would drop other worktrees' too.
        crate::slots::forget_worktree(repo, Path::new(path));
    }
    Ok(paths)
}

pub fn add_worktree(repo: &Path, dest: &Path, run_id: &str) -> Result<(), String> {
    remove_leftovers(repo, run_id)?;
    add_fresh(repo, dest)
}

/// A second worktree for a parallel worker. It does not remove the other slots.
/// The checkout is HEAD, then the working tree is copied over it.
pub fn add_fresh(repo: &Path, dest: &Path) -> Result<(), String> {
    add_at(repo, dest, "HEAD", true)
}

/// Check out `commit`. `overlay` copies the working tree on top, which a named commit does not want.
pub fn add_at(repo: &Path, dest: &Path, commit: &str, overlay: bool) -> Result<(), String> {
    if dest.exists() {
        let _ = std::fs::remove_dir_all(dest);
    }
    git(
        repo,
        &[
            "worktree",
            "add",
            "--detach",
            &dest.display().to_string(),
            commit,
        ],
    )?;
    if overlay {
        overlay_working_tree(repo, dest)?;
    }
    Ok(())
}

pub fn resolve_commit(repo: &Path, commit: &str) -> Result<String, String> {
    let spec = format!("{commit}^{{commit}}");
    let sha = git(repo, &["rev-parse", "--verify", &spec])
        .map_err(|_| "that commit does not resolve".to_string())?;
    let sha = sha.trim().to_string();
    if sha.is_empty() {
        Err("that commit does not resolve".into())
    } else {
        Ok(sha)
    }
}

/// HEAD is the checkout. Generate read the working tree, so the worktree has to match it
/// before a mutant is applied.
fn overlay_working_tree(repo: &Path, dest: &Path) -> Result<(), String> {
    copy_over(repo, dest)?;
    prune_extras(repo, dest, dest)?;
    Ok(())
}

fn copy_over(src: &Path, dest: &Path) -> Result<(), String> {
    for entry in std::fs::read_dir(src).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if crate::runner::skipped_in_copy(&name) {
            continue;
        }
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if file_type.is_symlink() {
            continue;
        }
        let to = dest.join(entry.file_name());
        if file_type.is_dir() {
            std::fs::create_dir_all(&to).map_err(|error| error.to_string())?;
            copy_over(&entry.path(), &to)?;
        } else if file_type.is_file() {
            std::fs::copy(entry.path(), &to).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn prune_extras(src_root: &Path, dest_root: &Path, dir: &Path) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.file_name() == ".git" {
            continue;
        }
        let path = entry.path();
        let relative = path
            .strip_prefix(dest_root)
            .map_err(|error| error.to_string())?;
        let source = src_root.join(relative);
        if !source.exists() {
            if path.is_dir() {
                std::fs::remove_dir_all(&path).map_err(|error| error.to_string())?;
            } else {
                std::fs::remove_file(&path).map_err(|error| error.to_string())?;
            }
            continue;
        }
        if path.is_dir() && source.is_dir() {
            prune_extras(src_root, dest_root, &path)?;
        }
    }
    Ok(())
}

/// Remove each `node_modules` link under `dir` (a symlink, or a junction on Windows) without
/// touching what it points at: the package's own `node_modules`. Called before a worktree or
/// copy is deleted, so no delete can follow the link into the package.
pub fn unlink_links(dir: &Path) {
    fn walk(dir: &Path, depth: usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_symlink() {
                if entry.file_name() == "node_modules" {
                    // A junction or a directory symlink is a directory on Windows, a file elsewhere.
                    if std::fs::remove_file(&path).is_err() {
                        let _ = std::fs::remove_dir(&path);
                    }
                }
            } else if kind.is_dir() && depth > 0 && entry.file_name() != ".git" {
                walk(&path, depth - 1);
            }
        }
    }
    walk(dir, 8);
}

pub fn remove_worktree(repo: &Path, dest: &Path) {
    unlink_links(dest);
    let _ = git(
        repo,
        &["worktree", "remove", "--force", &dest.display().to_string()],
    );
    crate::slots::forget_worktree(repo, dest);
}

/// The top of the git checkout that holds `path`. A package can be a folder inside it, such as a
/// Cargo workspace member, and the mutant tree must hold the whole checkout to build.
pub fn toplevel(path: &Path) -> Option<PathBuf> {
    let text = git(path, &["rev-parse", "--show-toplevel"]).ok()?;
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(PathBuf::from(text))
    }
}

/// The package a call gets when it names none: the top of the git checkout that holds `cwd`.
/// None when `cwd` is not inside a git checkout; the caller then asks for the package.
pub fn default_package(cwd: &Path) -> Option<PathBuf> {
    toplevel(cwd)
}

pub fn is_git_repo(path: &Path) -> bool {
    git(path, &["rev-parse", "--is-inside-work-tree"])
        .ok()
        .as_deref()
        == Some("true\n")
        || git(path, &["rev-parse", "--is-inside-work-tree"])
            .ok()
            .as_deref()
            == Some("true")
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

pub fn run_id_for(out_dir: &Path) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in out_dir.display().to_string().bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:08x}")
}

pub fn worktree_dest(run_id: &str) -> PathBuf {
    std::env::temp_dir().join(worktree_name(run_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn resume_removes_a_leftover_probatio_worktree() {
        let root = crate::testdir::TempDir::new("wt-root");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init"]);
        fs::write(root.join("keep.txt"), "one\n").unwrap();
        git_ok(&root, &["add", "keep.txt"]);
        git_identity(&root, &["commit", "-m", "init"]);
        let run_id = "abc123";
        let dest = std::env::temp_dir().join(worktree_name(run_id));
        let _ = fs::remove_dir_all(&dest);
        git_ok(
            &root,
            &[
                "worktree",
                "add",
                "--detach",
                &dest.display().to_string(),
                "HEAD",
            ],
        );
        assert!(dest.join("keep.txt").exists());
        let removed = remove_leftovers(&root, run_id).unwrap();
        assert!(removed
            .iter()
            .any(|path| path.contains(&worktree_name(run_id))));
        assert!(!dest.exists());
        let listed = git(&root, &["worktree", "list", "--porcelain"]).unwrap();
        assert!(leftover_paths(&listed, run_id).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    fn git_ok(repo: &Path, args: &[&str]) {
        git(repo, args).unwrap_or_else(|error| panic!("{error}"));
    }

    fn git_identity(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .arg("-c")
            .arg("user.email=probatio@example.com")
            .arg("-c")
            .arg("user.name=probatio")
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }
}
