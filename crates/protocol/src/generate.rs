use crate::{
    ChallengePlaintextV2, Envelope, EphemeralSignalV1, EphemeralSignalV2, EstablishVaultIdentityV1,
    LiveHelloV1, LiveHelloV2, MembershipBootstrapV1, MembershipChallengeV1, MembershipControlV1,
    MembershipDeviceV1, MembershipHintV1, MembershipResponseV1, SessionAckPlaintextV2,
    TypingPlaintextV2, VaultIdentityStatusV1,
};
use schemars::schema_for;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub struct GeneratedContracts {
    pub openapi: String,
    pub event_schema: String,
    pub typescript: String,
}

pub fn generate_contracts() -> GeneratedContracts {
    let mut components = BTreeMap::new();
    add_component::<Envelope>(&mut components, "Envelope");
    add_component::<EphemeralSignalV1>(&mut components, "EphemeralSignalV1");
    add_component::<EphemeralSignalV2>(&mut components, "EphemeralSignalV2");
    add_component::<LiveHelloV1>(&mut components, "LiveHelloV1");
    add_component::<LiveHelloV2>(&mut components, "LiveHelloV2");
    add_component::<TypingPlaintextV2>(&mut components, "TypingPlaintextV2");
    add_component::<ChallengePlaintextV2>(&mut components, "ChallengePlaintextV2");
    add_component::<SessionAckPlaintextV2>(&mut components, "SessionAckPlaintextV2");
    add_component::<MembershipDeviceV1>(&mut components, "MembershipDeviceV1");
    add_component::<MembershipBootstrapV1>(&mut components, "MembershipBootstrapV1");
    add_component::<MembershipChallengeV1>(&mut components, "MembershipChallengeV1");
    add_component::<MembershipResponseV1>(&mut components, "MembershipResponseV1");
    add_component::<MembershipHintV1>(&mut components, "MembershipHintV1");
    add_component::<MembershipControlV1>(&mut components, "MembershipControlV1");
    add_component::<EstablishVaultIdentityV1>(&mut components, "EstablishVaultIdentityV1");
    add_component::<VaultIdentityStatusV1>(&mut components, "VaultIdentityStatusV1");
    components.insert(
        "LiveFrameV1".into(),
        json!({"$ref": "#/components/schemas/EphemeralSignalV1"}),
    );
    components.insert(
        "LiveFrameV2".into(),
        json!({"$ref": "#/components/schemas/EphemeralSignalV2"}),
    );
    let mut component_value = serde_json::to_value(&components).expect("components serialize");
    rewrite_refs(&mut component_value);
    let openapi = pretty(
        &json!({"openapi":"3.1.0","info":{"title":"Peppy protocol","version":"1"},"paths":{},"components":{"schemas":component_value}}),
    );
    let mut event_schema =
        serde_json::to_value(schema_for!(Envelope)).expect("event schema serializes");
    event_schema["$schema"] = Value::String("https://json-schema.org/draft/2020-12/schema".into());
    let event_schema = pretty(&event_schema);
    let typescript =
        typescript_from_components(component_value.as_object().expect("components object"));
    GeneratedContracts {
        openapi,
        event_schema,
        typescript,
    }
}

fn add_component<T: schemars::JsonSchema>(components: &mut BTreeMap<String, Value>, name: &str) {
    let schema = serde_json::to_value(schema_for!(T)).expect("schema serializes");
    components.extend(extract_components(name, schema));
}

fn extract_components(root_name: &str, mut schema: Value) -> BTreeMap<String, Value> {
    let definitions = schema.as_object_mut().and_then(|object| {
        object
            .remove("$defs")
            .or_else(|| object.remove("definitions"))
    });
    let mut root = schema.as_object().cloned().unwrap_or_default();
    root.remove("$schema");
    let mut result = BTreeMap::new();
    result.insert(root_name.into(), Value::Object(root));
    if let Some(definitions) = definitions.and_then(|value| value.as_object().cloned()) {
        result.extend(definitions);
    }
    result
}

