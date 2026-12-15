//! Host-only admission of one MCP server's discovered catalog
//! (ported from the P1a boundary, D-1422/D-1425/D-1437).
//!
//! Admission is the intersection of three independent checks:
//! the operator's per-tool policy in [`phlow_config`] must name
//! the tool, the tool's schema must fit the checked keyword
//! subset (with the D-1437 numeric rules), and the read
//! classification in [`crate::client_policy`] must admit it under
//! the host-selected [`ReadScope`]. Every discovered tool the
//! operator did not name is dropped silently; every named tool
//! that fails a check fails the whole admission — a partial
//! catalog is never exposed.
//!
//! Not ported: the P1a file pins and process supervision. Those
//! belonged to the seat's own client/process stack, which main's
//! [`crate::McpClient`] superseded; the client owns spawn and
//! teardown now.
//!
//! [`wire_arguments`] is the dispatch-side half: it binds the
//! host-only arguments (workspace, fixed args) into a model call,
//! refuses any model attempt to supply them, validates the
//! `path_arg` value for workspace containment, and validates the
//! final object against the admitted schema.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use phlow_config::McpServerConfig;
use rmcp::model::Tool;
use serde_json::{Map, Value};

use crate::client_policy::{ReadAdmission, ReadScope, classify_read};

/// Largest admitted tool schema, serialized.
const SCHEMA_BYTES_MAX: usize = 8 * 1024;
/// Schema nodes visited while admitting one schema.
const SCHEMA_NODES_MAX: usize = 1024;
/// Deepest schema nesting admitted.
const SCHEMA_DEPTH_MAX: usize = 16;
/// Largest tool description admitted.
const DESCRIPTION_BYTES_MAX: usize = 1024;

/// Why admission or argument wiring refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionError {
    /// The discovered catalog does not match the registration
    /// (duplicate names, an over-long description, or a named
    /// tool the server did not offer).
    Catalog,
    /// A schema or policy check failed closed.
    Policy,
    /// Model-supplied arguments collide with host-bound values
    /// or fail the admitted schema.
    Arguments,
}

impl fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AdmissionError::Catalog => write!(f, "MCP catalog does not match the registration"),
            AdmissionError::Policy => write!(f, "MCP tool refused by admission policy"),
            AdmissionError::Arguments => write!(f, "MCP tool arguments refused"),
        }
    }
}

impl std::error::Error for AdmissionError {}

/// One admitted tool: its checked schema and read classification.
#[derive(Debug, Clone, PartialEq)]
pub struct AdmittedTool {
    /// The discovered input schema, admitted by [`check_schema`].
    pub schema: Value,
    /// The read classification the dispatcher must honour.
    pub admission: ReadAdmission,
    /// The discovered description, length-checked at admission.
    pub description: Option<String>,
}

/// Admit the tools of one registration. `scope` is selected by
/// the host after verifying the server's identity — never from
/// anything the server itself claims (D-1430).
pub fn admit(
    config: &McpServerConfig,
    scope: ReadScope,
    tools: &[Tool],
) -> Result<BTreeMap<String, AdmittedTool>, AdmissionError> {
    let mut names = BTreeSet::new();
    let mut admitted = BTreeMap::new();
    for tool in tools {
        if !names.insert(tool.name.as_ref()) {
            return Err(AdmissionError::Catalog);
        }
        let Some(policy) = config.tools().get(tool.name.as_ref()) else {
            continue;
        };
        let admission =
            classify_read(scope, tool).map_err(|_| AdmissionError::Policy)?;
        if tool
            .description
            .as_ref()
            .is_some_and(|text| text.len() > DESCRIPTION_BYTES_MAX)
        {
            return Err(AdmissionError::Catalog);
        }
        let schema = Value::Object((*tool.input_schema).clone());
        check_schema(&schema)?;
        let properties = schema["properties"]
            .as_object()
            .ok_or(AdmissionError::Policy)?;
        if !properties.contains_key(policy.bind_workspace())
            || policy
                .fixed_args()
                .keys()
                .any(|key| !properties.contains_key(key) || key == policy.bind_workspace())
            || policy.path_arg().is_some_and(|key| {
                !properties.contains_key(key)
                    || key == policy.bind_workspace()
                    || policy.fixed_args().contains_key(key)
            })
        {
            return Err(AdmissionError::Policy);
        }
        admitted.insert(
            tool.name.to_string(),
            AdmittedTool {
                schema,
                admission,
                description: tool.description.as_ref().map(|text| text.to_string()),
            },
        );
    }
    if admitted.len() != config.tools().len() {
        return Err(AdmissionError::Catalog);
    }
    Ok(admitted)
}

