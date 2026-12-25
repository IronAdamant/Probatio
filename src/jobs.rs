//! MCP jobs. Every tool call that runs a command is a job: the command runs as a child process,
//! and the call waits for it until it ends (at most six hours) unless the caller passes
//! `waitSeconds`. A host such as Claude Code moves a long call to the background itself and tells
//! the agent when it returns, so a call that stays open is how the result reaches the agent
//! without being asked for. A call that returns early answers with a `job_id` and the progress so
//! far, and the run goes on; `job_status` waits for it (to the end by default) or reads its
//! progress (`waitSeconds: 0`), and `cancel_job` stops it and removes its mutant trees.
//!
//! Every answer has `status` (`running`, `completed`, `failed`, `cancelled`, or `not_found`) and a
//! one-line `summary`; a failure's summary names the cause and the next call. Each job also has
//! a record under `<cache>/jobs/<job_id>.json`, so a status call after the server restarted still
//! finds the final summary, or reports that the job stopped with the server that ran it. A job
//! that passes its overall limit (six hours, `PROBATIO_JOB_LIMIT_SECONDS`) is stopped with every
//! process under it.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::json::{self, Value};

/// No server-side wait is longer than this: six hours. A call with no `waitSeconds` waits this
/// long, which in practice is until the job ends (the job limit is the same).
pub const MAX_WAIT: u64 = 6 * 3600;
/// How long a mutate call waits for its job before it answers with the `job_id`: to the end.
pub const DEFAULT_CALL_WAIT: u64 = MAX_WAIT;
/// How long `job_status` waits for a running job to finish: to the end.
pub const DEFAULT_STATUS_WAIT: u64 = MAX_WAIT;
/// A job still running after this long is stopped, with every process under it.
pub const JOB_LIMIT: u64 = 6 * 3600;
/// Records older than this are removed when the server starts.
const RECORD_DAYS: u64 = 7;

/// The overall limit of a job: `PROBATIO_JOB_LIMIT_SECONDS` when set to a whole number, else six hours.
/// Clamped to `MAX_BOUNDED_SECS` so extreme values like `u64::MAX` never overflow `Instant + Duration`.
pub fn job_limit() -> Duration {
    let seconds = std::env::var("PROBATIO_JOB_LIMIT_SECONDS")
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .map(|n| n.min(crate::safe_io::MAX_BOUNDED_SECS));
    Duration::from_secs(seconds.unwrap_or(JOB_LIMIT))
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Running,
    Completed,
    Cancelled,
    /// The cause, in words an agent can act on.
    Failed(String),
}

impl Status {
    fn name(&self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Completed => "completed",
            Status::Cancelled => "cancelled",
            Status::Failed(_) => "failed",
        }
    }
}

/// How a tool is named in a hint: with the harness's prefix when the harness started this server.
pub fn tool_name(tool: &str) -> String {
    format!(
        "{}{tool}",
        std::env::var("MEM_HARNESS_TOOL_PREFIX").unwrap_or_default()
    )
}

/// `ok` false: the top-level `status` is `failed`, and the summary carries the cause and the next
/// step, so a failed job is as loud as a finished one.
fn mark_envelope(envelope: &mut Value, id: &str) {
    let ok = envelope.get("ok").and_then(Value::as_bool) == Some(true);
    let summary = envelope
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let next = envelope
        .get("next")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Value::Object(entries) = envelope {
        entries.retain(|(key, _)| key != "job_id" && key != "status");
        entries.push(("job_id".into(), Value::String(id.into())));
        entries.push((
            "status".into(),
            Value::String(if ok { "completed" } else { "failed" }.into()),
        ));
        if !ok && !summary.starts_with("Failed: ") {
            let first_next = next.split(". ").next().unwrap_or("").trim_end_matches('.');
            let line = if first_next.is_empty() {
                format!("Failed: {summary}")
            } else {
                format!("Failed: {summary} Next: {first_next}.")
            };
            for (key, value) in entries.iter_mut() {
                if key == "summary" {
                    *value = Value::String(line.clone());
                }
            }
        }
    }
}

