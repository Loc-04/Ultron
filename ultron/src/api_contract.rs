//! The canonical wire contract of the Ultron service.
//!
//! # Why this module exists
//!
//! The Rust types in [`crate::server`] and [`crate::search`] are the single
//! source of truth for the HTTP payloads, but two other consumers speak the
//! same protocol: the Web client (`web/src/api/wire.generated.ts`) and the
//! Python bridge/CLI (`scripts/ultron_wire_generated.py`). Before this module
//! each consumer carried its own hand-written copy of the shapes, so a rename
//! on the Rust side only failed somewhere in production.
//!
//! This module describes the contract as data and renders it to TypeScript
//! and Python. The descriptions are *checked against the real types* by
//! `ultron/tests/search_response_contract.rs`, which serializes the actual
//! Rust values and validates them against the schema below, so a shape table
//! that drifts from serde fails the test instead of silently lying.
//!
//! # The workflow
//!
//! ```text
//! cargo run --no-default-features --example api_contract              # print JSON
//! cargo run --no-default-features --example api_contract -- --write   # regenerate
//! cargo run --no-default-features --example api_contract -- --check   # drift gate
//! ```
//!
//! `--check` compares the checked-in artifacts byte for byte and exits
//! non-zero on drift, so it can run in the verification gate.

use serde_json::{Value, json};

/// The stages a search passes through.
///
/// Re-exported as [`crate::server::STAGES`] for compatibility.
pub const STAGES: [&str; 4] = ["dispatch", "fetch", "evidence", "store"];

/// The `type` tag of a progress event.
pub const PROGRESS_EVENT_TYPE: &str = "query_progress";

// ---------------------------------------------------------------------------
// The schema model
// ---------------------------------------------------------------------------

/// A primitive JSON value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scalar {
    /// A JSON boolean.
    Bool,
    /// A JSON integer (`i64`, `usize`, `u128`, …).
    Int,
    /// A JSON number (`f32`, `f64`).
    Float,
    /// A JSON string.
    Str,
    /// Any JSON value (`serde_json::Value`).
    Json,
}

/// The JSON type parameter of one field.
#[derive(Debug, Clone, PartialEq)]
pub enum Schema {
    /// A primitive.
    Scalar(Scalar),
    /// A list.
    Array(Box<Schema>),
    /// A value that may be `null`.
    Nullable(Box<Schema>),
    /// An object with named fields.
    Object(ObjectSchema),
    /// A closed set of string values.
    Enum(EnumSchema),
    /// Exactly one string value (a tag).
    Literal(&'static str),
}

/// One field of an [`ObjectSchema`].
#[derive(Debug, Clone, PartialEq)]
pub struct FieldSchema {
    /// The JSON key.
    pub name: &'static str,
    /// The Rust type, for the error message and the generated docs.
    pub rust: &'static str,
    /// The wire type.
    pub schema: Schema,
    /// Whether the key is always present on the wire.
    pub required: bool,
}

/// An object shape.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectSchema {
    /// The contract name (also the TypeScript/Python type name).
    pub name: &'static str,
    /// The Rust path of the type this describes.
    pub rust: &'static str,
    /// The declared fields.
    pub fields: Vec<FieldSchema>,
    /// Fields merged into this object at the top level (`#[serde(flatten)]`
    /// equivalents, such as the handler-added `request_id`).
    pub flattened: Vec<FieldSchema>,
}

/// One variant of an [`EnumSchema`].
#[derive(Debug, Clone, PartialEq)]
pub struct EnumVariant {
    /// The Rust variant name.
    pub name: &'static str,
    /// The value serde writes.
    pub wire: &'static str,
    /// Values serde still accepts on input (legacy names).
    pub aliases: Vec<&'static str>,
}

/// A closed string set.
#[derive(Debug, Clone, PartialEq)]
pub struct EnumSchema {
    /// The contract name.
    pub name: &'static str,
    /// The Rust path of the enum (or the const array behind it).
    pub rust: &'static str,
    /// The variants.
    pub variants: Vec<EnumVariant>,
}

