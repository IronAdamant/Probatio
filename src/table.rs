//! The table a reviewer pastes into a review: one row per seed (a mutant, or a fault seeded by
//! hand) with `file:line`, the change, and the outcome, survivors first, then one line of totals.
//! Every scored answer carries it in `table`, and the MCP reply shows it before the JSON.
//!
//! ```text
//! | file:line | change | outcome |
//! |---|---|---|
//! | src/fuel.rs:25 | `<` -> `<=` | survived |
//! | src/a.rs:10 | `x > 0` -> `x >= 0` | killed by tests::edge |
//! Totals: 2 seeds: 1 survived, 1 killed.
//! ```

use std::fs;
use std::path::Path;

use crate::json::{self, Value};

/// Rows shown; the rest are counted in a last line that names the file holding them all.
pub const MAX_ROWS: usize = 30;
/// Each side of a change is cut to this many characters.
const MAX_SIDE: usize = 60;

pub struct Row {
    place: String,
    change: String,
    outcome: String,
    rank: u8,
    /// The outcome as the totals line counts it.
    word: String,
    file: String,
    line: i64,
}

/// What a seed became, as the totals count it.
fn rank_of(outcome: &str) -> u8 {
    match outcome {
        "survived" => 0,
        "flaky" => 1,
        "timeout" => 2,
        "error" => 3,
        "refused" => 4,
        "killed" => 5,
        "unviable" => 6,
        "no coverage" => 7,
        _ => 8,
    }
}

fn words_of(outcome: &str) -> &str {
    match outcome {
        "unviable" => "did not build",
        "timeout" => "timed out",
        "flaky" => "flaky",
        "error" => "errored",
        "no coverage" => "no coverage",
        "not run" => "not run",
        other => other,
    }
}

impl Row {
    /// `op` is the operator (`body-to-default` names a whole body); `reason` a refusal's or an
    /// error's cause, shown cut short.
    pub fn new(
        file: &str,
        line: Option<i64>,
        change: &str,
        outcome: &str,
        killed_by: &[String],
        reason: Option<&str>,
    ) -> Row {
        let file = file.replace('\\', "/");
        let place = match line {
            Some(line) if line > 0 => format!("{file}:{line}"),
            _ => file.clone(),
        };
        let mut shown = words_of(outcome).to_string();
        if outcome == "killed" && !killed_by.is_empty() {
            let mut names: Vec<String> = killed_by.iter().take(2).cloned().collect();
            if killed_by.len() > 2 {
                names.push(format!("+{}", killed_by.len() - 2));
            }
            shown = format!("killed by {}", names.join(", "));
        }
        if let Some(reason) = reason.filter(|text| !text.trim().is_empty()) {
            if matches!(outcome, "refused" | "error") {
                shown = format!("{shown}: {}", clip(reason, MAX_SIDE));
            }
        }
        Row {
            place: cell(&place),
            change: change.to_string(),
            outcome: cell(&shown),
            rank: rank_of(outcome),
            word: words_of(outcome).to_string(),
            file,
            line: line.unwrap_or(0),
        }
    }
}

/// `` `original` -> `replacement` ``, each side on one line and cut short; a whole function body
/// is named, not quoted.
pub fn change(original: &str, replacement: &str, op: &str) -> String {
    if op == crate::operators::BODY_DEFAULT {
        return format!("fn body -> {}", code(replacement));
    }
    if original.is_empty() && replacement.is_empty() {
        return "a diff".into();
    }
    format!("{} -> {}", code(original), code(replacement))
}

/// Inline code for a table cell: one line, cut short, pipes escaped.
fn code(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = clip(&flat, MAX_SIDE);
    if flat.is_empty() {
        return "(empty)".into();
    }
    let fenced = if flat.contains('`') {
        format!("`` {flat} ``")
    } else {
        format!("`{flat}`")
    };
    fenced.replace('|', "\\|")
}

fn cell(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', "\\|")
}

fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        format!("{}...", flat.chars().take(max).collect::<String>())
    }
}

/// The table: survivors first, then what is not a score, then kills; at most `MAX_ROWS` rows,
/// and a totals line. `noun` names a seed ("mutant", "seeded fault"); `all_in` is the file with
/// every row, named when rows were left out.
pub fn render(mut rows: Vec<Row>, noun: &str, all_in: Option<&Path>) -> String {
    rows.sort_by(|a, b| (a.rank, &a.file, a.line).cmp(&(b.rank, &b.file, b.line)));
    let mut counts: Vec<(u8, String, usize)> = Vec::new();
    for row in &rows {
        match counts.iter_mut().find(|(_, name, _)| *name == row.word) {
            Some(entry) => entry.2 += 1,
            None => counts.push((row.rank, row.word.clone(), 1)),
        }
    }
    counts.sort_by_key(|(rank, _, _)| *rank);
    let mut text = String::from("| file:line | change | outcome |\n|---|---|---|\n");
    for row in rows.iter().take(MAX_ROWS) {
        text.push_str(&format!(
            "| {} | {} | {} |\n",
            row.place, row.change, row.outcome
        ));
    }
    if rows.len() > MAX_ROWS {
        let rest = rows.len() - MAX_ROWS;
        match all_in {
            Some(path) => text.push_str(&format!(
                "({rest} more rows: {})\n",
                path.display().to_string().replace('\\', "/")
            )),
            None => text.push_str(&format!("({rest} more rows)\n")),
        }
    }
    let plural = |n: usize| {
        if n == 1 {
            noun.to_string()
        } else {
            format!("{noun}s")
        }
    };
    let parts: Vec<String> = counts
        .iter()
        .map(|(_, word, n)| format!("{n} {word}"))
        .collect();
    text.push_str(&format!(
        "Totals: {} {}: {}.",
        rows.len(),
        plural(rows.len()),
        if parts.is_empty() {
            "none".to_string()
        } else {
            parts.join(", ")
        }
    ));
    text
}