/// The content blocks of a finished job. An envelope with a `table` (the faults and how each
/// ended, in text) gives it first, as its own block, and the JSON after it leaves it out: a
/// reviewer pastes the table, and the table is not sent twice. `structuredContent` keeps it.
fn completed_content(envelope: &Value) -> Vec<Value> {
    match envelope.get("table").and_then(Value::as_str) {
        Some(table) if !table.trim().is_empty() => {
            let mut rest = envelope.clone();
            if let Value::Object(entries) = &mut rest {
                entries.retain(|(key, _)| key != "table");
            }
            vec![
                text_block(table),
                text_block(&json::stringify_compact(&rest)),
            ]
        }
        _ => vec![text_block(&json::stringify_compact(envelope))],
    }
}

/// Where a job's progress is read from while it runs.
#[derive(Clone, Debug, Default)]
pub struct Watch {
    /// `mutants.json`, or the directory that holds it.
    pub patches: Option<PathBuf>,
    /// The run's out directory (`results/` and `baseline.json` are inside it).
    pub out: Option<PathBuf>,
    /// The checkout whose mutant trees a cancel sweeps.
    pub source: Option<PathBuf>,
    /// Count only results written after this: `mutate diff` clears its out directory when it
    /// starts, and results of the call before are not this job's.
    pub since: Option<SystemTime>,
}

pub struct Job {
    pub id: String,
    tool: String,
    started: SystemTime,
    clock: Instant,
    watch: Watch,
    note: Option<String>,
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    status: Status,
    pid: Option<u32>,
    envelope: Option<Value>,
    exited: bool,
    cleaned: Vec<String>,
}

#[derive(Default)]
pub struct Table {
    jobs: Mutex<HashMap<String, Arc<Job>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

pub fn records_dir() -> PathBuf {
    crate::slots::cache_root().join("jobs")
}

fn new_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_nanos())
        .unwrap_or(0);
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("job-{nanos:x}{seq:x}")
}

/// Clamp a caller's wait to `0..=MAX_WAIT` seconds; none is `default`.
pub fn clamp_wait(seconds: Option<i64>, default: u64) -> Duration {
    Duration::from_secs(
        seconds
            .map(|value| value.max(0) as u64)
            .unwrap_or(default)
            .min(MAX_WAIT),
    )
}

impl Table {
    /// Start `command` as a job. The caller waits on the returned job.
    pub fn start(
        self: &Arc<Self>,
        tool: &str,
        mut command: Command,
        watch: Watch,
        note: Option<String>,
    ) -> Result<Arc<Job>, String> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let id = new_id();
        // The command knows its own job, so it does not name itself as another's lock holder.
        command.env("PROBATIO_JOB_ID", &id);
        let child = command
            .spawn()
            .map_err(|error| format!("the command did not start: {error}"))?;
        let job = Arc::new(Job {
            id,
            tool: tool.to_string(),
            started: SystemTime::now(),
            clock: Instant::now(),
            watch,
            note,
            state: Mutex::new(State {
                status: Status::Running,
                pid: Some(child.id()),
                envelope: None,
                exited: false,
                cleaned: Vec::new(),
            }),
            changed: Condvar::new(),
        });
        lock(&self.jobs).insert(job.id.clone(), job.clone());
        job.save();
        let waiter = job.clone();
        std::thread::spawn(move || waiter.finish(child));
        let watchdog = job.clone();
        let limit = job_limit();
        std::thread::spawn(move || {
            watchdog.wait(limit);
            if watchdog.is_running() {
                watchdog.stop(Status::Failed(format!(
                    "it ran past the job limit of {} and was stopped with every process under it",
                    minutes(limit.as_secs())
                )));
            }
        });
        Ok(job)
    }

    pub fn get(&self, id: &str) -> Option<Arc<Job>> {
        lock(&self.jobs).get(id).cloned()
    }

    pub fn known(&self) -> Vec<String> {
        let mut ids: Vec<String> = lock(&self.jobs).keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Stop every running job: the client closed the server.
    pub fn stop_all(&self) {
        let jobs: Vec<Arc<Job>> = lock(&self.jobs).values().cloned().collect();
        for job in jobs {
            if job.is_running() {
                job.cancel();
            }
        }
    }
}

impl Job {
    fn finish(&self, child: Child) {
        let output = child.wait_with_output();
        let mut state = lock(&self.state);
        state.exited = true;
        state.pid = None;
        if state.status == Status::Running {
            match output {
                Ok(output) => match json::parse(String::from_utf8_lossy(&output.stdout).trim()) {
                    Ok(envelope) if envelope.get("ok").is_some() => {
                        state.envelope = Some(envelope);
                        state.status = Status::Completed;
                    }
                    _ => state.status = Status::Failed(
                        "the command stopped without its JSON answer (it crashed or was killed)"
                            .into(),
                    ),
                },
                Err(error) => {
                    state.status = Status::Failed(format!("its process could not be read: {error}"))
                }
            }
        }
        drop(state);
        self.save();
        self.changed.notify_all();
    }

