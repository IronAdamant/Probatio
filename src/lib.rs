//! Probatio scores a test suite. A kill is an assertion failure, not a bill of health.

pub mod args;
pub mod ast_ts;
pub mod body_defaults;
pub mod commands;
pub mod coverage;
pub mod decide;
pub mod diffscope;
pub mod envelope;
pub mod equivalent;
pub mod faults;
pub mod generate;
pub mod git_util;
pub mod golden;
pub mod hash;
pub mod jobs;
pub mod json;
pub mod ledger;
pub mod matrix_cmd;
pub mod mcdc;
pub mod mcp;
pub mod memory;
pub mod operators;
pub mod patch;
pub mod process;
pub mod queue;
pub mod report;
pub mod run_options;
pub mod runner;
pub mod schema_cmd;
pub mod script_line;
pub mod sealed;
pub mod slots;
pub mod suppressions;
pub mod table;
pub mod tally;
pub mod testcode;
#[cfg(test)]
pub mod testdir;
pub mod tool_ledger;
pub mod velum;
pub mod verify;
pub mod worktree;

pub fn dispatch(args: &[String]) -> envelope::Envelope {
    commands::dispatch(args)
}
