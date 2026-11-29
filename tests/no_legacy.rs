//! The old TypeScript implementation is gone. Nothing in CI, the scripts, the examples or the
//! tests may fetch, build or start it, and nothing may name its tag or branch or the places a
//! benchmark put it. The npm launcher packages, the Node and Python reporter plugins, and the
//! `examples/node-ts` fixture are product features and are not matched by these patterns.
//!
//! The second test is the speed floor: a fixed limit per command, far above the recorded
//! medians (startup 11 ms), starting only the Rust binary. A loaded CI machine passes; a large
//! slowdown fails.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn nothing_starts_or_names_the_old_typescript_implementation() {
    // Pieces are joined so this file does not match its own patterns.
    let banned: Vec<String> = vec![
        ["typescript", "-legacy"].concat(),
        ["c5cd", "175"].concat(),
        ["probatio", "-ts"].concat(),
        ["TS_", "NODE"].concat(),
        ["dist/", "cli.js"].concat(),
        ["tsx ", "src/cli"].concat(),
    ];
    let mut files = vec![repo().join("Cargo.toml")];
    for dir in [".github", "scripts", "tests", "examples", "npm"] {
        files_under(&repo().join(dir), &mut files);
    }
    let me = repo().join("tests").join("no_legacy.rs");
    let mut hits = Vec::new();
    for path in files {
        if path == me {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        for pattern in &banned {
            if text.contains(pattern.as_str()) {
                hits.push(format!("{}: {pattern}", path.display()));
            }
        }
    }
    assert!(hits.is_empty(), "old implementation referenced: {hits:?}");
}

fn timed(args: &[&str]) -> Duration {
    let started = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_probatio"))
        .args(args)
        .output()
        .expect("run probatio");
    let elapsed = started.elapsed();
    assert!(out.status.success(), "{args:?}: {out:?}");
    elapsed
}

#[test]
fn speed_floor_for_startup_commands() {
    let version = timed(&["--version"]);
    let schema = timed(&["schema"]);
    assert!(version < Duration::from_secs(2), "--version {version:?}");
    assert!(schema < Duration::from_secs(2), "schema {schema:?}");
}