/// Check one tool schema against the admitted keyword subset:
/// `type`/`properties`/`required`/`enum`/`additionalProperties`/
/// `description`/`title`/`minimum`/`maximum` only, object/string/
/// integer/number node types only, D-1437 numeric rules.
pub fn check_schema(schema: &Value) -> Result<(), AdmissionError> {
    if serde_json::to_vec(schema)
        .map_err(|_| AdmissionError::Policy)?
        .len()
        > SCHEMA_BYTES_MAX
        || schema["type"] != "object"
    {
        return Err(AdmissionError::Policy);
    }
    let mut pending = vec![(schema, 0)];
    let mut visited = 0;
    while let Some((node, depth)) = pending.pop() {
        visited += 1;
        if visited > SCHEMA_NODES_MAX || depth > SCHEMA_DEPTH_MAX {
            return Err(AdmissionError::Policy);
        }
        let object = node.as_object().ok_or(AdmissionError::Policy)?;
        check_schema_keywords(object)?;
        match node["type"].as_str() {
            Some("string" | "integer" | "number") => {
                if object.contains_key("properties")
                    || object.contains_key("required")
                    || object.contains_key("additionalProperties")
                {
                    return Err(AdmissionError::Policy);
                }
            }
            Some("object") => {
                let props = node["properties"]
                    .as_object()
                    .ok_or(AdmissionError::Policy)?;
                if !matches!(
                    object.get("additionalProperties"),
                    None | Some(Value::Bool(false))
                ) {
                    return Err(AdmissionError::Policy);
                }
                check_required(object.get("required"), props)?;
                pending.extend(props.values().map(|child| (child, depth + 1)));
            }
            _ => return Err(AdmissionError::Policy),
        }
        check_numeric_bounds(object)?;
        check_enum(node, object)?;
        for key in ["description", "title"] {
            if object.get(key).is_some_and(|value| !value.is_string()) {
                return Err(AdmissionError::Policy);
            }
        }
    }
    Ok(())
}

fn check_enum(node: &Value, object: &Map<String, Value>) -> Result<(), AdmissionError> {
    if let Some(values) = object.get("enum") {
        let values = values.as_array().ok_or(AdmissionError::Policy)?;
        if values.is_empty()
            || node["type"] == "object"
            || values
                .iter()
                .any(|value| crate::validate_arguments(value, node).is_err())
        {
            return Err(AdmissionError::Policy);
        }
    }
    Ok(())
}

fn check_numeric_bounds(object: &Map<String, Value>) -> Result<(), AdmissionError> {
    for key in ["minimum", "maximum"] {
        if let Some(bound) = object.get(key)
            && (!matches!(object["type"].as_str(), Some("integer" | "number"))
                || !bound.as_f64().is_some_and(f64::is_finite))
        {
            return Err(AdmissionError::Policy);
        }
    }
    if let (Some(minimum), Some(maximum)) = (object.get("minimum"), object.get("maximum"))
        && crate::schema::numeric_cmp(minimum, maximum) == Some(std::cmp::Ordering::Greater)
    {
        return Err(AdmissionError::Policy);
    }
    Ok(())
}

fn check_schema_keywords(object: &Map<String, Value>) -> Result<(), AdmissionError> {
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "type"
                | "properties"
                | "required"
                | "enum"
                | "additionalProperties"
                | "description"
                | "title"
                | "minimum"
                | "maximum"
        )
    }) {
        return Err(AdmissionError::Policy);
    }
    Ok(())
}