impl Schema {
    /// The contract name, or `anonymous` for an inline type.
    pub fn name(&self) -> &'static str {
        match self {
            Schema::Object(object) => object.name,
            Schema::Enum(enumeration) => enumeration.name,
            _ => "anonymous",
        }
    }
}

// ---------------------------------------------------------------------------
// Small constructors
// ---------------------------------------------------------------------------

/// A string.
pub fn string() -> Schema {
    Schema::Scalar(Scalar::Str)
}

/// A boolean.
pub fn boolean() -> Schema {
    Schema::Scalar(Scalar::Bool)
}

/// An integer.
pub fn integer() -> Schema {
    Schema::Scalar(Scalar::Int)
}

/// A floating-point number.
pub fn number() -> Schema {
    Schema::Scalar(Scalar::Float)
}

/// Any JSON value.
pub fn any_json() -> Schema {
    Schema::Scalar(Scalar::Json)
}

/// A list of `inner`.
pub fn array(inner: Schema) -> Schema {
    Schema::Array(Box::new(inner))
}

/// `inner` or `null`.
pub fn nullable(inner: Schema) -> Schema {
    Schema::Nullable(Box::new(inner))
}

/// A required field.
pub fn field(name: &'static str, rust: &'static str, schema: Schema) -> FieldSchema {
    FieldSchema {
        name,
        rust,
        schema,
        required: true,
    }
}

/// A field a producer may omit (serde `default`) or a handler adds later.
pub fn optional(name: &'static str, rust: &'static str, schema: Schema) -> FieldSchema {
    FieldSchema {
        name,
        rust,
        schema,
        required: false,
    }
}

/// A named object.
pub fn object(name: &'static str, rust: &'static str, fields: Vec<FieldSchema>) -> Schema {
    Schema::Object(ObjectSchema {
        name,
        rust,
        fields,
        flattened: Vec::new(),
    })
}

/// A named enum with one variant per `(wire value, aliases)` pair.
pub fn enumeration(
    name: &'static str,
    rust: &'static str,
    variants: Vec<EnumVariant>,
) -> Schema {
    Schema::Enum(EnumSchema {
        name,
        rust,
        variants,
    })
}

/// An enum variant with no legacy aliases.
pub fn variant(name: &'static str, wire: &'static str) -> EnumVariant {
    EnumVariant {
        name,
        wire,
        aliases: Vec::new(),
    }
}

