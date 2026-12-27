//! Mutant trees and their build cache.
//!
//! A run takes one slot per worker. A slot is a directory in Probatio's cache, keyed by the git
//! checkout (or the package, with no git): `<cache>/<8 hex>/<n>/`. The names are short on
//! purpose: many Windows tools fail on a path of 260 characters or more, and every path of your
//! checkout sits inside the slot (0.8 used `<16 hex>/<n>/tree` and `target`, 11 characters more).
//!
//! - `t/`: a git worktree of the checkout (or a plain copy), made once per run, used by every
//!   mutant of that worker, and removed when the run ends, is cancelled, or on the next start
//!   after a crash. A mutant edits one file in it; after the suite, every file that changed is
//!   restored (a mutated file from the snapshot the run took when it started, anything else from
//!   your tree) and every file the suite added is removed, so the next mutant starts from the
//!   text the mutant spans were read from, even if you edit your tree meanwhile.
//! - `b/`: `CARGO_TARGET_DIR` for every mutant suite in this slot. It is kept between runs, so a
//!   second run builds only what changed.
//! - `lock`: held open by the run that owns the slot. A slot whose lock can be taken is free.
//! - `dirty.txt`: files a mutant has edited while builds went to `b/`.
//!
//! Cargo decides what to rebuild from file mtimes. The tree keeps your files' mtimes, so an
//! unchanged crate is fresh in `b/` from the last run. A file in `dirty.txt` may have been
//! compiled mutated into `b/`; it is given the current time whenever a tree is made, so cargo
//! rebuilds it from the clean text and a mutated artifact is never reused.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Most slots per checkout: workers of one run plus runs at the same time.
const MAX_SLOTS: usize = 16;
/// A `dirty.txt` longer than this clears `target/` instead, so its list stays short.
const MAX_DIRTY: usize = 500;
/// A checkout's cache not used for this long is removed by the next sweep.
const STALE_CACHE: Duration = Duration::from_secs(14 * 24 * 3600);
/// A 0.7 temp worktree or copy older than this, with no owner, is removed by the next sweep.
const STALE_LEGACY: Duration = Duration::from_secs(3600);
/// Windows: a path of this many characters or more fails in many tools (`MAX_PATH` is 260 with
/// its terminating zero). Since Rust 1.100 a link fails when its argument file reaches it.
pub const WINDOWS_PATH_LIMIT: usize = 260;
/// Room a slot's `b/` needs for Cargo's own folders (`debug/build/<crate>-<hash>/out/...`,
/// `debug/incremental/<crate>-<hash>/s-<...>/...`). Less than this before the limit is named in
/// the reply as a risk.
pub const TARGET_HEADROOM: usize = 120;

/// `PROBATIO_CACHE_DIR`, else the platform's cache folder, else the temp folder.
pub fn cache_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("PROBATIO_CACHE_DIR").filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    if cfg!(test) {
        return std::env::temp_dir().join("probatio-test-cache");
    }
    let env = |key: &str| {
        std::env::var_os(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let base = if cfg!(windows) {
        env("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|home| home.join("Library").join("Caches"))
    } else {
        env("XDG_CACHE_HOME").or_else(|| env("HOME").map(|home| home.join(".cache")))
    };
    match base {
        Some(base) => base.join("probatio"),
        None => std::env::temp_dir().join("probatio-cache"),
    }
}

/// 8 hex digits naming a checkout. The same folder always gets the same key.
pub fn key_for(root: &Path) -> String {
    let path = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut text = path.display().to_string().replace('\\', "/");
    if cfg!(windows) {
        text = text.to_ascii_lowercase();
    }
    let mut hash = 0xcbf29ce484222325u64;
    for byte in text.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:08x}", (hash >> 32) ^ (hash & 0xffff_ffff))
}

/// A path's length in characters, as Windows counts it: without a `\\?\` prefix.
pub fn path_chars(path: &Path) -> usize {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\").unwrap_or(&text).chars().count()
}

/// The refusal for a tree whose longest file path would reach the Windows limit, or `None`.
/// `tree` is the tree's root and `longest` the longest file path inside it, from that root.
pub fn path_limit_refusal(tree: &Path, longest: &str, windows: bool) -> Option<String> {
    let total = path_chars(tree) + 1 + longest.chars().count();
    if !windows || longest.is_empty() || total < WINDOWS_PATH_LIMIT {
        return None;
    }
    Some(format!(
        "The mutant tree would hold a path of {total} characters ({}/{longest}); Windows tools fail at {WINDOWS_PATH_LIMIT}. Nothing was mutated. Set PROBATIO_CACHE_DIR to a shorter folder, such as C:\\pb, in the environment Probatio runs in (for the MCP server, the client's env for it), then make the same call.",
        tree.display()
    ))
}

/// Explicit `unlock()` on drop so a Unix `flock` is released immediately even
/// if another thread is mid-`fork()` (e.g. `process_group(0)`) and briefly
/// holds an inherited fd until `exec()` closes `O_CLOEXEC`.
struct LockGuard(fs::File);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// One worker's tree and target directory. Dropping it removes the tree and frees the slot.
pub struct Slot {
    pub dir: PathBuf,
    pub tree: PathBuf,
    pub target: PathBuf,
    source: PathBuf,
    git: bool,
    manifest: HashMap<String, (u64, SystemTime)>,
    /// Files (from the top of the tree) as they were when the run started. The mutant spans were
    /// read from this text, so a mutated file is restored from it, not from your tree, which
    /// you may have edited since.
    pub snapshot: HashMap<String, Vec<u8>>,
    /// The longest file path in the tree, from its root, once the tree is made.
    pub longest: String,
    /// What `seed` did, when this run's build folder was started from a cargo target folder.
    pub seeded: Option<Seeded>,
    /// Held open for the slot's life: the lock.
    _lock: LockGuard,
}

/// Take `count` free slots for `source` (the git top level, or the package with no git). A slot
/// another live run holds is skipped. Stale slots and leftovers are swept once the locks are held.
pub fn acquire(source: &Path, git: bool, count: usize) -> Result<Vec<Slot>, String> {
    let key_dir = cache_root().join(key_for(source));
    fs::create_dir_all(&key_dir)
        .map_err(|error| format!("{} could not be created: {error}", key_dir.display()))?;
    let _ = fs::write(key_dir.join("source.txt"), source.display().to_string());
    let mut slots = Vec::new();
    for index in 0..MAX_SLOTS {
        if slots.len() >= count {
            break;
        }
        let dir = key_dir.join(index.to_string());
        let _ = fs::create_dir_all(&dir);
        let Some(lock) = take_lock(&dir) else {
            continue;
        };
        let _ = fs::write(dir.join("used"), "");
        slots.push(Slot {
            tree: dir.join("t"),
            target: dir.join("b"),
            dir,
            source: source.to_path_buf(),
            git,
            manifest: HashMap::new(),
            snapshot: HashMap::new(),
            longest: String::new(),
            seeded: None,
            _lock: lock,
        });
    }
    if slots.len() < count.max(1) {
        return Err(format!("all {MAX_SLOTS} mutant slots for this checkout are in use by other runs; wait for one to end, or set PROBATIO_CACHE_DIR"));
    }
    // After the locks are taken, so a sweep never takes this run's slots for stale ones.
    sweep(source);
    Ok(slots)
}

/// An exclusive lock on `<slot>/lock`, held for as long as the returned file is open. The
/// operating system releases it when the process ends, however it ends, so a slot whose lock can
/// be taken is free, and a slot left by a killed run is free again at once.
fn take_lock(dir: &Path) -> Option<LockGuard> {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("lock"))
        .ok()?;
    file.try_lock().ok()?;
    Some(LockGuard(file))
}

