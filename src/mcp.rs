//! Stdio MCP server. One JSON-RPC object per line. A tool call runs this binary with the
//! CLI argv the arguments map to, and returns that envelope.
//!
//! `PROBATIO_TOOLS` and `PROBATIO_DISABLE` shape the tool list by group. See `Surface`.

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use crate::jobs;
use crate::json::{self, Value};

const PROTOCOLS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];
const LINE_MAP_BODY: &str = "{\"lines\":[1]}\n";

const INSTRUCTIONS: &str = "Probatio answers \"would a test fail if this line were wrong?\": it seeds faults (one small code change at a time, in a separate tree), runs the project's own tests, and names the changed lines no test holds, which grep and coverage cannot. The package (default: the git root of the working directory) is never edited. After editing code, call mutate_diff (estimate: true first gives the count, the time, and the number of builds). It tries whole-function defaults first, which finds tests that cannot fail. To check that a test holds a fix, mutate_patch with the fix undone. For seeded faults written by hand (a list of faults: file, line, replacement), seed_faults seeds each alone on a scratch copy of the tree and says which test fails and which survived. For a whole package: mutate_generate, then mutate_run, then mutate_tally. A lane reviewer whose server runs in another checkout passes worktree_root (the lane's worktree) and, for cargo, targetDir (the lane's target folder, only copied from); a scored reply starts with the table of seeds and outcomes. Calls that run tests answer when the run ends (the host backgrounds a long call and tells you when it returns); waitSeconds gives an early answer with job_id, and job_status with that job_id waits for the end. Do not poll. Read status and summary in each reply; status failed means stop and show them.";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Str,
    Int,
    Bool,
    StrArray,
    /// `faults`: an array of `{file, line, replacement, tests?, expect?}` objects.
    Faults,
    /// String path/JSON text or inline JSON object/array (serialized compactly).
    JsonOrStr,
}

impl Kind {
    fn json_type(self) -> &'static str {
        match self {
            Kind::Str | Kind::JsonOrStr => "string",
            Kind::Int => "integer",
            Kind::Bool => "boolean",
            Kind::StrArray | Kind::Faults => "array",
        }
    }
}

struct Prop {
    key: &'static str,
    kind: Kind,
    help: &'static str,
}

struct ToolSpec {
    name: &'static str,
    group: &'static str,
    description: &'static str,
    props: &'static [Prop],
    required: &'static [&'static str],
}

/// Always on. The server is never left without a way to score a suite.
const CORE: &str = "core";
const GROUPS: &[&str] = &["core", "diagnostics", "cli"];

const WAIT_HELP: &str =
    "Leave out to answer when the run ends. Seconds: answer early with job_id; the run goes on.";
/// Tools that change nothing outside Probatio's own rebuildable files (C4).
const READ_ONLY: &[&str] = &["mutate_tally", "job_status", "schema"];
const CLOCK_HELP: &str = "Per-run limit, ms. Default: 3x last baseline, min 120000.";
const PACKAGE_HELP: &str = "Project directory. Default: the git root of the working directory.";
const LOW_PRIORITY_HELP: &str = "Run below normal priority. Default false.";
const WORKTREE_HELP: &str = "Lane git worktree: package, relative paths and diff read from it; baseline runs in the mutant tree.";
const WORKTREE_READ_HELP: &str =
    "Lane git worktree: default package and relative paths read from it.";
const TARGET_DIR_HELP: &str = "Lane cargo target folder: copied per mutant tree, never written. Refused if another checkout built it.";
const STRICT_SKIPS_HELP: &str = "Fail if baseline skips tests. Default false.";
const PROJECT_ROOT_HELP: &str = "Repo root (no $HOME).";
const ALLOW_HOME_HELP: &str = "Allow $HOME.";
const VERBOSE_HELP: &str = "Full output.";
const CHISEL_TESTS_HELP: &str = "Chisel impacted tests.";
const CHISEL_IMPACT_HELP: &str = "Chisel diff-impact JSON/path.";

const TOOLS: &[ToolSpec] = &[
    ToolSpec {
        name: "mutate_diff",
        group: CORE,
        description: "Would a test fail if a changed line were wrong? Seeds faults in lines changed since `since` (a lane: main...HEAD), whole-function defaults first (tests that cannot fail), each in a separate tree; returns survivors (file:line, what no test noticed), table first. estimate: true gives count/time; continue: true resumes. Lane: worktree_root, targetDir. Package not edited.",
        props: &[
            Prop { key: "package", kind: Kind::Str, help: PACKAGE_HELP },
            Prop { key: "since", kind: Kind::Str, help: "HEAD (default): uncommitted edits. main: this branch's changes, from its merge-base. Or A..HEAD, A...HEAD." },
            Prop { key: "suiteCommand", kind: Kind::Str, help: "Test command. Default: .probatio.json, else found from the package." },
            Prop { key: "timeoutMs", kind: Kind::Int, help: CLOCK_HELP },
            Prop { key: "maxMutants", kind: Kind::Int, help: "Most mutants scored per call. Default: all with a line map or serial, else 30." },
            Prop { key: "first", kind: Kind::StrArray, help: "Score these first: files or file:line or file:start-end from the package, e.g. Chisel test_gaps lines." },
            Prop { key: "continue", kind: Kind::Bool, help: "Keep the last call's results and score the next maxMutants." },
            Prop { key: "estimate", kind: Kind::Bool, help: "Score nothing: return the mutant count and a time estimate." },
            Prop { key: "maxMinutes", kind: Kind::Int, help: "Start no mutant after this many minutes. continue: true goes on." },
            Prop { key: "lowPriority", kind: Kind::Bool, help: LOW_PRIORITY_HELP },
            Prop { key: "workers", kind: Kind::Int, help: "Mutants scored at once, each in its own tree. Default 1." },
            Prop { key: "confirm", kind: Kind::Bool, help: "Rerun a kill twice to confirm it. Default true." },
            Prop { key: "includeTests", kind: Kind::Bool, help: "Also mutate test code and examples. Default false." },
            Prop { key: "paths", kind: Kind::StrArray, help: "Only changed files under these prefixes or globs, e.g. [\"src/**/*.py\"]. Default: all." },
            Prop { key: "serial", kind: Kind::Bool, help: "Allow more than 30 mutants without a line map; each runs the whole suite. Default false." },
            Prop { key: "lineMap", kind: Kind::Str, help: "Line map file. A files object names the tests for each line. A unittest baseline writes one itself." },
            Prop { key: "out", kind: Kind::Str, help: "Output directory. Default <project root>/.probatio/diff/<package path>." },
            Prop { key: "worktree_root", kind: Kind::Str, help: WORKTREE_HELP },
            Prop { key: "targetDir", kind: Kind::Str, help: TARGET_DIR_HELP },
            Prop { key: "operators", kind: Kind::Str, help: "core, wide, or mcdc." },
            Prop { key: "check_suppressions", kind: Kind::Bool, help: "Refuse diff if touched tests add skips or drop assertions." },
            Prop { key: "strict_skips", kind: Kind::Bool, help: STRICT_SKIPS_HELP },
            Prop { key: "waitSeconds", kind: Kind::Int, help: WAIT_HELP },
            Prop { key: "tests_from_chisel", kind: Kind::StrArray, help: CHISEL_TESTS_HELP },
            Prop { key: "chisel_impact_json", kind: Kind::JsonOrStr, help: CHISEL_IMPACT_HELP },
            Prop { key: "project_root", kind: Kind::Str, help: PROJECT_ROOT_HELP },
            Prop { key: "allow_home_root", kind: Kind::Bool, help: ALLOW_HOME_HELP },
            Prop { key: "verbose", kind: Kind::Bool, help: VERBOSE_HELP },
        ],
        required: &[],
    },
    ToolSpec {
        name: "seed_faults",
        group: CORE,
        description: "Seeded faults: would a test fail if this line were wrong? Each fault is seeded alone on a scratch copy of the tree (a lane's: worktree_root), never in it. Its tests (else the crate's) must pass first. Answers with a table: caught by which test, survived, did not build. Writes: Probatio's cache, <root>/.probatio/faults/.",
        props: &[
            Prop { key: "faults", kind: Kind::Faults, help: "Each: file (from the checkout top; an absolute path in a lane picks that lane), line (1-based, as it stands now), replacement (new line text), tests (should catch it), expect (text the line holds, else refused)." },
            Prop { key: "worktree_root", kind: Kind::Str, help: WORKTREE_HELP },
            Prop { key: "targetDir", kind: Kind::Str, help: TARGET_DIR_HELP },
            Prop { key: "tests", kind: Kind::StrArray, help: "Tests for faults that name none. Default: the crate's (cargo), else the suite." },
            Prop { key: "timeoutMs", kind: Kind::Int, help: "Clock per fault, ms. Default: 3 times the last baseline, at least 120000." },
            Prop { key: "maxMinutes", kind: Kind::Int, help: "Overall limit: no run goes past it; faults left are not run." },
            Prop { key: "package", kind: Kind::Str, help: PACKAGE_HELP },
            Prop { key: "suiteCommand", kind: Kind::Str, help: "Test command. Default: found from the package." },
            Prop { key: "confirm", kind: Kind::Bool, help: "Rerun a kill twice to confirm it. Default true." },
            Prop { key: "strict_skips", kind: Kind::Bool, help: STRICT_SKIPS_HELP },
            Prop { key: "waitSeconds", kind: Kind::Int, help: WAIT_HELP },
            Prop { key: "project_root", kind: Kind::Str, help: PROJECT_ROOT_HELP },
            Prop { key: "allow_home_root", kind: Kind::Bool, help: ALLOW_HOME_HELP },
            Prop { key: "verbose", kind: Kind::Bool, help: VERBOSE_HELP },
        ],
        required: &["faults"],
    },
    ToolSpec {
        name: "mutate_patch",
        group: CORE,
        description: "Does a test hold this fix? Give a unified diff (patch: the fix undone): the tests run without it (must pass) and with it, in a separate tree. killed (by which test), survived, or did not build. faults: a list of faults, as seed_faults. Package not edited. Writes: Probatio's cache.",
        props: &[
            Prop { key: "package", kind: Kind::Str, help: PACKAGE_HELP },
            Prop { key: "patch", kind: Kind::Str, help: "A unified diff, or a file that holds one. Pass patch or faults." },
            Prop { key: "faults", kind: Kind::Faults, help: "As seed_faults' faults." },
            Prop { key: "tests", kind: Kind::StrArray, help: "Test names to run ({tests} in suiteCommand; after -- for cargo). Default: the suite." },
            Prop { key: "reverse", kind: Kind::Bool, help: "Apply the diff in reverse (a fix's own diff undoes it)." },
            Prop { key: "suiteCommand", kind: Kind::Str, help: "Test command. Default: .probatio.json, else found from the package." },
            Prop { key: "timeoutMs", kind: Kind::Int, help: CLOCK_HELP },
            Prop { key: "maxMinutes", kind: Kind::Int, help: "Overall limit for faults, min." },
            Prop { key: "confirm", kind: Kind::Bool, help: "Rerun a kill twice to confirm it. Default true." },
            Prop { key: "lowPriority", kind: Kind::Bool, help: LOW_PRIORITY_HELP },
            Prop { key: "worktree_root", kind: Kind::Str, help: WORKTREE_HELP },
            Prop { key: "targetDir", kind: Kind::Str, help: TARGET_DIR_HELP },
            Prop { key: "strict_skips", kind: Kind::Bool, help: STRICT_SKIPS_HELP },
            Prop { key: "waitSeconds", kind: Kind::Int, help: WAIT_HELP },
            Prop { key: "project_root", kind: Kind::Str, help: PROJECT_ROOT_HELP },
            Prop { key: "allow_home_root", kind: Kind::Bool, help: ALLOW_HOME_HELP },
            Prop { key: "verbose", kind: Kind::Bool, help: VERBOSE_HELP },
        ],
        required: &[],
    },
    ToolSpec {
        name: "mutate_generate",
        group: CORE,
        description: "Write mutants (one small code change each) for a whole package to <out>/mutants.json, skipping test code. Runs no tests. Next: mutate_run with patches set to this out. Writes: only out.",
        props: &[
            Prop { key: "package", kind: Kind::Str, help: PACKAGE_HELP },
            Prop { key: "out", kind: Kind::Str, help: "Output directory, usually <project root>/.probatio/generate." },
            Prop { key: "src", kind: Kind::Str, help: "Subdirectory of package to mutate. Default src." },
            Prop { key: "maxMutants", kind: Kind::Int, help: "Stop after this many mutants." },
            Prop { key: "includeTests", kind: Kind::Bool, help: "Also mutate test code. Default false." },
            Prop { key: "operators", kind: Kind::Str, help: "core, wide, or mcdc." },
            Prop { key: "worktree_root", kind: Kind::Str, help: WORKTREE_READ_HELP },
            Prop { key: "project_root", kind: Kind::Str, help: PROJECT_ROOT_HELP },
            Prop { key: "allow_home_root", kind: Kind::Bool, help: ALLOW_HOME_HELP },
            Prop { key: "verbose", kind: Kind::Bool, help: VERBOSE_HELP },
        ],
        required: &["out"],
    },
    ToolSpec {
        name: "mutate_run",
        group: CORE,
        description: "Score mutate_generate's mutants: a baseline, then one per mutant in a separate tree: killed, survived (a gap), did not build, no coverage; table first. A red baseline or over 30 mutants with no line map stops (serial=true allows). The same call resumes. Writes: out, Probatio's cache; without worktree_root or targetDir the baseline runs in the package.",
        props: &[
            Prop { key: "package", kind: Kind::Str, help: PACKAGE_HELP },
            Prop { key: "patches", kind: Kind::Str, help: "The mutate_generate out directory." },
            Prop { key: "out", kind: Kind::Str, help: "Results directory, usually <project root>/.probatio/run. Reuse it to resume." },
            Prop { key: "suiteCommand", kind: Kind::Str, help: "Test command. Default: .probatio.json, else found from the package." },
            Prop { key: "timeoutMs", kind: Kind::Int, help: CLOCK_HELP },
            Prop { key: "workers", kind: Kind::Int, help: "Mutants scored at once, each in its own tree. Default 1." },
            Prop { key: "confirm", kind: Kind::Bool, help: "Rerun a kill twice to confirm it. Default true." },
            Prop { key: "serial", kind: Kind::Bool, help: "Allow >30 mutants without a line map." },
            Prop { key: "lineMap", kind: Kind::Str, help: "Line map file mapping lines to tests." },
            Prop { key: "tests", kind: Kind::Str, help: "Test names file (one per line) for {tests}." },
            Prop { key: "maxSelected", kind: Kind::Int, help: "Max test names per mutant. Default 30." },
            Prop { key: "confirmCount", kind: Kind::Int, help: "Run only if matching remaining mutant count." },
            Prop { key: "lowPriority", kind: Kind::Bool, help: LOW_PRIORITY_HELP },
            Prop { key: "worktree_root", kind: Kind::Str, help: WORKTREE_HELP },
            Prop { key: "targetDir", kind: Kind::Str, help: TARGET_DIR_HELP },
            Prop { key: "strict_skips", kind: Kind::Bool, help: STRICT_SKIPS_HELP },
            Prop { key: "waitSeconds", kind: Kind::Int, help: WAIT_HELP },
            Prop { key: "project_root", kind: Kind::Str, help: PROJECT_ROOT_HELP },
            Prop { key: "allow_home_root", kind: Kind::Bool, help: ALLOW_HOME_HELP },
            Prop { key: "verbose", kind: Kind::Bool, help: VERBOSE_HELP },
        ],
        required: &["patches", "out"],
    },
    ToolSpec {
        name: "mutate_tally",
        group: CORE,
        description: "Summarize a mutate_run out directory: tests that killed, survivors (gaps) with file:line, no coverage, table first. Safe while a run is still going. Deletes nothing. Writes: <out>/tally.json.",
        props: &[
            Prop { key: "out", kind: Kind::Str, help: "The mutate_run out directory." },
            Prop { key: "worktree_root", kind: Kind::Str, help: WORKTREE_READ_HELP },
            Prop { key: "project_root", kind: Kind::Str, help: PROJECT_ROOT_HELP },
            Prop { key: "allow_home_root", kind: Kind::Bool, help: ALLOW_HOME_HELP },
            Prop { key: "verbose", kind: Kind::Bool, help: VERBOSE_HELP },
        ],
        required: &["out"],
    },
    ToolSpec {
        name: "job_status",
        group: CORE,
        description: "Result of a job_id from a call that answered early: waits for the end and returns it. Call once; do not poll. waitSeconds 0 reads progress at once.",
        props: &[
            Prop { key: "job_id", kind: Kind::Str, help: "The job_id a call replied with." },
            Prop { key: "waitSeconds", kind: Kind::Int, help: "Leave out to wait for the end (up to 6 hours). 0 reads progress at once." },
        ],
        required: &["job_id"],
    },
    ToolSpec {
        name: "cancel_job",
        group: CORE,
        description: "Stop a job and every process it started, and remove its mutant trees. Results written so far stay.",
        props: &[Prop { key: "job_id", kind: Kind::Str, help: "The job_id to stop." }],
        required: &["job_id"],
    },
    ToolSpec {
        name: "schema",
        group: "diagnostics",
        description: "List the CLI commands, or give one command's flags and output fields.",
        props: &[
            Prop { key: "command", kind: Kind::Str, help: "Command name with dots, e.g. mutate.run. Omit to list." },
            Prop { key: "verbose", kind: Kind::Bool, help: VERBOSE_HELP },
        ],
        required: &[],
    },
    ToolSpec {
        name: "probatio",
        group: "cli",
        description: "Run any CLI command by argv, for commands with no tool of their own: ledger, golden, matrix, queue, check-kill, verify-change, mutate sealed, gap, guard, findings, status, seal. A job, like mutate_run.",
        props: &[
            Prop { key: "argv", kind: Kind::StrArray, help: "CLI words and flags, e.g. [\"matrix\",\"report\",\"--out\",\"dir\"]." },
            Prop { key: "waitSeconds", kind: Kind::Int, help: WAIT_HELP },
        ],
        required: &["argv"],
    },
];