    pub fn is_running(&self) -> bool {
        lock(&self.state).status == Status::Running
    }

    /// Block until the job leaves `running` or `limit` passes.
    pub fn wait(&self, limit: Duration) {
        let Some(deadline) = crate::safe_io::bounded_deadline_duration(Instant::now(), limit)
        else {
            return;
        };
        let mut state = lock(&self.state);
        while state.status == Status::Running {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .map(|(guard, _)| guard)
                .unwrap_or_else(|poison| poison.into_inner().0);
        }
    }

    /// Stop the job and everything under it, wait for it to exit, then remove the mutant trees it
    /// left. Results it already wrote stay on disk.
    pub fn cancel(&self) -> bool {
        self.stop(Status::Cancelled)
    }

    /// End a running job with `status`: stop every process under it, wait for it to exit, and
    /// remove the mutant trees it left.
    fn stop(&self, status: Status) -> bool {
        let pid = {
            let mut state = lock(&self.state);
            if state.status != Status::Running {
                return false;
            }
            state.status = status;
            state.pid
        };
        if let Some(pid) = pid {
            crate::process::kill_descendants(pid);
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut state = lock(&self.state);
        while !state.exited && Instant::now() < deadline {
            state = self
                .changed
                .wait_timeout(state, Duration::from_millis(200))
                .map(|(guard, _)| guard)
                .unwrap_or_else(|poison| poison.into_inner().0);
        }
        drop(state);
        let cleaned = match &self.watch.source {
            Some(source) => crate::slots::sweep(source),
            None => Vec::new(),
        };
        lock(&self.state).cleaned = cleaned;
        self.save();
        self.changed.notify_all();
        true
    }

    /// The MCP `result` for this job now: the envelope when it completed, else its status.
    pub fn reply(&self) -> Value {
        let state = lock(&self.state);
        let elapsed = self.clock.elapsed().as_secs();
        if let (Status::Completed, Some(envelope)) = (&state.status, &state.envelope) {
            let mut envelope = envelope.clone();
            mark_envelope(&mut envelope, &self.id);
            let ok = envelope.get("ok").and_then(Value::as_bool) == Some(true);
            let mut content = completed_content(&envelope);
            if let Some(note) = &self.note {
                content.push(text_block(note));
            }
            return Value::object(vec![
                ("content", Value::Array(content)),
                ("structuredContent", envelope),
                ("isError", Value::Bool(!ok)),
            ]);
        }
        let progress = progress(&self.watch);
        let line = progress_line(&progress);
        let tool = tool_name(&self.tool);
        let (ok, summary, next) = match &state.status {
            Status::Running => (
                true,
                format!("{tool} is running ({}): {line}.", minutes(elapsed)),
                format!(
                    "Call {} once with job_id \"{}\" and no waitSeconds: it answers when the run ends, and the host tells you when that call returns. Do not poll. {} stops it.",
                    tool_name("job_status"),
                    self.id,
                    tool_name("cancel_job")
                ),
            ),
            Status::Cancelled => (
                true,
                format!("{tool} was cancelled after {}: {line}. {} removed.", minutes(elapsed), count(state.cleaned.len(), "mutant tree")),
                format!("Results written before the cancel are kept in the out directory. The same {} call scores the mutants that have none; the same {} call with continue: true does too (without it, it starts again).", tool_name("mutate_run"), tool_name("mutate_diff")),
            ),
            Status::Failed(message) => (
                false,
                format!("Failed: {tool} {message}. Next: make the same call again; results already written are kept."),
                format!("Make the same {tool} call again (mutate_diff with continue: true keeps the results written). If it fails the same way, run the CLI command (probatio {}) to see its output.", self.tool.replace('_', " ")),
            ),
            Status::Completed => (false, format!("Failed: {tool} finished with no answer. Next: make the same call again."), "Make the same call again.".into()),
        };
        let structured = Value::object(vec![
            ("schemaVersion", Value::Int(2)),
            ("ok", Value::Bool(ok)),
            ("command", Value::String("job.status".into())),
            ("summary", Value::String(summary)),
            ("next", Value::String(next)),
            ("nextCall", Value::Null),
            ("job_id", Value::String(self.id.clone())),
            ("status", Value::String(state.status.name().into())),
            ("tool", Value::String(self.tool.clone())),
            ("elapsedSeconds", Value::Int(elapsed as i64)),
            ("progress_pct", Value::Int(pct(&progress))),
            ("progress", progress),
            (
                "cleaned",
                Value::Array(state.cleaned.iter().cloned().map(Value::String).collect()),
            ),
        ]);
        Value::object(vec![
            (
                "content",
                Value::Array(vec![text_block(&json::stringify_compact(&structured))]),
            ),
            ("structuredContent", structured),
            ("isError", Value::Bool(!ok)),
        ])
    }

    fn save(&self) {
        let state = lock(&self.state);
        let path_text = |path: &Option<PathBuf>| {
            path.as_ref()
                .map(|path| Value::String(path.display().to_string()))
                .unwrap_or(Value::Null)
        };
        let started = self
            .started
            .duration_since(UNIX_EPOCH)
            .map(|time| time.as_secs() as i64)
            .unwrap_or(0);
        let mut entries = vec![
            ("job_id", Value::String(self.id.clone())),
            ("tool", Value::String(self.tool.clone())),
            ("status", Value::String(state.status.name().into())),
            ("startedAt", Value::Int(started)),
            ("serverPid", Value::Int(std::process::id() as i64)),
            ("patches", path_text(&self.watch.patches)),
            ("out", path_text(&self.watch.out)),
            ("source", path_text(&self.watch.source)),
        ];
        if let Status::Failed(message) = &state.status {
            entries.push(("error", Value::String(message.clone())));
        }
        if let Some(envelope) = &state.envelope {
            entries.push(("result", envelope.clone()));
        }
        let dir = records_dir();
        if fs::create_dir_all(&dir).is_ok() {
            let path = dir.join(format!("{}.json", self.id));
            let temp = dir.join(format!("{}.json.tmp", self.id));
            if fs::write(&temp, json::stringify(&Value::object(entries))).is_ok() {
                let _ = fs::rename(&temp, &path);
            }
        }
    }
}

/// A job this server did not start, or started before it restarted: its record on disk.
pub fn from_record(id: &str) -> Option<Value> {
    if !id.starts_with("job-") || id.contains(['/', '\\', '.']) {
        return None;
    }
    let text = fs::read_to_string(records_dir().join(format!("{id}.json"))).ok()?;
    let record = json::parse(&text).ok()?;
    if let Some(result) = record.get("result") {
        let mut envelope = result.clone();
        mark_envelope(&mut envelope, id);
        let ok = envelope.get("ok").and_then(Value::as_bool) == Some(true);
        return Some(Value::object(vec![
            ("content", Value::Array(completed_content(&envelope))),
            ("structuredContent", envelope),
            ("isError", Value::Bool(!ok)),
        ]));
    }
    let path = |key: &str| record.get(key).and_then(Value::as_str).map(PathBuf::from);
    let started = record
        .get("startedAt")
        .and_then(Value::as_int)
        .map(|secs| UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64));
    let since = if record.get("tool").and_then(Value::as_str) == Some("mutate_diff") {
        started
    } else {
        None
    };
    let watch = Watch {
        patches: path("patches"),
        out: path("out"),
        source: path("source"),
        since,
    };
    let progress = progress(&watch);
    let tool = tool_name(
        record
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("the job"),
    );
    let status = record
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("failed");
    let server = record.get("serverPid").and_then(Value::as_int).unwrap_or(0) as u32;
    let elsewhere =
        status == "running" && server != std::process::id() && crate::process::pid_alive(server);
    let error = record
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let line = progress_line(&progress);
    let (status, summary) = match status {
        "running" if elsewhere => ("running", format!("{tool} is running in another Probatio server (pid {server}): {line}.")),
        "running" => ("failed", format!("Failed: {tool} stopped when the server that ran it stopped ({line}). Next: make the same call again; results already written are kept.")),
        "cancelled" => ("cancelled", format!("{tool} was cancelled: {line}.")),
        _ if !error.is_empty() => ("failed", format!("Failed: {tool} {error}. Next: make the same call again; results already written are kept.")),
        _ => ("failed", format!("Failed: {tool} ended with no answer ({line}). Next: make the same call again.")),
    };
    let structured = Value::object(vec![
        ("schemaVersion", Value::Int(2)),
        ("ok", Value::Bool(false)),
        ("command", Value::String("job.status".into())),
        ("summary", Value::String(summary)),
        (
            "next",
            Value::String(if elsewhere {
                "Ask through the session that started it: only its server can wait for it or cancel it. Its results appear in its out directory as they are written.".into()
            } else {
                format!("Results it wrote are kept in its out directory. Make the same {} call to score the rest, or the same {} call with continue: true.", tool_name("mutate_run"), tool_name("mutate_diff"))
            }),
        ),
        ("nextCall", Value::Null),
        ("job_id", Value::String(id.into())),
        ("status", Value::String(status.into())),
        ("tool", Value::String(tool)),
        ("progress_pct", Value::Int(pct(&progress))),
        ("progress", progress),
    ]);
    Some(Value::object(vec![
        (
            "content",
            Value::Array(vec![text_block(&json::stringify_compact(&structured))]),
        ),
        ("structuredContent", structured),
        ("isError", Value::Bool(true)),
    ]))
}