impl Slot {
    /// Make the tree: a worktree of HEAD with no checkout, filled from the working tree with each
    /// file's mtime kept, or a plain copy with no git. `extra` are more files or folders (from the
    /// top of the tree) to copy even though git ignores them. Then every dirty file gets the
    /// current time.
    pub fn prepare(&mut self, extra: &[String]) -> Result<(), String> {
        if fs::symlink_metadata(&self.tree).is_ok()
            || self.git && registered(&self.source, &self.tree)
        {
            remove_tree(&self.source, &self.tree, self.git);
        }
        if fs::symlink_metadata(&self.tree).is_ok() {
            // A process the last suite left behind still holds the old tree. Build beside it; the
            // sweep removes it once nothing holds it. Only the first build here is a full one.
            let free = (1..8)
                .map(|n| self.dir.join(format!("t{n}")))
                .find(|other| remove_tree(&self.source, other, self.git));
            match free {
                Some(other) => self.tree = other,
                None => return Err(format!("{} is held by another process; end it, or set PROBATIO_CACHE_DIR to another folder", self.tree.display())),
            }
        }
        let mut files = if self.git {
            git_files(&self.source)?
        } else {
            walk_files(&self.source)
        };
        for rel in extra {
            let path = self.source.join(rel);
            if path.is_dir() {
                files.extend(
                    walk_all(&path)
                        .into_iter()
                        .map(|inner| format!("{}/{inner}", rel.trim_end_matches('/'))),
                );
            } else if path.is_file() {
                files.push(rel.clone());
            }
        }
        files.sort();
        files.dedup();
        self.longest = files
            .iter()
            .max_by_key(|rel| rel.chars().count())
            .cloned()
            .unwrap_or_default();
        if let Some(refusal) = path_limit_refusal(&self.tree, &self.longest, cfg!(windows)) {
            return Err(refusal);
        }
        if self.git {
            match git(
                &self.source,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    "--no-checkout",
                    &self.tree.display().to_string(),
                    "HEAD",
                ],
            ) {
                Ok(_) => {
                    // Fill the index from HEAD without touching files, so git in the tree sees your edits.
                    let _ = git(&self.tree, &["reset", "-q"]);
                }
                Err(error) if is_readonly_git_error(&error) => {
                    // `.git` is read-only / write-locked (e.g. default `legatus wrap` without
                    // `--allow-git-write`): fall back cleanly to plain-directory mode. The
                    // `copy_in` loop below already populates the full working tree.
                    self.git = false;
                    let _ = remove_dir_robust(&self.tree);
                    fs::create_dir_all(&self.tree).map_err(|io_err| io_err.to_string())?;
                }
                Err(error) => return Err(format!("git worktree add failed: {error}")),
            }
        } else {
            fs::create_dir_all(&self.tree).map_err(|error| error.to_string())?;
        }
        let mut wiped = false;
        let dirty = self.dirty();
        if dirty.len() > MAX_DIRTY {
            let _ = remove_dir_robust(&self.target);
            let _ = fs::remove_file(self.dir.join("dirty.txt"));
            wiped = true;
        }
        for rel in &files {
            self.copy_in(rel, true)?;
        }
        // A file edited after the run read its mutants: the tree gets the text they were read
        // from, marked dirty so a build of the other text is not reused.
        let pinned: Vec<String> = self.snapshot.keys().cloned().collect();
        for rel in pinned {
            if fs::read(self.tree.join(&rel)).ok().as_ref() != self.snapshot.get(&rel) {
                self.mark_dirty(&rel);
                self.restore(&rel)?;
            }
        }
        if !wiped {
            let now = SystemTime::now();
            for rel in dirty {
                let path = self.tree.join(&rel);
                if path.is_file() {
                    set_mtime(&path, now);
                    self.record(&rel);
                }
            }
        }
        Ok(())
    }

    /// Start this slot's build folder `b/` as a copy of `from`, a cargo target folder that builds
    /// `checkout` (a lane's own), so the first build here is warm instead of cold. `from` is only
    /// read: each profile folder is copied under a shared lock on its cargo lock files, so a copy
    /// never catches a cargo half way through writing there (a cargo that starts compiling there
    /// meanwhile waits for the copy). The copy keeps each file's time and the tree keeps your
    /// files' times, so cargo rebuilds here what your own next build there would. The same state
    /// of `from` is not copied twice. Call it before `prepare`.
    pub fn seed(&mut self, from: &Path, checkout: &Path) -> Result<Seeded, String> {
        let mut seeded = Seeded {
            from: from.to_path_buf(),
            ..Seeded::default()
        };
        if !from.is_dir() {
            return Err(format!("targetDir {} is not a folder", from.display()));
        }
        let from_full = from.canonicalize().unwrap_or_else(|_| from.to_path_buf());
        let cache = cache_root();
        let cache = cache.canonicalize().unwrap_or(cache);
        if normal(&from_full).starts_with(&format!("{}/", normal(&cache))) {
            return Err(format!(
                "targetDir {} is inside Probatio's own cache; pass the cargo target folder the checkout builds into",
                from.display()
            ));
        }
        let profiles = profile_dirs(from);
        if profiles.is_empty() {
            return Err(format!(
                "targetDir {} holds no cargo build (no profile folder such as debug/ with cargo's fingerprints); pass the cargo target folder the checkout builds into (its CARGO_TARGET_DIR, or <worktree>/target)",
                from.display()
            ));
        }
        match target_fits(from, checkout) {
            Err(why) => return Err(format!("targetDir {} was not used: {why}", from.display())),
            Ok(false) => {
                seeded.skipped = Some("it holds no build of this checkout yet".into());
                return Ok(seeded);
            }
            Ok(true) => {}
        }
        let stamp = format!("{}|{}", normal(&from_full), target_stamp(from));
        let record = self.dir.join("seed.txt");
        if self.target.is_dir() && fs::read_to_string(&record).ok().as_deref() == Some(&*stamp) {
            seeded.kept = true;
            return Ok(seeded);
        }
        let _ = fs::remove_file(&record);
        if !remove_dir_robust(&self.target) {
            return Err(format!(
                "{} could not be cleared for the copy of targetDir",
                self.target.display()
            ));
        }
        let deadline = std::time::Instant::now() + SEED_LOCK_LIMIT;
        let started = std::time::Instant::now();
        for profile in &profiles {
            let source = from.join(profile);
            let waiting = std::time::Instant::now();
            let held = match lock_profile(&source, deadline) {
                Ok(held) => held,
                Err(why) => {
                    let _ = remove_dir_robust(&self.target);
                    seeded.files = 0;
                    seeded.bytes = 0;
                    seeded.waited_ms += millis(waiting.elapsed());
                    seeded.skipped = Some(why);
                    return Ok(seeded);
                }
            };
            seeded.waited_ms += millis(waiting.elapsed());
            let copied = copy_kept(
                &source,
                &self.target.join(profile),
                &mut seeded.files,
                &mut seeded.bytes,
            );
            drop(held);
            if let Err(error) = copied {
                let _ = remove_dir_robust(&self.target);
                return Err(format!("targetDir could not be copied: {error}"));
            }
        }
        for name in [".rustc_info.json", "CACHEDIR.TAG"] {
            let source = from.join(name);
            if source.is_file() && fs::copy(&source, self.target.join(name)).is_ok() {
                if let Ok(when) = fs::metadata(&source).and_then(|meta| meta.modified()) {
                    set_mtime(&self.target.join(name), when);
                }
            }
        }
        seeded.copy_ms = millis(started.elapsed()).saturating_sub(seeded.waited_ms);
        // Every artifact is now the checkout's own clean build: no mutated one is left to avoid.
        let _ = fs::remove_file(self.dir.join("dirty.txt"));
        let _ = fs::write(&record, stamp);
        Ok(seeded)
    }

    /// A fresh checkout of `commit`, with nothing copied over it, for a run pinned to a commit.
    /// Every file gets the current time, so nothing built from another tree is reused.
    pub fn checkout(&mut self, commit: &str) -> Result<(), String> {
        remove_tree(&self.source, &self.tree, self.git);
        self.manifest.clear();
        if self.git {
            match git(
                &self.source,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    &self.tree.display().to_string(),
                    commit,
                ],
            ) {
                Ok(_) => return Ok(()),
                Err(error) if is_readonly_git_error(&error) => {
                    self.git = false;
                }
                Err(error) => return Err(format!("git worktree add failed: {error}")),
            }
        }
        self.checkout_readonly(commit)
    }

    /// Materialize the exact committed tree of `commit` into `self.tree` without writing to `.git`,
    /// using a private temporary `GIT_INDEX_FILE` inside this slot's cache directory.
    fn checkout_readonly(&mut self, commit: &str) -> Result<(), String> {
        if commit.is_empty()
            || commit.starts_with('-')
            || commit
                .chars()
                .any(|ch| ch.is_ascii_control() || ch.is_control() || ch.is_whitespace())
        {
            return Err(format!("invalid commit reference: {commit}"));
        }
        let _ = remove_dir_robust(&self.tree);
        fs::create_dir_all(&self.tree)
            .map_err(|error| format!("{} could not be created: {error}", self.tree.display()))?;
        let temp_index = self.dir.join("checkout.idx");
        let _ = fs::remove_file(&temp_index);
        struct RemoveOnDrop(PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let _cleanup = RemoveOnDrop(temp_index.clone());

        let run_git = |args: &[&str]| -> Result<(), String> {
            let output = crate::git_util::git_cmd(&self.source)
                .env("GIT_INDEX_FILE", &temp_index)
                .args(args)
                .output()
                .map_err(|error| format!("git did not start: {error}"))?;
            if output.status.success() {
                Ok(())
            } else {
                Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
            }
        };

        run_git(&["read-tree", commit])
            .map_err(|error| format!("git read-tree failed: {error}"))?;
        let mut prefix = crate::velum::root::strip_verbatim_prefix(&self.tree)
            .display()
            .to_string()
            .replace('\\', "/");
        if !prefix.ends_with('/') {
            prefix.push('/');
        }
        run_git(&["checkout-index", "-a", "-f", &format!("--prefix={prefix}")])
            .map_err(|error| format!("git checkout-index failed: {error}"))?;
        Ok(())
    }

    /// Note a file a mutant is about to edit, before the edit, so a crash still leaves the record.
    pub fn mark_dirty(&self, rel: &str) {
        let rel = rel.replace('\\', "/");
        let mut dirty = self.dirty();
        if dirty.contains(&rel) {
            return;
        }
        dirty.push(rel);
        let _ = fs::write(
            self.dir.join("dirty.txt"),
            format!("{}\n", dirty.join("\n")),
        );
    }

    fn dirty(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("dirty.txt"))
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// After a mutant: copy back every file whose size or mtime changed (the mutated file, and
    /// anything the suite wrote), with the current time, and remove what the suite added.
    pub fn refresh(&mut self) -> Result<(), String> {
        let changed: Vec<String> = self
            .manifest
            .iter()
            .filter(|(rel, recorded)| stat(&self.tree.join(rel)).as_ref() != Some(recorded))
            .map(|(rel, _)| rel.clone())
            .collect();
        for rel in changed {
            self.mark_dirty(&rel);
            if self.snapshot.contains_key(&rel) {
                self.restore(&rel)?;
            } else {
                self.copy_in(&rel, false)?;
            }
        }
        let tree = self.tree.clone();
        self.remove_extras(&tree, "");
        Ok(())
    }

    fn copy_in(&mut self, rel: &str, keep_mtime: bool) -> Result<(), String> {
        let from = self.source.join(rel);
        let to = self.tree.join(rel);
        let Ok(meta) = fs::symlink_metadata(&from) else {
            // Deleted from your tree since the list was read: it is not in the tree either.
            let _ = fs::remove_file(&to);
            self.manifest.remove(rel);
            return Ok(());
        };
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("{} could not be created: {error}", parent.display()))?;
        }
        if crate::safe_io::is_symlink_or_reparse(&meta) {
            // Never recreate symlinks/reparse points whose target is absolute or escapes the
            // mutant tree (which would allow mutations to follow links into external files or
            // the live working tree).
            if meta.file_type().is_symlink() && fs::symlink_metadata(&to).is_err() {
                if let Ok(target) = fs::read_link(&from) {
                    if !crate::safe_io::symlink_target_escapes(&to, &target, &self.tree) {
                        link_like(&from, &target, &to);
                    }
                }
            }
            return Ok(());
        }
        if !meta.is_file() {
            return Ok(());
        }
        clear_readonly(&to);
        fs::copy(&from, &to)
            .map_err(|error| format!("{rel} could not be copied into the mutant tree: {error}"))?;
        clear_readonly(&to);
        let when = if keep_mtime {
            meta.modified().unwrap_or_else(|_| SystemTime::now())
        } else {
            SystemTime::now()
        };
        set_mtime(&to, when);
        self.record(rel);
        Ok(())
    }

    /// Write a snapshot file into the tree with the current time.
    fn restore(&mut self, rel: &str) -> Result<(), String> {
        let Some(bytes) = self.snapshot.get(rel) else {
            return Ok(());
        };
        let to = self.tree.join(rel);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("{} could not be created: {error}", parent.display()))?;
        }
        if let Ok(meta) = fs::symlink_metadata(&to) {
            if crate::safe_io::is_symlink_or_reparse(&meta) {
                let _ = fs::remove_file(&to);
            }
        }
        clear_readonly(&to);
        fs::write(&to, bytes)
            .map_err(|error| format!("{rel} could not be restored in the mutant tree: {error}"))?;
        set_mtime(&to, SystemTime::now());
        self.record(rel);
        Ok(())
    }

    fn record(&mut self, rel: &str) {
        if let Some(seen) = stat(&self.tree.join(rel)) {
            self.manifest.insert(rel.to_string(), seen);
        }
    }

    fn remove_extras(&mut self, dir: &Path, prefix: &str) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if prefix.is_empty() && name == ".git" {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() || (kind.is_dir() && name == "node_modules") {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if kind.is_dir() {
                self.remove_extras(&entry.path(), &rel);
                if !self
                    .manifest
                    .keys()
                    .any(|known| known.starts_with(&format!("{rel}/")))
                {
                    let _ = remove_dir_robust(&entry.path());
                }
            } else if !self.manifest.contains_key(&rel) {
                clear_readonly(&entry.path());
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        remove_tree(&self.source, &self.tree, self.git);
        let _ = fs::write(self.dir.join("used"), "");
    }
}

/// Tracked files (as they are in the working tree) and untracked files git does not ignore,
/// relative to the top level. Ignored files (build output, caches, local state) are not source
/// and are not copied. An embedded checkout, such as another worktree inside this one, is not
/// part of this checkout and is skipped.
fn git_files(root: &Path) -> Result<Vec<String>, String> {
    let list =
        |args: &[&str]| git(root, args).map_err(|error| format!("git ls-files failed: {error}"));
    let tracked = list(&["ls-files", "-z", "--cached"])?;
    let untracked = list(&["ls-files", "-z", "--others", "--exclude-standard"])?;
    let keep = |rel: &&str| {
        !rel.is_empty()
            && !rel.ends_with('/')
            && !rel
                .split('/')
                .any(|part| part == ".probatio" || part == ".git")
    };
    // An untracked `node_modules`, `target`, or `dist` that git was not told to ignore is still
    // installed packages or build output: `node_modules` is linked in, and the rest is not source.
    let mut files: Vec<String> = tracked
        .split('\0')
        .filter(keep)
        .map(str::to_string)
        .collect();
    files.extend(
        untracked
            .split('\0')
            .filter(keep)
            .filter(|rel| !rel.split('/').any(crate::runner::skipped_in_copy))
            .map(str::to_string),
    );
    files.sort();
    files.dedup();
    Ok(files)
}

/// With no git, every file under the package except the directories a copy always skips.
fn walk_files(root: &Path) -> Vec<String> {
    walk_with(root, true)
}

/// Every file under a folder named in `copy`, with nothing skipped but `.git`.
fn walk_all(root: &Path) -> Vec<String> {
    walk_with(root, false)
}

fn walk_with(root: &Path, skip: bool) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, skip: bool, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" || (skip && crate::runner::skipped_in_copy(&name)) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if kind.is_dir() {
                walk(&entry.path(), &rel, skip, out);
            } else if kind.is_file() {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, "", skip, &mut out);
    out.sort();
    out
}

