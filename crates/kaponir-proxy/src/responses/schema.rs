use super::egress::{Checker, Path, Trust};
use super::{Result, Unsupported, check, fields, ident, optional, word};
use crate::state::Cx;
use serde_json::Value;

const BOUNDS: &[&str] = &[
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "minimum",
    "maximum",
];
const COMPOSITES: &[&str] = &["anyOf", "oneOf", "allOf"];
pub(super) fn validate(s: &Value, depth: usize) -> Result<()> {
    check(depth < 32, "Function parameter schema is too deep")?;
    fields(
        s,
        &[
            "type",
            "properties",
            "required",
            "additionalProperties",
            "items",
            "description",
            "title",
            "enum",
            "const",
            "anyOf",
            "oneOf",
            "allOf",
            "minLength",
            "maxLength",
            "minimum",
            "maximum",
            "minItems",
            "maxItems",
        ],
        "Unsupported function schema keyword (no external references or opaque extensions)",
    )?;
    let scalar = |v: &Value| {
        word(
            v,
            &[
                "null", "object", "boolean", "string", "number", "integer", "array",
            ],
        )
    };
    check(
        optional(s, "type", |v| {
            scalar(v)
                || v.as_array()
                    .is_some_and(|a| !a.is_empty() && a.iter().all(scalar))
        }),
        "Unsupported function schema type",
    )?;
    for k in ["description", "title"] {
        check(
            optional(s, k, Value::is_string),
            "Schema title and description must be text",
        )?;
    }
    for &k in BOUNDS {
        check(
            optional(
                s,
                k,
                if matches!(k, "minimum" | "maximum") {
                    Value::is_number
                } else {
                    Value::is_u64
                },
            ),
            "Invalid schema bound",
        )?;
    }
    let scalar = |v: &Value| !v.is_array() && !v.is_object();
    check(
        optional(s, "enum", |v| {
            v.as_array().is_some_and(|a| a.iter().all(scalar))
        }) && optional(s, "const", scalar),
        "Only scalar schema enums and constants are supported",
    )?;
    if let Some(p) = s.get("properties") {
        for (key, value) in p
            .as_object()
            .ok_or(Unsupported("Schema properties must be an object"))?
        {
            check(
                ident(key),
                "Schema property names must be ordinary identifiers",
            )?;
            validate(value, depth + 1)?;
        }
    }
    check(
        optional(s, "required", |v| {
            v.as_array()
                .is_some_and(|a| a.iter().all(|v| v.as_str().is_some_and(ident)))
        }),
        "Invalid schema required property",
    )?;
    for &k in COMPOSITES {
        if let Some(v) = s.get(k) {
            for child in v
                .as_array()
                .ok_or(Unsupported("Invalid composite schema"))?
            {
                validate(child, depth + 1)?;
            }
        }
    }
    if let Some(v) = s.get("items") {
        validate(v, depth + 1)?;
    }
    if let Some(v) = s.get("additionalProperties").filter(|v| !v.is_boolean()) {
        validate(v, depth + 1)?;
    }
    Ok(())
}
pub(super) fn stable(s: &str, cx: &mut Cx<'_>) -> anyhow::Result<()> {
    if cx.mask(s)? != s {
        return Err(Unsupported(
            "A Responses identifier, number or JSON key matches a protection rule",
        )
        .into());
    }
    Ok(())
}
pub(super) fn structural(v: &Value, cx: &mut Cx<'_>) -> anyhow::Result<()> {
    if let Some(s) = v.as_str() {
        stable(s, cx)?;
    }
    if let Some(n) = v.as_number() {
        stable(&n.to_string(), cx)?;
    }
    Ok(())
}
pub(super) fn mask_data(
    v: &mut Value,
    path: &Path,
    trust: &mut Trust,
    cx: &mut Cx<'_>,
) -> anyhow::Result<()> {
    data(v, path, None, trust, cx)
}
fn data(
    v: &mut Value,
    path: &Path,
    field: Option<&str>,
    trust: &mut Trust,
    cx: &mut Cx<'_>,
) -> anyhow::Result<()> {
    match v {
        Value::String(s) => trust.mask(path, s, field, cx)?,
        Value::Array(a) => {
            for (i, x) in a.iter_mut().enumerate() {
                data(x, &path.index(i), field, trust, cx)?;
            }
        }
        Value::Object(o) => {
            let named = o.get("name").and_then(Value::as_str).map(str::to_owned);
            for (key, x) in o {
                stable(key, cx)?;
                let field = if key == "value" {
                    named.as_deref().unwrap_or(key)
                } else {
                    key
                };
                data(x, &path.child(key), Some(field), trust, cx)?;
            }
        }
        Value::Number(n) => {
            let s = n.to_string();
            let masked = if let Some(k) = field {
                cx.mask_tool_field(k, &s)?
            } else {
                cx.mask(&s)?
            };
            if masked != s {
                return Err(Unsupported(
                    "Protected function data cannot be sent without changing its numeric type",
                )
                .into());
            }
        }
        _ => {}
    }
    Ok(())
}
pub(super) fn mask(
    s: &mut Value,
    path: &Path,
    trust: &mut Trust,
    cx: &mut Cx<'_>,
) -> anyhow::Result<()> {
    mask_for(s, path, None, trust, cx)
}
fn mask_for(
    s: &mut Value,
    path: &Path,
    field: Option<&str>,
    trust: &mut Trust,
    cx: &mut Cx<'_>,
) -> anyhow::Result<()> {
    for key in ["title", "description"] {
        if let Some(v) = s.get_mut(key) {
            trust.field(&path.child(key), v, cx)?;
        }
    }
    for &k in BOUNDS {
        structural(&s[k], cx)?;
    }
    for key in ["const", "enum"] {
        if let Some(v) = s.get_mut(key) {
            data(v, &path.child(key), field, trust, cx)?;
        }
    }
    if let Some(p) = s.get_mut("properties").and_then(Value::as_object_mut) {
        for (key, v) in p {
            stable(key, cx)?;
            mask_for(
                v,
                &path.child("properties").child(key),
                Some(key),
                trust,
                cx,
            )?;
        }
    }
    for name in s["required"].as_array().into_iter().flatten() {
        structural(name, cx)?;
    }
    for &k in COMPOSITES {
        if let Some(children) = s.get_mut(k).and_then(Value::as_array_mut) {
            for (i, v) in children.iter_mut().enumerate() {
                mask_for(v, &path.child(k).index(i), field, trust, cx)?;
            }
        }
    }
    for k in ["items", "additionalProperties"] {
        if let Some(v) = s.get_mut(k).filter(|v| v.is_object()) {
            mask_for(v, &path.child(k), field, trust, cx)?;
        }
    }
    Ok(())
}
pub(super) fn check_wire(s: &Value, path: &Path, check: &Checker<'_>) -> anyhow::Result<()> {
    for k in ["title", "description"] {
        check.content(&path.child(k), &s[k], false)?;
    }
    for &k in BOUNDS {
        check.structural(&s[k])?;
    }
    for k in ["const", "enum"] {
        if let Some(v) = s.get(k) {
            check.data(&path.child(k), v)?;
        }
    }
    if let Some(p) = s["properties"].as_object() {
        for (key, v) in p {
            check.literal(key)?;
            check_wire(v, &path.child("properties").child(key), check)?;
        }
    }
    for v in s["required"].as_array().into_iter().flatten() {
        check.structural(v)?;
    }
    for &k in COMPOSITES {
        for (i, v) in s[k].as_array().into_iter().flatten().enumerate() {
            check_wire(v, &path.child(k).index(i), check)?;
        }
    }
    for k in ["items", "additionalProperties"] {
        if let Some(v) = s.get(k).filter(|v| v.is_object()) {
            check_wire(v, &path.child(k), check)?;
        }
    }
    Ok(())
}
