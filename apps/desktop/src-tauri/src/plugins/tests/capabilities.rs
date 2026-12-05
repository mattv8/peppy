//! Capability grants (spec §6 "Capability"): plugin commands are granted to the main window only.
//! The composer and media capabilities, and any wildcard grant, must never reach them.

use std::{fs, path::PathBuf};

/// The eight plugin commands in `build.rs` `COMMANDS`, each with its `allow-*` grant.
const PLUGIN_GRANTS: [&str; 8] = [
    "allow-plugins-list",
    "allow-plugin-pick-package",
    "allow-plugin-install",
    "allow-plugin-set-enabled",
    "allow-plugin-reload",
    "allow-plugin-remove",
    "allow-plugin-render",
    "allow-plugin-action",
];

#[test]
fn plugin_commands_are_granted_only_to_the_main_window_in_every_capability_file() {
    let files = capability_files();
    assert!(
        files
            .iter()
            .any(|file| file.name == "composer.json" && file.windows == ["composer-*"]),
        "composer.json is missing or no longer scoped to composer windows"
    );
    assert!(
        files
            .iter()
            .any(|file| file.name == "media.json" && file.windows == ["media-*"]),
        "media.json is missing or no longer scoped to media windows"
    );
    let found = violations(&files);
    assert!(found.is_empty(), "capability violations: {found:#?}");

    let main = files
        .iter()
        .find(|file| file.name == "default.json")
        .expect("default.json exists");
    assert_eq!(main.windows, ["main"]);
    for grant in PLUGIN_GRANTS {
        assert!(main.grants.iter().any(|g| g == grant), "main lacks {grant}");
    }
}

/// The check itself is tested on known-bad input, so a scanner that finds nothing cannot pass.
#[test]
fn the_check_flags_a_plugin_or_wildcard_grant_outside_main() {
    let composer = parse(
        "composer.json",
        r#"{"windows":["composer-*"],"permissions":["allow-plugin-render"]}"#,
    );
    let media = parse(
        "media.json",
        r#"{"windows":["media-*"],"permissions":["core:default","allow-*"]}"#,
    );
    let found = violations(&[composer, media]);
    assert_eq!(
        found.len(),
        2,
        "expected one violation per grant: {found:#?}"
    );
}

/// One capability file: its name, the window labels it applies to and its grant identifiers.
struct Capability {
    name: String,
    windows: Vec<String>,
    grants: Vec<String>,
}

fn parse(name: &str, text: &str) -> Capability {
    let value: serde_json::Value =
        serde_json::from_str(text).unwrap_or_else(|error| panic!("{name} is not JSON: {error}"));
    let strings = |key: &str| -> Vec<String> {
        value[key]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| match item {
                        serde_json::Value::String(text) => text.clone(),
                        serde_json::Value::Object(map) => map
                            .get("identifier")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        _ => String::new(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    Capability {
        name: name.to_owned(),
        windows: strings("windows"),
        grants: strings("permissions"),
    }
}

/// Plugin grants, and wildcard grants (any `*` outside `core:`), that apply to a window other
/// than the main window only.
fn violations(files: &[Capability]) -> Vec<String> {
    let mut found = Vec::new();
    for file in files {
        let main_only = file.windows == ["main"];
        for grant in &file.grants {
            let plugin = grant.starts_with("allow-plugin") || grant == "allow-plugins-list";
            let wildcard = grant.contains('*') && !grant.starts_with("core:");
            if (plugin || wildcard) && !main_only {
                found.push(format!(
                    "{}: {grant} is granted to {:?}",
                    file.name, file.windows
                ));
            }
        }
    }
    found
}

fn capability_files() -> Vec<Capability> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("capabilities");
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("read capabilities")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| {
            let name = path
                .file_name()
                .expect("name")
                .to_string_lossy()
                .into_owned();
            parse(&name, &fs::read_to_string(path).expect("read capability"))
        })
        .collect()
}