/// A symlink at `to` with the same target as `from`. Windows needs Developer Mode or admin for a
/// symlink; without it, a link to a file is copied as that file.
fn link_like(from: &Path, target: &Path, to: &Path) {
    #[cfg(unix)]
    {
        let _ = (from, std::os::unix::fs::symlink(target, to));
    }
    #[cfg(windows)]
    {
        let made = if from.is_dir() {
            std::os::windows::fs::symlink_dir(target, to)
        } else {
            std::os::windows::fs::symlink_file(target, to)
        };
        if made.is_err() && from.is_file() {
            let _ = fs::copy(from, to);
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (from, target, to);
    }
}

fn stat(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = fs::symlink_metadata(path).ok()?;
    meta.is_file().then(|| {
        (
            meta.len(),
            meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        )
    })
}

fn set_mtime(path: &Path, when: SystemTime) {
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(when);
    }
}

fn clear_readonly(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        let mut permissions = meta.permissions();
        if permissions.readonly() && !meta.file_type().is_symlink() {
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
        }
    }
}

/// True when git lists `tree` as a worktree of `repo`.
fn registered(repo: &Path, tree: &Path) -> bool {
    let Ok(list) = git(repo, &["worktree", "list", "--porcelain"]) else {
        return false;
    };
    let want = normal(tree);
    list.lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .any(|path| normal(Path::new(path)) == want)
}