fn check_required(
    required: Option<&Value>,
    props: &Map<String, Value>,
) -> Result<(), AdmissionError> {
    let Some(required) = required else {
        return Ok(());
    };
    let required = required.as_array().ok_or(AdmissionError::Policy)?;
    let mut unique = BTreeSet::new();
    for key in required {
        let key = key.as_str().ok_or(AdmissionError::Policy)?;
        if !props.contains_key(key) || !unique.insert(key) {
            return Err(AdmissionError::Policy);
        }
    }
    Ok(())
}

/// Bind host-only arguments into a model call for `name`:
/// the workspace binding and the operator's fixed args are
/// inserted by the host, a model supplying either is refused,
/// the `path_arg` value (when present) must resolve inside the
/// workspace, and the bound object must validate against the
/// admitted schema.
pub fn wire_arguments(
    config: &McpServerConfig,
    name: &str,
    mut args: Map<String, Value>,
    workspace: &phlow_workspace::Workspace,
    schema: &Value,
) -> Result<Map<String, Value>, AdmissionError> {
    let policy = config
        .tools()
        .get(name)
        .ok_or(AdmissionError::Policy)?;
    if args.contains_key(policy.bind_workspace())
        || policy.fixed_args().keys().any(|key| args.contains_key(key))
    {
        return Err(AdmissionError::Arguments);
    }
    if let Some(key) = policy.path_arg()
        && let Some(value) = args.get(key)
    {
        let path = value.as_str().ok_or(AdmissionError::Arguments)?;
        workspace
            .path(path, false)
            .map_err(|_| AdmissionError::Arguments)?;
        // The server accepts a relative path under the separately host-bound root.
    }
    args.insert(
        policy.bind_workspace().to_owned(),
        Value::String(workspace.root().to_string_lossy().into_owned()),
    );
    for (key, value) in policy.fixed_args() {
        let value = serde_json::to_value(value).map_err(|_| AdmissionError::Arguments)?;
        args.insert(key.clone(), value);
    }
    let arguments = Value::Object(args);
    crate::validate_arguments(&arguments, schema).map_err(|_| AdmissionError::Arguments)?;
    let Value::Object(args) = arguments else {
        unreachable!("constructed object");
    };
    Ok(args)
}

#[cfg(test)]
mod numeric_tests {
    use super::check_schema;
    use crate::validate_arguments;
    use serde_json::{Value, json};