/// An enum variant that also accepts legacy names on input.
pub fn variant_with_aliases(
    name: &'static str,
    wire: &'static str,
    aliases: &[&'static str],
) -> EnumVariant {
    EnumVariant {
        name,
        wire,
        aliases: aliases.to_vec(),
    }
}

// ---------------------------------------------------------------------------
// The contract
// ---------------------------------------------------------------------------

fn progress_fields() -> Vec<FieldSchema> {
    vec![
        field("request_id", "String", string()),
        field(
            "stage",
            "&'static str (one of STAGES)",
            enumeration(
                "ProgressStage",
                "server::STAGES",
                STAGES
                    .iter()
                    .map(|stage| variant(stage, stage))
                    .collect(),
            ),
        ),
        field("query", "String", string()),
        field("detail", "String", string()),
    ]
}

/// The whole contract, in dependency order.
pub fn contract() -> Vec<Schema> {
    let search_response = ObjectSchema {
        name: "SearchResponse",
        rust: "server::SearchResponse",
        fields: vec![
            field("query", "String", string()),
            field("answer", "String", string()),
            field("citations", "Vec<SearchHit>", array(object_ref("SearchHit"))),
            field(
                "evidence",
                "Vec<search::Evidence>",
                array(object_ref("Evidence")),
            ),
            field(
                "comparisons",
                "Vec<search::EvidenceComparison>",
                array(object_ref("EvidenceComparison")),
            ),
            field("sub_queries", "Vec<String>", array(string())),
            field("elapsed_ms", "u128", integer()),
            field("engines_used", "Vec<String>", array(string())),
            field("engines_failed", "Vec<String>", array(string())),
            field("stored_units", "usize", integer()),
            field("offline", "bool", boolean()),
        ],
        flattened: vec![field(
            "request_id",
            "String (added by the search handler)",
            string(),
        )],
    };

    vec![
        object(
            "SearchRequest",
            "server::SearchRequest",
            vec![
                field("query", "String", string()),
                optional("offline", "bool (serde default)", boolean()),
                optional(
                    "request_id",
                    "Option<String> (serde default)",
                    nullable(string()),
                ),
            ],
        ),
        object(
            "RecallRequest",
            "server::RecallRequest",
            vec![
                field("query", "String", string()),
                optional("limit", "Option<usize> (serde default)", nullable(integer())),
            ],
        ),
        object(
            "CancelRequest",
            "server::CancelRequest",
            vec![field("request_id", "String", string())],
        ),
        object(
            "SessionRequest",
            "server::SessionRequest",
            vec![field("token", "String", string())],
        ),
        object(
            "HandoffRedeemRequest",
            "server::HandoffRedeemRequest",
            vec![field("code", "String", string())],
        ),
        object(
            "HandoffResponse",
            "server::HandoffResponse",
            vec![
                field("code", "String", string()),
                field("expires_in", "u64", integer()),
            ],
        ),
        object(
            "DashboardQuery",
            "server::DashboardQuery",
            vec![
                optional("kind", "Option<String>", nullable(string())),
                optional("source", "Option<String>", nullable(string())),
                optional("query_id", "Option<i64>", nullable(integer())),
                optional("since", "Option<i64>", nullable(integer())),
                optional("format", "Option<String>", nullable(string())),
            ],
        ),
        object(
            "PipelineRequest",
            "server::PipelineRequest",
            vec![optional(
                "query",
                "Option<String> (serde default)",
                nullable(string()),
            )],
        ),
        object(
            "SearchHit",
            "server::SearchHit",
            vec![
                field("title", "String", string()),
                field("url", "String", string()),
                field("snippet", "String", string()),
                field("source", "String", string()),
                field("score", "f32", number()),
            ],
        ),
        object(
            "Evidence",
            "search::Evidence",
            vec![
                field("id", "String", string()),
                field("url", "String", string()),
                field("title", "String", string()),
                field("source", "String", string()),
                field("excerpt", "String", string()),
                field("start", "usize", integer()),
                field("end", "usize", integer()),
                field("score", "f32", number()),
            ],
        ),
        enumeration(
            "EvidenceRelation",
            "search::EvidenceRelation",
            vec![
                variant_with_aliases("Agree", "agree", &["Agree"]),
                variant_with_aliases(
                    "NumericDifference",
                    "numeric_difference",
                    &["NumericDifference"],
                ),
                variant_with_aliases(
                    "NegationDifference",
                    "negation_difference",
                    &["NegationDifference"],
                ),
                variant_with_aliases(
                    "TimeContextDifference",
                    "time_context_difference",
                    &["TimeContextDifference"],
                ),
                variant_with_aliases("NotComparable", "not_comparable", &["NotComparable"]),
            ],
        ),
        object(
            "EvidenceComparison",
            "search::EvidenceComparison",
            vec![
                field("left_id", "String", string()),
                field("right_id", "String", string()),
                field("left_url", "String", string()),
                field("right_url", "String", string()),
                field(
                    "relation",
                    "EvidenceRelation",
                    object_ref("EvidenceRelation"),
                ),
                field("note", "String", string()),
                field("left_value", "Option<f64>", nullable(number())),
                field("right_value", "Option<f64>", nullable(number())),
                field("unit", "Option<String>", nullable(string())),
                field("time_context", "Option<String>", nullable(string())),
            ],
        ),
        Schema::Object(search_response),
        enumeration(
            "ProgressStage",
            "server::STAGES",
            STAGES
                .iter()
                .map(|stage| variant(stage, stage))
                .collect(),
        ),
        object("Progress", "server::Progress", progress_fields()),
        Schema::Object(ObjectSchema {
            name: "ProgressEvent",
            rust: "server::emit_progress",
            fields: vec![field(
                "type",
                "&'static str",
                Schema::Literal(PROGRESS_EVENT_TYPE),
            )],
            flattened: progress_fields(),
        }),
        object(
            "RecallHit",
            "server::RecallHit",
            vec![
                field("id", "i64", integer()),
                field("title", "String", string()),
                field("snippet", "String", string()),
                field("body", "String", string()),
                field("kind", "String", string()),
                field("source", "String", string()),
                field("url", "String", string()),
                field("created_at", "i64", integer()),
                field("origin_query", "Option<String>", nullable(string())),
                field("score", "f64", number()),
            ],
        ),
        object(
            "RecallResponse",
            "server::recall",
            vec![
                field("query", "String", string()),
                field("hits", "Vec<RecallHit>", array(object_ref("RecallHit"))),
                field("count", "usize", integer()),
            ],
        ),
        object(
            "CancelResponse",
            "server::cancel",
            vec![
                field("request_id", "String", string()),
                field("cancelled", "bool", boolean()),
            ],
        ),
        object(
            "SessionResponse",
            "server::session",
            vec![field("ok", "bool", boolean())],
        ),
        object(
            "StopResponse",
            "server::stop",
            vec![
                field("stopping", "bool", boolean()),
                field("message", "String", string()),
            ],
        ),
        object(
            "ErrorEnvelope",
            "server::ApiError::into_response",
            vec![
                field("code", "&'static str", string()),
                field("message", "String", string()),
                field(
                    "request_id",
                    "String (added by response_envelope)",
                    string(),
                ),
            ],
        ),
        object(
            "ErrorResponse",
            "server::response_envelope",
            vec![field(
                "error",
                "ErrorEnvelope",
                object_ref("ErrorEnvelope"),
            )],
        ),
    ]
}

fn object_ref(name: &'static str) -> Schema {
    // A reference is resolved by name when the schema is walked; the object
    // body is empty so the reference cannot silently disagree with the
    // definition it points at.
    Schema::Object(ObjectSchema {
        name,
        rust: "",
        fields: Vec::new(),
        flattened: Vec::new(),
    })
}

/// The schema with the given contract name.
pub fn schema_named(name: &str) -> Option<Schema> {
    contract().into_iter().find(|schema| schema.name() == name)
}

/// The declared wire values of an enum, in order.
pub fn enum_wire_values(name: &str) -> Vec<&'static str> {
    match schema_named(name) {
        Some(Schema::Enum(enumeration)) => enumeration.variants.iter().map(|v| v.wire).collect(),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// JSON rendering
// ---------------------------------------------------------------------------

/// The contract as a JSON document (stable, sorted keys).
pub fn contract_json() -> String {
    serde_json::to_string_pretty(&contract_value()).expect("the contract is JSON")
}

fn contract_value() -> Value {
    Value::Array(contract().iter().map(schema_value).collect())
}

fn schema_value(schema: &Schema) -> Value {
    match schema {
        Schema::Scalar(Scalar::Bool) => json!({"kind": "bool"}),
        Schema::Scalar(Scalar::Int) => json!({"kind": "int"}),
        Schema::Scalar(Scalar::Float) => json!({"kind": "float"}),
        Schema::Scalar(Scalar::Str) => json!({"kind": "string"}),
        Schema::Scalar(Scalar::Json) => json!({"kind": "json"}),
        Schema::Array(inner) => json!({"kind": "array", "items": schema_value(inner)}),
        Schema::Nullable(inner) => json!({"kind": "nullable", "inner": schema_value(inner)}),
        Schema::Literal(value) => json!({"kind": "literal", "value": value}),
        Schema::Object(object)
            if object.fields.is_empty() && object.flattened.is_empty() && object.rust.is_empty() =>
        {
            json!({"kind": "ref", "name": object.name})
        }
        Schema::Object(object) => json!({
            "kind": "object",
            "name": object.name,
            "rust": object.rust,
            "fields": object.fields.iter().map(field_value).collect::<Vec<_>>(),
            "flattened": object.flattened.iter().map(field_value).collect::<Vec<_>>(),
        }),
        Schema::Enum(enumeration) => json!({
            "kind": "enum",
            "name": enumeration.name,
            "rust": enumeration.rust,
            "variants": enumeration.variants.iter().map(|variant| json!({
                "name": variant.name,
                "wire": variant.wire,
                "aliases": variant.aliases,
            })).collect::<Vec<_>>(),
        }),
    }
}

fn field_value(field: &FieldSchema) -> Value {
    json!({
        "name": field.name,
        "rust": field.rust,
        "required": field.required,
        "schema": schema_value(&field.schema),
    })
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Check `value` against the contract schema named `name`.
///
/// # Errors
///
/// Returns one message per mismatch, including unexpected keys, so a drifted
/// shape reports every difference at once instead of only the first.
pub fn validate_named(name: &str, value: &Value) -> Result<(), Vec<String>> {
    match schema_named(name) {
        Some(schema) => validate(&schema, value),
        None => Err(vec![format!("no contract schema named `{name}`")]),
    }
}

/// Check `value` against `schema`.
///
/// # Errors
///
/// Returns one message per mismatch.
pub fn validate(schema: &Schema, value: &Value) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    check(schema, value, "$", &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn check(schema: &Schema, value: &Value, path: &str, errors: &mut Vec<String>) {
    match schema {
        Schema::Scalar(Scalar::Bool) => {
            if !value.is_boolean() {
                unexpected(path, "a boolean", value, errors);
            }
        }
        Schema::Scalar(Scalar::Int) => {
            if !(value.is_i64() || value.is_u64()) {
                unexpected(path, "an integer", value, errors);
            }
        }
        Schema::Scalar(Scalar::Float) => {
            if !value.is_number() {
                unexpected(path, "a number", value, errors);
            }
        }
        Schema::Scalar(Scalar::Str) => {
            if !value.is_string() {
                unexpected(path, "a string", value, errors);
            }
        }
        Schema::Scalar(Scalar::Json) => {}
        Schema::Literal(expected) => match value.as_str() {
            Some(actual) if actual == *expected => {}
            _ => errors.push(format!(
                "{path}: expected the literal {expected:?}, found {}",
                describe(value)
            )),
        },
        Schema::Array(inner) => match value.as_array() {
            Some(items) => {
                for (index, item) in items.iter().enumerate() {
                    check(inner, item, &format!("{path}[{index}]"), errors);
                }
            }
            None => unexpected(path, "an array", value, errors),
        },
        Schema::Nullable(inner) => {
            if !value.is_null() {
                check(inner, value, path, errors);
            }
        }
        Schema::Enum(enumeration) => {
            let known = enumeration.variants.iter().any(|v| v.wire == value.as_str().unwrap_or_default());
            if !known {
                let expected: Vec<&str> = enumeration.variants.iter().map(|v| v.wire).collect();
                errors.push(format!(
                    "{path}: {} is not one of {} ({})",
                    describe(value),
                    enumeration.name,
                    expected.join(", ")
                ));
            }
        }
        Schema::Object(object) => {
            // A reference (`object_ref`) resolves to its named definition,
            // whatever kind that definition is (an object or an enum).
            if object.fields.is_empty() && object.flattened.is_empty() {
                match schema_named(object.name) {
                    Some(definition) => check(&definition, value, path, errors),
                    None => errors.push(format!(
                        "{path}: the contract references `{}`, which is not defined",
                        object.name
                    )),
                }
                return;
            }
            let Value::Object(map) = value else {
                unexpected(path, "an object", value, errors);
                return;
            };
            let mut known: Vec<&str> = Vec::new();
            for field in object.fields.iter().chain(object.flattened.iter()) {
                known.push(field.name);
                match map.get(field.name) {
                    Some(field_value) => check(
                        &field.schema,
                        field_value,
                        &format!("{path}.{}", field.name),
                        errors,
                    ),
                    None if field.required => errors.push(format!(
                        "{path}.{}: missing (Rust `{}`)",
                        field.name, field.rust
                    )),
                    None => {}
                }
            }
            for key in map.keys() {
                if !known.contains(&key.as_str()) {
                    errors.push(format!(
                        "{path}.{key}: unexpected key; {} does not declare it",
                        object.name
                    ));
                }
            }
        }
    }
}

fn unexpected(path: &str, expected: &str, value: &Value, errors: &mut Vec<String>) {
    errors.push(format!("{path}: expected {expected}, found {}", describe(value)));
}

fn describe(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(value) => format!("the boolean {value}"),
        Value::Number(value) => format!("the number {value}"),
        Value::String(value) => format!("the string {value:?}"),
        Value::Array(items) => format!("an array of {}", items.len()),
        Value::Object(map) => format!("an object with {} keys", map.len()),
    }
}

// ---------------------------------------------------------------------------
// Generated artifacts
// ---------------------------------------------------------------------------

/// One generated file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    /// The repository-relative path, with `/` separators.
    pub path: &'static str,
    /// The exact expected contents.
    pub contents: String,
}

/// The repository root used by the generator and the drift test.
///
/// `ULTRON_PROJECT_DIR` wins (the Docker build sets it), then the parent of
/// `CARGO_MANIFEST_DIR` when it looks like a checkout, then the current
/// directory.
pub fn workspace_root() -> std::path::PathBuf {
    if let Some(root) = std::env::var_os("ULTRON_PROJECT_DIR") {
        return std::path::PathBuf::from(root);
    }
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let parent = manifest
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| manifest.clone());
    if parent.join("web").is_dir() || parent.join("scripts").is_dir() {
        return parent;
    }
    std::env::current_dir().unwrap_or(manifest)
}

/// The generated TypeScript and Python artifacts.
pub fn generated_files() -> Vec<GeneratedFile> {
    vec![
        GeneratedFile {
            path: "web/src/api/wire.generated.ts",
            contents: typescript(),
        },
        GeneratedFile {
            path: "scripts/ultron_wire_generated.py",
            contents: python(),
        },
    ]
}

fn generated_header() -> Vec<&'static str> {
    vec![
        "Generated from ultron/src/api_contract.rs. Do not edit by hand.",
        "",
        "Regenerate from the repository root:",
        "    cargo run --no-default-features --example api_contract -- --write",
        "",
        "Check for drift:",
        "    cargo run --no-default-features --example api_contract -- --check",
    ]
}

