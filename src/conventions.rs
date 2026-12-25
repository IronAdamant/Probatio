//! Shared standalone conventions for Probatio backed by embedded `Velum v0.3.6`:
//! - Per-call `project_root` resolution with hard `$HOME` / filesystem-root refusal (`velum::root`)
//! - Compact-by-default JSON shaping (`<= 4 KB`, opt-in `verbose: true`, `velum::compact`)
//! - Unambiguous 5-state `health` (`UNINDEXED | INDEXING | READY_EMPTY | READY | ERROR`, `velum::health`)

use crate::json::Value;
use crate::velum::compact::{shape_json_object, CompactConfig};
use crate::velum::health::HealthState;
use crate::velum::json::JsonValue;
use crate::velum::root::{discover_git_root, validate_root_path, RootError};
use std::path::{Path, PathBuf};

/// Default compact JSON byte ceiling (`<= 4 KB`) keeping tool replies inline.
pub const DEFAULT_COMPACT_BYTES: usize = 3840;

/// Convert `crate::json::Value` to `velum::json::JsonValue`.
pub fn value_to_velum(v: &Value) -> JsonValue {
    match v {
        Value::Null => JsonValue::Null,
        Value::Bool(b) => JsonValue::Bool(*b),
        Value::Int(i) => JsonValue::Int(*i),
        Value::Float(f) => JsonValue::Float(*f),
        Value::String(s) => JsonValue::Str(s.clone()),
        Value::Array(items) => JsonValue::Array(items.iter().map(value_to_velum).collect()),
        Value::Object(entries) => JsonValue::Object(
            entries
                .iter()
                .map(|(k, val)| (k.clone(), value_to_velum(val)))
                .collect(),
        ),
    }
}

/// Convert `velum::json::JsonValue` back to `crate::json::Value`.
pub fn velum_to_value(v: &JsonValue) -> Value {
    match v {
        JsonValue::Null => Value::Null,
        JsonValue::Bool(b) => Value::Bool(*b),
        JsonValue::Int(i) => Value::Int(*i),
        JsonValue::Float(f) => Value::Float(*f),
        JsonValue::Str(s) => Value::String(s.clone()),
        JsonValue::Array(items) => Value::Array(items.iter().map(velum_to_value).collect()),
        JsonValue::Object(entries) => Value::Object(
            entries
                .iter()
                .map(|(k, val)| (k.clone(), velum_to_value(val)))
                .collect(),
        ),
    }
}

/// Validate a candidate `project_root` / `package` path, refusing `$HOME` and filesystem
/// roots unless `allow_home_root == true`. Resolves nearest enclosing `.git` root when
/// `prefer_git_root == true` and falls back to the validated folder for non-git fixtures.
pub fn resolve_project_root(
    candidate: &Path,
    allow_home_root: bool,
    prefer_git_root: bool,
) -> Result<PathBuf, String> {
    let validated = validate_root_path(candidate, allow_home_root).map_err(|e| e.to_string())?;
    if !prefer_git_root {
        return Ok(validated);
    }
    match discover_git_root(&validated, allow_home_root) {
        Ok(root) => Ok(root),
        Err(RootError::NotGitRepo(_)) => Ok(validated),
        Err(err) => Err(err.to_string()),
    }
}

/// Refuse `$HOME` or filesystem roots unless `allow_home_root == true`.
pub fn guard_not_home_or_root(path: &Path, allow_home_root: bool) -> Result<(), String> {
    validate_root_path(path, allow_home_root)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Compact a JSON `Value` to `<= max_bytes` UTF-8 bytes unless `verbose == true`.
/// Payloads already within budget pass through untouched. Before dropping array items
/// (such as `survivors`), strips verbose prose-only fields (`says`, `order`,
/// `testsCannotFail`) so structured mutation entries stay intact whenever possible.
pub fn compact_value(mut value: Value, verbose: bool, max_bytes: usize) -> Value {
    if verbose {
        return value;
    }
    let ser = crate::json::stringify_compact(&value);
    if ser.len() <= max_bytes {
        return value;
    }
    let mut stripped = 0usize;
    if let Value::Object(entries) = &mut value {
        for (k, v) in entries.iter_mut() {
            if k == "survivors" {
                if let Value::Array(items) = v {
                    for item in items.iter_mut() {
                        if let Value::Object(fields) = item {
                            let before = fields.len();
                            fields.retain(|(fk, _)| fk != "says");
                            stripped += before.saturating_sub(fields.len());
                        }
                    }
                }
            }
        }
    }
    if crate::json::stringify_compact(&value).len() > max_bytes {
        if let Value::Object(entries) = &mut value {
            let before = entries.len();
            entries.retain(|(k, _)| !matches!(k.as_str(), "order" | "testsCannotFail"));
            stripped += before.saturating_sub(entries.len());
        }
    }
    if stripped > 0 {
        let mut probe = value.clone();
        if let Value::Object(p_entries) = &mut probe {
            p_entries.push(("truncated_count".into(), Value::Int(stripped as i64)));
            p_entries.push((
                "verbose_hint".into(),
                Value::String("Pass verbose: true (--verbose) for full output.".into()),
            ));
        }
        if crate::json::stringify_compact(&probe).len() <= max_bytes {
            return probe;
        }
    }
    let cfg = CompactConfig::compact(max_bytes)
        .with_hint("Pass verbose: true (--verbose) for full output.");
    let shaped = shape_json_object(value_to_velum(&value), &cfg);
    velum_to_value(&shaped.value)
}

/// Compact text output to `<= max_bytes` UTF-8 bytes unless `verbose == true`.
pub fn compact_text(text: &str, verbose: bool, max_bytes: usize) -> String {
    if verbose || text.len() <= max_bytes {
        return text.to_string();
    }
    let cfg = CompactConfig::compact(max_bytes)
        .with_hint("Pass verbose: true (--verbose) for full output.");
    crate::velum::compact::shape_text(text, &cfg).text
}

/// Derive unambiguous 5-state `HealthState` for `probatio ready --json`.
/// Never emits verification `ToolLedgerState` tokens (`PASS`, `FAIL`, `NOT_RUN`).
pub fn ready_health(has_prior_diff: bool, running_jobs: usize, refused_error: bool) -> HealthState {
    if refused_error {
        HealthState::Error
    } else if running_jobs > 0 && !has_prior_diff {
        HealthState::Indexing
    } else if has_prior_diff {
        HealthState::Ready
    } else {
        HealthState::ReadyEmpty
    }
}