fn spec(name: &str) -> Option<&'static ToolSpec> {
    TOOLS.iter().find(|tool| tool.name == name)
}

/// Where a switch came from. The operator's env var wins over the agent's `AGENTS.md` line, per key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Env,
    AgentsMd,
}

/// Which tools the server lists and accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Surface {
    enabled: Vec<&'static str>,
    /// The `disable` names and where they came from, for the message a disabled call returns.
    disabled_by: Vec<String>,
    disable_source: Option<Source>,
    tools_source: Option<Source>,
    /// One line per `AGENTS.md` line that was ignored.
    warnings: Vec<String>,
}

enum Refusal {
    Unknown(String),
    Core(String),
}

impl Surface {
    pub fn all() -> Surface {
        Surface {
            enabled: TOOLS.iter().map(|tool| tool.name).collect(),
            disabled_by: Vec::new(),
            disable_source: None,
            tools_source: None,
            warnings: Vec::new(),
        }
    }

    /// Env values only. An error is the one line the server prints before it exits 2.
    pub fn from_values(tools: Option<&str>, disable: Option<&str>) -> Result<Surface, String> {
        Surface::resolve(tools, disable, None)
    }

    /// `PROBATIO_TOOLS` and `PROBATIO_DISABLE` (env), then the `probatio:` lines of the first
    /// `agent-tools` block in `AGENTS.md`. A bad env value is an error. A bad file line is a warning,
    /// and that line is ignored.
    pub fn resolve(
        env_tools: Option<&str>,
        env_disable: Option<&str>,
        agents_md: Option<&str>,
    ) -> Result<Surface, String> {
        let env_tools = names_of(env_tools);
        let env_disable = names_of(env_disable);
        if let Some(names) = &env_tools {
            check(names, false).map_err(|refusal| env_message("PROBATIO_TOOLS", refusal))?;
        }
        if let Some(names) = &env_disable {
            check(names, true).map_err(|refusal| env_message("PROBATIO_DISABLE", refusal))?;
        }
        let mut warnings = Vec::new();
        let (mut file_tools, mut file_disable) = (None, None);
        for (key, names) in agent_tools_lines(agents_md.unwrap_or("")) {
            let checked = match key.as_str() {
                "tools" => check(&names, false),
                "disable" => check(&names, true),
                other => Err(Refusal::Unknown(other.to_string())),
            };
            match checked {
                Ok(()) if key == "tools" => file_tools = Some(names),
                Ok(()) => file_disable = Some(names),
                Err(Refusal::Unknown(name)) if key != "tools" && key != "disable" => warnings.push(format!(
                    "AGENTS.md agent-tools: unknown key \"{name}\" for probatio; use \"probatio: tools <groups>\" or \"probatio: disable <groups>\""
                )),
                Err(Refusal::Unknown(name)) => warnings.push(format!(
                    "AGENTS.md agent-tools: unknown group \"{name}\" for probatio; groups: {}",
                    GROUPS.join(", ")
                )),
                Err(Refusal::Core(what)) => warnings.push(format!(
                    "AGENTS.md agent-tools: {what} is always on for probatio; groups you can disable: {}",
                    optional_groups()
                )),
            }
        }
        let tools = env_tools
            .map(|names| (names, Source::Env))
            .or(file_tools.map(|names| (names, Source::AgentsMd)));
        let disable = env_disable
            .map(|names| (names, Source::Env))
            .or(file_disable.map(|names| (names, Source::AgentsMd)));
        let mut surface = Surface::all();
        surface.warnings = warnings;
        if let Some((names, source)) = tools {
            surface.tools_source = Some(source);
            if !names.iter().any(|name| name == "all") {
                surface.enabled = TOOLS
                    .iter()
                    .filter(|tool| {
                        tool.group == CORE
                            || names
                                .iter()
                                .any(|name| name == tool.group || name == tool.name)
                    })
                    .map(|tool| tool.name)
                    .collect();
            }
        }
        if let Some((names, source)) = disable {
            surface.disable_source = Some(source);
            surface.enabled.retain(|tool| {
                let group = spec(tool).map(|spec| spec.group).unwrap_or("");
                !names.iter().any(|name| name == tool || name == group)
            });
            surface.disabled_by = names;
        }
        Ok(surface)
    }

    pub fn is_enabled(&self, tool: &str) -> bool {
        self.enabled.contains(&tool)
    }

    pub fn enabled(&self) -> &[&'static str] {
        &self.enabled
    }

    fn disabled_message(&self, tool: &ToolSpec) -> String {
        if let Some(name) = self
            .disabled_by
            .iter()
            .find(|name| *name == tool.name || *name == tool.group)
        {
            return match self.disable_source {
                Some(Source::AgentsMd) => format!(
                    "tool \"{}\" is disabled (group \"{}\") by the probatio: disable line in AGENTS.md agent-tools; remove \"{name}\" from it to enable",
                    tool.name, tool.group
                ),
                _ => format!(
                    "tool \"{}\" is disabled (group \"{}\") by PROBATIO_DISABLE; remove \"{name}\" from it to enable",
                    tool.name, tool.group
                ),
            };
        }
        match self.tools_source {
            Some(Source::AgentsMd) => format!(
                "tool \"{}\" is disabled (group \"{}\") by the probatio: tools line in AGENTS.md agent-tools; add \"{}\" to it to enable",
                tool.name, tool.group, tool.group
            ),
            _ => format!(
                "tool \"{}\" is disabled (group \"{}\") by PROBATIO_TOOLS; add \"{}\" to it to enable",
                tool.name, tool.group, tool.group
            ),
        }
    }

    /// The groups that are on and off, and where to change them. One line.
    pub fn groups_line(&self) -> String {
        let (on, off): (Vec<&str>, Vec<&str>) = GROUPS.iter().partition(|group| {
            TOOLS
                .iter()
                .any(|tool| tool.group == **group && self.is_enabled(tool.name))
        });
        let off = if off.is_empty() {
            "none".to_string()
        } else {
            off.join(", ")
        };
        format!(
            "Tool groups on: {}. Off: {off}. Change them with a \"probatio: disable <groups>\" line in an agent-tools block in AGENTS.md.",
            on.join(", ")
        )
    }

    /// The `initialize` instructions: the workflow, any `AGENTS.md` warning, then the groups line.
    pub fn instructions(&self) -> String {
        let mut text = INSTRUCTIONS.to_string();
        for warning in &self.warnings {
            text.push('\n');
            text.push_str(warning);
        }
        text.push('\n');
        text.push_str(&self.groups_line());
        text
    }
}

fn check(names: &[String], disable: bool) -> Result<(), Refusal> {
    for name in names {
        if name == "all" && !disable {
            continue;
        }
        if !is_known(name) {
            return Err(Refusal::Unknown(name.clone()));
        }
        if disable && (name == CORE || spec(name).is_some_and(|tool| tool.group == CORE)) {
            let what = if name == CORE {
                "group \"core\"".to_string()
            } else {
                format!("tool \"{name}\" (group \"core\")")
            };
            return Err(Refusal::Core(what));
        }
    }
    Ok(())
}

fn env_message(var: &str, refusal: Refusal) -> String {
    match refusal {
        Refusal::Unknown(name) => unknown(var, &name),
        Refusal::Core(what) => {
            format!(
                "{var}: {what} is always on and cannot be disabled; groups you can disable: {}",
                optional_groups()
            )
        }
    }
}

fn optional_groups() -> String {
    GROUPS
        .iter()
        .filter(|group| **group != CORE)
        .copied()
        .collect::<Vec<_>>()
        .join(", ")
}

fn names_of(value: Option<&str>) -> Option<Vec<String>> {
    let value = value?;
    if value.trim().is_empty() {
        return None;
    }
    Some(split_names(value))
}

/// Commas or spaces, case and whitespace ignored.
fn split_names(value: &str) -> Vec<String> {
    value
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect()
}

/// The `probatio: <key> <names>` lines of the first fenced block whose info string is `agent-tools`.
/// `#` starts a comment. Lines for other tools are skipped.
fn agent_tools_lines(markdown: &str) -> Vec<(String, Vec<String>)> {
    let mut lines = Vec::new();
    let mut fence: Option<String> = None;
    let mut inside = false;
    for raw in markdown.lines() {
        let trimmed = raw.trim();
        if let Some(open) = &fence {
            if trimmed.starts_with(open.as_str())
                && trimmed
                    .trim_start_matches(open.chars().next().unwrap_or('`'))
                    .is_empty()
            {
                if inside {
                    break;
                }
                fence = None;
            } else if inside {
                let line = trimmed.split('#').next().unwrap_or("").trim();
                let Some((tool, rest)) = line.split_once(':') else {
                    continue;
                };
                if !tool.trim().eq_ignore_ascii_case("probatio") {
                    continue;
                }
                let rest = rest.trim();
                let (key, names) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                lines.push((key.trim().to_ascii_lowercase(), split_names(names)));
            }
            continue;
        }
        let ticks = trimmed
            .chars()
            .take_while(|ch| *ch == '`' || *ch == '~')
            .collect::<String>();
        if ticks.len() >= 3
            && ticks
                .chars()
                .all(|ch| ch == ticks.chars().next().unwrap_or('`'))
        {
            inside = trimmed[ticks.len()..].trim() == "agent-tools";
            fence = Some(ticks);
        }
    }
    lines
}