/// The TypeScript artifact.
pub fn typescript() -> String {
    let mut out = String::new();
    for line in generated_header() {
        if line.is_empty() {
            out.push_str("//\n");
        } else {
            out.push_str(&format!("// {line}\n"));
        }
    }
    out.push('\n');
    for schema in contract() {
        match schema {
            Schema::Object(object) => ts_object(&mut out, &object),
            Schema::Enum(enumeration) => ts_enum(&mut out, &enumeration),
            _ => unreachable!("every top-level contract entry is a named type"),
        }
    }
    out
}

fn ts_object(out: &mut String, object: &ObjectSchema) {
    out.push_str(&format!("/** `{}` */\nexport interface {} {{\n", object.rust, object.name));
    for field in object.fields.iter().chain(object.flattened.iter()) {
        let optional = if field.required { "" } else { "?" };
        out.push_str(&format!(
            "  {}{}: {};\n",
            field.name,
            optional,
            ts_type(&field.schema)
        ));
    }
    out.push_str("}\n\n");
}

fn ts_enum(out: &mut String, enumeration: &EnumSchema) {
    out.push_str(&format!("/** `{}` */\nexport type {} =\n", enumeration.rust, enumeration.name));
    for (index, variant) in enumeration.variants.iter().enumerate() {
        let separator = if index + 1 == enumeration.variants.len() {
            ";"
        } else {
            ""
        };
        out.push_str(&format!("  | \"{}\"{}\n", variant.wire, separator));
    }
    out.push('\n');
}