fn normal(path: &Path) -> String {
    let text = path.display().to_string();
    let text = text
        .strip_prefix(r"\\?\")
        .unwrap_or(&text)
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

/// Remove a mutant tree: its links first, then `git worktree remove --force`, then a delete that
/// clears read-only files and retries (Windows refuses to delete a read-only file, and a process
/// that just exited can hold a handle for a moment), then this tree's own entry in the checkout's
/// `.git/worktrees`, if git left it. Never `git worktree prune`: that would also drop the entry of
/// any other worktree whose folder is missing for a moment, such as a lane on an unmounted drive.
pub fn remove_tree(repo: &Path, tree: &Path, git_tree: bool) -> bool {
    crate::worktree::unlink_links(tree);
    let admin = if git_tree { admin_dir_of(tree) } else { None };
    if git_tree {
        let _ = git(
            repo,
            &["worktree", "remove", "--force", &tree.display().to_string()],
        );
    }
    let gone = remove_dir_robust(tree);
    if let Some(admin) = admin {
        forget_admin(&admin, tree);
    }
    gone
}

/// The `.git/worktrees/<name>` folder a mutant tree's `.git` file points at.
fn admin_dir_of(tree: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(tree.join(".git")).ok()?;
    let admin = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
    admin.is_dir().then_some(admin)
}

/// Remove a worktree's admin folder, but only when it is under a `worktrees` folder and its
/// `gitdir` file names `tree`: the entry is this tree's and no one else's.
fn forget_admin(admin: &Path, tree: &Path) {
    if !admin.is_dir()
        || admin
            .parent()
            .and_then(Path::file_name)
            .is_none_or(|name| name != "worktrees")
    {
        return;
    }
    let Ok(text) = fs::read_to_string(admin.join("gitdir")) else {
        return;
    };
    let named = PathBuf::from(text.trim());
    let named = named.parent().unwrap_or(&named);
    if normal(&resolved(named)) == normal(&resolved(tree)) {
        let _ = remove_dir_robust(admin);
    }
}

/// A canonical Windows path without its `\\?\` prefix (kept for a UNC path), so it prints as
/// people and git write it.
fn plain_path(path: PathBuf) -> PathBuf {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => path,
    }
}

/// `path` with its nearest existing ancestor resolved, so two spellings of one folder compare
/// equal even after the folder itself is gone: git writes the real path, which can differ from
/// the one a caller holds (macOS `/var` is `/private/var`; Windows `C:\Users\RUNNER~1` is the
/// long name).
pub fn resolved(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = at.canonicalize() {
            let mut full = plain_path(real);
            for part in rest.iter().rev() {
                full.push(part);
            }
            return full;
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                at = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Remove the `.git/worktrees` entry of `tree` (a worktree of `repo` whose folder may be gone),
/// and no other: the targeted form of `git worktree prune`.
pub fn forget_worktree(repo: &Path, tree: &Path) {
    let Ok(text) = git(repo, &["rev-parse", "--git-common-dir"]) else {
        return;
    };
    let common = PathBuf::from(text.trim());
    let common = if common.is_absolute() {
        common
    } else {
        repo.join(common)
    };
    let Ok(entries) = fs::read_dir(common.join("worktrees")) else {
        return;
    };
    for entry in entries.flatten() {
        forget_admin(&entry.path(), tree);
    }
}

/// What seeding a slot's build folder from a cargo target folder did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seeded {
    pub from: PathBuf,
    pub files: u64,
    pub bytes: u64,
    pub copy_ms: u64,
    /// Time spent waiting for that folder's cargo build lock (another cargo was compiling there).
    pub waited_ms: u64,
    /// The build folder already held a copy of this state of the target folder: nothing copied.
    pub kept: bool,
    /// Why nothing was copied, when the folder holds no build of this checkout.
    pub skipped: Option<String>,
}

impl Seeded {
    /// Several slots' seeds as one: counts and times added.
    pub fn add(&mut self, other: &Seeded) {
        if self.from.as_os_str().is_empty() {
            self.from = other.from.clone();
        }
        self.files += other.files;
        self.bytes += other.bytes;
        self.copy_ms += other.copy_ms;
        self.waited_ms += other.waited_ms;
        self.kept = self.kept && other.kept;
        if self.skipped.is_none() {
            self.skipped = other.skipped.clone();
        }
    }

    pub fn value(&self) -> crate::json::Value {
        use crate::json::Value;
        let mut entries = vec![
            ("from", Value::String(self.from.display().to_string())),
            ("copiedFiles", Value::Int(self.files as i64)),
            ("copiedBytes", Value::Int(self.bytes as i64)),
            ("copyMs", Value::Int(self.copy_ms as i64)),
            ("waitedMs", Value::Int(self.waited_ms as i64)),
            ("kept", Value::Bool(self.kept)),
        ];
        if let Some(why) = &self.skipped {
            entries.push(("skipped", Value::String(why.clone())));
        }
        Value::object(entries)
    }

    /// Read back from `value()`, as a `mutate diff` answer gets it from the run under it.
    pub fn from_value(value: &crate::json::Value) -> Seeded {
        use crate::json::Value;
        let int = |key: &str| value.get(key).and_then(Value::as_int).unwrap_or(0).max(0) as u64;
        Seeded {
            from: PathBuf::from(value.get("from").and_then(Value::as_str).unwrap_or("")),
            files: int("copiedFiles"),
            bytes: int("copiedBytes"),
            copy_ms: int("copyMs"),
            waited_ms: int("waitedMs"),
            kept: value.get("kept").and_then(Value::as_bool).unwrap_or(false),
            skipped: value
                .get("skipped")
                .and_then(Value::as_str)
                .map(str::to_string),
        }
    }

    /// One sentence for `next`.
    pub fn sentence(&self) -> String {
        let from = self.from.display();
        let mut text = if let Some(why) = &self.skipped {
            format!("targetDir {from} was not copied: {why}; the mutant build folder built what it lacked.")
        } else if self.kept {
            format!("The mutant build folder already held this build of targetDir {from}; nothing was copied.")
        } else {
            format!(
                "The mutant build folder started as a copy of targetDir {from} ({} files, {} MB, {} s; incremental/ left out); your folder was only read.",
                self.files,
                self.bytes.div_ceil(1_000_000),
                self.copy_ms.div_ceil(1000)
            )
        };
        if self.waited_ms >= 1000 {
            text.push_str(&format!(
                " Waited {} s for its cargo build lock first (another cargo was compiling there; not counted against any clock).",
                self.waited_ms / 1000
            ));
        }
        text
    }
}

/// The longest Probatio waits for a target folder's cargo build lock before it builds cold.
const SEED_LOCK_LIMIT: Duration = Duration::from_secs(3600);

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// The profile folders of a cargo target folder (`debug`, `release`, `<triple>/debug`, ...).
/// Relative to `from`.
fn profile_dirs(from: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(from) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = PathBuf::from(entry.file_name());
        if is_profile(&path) {
            found.push(name);
            continue;
        }
        if let Ok(inner) = fs::read_dir(&path) {
            for sub in inner.flatten() {
                if is_profile(&sub.path()) {
                    found.push(name.join(sub.file_name()));
                }
            }
        }
    }
    found.sort();
    found
}

/// A cargo profile folder: up to cargo 1.99 it holds `.fingerprint/` and `deps/`; from cargo
/// 1.100 each unit has `build/<package>/<hash>/` with `fingerprint/` and `out/` in it.
fn is_profile(dir: &Path) -> bool {
    dir.join(".fingerprint").is_dir() || !unit_dirs(dir).is_empty()
}

/// Cargo 1.100's unit folders in a profile folder: `build/<package>/<hash>` holding `fingerprint/`.
fn unit_dirs(profile: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(packages) = fs::read_dir(profile.join("build")) else {
        return found;
    };
    for package in packages.flatten() {
        let Ok(units) = fs::read_dir(package.path()) else {
            continue;
        };
        for unit in units.flatten() {
            if unit.path().join("fingerprint").is_dir() {
                found.push(unit.path());
            }
        }
    }
    found.sort();
    found
}

/// The folders of a profile that hold rustc's dep-info and the artifacts: `deps/` (cargo up to
/// 1.99) and each unit's `out/` (cargo 1.100).
fn artifact_dirs(profile: &Path) -> Vec<PathBuf> {
    let mut found = vec![profile.join("deps")];
    found.extend(unit_dirs(profile).into_iter().map(|unit| unit.join("out")));
    found.retain(|dir| dir.is_dir());
    found
}

/// The fingerprint folders of a profile: each entry of `.fingerprint/` (up to 1.99), or each
/// unit's `fingerprint/` (1.100).
fn fingerprint_dirs(profile: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(profile.join(".fingerprint"))
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    found.extend(
        unit_dirs(profile)
            .into_iter()
            .map(|unit| unit.join("fingerprint")),
    );
    found.sort();
    found
}

/// The git folder every worktree of a checkout shares: `.git`, or the folder a worktree's `.git`
/// file leads to through `commondir`.
fn common_git_dir(top: &Path) -> Option<PathBuf> {
    let dot = top.join(".git");
    let common = if dot.is_dir() {
        dot
    } else {
        let admin = admin_dir_of(top)?;
        let rel = fs::read_to_string(admin.join("commondir")).ok()?;
        admin.join(rel.trim())
    };
    Some(common.canonicalize().unwrap_or(common))
}

/// The nearest folder at or above `dir` that holds a `.git`.
fn git_top_of(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Each rustc dep-info file in a profile folder's artifact folders (`<crate>-<hash>.d`): its folder,
/// its stem and the
/// source files it names. A source line is `<source>:` with nothing after it; a space in a path is
/// written `\ `. Cargo has rustc write a workspace member's sources relative to the workspace root
/// (`src\lib.rs`), and other crates' sources absolute (`C:\...\src\lib.rs`, `/home/.../lib.rs`).
fn dep_infos(profile: &Path) -> Vec<(PathBuf, String, Vec<String>)> {
    let mut found = Vec::new();
    for dir in artifact_dirs(profile) {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        found.extend(dep_infos_in(&dir, entries));
    }
    found.sort();
    found
}

fn dep_infos_in(dir: &Path, entries: fs::ReadDir) -> Vec<(PathBuf, String, Vec<String>)> {
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "d") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut sources: Vec<String> = text
            .lines()
            .filter_map(|line| line.strip_suffix(':'))
            .filter(|source| !source.is_empty() && !source.ends_with(' '))
            .map(|source| source.replace("\\ ", " "))
            .collect();
        sources.sort();
        sources.dedup();
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        found.push((dir.to_path_buf(), stem, sources));
    }
    found
}

/// Every checkout of the repository `checkout` belongs to (`git worktree list`), itself included,
/// resolved and written as `normal` writes paths.
fn checkouts_of(checkout: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    if let Ok(text) = git(checkout, &["worktree", "list", "--porcelain"]) {
        for line in text.lines() {
            if let Some(path) = line.strip_prefix("worktree ") {
                let path = resolved(Path::new(path.trim()));
                found.push((normal(&path), path));
            }
        }
    }
    let own = resolved(checkout);
    let own_text = normal(&own);
    if !found.iter().any(|(text, _)| *text == own_text) {
        found.push((own_text, own));
    }
    found
}

/// The absolute paths of Rust source files in a crate's metadata, as rustc recorded them: each
/// `.rs` ending, read back over path characters to where an absolute path starts (`/`, or a drive
/// `X:/` on Windows). Backslashes are read as `/`. Duplicates once.
fn source_paths_in(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes).replace('\\', "/");
    let mut found = Vec::new();
    for (end, _) in text.match_indices(".rs") {
        let after = text[end + 3..].chars().next();
        if after.is_some_and(|ch| ch.is_alphanumeric() || ch == '_') {
            continue;
        }
        // Back over path characters: printable, and not the replacement for an invalid byte.
        let run_start = text[..end]
            .char_indices()
            .rev()
            .find(|(_, ch)| ch.is_control() || *ch == '\u{fffd}' || *ch == '"')
            .map(|(at, ch)| at + ch.len_utf8())
            .unwrap_or(0);
        let run = &text[run_start..end + 3];
        let start = if cfg!(windows) {
            let bytes = run.as_bytes();
            (0..bytes.len().saturating_sub(2)).rev().find(|&at| {
                bytes[at].is_ascii_alphabetic() && bytes[at + 1] == b':' && bytes[at + 2] == b'/'
            })
        } else {
            run.find('/')
        };
        if let Some(start) = start {
            found.push(run[start..].to_string());
        }
    }
    found.sort();
    found.dedup();
    found
}

/// The checkouts a crate's metadata names. rustc records the absolute path of each source file,
/// so the `.rmeta` of a workspace member names the checkout it was built from even when its
/// dep-info names its sources relative to it. Each path is resolved first: rustc writes the
/// folder as cargo was started in it (`/var/...` on macOS for `/private/var/...`, a short name on
/// Windows), and the checkouts are held resolved. A path inside a checkout nested in another
/// counts for the inner one only.
fn checkouts_named(bytes: &[u8], checkouts: &[(String, PathBuf)]) -> Vec<usize> {
    let mut named = Vec::new();
    for path in source_paths_in(bytes) {
        let text = normal(&resolved(Path::new(&path)));
        let inner = checkouts
            .iter()
            .enumerate()
            .filter(|(_, (top, _))| text.starts_with(&format!("{top}/")))
            .max_by_key(|(_, (top, _))| top.len())
            .map(|(at, _)| at);
        if let Some(at) = inner {
            if !named.contains(&at) {
                named.push(at);
            }
        }
    }
    named.sort_unstable();
    named
}

/// Whether a cargo target folder may seed a tree of `checkout`. Cargo decides what is fresh from
/// file times, and names a workspace member's artifacts from its path inside the workspace, so a
/// build of another checkout of the same repository has the same names and could be taken as
/// fresh for this one. `Err` names that checkout. `Ok(false)`: no build of this checkout in it.
///
/// A workspace member's dep-info names its sources relative to the workspace, so which checkout
/// built it is read from its `.rmeta`, which holds the absolute paths. Other crates' absolute
/// sources (a path dependency outside the workspace) are placed by the checkout that holds them.
pub fn target_fits(from: &Path, checkout: &Path) -> Result<bool, String> {
    let own_path = resolved(checkout);
    let own_top = normal(&own_path);
    let own_common = common_git_dir(checkout);
    let checkouts = checkouts_of(checkout);
    let foreign = |other: &Path| {
        format!(
            "it holds builds of {}, another checkout of this repository; cargo judges freshness by file times, so those could be taken for this checkout's. Pass the target folder only {} builds into, or leave targetDir out",
            other.display(),
            own_path.display()
        )
    };
    let mut tops: HashMap<String, Option<PathBuf>> = HashMap::new();
    let mut own = false;
    let mut relative_here = false;
    for profile in profile_dirs(from) {
        for (dir, stem, sources) in dep_infos(&from.join(&profile)) {
            let mut member = false;
            for source in &sources {
                let path = PathBuf::from(source);
                if !path.is_absolute() {
                    member = true;
                    relative_here |= own_path.join(&path).is_file();
                    continue;
                }
                let text = normal(&path);
                if text.contains("/.cargo/registry/")
                    || text.contains("/.cargo/git/")
                    || text.contains("/.rustup/")
                {
                    continue;
                }
                let path = resolved(&path);
                let text = normal(&path);
                if text.starts_with(&format!("{own_top}/")) {
                    own = true;
                    continue;
                }
                let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
                let top = tops
                    .entry(normal(&dir))
                    .or_insert_with(|| git_top_of(&dir).map(|top| resolved(&top)))
                    .clone();
                let Some(top) = top.filter(|top| top.is_absolute()) else {
                    continue;
                };
                if normal(&top) == own_top {
                    own = true;
                } else if own_common.is_some() && common_git_dir(&top) == own_common {
                    return Err(foreign(&top));
                }
            }
            if !member {
                continue;
            }
            // `<crate>-<hash>.d` goes with `lib<crate>-<hash>.rmeta` (a library's metadata).
            let Ok(bytes) = fs::read(dir.join(format!("lib{stem}.rmeta"))) else {
                continue;
            };
            for at in checkouts_named(&bytes, &checkouts) {
                let (text, path) = &checkouts[at];
                if *text == own_top {
                    own = true;
                } else {
                    return Err(foreign(path));
                }
            }
        }
    }
    // Only binaries and tests (no library metadata to read): their relative sources are this
    // checkout's files, and nothing names another checkout.
    Ok(own || relative_here)
}

