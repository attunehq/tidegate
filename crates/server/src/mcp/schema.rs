//! Tool schemas, from the same utoipa derives that describe the API in its OpenAPI document.
//!
//! utoipa writes OpenAPI 3.1 schemas, which are JSON Schema 2020-12, MCP's default dialect. The
//! one difference is where named schemas live: OpenAPI refers to `#/components/schemas/X`, and a
//! standalone JSON Schema keeps them under its own `$defs`. So a tool's schema is the type's
//! schema, with every schema it names copied under `$defs` and each reference pointed there.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use utoipa::ToSchema;
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::Schema;

/// Where OpenAPI keeps named schemas.
const OPENAPI_REFS: &str = "#/components/schemas/";

/// Where a standalone JSON Schema keeps them.
const DEFS_REFS: &str = "#/$defs/";

/// `T`'s JSON Schema, standalone: its named schemas under `$defs`.
pub(crate) fn json_schema<T: ToSchema>() -> Value {
    let mut named: Vec<(String, RefOr<Schema>)> = Vec::new();
    T::schemas(&mut named);
    let mut root = to_json(&T::schema());
    if let Some(object) = root.as_object_mut()
        && !named.is_empty()
    {
        // A BTreeMap, so each name appears once and the output is the same on every run.
        let defs: BTreeMap<String, Value> = named
            .into_iter()
            .map(|(name, schema)| (name, to_json(&schema)))
            .collect();
        object.insert(
            "$defs".to_owned(),
            Value::Object(defs.into_iter().collect()),
        );
    }
    standardize(&mut root);
    root
}

/// A utoipa schema as JSON. utoipa's schemas are plain data, so this can't fail; were it ever
/// to, the schema would read as `{}`, which accepts anything, rather than take the server down.
fn to_json(schema: &RefOr<Schema>) -> Value {
    serde_json::to_value(schema).unwrap_or_else(|_error| Value::Object(Map::new()))
}

/// The formats OpenAPI adds to numbers (`int64` for a `u64` field, and so on). JSON Schema
/// defines none of them, and a strict validator, as some MCP clients run on output schemas,
/// refuses a schema with a format it doesn't know. The bounds say what they would.
const OPENAPI_NUMBER_FORMATS: [&str; 10] = [
    "int8", "int16", "int32", "int64", "uint8", "uint16", "uint32", "uint64", "float", "double",
];

/// Rewrites every `$ref` to `#/components/schemas/X` as `#/$defs/X`, and drops OpenAPI's
/// number formats, throughout `value`.
fn standardize(value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        let openapi_format = object
            .get("format")
            .and_then(Value::as_str)
            .is_some_and(|format| OPENAPI_NUMBER_FORMATS.contains(&format));
        if openapi_format {
            object.remove("format");
        }
        for (key, inner) in object.iter_mut() {
            if key == "$ref"
                && let Some(name) = inner.as_str().and_then(|r| r.strip_prefix(OPENAPI_REFS))
            {
                *inner = Value::String(format!("{DEFS_REFS}{name}"));
            } else {
                standardize(inner);
            }
        }
    } else if let Some(array) = value.as_array_mut() {
        for inner in array {
            standardize(inner);
        }
    }
}