fn ts_type(schema: &Schema) -> String {
    match schema {
        Schema::Scalar(Scalar::Bool) => "boolean".to_string(),
        Schema::Scalar(Scalar::Int | Scalar::Float) => "number".to_string(),
        Schema::Scalar(Scalar::Str) => "string".to_string(),
        Schema::Scalar(Scalar::Json) => "unknown".to_string(),
        Schema::Literal(value) => format!("\"{value}\""),
        Schema::Array(inner) => {
            let inner = ts_type(inner);
            if inner.contains(" | ") {
                format!("({inner})[]")
            } else {
                format!("{inner}[]")
            }
        }
        Schema::Nullable(inner) => format!("{} | null", ts_type(inner)),
        Schema::Object(object) => object.name.to_string(),
        Schema::Enum(enumeration) => enumeration.name.to_string(),
    }
}

/// The Python artifact.
pub fn python() -> String {
    let mut out = String::new();
    out.push_str("\"\"\"");
    out.push_str(&generated_header().join("\n"));
    out.push_str("\"\"\"\n\n");
    out.push_str("from __future__ import annotations\n\n");
    out.push_str("from typing import Any, Literal, NotRequired, TypedDict\n\n");
    for schema in contract() {
        match schema {
            Schema::Object(object) => py_object(&mut out, &object),
            Schema::Enum(enumeration) => py_enum(&mut out, &enumeration),
            _ => unreachable!("every top-level contract entry is a named type"),
        }
    }
    out
}