/// A shared lock on each cargo lock file of a profile folder, waiting while a cargo holds one to
/// compile there (cargo 1.9x holds `.cargo-build-lock`; older cargo holds `.cargo-lock`). The
/// files are opened read-only; the locks go when the returned files are dropped.
fn lock_profile(dir: &Path, deadline: std::time::Instant) -> Result<Vec<LockGuard>, String> {
    let mut held = Vec::new();
    for name in [".cargo-build-lock", ".cargo-lock"] {
        let path = dir.join(name);
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        loop {
            match file.try_lock_shared() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(format!(
                            "another cargo held {} for over an hour",
                            path.display()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                // A file system without locks: copy without one.
                Err(fs::TryLockError::Error(_)) => break,
            }
        }
        held.push(LockGuard(file));
    }
    Ok(held)
}

/// Copy a folder, keeping each file's modified time, leaving out `incremental/` (rustc's own
/// cache; a crate without it is compiled whole once) and cargo's lock files.
fn copy_kept(from: &Path, to: &Path, files: &mut u64, bytes: &mut u64) -> Result<(), String> {
    fs::create_dir_all(to)
        .map_err(|error| format!("{} could not be created: {error}", to.display()))?;
    let entries = fs::read_dir(from)
        .map_err(|error| format!("{} could not be read: {error}", from.display()))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if left_out(&name.to_string_lossy()) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let source = entry.path();
        let dest = to.join(&name);
        if kind.is_dir() {
            copy_kept(&source, &dest, files, bytes)?;
        } else if kind.is_file() {
            let copied = fs::copy(&source, &dest)
                .map_err(|error| format!("{} could not be copied: {error}", source.display()))?;
            if let Ok(when) = fs::metadata(&source).and_then(|meta| meta.modified()) {
                set_mtime(&dest, when);
            }
            *files += 1;
            *bytes += copied;
        }
    }
    Ok(())
}

/// What a seed does not copy: rustc's `incremental/` cache and cargo's lock files.
fn left_out(name: &str) -> bool {
    matches!(
        name,
        "incremental" | ".cargo-lock" | ".cargo-build-lock" | ".cargo-artifact-lock"
    )
}

/// The files and bytes one seed from `from` copies (its profile folders, without what
/// `left_out` names), counted without copying: the cost an estimate states per tree.
pub fn target_size(from: &Path) -> (u64, u64) {
    fn walk(dir: &Path, files: &mut u64, bytes: &mut u64) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if left_out(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(&entry.path(), files, bytes);
            } else if kind.is_file() {
                *files += 1;
                *bytes += entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            }
        }
    }
    let (mut files, mut bytes) = (0, 0);
    for profile in profile_dirs(from) {
        walk(&from.join(profile), &mut files, &mut bytes);
    }
    (files, bytes)
}

/// The state of a target folder a seed copied: each profile's fingerprint folders and their
/// newest time. The same stamp later means the copy is still current.
fn target_stamp(from: &Path) -> String {
    let stamp = |path: &Path| {
        fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|when| when.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|since| since.as_nanos())
            .unwrap_or(0)
    };
    let mut parts = Vec::new();
    for profile in profile_dirs(from) {
        let mut count = 0u64;
        let mut newest = 0u128;
        for dir in fingerprint_dirs(&from.join(&profile)) {
            count += 1;
            newest = newest.max(stamp(&dir));
            if let Ok(inner) = fs::read_dir(&dir) {
                for file in inner.flatten() {
                    newest = newest.max(stamp(&file.path()));
                }
            }
        }
        parts.push(format!("{}:{count}:{newest}", normal(&profile)));
    }
    parts.join(";")
}

/// `remove_dir_all`, after clearing read-only bits, up to six times with a growing pause (about
/// 1.5 s in all). What is still held after that is left for the next sweep.
pub fn remove_dir_robust(path: &Path) -> bool {
    if fs::symlink_metadata(path).is_err() {
        return true;
    }
    let mut pause = Duration::from_millis(50);
    for attempt in 0..6 {
        crate::worktree::unlink_links(path);
        clear_readonly_tree(path);
        if fs::remove_dir_all(path).is_ok() || fs::symlink_metadata(path).is_err() {
            return true;
        }
        if attempt < 5 {
            std::thread::sleep(pause);
            pause *= 2;
        }
    }
    fs::symlink_metadata(path).is_err()
}

fn clear_readonly_tree(dir: &Path) {
    clear_readonly(dir);
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            clear_readonly_tree(&entry.path());
        } else {
            clear_readonly(&entry.path());
        }
    }
}

