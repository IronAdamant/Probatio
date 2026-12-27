//! Probatio scores a test suite. A kill is an assertion failure, not a bill of health.

pub mod args;
pub mod ast_ts;
pub mod body_defaults;
pub mod chisel_chain;
mod chisel_chain_guard;
pub mod commands;
pub mod conventions;
pub mod coverage;
pub mod decide;
pub mod diffscope;
pub mod envelope;
pub mod equivalent;
pub mod faults;
pub mod generate;
pub mod git_autocrlf;
pub mod git_util;
pub mod golden;
pub mod hash;
pub mod jobs;
pub mod json;
pub mod ledger;
pub mod matrix_cmd;
pub mod mcdc;
pub mod mcp;
pub mod mcp_guard;
pub mod memory;
pub mod operators;
pub mod output_redact;
pub mod patch;
pub mod process;
pub mod queue;
pub mod report;
pub mod run_options;
pub mod runner;
mod runner_cmd_specs;
pub mod safe_io;
pub mod schema_cmd;
pub mod script_line;
pub mod sealed;
pub mod slots;
mod suppression_attrs;
mod suppression_cfg;
mod suppression_lang;
pub mod suppressions;
pub mod table;
pub mod tally;
pub mod testcode;
#[cfg(test)]
pub mod testdir;
pub mod tool_ledger;
#[allow(
    unknown_lints,
    clippy::chunks_exact_to_as_chunks,
    clippy::manual_is_multiple_of,
    clippy::unnecessary_map_or,
    reason = "verbatim Velum v0.3.7 MSRV 1.83 modules verified by velum embed-check"
)]
pub mod velum;
pub mod verify;
pub mod worktree;

pub fn dispatch(args: &[String]) -> envelope::Envelope {
    commands::dispatch(args)
}