fn py_object(out: &mut String, object: &ObjectSchema) {
    out.push_str(&format!(
        "class {}(TypedDict):\n    \"\"\"`{}`\"\"\"\n\n",
        object.name, object.rust
    ));
    if object.fields.is_empty() && object.flattened.is_empty() {
        out.push_str("    pass\n\n");
        return;
    }
    for field in object.fields.iter().chain(object.flattened.iter()) {
        let ty = py_type(&field.schema);
        if field.required {
            out.push_str(&format!("    {}: {}\n", field.name, ty));
        } else {
            out.push_str(&format!("    {}: NotRequired[{}]\n", field.name, ty));
        }
    }
    out.push('\n');
}

fn py_enum(out: &mut String, enumeration: &EnumSchema) {
    let values: Vec<String> = enumeration
        .variants
        .iter()
        .map(|variant| format!("\"{}\"", variant.wire))
        .collect();
    out.push_str(&format!(
        "# `{}`\n{} = Literal[{}]\n\n",
        enumeration.rust,
        enumeration.name,
        values.join(", ")
    ));
}

fn py_type(schema: &Schema) -> String {
    match schema {
        Schema::Scalar(Scalar::Bool) => "bool".to_string(),
        Schema::Scalar(Scalar::Int) => "int".to_string(),
        Schema::Scalar(Scalar::Float) => "float".to_string(),
        Schema::Scalar(Scalar::Str) => "str".to_string(),
        Schema::Scalar(Scalar::Json) => "Any".to_string(),
        Schema::Literal(value) => format!("Literal[\"{value}\"]"),
        Schema::Array(inner) => format!("list[{}]", py_type(inner)),
        Schema::Nullable(inner) => format!("{} | None", py_type(inner)),
        Schema::Object(object) => object.name.to_string(),
        Schema::Enum(enumeration) => enumeration.name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_contract_name_is_unique_and_every_field_is_declared_once() {
        let mut names = Vec::new();
        for schema in contract() {
            let name = schema.name();
            assert!(!names.contains(&name), "duplicate contract name: {name}");
            names.push(name);
            if let Schema::Object(object) = schema {
                let mut fields = Vec::new();
                for field in object.fields.iter().chain(object.flattened.iter()) {
                    assert!(
                        !fields.contains(&field.name),
                        "{name} declares `{}` twice",
                        field.name
                    );
                    fields.push(field.name);
                }
            }
        }
    }

    #[test]
    fn generated_artifacts_are_not_empty_and_end_with_a_newline() {
        for file in generated_files() {
            assert!(!file.contents.is_empty(), "{} is empty", file.path);
            assert!(file.contents.ends_with('\n'), "{} has no final newline", file.path);
        }
    }
}