/// Restats `AGENTS.md` (or `GEMINI.md` fallback) in the server's working directory on each
/// request. Size and modified time are compared, so an unchanged file is never reread.
pub struct Watcher {
    primary: std::path::PathBuf,
    fallback: Option<std::path::PathBuf>,
    active: std::path::PathBuf,
    env_tools: Option<String>,
    env_disable: Option<String>,
    stamp: Option<(std::time::SystemTime, u64)>,
    surface: Surface,
}

impl Watcher {
    pub fn start(
        path: std::path::PathBuf,
        env_tools: Option<String>,
        env_disable: Option<String>,
    ) -> Result<Watcher, String> {
        let fallback = (path.file_name() == Some(std::ffi::OsStr::new("AGENTS.md")))
            .then(|| path.with_file_name("GEMINI.md"));
        let (active, stamp) = resolve_config_file(&path, fallback.as_deref());
        let text = stamp
            .as_ref()
            .and_then(|_| fs::read_to_string(&active).ok());
        let surface = Surface::resolve(
            env_tools.as_deref(),
            env_disable.as_deref(),
            text.as_deref(),
        )?;
        Ok(Watcher {
            primary: path,
            fallback,
            active,
            env_tools,
            env_disable,
            stamp,
            surface,
        })
    }

    pub fn surface(&self) -> &Surface {
        &self.surface
    }

    /// True when `AGENTS.md` (or `GEMINI.md` fallback) changed and the tool list changed with it.
    pub fn refresh(&mut self) -> bool {
        let (active, stamp) = resolve_config_file(&self.primary, self.fallback.as_deref());
        if active == self.active && stamp == self.stamp {
            return false;
        }
        self.active = active;
        self.stamp = stamp;
        let text = self
            .stamp
            .as_ref()
            .and_then(|_| fs::read_to_string(&self.active).ok());
        // The env values were checked at startup, so only the file can change the outcome here.
        let Ok(surface) = Surface::resolve(
            self.env_tools.as_deref(),
            self.env_disable.as_deref(),
            text.as_deref(),
        ) else {
            return false;
        };
        let changed = surface.enabled != self.surface.enabled;
        self.surface = surface;
        changed
    }
}

fn resolve_config_file(
    primary: &Path,
    fallback: Option<&Path>,
) -> (PathBuf, Option<(std::time::SystemTime, u64)>) {
    if let Some(stamp) = stamp_of(primary) {
        return (primary.to_path_buf(), Some(stamp));
    }
    if let Some(fb) = fallback {
        if let Some(stamp) = stamp_of(fb) {
            return (fb.to_path_buf(), Some(stamp));
        }
    }
    (primary.to_path_buf(), None)
}

fn stamp_of(path: &Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.modified().ok()?, meta.len()))
}

fn is_known(name: &str) -> bool {
    GROUPS.contains(&name) || spec(name).is_some()
}

fn unknown(var: &str, name: &str) -> String {
    let tools = TOOLS
        .iter()
        .map(|tool| tool.name)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{var}: unknown group \"{name}\"; groups: {}; tools: {tools}",
        GROUPS.join(", ")
    )
}

const LIST_CHANGED: &str = r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;

pub fn serve() -> i32 {
    crate::process::contain_descendants();
    let env = |key: &str| std::env::var(key).ok();
    let path = std::env::current_dir()
        .unwrap_or_default()
        .join("AGENTS.md");
    let mut watcher = match Watcher::start(path, env("PROBATIO_TOOLS"), env("PROBATIO_DISABLE")) {
        Ok(watcher) => watcher,
        Err(message) => {
            eprintln!("{message}");
            return 2;
        }
    };
    crate::jobs::prune_records();
    let jobs: Arc<jobs::Table> = Arc::new(jobs::Table::default());
    // Request id to job id, while that call is still waiting for its job.
    let waiting: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let write_lock = Arc::new(Mutex::new(()));
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut raw_buf = Vec::new();
    loop {
        raw_buf.clear();
        match read_bounded_line(
            &mut reader,
            &mut raw_buf,
            crate::mcp_guard::MAX_MCP_LINE_BYTES,
        ) {
            BoundedRead::Line => {}
            BoundedRead::Eof => break,
            BoundedRead::TooLong { message, prefix } => {
                let id = crate::mcp_guard::extract_oversized_id(&prefix);
                write_line(&write_lock, &error_line(id, -32600, &message));
                continue;
            }
        }
        if raw_buf.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let line = match std::str::from_utf8(&raw_buf) {
            Ok(text) => text,
            Err(_) => {
                write_line(
                    &write_lock,
                    &error_line(None, -32700, "parse error: input is not valid UTF-8"),
                );
                continue;
            }
        };
        let message = match json::parse(line) {
            Ok(val) => val,
            Err(err) => {
                write_line(
                    &write_lock,
                    &error_line(None, -32700, &format!("parse error: {err}")),
                );
                continue;
            }
        };
        if !matches!(message, Value::Object(_)) {
            let reason = if matches!(message, Value::Array(_)) {
                "invalid request: JSON-RPC batches are not supported"
            } else {
                "invalid request: request must be a JSON object"
            };
            write_line(&write_lock, &error_line(None, -32600, reason));
            continue;
        }
        if let Some(id) = message.get("id") {
            if !is_valid_jsonrpc_id(id) {
                write_line(
                    &write_lock,
                    &error_line(
                        None,
                        -32600,
                        "Invalid Request: id must be a string, number, or null",
                    ),
                );
                continue;
            }
        }
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if method == "notifications/cancelled" {
            if let Some(id) = message
                .get("params")
                .and_then(|params| params.get("requestId"))
            {
                cancel_waiting(&jobs, &waiting, id);
            }
            continue;
        }
        if message.get("id").is_none() || method.starts_with("notifications/") {
            continue;
        }
        // An agent may edit the agent-tools block mid-session. The client refetches on this notice.
        if watcher.refresh() && method != "initialize" {
            write_line(&write_lock, LIST_CHANGED);
        }
        if method == "tools/call" {
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            let params = message.get("params").cloned();
            let jobs = jobs.clone();
            let waiting = waiting.clone();
            let write_lock = write_lock.clone();
            let surface = watcher.surface().clone();
            thread::spawn(move || {
                let response = tools_call_live(&id, params.as_ref(), &jobs, &waiting, &surface);
                if !response.is_empty() {
                    write_line(&write_lock, &response);
                }
            });
            continue;
        }
        if let Some(response) = reply_message(&message, watcher.surface()) {
            write_line(&write_lock, &response);
        }
    }
    // The client closed stdin, which is how MCP shuts a server down. A job still running would
    // otherwise outlive the server and hold its mutant tree: each is stopped and its trees removed.
    jobs.stop_all();
    0
}

enum BoundedRead {
    Eof,
    Line,
    TooLong { message: String, prefix: Vec<u8> },
}