/// One row per result file in `<out>/results` (a `mutate run` or `mutate diff` out), or `None`
/// when there is none.
pub fn from_results(out: &Path, all_in: Option<&Path>) -> Option<String> {
    let entries = fs::read_dir(out.join("results")).ok()?;
    let mut rows = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Some(value) = fs::read_to_string(&path)
            .ok()
            .and_then(|text| json::parse(&text).ok())
        else {
            continue;
        };
        let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("");
        let killed_by: Vec<String> = match value.get("killedBy") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        let shown = if value.get("replacement").is_some() {
            change(text("original"), text("replacement"), text("op"))
        } else {
            // A result written before 0.12 does not say what it changed.
            format!("mutant {}", text("id"))
        };
        rows.push(Row::new(
            text("file"),
            value.get("line").and_then(Value::as_int),
            &shown,
            text("outcome"),
            &killed_by,
            None,
        ));
    }
    if rows.is_empty() {
        return None;
    }
    Some(render(rows, "mutant", all_in))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reviewer pastes the table: survivors first, one row per seed with the place, the change
    /// and the outcome (killed by which test, did not build, timed out), pipes escaped, a whole
    /// body named rather than quoted, and one line of totals.
    #[test]
    fn the_table_lists_survivors_first_and_ends_with_totals() {
        let rows = vec![
            Row::new(
                "src/a.rs",
                Some(10),
                &change("x > 0", "x >= 0", "gt-to-ge"),
                "killed",
                &["tests::edge".to_string()],
                None,
            ),
            Row::new(
                "src/b.rs",
                Some(3),
                &change("a || b", "a && b", "or-to-and"),
                "unviable",
                &[],
                None,
            ),
            Row::new(
                "src/fuel.rs",
                Some(25),
                &change("<", "<=", "lt-to-le"),
                "survived",
                &[],
                None,
            ),
            Row::new(
                "src/c.rs",
                Some(7),
                &change(
                    "{\n  work()\n}",
                    "{ Default::default() }",
                    crate::operators::BODY_DEFAULT,
                ),
                "timeout",
                &[],
                None,
            ),
            Row::new(
                "src/d.rs",
                Some(1),
                &change("x", "y", "x"),
                "refused",
                &[],
                Some("expect \"z\" is not on line 1"),
            ),
        ];
        let table = render(rows, "seed", None);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines[0], "| file:line | change | outcome |");
        assert_eq!(lines[1], "|---|---|---|");
        assert_eq!(lines[2], "| src/fuel.rs:25 | `<` -> `<=` | survived |");
        assert_eq!(
            lines[3],
            "| src/c.rs:7 | fn body -> `{ Default::default() }` | timed out |"
        );
        assert_eq!(
            lines[4],
            "| src/d.rs:1 | `x` -> `y` | refused: expect \"z\" is not on line 1 |"
        );
        assert_eq!(
            lines[5],
            "| src/a.rs:10 | `x > 0` -> `x >= 0` | killed by tests::edge |"
        );
        assert_eq!(
            lines[6],
            "| src/b.rs:3 | `a \\|\\| b` -> `a && b` | did not build |"
        );
        assert_eq!(
            lines[7],
            "Totals: 5 seeds: 1 survived, 1 timed out, 1 refused, 1 killed, 1 did not build."
        );
    }

    #[test]
    fn a_long_table_is_cut_and_names_the_file_with_every_row() {
        let rows: Vec<Row> = (1..=35)
            .map(|line| {
                Row::new(
                    "src/a.rs",
                    Some(line),
                    &change("<", "<=", "lt-to-le"),
                    "killed",
                    &[],
                    None,
                )
            })
            .collect();
        let table = render(rows, "mutant", Some(Path::new("/o/survivors.json")));
        assert_eq!(table.lines().count(), 2 + MAX_ROWS + 2);
        assert!(
            table.contains("(5 more rows: /o/survivors.json)"),
            "{table}"
        );
        assert!(table.ends_with("Totals: 35 mutants: 35 killed."), "{table}");
    }
}