fn rewrite_refs(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if let Some(Value::String(reference)) = object.get_mut("$ref")
                && let Some(name) = reference
                    .strip_prefix("#/$defs/")
                    .or_else(|| reference.strip_prefix("#/definitions/"))
            {
                *reference = format!("#/components/schemas/{name}");
            }
            for child in object.values_mut() {
                rewrite_refs(child);
            }
        }
        Value::Array(items) => {
            for child in items {
                rewrite_refs(child);
            }
        }
        _ => {}
    }
}

pub fn all_schema_references_resolve(openapi: &Value) -> bool {
    fn visit(value: &Value, schemas: &Map<String, Value>) -> bool {
        match value {
            Value::Object(object) => {
                object
                    .get("$ref")
                    .and_then(Value::as_str)
                    .map(|reference| {
                        reference
                            .strip_prefix("#/components/schemas/")
                            .is_some_and(|name| schemas.contains_key(name))
                    })
                    .unwrap_or(true)
                    && object.values().all(|child| visit(child, schemas))
            }
            Value::Array(items) => items.iter().all(|child| visit(child, schemas)),
            _ => true,
        }
    }
    openapi
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .is_some_and(|schemas| visit(openapi, schemas))
}

fn typescript_from_components(schemas: &Map<String, Value>) -> String {
    let mut output = String::from("// Generated by peppy-protocol; do not edit.\n");
    for (name, schema) in schemas {
        output.push_str(&format!(
            "export type {} = {};\n",
            type_name(name),
            schema_to_ts(schema)
        ));
    }
    output
}

fn schema_to_ts(schema: &Value) -> String {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return reference
            .rsplit('/')
            .next()
            .map(type_name)
            .unwrap_or_else(|| "unknown".into());
    }
    if let Some(value) = schema.get("const") {
        if let Some(value) = value.as_str() {
            return format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"));
        }
        if value.is_number() || value.is_boolean() {
            return value.to_string();
        }
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        return values
            .iter()
            .filter_map(Value::as_str)
            .map(|value| format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'")))
            .collect::<Vec<_>>()
            .join(" | ");
    }
    for composition in ["anyOf", "oneOf", "allOf"] {
        if let Some(items) = schema.get(composition).and_then(Value::as_array) {
            return items
                .iter()
                .map(schema_to_ts)
                .collect::<Vec<_>>()
                .join(if composition == "allOf" { " & " } else { " | " });
        }
    }
    if let Some(kinds) = schema.get("type").and_then(Value::as_array) {
        return kinds
            .iter()
            .filter_map(Value::as_str)
            .map(json_type_to_ts)
            .collect::<Vec<_>>()
            .join(" | ");
    }
    let kind = schema.get("type").and_then(Value::as_str);
    match kind {
        Some("object") | None if schema.get("properties").is_some() => {
            let required = schema
                .get("required")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<std::collections::BTreeSet<_>>()
                })
                .unwrap_or_default();
            let properties = schema
                .get("properties")
                .and_then(Value::as_object)
                .map(|properties| {
                    properties
                        .iter()
                        .map(|(name, property)| {
                            format!(
                                "{}{}: {};",
                                ts_property_name(name),
                                if required.contains(name.as_str()) {
                                    ""
                                } else {
                                    "?"
                                },
                                schema_to_ts(property)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            format!("{{ {properties} }}")
        }
        Some("array") => format!(
            "{}[]",
            schema
                .get("items")
                .map(schema_to_ts)
                .unwrap_or_else(|| "unknown".into())
        ),
        Some(kind) => json_type_to_ts(kind),
        _ => "unknown".into(),
    }
}

fn json_type_to_ts(kind: &str) -> String {
    match kind {
        "string" => "string".into(),
        "integer" | "number" => "number".into(),
        "boolean" => "boolean".into(),
        "null" => "null".into(),
        _ => "unknown".into(),
    }
}

fn type_name(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '_')
        .collect()
}
fn ts_property_name(value: &str) -> String {
    if value
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "\\'"))
    }
}
fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("schema JSON serializes") + "\n"
}
