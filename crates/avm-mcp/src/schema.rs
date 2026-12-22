// SPDX-License-Identifier: Apache-2.0

//! Checks tool arguments against the tool's input schema. Only the JSON
//! Schema keywords that A-VM's tools use are understood: `type` (one or a
//! list), `properties`, `required`, `additionalProperties: false`, `items`,
//! `enum`, `minimum`, `maximum`, `minLength`, `maxLength`. A tool's schema is
//! the single description of its arguments; the agent sees the same one.

use serde_json::Value;

/// Checks `value` against `schema`; the error names the offending field.
pub fn check(schema: &Value, value: &Value) -> Result<(), String> {
    check_at(schema, value, "")
}

fn field(path: &str) -> String {
    if path.is_empty() {
        "the arguments".to_owned()
    } else {
        format!("`{path}`")
    }
}

fn type_matches(ty: &str, v: &Value) -> bool {
    match ty {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "null" => v.is_null(),
        _ => false,
    }
}

fn check_at(schema: &Value, v: &Value, path: &str) -> Result<(), String> {
    match &schema["type"] {
        Value::String(ty) if !type_matches(ty, v) => {
            return Err(format!("{} must be of type {ty}", field(path)));
        }
        Value::Array(tys)
            if !tys
                .iter()
                .any(|t| t.as_str().is_some_and(|t| type_matches(t, v))) =>
        {
            let names: Vec<_> = tys.iter().filter_map(Value::as_str).collect();
            return Err(format!(
                "{} must be of type {}",
                field(path),
                names.join(" or ")
            ));
        }
        _ => {}
    }
    if let Some(options) = schema["enum"].as_array()
        && !options.contains(v)
    {
        let names: Vec<_> = options.iter().map(Value::to_string).collect();
        return Err(format!(
            "{} must be one of {}",
            field(path),
            names.join(", ")
        ));
    }
    if let Some(n) = v.as_f64() {
        if let Some(min) = schema["minimum"].as_f64()
            && n < min
        {
            return Err(format!("{} must be at least {min}", field(path)));
        }
        if let Some(max) = schema["maximum"].as_f64()
            && n > max
        {
            return Err(format!("{} must be at most {max}", field(path)));
        }
    }
    if let Some(s) = v.as_str() {
        let len = s.chars().count() as u64;
        if let Some(min) = schema["minLength"].as_u64()
            && len < min
        {
            return Err(format!(
                "{} must have at least {min} characters",
                field(path)
            ));
        }
        if let Some(max) = schema["maxLength"].as_u64()
            && len > max
        {
            return Err(format!(
                "{} must have at most {max} characters",
                field(path)
            ));
        }
    }
    if let Some(items) = v.as_array() {
        for (i, item) in items.iter().enumerate() {
            check_at(&schema["items"], item, &format!("{path}[{i}]"))?;
        }
    }
    if let Some(obj) = v.as_object() {
        let props = schema["properties"].as_object();
        for name in schema["required"].as_array().into_iter().flatten() {
            let name = name.as_str().unwrap_or_default();
            if !obj.contains_key(name) {
                return Err(format!("{} is required", field(&join(path, name))));
            }
        }
        for (name, item) in obj {
            match props.and_then(|p| p.get(name)) {
                Some(s) => check_at(s, item, &join(path, name))?,
                None if schema["additionalProperties"] == false => {
                    return Err(format!("unknown argument {}", field(&join(path, name))));
                }
                None => {}
            }
        }
    }
    Ok(())
}

fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}.{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "vm": { "type": "string", "minLength": 1, "maxLength": 4 },
                "secs": { "type": "integer", "minimum": 1, "maximum": 600 },
                "shell": { "type": "string", "enum": ["sh", "powershell"] },
                "args": { "type": "array", "items": { "type": "string" } },
                "note": { "type": ["string", "null"] }
            },
            "required": ["vm"],
            "additionalProperties": false
        })
    }

    #[test]
    fn valid_arguments_pass() {
        check(&schema(), &json!({"vm": "web"})).unwrap();
        check(
            &schema(),
            &json!({"vm": "w", "secs": 600, "shell": "sh", "args": ["a"], "note": null}),
        )
        .unwrap();
        check(
            &json!({"type": "object", "additionalProperties": false}),
            &json!({}),
        )
        .unwrap();
    }

    #[test]
    fn findings_name_the_field() {
        let err = |v: Value| check(&schema(), &v).unwrap_err();
        assert_eq!(err(json!({})), "`vm` is required");
        assert_eq!(err(json!({"vm": 1})), "`vm` must be of type string");
        assert_eq!(
            err(json!({"vm": ""})),
            "`vm` must have at least 1 characters"
        );
        assert_eq!(
            err(json!({"vm": "toolong"})),
            "`vm` must have at most 4 characters"
        );
        assert_eq!(
            err(json!({"vm": "a", "secs": 0})),
            "`secs` must be at least 1"
        );
        assert_eq!(
            err(json!({"vm": "a", "secs": 1.5})),
            "`secs` must be of type integer"
        );
        assert_eq!(
            err(json!({"vm": "a", "shell": "bash"})),
            "`shell` must be one of \"sh\", \"powershell\""
        );
        assert_eq!(
            err(json!({"vm": "a", "args": ["x", 2]})),
            "`args[1]` must be of type string"
        );
        assert_eq!(
            err(json!({"vm": "a", "note": 3})),
            "`note` must be of type string or null"
        );
        assert_eq!(
            err(json!({"vm": "a", "extra": 1})),
            "unknown argument `extra`"
        );
        assert_eq!(err(json!([])), "the arguments must be of type object");
    }
}
