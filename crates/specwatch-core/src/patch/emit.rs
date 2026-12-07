//! Minimal deterministic YAML emitter used by surgical edits (`patch::yaml_edit`).
//!
//! Only what patch insertion needs: block mappings / sequences with a fixed 2-space step,
//! flow collections for inline replacements, and conservative scalar quoting (anything that
//! could resolve to a non-string under YAML 1.1 or 1.2 is double-quoted, JSON-escaped).

use serde_json::{Map, Value};

/// Indentation step for nested block collections.
pub const INDENT_STEP: usize = 2;

/// Emits a mapping key.
#[must_use]
pub fn emit_key(key: &str) -> String {
    emit_string(key)
}

/// Emits a scalar (`null`, booleans, numbers, strings).
///
/// Collections are emitted in flow style (see [`emit_flow`]).
#[must_use]
pub fn emit_scalar(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => emit_string(s),
        Value::Array(_) | Value::Object(_) => emit_flow(value),
    }
}

/// Emits any value on a single line using flow collections (`[a, b]`, `{k: v}`).
#[must_use]
pub fn emit_flow(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(emit_flow).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", emit_key(k), emit_flow(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        scalar => emit_scalar(scalar),
    }
}

/// Emits one block mapping entry (`<indent>key: value`) including nested block content.
/// Every emitted line ends with `newline`.
#[must_use]
pub fn emit_block_entry(key: &str, value: &Value, indent: usize, newline: &str) -> String {
    let mut out = String::new();
    push_entry(&mut out, key, value, indent, newline);
    out
}

/// Emits the content lines of a non-empty block mapping at `indent`.
#[must_use]
pub fn emit_block_map(map: &Map<String, Value>, indent: usize, newline: &str) -> String {
    let mut out = String::new();
    for (k, v) in map {
        push_entry(&mut out, k, v, indent, newline);
    }
    out
}

fn push_entry(out: &mut String, key: &str, value: &Value, indent: usize, newline: &str) {
    out.push_str(&" ".repeat(indent));
    out.push_str(&emit_key(key));
    out.push(':');
    match value {
        Value::Object(map) if !map.is_empty() => {
            out.push_str(newline);
            out.push_str(&emit_block_map(map, indent + INDENT_STEP, newline));
        }
        Value::Array(items) if !items.is_empty() => {
            out.push_str(newline);
            push_seq(out, items, indent + INDENT_STEP, newline);
        }
        other => {
            out.push(' ');
            out.push_str(&emit_flow(other));
            out.push_str(newline);
        }
    }
}

fn push_seq(out: &mut String, items: &[Value], indent: usize, newline: &str) {
    for item in items {
        match item {
            Value::Object(map) if !map.is_empty() => {
                // `- first: ...` followed by the remaining entries aligned under `first`.
                let block = emit_block_map(map, indent + INDENT_STEP, newline);
                out.push_str(&" ".repeat(indent));
                out.push_str("- ");
                out.push_str(&block[indent + INDENT_STEP..]);
            }
            other => {
                out.push_str(&" ".repeat(indent));
                out.push_str("- ");
                out.push_str(&emit_flow(other));
                out.push_str(newline);
            }
        }
    }
}

fn emit_string(s: &str) -> String {
    if is_plain_safe(s) {
        s.to_owned()
    } else {
        // A JSON string literal is a valid YAML double-quoted scalar.
        serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
    }
}

fn is_plain_safe(s: &str) -> bool {
    const RESERVED: [&str; 11] = [
        "true", "false", "null", "yes", "no", "on", "off", "y", "n", "~", "",
    ];
    let Some(first) = s.chars().next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '/') {
        return false;
    }
    if s.ends_with(' ') || RESERVED.contains(&s.to_ascii_lowercase().as_str()) {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ' ' | '(' | ')'))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::source::SourceFile;

    #[test]
    fn quotes_ambiguous_scalars() {
        assert_eq!(emit_scalar(&json!("string")), "string");
        assert_eq!(emit_scalar(&json!("TODO (specwatch)")), "TODO (specwatch)");
        assert_eq!(emit_scalar(&json!("null")), "\"null\"");
        assert_eq!(emit_scalar(&json!("Yes")), "\"Yes\"");
        assert_eq!(emit_scalar(&json!("201")), "\"201\"");
        assert_eq!(emit_scalar(&json!("a: b")), "\"a: b\"");
        assert_eq!(emit_scalar(&json!("")), "\"\"");
        assert_eq!(emit_key("application/json"), "application/json");
        assert_eq!(emit_flow(&json!(["string", "null"])), "[string, \"null\"]");
    }

    #[test]
    fn block_output_round_trips_through_the_parser() {
        let value = json!({
            "201": {
                "description": "TODO (specwatch)",
                "content": {"application/json": {"schema": {
                    "type": ["object", "null"],
                    "properties": {"id": {"type": "integer"}, "tags": {"type": "array", "items": {}}},
                    "required": ["id"],
                    "x-list": [{"a": 1, "b": [true]}, "s", 1.5]
                }}}
            }
        });
        let text = emit_block_map(value.as_object().unwrap(), 0, "\n");
        let (_, parsed) = SourceFile::parse("t.yaml", text.as_str()).unwrap();
        assert_eq!(parsed, value, "{text}");
    }
}
