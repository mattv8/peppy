use peppy_plugin_api::{PluginManifest, validate_manifest};
use serde_json::{Value, json};

fn base() -> Value {
    json!({
        "id": "com.example.notes", "name": "Notes", "version": "1.0.0",
        "apiVersion": 1, "main": "main.js", "permissions": ["storage"],
        "origins": ["https://api.example.com"],
        "contributes": {"views": [{"id": "notes", "title": "Notes"}]}
    })
}

/// Applies `edit` to the valid base manifest, then parses and validates it.
fn accepts(edit: impl FnOnce(&mut Value)) -> bool {
    let mut value = base();
    edit(&mut value);
    serde_json::from_value::<PluginManifest>(value)
        .is_ok_and(|manifest| validate_manifest(&manifest).is_ok())
}

fn set(key: &'static str, value: Value) -> impl FnOnce(&mut Value) {
    move |manifest| manifest[key] = value
}

fn contributes(value: Value) -> impl FnOnce(&mut Value) {
    move |manifest| manifest["contributes"] = value
}

fn ids(prefix: &str, count: usize) -> Vec<Value> {
    (0..count)
        .map(|index| json!({"id": format!("{prefix}{index}"), "title": "T"}))
        .collect()
}

#[test]
fn valid_manifest_round_trips_without_changes() {
    let input = base();
    let parsed: PluginManifest = serde_json::from_value(input.clone()).unwrap();
    assert!(validate_manifest(&parsed).is_ok());
    assert_eq!(serde_json::to_value(parsed).unwrap(), input);
}

#[test]
fn phone_sends_requires_phone_rules() {
    assert!(accepts(set("permissions", json!(["phone:rules"]))));
    assert!(accepts(set(
        "permissions",
        json!(["phone:rules", "phone:sends"])
    )));
    assert!(!accepts(set("permissions", json!(["phone:sends"]))));
    assert!(!accepts(set("permissions", json!(["phone:status"]))));
}

#[test]
fn unknown_fields_are_rejected_at_every_level() {
    assert!(!accepts(|m| m["unexpected"] = json!(true)));
    assert!(!accepts(|m| m["contributes"]["unexpected"] = json!(true)));
    assert!(!accepts(
        |m| m["contributes"]["views"][0]["unexpected"] = json!(true)
    ));
}

#[test]
fn id_has_two_labels_and_100_characters_at_most() {
    let max = format!("a.{}", "a".repeat(98));
    let over = format!("a.{}", "a".repeat(99));
    assert!(accepts(set("id", json!("a.b"))));
    assert!(accepts(set("id", json!(max))));
    assert!(!accepts(set("id", json!(over))));
    assert!(!accepts(set("id", json!("ab"))));
    assert!(!accepts(set("id", json!("single"))));
    assert!(!accepts(set("id", json!("a..b"))));
    assert!(!accepts(set("id", json!("-a.b"))));
    assert!(!accepts(set("id", json!("a-.b"))));
    assert!(!accepts(set("id", json!("A.b"))));
}

#[test]
fn name_is_one_to_48_characters_without_control_characters() {
    assert!(accepts(set("name", json!("N"))));
    assert!(accepts(set("name", json!("n".repeat(48)))));
    assert!(!accepts(set("name", json!(""))));
    assert!(!accepts(set("name", json!("n".repeat(49)))));
    assert!(!accepts(set("name", json!("bad\nname"))));
}

#[test]
fn version_is_semver_without_build_metadata() {
    assert!(accepts(set("version", json!("1.0.0-beta.1"))));
    assert!(!accepts(set("version", json!("1.0"))));
    assert!(!accepts(set("version", json!("v1.0.0"))));
    assert!(!accepts(set("version", json!("1.0.0+build"))));
}

#[test]
fn api_version_must_be_one() {
    assert!(accepts(set("apiVersion", json!(1))));
    assert!(!accepts(set("apiVersion", json!(2))));
}

#[test]
fn optional_text_fields_have_their_limits() {
    assert!(accepts(set("description", json!("d".repeat(280)))));
    assert!(!accepts(set("description", json!("d".repeat(281)))));
    assert!(accepts(set("author", json!("a".repeat(80)))));
    assert!(!accepts(set("author", json!("a".repeat(81)))));
    let homepage_max = format!("https://example.com/{}", "a".repeat(180));
    assert_eq!(homepage_max.len(), 200);
    assert!(accepts(set("homepage", json!(homepage_max))));
    assert!(!accepts(set("homepage", json!(format!("{homepage_max}a")))));
    assert!(!accepts(set("homepage", json!("http://example.com"))));
}