/// Jobs whose record says running and whose server is alive: `(job_id, tool, source)`.
pub fn running_records() -> Vec<(String, String, String)> {
    let Ok(entries) = fs::read_dir(records_dir()) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Ok(text) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(record) = json::parse(&text) else {
            continue;
        };
        let text_of = |key: &str| {
            record
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let server = record.get("serverPid").and_then(Value::as_int).unwrap_or(0) as u32;
        if text_of("status") == "running" && server != 0 && crate::process::pid_alive(server) {
            found.push((text_of("job_id"), text_of("tool"), text_of("source")));
        }
    }
    found.sort();
    found
}

/// The answer for a `job_id` neither this server nor a record knows.
pub fn not_found(id: &str, known: &[String]) -> Value {
    let known = if known.is_empty() {
        "none".to_string()
    } else {
        known.join(", ")
    };
    let summary = format!(
        "Not found: no job \"{id}\" in this server or in the job records (kept a week). Next: use the job_id a {} or {} reply gave; jobs this server ran: {known}.",
        tool_name("mutate_diff"),
        tool_name("mutate_run")
    );
    let structured = Value::object(vec![
        ("schemaVersion", Value::Int(2)),
        ("ok", Value::Bool(false)),
        ("command", Value::String("job.status".into())),
        ("summary", Value::String(summary)),
        ("next", Value::String("A job_id comes from a mutate_diff, mutate_patch, mutate_run, or probatio reply that returned early.".into())),
        ("nextCall", Value::Null),
        ("job_id", Value::String(id.into())),
        ("status", Value::String("not_found".into())),
    ]);
    Value::object(vec![
        (
            "content",
            Value::Array(vec![text_block(&json::stringify_compact(&structured))]),
        ),
        ("structuredContent", structured),
        ("isError", Value::Bool(true)),
    ])
}

