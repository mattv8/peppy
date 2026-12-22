use peppy_plugin_api::{PluginManifest, UiTree, validate_manifest, validate_tree};
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/contracts/fixtures/"
    );
    let text = std::fs::read_to_string(format!("{path}{name}")).expect("fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

#[test]
fn valid_manifest_fixture_round_trips_and_validates() {
    let input = fixture("plugin-manifest-valid.json");
    let parsed: PluginManifest = serde_json::from_value(input.clone()).unwrap();
    validate_manifest(&parsed).unwrap();
    assert_eq!(serde_json::to_value(parsed).unwrap(), input);
}

#[test]
fn valid_tree_fixture_round_trips_and_validates() {
    let input = fixture("plugin-tree-valid.json");
    let parsed: UiTree = serde_json::from_value(input.clone()).unwrap();
    validate_tree(&parsed).unwrap();
    assert_eq!(serde_json::to_value(parsed).unwrap(), input);
}

#[test]
fn every_named_invalid_case_is_rejected() {
    let fixture = fixture("plugin-invalid.json");
    let cases = fixture["cases"].as_array().expect("cases array");
    assert!(cases.len() >= 15);
    for case in cases {
        let name = case["name"].as_str().expect("case name");
        let value = case["value"].clone();
        // `action` targets are validated by `crates/plugin-runtime/tests/action_result_contract.rs`,
        // because `validate_action_result` lives in the runtime crate (it depends on this crate).
        let rejected = match case["target"].as_str().expect("case target") {
            "manifest" => serde_json::from_value::<PluginManifest>(value)
                .map_or(true, |manifest| validate_manifest(&manifest).is_err()),
            "tree" => serde_json::from_value::<UiTree>(value)
                .map_or(true, |tree| validate_tree(&tree).is_err()),
            "action" => continue,
            other => panic!("{name}: unknown target {other}"),
        };
        assert!(rejected, "{name} was accepted");
    }
}

#[test]
fn manifest_fixture_names_are_unique() {
    let fixture = fixture("plugin-invalid.json");
    let mut names: Vec<&str> = fixture["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| case["name"].as_str().unwrap())
        .collect();
    let count = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), count);
}
