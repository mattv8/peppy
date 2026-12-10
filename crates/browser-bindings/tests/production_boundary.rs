use peppy_browser_bindings::BrowserCore;
use serde_json::{Value, json};
use std::{collections::BTreeSet, ffi::OsStr, path::Path};

/// Non-production sources whose `_worker_` literals are fixtures, not routed commands.
const EXCLUDED_SOURCES: [&str; 5] = [
    "browser_plugin_archives.rs",
    "network_tests.rs",
    "rcs_receive_tests.rs",
    "test_support.rs",
    "tests.rs",
];

/// Emscripten-only archive commands; native production refuses them (see the test above).
const ARCHIVE_COMMANDS: [&str; 2] = [
    "_worker_store_plugin_archive",
    "_worker_open_plugin_archive",
];

fn response(core: &mut BrowserCore, command: &str, args: Value) -> Value {
    serde_json::from_str(&core.dispatch(&json!({"command": command, "args": args}).to_string()))
        .unwrap()
}

#[test]
fn native_production_refuses_worker_archive_command() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    let result = response(&mut core, "_worker_store_plugin_archive", json!({}));
    assert_eq!(result["error"]["code"], "unknown-command", "{result}");
    let result = response(&mut core, "_worker_open_plugin_archive", json!({}));
    assert_eq!(result["error"]["code"], "unknown-command", "{result}");
}

#[test]
fn worker_commands_are_classified_at_the_native_core_boundary() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());

    // Worker-only commands are registered at the core boundary, not a renderer
    // allowlist; the host must still prevent renderer ports from forwarding them.
    for command in [
        "_worker_typing_enable",
        "_worker_typing_disable",
        "_worker_typing_set_sharing",
        "_worker_typing_seal",
        "_worker_typing_open",
        "_worker_typing_context_key",
        "_worker_draft_sync_cursor",
        "_worker_enrollment_generate_secret",
    ] {
        let result = response(&mut core, command, json!({}));
        assert_ne!(
            result["error"]["code"], "unknown-command",
            "{command}: {result}"
        );
    }
    let result = response(&mut core, "_worker_not_a_command", json!({}));
    assert_eq!(result["error"]["code"], "unknown-command", "{result}");

    // Every `_worker_*` literal in the native sources must be routed; a fresh core per probe keeps
    // the commands independent of each other.
    let commands = discovered_worker_commands();
    assert!(
        commands.len() >= 50,
        "discovered only {} worker commands: {commands:?}",
        commands.len()
    );
    for command in &commands {
        let fresh_root = tempfile::tempdir().unwrap();
        let mut fresh = BrowserCore::new(fresh_root.path().to_owned());
        let result = response(&mut fresh, command, json!({}));
        assert_ne!(
            result["error"]["code"], "unknown-command",
            "{command}: {result}"
        );
    }

    // The renderer command tables must not name worker commands. Host-side worker calls in the
    // same module are outside these tables and are not checked here.
    let allowlist = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/browser-runtime/src/rpc-allowlist.ts"
    ))
    .unwrap();
    let start = allowlist
        .find("export const INVOCATIONS")
        .expect("renderer command table");
    let end = allowlist
        .find("function isReadyEnrollmentView")
        .expect("end of renderer command tables");
    assert!(start < end, "renderer command tables are out of order");
    assert!(
        !allowlist[start..end].contains("\"_worker_"),
        "renderer command tables must not name a worker command"
    );
}

/// `_worker_*` string literals from the native sources, minus fixtures and archive commands.
fn discovered_worker_commands() -> BTreeSet<String> {
    let src = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
    let mut commands = BTreeSet::new();
    for entry in std::fs::read_dir(src).unwrap() {
        let path = entry.unwrap().path();
        if !path.is_file() || path.extension() != Some(OsStr::new("rs")) {
            continue;
        }
        let name = path.file_name().unwrap().to_str().unwrap();
        if EXCLUDED_SOURCES.contains(&name) {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        commands.extend(worker_command_literals(&production_source(&source)));
    }
    for archive in ARCHIVE_COMMANDS {
        commands.remove(archive);
    }
    commands
}

/// Drops inline `#[cfg(test)] mod name { ... }` blocks; rustfmt closes them with a column-zero brace.
fn production_source(source: &str) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let mut production = String::new();
    let mut index = 0;
    while index < lines.len() {
        let opens_test_module = lines[index].trim() == "#[cfg(test)]"
            && lines
                .get(index + 1)
                .is_some_and(|next| next.starts_with("mod ") && next.ends_with(" {"));
        if opens_test_module {
            index += 2;
            while index < lines.len() && lines[index] != "}" {
                index += 1;
            }
        } else {
            production.push_str(lines[index]);
            production.push('\n');
        }
        index += 1;
    }
    production
}

/// `"_worker_<[a-z0-9_]+>"` literals; the closing quote must follow the name.
fn worker_command_literals(source: &str) -> BTreeSet<String> {
    const OPENING: &str = "\"_worker_";
    let mut commands = BTreeSet::new();
    let mut rest = source;
    while let Some(start) = rest.find(OPENING) {
        let name = &rest[start + 1..];
        let len = name
            .bytes()
            .take_while(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_')
            .count();
        if name.as_bytes().get(len) == Some(&b'"') {
            commands.insert(name[..len].to_owned());
        }
        rest = &rest[start + OPENING.len()..];
    }
    commands
}

#[test]
fn production_library_refuses_legacy_raw_key_commands() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    let raw_key = vec![7_u8; 32];

    for (command, args) in [
        (
            "open",
            json!({
                "vaultId": "11111111-1111-1111-1111-111111111111",
                "deviceId": "22222222-2222-2222-2222-222222222222",
                "databaseKey": raw_key,
                "origin": "https://peppy.test",
                "deviceRole": "device"
            }),
        ),
        (
            "unlock",
            json!({"databaseKey": raw_key, "passphrase": "not accepted"}),
        ),
    ] {
        let result = response(&mut core, command, args);
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(result["error"]["code"], "unknown-command", "{result}");
    }
    assert!(!root.path().join("client.db").exists());
}

#[test]
fn contact_name_commands_are_registered_but_require_an_open_session() {
    let root = tempfile::tempdir().unwrap();
    let mut core = BrowserCore::new(root.path().to_owned());
    for (command, args) in [
        (
            "set_contact_book_lookup",
            json!({"bookId":"b","enabled":false}),
        ),
        (
            "list_contact_name_candidates",
            json!({"address":"+12025550100"}),
        ),
        (
            "set_contact_name_pin",
            json!({"address":"+12025550100","bookId":"b","contactId":"c"}),
        ),
        ("clear_contact_name_pin", json!({"address":"+12025550100"})),
    ] {
        let result = response(&mut core, command, args);
        assert_eq!(result["ok"], false, "{result}");
        assert_ne!(result["error"]["code"], "unknown-command", "{result}");
    }
}