/// Remove job records older than a week.
pub fn prune_records() {
    let Ok(entries) = fs::read_dir(records_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|when| SystemTime::now().duration_since(when).ok())
            .is_some_and(|age| age > Duration::from_secs(RECORD_DAYS * 24 * 3600));
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Mutants written, mutants with a result, and the outcomes so far. A result file is written
/// whole (to a temp name, then renamed), so a file that does not parse yet is not counted.
pub fn progress(watch: &Watch) -> Value {
    let total = watch
        .patches
        .as_deref()
        .filter(|patches| watch.since.is_none() || fresh_dir(patches, watch.since))
        .and_then(mutant_count);
    let mut outcomes: Vec<(String, i64)> = Vec::new();
    let mut done = 0i64;
    // Results an earlier call wrote (`mutate diff --continue` keeps them): in the batch, but
    // not this job's work.
    let mut earlier = 0usize;
    let mut durations: Vec<i64> = Vec::new();
    if let Some(out) = &watch.out {
        if let Ok(entries) = fs::read_dir(out.join("results")) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                if let Some(since) = watch.since {
                    if entry
                        .metadata()
                        .and_then(|meta| meta.modified())
                        .is_ok_and(|when| when < since)
                    {
                        earlier += 1;
                        continue;
                    }
                }
                let Ok(text) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(value) = json::parse(&text) else {
                    continue;
                };
                let Some(outcome) = value.get("outcome").and_then(Value::as_str) else {
                    continue;
                };
                done += 1;
                if outcome != "no coverage" {
                    if let Some(ms) = value
                        .get("durationMs")
                        .and_then(Value::as_int)
                        .filter(|ms| *ms > 0)
                    {
                        durations.push(ms);
                    }
                }
                let key = match outcome {
                    "no coverage" => "noCoverage",
                    "unviable" => "unbuildable",
                    "timeout" => "timedOut",
                    "error" => "errored",
                    other => other,
                }
                .to_string();
                match outcomes.iter_mut().find(|(name, _)| *name == key) {
                    Some((_, n)) => *n += 1,
                    None => outcomes.push((key, 1)),
                }
            }
        }
    }
    let fresh = |path: &Path| match watch.since {
        Some(since) => fs::metadata(path)
            .and_then(|meta| meta.modified())
            .is_ok_and(|when| when >= since),
        None => path.exists(),
    };
    let phase = match &watch.out {
        Some(out) if done == 0 && !fresh(&out.join("baseline.json")) => "baseline",
        Some(_) => "mutants",
        None => "running",
    };
    let total = total.map(|n| n.saturating_sub(earlier));
    let get = |name: &str| {
        outcomes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, n)| *n)
            .unwrap_or(0)
    };
    let mut entries = vec![
        ("phase", Value::String(phase.into())),
        ("done", Value::Int(done)),
        (
            "total",
            total.map(|n| Value::Int(n as i64)).unwrap_or(Value::Null),
        ),
        ("killed", Value::Int(get("killed"))),
        ("survived", Value::Int(get("survived"))),
    ];
    for name in ["unbuildable", "noCoverage", "timedOut", "errored", "flaky"] {
        let n = get(name);
        if n > 0 {
            entries.push((name, Value::Int(n)));
        }
    }
    if let (Some(out), Some(total), "mutants") = (&watch.out, total, phase) {
        if let Some(seconds) = time_left(out, total as i64 - done, &durations, &fresh) {
            entries.push(("etaSeconds", Value::Int(seconds)));
        }
    }
    Value::object(entries)
}