    fn spec(node: Value) -> Value {
        json!({"type":"object","properties":{"value":node},"required":["value"]})
    }
    fn accepts(node: Value, values: &[Value]) {
        let schema = spec(node);
        check_schema(&schema).unwrap();
        for value in values {
            validate_arguments(&json!({"value":value}), &schema).unwrap();
        }
    }
    #[test]
    fn integer_inclusive_range_passes() {
        accepts(
            json!({"type":"integer","minimum":-2,"maximum":2}),
            &[json!(-2), json!(0), json!(2)],
        );
    }
    #[test]
    fn number_inclusive_range_passes() {
        accepts(
            json!({"type":"number","minimum":-1.5,"maximum":2.5}),
            &[json!(-1.5), json!(0), json!(2.5)],
        );
    }
    #[test]
    fn integer_enum_passes() {
        accepts(
            json!({"type":"integer","enum":[-1,2]}),
            &[json!(-1), json!(2)],
        );
    }
    #[test]
    fn number_enum_passes() {
        accepts(
            json!({"type":"number","enum":[1,2.5]}),
            &[json!(1), json!(2.5)],
        );
    }
    #[test]
    fn integer_full_width_bounds_pass() {
        accepts(
            json!({"type":"integer","minimum":i64::MIN,"maximum":u64::MAX}),
            &[json!(i64::MIN), json!(u64::MAX)],
        );
    }
    #[test]
    fn integer_fractional_bounds_pass() {
        accepts(
            json!({"type":"integer","minimum":-1.5,"maximum":1.5}),
            &[json!(-1), json!(1)],
        );
    }
    #[test]
    fn number_finite_exponents_pass() {
        accepts(json!({"type":"number"}), &[json!(1e308), json!(-1e-308)]);
    }
    #[test]
    fn numeric_single_bounds_pass() {
        accepts(json!({"type":"number","minimum":0}), &[json!(1.5)]);
        accepts(json!({"type":"integer","maximum":0}), &[json!(-1)]);
    }
    #[test]
    fn out_of_range_is_refused() {
        for kind in ["integer", "number"] {
            let schema = spec(json!({"type":kind,"minimum":-2,"maximum":2}));
            check_schema(&schema).unwrap();
            for value in [json!(-3), json!(3)] {
                assert!(validate_arguments(&json!({"value":value}), &schema).is_err());
            }
        }
        let schema = spec(json!({"type":"number","minimum":-2,"maximum":2}));
        for value in [json!(-2.5), json!(2.5)] {
            assert!(validate_arguments(&json!({"value":value}), &schema).is_err());
        }
        // Neither integer/integer nor mixed comparisons may round across the bound.
        for maximum in [json!(9007199254740992_u64), json!(9007199254740992.0)] {
            let schema = spec(json!({"type":"integer","maximum":maximum}));
            assert!(validate_arguments(&json!({"value":9007199254740993_u64}), &schema).is_err());
        }
    }
    #[test]
    fn float_for_integer_is_refused() {
        let schema = spec(json!({"type":"integer"}));
        for value in [json!(1.0), json!(1.5), serde_json::from_str("1e0").unwrap()] {
            assert!(validate_arguments(&json!({"value":value}), &schema).is_err());
        }
    }
    #[test]
    fn bool_for_integer_and_number_is_refused() {
        for kind in ["integer", "number"] {
            assert!(
                validate_arguments(&json!({"value":true}), &spec(json!({"type":kind}))).is_err()
            );
        }
    }
    #[test]
    fn nan_adjacent_encodings_are_refused() {
        for raw in ["NaN", "Infinity", "-Infinity"] {
            assert!(serde_json::from_str::<Value>(raw).is_err(), "{raw}");
        }
        for value in [
            json!("NaN"),
            json!("1e309"),
            Value::Null,
            serde_json::from_str("1e309").unwrap(),
            serde_json::from_str("-1e309").unwrap(),
        ] {
            assert!(
                validate_arguments(&json!({"value":value}), &spec(json!({"type":"number"})))
                    .is_err()
            );
        }
    }
    #[test]
    fn exclusive_minimum_and_other_keywords_are_refused() {
        for key in [
            "exclusiveMinimum",
            "exclusiveMaximum",
            "multipleOf",
            "default",
            "$ref",
        ] {
            let mut node = json!({"type":"integer"});
            node[key] = json!(1);
            assert!(check_schema(&spec(node)).is_err(), "{key}");
        }
    }
    #[test]
    fn malformed_or_reversed_bounds_are_refused() {
        for node in [
            json!({"type":"number","minimum":"0"}),
            json!({"type":"integer","maximum":true}),
            json!({"type":"number","minimum":2,"maximum":1}),
            json!({"type":"string","minimum":0}),
        ] {
            assert!(check_schema(&spec(node)).is_err());
        }
    }
    #[test]
    fn numeric_enum_violations_are_refused() {
        for node in [
            json!({"type":"integer","enum":[1.0]}),
            json!({"type":"number","enum":[true]}),
            json!({"type":"integer","enum":[]}),
        ] {
            assert!(check_schema(&spec(node)).is_err());
        }
        let schema = spec(json!({"type":"integer","enum":[1,2]}));
        assert!(validate_arguments(&json!({"value":3}), &schema).is_err());
    }
    #[test]
    fn numeric_object_keywords_are_refused() {
        for key in ["properties", "required", "additionalProperties"] {
            let mut node = json!({"type":"number"});
            node[key] = json!({});
            assert!(check_schema(&spec(node)).is_err(), "{key}");
        }
    }
}