/// Remove what a crashed or cancelled run left: trees of this checkout's slots whose pid is gone,
/// caches of other checkouts unused for two weeks, and 0.7 temp worktrees, copies, and target
/// directories (`probatio-<hex>-<n>`, `probatio-copy-*`, `probatio-cargo-*`). Returns what went.
pub fn sweep(source: &Path) -> Vec<String> {
    let mut removed = Vec::new();
    let root = cache_root();
    let own = key_for(source);
    if let Ok(keys) = fs::read_dir(&root) {
        for key in keys.flatten() {
            let key_dir = key.path();
            let name = key.file_name().to_string_lossy().into_owned();
            // Only checkout keys (8 hex digits, or 16 in the 0.8 layout); `jobs/` and anything else
            // is left alone.
            if !key_dir.is_dir()
                || !(name.len() == 8 || name.len() == 16)
                || !name.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                continue;
            }
            let old_layout = name.len() == 16;
            let mine = key.file_name().to_string_lossy() == own;
            let recorded = fs::read_to_string(key_dir.join("source.txt"))
                .ok()
                .map(PathBuf::from);
            let repo = if mine {
                Some(source.to_path_buf())
            } else {
                recorded.clone()
            };
            let mut live = false;
            // A checkout's folder that has no slot stamp yet is as new as the folder itself.
            let mut newest = fs::metadata(&key_dir)
                .and_then(|meta| meta.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let Ok(slots) = fs::read_dir(&key_dir) else {
                continue;
            };
            for slot in slots.flatten() {
                let dir = slot.path();
                if !dir.is_dir() {
                    continue;
                }
                // Held while this slot is cleaned, so no run starts in it meanwhile.
                let Some(_held) = take_lock(&dir) else {
                    live = true;
                    continue;
                };
                if let Ok(used) = fs::metadata(dir.join("used")).and_then(|meta| meta.modified()) {
                    newest = newest.max(used);
                }
                let trees = fs::read_dir(&dir)
                    .map(|entries| {
                        entries
                            .flatten()
                            .filter(|entry| is_tree_name(&entry.file_name().to_string_lossy()))
                            .map(|entry| entry.path())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                for tree in trees {
                    let git_tree = tree.join(".git").exists();
                    let gone = match &repo {
                        Some(repo) if repo.is_dir() => remove_tree(repo, &tree, git_tree),
                        _ => remove_dir_robust(&tree),
                    };
                    if gone {
                        removed.push(tree.display().to_string());
                    }
                }
            }
            let source_gone = recorded.as_ref().is_some_and(|path| !path.exists());
            let old = SystemTime::now().duration_since(newest).unwrap_or_default() > STALE_CACHE;
            // A 0.8 folder (its build cache too) goes as soon as no run holds it: 0.9 builds in
            // the new layout and would never use it again.
            if !mine && !live && (source_gone || old || old_layout) && remove_dir_robust(&key_dir) {
                removed.push(key_dir.display().to_string());
            }
        }
    }
    removed.extend(sweep_legacy(&std::env::temp_dir()));
    removed
}

/// A slot's tree: `t`, `t1` to `t7`, or 0.8's `tree` and `tree-<n>`.
fn is_tree_name(name: &str) -> bool {
    name.starts_with("tree")
        || name
            .strip_prefix('t')
            .is_some_and(|rest| rest.bytes().all(|byte| byte.is_ascii_digit()))
}

/// 0.7 left `probatio-<16 hex>-<n>` worktrees, `probatio-copy-<16 hex>-m<12 hex>` copies, and
/// `probatio-cargo-<16 hex>-<n>` target directories in the temp folder when it was killed.
fn sweep_legacy(temp: &Path) -> Vec<String> {
    let mut removed = Vec::new();
    let Ok(entries) = fs::read_dir(temp) else {
        return removed;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(kind) = legacy_kind(&name) else {
            continue;
        };
        let path = entry.path();
        let age = fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|when| SystemTime::now().duration_since(when).ok());
        if age.is_none_or(|age| age < STALE_LEGACY) {
            continue;
        }
        let admin = if kind == Legacy::Worktree {
            admin_dir_of(&path)
        } else {
            None
        };
        if remove_dir_robust(&path) {
            // Only this leftover's own entry: never `git worktree prune`, which drops others too.
            if let Some(admin) = admin {
                forget_admin(&admin, &path);
            }
            removed.push(path.display().to_string());
        }
    }
    removed
}

#[derive(PartialEq, Eq, Debug)]
enum Legacy {
    Worktree,
    Copy,
    Target,
}

fn legacy_kind(name: &str) -> Option<Legacy> {
    let hex = |text: &str, len: usize| {
        text.len() == len && text.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let rest = name.strip_prefix("probatio-")?;
    if let Some(rest) = rest.strip_prefix("cargo-") {
        let (id, slot) = rest.rsplit_once('-')?;
        return (hex(id, 16) && digits(slot)).then_some(Legacy::Target);
    }
    if let Some(rest) = rest.strip_prefix("copy-") {
        let (id, mutant) = rest.split_once('-')?;
        return (hex(id, 16) && mutant.starts_with('m') && hex(&mutant[1..], 12))
            .then_some(Legacy::Copy);
    }
    let (id, slot) = rest.rsplit_once('-')?;
    (hex(id, 16) && digits(slot)).then_some(Legacy::Worktree)
}

/// True when `git worktree add` failed because `.git` (or `.git/worktrees`) is read-only /
/// write-protected (e.g. `chmod 0555 .git`, a read-only mount, or default `legatus wrap`
/// without `--allow-git-write`).
fn is_readonly_git_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    if lower.starts_with("git did not start:") {
        return false;
    }
    if lower.contains("operation not permitted")
        || lower.contains("permission denied")
        || lower.contains("read-only file system")
        || lower.contains("access is denied")
    {
        return true;
    }
    let under_git_worktrees = lower.contains(".git/worktrees")
        || lower.contains(r".git\worktrees")
        || lower.contains("/worktrees/")
        || lower.contains(r"\worktrees\");
    under_git_worktrees
        && (lower.contains("could not create leading directories of")
            || lower.contains("could not create directory of")
            || lower.contains("could not lock")
            || lower.contains("unable to create"))
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    crate::git_util::git_output(dir, args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn legacy_names_are_known_and_others_are_not() {
        assert_eq!(
            legacy_kind("probatio-aeb1b487cedf6ca1-0"),
            Some(Legacy::Worktree)
        );
        assert_eq!(
            legacy_kind("probatio-cargo-9b4927f54689f310-0"),
            Some(Legacy::Target)
        );
        assert_eq!(
            legacy_kind("probatio-copy-9b4927f54689f310-m0123456789ab"),
            Some(Legacy::Copy)
        );
        // A test's own folder is never taken for a run's leftover, whatever its age.
        for name in [
            "probatio-test-cli-tokens-10104-3",
            "probatio-test-timeout-2976-43",
            "probatio-cli-tokens-10104",
            "probatio-diff-19824",
            "probatio-grec-42768-0",
            "probatio-bench-js",
            "probatio-cache",
        ] {
            assert_eq!(legacy_kind(name), None, "{name}");
        }
    }

    /// A large Rust workspace: a Rust 1.100 link failed when an argument file's path reached 260 characters,
    /// with a message about a plugin. The default layout is short, and a tree whose longest path
    /// would reach the limit is refused on Windows, naming the variable that moves it.
    #[test]
    fn a_tree_path_past_the_windows_limit_is_refused_with_the_fix() {
        let key = key_for(Path::new("/some/checkout"));
        assert_eq!(key.len(), 8);
        assert!(key.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let tree = PathBuf::from("C:\\Users\\someone\\AppData\\Local\\probatio")
            .join(&key)
            .join("0")
            .join("t");
        assert_eq!(path_chars(&tree), 52);
        assert_eq!(path_chars(Path::new(r"\\?\C:\a")), 4);
        let near = "a/".repeat(102) + "b.rs";
        assert_eq!(52 + 1 + near.len(), 261);
        let refusal =
            path_limit_refusal(&tree, &near, true).expect("261 characters is past the limit");
        assert!(
            refusal.contains("261 characters") && refusal.contains("PROBATIO_CACHE_DIR"),
            "{refusal}"
        );
        assert!(
            path_limit_refusal(&tree, &near[1..], true).is_some(),
            "260 characters is the limit"
        );
        assert!(
            path_limit_refusal(&tree, &near[2..], true).is_none(),
            "259 characters fit"
        );
        assert!(
            path_limit_refusal(&tree, &near, false).is_none(),
            "the limit is Windows only"
        );
        assert!(
            is_tree_name("t")
                && is_tree_name("t3")
                && is_tree_name("tree-2")
                && !is_tree_name("b")
                && !is_tree_name("target")
        );
    }

    /// A slot's lock is held while its file is open and free once it is closed, which is what
    /// happens when a run ends or is killed.
    #[test]
    fn a_held_slot_is_skipped_and_a_released_one_is_taken() {
        let dir = crate::testdir::TempDir::new("lock-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let held = take_lock(&dir).expect("a free slot");
        assert!(take_lock(&dir).is_none(), "a held slot was taken twice");
        drop(held);
        assert!(take_lock(&dir).is_some(), "a released slot was not free");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_read_only_tree_is_removed() {
        let dir = crate::testdir::TempDir::new("ro-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/b")).unwrap();
        let file = dir.join("a/b/locked.txt");
        fs::write(&file, "x").unwrap();
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions).unwrap();
        assert!(remove_dir_robust(&dir));
        assert!(!dir.exists());
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn mtime(path: &Path) -> SystemTime {
        fs::metadata(path).unwrap().modified().unwrap()
    }

    /// The tree keeps your files' mtimes, so cargo finds unchanged crates fresh in the kept target
    /// directory; a file a mutant edited is restored with the current time, and stays newer in
    /// every later tree, so a mutated build is never reused. Ignored files are not copied, what a
    /// suite adds is removed, and the tree goes with the slot.
    #[test]
    fn a_tree_keeps_mtimes_restores_mutated_files_and_goes_with_its_slot() {
        let repo = crate::testdir::TempDir::new("slot-repo");
        let _ = fs::remove_dir_all(&repo);
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(repo.join("big")).unwrap();
        git_ok(&repo, &["init", "-q"]);
        git_ok(&repo, &["config", "core.autocrlf", "false"]);
        fs::write(repo.join(".gitignore"), "big/\n").unwrap();
        fs::write(repo.join("src/a.rs"), "one\n").unwrap();
        fs::write(repo.join("keep.txt"), "keep\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("src/a.rs", repo.join("link.rs")).unwrap();
        git_ok(&repo, &["add", "."]);
        git_ok(
            &repo,
            &[
                "-c",
                "user.email=a@b.c",
                "-c",
                "user.name=a",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        fs::write(repo.join("big/cache.bin"), "ignored\n").unwrap();
        fs::write(repo.join("new.rs"), "untracked\n").unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        set_mtime(&repo.join("src/a.rs"), old);
        set_mtime(&repo.join("keep.txt"), old);

        let mut slots = acquire(&repo, true, 1).unwrap();
        let slot = &mut slots[0];
        slot.prepare(&[]).unwrap();
        let tree = slot.tree.clone();
        assert_eq!(fs::read_to_string(tree.join("src/a.rs")).unwrap(), "one\n");
        assert_eq!(mtime(&tree.join("src/a.rs")), old);
        assert!(tree.join("new.rs").is_file() && tree.join(".git").exists());
        assert!(!tree.join("big").exists(), "an ignored folder was copied");
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(tree.join("link.rs")).unwrap(),
            Path::new("src/a.rs"),
            "a tracked symlink is a link in the tree"
        );

        slot.mark_dirty("src/a.rs");
        fs::write(tree.join("src/a.rs"), "MUTATED\n").unwrap();
        fs::write(tree.join("added-by-suite.txt"), "x").unwrap();
        slot.refresh().unwrap();
        assert_eq!(fs::read_to_string(tree.join("src/a.rs")).unwrap(), "one\n");
        assert!(mtime(&tree.join("src/a.rs")) > old);
        assert!(!tree.join("added-by-suite.txt").exists());
        drop(slots);
        assert!(!tree.exists(), "the tree outlived its slot");
        assert!(!registered(&repo, &tree));

        let mut again = acquire(&repo, true, 1).unwrap();
        again[0].prepare(&["big".to_string()]).unwrap();
        assert!(
            again[0].tree.join("big/cache.bin").is_file(),
            "a folder named in copy was not copied"
        );
        let tree = again[0].tree.clone();
        assert!(
            mtime(&tree.join("src/a.rs")) > old,
            "a file a mutant edited kept its old mtime"
        );
        assert_eq!(mtime(&tree.join("keep.txt")), old);
        drop(again);
        let _ = fs::remove_dir_all(&repo);
    }

    /// A git checkout with one committed `src/lib.rs`.
    fn committed_repo(name: &str) -> crate::testdir::TempDir {
        let repo = crate::testdir::TempDir::new(name);
        let _ = fs::remove_dir_all(&repo);
        fs::create_dir_all(repo.join("src")).unwrap();
        git_ok(&repo, &["init", "-q"]);
        git_ok(&repo, &["config", "core.autocrlf", "false"]);
        fs::write(repo.join("src/lib.rs"), "pub fn one() -> u8 { 1 }\n").unwrap();
        git_ok(&repo, &["add", "."]);
        git_ok(
            &repo,
            &[
                "-c",
                "user.email=a@b.c",
                "-c",
                "user.name=a",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        repo
    }

    /// A cargo target folder as cargo leaves it: a `debug` profile whose dep-info names `source`,
    /// a fingerprint, an artifact, rustc's `incremental/` cache and cargo's lock files, every file
    /// with an old time.
    fn fake_target(target: &Path, source: &Path) -> SystemTime {
        let debug = target.join("debug");
        fs::create_dir_all(debug.join(".fingerprint/one-1")).unwrap();
        fs::create_dir_all(debug.join("deps")).unwrap();
        fs::create_dir_all(debug.join("incremental/one-2")).unwrap();
        let named = source.display().to_string().replace(' ', "\\ ");
        fs::write(
            debug.join("deps/one-1.d"),
            format!(
                "{0}/target/debug/deps/libone-1.rlib: {named}\n\n{named}:\n",
                target.display()
            ),
        )
        .unwrap();
        fs::write(debug.join("deps/libone-1.rlib"), vec![7u8; 4096]).unwrap();
        fs::write(debug.join(".fingerprint/one-1/lib-one"), "abc").unwrap();
        fs::write(debug.join("incremental/one-2/query.bin"), "cache").unwrap();
        fs::write(debug.join(".cargo-lock"), "").unwrap();
        fs::write(debug.join(".cargo-build-lock"), "").unwrap();
        fs::write(target.join(".rustc_info.json"), "{}").unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        for file in [
            "debug/deps/one-1.d",
            "debug/deps/libone-1.rlib",
            "debug/.fingerprint/one-1/lib-one",
            "debug/incremental/one-2/query.bin",
            ".rustc_info.json",
        ] {
            set_mtime(&target.join(file), old);
        }
        old
    }

    /// Every file under `dir` with its size and time: what "never written" is checked against.
    fn listing(dir: &Path) -> Vec<(String, u64, SystemTime)> {
        let mut found = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(at) = stack.pop() {
            for entry in fs::read_dir(&at).unwrap().flatten() {
                let meta = entry.metadata().unwrap();
                if meta.is_dir() {
                    stack.push(entry.path());
                } else {
                    found.push((
                        entry.path().display().to_string(),
                        meta.len(),
                        meta.modified().unwrap(),
                    ));
                }
            }
        }
        found.sort();
        found
    }

    /// Field report 2026-12-11: a lane reviewer's first mutant build was cold. A slot's build
    /// folder starts as a copy of the lane's target folder: artifacts with their times kept (so
    /// cargo finds them fresh), without `incremental/` and the lock files; the lane's folder is
    /// only read; a second call with the folder unchanged copies nothing.
    #[test]
    fn a_seed_copies_the_lanes_build_with_its_times_and_never_writes_it() {
        let repo = committed_repo("seed-repo");
        let target = crate::testdir::TempDir::new("seed-target");
        let old = fake_target(&target, &repo.join("src/lib.rs"));
        let before = listing(&target);
        let mut slots = acquire(&repo, true, 1).unwrap();
        let slot = &mut slots[0];
        let seeded = slot.seed(&target, &repo).unwrap();
        assert_eq!(seeded.skipped, None);
        assert!(!seeded.kept);
        // deps/one-1.d, deps/libone-1.rlib, the fingerprint; .rustc_info.json is not counted.
        assert_eq!(seeded.files, 3, "{seeded:?}");
        assert_eq!(target_size(&target), (seeded.files, seeded.bytes));
        assert!(seeded.bytes >= 4096, "{seeded:?}");
        let built = slot.target.join("debug");
        assert_eq!(mtime(&built.join("deps/libone-1.rlib")), old);
        assert_eq!(mtime(&built.join(".fingerprint/one-1/lib-one")), old);
        assert!(slot.target.join(".rustc_info.json").is_file());
        assert!(
            !built.join("incremental").exists(),
            "incremental/ was copied"
        );
        assert!(!built.join(".cargo-lock").exists() && !built.join(".cargo-build-lock").exists());
        assert!(
            seeded.sentence().contains("only read"),
            "{}",
            seeded.sentence()
        );
        let again = slot.seed(&target, &repo).unwrap();
        assert!(again.kept && again.files == 0, "{again:?}");
        assert_eq!(
            listing(&target),
            before,
            "the lane's target folder was written"
        );
        drop(slots);
        let _ = fs::remove_dir_all(&repo);
    }

    /// Cargo judges freshness by file times and names a member's artifacts by its path inside the
    /// workspace, so a build of another checkout of the same repository would be taken for this
    /// one's: refused, naming that checkout, and nothing is copied.
    #[test]
    fn a_seed_refuses_a_target_built_from_another_checkout_of_the_repository() {
        let repo = committed_repo("seed-own");
        let other = crate::testdir::TempDir::new("seed-other");
        git_ok(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "other",
                &other.display().to_string(),
            ],
        );
        let target = crate::testdir::TempDir::new("seed-foreign");
        fake_target(&target, &other.join("src/lib.rs"));
        let before = listing(&target);
        let mut slots = acquire(&repo, true, 1).unwrap();
        let refusal = slots[0].seed(&target, &repo).unwrap_err();
        assert!(
            refusal.contains("another checkout of this repository"),
            "{refusal}"
        );
        assert!(!slots[0].target.join("debug").exists());
        assert_eq!(listing(&target), before);
        // A folder with no build of this checkout yet is skipped, not refused.
        let empty = crate::testdir::TempDir::new("seed-unrelated");
        fake_target(&empty, Path::new("/elsewhere/not/a/checkout/lib.rs"));
        let skipped = slots[0].seed(&empty, &repo).unwrap();
        assert!(
            skipped.skipped.is_some() && skipped.files == 0,
            "{skipped:?}"
        );
        drop(slots);
        let _ = fs::remove_dir_all(&other);
        let _ = fs::remove_dir_all(&repo);
    }

    /// A cargo compiling in the lane's target folder holds its build lock: the copy waits for it
    /// (so it never takes a half-written build), reports the wait, and keeps it out of the copy's
    /// own time.
    #[test]
    fn a_seed_waits_while_a_cargo_holds_the_build_lock() {
        let repo = committed_repo("seed-wait");
        let target = crate::testdir::TempDir::new("seed-locked");
        fake_target(&target, &repo.join("src/lib.rs"));
        let mut slots = acquire(&repo, true, 1).unwrap();
        let lock_path = target.join("debug/.cargo-build-lock");
        let held = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        held.lock().unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            drop(held);
        });
        let seeded = slots[0].seed(&target, &repo).unwrap();
        releaser.join().unwrap();
        assert_eq!(seeded.skipped, None);
        assert_eq!(seeded.files, 3);
        // The lock is held about 1.5 s from here; a loaded machine starts the seed late.
        assert!(seeded.waited_ms >= 500, "{seeded:?}");
        assert!(seeded.copy_ms < seeded.waited_ms, "{seeded:?}");
        let waited = Seeded {
            waited_ms: 1500,
            ..seeded.clone()
        };
        assert!(waited.sentence().contains("not counted against any clock"));
        drop(slots);
        let _ = fs::remove_dir_all(&repo);
    }

    /// `git worktree prune` dropped the entry of every worktree whose folder was missing, such as
    /// a lane on a drive that is not mounted. Removing a mutant tree forgets its own entry only.
    #[test]
    fn forgetting_a_worktree_leaves_the_other_entries() {
        let repo = committed_repo("forget-repo");
        let one = crate::testdir::TempDir::new("forget-one");
        let two = crate::testdir::TempDir::new("forget-two");
        for (tree, branch) in [(&one, "one"), (&two, "two")] {
            git_ok(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    branch,
                    &tree.display().to_string(),
                ],
            );
        }
        // Both folders gone: git would call both entries stale.
        assert!(remove_dir_robust(&one) && remove_dir_robust(&two));
        let entries = || -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(repo.join(".git/worktrees"))
                .map(|dir| {
                    dir.flatten()
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            names.sort();
            names
        };
        assert_eq!(entries().len(), 2);
        // Another spelling of the same folder, as a caller may hold it (git wrote the real path).
        let spelled = repo
            .join("..")
            .join(one.file_name().expect("a folder name"));
        forget_worktree(&repo, &spelled);
        let left = entries();
        assert_eq!(left.len(), 1, "{left:?}");
        let gitdir =
            fs::read_to_string(repo.join(".git/worktrees").join(&left[0]).join("gitdir")).unwrap();
        assert!(
            normal(&resolved(Path::new(gitdir.trim()))).starts_with(&normal(&resolved(&two))),
            "the other worktree's entry was dropped: {gitdir}"
        );
        let _ = fs::remove_dir_all(&repo);
    }

    /// Real dep-info, as cargo 1.99 has rustc write it: the outputs absolute (a drive letter's
    /// colon included), a workspace member's sources relative with backslashes on Windows, other
    /// sources absolute, a space written `\ `. Only `<source>:` lines are sources.
    #[test]
    fn dep_info_sources_are_read_in_every_form() {
        let dir = crate::testdir::TempDir::new("dep-info");
        fs::create_dir_all(dir.join("debug/deps")).unwrap();
        fs::write(
            dir.join("debug/deps/lanep-07.d"),
            "C:\\w\\lane\\target\\debug\\deps\\lanep-07.d: src\\lib.rs src\\a\\ b.rs\n\nC:\\w\\lane\\target\\debug\\deps\\liblanep-07.rlib: src\\lib.rs\n\nsrc\\lib.rs:\nsrc\\a\\ b.rs:\n",
        )
        .unwrap();
        fs::write(
            dir.join("debug/deps/dep-1.d"),
            "/w/t/debug/deps/libdep-1.rlib: /home/u/dep/src/lib.rs\n\n/home/u/dep/src/lib.rs:\nC:\\w\\x.rs:\n",
        )
        .unwrap();
        let infos: Vec<(String, Vec<String>)> = dep_infos(&dir.join("debug"))
            .into_iter()
            .map(|(_, stem, sources)| (stem, sources))
            .collect();
        assert_eq!(
            infos,
            vec![
                (
                    "dep-1".to_string(),
                    vec![
                        "/home/u/dep/src/lib.rs".to_string(),
                        "C:\\w\\x.rs".to_string()
                    ]
                ),
                (
                    "lanep-07".to_string(),
                    vec!["src\\a b.rs".to_string(), "src\\lib.rs".to_string()]
                ),
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A crate's metadata names the checkout it was built in; a path inside a worktree nested in
    /// another checkout counts for the inner one only, and a longer sibling name is not a match.
    #[test]
    fn metadata_names_the_checkout_it_was_built_in() {
        let root = crate::testdir::TempDir::new("named");
        for dir in ["main/.lanes/a/src", "lane/src", "lane2/src"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let checkouts: Vec<(String, PathBuf)> = ["main", "main/.lanes/a", "lane"]
            .iter()
            .map(|dir| {
                let path = resolved(&root.join(dir));
                (normal(&path), path)
            })
            .collect();
        let named = |parts: &[&str]| {
            let mut bytes = b"rust\x00\x01".to_vec();
            for part in parts {
                bytes.extend_from_slice(part.as_bytes());
                bytes.push(0xc1);
            }
            checkouts_named(&bytes, &checkouts)
        };
        let at = |rel: &str| root.join(rel).display().to_string();
        // The nested worktree is named, not the checkout around it.
        assert_eq!(named(&[&at("main/.lanes/a/src/lib.rs")]), vec![1]);
        assert_eq!(named(&[&at("main/src/lib.rs")]), vec![0]);
        // A sibling whose name starts the same is not a checkout.
        assert_eq!(named(&[&at("lane2/src/lib.rs")]), Vec::<usize>::new());
        // Another spelling of the lane (as cargo may have been started in it) is the lane.
        assert_eq!(named(&[&at("lane2/../lane/src/lib.rs")]), vec![2]);
        assert_eq!(
            source_paths_in(b"x\x01/a b/src/lib.rs\xc1C:\\w\\x.rs\x00rsync.rsx"),
            if cfg!(windows) {
                vec!["C:/w/x.rs".to_string()]
            } else {
                vec!["/a b/src/lib.rs".to_string(), "/w/x.rs".to_string()]
            }
        );
    }

    /// Cargo 1.100's layout (`build/<package>/<hash>/fingerprint` and `out/`), with a workspace
    /// member's sources relative in its dep-info, as cargo writes them: which checkout built it is
    /// read from the `.rmeta`. The lane's own build is copied; one the main checkout built is
    /// refused, naming the main checkout.
    #[test]
    fn a_new_layout_target_with_relative_sources_is_placed_by_its_metadata() {
        let repo = committed_repo("layout-main");
        let lane = crate::testdir::TempDir::new("layout-lane");
        git_ok(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane",
                &lane.display().to_string(),
            ],
        );
        let build = |target: &Path, built_in: &Path| {
            let unit = target.join("debug/build/one/0a1b");
            fs::create_dir_all(unit.join("fingerprint")).unwrap();
            fs::create_dir_all(unit.join("out")).unwrap();
            fs::write(unit.join("fingerprint/lib-one"), "fp").unwrap();
            fs::write(
                unit.join("out/one-0a1b.d"),
                format!(
                    "{0}/debug/build/one/0a1b/out/libone-0a1b.rlib: src/lib.rs\n\nsrc/lib.rs:\n",
                    target.display()
                ),
            )
            .unwrap();
            let mut rmeta = b"rust\x00\x01".to_vec();
            rmeta.extend_from_slice(
                built_in
                    .join("src")
                    .join("lib.rs")
                    .display()
                    .to_string()
                    .as_bytes(),
            );
            rmeta.push(0xc1);
            fs::write(unit.join("out/libone-0a1b.rmeta"), rmeta).unwrap();
            fs::write(unit.join("out/libone-0a1b.rlib"), "rlib").unwrap();
            fs::write(target.join("debug/.cargo-lock"), "").unwrap();
        };
        let own = crate::testdir::TempDir::new("layout-own");
        build(&own, &lane);
        let mut slots = acquire(&lane, true, 1).unwrap();
        let seeded = slots[0].seed(&own, &lane).unwrap();
        assert_eq!(seeded.skipped, None, "{seeded:?}");
        // The fingerprint, the dep-info, the metadata, the library; not the lock file.
        assert_eq!(seeded.files, 4, "{seeded:?}");
        assert!(slots[0]
            .target
            .join("debug/build/one/0a1b/out/libone-0a1b.rlib")
            .is_file());
        let foreign = crate::testdir::TempDir::new("layout-foreign");
        build(&foreign, &repo);
        let refusal = slots[0].seed(&foreign, &lane).unwrap_err();
        assert!(
            refusal.contains("another checkout of this repository"),
            "{refusal}"
        );
        let named = refusal
            .split("holds builds of ")
            .nth(1)
            .and_then(|rest| rest.split(", another").next())
            .unwrap_or("");
        assert_eq!(
            normal(&resolved(Path::new(named))),
            normal(&resolved(&repo)),
            "{refusal}"
        );
        drop(slots);
        let _ = fs::remove_dir_all(&lane);
        let _ = fs::remove_dir_all(&repo);
    }

    #[cfg(unix)]
    #[test]
    fn a_target_built_through_a_symlinked_checkout_path_fits() {
        let base = crate::testdir::TempDir::new("symlink-target-fits");
        let _ = fs::remove_dir_all(&base);
        let real_checkout = base.join("real");
        let link_checkout = base.join("link");
        let target = base.join("target");
        fs::create_dir_all(real_checkout.join("src")).unwrap();
        fs::write(real_checkout.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        std::os::unix::fs::symlink(&real_checkout, &link_checkout).unwrap();
        let deps = target.join("debug/deps");
        fs::create_dir_all(target.join("debug/.fingerprint")).unwrap();
        fs::create_dir_all(&deps).unwrap();
        let sym_source = link_checkout.join("src/lib.rs");
        fs::write(
            deps.join("one-1234.d"),
            format!(
                "{}/libone.rlib: {}\n\n{}:\n",
                deps.display(),
                sym_source.display(),
                sym_source.display()
            ),
        )
        .unwrap();
        assert_eq!(target_fits(&target, &real_checkout), Ok(true));
        assert_eq!(target_fits(&target, &link_checkout), Ok(true));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn readonly_git_error_detection_matches_permission_and_worktree_lock_errors() {
        for matched in [
            "fatal: could not create leading directories of '.git/worktrees/t': Operation not permitted",
            "fatal: could not create leading directories of '.git/worktrees/t': Permission denied",
            "fatal: could not create directory of '.git/worktrees/t': Read-only file system",
            "fatal: could not create leading directories of 'C:\\repo\\.git\\worktrees\\t': Access is denied",
            "fatal: could not lock '/repo/.git/worktrees/t/locked'",
            "fatal: unable to create '/repo/.git/worktrees/t/HEAD'",
        ] {
            assert!(is_readonly_git_error(matched), "expected match: {matched}");
        }
        for rejected in [
            "fatal: invalid reference: bogus",
            "fatal: 't' already exists",
            "fatal: not a git repository",
            "git did not start: Permission denied",
        ] {
            assert!(
                !is_readonly_git_error(rejected),
                "unexpected match: {rejected}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn prepare_and_checkout_fall_back_cleanly_when_dot_git_is_readonly() {
        use std::os::unix::fs::PermissionsExt;

        struct RestoreGitPerms(PathBuf);
        impl Drop for RestoreGitPerms {
            fn drop(&mut self) {
                fn restore_all(dir: &Path) {
                    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
                    if let Ok(entries) = fs::read_dir(dir) {
                        for entry in entries.flatten() {
                            let path = entry.path();
                            if path.is_dir() {
                                restore_all(&path);
                            }
                        }
                    }
                }
                restore_all(&self.0);
            }
        }

        let repo = committed_repo("ro-dot-git");
        let first_commit = git(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        fs::write(repo.join("src/lib.rs"), "pub fn one() -> u8 { 2 }\n").unwrap();
        fs::write(repo.join("src/extra.rs"), "pub fn two() -> u8 { 2 }\n").unwrap();
        git_ok(&repo, &["add", "."]);
        git_ok(
            &repo,
            &[
                "-c",
                "user.email=a@b.c",
                "-c",
                "user.name=a",
                "commit",
                "-q",
                "-m",
                "second",
            ],
        );
        // Dirty working tree so we prove `prepare` gets the working tree while `checkout(c1)` gets c1.
        fs::write(repo.join("src/lib.rs"), "pub fn one() -> u8 { 3 }\n").unwrap();
        fs::write(
            repo.join("src/untracked.rs"),
            "pub fn three() -> u8 { 3 }\n",
        )
        .unwrap();

        let dot_git = repo.join(".git");
        let _restore = RestoreGitPerms(dot_git.clone());
        fs::set_permissions(&dot_git, fs::Permissions::from_mode(0o555)).unwrap();

        // Skip if running as root where chmod 0555 does not block writes.
        if fs::create_dir(dot_git.join("worktrees-probe")).is_ok() {
            let _ = fs::remove_dir(dot_git.join("worktrees-probe"));
            return;
        }

        // 1. `Slot::prepare` falls back cleanly to plain-directory mode with working tree files.
        let mut slots = acquire(&repo, true, 1).unwrap();
        let slot = &mut slots[0];
        slot.prepare(&[]).unwrap();
        assert!(!slot.git, "slot should switch to plain-directory mode");
        assert!(
            !slot.tree.join(".git").exists(),
            "fallback tree must not contain a .git pointer"
        );
        assert_eq!(
            fs::read_to_string(slot.tree.join("src/lib.rs")).unwrap(),
            "pub fn one() -> u8 { 3 }\n"
        );
        assert!(slot.tree.join("src/untracked.rs").is_file());
        slot.mark_dirty("src/lib.rs");
        fs::write(slot.tree.join("src/lib.rs"), "MUTATED\n").unwrap();
        slot.refresh().unwrap();
        assert_eq!(
            fs::read_to_string(slot.tree.join("src/lib.rs")).unwrap(),
            "pub fn one() -> u8 { 3 }\n"
        );
        let tree = slot.tree.clone();
        drop(slots);
        assert!(!tree.exists(), "fallback tree must be removed on Drop");

        // 2. `Slot::checkout(first_commit)` materializes exact first_commit tree (not HEAD or dirty tree).
        let mut pinned_slots = acquire(&repo, true, 1).unwrap();
        let pinned = &mut pinned_slots[0];
        pinned.checkout(&first_commit).unwrap();
        assert!(!pinned.git);
        assert_eq!(
            fs::read_to_string(pinned.tree.join("src/lib.rs")).unwrap(),
            "pub fn one() -> u8 { 1 }\n"
        );
        assert!(
            !pinned.tree.join("src/extra.rs").exists(),
            "second commit file must not exist in first commit checkout"
        );
        assert!(
            !pinned.tree.join("src/untracked.rs").exists(),
            "dirty working-tree file must not leak into pinned commit checkout"
        );
        let pinned_tree = pinned.tree.clone();
        drop(pinned_slots);
        assert!(!pinned_tree.exists());
        assert!(
            !dot_git.join("worktrees").exists(),
            ".git/worktrees must not be created under read-only .git"
        );
        drop(_restore);
        let _ = fs::remove_dir_all(&repo);
    }
}
