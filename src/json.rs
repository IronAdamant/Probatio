//! A JSON subset reader and writer for envelopes and out-dir files.
//! Objects keep the order they were built in.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl Value {
    pub fn object(entries: Vec<(&str, Value)>) -> Value {
        Value::Object(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(value) => Some(*value),
            Value::Float(value) if value.fract() == 0.0 => Some(*value as i64),
            _ => None,
        }
    }
}

pub fn stringify(value: &Value) -> String {
    let mut out = String::new();
    write_pretty(&mut out, value, 0);
    out.push('\n');
    out
}

/// One JSON value with no extra whitespace. MCP writes one of these per line.
pub fn stringify_compact(value: &Value) -> String {
    let mut out = String::new();
    write_compact(&mut out, value);
    out
}

fn write_compact(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Int(number) => out.push_str(&number.to_string()),
        Value::Float(number) => out.push_str(&format_float(*number)),
        Value::String(text) => push_string(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_compact(out, item);
            }
            out.push(']');
        }
        Value::Object(entries) => {
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                push_string(out, key);
                out.push(':');
                write_compact(out, item);
            }
            out.push('}');
        }
    }
}

fn write_pretty(out: &mut String, value: &Value, indent: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Int(number) => out.push_str(&number.to_string()),
        Value::Float(number) => out.push_str(&format_float(*number)),
        Value::String(text) => push_string(out, text),
        Value::Array(items) if items.is_empty() => out.push_str("[]"),
        Value::Array(items) => {
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                push_indent(out, indent + 1);
                write_pretty(out, item, indent + 1);
                if index + 1 != items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push(']');
        }
        Value::Object(entries) if entries.is_empty() => out.push_str("{}"),
        Value::Object(entries) => {
            out.push_str("{\n");
            for (index, (key, item)) in entries.iter().enumerate() {
                push_indent(out, indent + 1);
                push_string(out, key);
                out.push_str(": ");
                write_pretty(out, item, indent + 1);
                if index + 1 != entries.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push('}');
        }
    }
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("  ");
    }
}

fn push_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
}

fn format_float(number: f64) -> String {
    if !number.is_finite() {
        return "null".to_string();
    }
    if number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{number:.1}")
    } else {
        let text = format!("{number}");
        if text.contains('.') || text.contains('e') || text.contains('E') {
            text
        } else {
            format!("{text}.0")
        }
    }
}

/// Maximum nested array/object depth permitted by the JSON parser to prevent stack overflow.
pub const MAX_JSON_DEPTH: usize = crate::velum::json::MAX_NESTING_DEPTH;

/// Strict RFC 8259 JSON parser delegated to embedded `velum::json` (supports UTF-16 surrogate
/// pairs, `\b`/`\f`, rejects non-finite overflow floats like `1e9999`, unescaped control chars,
/// and enforces depth <= 128).
pub fn parse(input: &str) -> Result<Value, String> {
    crate::velum::json::JsonValue::parse(input)
        .map(|v| crate::conventions::velum_to_value(&v))
        .map_err(|e| e.to_string())
}

/// Read the five envelope fields. Extra keys are ignored by the caller.
pub fn envelope_fields(value: &Value) -> Result<(i64, bool, String, String, Value), String> {
    let version = value
        .get("schemaVersion")
        .and_then(Value::as_int)
        .ok_or("missing schemaVersion")?;
    let ok = value
        .get("ok")
        .and_then(Value::as_bool)
        .ok_or("missing ok")?;
    let summary = value
        .get("summary")
        .and_then(Value::as_str)
        .ok_or("missing summary")?
        .to_string();
    let next = value
        .get("next")
        .and_then(Value::as_str)
        .ok_or("missing next")?
        .to_string();
    let next_call = value.get("nextCall").cloned().ok_or("missing nextCall")?;
    Ok((version, ok, summary, next, next_call))
}

pub fn object_map(value: &Value) -> BTreeMap<String, Value> {
    match value {
        Value::Object(entries) => entries.iter().cloned().collect(),
        _ => BTreeMap::new(),
    }
}
