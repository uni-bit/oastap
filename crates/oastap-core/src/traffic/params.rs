//! Query-string parsing and strict OpenAPI parameter type coercion (`integer`, `number`,
//! `boolean`, `array`).

use std::collections::BTreeMap;

use serde_json::{Number, Value};
use thiserror::Error;

/// Specification-independent target type hint for coercing HTTP string parameters into JSON values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoerceType {
    String,
    Integer,
    Number,
    Boolean,
    Array(Box<CoerceType>),
    Any,
}

/// Error returned when a parameter string cannot be strictly coerced to the expected type.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CoerceError {
    #[error("expected integer value, got `{0}`")]
    InvalidInteger(String),
    #[error("expected number value, got `{0}`")]
    InvalidNumber(String),
    #[error("expected boolean (`true` or `false`), got `{0}`")]
    InvalidBoolean(String),
}

/// Parses the query string portion of a `path_and_query` into an ordered map preserving
/// repeated parameter occurrences (`?tag=a&tag=b`). Keys and values are form-decoded.
#[must_use]
pub fn parse_query_params(path_and_query: &str) -> BTreeMap<String, Vec<String>> {
    parse_raw_query_params(path_and_query)
        .into_iter()
        .map(|(k, values)| {
            let decoded = values.iter().map(|v| decode_query_component(v)).collect();
            (k, decoded)
        })
        .collect()
}

/// Parses the query string like [`parse_query_params`], but keeps each value exactly as it
/// appeared on the wire (still percent-encoded). Keys are form-decoded.
///
/// Delimiters of non-exploded arrays (`?tag=a,b`) must be found before decoding, otherwise an
/// escaped `%2C` inside an element would be mistaken for a delimiter.
#[must_use]
pub fn parse_raw_query_params(path_and_query: &str) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let without_frag = path_and_query.split('#').next().unwrap_or(path_and_query);
    let Some((_, query)) = without_frag.split_once('?') else {
        return map;
    };
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (raw_key, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        map.entry(decode_query_component(raw_key))
            .or_default()
            .push(raw_value.to_owned());
    }
    map
}

/// Decodes one `application/x-www-form-urlencoded` component (`+` is a space).
#[must_use]
pub fn decode_query_component(raw: &str) -> String {
    // `raw` never contains `&` (pairs are split first); the leading `=` makes all of it the value.
    form_urlencoded::parse(format!("={raw}").as_bytes())
        .next()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

/// Splits a still-encoded parameter value on unescaped `,` delimiters and decodes each
/// element with `decode`. An empty value yields no elements.
#[must_use]
pub fn split_delimited(raw: &str, decode: impl Fn(&str) -> String) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(',').map(decode).collect()
}

/// Coerces raw HTTP parameter value(s) into a `serde_json::Value` according to `target_type`
/// and `explode` semantics (`form` style).
///
/// # Errors
///
/// Returns [`CoerceError`] if strict `integer`, `number`, or `boolean` parsing fails.
pub fn coerce_param_value(
    raw_values: &[&str],
    target_type: &CoerceType,
    explode: bool,
) -> Result<Value, CoerceError> {
    match target_type {
        CoerceType::Array(elem_ty) => {
            let elements: Vec<&str> = if explode {
                raw_values.to_vec()
            } else {
                raw_values
                    .iter()
                    .flat_map(|v| {
                        if v.is_empty() {
                            Vec::new()
                        } else {
                            v.split(',').collect::<Vec<_>>()
                        }
                    })
                    .collect()
            };
            let mut arr = Vec::with_capacity(elements.len());
            for elem in elements {
                arr.push(coerce_scalar(elem, elem_ty)?);
            }
            Ok(Value::Array(arr))
        }
        scalar_ty => {
            let first = raw_values.first().copied().unwrap_or_default();
            coerce_scalar(first, scalar_ty)
        }
    }
}

fn coerce_scalar(raw: &str, target: &CoerceType) -> Result<Value, CoerceError> {
    match target {
        CoerceType::String | CoerceType::Any => Ok(Value::String(raw.to_owned())),
        CoerceType::Boolean => match raw {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(CoerceError::InvalidBoolean(raw.to_owned())),
        },
        CoerceType::Integer => {
            if let Ok(i) = raw.parse::<i64>() {
                Ok(Value::Number(Number::from(i)))
            } else if let Ok(u) = raw.parse::<u64>() {
                Ok(Value::Number(Number::from(u)))
            } else {
                Err(CoerceError::InvalidInteger(raw.to_owned()))
            }
        }
        CoerceType::Number => {
            if let Ok(i) = raw.parse::<i64>() {
                return Ok(Value::Number(Number::from(i)));
            }
            let parsed = raw
                .parse::<f64>()
                .map_err(|_| CoerceError::InvalidNumber(raw.to_owned()))?;
            if !parsed.is_finite() {
                return Err(CoerceError::InvalidNumber(raw.to_owned()));
            }
            Number::from_f64(parsed)
                .map(Value::Number)
                .ok_or_else(|| CoerceError::InvalidNumber(raw.to_owned()))
        }
        CoerceType::Array(inner) => coerce_param_value(&[raw], inner, true),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn coerces_scalars_and_query_arrays() {
        let q = parse_query_params("/pets?limit=10&tags=cat&tags=dog");
        assert_eq!(q["limit"], vec!["10"]);
        assert_eq!(q["tags"], vec!["cat", "dog"]);

        assert_eq!(
            coerce_param_value(&["42"], &CoerceType::Integer, true).unwrap(),
            json!(42)
        );
        assert!(coerce_param_value(&["42.5"], &CoerceType::Integer, true).is_err());
        assert_eq!(
            coerce_param_value(&["true"], &CoerceType::Boolean, true).unwrap(),
            json!(true)
        );
        assert!(coerce_param_value(&["yes"], &CoerceType::Boolean, true).is_err());

        let exploded = coerce_param_value(
            &["1", "2"],
            &CoerceType::Array(Box::new(CoerceType::Integer)),
            true,
        )
        .unwrap();
        assert_eq!(exploded, json!([1, 2]));

        let csv = coerce_param_value(
            &["1,2,3"],
            &CoerceType::Array(Box::new(CoerceType::Integer)),
            false,
        )
        .unwrap();
        assert_eq!(csv, json!([1, 2, 3]));
    }

    /// CR-013: `%2C` is data inside an element, only a raw `,` is a delimiter.
    #[test]
    fn raw_query_values_keep_escaped_delimiters() {
        let raw = parse_raw_query_params("/p?tag=a%2Cb,c+d&na%6De=x%20y&flag");
        assert_eq!(raw["tag"], vec!["a%2Cb,c+d"]);
        assert_eq!(raw["name"], vec!["x%20y"]);
        assert_eq!(raw["flag"], vec![""]);

        let elements = split_delimited(&raw["tag"][0], decode_query_component);
        assert_eq!(elements, vec!["a,b", "c d"]);
        assert!(split_delimited("", decode_query_component).is_empty());

        let decoded = parse_query_params("/p?tag=a%2Cb,c+d");
        assert_eq!(decoded["tag"], vec!["a,b,c d"]);
    }
}