/// Seconds the mutants still waiting should take: the mean time of the ones scored so far
/// (each rebuilds what it changed and runs the suite), else the baseline time, over the run's
/// workers. `None` until the baseline is known.
fn time_left(
    out: &Path,
    waiting: i64,
    durations: &[i64],
    fresh: &dyn Fn(&Path) -> bool,
) -> Option<i64> {
    if waiting <= 0 {
        return None;
    }
    let read = |name: &str, key: &str| {
        let path = out.join(name);
        if !fresh(&path) {
            return None;
        }
        json::parse(&fs::read_to_string(&path).ok()?)
            .ok()?
            .get(key)
            .and_then(Value::as_int)
    };
    let per = if durations.is_empty() {
        read("baseline.json", "durationMs")?
    } else {
        durations.iter().sum::<i64>() / durations.len() as i64
    };
    let workers = read("run.json", "workers").unwrap_or(1).clamp(1, waiting);
    let total_ms = (waiting * per.max(0)) as u64;
    Some(total_ms.div_ceil(workers as u64).div_ceil(1000) as i64)
}

fn fresh_dir(patches: &Path, since: Option<SystemTime>) -> bool {
    let Some(since) = since else { return true };
    let file = if patches.join("mutants.json").is_file() {
        patches.join("mutants.json")
    } else {
        patches.join("mutants").join("mutants.json")
    };
    fs::metadata(file)
        .and_then(|meta| meta.modified())
        .is_ok_and(|when| when >= since)
}

fn mutant_count(patches: &Path) -> Option<usize> {
    // `--patches` is the generate out (`mutants/mutants.json` inside) or that `mutants` folder.
    let file = if !patches.is_dir() {
        patches.to_path_buf()
    } else if patches.join("mutants.json").is_file() {
        patches.join("mutants.json")
    } else {
        patches.join("mutants").join("mutants.json")
    };
    let value = json::parse(&fs::read_to_string(file).ok()?).ok()?;
    match value {
        Value::Array(items) => Some(items.len()),
        other => match other.get("mutants") {
            Some(Value::Array(items)) => Some(items.len()),
            _ => None,
        },
    }
}