fn retain_oversized_prefix(buf: &mut Vec<u8>, extra: &[u8]) {
    let cap = crate::mcp_guard::OVERSIZED_ID_PREFIX_BYTES;
    let mut prefix = Vec::with_capacity(cap);
    let from_buf = buf.len().min(cap);
    prefix.extend_from_slice(&buf[..from_buf]);
    if prefix.len() < cap {
        let need = cap - prefix.len();
        prefix.extend_from_slice(&extra[..extra.len().min(need)]);
    }
    *buf = prefix;
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> BoundedRead {
    let mut too_big = false;
    loop {
        let chunk = match reader.fill_buf() {
            Ok(c) => c,
            Err(_) => return BoundedRead::Eof,
        };
        if chunk.is_empty() {
            if too_big || out.len() > max_bytes {
                if out.len() > crate::mcp_guard::OVERSIZED_ID_PREFIX_BYTES {
                    out.truncate(crate::mcp_guard::OVERSIZED_ID_PREFIX_BYTES);
                }
                return BoundedRead::TooLong {
                    message: format!("line longer than {max_bytes} bytes"),
                    prefix: std::mem::take(out),
                };
            }
            return if out.is_empty() {
                BoundedRead::Eof
            } else {
                BoundedRead::Line
            };
        }
        if let Some(nl_pos) = chunk.iter().position(|b| *b == b'\n') {
            let content = &chunk[..nl_pos];
            if !too_big {
                let has_cr = content.last() == Some(&b'\r')
                    || (content.is_empty() && out.last() == Some(&b'\r'));
                let effective_len = out.len() + content.len() - usize::from(has_cr);
                if effective_len > max_bytes {
                    too_big = true;
                    retain_oversized_prefix(out, content);
                } else {
                    out.extend_from_slice(content);
                    if has_cr {
                        out.pop();
                    }
                }
            }
            reader.consume(nl_pos + 1);
            if too_big {
                return BoundedRead::TooLong {
                    message: format!("line longer than {max_bytes} bytes"),
                    prefix: std::mem::take(out),
                };
            }
            return BoundedRead::Line;
        }
        let take = chunk.len();
        if !too_big {
            if out.len() + take > max_bytes + 1 {
                too_big = true;
                retain_oversized_prefix(out, chunk);
            } else {
                out.extend_from_slice(chunk);
            }
        }
        reader.consume(take);
    }
}

fn write_line(lock: &Mutex<()>, line: &str) {
    let _guard = lock.lock().unwrap_or_else(|poison| poison.into_inner());
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// The client gave up on a call that is still waiting for its job: the job stops too, with every
/// process under it, and its mutant trees are removed. A job whose call already answered with its
/// `job_id` is stopped with `cancel_job` instead.
fn cancel_waiting(jobs: &jobs::Table, waiting: &Mutex<HashMap<String, String>>, id: &Value) {
    let Some(key) = id_key(id) else { return };
    let job = waiting
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .remove(&key);
    if let Some(job) = job.and_then(|job| jobs.get(&job)) {
        job.cancel();
    }
}

fn tools_call_live(
    id: &Value,
    params: Option<&Value>,
    jobs: &Arc<jobs::Table>,
    waiting: &Mutex<HashMap<String, String>>,
    surface: &Surface,
) -> String {
    let name = params
        .and_then(|params| params.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if name == "job_status" || name == "cancel_job" {
        return match job_call(name, params, jobs, surface) {
            Ok(result) => result_line(id, result),
            Err(message) => tool_error(id, &message),
        };
    }
    let (argv, note) = match argv_of_call(params, surface) {
        Ok(found) => found,
        Err(message) => return tool_error(id, &message),
    };
    let wait = jobs::clamp_wait(wait_of(params), jobs::DEFAULT_CALL_WAIT);
    let exe = std::env::current_exe().unwrap_or_else(|_| Path::new("probatio").to_path_buf());
    let mut command = Command::new(exe);
    command.args(&argv);
    if let Some(dir) = child_dir(&argv) {
        command.current_dir(dir);
    }
    // The child stops its suites and exits if this server dies (Unix; Windows uses the job object).
    command.env(crate::process::PARENT_ENV, std::process::id().to_string());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let job = match jobs.start(name, command, watch_of(&argv), note) {
        Ok(job) => job,
        Err(message) => return error_line(Some(id.clone()), -32000, &message),
    };
    let key = id_key(id);
    if let Some(key) = &key {
        waiting
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(key.clone(), job.id.clone());
    }
    job.wait(wait);
    if let Some(key) = &key {
        if waiting
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(key)
            .is_none()
        {
            // The client cancelled this request: it expects no answer.
            return String::new();
        }
    }
    let verbose = params
        .and_then(|p| p.get("arguments"))
        .and_then(|a| a.get("verbose"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    result_line(id, compact_mcp_reply(job.reply(), verbose))
}

fn compact_mcp_reply(reply: Value, verbose: bool) -> Value {
    if verbose {
        return reply;
    }
    let total_len: usize = reply
        .get("content")
        .and_then(|v| match v {
            Value::Array(items) => Some(items.as_slice()),
            _ => None,
        })
        .map(|items| {
            items
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .map(str::len)
                .sum()
        })
        .unwrap_or(0);
    if total_len <= 4096 {
        return reply;
    }
    let Value::Object(entries) = reply else {
        return reply;
    };
    let mut out = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        if k == "content" {
            if let Value::Array(items) = v {
                let per_cap = (3840 / items.len().max(1)).max(512);
                let shaped: Vec<Value> = items
                    .into_iter()
                    .map(|block| {
                        let Some(txt) = block.get("text").and_then(Value::as_str) else {
                            return block;
                        };
                        if txt.len() <= per_cap {
                            return block;
                        }
                        let compacted = if txt.trim_start().starts_with('{') {
                            match json::parse(txt) {
                                Ok(parsed) => json::stringify_compact(
                                    &crate::conventions::compact_value(parsed, false, per_cap),
                                ),
                                Err(_) => crate::conventions::compact_text(txt, false, per_cap),
                            }
                        } else {
                            crate::conventions::compact_text(txt, false, per_cap)
                        };
                        text_block(&compacted)
                    })
                    .collect();
                out.push((k, Value::Array(shaped)));
                continue;
            }
        }
        out.push((k, v));
    }
    Value::Object(out)
}

/// `job_status` and `cancel_job`.
fn job_call(
    name: &str,
    params: Option<&Value>,
    jobs: &jobs::Table,
    surface: &Surface,
) -> Result<Value, String> {
    let tool = spec(name).ok_or_else(|| format!("unknown tool \"{name}\""))?;
    if !surface.is_enabled(name) {
        return Err(surface.disabled_message(tool));
    }
    let args = match params.and_then(|params| params.get("arguments")) {
        None | Some(Value::Null) => Value::object(vec![]),
        Some(value @ Value::Object(_)) => value.clone(),
        Some(_) => return Err(format!("{name}: arguments must be an object")),
    };
    let checked = check_args(tool, &args)?;
    let job_id = checked
        .iter()
        .find_map(|(key, arg)| match (key, arg) {
            (&"job_id", Arg::Str(text)) => Some(text.trim().to_string()),
            _ => None,
        })
        .unwrap_or_default();
    let wait = checked.iter().find_map(|(key, arg)| match (key, arg) {
        (&"waitSeconds", Arg::Int(value)) => Some(*value),
        _ => None,
    });
    let Some(job) = jobs.get(&job_id) else {
        if let Some(result) = jobs::from_record(&job_id) {
            return Ok(result);
        }
        return Ok(jobs::not_found(&job_id, &jobs.known()));
    };
    if name == "cancel_job" {
        // A job that already ended is left as it is; the reply says how it ended.
        job.cancel();
        return Ok(job.reply());
    }
    job.wait(jobs::clamp_wait(wait, jobs::DEFAULT_STATUS_WAIT));
    Ok(job.reply())
}

fn wait_of(params: Option<&Value>) -> Option<i64> {
    params
        .and_then(|params| params.get("arguments"))
        .and_then(|args| args.get("waitSeconds"))
        .and_then(|value| match value {
            Value::String(text) => text.trim().parse::<i64>().ok(),
            other => other.as_int(),
        })
}

/// Read a flag value from `argv` in either `--flag=value` or `--flag value` form (last wins).
fn argv_flag_value<'a>(argv: &'a [String], name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=");
    let mut found = None;
    let mut index = 0;
    while index < argv.len() {
        if let Some(value) = argv[index].strip_prefix(&prefix) {
            found = Some(value);
            index += 1;
        } else if argv[index] == name {
            if let Some(next) = argv.get(index + 1).filter(|next| !next.starts_with("--")) {
                found = Some(next.as_str());
                index += 2;
            } else {
                index += 1;
            }
        } else {
            index += 1;
        }
    }
    found
}

/// Where a job's progress is read: `--patches` and `--out` of a run, or a diff's out directory.
fn watch_of(argv: &[String]) -> jobs::Watch {
    let flag = |name: &str| argv_flag_value(argv, name).map(std::path::PathBuf::from);
    let package = flag("--package");
    let source = package
        .as_ref()
        .map(|package| crate::worktree::toplevel(package).unwrap_or_else(|| package.clone()));
    let diff = argv.first().map(String::as_str) == Some("mutate")
        && argv.get(1).map(String::as_str) == Some("diff");
    let run = argv.first().map(String::as_str) == Some("mutate")
        && matches!(argv.get(1).map(String::as_str), Some("run" | "sealed"));
    let faults = argv.first().map(String::as_str) == Some("mutate")
        && argv.get(1).map(String::as_str) == Some("patch")
        && argv.iter().any(|word| word.starts_with("--faults"));
    if faults {
        // `<out>/mutants.json` lists the faults; results land in `<out>/run/results`.
        let out = flag("--out");
        return jobs::Watch {
            patches: out.clone(),
            out: out.map(|out| out.join("run")),
            source,
            since: Some(std::time::SystemTime::now()),
        };
    }
    if diff {
        let out = flag("--out");
        // Results of the call before are still there until the command clears them.
        let since = Some(std::time::SystemTime::now());
        return jobs::Watch {
            patches: out.as_ref().map(|out| out.join("generate").join("mutants")),
            out: out.map(|out| out.join("run")),
            source,
            since,
        };
    }
    if run {
        return jobs::Watch {
            patches: flag("--patches"),
            out: flag("--out"),
            source,
            since: None,
        };
    }
    jobs::Watch {
        patches: None,
        out: None,
        source,
        since: None,
    }
}

/// Every method except `tools/call`, which `serve` runs on its own thread.
pub fn reply_message(message: &Value, surface: &Surface) -> Option<String> {
    if let Some(id) = message.get("id") {
        if !is_valid_jsonrpc_id(id) {
            return Some(error_line(
                None,
                -32600,
                "Invalid Request: id must be a string, number, or null",
            ));
        }
    }
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    if method.starts_with("notifications/") {
        return None;
    }
    let id = message.get("id").cloned()?;
    let result = match method {
        "initialize" => initialize(message.get("params"), surface),
        "ping" => Value::object(vec![]),
        "tools/list" => Value::object(vec![("tools", Value::Array(tools(surface)))]),
        _ => {
            return Some(error_line(
                Some(id),
                -32601,
                &format!("method not found: {method}"),
            ))
        }
    };
    Some(result_line(&id, result))
}

fn initialize(params: Option<&Value>, surface: &Surface) -> Value {
    let requested = params
        .and_then(|params| params.get("protocolVersion"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let version = if PROTOCOLS.contains(&requested) {
        requested
    } else {
        PROTOCOLS[0]
    };
    let instructions = surface.instructions();
    Value::object(vec![
        ("protocolVersion", Value::String(version.to_string())),
        (
            "capabilities",
            Value::object(vec![(
                "tools",
                Value::object(vec![("listChanged", Value::Bool(true))]),
            )]),
        ),
        (
            "serverInfo",
            Value::object(vec![
                ("name", Value::String("probatio".into())),
                ("version", Value::String(env!("CARGO_PKG_VERSION").into())),
            ]),
        ),
        ("instructions", Value::String(instructions)),
    ])
}

pub fn tools(surface: &Surface) -> Vec<Value> {
    TOOLS
        .iter()
        .filter(|tool| surface.is_enabled(tool.name))
        .map(tool_value)
        .collect()
}

fn tool_value(tool: &ToolSpec) -> Value {
    let properties = Value::Object(
        tool.props
            .iter()
            .map(|prop| {
                let mut fields = vec![("type", Value::String(prop.kind.json_type().into()))];
                if prop.kind == Kind::StrArray {
                    fields.push((
                        "items",
                        Value::object(vec![("type", Value::String("string".into()))]),
                    ));
                }
                if prop.kind == Kind::Faults {
                    fields.push(("items", fault_item()));
                }
                fields.push(("description", Value::String(prop.help.into())));
                (prop.key.to_string(), Value::object(fields))
            })
            .collect(),
    );
    let mut fields = vec![
        ("name", Value::String(tool.name.into())),
        ("description", Value::String(tool.description.into())),
        (
            "inputSchema",
            Value::object(vec![
                ("type", Value::String("object".into())),
                ("properties", properties),
                (
                    "required",
                    Value::Array(
                        tool.required
                            .iter()
                            .map(|key| Value::String((*key).into()))
                            .collect(),
                    ),
                ),
                ("additionalProperties", Value::Bool(false)),
            ]),
        ),
    ];
    fields.push(("annotations", annotations(tool.name)));
    Value::object(fields)
}

/// What a host reads before it lets an agent call the tool: whether it changes anything
/// (`readOnlyHint`; the read-only ones write at most Probatio's own rebuildable files), whether it
/// can destroy work (none can: the package is never edited and `targetDir` is only read).
fn annotations(name: &str) -> Value {
    let read_only = READ_ONLY.contains(&name);
    let mut notes = vec![("readOnlyHint", Value::Bool(read_only))];
    if !read_only {
        notes.push(("destructiveHint", Value::Bool(false)));
    }
    Value::object(notes)
}

/// The schema of one `faults` item.
fn fault_item() -> Value {
    let typed = |kind: &str| Value::object(vec![("type", Value::String(kind.into()))]);
    Value::object(vec![
        ("type", Value::String("object".into())),
        (
            "properties",
            Value::object(vec![
                ("file", typed("string")),
                ("line", typed("integer")),
                ("replacement", typed("string")),
                (
                    "tests",
                    Value::object(vec![
                        ("type", Value::String("array".into())),
                        ("items", typed("string")),
                    ]),
                ),
                ("expect", typed("string")),
            ]),
        ),
        (
            "required",
            Value::Array(
                ["file", "line", "replacement"]
                    .iter()
                    .map(|key| Value::String((*key).into()))
                    .collect(),
            ),
        ),
    ])
}

/// `faults` as the array it is, or as its JSON text: either way an array of objects.
fn fault_list(value: &Value) -> Option<String> {
    let parsed;
    let list = match value {
        Value::String(text) if text.trim_start().starts_with('[') => {
            parsed = json::parse(text.trim()).ok()?;
            &parsed
        }
        other => other,
    };
    match list {
        Value::Array(items)
            if !items.is_empty() && items.iter().all(|item| matches!(item, Value::Object(_))) =>
        {
            Some(json::stringify_compact(list))
        }
        _ => None,
    }
}

fn text_block(text: &str) -> Value {
    Value::object(vec![
        ("type", Value::String("text".into())),
        ("text", Value::String(text.into())),
    ])
}

/// The CLI argv for one tool call, after the arguments are checked against the tool's schema.
/// Each refusal names the tool, the argument, and what is expected.
pub fn argv_of_call(
    params: Option<&Value>,
    surface: &Surface,
) -> Result<(Vec<String>, Option<String>), String> {
    argv_of_call_in(
        params,
        surface,
        &std::env::current_dir().unwrap_or_default(),
    )
}

/// `argv_of_call` with the working directory a missing `package` defaults from.
fn argv_of_call_in(
    params: Option<&Value>,
    surface: &Surface,
    cwd: &Path,
) -> Result<(Vec<String>, Option<String>), String> {
    let Some(params) = params else {
        return Err("tools/call needs params with name and arguments".into());
    };
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err("tools/call needs a tool name".into());
    };
    let Some(tool) = spec(name) else {
        let names = TOOLS
            .iter()
            .filter(|tool| surface.is_enabled(tool.name))
            .map(|tool| tool.name)
            .collect::<Vec<_>>();
        return Err(format!(
            "unknown tool \"{name}\"; tools: {}",
            names.join(", ")
        ));
    };
    if !surface.is_enabled(tool.name) {
        return Err(surface.disabled_message(tool));
    }
    let args = match params.get("arguments") {
        None | Some(Value::Null) => Value::object(vec![]),
        Some(value @ Value::Object(_)) => value.clone(),
        Some(_) => return Err(format!("{name}: arguments must be an object")),
    };
    let mut checked = check_args(tool, &args)?;
    let named = |key: &str| checked.iter().any(|(have, _)| *have == key);
    if !named("worktree_root") && !named("package") {
        // Faults named by absolute paths in a lane: that lane, as if worktree_root named it.
        let lane = checked.iter().find_map(|(key, arg)| match (key, arg) {
            (&"faults", Arg::Str(text)) => crate::commands::lane_of_faults(text, cwd),
            _ => None,
        });
        if let Some(lane) = lane {
            checked.push(("worktree_root", Arg::Str(lane.display().to_string())));
        }
    }
    let allow_home = checked
        .iter()
        .any(|(k, arg)| *k == "allow_home_root" && matches!(arg, Arg::Bool(true)));
    let root = in_worktree(tool, &mut checked, cwd)?;
    let cwd = root.as_deref().unwrap_or(cwd);
    let mut explicit_project_root: Option<PathBuf> = None;
    if let Some(pr) = checked.iter().find_map(|(k, arg)| match (k, arg) {
        (&"project_root", Arg::Str(text)) => Some(text.clone()),
        _ => None,
    }) {
        let resolved = crate::conventions::resolve_project_root(Path::new(&pr), allow_home, true)?;
        explicit_project_root = Some(resolved.clone());
        if tool.props.iter().any(|prop| prop.key == "package")
            && !checked.iter().any(|(key, _)| *key == "package")
        {
            checked.insert(0, ("package", Arg::Str(resolved.display().to_string())));
        }
    }
    if let Some(pkg) = checked.iter().find_map(|(k, arg)| match (k, arg) {
        (&"package", Arg::Str(text)) => Some(text.clone()),
        _ => None,
    }) {
        crate::mcp_guard::check_lexical_path_safety(&pkg, &format!("{}: \"package\"", tool.name))?;
        crate::conventions::guard_not_home_or_root(Path::new(&pkg), allow_home)?;
    }
    if tool.props.iter().any(|prop| prop.key == "package")
        && !checked.iter().any(|(key, _)| *key == "package")
    {
        crate::conventions::guard_not_home_or_root(cwd, allow_home)?;
        let Some(root) = crate::worktree::default_package(cwd) else {
            return Err(format!(
                "{}: no \"package\" given, and the working directory {} is not in a git checkout; pass package, the project directory",
                tool.name,
                cwd.display()
            ));
        };
        crate::conventions::guard_not_home_or_root(&root, allow_home)?;
        // First, where a caller's package would usually be, so the argv reads the same either way.
        checked.insert(0, ("package", Arg::Str(root.display().to_string())));
    }
    // Confine all MCP file/directory arguments to `project_root` / `worktree_root` / repo root
    // BEFORE `build_argv` can touch the filesystem (e.g. creating `lines.json` or spawning CLI).
    if tool.name == "probatio" {
        if let Some(Arg::List(words)) = checked.iter().find(|(k, _)| *k == "argv").map(|(_, a)| a) {
            crate::mcp_guard::confine_raw_argv(words, cwd)?;
        }
    } else {
        let pkg_str = checked.iter().find_map(|(k, arg)| match (k, arg) {
            (&"package", Arg::Str(text)) => Some(text.as_str()),
            _ => None,
        });
        let confine_base = if let Some(pr) = &explicit_project_root {
            pr.clone()
        } else if let Some(wt) = &root {
            wt.clone()
        } else if let Some(pkg) = pkg_str.filter(|p| Path::new(p).is_dir()) {
            let p = Path::new(pkg);
            crate::worktree::toplevel(p).unwrap_or_else(|| p.to_path_buf())
        } else {
            crate::worktree::toplevel(cwd).unwrap_or_else(|| cwd.to_path_buf())
        };
        let canon_root = crate::mcp_guard::canonical_root(&confine_base);
        if let (Some(wt), Some(pkg)) = (&root, pkg_str) {
            let label = format!("{}: \"package\"", tool.name);
            if crate::mcp_guard::check_path_confined(
                pkg,
                cwd,
                &crate::mcp_guard::canonical_root(wt),
                &label,
            )
            .is_err()
            {
                return Err(format!(
                    "--package {pkg} is outside --worktree-root {}. Nothing ran.",
                    wt.display()
                ));
            }
        }
        for (key, arg) in &checked {
            let Arg::Str(val) = arg else { continue };
            let label = format!("{}: \"{key}\"", tool.name);
            match *key {
                "package" if explicit_project_root.is_some() => {
                    crate::mcp_guard::check_path_confined(val, cwd, &canon_root, &label)?;
                }
                "worktree_root" => {
                    crate::mcp_guard::check_lexical_path_safety(val, &label)?;
                    crate::conventions::guard_not_home_or_root(Path::new(val), allow_home)?;
                    if explicit_project_root.is_some() {
                        crate::mcp_guard::check_path_confined(val, cwd, &canon_root, &label)?;
                    }
                }
                "out" | "patches" | "lineMap" => {
                    crate::mcp_guard::check_path_confined(val, cwd, &canon_root, &label)?;
                }
                "tests" if tool.name == "mutate_run" => {
                    crate::mcp_guard::check_path_confined(val, cwd, &canon_root, &label)?;
                }
                "patch" if !crate::mcp_guard::looks_like_inline_diff(val) => {
                    crate::mcp_guard::check_path_confined(val, cwd, &canon_root, &label)?;
                }
                "faults" if !crate::mcp_guard::looks_like_inline_json(val) => {
                    crate::mcp_guard::check_path_confined(val, cwd, &canon_root, &label)?;
                }
                "targetDir" => {
                    crate::mcp_guard::check_target_dir_confined(val, cwd, &canon_root, &label)?;
                }
                _ => {}
            }
        }
        if tool.name == "mutate_diff" {
            let tests: Vec<String> = checked
                .iter()
                .find_map(|(k, arg)| match (k, arg) {
                    (&"tests_from_chisel", Arg::List(items)) => Some(items.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let impact = checked.iter().find_map(|(k, arg)| match (k, arg) {
                (&"chisel_impact_json", Arg::Str(text)) => Some(text.as_str()),
                _ => None,
            });
            crate::chisel_chain::validate_mcp_selection_args(&canon_root, &tests, impact)?;
        }
    }
    build_argv(tool, &checked)
}

/// Arguments that name a path. With `worktree_root` a relative one is read from the worktree.
const PATH_ARGS: &[&str] = &["package", "out", "patches", "lineMap", "targetDir"];

/// `worktree_root`: the lane's worktree, made absolute from the server's folder. Every relative
/// path argument is made absolute from it, so the default package, the default out, a job's
/// progress, and the CLI child (which also moves into it) all read the lane, never the checkout
/// the server runs in. `None` when the call does not name one.
fn in_worktree(
    tool: &ToolSpec,
    checked: &mut [(&'static str, Arg)],
    cwd: &Path,
) -> Result<Option<PathBuf>, String> {
    let Some(given) = checked.iter().find_map(|(key, arg)| match (key, arg) {
        (&"worktree_root", Arg::Str(text)) => Some(text.trim().to_string()),
        _ => None,
    }) else {
        return Ok(None);
    };
    crate::mcp_guard::check_lexical_path_safety(
        &given,
        &format!("{}: \"worktree_root\"", tool.name),
    )?;
    let given_path = PathBuf::from(&given);
    let root = if given_path.is_absolute() {
        given_path
    } else {
        cwd.join(given_path)
    };
    if let Ok(meta) = fs::symlink_metadata(&root) {
        if crate::safe_io::is_symlink_or_reparse(&meta) {
            return Err(format!(
                "{}: \"worktree_root\" {} is a symlink or reparse point, which is refused",
                tool.name,
                root.display()
            ));
        }
    }
    let root = crate::slots::resolved(&root);
    if !root.is_dir() {
        return Err(format!(
            "{}: \"worktree_root\" {} is not a folder; pass the lane's worktree (git worktree list names it)",
            tool.name,
            root.display()
        ));
    }
    let tests_is_path = tool.name == "mutate_run";
    for (key, arg) in checked.iter_mut() {
        let Arg::Str(value) = arg else { continue };
        if *key == "worktree_root" {
            *value = root.display().to_string();
        } else if PATH_ARGS.contains(key) || tests_is_path && *key == "tests" {
            let path = Path::new(value.as_str());
            if !path.is_absolute() {
                *value = crate::slots::resolved(&root.join(path))
                    .display()
                    .to_string();
            }
        }
    }
    Ok(Some(root))
}

/// The folder a job's CLI child starts in: the `--worktree-root` it is given, else the server's.
fn child_dir(argv: &[String]) -> Option<PathBuf> {
    argv_flag_value(argv, "--worktree-root").map(PathBuf::from)
}

enum Arg {
    Str(String),
    Int(i64),
    Bool(bool),
    List(Vec<String>),
}

fn check_args(tool: &ToolSpec, args: &Value) -> Result<Vec<(&'static str, Arg)>, String> {
    let Value::Object(entries) = args else {
        return Ok(Vec::new());
    };
    let expected = || {
        tool.props
            .iter()
            .map(|prop| prop.key)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut checked = Vec::new();
    for (key, value) in entries {
        let Some(prop) = tool.props.iter().find(|prop| prop.key == key) else {
            return Err(format!(
                "{}: unknown argument \"{key}\"; arguments: {}",
                tool.name,
                expected()
            ));
        };
        if matches!(value, Value::Null) {
            continue;
        }
        let arg = match (prop.kind, value) {
            (Kind::Str, Value::String(text)) if !text.trim().is_empty() => Arg::Str(text.clone()),
            (Kind::Str, Value::String(_)) => {
                return Err(format!("{}: \"{key}\" is empty; {}", tool.name, prop.help));
            }
            (Kind::Int, value) if crate::mcp_guard::parse_strict_nonneg_i64(value).is_some() => {
                Arg::Int(crate::mcp_guard::parse_strict_nonneg_i64(value).unwrap())
            }
            (Kind::Bool, Value::Bool(flag)) => Arg::Bool(*flag),
            (Kind::Bool, Value::String(text)) if text == "true" || text == "false" => {
                Arg::Bool(text == "true")
            }
            (Kind::StrArray, Value::Array(items))
                if items.iter().all(|item| item.as_str().is_some()) =>
            {
                Arg::List(
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                )
            }
            (Kind::Faults, value) if fault_list(value).is_some() => {
                Arg::Str(fault_list(value).unwrap_or_default())
            }
            (Kind::JsonOrStr, Value::String(text)) if !text.trim().is_empty() => {
                Arg::Str(text.clone())
            }
            (Kind::JsonOrStr, value @ (Value::Object(_) | Value::Array(_))) => {
                Arg::Str(json::stringify_compact(value))
            }
            // Some clients send an array as its JSON text: "[\"a\",\"b\"]". That reads one way only.
            (Kind::StrArray, Value::String(text)) if string_list(text).is_some() => {
                Arg::List(string_list(text).unwrap_or_default())
            }
            (kind, other) => {
                let (wanted, fix) = match kind {
                    Kind::Int => ("a non-negative integer", "send a number such as 590"),
                    Kind::Bool => ("true or false", "send true or false without quotes"),
                    Kind::StrArray => {
                        ("an array of strings", "send a JSON array such as [\"src\"]")
                    }
                    Kind::Faults => (
                        "a non-empty array of fault objects",
                        "send [{\"file\":\"src/a.rs\",\"line\":25,\"replacement\":\"new text\"}]",
                    ),
                    Kind::Str | Kind::JsonOrStr => ("a string", "send it in quotes"),
                };
                return Err(format!(
                    "{}: \"{key}\" must be {wanted}, got {}; {fix}",
                    tool.name,
                    short(other)
                ));
            }
        };
        checked.push((prop.key, arg));
    }
    for key in tool.required {
        if !checked.iter().any(|(have, _)| have == key) {
            let help = tool
                .props
                .iter()
                .find(|prop| prop.key == *key)
                .map(|prop| prop.help)
                .unwrap_or("");
            return Err(format!(
                "{}: missing required argument \"{key}\" ({help})",
                tool.name
            ));
        }
    }
    Ok(checked)
}

/// A JSON array of strings sent as text. Anything else is None.
fn string_list(text: &str) -> Option<Vec<String>> {
    let trimmed = text.trim();
    if !trimmed.starts_with('[') {
        return None;
    }
    match json::parse(trimmed).ok()? {
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => None,
    }
}

fn short(value: &Value) -> String {
    let text = json::stringify_compact(value);
    if text.chars().count() > 40 {
        format!("{}...", text.chars().take(40).collect::<String>())
    } else {
        text
    }
}

fn build_argv(
    tool: &ToolSpec,
    args: &[(&'static str, Arg)],
) -> Result<(Vec<String>, Option<String>), String> {
    let get = |key: &str| {
        args.iter()
            .find(|(have, _)| *have == key)
            .map(|(_, arg)| arg)
    };
    let text = |key: &str| match get(key) {
        Some(Arg::Str(value)) => Some(value.clone()),
        _ => None,
    };
    let mut argv: Vec<String> = match tool.name {
        "probatio" => match get("argv") {
            Some(Arg::List(words)) => return Ok((words.clone(), None)),
            _ => return Err("probatio: missing required argument \"argv\"".into()),
        },
        "schema" => {
            let mut argv = vec!["schema".to_string()];
            argv.extend(text("command"));
            if matches!(get("verbose"), Some(Arg::Bool(true))) {
                argv.push("--verbose".into());
            }
            return Ok((argv, None));
        }
        "mutate_diff" => vec!["mutate".into(), "diff".into()],
        "mutate_patch" | "seed_faults" => vec!["mutate".into(), "patch".into()],
        "mutate_generate" => vec!["mutate".into(), "generate".into()],
        "mutate_run" => vec!["mutate".into(), "run".into()],
        "mutate_tally" => vec!["mutate".into(), "tally".into()],
        other => return Err(format!("unknown tool \"{other}\"")),
    };
    if tool.name == "mutate_patch" && get("patch").is_some() == get("faults").is_some() {
        let got = if get("patch").is_some() {
            "both"
        } else {
            "neither"
        };
        return Err(format!(
            "mutate_patch: pass exactly one of \"patch\" (a unified diff) or \"faults\" (a list of faults: file, line, replacement); got {got}"
        ));
    }
    let mut note = None;
    for (key, arg) in args {
        match (*key, arg) {
            ("serial", Arg::Bool(flag)) if tool.name == "mutate_diff" => {
                if *flag {
                    argv.push("--serial".into());
                }
            }
            ("lineMap", Arg::Str(value)) if tool.name == "mutate_diff" => {
                argv.push(format!("--line-map={value}"));
            }
            ("paths", Arg::List(paths)) => {
                for path in paths {
                    argv.push(format!("--path={path}"));
                }
            }
            ("first", Arg::List(places)) => {
                for place in places {
                    argv.push(format!("--first={place}"));
                }
            }
            ("serial" | "lineMap" | "waitSeconds", _) => {}
            ("confirm", Arg::Bool(flag)) => {
                if !flag {
                    argv.push("--no-confirm".into());
                }
            }
            (
                "includeTests" | "continue" | "estimate" | "lowPriority" | "reverse",
                Arg::Bool(flag),
            ) => {
                if *flag {
                    argv.push(format!("--{}", kebab(key)));
                }
            }
            ("check_suppressions", Arg::Bool(flag)) => {
                if *flag {
                    argv.push("--check-suppressions".into());
                }
            }
            ("strict_skips", Arg::Bool(flag)) => {
                if *flag {
                    argv.push("--strict-skips".into());
                }
            }
            ("allow_home_root", Arg::Bool(flag)) => {
                if *flag {
                    argv.push("--allow-home-root".into());
                }
            }
            ("verbose", Arg::Bool(flag)) => {
                if *flag {
                    argv.push("--verbose".into());
                }
            }
            ("project_root", Arg::Str(value)) => {
                argv.push(format!("--project-root={value}"));
            }
            ("tests_from_chisel", Arg::List(names)) => {
                for name in names {
                    argv.push(format!("--chisel-tests={name}"));
                }
            }
            ("chisel_impact_json", Arg::Str(value)) => {
                argv.push(format!("--chisel-impact-json={value}"));
            }
            // Emit every value-taking flag as a single `--flag=value` token so a value starting
            // with `--` (such as a diff `---` or an adversarial `--since`) can never be parsed as
            // a separate CLI flag.
            ("patch", Arg::Str(value)) => argv.push(format!("--patch={value}")),
            ("faults", Arg::Str(value)) => argv.push(format!("--faults={value}")),
            ("worktree_root", Arg::Str(value)) => {
                argv.push(format!("--worktree-root={value}"));
            }
            ("tests", Arg::List(names)) => {
                for name in names {
                    argv.push(format!("--tests={name}"));
                }
            }
            (key, Arg::Str(value)) => {
                argv.push(format!("--{}={value}", kebab(key)));
            }
            (key, Arg::Int(value)) => {
                argv.push(format!("--{}={value}", kebab(key)));
            }
            _ => {}
        }
    }
    if tool.name == "mutate_diff" && get("out").is_none() {
        // Named here, not left to the command, so a job's progress can be read from it.
        if let Some(package) = text("package") {
            argv.push(format!(
                "--out={}",
                crate::diffscope::default_diff_out(Path::new(&package)).display()
            ));
        }
    }
    if matches!(tool.name, "mutate_patch" | "seed_faults") && get("faults").is_some() {
        // Named here, so a job's progress can be read from it.
        if let Some(package) = text("package") {
            argv.push(format!(
                "--out={}",
                crate::diffscope::default_faults_out(Path::new(&package)).display()
            ));
        }
    }
    if tool.name == "mutate_run" {
        let serial = matches!(get("serial"), Some(Arg::Bool(true)));
        if let Some(path) = line_map(text("lineMap"), serial, text("out").as_deref())? {
            argv.push(format!("--line-map={path}"));
            note = Some(format!("line map: {path}"));
        }
    }
    Ok((argv, note))
}

/// `maxMutants` to `max-mutants`.
fn kebab(key: &str) -> String {
    let mut out = String::new();
    for ch in key.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// `serial` with no `lineMap` writes `<out>/lines.json`. An explicit path is used as given.
fn line_map(
    explicit: Option<String>,
    serial: bool,
    out: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(path) = explicit {
        return Ok(Some(path));
    }
    if !serial {
        return Ok(None);
    }
    let Some(out) = out else {
        return Err("mutate_run: serial needs out, so the line map has a directory".into());
    };
    let path = Path::new(out).join("lines.json");
    crate::safe_io::refuse_symlink_output(&path)?;
    fs::create_dir_all(out)
        .map_err(|error| format!("mutate_run: out {out} could not be created: {error}"))?;
    let existing = fs::read_to_string(&path).unwrap_or_default();
    if existing.trim().is_empty() {
        crate::safe_io::atomic_write_no_symlink(&path, LINE_MAP_BODY)?;
    }
    Ok(Some(path.display().to_string()))
}

/// JSON-RPC 2.0 §4.1: `id`, when present, MUST be a String, finite Number, or Null
/// (never an Object, Array, or Boolean).
fn is_valid_jsonrpc_id(id: &Value) -> bool {
    match id {
        Value::String(_) | Value::Int(_) | Value::Null => true,
        Value::Float(number) => number.is_finite(),
        Value::Bool(_) | Value::Array(_) | Value::Object(_) => false,
    }
}

fn id_key(id: &Value) -> Option<String> {
    match id {
        Value::String(text) => Some(text.clone()),
        Value::Int(number) => Some(number.to_string()),
        _ => None,
    }
}

fn tool_error(id: &Value, message: &str) -> String {
    result_line(
        id,
        Value::object(vec![
            ("content", Value::Array(vec![text_block(message)])),
            ("isError", Value::Bool(true)),
        ]),
    )
}

fn result_line(id: &Value, result: Value) -> String {
    json::stringify_compact(&Value::object(vec![
        ("jsonrpc", Value::String("2.0".into())),
        ("id", id.clone()),
        ("result", result),
    ]))
}

fn error_line(id: Option<Value>, code: i64, message: &str) -> String {
    json::stringify_compact(&Value::object(vec![
        ("jsonrpc", Value::String("2.0".into())),
        ("id", id.unwrap_or(Value::Null)),
        (
            "error",
            Value::object(vec![
                ("code", Value::Int(code)),
                ("message", Value::String(message.into())),
            ]),
        ),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, arguments: &str) -> Value {
        json::parse(&format!(r#"{{"name":"{name}","arguments":{arguments}}}"#)).unwrap()
    }

    fn names(surface: &Surface) -> Vec<String> {
        tools(surface)
            .iter()
            .filter_map(|tool| tool.get("name").and_then(Value::as_str).map(str::to_string))
            .collect()
    }

    #[test]
    fn the_default_list_is_every_tool_and_blank_switches_are_unset() {
        let all = json::stringify_compact(&Value::Array(tools(&Surface::all())));
        for (tools_var, disable_var) in [(None, None), (Some(""), Some("  ")), (Some(" "), None)] {
            let surface = Surface::from_values(tools_var, disable_var).unwrap();
            assert_eq!(surface, Surface::all());
            assert_eq!(json::stringify_compact(&Value::Array(tools(&surface))), all);
        }
        assert_eq!(
            names(&Surface::all()),
            [
                "mutate_diff",
                "seed_faults",
                "mutate_patch",
                "mutate_generate",
                "mutate_run",
                "mutate_tally",
                "job_status",
                "cancel_job",
                "schema",
                "probatio"
            ]
        );
        let init = initialize(None, &Surface::all());
        let instructions = init.get("instructions").and_then(Value::as_str).unwrap();
        assert!(instructions.ends_with("\nTool groups on: core, diagnostics, cli. Off: none. Change them with a \"probatio: disable <groups>\" line in an agent-tools block in AGENTS.md."), "{instructions}");
        assert_eq!(
            init.get("capabilities")
                .and_then(|caps| caps.get("tools"))
                .and_then(|tools| tools.get("listChanged"))
                .and_then(Value::as_bool),
            Some(true)
        );
        assert!(init.get("tools").is_none());
    }

    const AGENTS_MD: &str = "# Agents\n\n```bash\nprobatio: disable core\n```\n\n```agent-tools\n# one agent here\ntrammel: disable locks, notes\nprobatio: disable cli # no raw argv\nprobatio: tools core diagnostics cli\n```\n\n```agent-tools\nprobatio: disable diagnostics\n```\n";

    #[test]
    fn agents_md_chooses_groups_and_env_wins_per_key() {
        let surface = Surface::resolve(None, None, Some(AGENTS_MD)).unwrap();
        assert_eq!(
            names(&surface),
            [
                "mutate_diff",
                "seed_faults",
                "mutate_patch",
                "mutate_generate",
                "mutate_run",
                "mutate_tally",
                "job_status",
                "cancel_job",
                "schema"
            ]
        );
        assert!(surface.warnings.is_empty(), "{:?}", surface.warnings);
        let error =
            argv_of_call(Some(&call("probatio", r#"{"argv":["schema"]}"#)), &surface).unwrap_err();
        assert_eq!(error, "tool \"probatio\" is disabled (group \"cli\") by the probatio: disable line in AGENTS.md agent-tools; remove \"cli\" from it to enable");
        let env_disable = Surface::resolve(None, Some("diagnostics"), Some(AGENTS_MD)).unwrap();
        assert_eq!(
            names(&env_disable),
            [
                "mutate_diff",
                "seed_faults",
                "mutate_patch",
                "mutate_generate",
                "mutate_run",
                "mutate_tally",
                "job_status",
                "cancel_job",
                "probatio"
            ]
        );
        let env_tools = Surface::resolve(Some("core"), None, Some(AGENTS_MD)).unwrap();
        assert_eq!(
            names(&env_tools),
            [
                "mutate_diff",
                "seed_faults",
                "mutate_patch",
                "mutate_generate",
                "mutate_run",
                "mutate_tally",
                "job_status",
                "cancel_job"
            ]
        );
        assert_eq!(
            Surface::resolve(None, None, Some("no block here")).unwrap(),
            Surface::all()
        );
    }

    /// A docs example of the block, inside another fence, is text and not config.
    #[test]
    fn a_nested_agent_tools_example_switches_nothing() {
        let docs = "Add this:\n\n````markdown\n```agent-tools\nprobatio: disable cli, diagnostics\n```\n````\n\n```text\n```agent-tools\nprobatio: disable cli\n```\n";
        assert!(
            agent_tools_lines(docs).is_empty(),
            "{:?}",
            agent_tools_lines(docs)
        );
        assert_eq!(
            Surface::resolve(None, None, Some(docs)).unwrap(),
            Surface::all()
        );
        for (name, text) in [
            ("AGENTS.md", include_str!("../AGENTS.md")),
            ("README.md", include_str!("../README.md")),
        ] {
            assert_eq!(
                Surface::resolve(None, None, Some(text)).unwrap(),
                Surface::all(),
                "{name} switches a group"
            );
        }
    }

    #[test]
    fn a_bad_agents_md_line_is_a_warning_not_a_stop() {
        let text = "```agent-tools\nprobatio: disable lokcs\nprobatio: tools diagnostics\n```\n";
        let surface = Surface::resolve(None, None, Some(text)).unwrap();
        assert_eq!(
            names(&surface),
            [
                "mutate_diff",
                "seed_faults",
                "mutate_patch",
                "mutate_generate",
                "mutate_run",
                "mutate_tally",
                "job_status",
                "cancel_job",
                "schema"
            ]
        );
        assert_eq!(surface.warnings, ["AGENTS.md agent-tools: unknown group \"lokcs\" for probatio; groups: core, diagnostics, cli"]);
        let core = Surface::resolve(
            None,
            None,
            Some("```agent-tools\nprobatio: disable core\n```\n"),
        )
        .unwrap();
        assert_eq!(names(&core), names(&Surface::all()));
        assert_eq!(core.warnings, ["AGENTS.md agent-tools: group \"core\" is always on for probatio; groups you can disable: diagnostics, cli"]);
        let instructions = core.instructions();
        assert!(
            instructions.contains("\nAGENTS.md agent-tools: group \"core\" is always on"),
            "{instructions}"
        );
    }

    #[test]
    fn an_edited_agents_md_changes_the_list_once() {
        let dir = crate::testdir::TempDir::new("watch");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("AGENTS.md");
        let mut watcher = Watcher::start(path.clone(), None, None).unwrap();
        assert!(!watcher.refresh());
        fs::write(&path, "```agent-tools\nprobatio: disable cli\n```\n").unwrap();
        assert!(watcher.refresh());
        assert!(!watcher.surface().is_enabled("probatio"));
        assert!(!watcher.refresh());
        fs::write(
            &path,
            "```agent-tools\nprobatio: disable cli # same set\n```\n",
        )
        .unwrap();
        assert!(
            !watcher.refresh(),
            "a changed file with the same tool set sends no notice"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gemini_md_fallback_works_at_startup_and_mid_session() {
        let dir = crate::testdir::TempDir::new("watch-gemini");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let agents = dir.join("AGENTS.md");
        let gemini = dir.join("GEMINI.md");

        // Neither file exists at startup; creating GEMINI.md mid-session is picked up.
        let mut watcher = Watcher::start(agents.clone(), None, None).unwrap();
        assert!(watcher.surface().is_enabled("probatio"));
        fs::write(&gemini, "```agent-tools\nprobatio: disable cli\n```\n").unwrap();
        assert!(watcher.refresh());
        assert!(!watcher.surface().is_enabled("probatio"));
        assert!(watcher.surface().is_enabled("schema"));

        // Creating AGENTS.md later takes precedence over GEMINI.md.
        fs::write(
            &agents,
            "```agent-tools\nprobatio: disable diagnostics\n```\n",
        )
        .unwrap();
        assert!(watcher.refresh());
        assert!(watcher.surface().is_enabled("probatio"));
        assert!(!watcher.surface().is_enabled("schema"));

        // Removing AGENTS.md falls back to GEMINI.md again.
        fs::remove_file(&agents).unwrap();
        assert!(watcher.refresh());
        assert!(!watcher.surface().is_enabled("probatio"));
        assert!(watcher.surface().is_enabled("schema"));

        // Startup with only GEMINI.md present loads it immediately.
        let started = Watcher::start(agents, None, None).unwrap();
        assert!(!started.surface().is_enabled("probatio"));
        assert!(started.surface().is_enabled("schema"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tools_and_disable_filter_by_group_and_by_tool() {
        let only_core = Surface::from_values(Some("core"), None).unwrap();
        assert_eq!(
            names(&only_core),
            [
                "mutate_diff",
                "seed_faults",
                "mutate_patch",
                "mutate_generate",
                "mutate_run",
                "mutate_tally",
                "job_status",
                "cancel_job"
            ]
        );
        let with_cli = Surface::from_values(Some(" CLI "), None).unwrap();
        assert_eq!(
            names(&with_cli),
            [
                "mutate_diff",
                "seed_faults",
                "mutate_patch",
                "mutate_generate",
                "mutate_run",
                "mutate_tally",
                "job_status",
                "cancel_job",
                "probatio"
            ]
        );
        let by_tool = Surface::from_values(Some("schema"), None).unwrap();
        assert_eq!(
            names(&by_tool),
            [
                "mutate_diff",
                "seed_faults",
                "mutate_patch",
                "mutate_generate",
                "mutate_run",
                "mutate_tally",
                "job_status",
                "cancel_job",
                "schema"
            ]
        );
        let everything = Surface::from_values(Some("all"), Some("diagnostics")).unwrap();
        assert_eq!(
            names(&everything),
            [
                "mutate_diff",
                "seed_faults",
                "mutate_patch",
                "mutate_generate",
                "mutate_run",
                "mutate_tally",
                "job_status",
                "cancel_job",
                "probatio"
            ]
        );
        let no_cli = Surface::from_values(None, Some("probatio")).unwrap();
        assert_eq!(
            names(&no_cli),
            [
                "mutate_diff",
                "seed_faults",
                "mutate_patch",
                "mutate_generate",
                "mutate_run",
                "mutate_tally",
                "job_status",
                "cancel_job",
                "schema"
            ]
        );
        assert!(no_cli
            .groups_line()
            .starts_with("Tool groups on: core, diagnostics. Off: cli."));
        let init = initialize(None, &no_cli);
        assert!(init
            .get("instructions")
            .and_then(Value::as_str)
            .unwrap()
            .contains("\nTool groups on: core, diagnostics. Off: cli."));
    }

    #[test]
    fn a_disabled_tool_names_the_switch_that_hid_it() {
        let disabled = Surface::from_values(None, Some("cli")).unwrap();
        let error =
            argv_of_call(Some(&call("probatio", r#"{"argv":["schema"]}"#)), &disabled).unwrap_err();
        assert_eq!(error, "tool \"probatio\" is disabled (group \"cli\") by PROBATIO_DISABLE; remove \"cli\" from it to enable");
        let allowed = Surface::from_values(Some("core"), None).unwrap();
        let error = argv_of_call(Some(&call("schema", "{}")), &allowed).unwrap_err();
        assert_eq!(error, "tool \"schema\" is disabled (group \"diagnostics\") by PROBATIO_TOOLS; add \"diagnostics\" to it to enable");
    }

    #[test]
    fn an_unknown_name_or_core_is_refused_in_one_line() {
        let error = Surface::from_values(None, Some("lokcs")).unwrap_err();
        assert!(error.starts_with("PROBATIO_DISABLE: unknown group \"lokcs\"; groups: core, diagnostics, cli; tools: mutate_diff"), "{error}");
        assert!(Surface::from_values(Some("cor"), None)
            .unwrap_err()
            .starts_with("PROBATIO_TOOLS: unknown group \"cor\""));
        let core = Surface::from_values(None, Some("core")).unwrap_err();
        assert_eq!(core, "PROBATIO_DISABLE: group \"core\" is always on and cannot be disabled; groups you can disable: diagnostics, cli");
        let tool = Surface::from_values(None, Some("schema, mutate_run")).unwrap_err();
        assert!(
            tool.contains("tool \"mutate_run\" (group \"core\") is always on"),
            "{tool}"
        );
        assert!(!error.contains('\n') && !core.contains('\n'));
    }

    #[test]
    fn arguments_are_checked_against_the_schema() {
        let all = Surface::all();
        let typo = argv_of_call(
            Some(&call(
                "mutate_run",
                r#"{"package":"p","patches":"g","out":"o","suite_command":"x"}"#,
            )),
            &all,
        )
        .unwrap_err();
        assert!(typo.starts_with("mutate_run: unknown argument \"suite_command\"; arguments: package, patches, out, suiteCommand"), "{typo}");
        let missing =
            argv_of_call(Some(&call("mutate_generate", r#"{"package":"p"}"#)), &all).unwrap_err();
        assert_eq!(missing, "mutate_generate: missing required argument \"out\" (Output directory, usually <project root>/.probatio/generate.)");
        let wrong = argv_of_call(
            Some(&call(
                "mutate_run",
                r#"{"package":"p","patches":"g","out":"o","timeoutMs":"soon"}"#,
            )),
            &all,
        )
        .unwrap_err();
        assert_eq!(wrong, "mutate_run: \"timeoutMs\" must be a non-negative integer, got \"soon\"; send a number such as 590");
        let (argv, _) = argv_of_call(
            Some(&call("mutate_run", r#"{"package":"p","patches":"g","out":"o","timeoutMs":"60000","workers":2,"confirm":false,"maxSelected":5}"#)),
            &all,
        )
        .unwrap();
        assert_eq!(
            argv,
            [
                "mutate",
                "run",
                "--package=p",
                "--patches=g",
                "--out=o",
                "--timeout-ms=60000",
                "--workers=2",
                "--no-confirm",
                "--max-selected=5"
            ]
        );
        let (schema, _) =
            argv_of_call(Some(&call("schema", r#"{"command":"mutate.run"}"#)), &all).unwrap();
        assert_eq!(schema, ["schema", "mutate.run"]);
        let unknown = argv_of_call(Some(&call("mutate", "{}")), &all).unwrap_err();
        assert!(
            unknown.starts_with("unknown tool \"mutate\"; tools: mutate_diff"),
            "{unknown}"
        );
    }

    /// The 0.9 switches reach the CLI: continue, estimate, a time budget, low priority, and a
    /// diff whose text starts with `---` (as `--patch=<text>`, so it is not read as a flag).
    #[test]
    fn the_new_switches_map_to_cli_flags() {
        let all = Surface::all();
        let (diff, _) = argv_of_call(
            Some(&call("mutate_diff", r#"{"package":"p","out":"o","continue":true,"estimate":false,"maxMinutes":15,"lowPriority":true,"workers":2}"#)),
            &all,
        )
        .unwrap();
        assert_eq!(
            diff,
            [
                "mutate",
                "diff",
                "--package=p",
                "--out=o",
                "--continue",
                "--max-minutes=15",
                "--low-priority",
                "--workers=2"
            ]
        );
        let (patch, _) = argv_of_call(
            Some(&call("mutate_patch", r#"{"package":"p","patch":"--- a/x\n+++ b/x\n","tests":["a::b","c"],"reverse":true,"waitSeconds":100}"#)),
            &all,
        )
        .unwrap();
        assert_eq!(
            patch,
            [
                "mutate",
                "patch",
                "--package=p",
                "--patch=--- a/x\n+++ b/x\n",
                "--tests=a::b",
                "--tests=c",
                "--reverse"
            ]
        );
        let flags = crate::args::Flags::parse(&patch[2..]);
        assert_eq!(flags.get("patch"), Some("--- a/x\n+++ b/x\n"));
        assert_eq!(flags.texts("tests"), ["a::b", "c"]);
        // patch or faults, exactly one (the field report of 2026-12-09 added faults).
        let missing =
            argv_of_call(Some(&call("mutate_patch", r#"{"package":"p"}"#)), &all).unwrap_err();
        assert!(
            missing.starts_with("mutate_patch: pass exactly one of \"patch\"")
                && missing.ends_with("got neither"),
            "{missing}"
        );
        let both = argv_of_call(
            Some(&call(
                "mutate_patch",
                r#"{"package":"p","patch":"x.diff","faults":[{"file":"a","line":1,"replacement":""}]}"#,
            )),
            &all,
        )
        .unwrap_err();
        assert!(both.ends_with("got both"), "{both}");
        let (run, _) = argv_of_call(
            Some(&call(
                "mutate_run",
                r#"{"package":"p","patches":"g","out":"o","lowPriority":true}"#,
            )),
            &all,
        )
        .unwrap();
        assert!(run.ends_with(&["--low-priority".to_string()]), "{run:?}");
    }

    /// `mutate_diff` takes serial and lineMap as mutate_run does, and paths as repeated --path.
    /// serial on a diff is a flag, not a slip file, so the baseline can still write its line map.
    #[test]
    fn mutate_diff_takes_serial_line_map_and_paths() {
        let all = Surface::all();
        let (diff, note) = argv_of_call(
            Some(&call("mutate_diff", r#"{"package":"p","out":"o","serial":true,"lineMap":"m.json","paths":["src/storage","src/**/*.py"]}"#)),
            &all,
        )
        .unwrap();
        assert_eq!(
            diff,
            [
                "mutate",
                "diff",
                "--package=p",
                "--out=o",
                "--serial",
                "--line-map=m.json",
                "--path=src/storage",
                "--path=src/**/*.py"
            ]
        );
        assert!(note.is_none());
        let flags = crate::args::Flags::parse(&diff[2..]);
        assert!(flags.bool("serial", false));
        assert_eq!(flags.texts("path"), ["src/storage", "src/**/*.py"]);
        let (off, _) = argv_of_call(
            Some(&call(
                "mutate_diff",
                r#"{"package":"p","out":"o","serial":false}"#,
            )),
            &all,
        )
        .unwrap();
        assert_eq!(off, ["mutate", "diff", "--package=p", "--out=o"]);
        let wrong = argv_of_call(
            Some(&call("mutate_diff", r#"{"package":"p","paths":"src"}"#)),
            &all,
        )
        .unwrap_err();
        assert_eq!(wrong, "mutate_diff: \"paths\" must be an array of strings, got \"src\"; send a JSON array such as [\"src\"]");
    }

    /// Field report 2026-12-11: a lane reviewer's server runs in the main checkout. With
    /// `worktree_root` the default package is the worktree's git root, relative paths are read
    /// from the worktree (so the job's progress and the line-map slip land there), and the CLI
    /// child is told the worktree, so it moves into it.
    #[test]
    fn worktree_root_reads_the_package_and_relative_paths_from_the_worktree() {
        let all = Surface::all();
        let cwd = std::env::current_dir().unwrap().join("src");
        // `..` is resolved: the argv names the folder itself.
        let root = crate::slots::resolved(&cwd.join(".."));
        assert!(!root.display().to_string().contains(".."));
        let top = crate::worktree::default_package(&root)
            .expect("the crate is tested inside its checkout")
            .display()
            .to_string();
        let (run, _) = argv_of_call_in(
            Some(&call(
                "mutate_run",
                r#"{"worktree_root":"..","patches":"g","out":"o","tests":"names.txt","targetDir":"target"}"#,
            )),
            &all,
            &cwd,
        )
        .unwrap();
        let at = |path: &str| {
            crate::slots::resolved(&root.join(path))
                .display()
                .to_string()
        };
        let root_text = root.display().to_string();
        assert_eq!(
            run,
            [
                "mutate",
                "run",
                &format!("--package={top}"),
                &format!("--worktree-root={root_text}"),
                &format!("--patches={}", at("g")),
                &format!("--out={}", at("o")),
                &format!("--tests={}", at("names.txt")),
                &format!("--target-dir={}", at("target")),
            ]
        );
        assert_eq!(child_dir(&run).as_deref(), Some(root.as_path()));
        let (diff, _) = argv_of_call_in(
            Some(&call("mutate_diff", r#"{"worktree_root":".."}"#)),
            &all,
            &cwd,
        )
        .unwrap();
        let out = crate::diffscope::default_diff_out(Path::new(&top))
            .display()
            .to_string();
        assert_eq!(diff[2], format!("--package={top}"));
        assert_eq!(diff[diff.len() - 1], format!("--out={out}"));
        let missing = argv_of_call_in(
            Some(&call("mutate_diff", r#"{"worktree_root":"no-such-lane"}"#)),
            &all,
            &cwd,
        )
        .unwrap_err();
        assert!(
            missing.starts_with("mutate_diff: \"worktree_root\"")
                && missing.contains("is not a folder"),
            "{missing}"
        );
        assert_eq!(child_dir(&["mutate".into(), "tally".into()]), None);
    }

    /// Agents called mutate_diff with no package and lost two turns to the refusal. A missing
    /// package is the git root of the server's working directory, and the default out follows it.
    #[test]
    fn a_missing_package_is_the_git_root_of_the_working_directory() {
        let all = Surface::all();
        let cwd = std::env::current_dir().unwrap();
        let root = crate::worktree::toplevel(&cwd)
            .expect("the crate is tested inside its checkout")
            .display()
            .to_string();
        let (diff, _) = argv_of_call_in(Some(&call("mutate_diff", "{}")), &all, &cwd).unwrap();
        let out = crate::diffscope::default_diff_out(Path::new(&root))
            .display()
            .to_string();
        assert_eq!(
            diff,
            [
                "mutate",
                "diff",
                &format!("--package={root}"),
                &format!("--out={out}")
            ]
        );
        let (estimate, _) = argv_of_call_in(
            Some(&call("mutate_diff", r#"{"estimate":true}"#)),
            &all,
            &cwd.join("src"),
        )
        .unwrap();
        assert_eq!(
            &estimate[..3],
            ["mutate", "diff", &format!("--package={root}")]
        );
        let (patch, _) = argv_of_call_in(
            Some(&call("mutate_patch", r#"{"patch":"fix.diff"}"#)),
            &all,
            &cwd,
        )
        .unwrap();
        assert_eq!(
            patch,
            [
                "mutate",
                "patch",
                &format!("--package={root}"),
                "--patch=fix.diff"
            ]
        );
        let (generate, _) =
            argv_of_call_in(Some(&call("mutate_generate", r#"{"out":"g"}"#)), &all, &cwd).unwrap();
        assert_eq!(
            generate,
            [
                "mutate",
                "generate",
                &format!("--package={root}"),
                "--out=g"
            ]
        );
        let (run, _) = argv_of_call_in(
            Some(&call("mutate_run", r#"{"patches":"g","out":"o"}"#)),
            &all,
            &cwd,
        )
        .unwrap();
        assert_eq!(
            run,
            [
                "mutate",
                "run",
                &format!("--package={root}"),
                "--patches=g",
                "--out=o"
            ]
        );
        let (given, _) = argv_of_call_in(
            Some(&call("mutate_generate", r#"{"package":"p","out":"g"}"#)),
            &all,
            &cwd,
        )
        .unwrap();
        assert_eq!(given, ["mutate", "generate", "--package=p", "--out=g"]);
        for name in [
            "mutate_diff",
            "mutate_patch",
            "mutate_generate",
            "mutate_run",
        ] {
            let tool = tool_value(spec(name).unwrap());
            let schema = tool.get("inputSchema").unwrap();
            assert!(
                !json::stringify_compact(schema.get("required").unwrap()).contains("package"),
                "{name}"
            );
            let help = schema
                .get("properties")
                .and_then(|props| props.get("package"))
                .and_then(|prop| prop.get("description"))
                .and_then(Value::as_str)
                .unwrap();
            assert!(
                help.contains("Default: the git root of the working directory."),
                "{name}: {help}"
            );
        }
        assert!(INSTRUCTIONS.contains("default: the git root of the working directory"));
    }

    #[test]
    fn a_missing_package_outside_a_git_checkout_says_to_pass_it() {
        let dir = crate::testdir::TempDir::new("nogit");
        fs::create_dir_all(&dir).unwrap();
        if crate::worktree::toplevel(&dir).is_some() {
            return; // the temp folder is inside a checkout on this machine
        }
        let error =
            argv_of_call_in(Some(&call("mutate_diff", "{}")), &Surface::all(), &dir).unwrap_err();
        assert_eq!(error, format!("mutate_diff: no \"package\" given, and the working directory {} is not in a git checkout; pass package, the project directory", dir.display()));
        assert!(!error.contains('\n'));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Agents sent "[\"a\",\"b\"]" for an array and "590" for an integer. Both read one way only.
    #[test]
    fn an_array_or_integer_sent_as_text_is_read_when_it_is_unambiguous() {
        let all = Surface::all();
        let (diff, _) = argv_of_call(
            Some(&call("mutate_diff", r#"{"package":"p","out":"o","paths":"[\"src/a\", \"src/b\"]","maxMutants":"590","timeoutMs":590.0}"#)),
            &all,
        )
        .unwrap();
        assert_eq!(
            diff,
            [
                "mutate",
                "diff",
                "--package=p",
                "--out=o",
                "--path=src/a",
                "--path=src/b",
                "--max-mutants=590",
                "--timeout-ms=590"
            ]
        );
        let (patch, _) = argv_of_call(
            Some(&call(
                "mutate_patch",
                r#"{"package":"p","patch":"f","tests":" [\"a::b\"] "}"#,
            )),
            &all,
        )
        .unwrap();
        assert_eq!(
            patch,
            [
                "mutate",
                "patch",
                "--package=p",
                "--patch=f",
                "--tests=a::b"
            ]
        );
        let (argv, _) =
            argv_of_call(Some(&call("probatio", r#"{"argv":"[\"schema\"]"}"#)), &all).unwrap();
        assert_eq!(argv, ["schema"]);
        for (arguments, expected) in [
            (r#"{"package":"p","paths":"[1,2]"}"#, "mutate_diff: \"paths\" must be an array of strings, got \"[1,2]\"; send a JSON array such as [\"src\"]"),
            (r#"{"package":"p","paths":"[\"a\""}"#, "mutate_diff: \"paths\" must be an array of strings, got \"[\\\"a\\\"\"; send a JSON array such as [\"src\"]"),
            (r#"{"package":"p","maxMutants":"590.5"}"#, "mutate_diff: \"maxMutants\" must be a non-negative integer, got \"590.5\"; send a number such as 590"),
            (r#"{"package":"p","estimate":"yes"}"#, "mutate_diff: \"estimate\" must be true or false, got \"yes\"; send true or false without quotes"),
            (r#"{"package":5}"#, "mutate_diff: \"package\" must be a string, got 5; send it in quotes"),
        ] {
            let error = argv_of_call(Some(&call("mutate_diff", arguments)), &all).unwrap_err();
            assert_eq!(error, expected, "{arguments}");
            assert!(!error.contains('\n'));
        }
    }

    /// A failed run sat finished for half an hour because nothing reached the agent. A call
    /// now answers when the run ends (the host backgrounds it and says when it returns), and
    /// the words say so: start once, do not poll.
    #[test]
    fn the_wait_advice_is_answer_at_the_end_and_do_not_poll() {
        let init = initialize(None, &Surface::all());
        let instructions = init.get("instructions").and_then(Value::as_str).unwrap();
        assert!(
            instructions.contains("answer when the run ends")
                && instructions.contains("Do not poll"),
            "{instructions}"
        );
        assert!(!instructions.contains("about 100"), "{instructions}");
        assert!(WAIT_HELP.starts_with("Leave out"));
        let status = spec("job_status").unwrap();
        assert!(
            status.description.contains("do not poll"),
            "{}",
            status.description
        );
        assert!(status
            .props
            .iter()
            .any(|prop| prop.key == "waitSeconds" && prop.help.contains("6 hours")));
    }

    /// Field report 2026-12-09: reviewers seeded faults by hand (sed a line, run one test, check
    /// the file out). `faults` takes the list in one call: as an array or its JSON text, passed
    /// on as `--faults=<JSON>`, with `--out` named so the job's progress can be read.
    #[test]
    fn a_list_of_faults_reaches_the_cli_as_one_flag() {
        let all = Surface::all();
        let faults = r#"[{"file":"src/a.rs","line":25,"replacement":"x <= y","tests":["t::a"]},{"file":"src/b.rs","line":9,"replacement":"","expect":"y"}]"#;
        for sent in [
            faults.to_string(),
            json::stringify_compact(&Value::String(faults.into())),
        ] {
            let (argv, _) = argv_of_call(
                Some(&call(
                    "mutate_patch",
                    &format!(
                        r#"{{"package":"p","faults":{sent},"tests":["t::b"],"waitSeconds":5}}"#
                    ),
                )),
                &all,
            )
            .unwrap();
            let out = crate::diffscope::default_faults_out(Path::new("p"))
                .display()
                .to_string();
            assert_eq!(
                argv,
                [
                    "mutate",
                    "patch",
                    "--package=p",
                    &format!("--faults={faults}"),
                    "--tests=t::b",
                    &format!("--out={out}")
                ]
            );
            let watch = watch_of(&argv);
            assert_eq!(watch.patches.as_deref(), Some(Path::new(&out)));
            assert_eq!(watch.out, Some(Path::new(&out).join("run")));
        }
        for bad in [r#""src/a.rs:25""#, "[]", r#"["src/a.rs"]"#, "7"] {
            let error = argv_of_call(
                Some(&call(
                    "mutate_patch",
                    &format!(r#"{{"package":"p","faults":{bad}}}"#),
                )),
                &all,
            )
            .unwrap_err();
            assert!(
                error.starts_with(
                    "mutate_patch: \"faults\" must be a non-empty array of fault objects"
                ) && error.contains(r#"send [{"file":"src/a.rs","line":25"#),
                "{error}"
            );
        }
        let listed = tools(&all);
        let patch = listed
            .iter()
            .find(|tool| tool.get("name").and_then(Value::as_str) == Some("mutate_patch"))
            .unwrap();
        let schema = patch.get("inputSchema").unwrap();
        assert_eq!(
            json::stringify_compact(schema.get("required").unwrap()),
            "[]"
        );
        let item = schema
            .get("properties")
            .and_then(|props| props.get("faults"))
            .and_then(|faults| faults.get("items"))
            .unwrap();
        assert_eq!(
            json::stringify_compact(item.get("required").unwrap()),
            r#"["file","line","replacement"]"#
        );
    }

    /// Field report 2026-12-17: seeded faults are the one job agents did badly by hand every day,
    /// and reviewers look for them by that name. `seed_faults` is `mutate patch --faults` under
    /// the name a reviewer looks for, with an overall limit; `faults` is required and a diff is not
    /// taken.
    #[test]
    fn seed_faults_is_mutate_patch_with_faults_under_a_reviewers_name() {
        let all = Surface::all();
        let (argv, _) = argv_of_call(
            Some(&call(
                "seed_faults",
                r#"{"faults":[{"file":"src/a.rs","line":3,"replacement":"x"}],"tests":["t::a"],"maxMinutes":5,"worktree_root":".","targetDir":"target"}"#,
            )),
            &all,
        )
        .unwrap();
        let flags = crate::args::Flags::parse(&argv[2..]);
        assert_eq!(&argv[..2], ["mutate", "patch"]);
        assert_eq!(
            flags.get("faults"),
            Some(r#"[{"file":"src/a.rs","line":3,"replacement":"x"}]"#)
        );
        assert_eq!(flags.get("max-minutes"), Some("5"));
        assert_eq!(flags.texts("tests"), ["t::a"]);
        assert!(flags.get("worktree-root").is_some() && flags.get("target-dir").is_some());
        assert!(
            flags.get("out").is_some(),
            "progress is read from out: {argv:?}"
        );
        assert!(crate::args::command_flags("mutate.patch")
            .unwrap()
            .iter()
            .any(|(name, _)| *name == "max-minutes"));
        let missing =
            argv_of_call(Some(&call("seed_faults", r#"{"package":"p"}"#)), &all).unwrap_err();
        assert!(missing.contains("\"faults\""), "{missing}");
        let diff = argv_of_call(
            Some(&call("seed_faults", r#"{"patch":"x.diff","faults":[]}"#)),
            &all,
        )
        .unwrap_err();
        assert!(diff.contains("patch"), "{diff}");
        let listed = tools(&all);
        let tool = listed
            .iter()
            .find(|tool| tool.get("name").and_then(Value::as_str) == Some("seed_faults"))
            .expect("seed_faults is listed");
        assert!(tool
            .get("description")
            .and_then(Value::as_str)
            .unwrap()
            .starts_with("Seeded faults: would a test fail if this line were wrong?"));
        assert_eq!(
            json::stringify_compact(tool.get("inputSchema").unwrap().get("required").unwrap()),
            r#"["faults"]"#
        );
        // `ready --json` names the reviewer's tools: each is a tool here, and none is read-only.
        let Value::Array(reviewer) = crate::diffscope::reviewer_tools() else {
            panic!("reviewer_tools is not a list");
        };
        for entry in &reviewer {
            let name = entry.get("tool").and_then(Value::as_str).unwrap();
            assert!(spec(name).is_some(), "{name} is not a tool");
            assert!(!READ_ONLY.contains(&name), "{name}");
        }
    }

    /// The words agents write (report P3) are in the descriptions, read-only tools are marked
    /// (C4), and the list stays small.
    #[test]
    fn descriptions_use_the_words_agents_use_and_read_only_tools_are_marked() {
        let list = tools(&Surface::all());
        let text = json::stringify_compact(&Value::Array(list.clone()));
        for phrase in [
            "Would a test fail if a changed line were wrong",
            "seeded faults",
            "tests that cannot fail",
            "Does a test hold this fix",
            "a list of faults",
            "Seeded faults: would a test fail if this line were wrong",
            "caught by which test, survived",
        ] {
            assert!(
                text.contains(phrase) || INSTRUCTIONS.contains(phrase),
                "{phrase}"
            );
        }
        assert!(INSTRUCTIONS.contains("seeds faults"));
        for phrase in ["seeded faults", "a list of faults"] {
            assert!(INSTRUCTIONS.contains(phrase), "{phrase}");
        }
        for tool in &list {
            let name = tool.get("name").and_then(Value::as_str).unwrap();
            let note = |key: &str| {
                tool.get("annotations")
                    .and_then(|notes| notes.get(key))
                    .and_then(Value::as_bool)
            };
            let read_only = ["mutate_tally", "job_status", "schema"].contains(&name);
            assert_eq!(note("readOnlyHint"), Some(read_only), "{name}");
            // A host that admits a tool by its hints learns that none destroys work.
            assert_eq!(
                note("destructiveHint"),
                (!read_only).then_some(false),
                "{name}"
            );
        }
        // Cap includes the shared standalone convention props (`project_root`, `allow_home_root`,
        // `verbose`) across the 6 core mutation tools plus `tests_from_chisel` / `chisel_impact_json`.
        assert!(
            text.len() < 15_500,
            "tools/list grew to {} bytes",
            text.len()
        );
    }

    #[test]
    fn each_argument_has_a_flag_the_cli_accepts() {
        for tool in TOOLS
            .iter()
            .filter(|tool| tool.name.starts_with("mutate_") || tool.name == "seed_faults")
        {
            let command = match tool.name {
                "seed_faults" => "mutate.patch".to_string(),
                name => name.replace('_', "."),
            };
            let flags: Vec<&str> = crate::args::command_flags(&command)
                .unwrap()
                .iter()
                .map(|(name, _)| *name)
                .collect();
            for prop in tool.props {
                let flag = match prop.key {
                    "waitSeconds" => continue,
                    "serial" if tool.name == "mutate_run" => continue,
                    "lineMap" => "line-map".to_string(),
                    "paths" => "path".to_string(),
                    "worktree_root" => "worktree-root".to_string(),
                    "check_suppressions" => "check-suppressions".to_string(),
                    "strict_skips" => "strict-skips".to_string(),
                    "project_root" => "project-root".to_string(),
                    "allow_home_root" => "allow-home-root".to_string(),
                    "tests_from_chisel" => "chisel-tests".to_string(),
                    "chisel_impact_json" => "chisel-impact-json".to_string(),
                    other => kebab(other),
                };
                assert!(
                    flags.contains(&flag.as_str()),
                    "{} {} -> --{flag}",
                    tool.name,
                    prop.key
                );
            }
        }
    }

    #[test]
    fn mcp_string_and_list_args_never_inject_cli_flags() {
        let all = Surface::all();
        let (argv, _) = argv_of_call(
            Some(&call(
                "mutate_diff",
                r#"{"package":"p","out":"o","since":"--max-minutes=999","paths":["--no-confirm"],"first":["--out=/tmp/evil"]}"#,
            )),
            &all,
        )
        .unwrap();
        let flags = crate::args::Flags::parse(&argv[2..]);
        assert_eq!(flags.get_text("since"), Ok(Some("--max-minutes=999")));
        assert_eq!(flags.get_text("max-minutes"), Ok(None));
        assert_eq!(flags.get_text("out"), Ok(Some("o")));
        assert!(flags.bool("confirm", true));
        assert_eq!(flags.texts("path"), ["--no-confirm"]);
        assert_eq!(flags.texts("first"), ["--out=/tmp/evil"]);

        let (out_inject, _) = argv_of_call(
            Some(&call(
                "mutate_diff",
                r#"{"package":"p","since":"--out=/tmp/evil","estimate":true}"#,
            )),
            &all,
        )
        .unwrap();
        let flags = crate::args::Flags::parse(&out_inject[2..]);
        assert_eq!(flags.get_text("since"), Ok(Some("--out=/tmp/evil")));
        assert_ne!(flags.get("out"), Some("/tmp/evil"));
        assert!(watch_of(&out_inject).out != Some(PathBuf::from("/tmp/evil/run")));

        // Both `--flag=value` and legacy two-token `--flag value` work for `child_dir` and `watch_of`.
        assert_eq!(
            child_dir(&[
                "mutate".into(),
                "diff".into(),
                "--worktree-root=/lane".into()
            ]),
            Some(PathBuf::from("/lane"))
        );
        assert_eq!(
            child_dir(&[
                "mutate".into(),
                "diff".into(),
                "--worktree-root".into(),
                "/lane".into()
            ]),
            Some(PathBuf::from("/lane"))
        );
    }
}
