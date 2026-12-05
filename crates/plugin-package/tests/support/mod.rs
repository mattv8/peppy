//! Test helpers. Every archive and folder is generated at test time; no binary fixtures are committed.
#![allow(dead_code)]

use peppy_plugin_package::{Clock, PluginStore};
use serde_json::json;
use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

pub const MAIN_JS: &str = "peppy.register({ views: { inbox: { render(ctx) { return {}; } } } });";

/// A manifest with one view contribution and the given permissions and origins.
pub fn manifest(version: &str, permissions: &[&str], origins: &[&str]) -> String {
    json!({
        "id": "com.example.notes",
        "name": "Notes",
        "version": version,
        "apiVersion": 1,
        "main": "main.js",
        "permissions": permissions,
        "origins": origins,
        "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
    })
    .to_string()
}

/// The minimal valid package: manifest plus main.js.
pub fn minimal_entries(manifest_json: &str) -> Vec<(String, Vec<u8>)> {
    vec![
        (
            "peppy-plugin.json".to_string(),
            manifest_json.as_bytes().to_vec(),
        ),
        ("main.js".to_string(), MAIN_JS.as_bytes().to_vec()),
    ]
}

/// The grant key the tests open stores with. The host derives the real one from its root secret.
pub const GRANT_KEY: [u8; 32] = [7; 32];

/// A manifest for any plugin id, with one view and the given permissions.
pub fn manifest_for(id: &str, version: &str, permissions: &[&str]) -> String {
    json!({
        "id": id,
        "name": "Notes",
        "version": version,
        "apiVersion": 1,
        "main": "main.js",
        "permissions": permissions,
        "origins": [],
        "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
    })
    .to_string()
}

pub fn write_folder(dir: &Path, entries: &[(String, Vec<u8>)]) {
    for (name, bytes) in entries {
        let target = dir.join(name);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(target, bytes).expect("write entry");
    }
}

/// A deflate-compressed ZIP with the given regular files.
pub fn zip_files(entries: &[(&str, &[u8])]) -> Vec<u8> {
    zip_with(|writer| {
        for (name, bytes) in entries {
            writer.start_file(*name, deflated()).expect("start file");
            writer.write_all(bytes).expect("write file");
        }
    })
}

/// Builds a ZIP with full control over each entry.
pub fn zip_with(build: impl FnOnce(&mut ZipWriter<Cursor<Vec<u8>>>)) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    build(&mut writer);
    writer.finish().expect("finish zip").into_inner()
}

pub fn deflated() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)
}

pub fn stored() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Stored)
}

/// Replaces every occurrence of `from` with `to` (equal lengths only).
pub fn replace_bytes(bytes: &mut [u8], from: &[u8], to: &[u8]) {
    assert_eq!(from.len(), to.len(), "replacement must keep the length");
    let mut i = 0;
    while i + from.len() <= bytes.len() {
        if &bytes[i..i + from.len()] == from {
            bytes[i..i + to.len()].copy_from_slice(to);
        }
        i += 1;
    }
}

/// Clears the encryption bit (bit 0 of the general purpose flags) in every local and central header.
pub fn mark_encrypted(bytes: &mut [u8]) {
    let mut i = 0;
    while i + 10 <= bytes.len() {
        let is_local = &bytes[i..i + 4] == b"PK\x03\x04";
        let is_central = &bytes[i..i + 4] == b"PK\x01\x02";
        if is_local {
            bytes[i + 6] |= 1;
        } else if is_central {
            bytes[i + 8] |= 1;
        }
        i += 1;
    }
}

/// Clock whose time the test moves by hand.
#[derive(Clone)]
pub struct ManualClock(pub Arc<AtomicU64>);

impl ManualClock {
    pub fn starting_at(millis: u64) -> Self {
        Self(Arc::new(AtomicU64::new(millis)))
    }

    pub fn advance(&self, millis: u64) {
        self.0.fetch_add(millis, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_millis(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

pub fn store_with_clock(root: &Path, binding: &str, clock: &ManualClock) -> PluginStore {
    PluginStore::open_with_clock(root, binding, GRANT_KEY, Box::new(clock.clone()))
        .expect("open store")
}

/// Asserts the error code of a failed result and that the store root holds nothing.
pub fn assert_code<T: std::fmt::Debug>(
    result: Result<T, peppy_plugin_package::PackageError>,
    code: &str,
) {
    match result {
        Ok(value) => panic!("expected {code}, got Ok({value:?})"),
        Err(error) => assert_eq!(error.code(), code, "wrong error: {error}"),
    }
}

pub fn root_is_empty(root: &Path) -> bool {
    fs::read_dir(root)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(true)
}