fn progress_line(progress: &Value) -> String {
    let int = |key: &str| progress.get(key).and_then(Value::as_int).unwrap_or(0);
    let total = progress.get("total").and_then(Value::as_int);
    let phase = progress.get("phase").and_then(Value::as_str).unwrap_or("");
    if phase == "baseline" {
        return match total {
            Some(total) => format!(
                "the baseline suite run is going, {} waiting",
                count(total as usize, "mutant")
            ),
            None => "the baseline suite run is going".into(),
        };
    }
    if phase == "running" {
        return "no progress file to read for this command".into();
    }
    let of = total
        .map(|total| format!(" of {total}"))
        .unwrap_or_default();
    let mut line = format!(
        "{}{of} mutants scored, {} killed, {} survived",
        int("done"),
        int("killed"),
        int("survived")
    );
    for (key, words) in [
        ("unbuildable", "did not build"),
        ("timedOut", "timed out"),
        ("noCoverage", "no coverage"),
        ("errored", "errored"),
        ("flaky", "flaky"),
    ] {
        if int(key) > 0 {
            line.push_str(&format!(", {} {words}", int(key)));
        }
    }
    if let Some(seconds) = progress.get("etaSeconds").and_then(Value::as_int) {
        line.push_str(&format!(", about {} left", minutes(seconds.max(0) as u64)));
    }
    line
}

fn pct(progress: &Value) -> i64 {
    let done = progress.get("done").and_then(Value::as_int).unwrap_or(0);
    match progress.get("total").and_then(Value::as_int) {
        Some(total) if total > 0 => (done * 100 / total).min(99),
        _ => 0,
    }
}

fn minutes(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m{:02}s", seconds / 60, seconds % 60)
    }
}

fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