#[test]
fn main_is_a_package_relative_js_file() {
    assert!(accepts(set("main", json!("src/main.js"))));
    for invalid in [
        "../main.js",
        "/main.js",
        "main.png",
        "a\\b.js",
        "a:b.js",
        "a//b.js",
        "./main.js",
    ] {
        assert!(!accepts(set("main", json!(invalid))), "accepted {invalid}");
    }
}

#[test]
fn icon_is_a_package_relative_raster_file() {
    assert!(accepts(set("icon", json!("assets/icon.png"))));
    assert!(accepts(set("icon", json!("assets/icon.webp"))));
    assert!(!accepts(set("icon", json!("icon.gif"))));
    assert!(!accepts(set("icon", json!("icon.PNG"))));
    assert!(!accepts(set("icon", json!("../icon.png"))));
}

#[test]
fn permissions_are_unique() {
    assert!(accepts(set(
        "permissions",
        json!(["storage", "media:read"])
    )));
    assert!(!accepts(set("permissions", json!(["storage", "storage"]))));
    assert!(!accepts(set("permissions", json!(["storage:all"]))));
}

#[test]
fn origins_are_at_most_eight_normalized_https_domains() {
    let eight: Vec<Value> = (0..8)
        .map(|i| json!(format!("https://h{i}.example.com")))
        .collect();
    let nine: Vec<Value> = (0..9)
        .map(|i| json!(format!("https://h{i}.example.com")))
        .collect();
    assert!(accepts(set("origins", json!(eight))));
    assert!(!accepts(set("origins", json!(nine))));
    assert!(accepts(set(
        "origins",
        json!(["https://api.example.com:8443"])
    )));
    assert!(accepts(set(
        "origins",
        json!(["https://api.example.com:443"])
    )));
    for invalid in [
        "https://API.example.com",
        "https://127.0.0.1",
        "https://[::1]",
        "http://api.example.com",
        "https://api.example.com/",
        "https://api.example.com?x=1",
        "https://user@api.example.com",
        "https://api.example.com:",
        "api.example.com",
    ] {
        assert!(
            !accepts(set("origins", json!([invalid]))),
            "accepted {invalid}"
        );
    }
}

#[test]
fn a_manifest_with_no_contributions_is_invalid() {
    assert!(!accepts(contributes(json!({}))));
}

#[test]
fn conversation_tab_networks_are_unique_valid_and_bounded() {
    let tab = |networks: Value| {
        contributes(json!({
            "conversationTabs": [{"id": "info", "title": "Info", "networks": networks}]
        }))
    };
    assert!(accepts(tab(json!(["whatsapp", "phone"]))));
    assert!(accepts(tab(json!([
        "a", "b", "c", "d", "e", "f", "g", "h"
    ]))));
    assert!(accepts(tab(json!(["a".repeat(32)]))));
    assert!(!accepts(tab(json!([]))));
    assert!(!accepts(tab(json!(["phone", "phone"]))));
    assert!(!accepts(tab(json!(["Bad"]))));
    assert!(!accepts(tab(json!(["a".repeat(33)]))));
    assert!(!accepts(tab(Value::Null)));
    assert!(!accepts(tab(json!([
        "a", "b", "c", "d", "e", "f", "g", "h", "i"
    ]))));
}

#[test]
fn shared_invalid_network_contribution_fixtures_are_rejected() {
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../../packages/contracts/fixtures/plugin-invalid.json"
    ))
    .unwrap();
    let names = [
        "manifest-null-tab-networks",
        "manifest-view-networks",
        "manifest-message-action-networks",
    ];
    for name in names {
        let case = fixtures["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["name"] == name)
            .expect("fixture");
        let parsed = serde_json::from_value::<PluginManifest>(case["value"].clone());
        assert!(
            !parsed.is_ok_and(|manifest| validate_manifest(&manifest).is_ok()),
            "{name}"
        );
    }
}

#[test]
fn views_allow_three_entries_with_titles_of_32_characters() {
    assert!(accepts(contributes(json!({"views": ids("v", 3)}))));
    assert!(!accepts(contributes(json!({"views": ids("v", 4)}))));
    assert!(accepts(contributes(
        json!({"views": [{"id": "v", "title": "t".repeat(32)}]})
    )));
    assert!(!accepts(contributes(
        json!({"views": [{"id": "v", "title": "t".repeat(33)}]})
    )));
}

