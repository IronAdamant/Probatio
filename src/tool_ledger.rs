//! Uniform 5-state Honest Tool Ledger (Contract 1, IDEA-14).
//!
//! Shared JSON schema emitted in `run/run.json` and `mutate_run`/`mutate_diff` envelopes so
//! downstream verifiers (`Adsertio` `attestation:` and `Mem-Harness`) can distinguish green runs,
//! hard failures, missing optional tools, unsupported environments, and intentionally skipped steps.

use crate::json::Value;

pub const MAX_TOOL_CHARS: usize = 120;
pub const MAX_EVIDENCE_CHARS: usize = 300;

/// Exact Contract 1 uppercase status enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Pass,
    Fail,
    NotInstalled,
    UnsupportedEnv,
    NotRun,
}

impl ToolStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ToolStatus::Pass => "PASS",
            ToolStatus::Fail => "FAIL",
            ToolStatus::NotInstalled => "NOT_INSTALLED",
            ToolStatus::UnsupportedEnv => "UNSUPPORTED_ENV",
            ToolStatus::NotRun => "NOT_RUN",
        }
    }

    pub fn parse(raw: &str) -> Option<ToolStatus> {
        match raw {
            "PASS" => Some(ToolStatus::Pass),
            "FAIL" => Some(ToolStatus::Fail),
            "NOT_INSTALLED" => Some(ToolStatus::NotInstalled),
            "UNSUPPORTED_ENV" => Some(ToolStatus::UnsupportedEnv),
            "NOT_RUN" => Some(ToolStatus::NotRun),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerEntry {
    pub tool: String,
    pub status: ToolStatus,
    pub evidence: String,
}

impl LedgerEntry {
    pub fn new(tool: impl AsRef<str>, status: ToolStatus, evidence: impl AsRef<str>) -> Self {
        let tool = sanitize_single_line(tool.as_ref(), MAX_TOOL_CHARS, "unknown");
        let evidence = sanitize_single_line(evidence.as_ref(), MAX_EVIDENCE_CHARS, status.as_str());
        LedgerEntry {
            tool,
            status,
            evidence,
        }
    }

    pub fn to_value(&self) -> Value {
        Value::object(vec![
            ("tool", Value::String(self.tool.clone())),
            ("status", Value::String(self.status.as_str().into())),
            ("evidence", Value::String(self.evidence.clone())),
        ])
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        let tool = value.get("tool").and_then(Value::as_str)?.trim();
        let status = ToolStatus::parse(value.get("status").and_then(Value::as_str)?)?;
        let evidence = value.get("evidence").and_then(Value::as_str)?.trim();
        if tool.is_empty() || evidence.is_empty() {
            return None;
        }
        Some(LedgerEntry::new(tool, status, evidence))
    }
}

pub fn to_json_array(entries: &[LedgerEntry]) -> Value {
    Value::Array(entries.iter().map(LedgerEntry::to_value).collect())
}

pub fn from_json_array(value: &Value) -> Vec<LedgerEntry> {
    match value {
        Value::Array(items) => items.iter().filter_map(LedgerEntry::from_value).collect(),
        _ => Vec::new(),
    }
}

fn sanitize_single_line(raw: &str, max_chars: usize, fallback: &str) -> String {
    let mut cleaned = String::new();
    let mut prev_space = false;
    for ch in raw.chars() {
        let mapped = if ch == '\r' || ch == '\n' || ch == '\t' {
            ' '
        } else {
            ch
        };
        if mapped.is_whitespace() {
            if !prev_space && !cleaned.is_empty() {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(mapped);
            prev_space = false;
        }
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        trimmed.chars().take(max_chars).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract1_statuses_and_single_line_constraints_hold() {
        for (status, text) in [
            (ToolStatus::Pass, "PASS"),
            (ToolStatus::Fail, "FAIL"),
            (ToolStatus::NotInstalled, "NOT_INSTALLED"),
            (ToolStatus::UnsupportedEnv, "UNSUPPORTED_ENV"),
            (ToolStatus::NotRun, "NOT_RUN"),
        ] {
            assert_eq!(status.as_str(), text);
            assert_eq!(ToolStatus::parse(text), Some(status));
        }
        assert_eq!(ToolStatus::parse("pass"), None);
        assert_eq!(ToolStatus::parse("SKIPPED"), None);

        let long_tool = "t".repeat(200);
        let entry = LedgerEntry::new(
            &long_tool,
            ToolStatus::UnsupportedEnv,
            "probe failed:\n\tunsupported target\n",
        );
        assert_eq!(entry.tool.chars().count(), MAX_TOOL_CHARS);
        assert_eq!(entry.evidence, "probe failed: unsupported target");
        assert!(!entry.evidence.contains('\n'));

        let val = to_json_array(std::slice::from_ref(&entry));
        let round = from_json_array(&val);
        assert_eq!(round, vec![entry]);
    }
}