fn text_block(text: &str) -> Value {
    Value::object(vec![
        ("type", Value::String("text".into())),
        ("text", Value::String(text.into())),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_with_no_seconds_lasts_until_the_job_ends_up_to_six_hours() {
        assert_eq!(
            clamp_wait(None, DEFAULT_CALL_WAIT),
            Duration::from_secs(6 * 3600)
        );
        assert_eq!(
            clamp_wait(None, DEFAULT_STATUS_WAIT),
            Duration::from_secs(6 * 3600)
        );
        assert_eq!(
            clamp_wait(Some(5000), DEFAULT_CALL_WAIT),
            Duration::from_secs(5000)
        );
        assert_eq!(
            clamp_wait(Some(100_000), DEFAULT_CALL_WAIT),
            Duration::from_secs(6 * 3600)
        );
        assert_eq!(
            clamp_wait(Some(-3), DEFAULT_STATUS_WAIT),
            Duration::from_secs(0)
        );
    }

    /// A reviewer pastes the table: it is the first block, and the JSON after it does not carry
    /// it again. An answer with no table is one JSON block, as before.
    #[test]
    fn a_finished_answer_with_a_table_gives_the_table_first_and_not_twice() {
        let envelope = json::parse(
            r#"{"ok":true,"summary":"1 of 2 survived.","table":"| fault | outcome |\n| a.rs:3 | survived |","survived":1}"#,
        )
        .unwrap();
        let content = completed_content(&envelope);
        assert_eq!(content.len(), 2);
        let text = |at: usize| {
            content[at]
                .get("text")
                .and_then(Value::as_str)
                .unwrap()
                .to_string()
        };
        assert_eq!(text(0), "| fault | outcome |\n| a.rs:3 | survived |");
        let rest = json::parse(&text(1)).unwrap();
        assert!(rest.get("table").is_none());
        assert_eq!(rest.get("survived").and_then(Value::as_int), Some(1));
        let plain = json::parse(r#"{"ok":true,"summary":"x"}"#).unwrap();
        assert_eq!(completed_content(&plain).len(), 1);
    }

    /// A run that ended with `ok` false is `failed`, and its summary carries the cause and the
    /// next step: a baseline that timed out sat finished for half an hour, unread.
    #[test]
    fn a_failed_envelope_is_status_failed_with_the_cause_and_the_next_step() {
        let mut envelope = json::parse(r#"{"ok":false,"summary":"The baseline timed out.","next":"Pass a longer timeoutMs. Nothing was mutated."}"#).unwrap();
        mark_envelope(&mut envelope, "job-1");
        assert_eq!(
            envelope.get("status").and_then(Value::as_str),
            Some("failed")
        );
        assert_eq!(
            envelope.get("summary").and_then(Value::as_str),
            Some("Failed: The baseline timed out. Next: Pass a longer timeoutMs.")
        );
        let mut fine = json::parse(r#"{"ok":true,"summary":"1 mutant.","next":"x"}"#).unwrap();
        mark_envelope(&mut fine, "job-2");
        assert_eq!(
            fine.get("status").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(
            fine.get("summary").and_then(Value::as_str),
            Some("1 mutant.")
        );
    }

    /// A result file being written (not yet whole) is not counted, and every whole one is.
    #[test]
    fn progress_counts_whole_results_while_more_are_written() {
        let dir = crate::testdir::TempDir::new("progress");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("out/results")).unwrap();
        fs::create_dir_all(dir.join("patches")).unwrap();
        fs::write(
            dir.join("patches/mutants.json"),
            "[{\"id\":\"m1\"},{\"id\":\"m2\"},{\"id\":\"m3\"},{\"id\":\"m4\"}]",
        )
        .unwrap();
        let watch = Watch {
            patches: Some(dir.join("patches")),
            out: Some(dir.join("out")),
            source: None,
            since: None,
        };
        assert_eq!(
            progress(&watch).get("phase").and_then(Value::as_str),
            Some("baseline")
        );
        fs::write(dir.join("out/results/m1.json"), "{\"outcome\":\"killed\"}").unwrap();
        fs::write(
            dir.join("out/results/m2.json"),
            "{\"outcome\":\"unviable\"}",
        )
        .unwrap();
        fs::write(dir.join("out/results/m3.json"), "{\"outcome\":\"surv").unwrap();
        fs::write(
            dir.join("out/results/m4.json.tmp"),
            "{\"outcome\":\"survived\"}",
        )
        .unwrap();
        let now = progress(&watch);
        assert_eq!(
            json::stringify_compact(&now),
            r#"{"phase":"mutants","done":2,"total":4,"killed":1,"survived":0,"unbuildable":1}"#
        );
        assert_eq!(pct(&now), 50);
        assert_eq!(
            progress_line(&now),
            "2 of 4 mutants scored, 1 killed, 0 survived, 1 did not build"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A large Rust workspace: nothing said what a run would cost. Once the baseline is known, progress says
    /// how long the mutants still waiting should take (the mean so far, else the baseline time,
    /// over the workers), and a continued diff's earlier results count neither as done nor as
    /// waiting.
    #[test]
    fn progress_estimates_the_time_left_once_the_baseline_is_known() {
        let dir = crate::testdir::TempDir::new("eta");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("out/results")).unwrap();
        fs::create_dir_all(dir.join("patches")).unwrap();
        fs::write(
            dir.join("out/results/m0.json"),
            r#"{"outcome":"survived","durationMs":1}"#,
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let since = SystemTime::now();
        std::thread::sleep(Duration::from_millis(50));
        let ids: Vec<String> = (0..7).map(|n| format!(r#"{{"id":"m{n}"}}"#)).collect();
        fs::write(
            dir.join("patches/mutants.json"),
            format!("[{}]", ids.join(",")),
        )
        .unwrap();
        let watch = Watch {
            patches: Some(dir.join("patches")),
            out: Some(dir.join("out")),
            source: None,
            since: Some(since),
        };
        assert!(
            progress(&watch).get("etaSeconds").is_none(),
            "no estimate before the baseline"
        );
        fs::write(
            dir.join("out/baseline.json"),
            r#"{"judgement":"green","durationMs":30000}"#,
        )
        .unwrap();
        fs::write(dir.join("out/run.json"), r#"{"workers":2}"#).unwrap();
        let start = progress(&watch);
        assert_eq!(
            start.get("total").and_then(Value::as_int),
            Some(6),
            "{}",
            json::stringify_compact(&start)
        );
        assert_eq!(
            start.get("etaSeconds").and_then(Value::as_int),
            Some(90),
            "6 waiting at 30 s on 2 workers"
        );
        fs::write(
            dir.join("out/results/m1.json"),
            r#"{"outcome":"killed","durationMs":60000}"#,
        )
        .unwrap();
        fs::write(
            dir.join("out/results/m2.json"),
            r#"{"outcome":"survived","durationMs":40000}"#,
        )
        .unwrap();
        let later = progress(&watch);
        assert_eq!(later.get("done").and_then(Value::as_int), Some(2));
        assert_eq!(
            later.get("etaSeconds").and_then(Value::as_int),
            Some(100),
            "4 waiting at 50 s on 2 workers"
        );
        assert!(
            progress_line(&later).ends_with(", about 1m40s left"),
            "{}",
            progress_line(&later)
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