#[test]
fn contribution_ids_follow_the_id_pattern_and_stay_unique() {
    assert!(accepts(contributes(
        json!({"views": [{"id": "a".repeat(32), "title": "T"}]})
    )));
    assert!(!accepts(contributes(
        json!({"views": [{"id": "a".repeat(33), "title": "T"}]})
    )));
    assert!(!accepts(contributes(
        json!({"views": [{"id": "Inbox", "title": "T"}]})
    )));
    assert!(!accepts(contributes(
        json!({"views": [{"id": "1inbox", "title": "T"}]})
    )));
    assert!(!accepts(contributes(
        json!({"views": [{"id": "inbox_x", "title": "T"}]})
    )));
    assert!(!accepts(contributes(
        json!({"views": ids("same", 1).into_iter().chain(ids("same", 1)).collect::<Vec<_>>()})
    )));
}

#[test]
fn conversation_tabs_allow_three_entries_with_titles_of_24_characters() {
    assert!(accepts(contributes(
        json!({"conversationTabs": [{"id": "a", "title": "t"}, {"id": "b", "title": "t"}, {"id": "c", "title": "t"}]})
    )));
    assert!(!accepts(contributes(
        json!({"conversationTabs": [{"id": "a", "title": "t"}, {"id": "b", "title": "t"}, {"id": "c", "title": "t"}, {"id": "d", "title": "t"}]})
    )));
    assert!(accepts(contributes(
        json!({"conversationTabs": [{"id": "a", "title": "t".repeat(24)}]})
    )));
    assert!(!accepts(contributes(
        json!({"conversationTabs": [{"id": "a", "title": "t".repeat(25)}]})
    )));
}

#[test]
fn message_and_composer_actions_allow_five_entries_with_titles_of_40_characters() {
    for key in ["messageActions", "composerActions"] {
        assert!(
            accepts(contributes(json!({key: ids("x", 5)}))),
            "{key} five"
        );
        assert!(
            !accepts(contributes(json!({key: ids("x", 6)}))),
            "{key} six"
        );
        assert!(
            accepts(contributes(
                json!({key: [{"id": "x", "title": "t".repeat(40)}]})
            )),
            "{key} 40"
        );
        assert!(
            !accepts(contributes(
                json!({key: [{"id": "x", "title": "t".repeat(41)}]})
            )),
            "{key} 41"
        );
    }
}

#[test]
fn settings_title_is_one_to_48_characters() {
    assert!(accepts(contributes(
        json!({"settings": {"title": "t".repeat(48)}})
    )));
    assert!(!accepts(contributes(
        json!({"settings": {"title": "t".repeat(49)}})
    )));
    assert!(!accepts(contributes(json!({"settings": {"title": ""}}))));
}

#[test]
fn contribution_icons_must_be_in_the_allowlist() {
    assert!(accepts(contributes(
        json!({"views": [{"id": "v", "title": "T", "icon": "inbox"}]})
    )));
    assert!(!accepts(contributes(
        json!({"views": [{"id": "v", "title": "T", "icon": "skull"}]})
    )));
}

#[test]
fn manifest_titles_and_labels_must_be_non_empty() {
    assert!(accepts(set("name", json!("N"))));
    assert!(!accepts(set("name", json!(""))));
    assert!(accepts(contributes(
        json!({"views": [{"id": "v", "title": "T"}]})
    )));
    assert!(!accepts(contributes(
        json!({"views": [{"id": "v", "title": ""}]})
    )));
    assert!(accepts(contributes(
        json!({"conversationTabs": [{"id": "a", "title": "t"}]})
    )));
    assert!(!accepts(contributes(
        json!({"conversationTabs": [{"id": "a", "title": ""}]})
    )));
    assert!(accepts(contributes(
        json!({"messageActions": [{"id": "a", "title": "t"}]})
    )));
    assert!(!accepts(contributes(
        json!({"messageActions": [{"id": "a", "title": ""}]})
    )));
    assert!(accepts(contributes(
        json!({"composerActions": [{"id": "a", "title": "t"}]})
    )));
    assert!(!accepts(contributes(
        json!({"composerActions": [{"id": "a", "title": ""}]})
    )));
    assert!(accepts(contributes(json!({"settings": {"title": "S"}}))));
    assert!(!accepts(contributes(json!({"settings": {"title": ""}}))));
}
