//! Source policy for the plugin UI (spec §6 "UiTree"): the renderer never turns plugin text
//! into HTML. This is a token scan, not a parser; it fails on any sink name in non-test source.

use std::{
    fs,
    path::{Path, PathBuf},
};

const FORBIDDEN_SINKS: [&str; 7] = [
    "dangerouslySetInnerHTML",
    "innerHTML",
    "outerHTML",
    "insertAdjacentHTML",
    "document.write",
    "new Function",
    "eval(",
];

/// Frame and iframe sinks and script URLs. None may appear in plugin UI source.
const FORBIDDEN_URLS: [&str; 2] = ["srcdoc", "javascript:"];

/// Files that may name a `data:` URL: the image validator, the icon validator and the frame that
/// shows the package icon. Each accepts only raster image payloads. Anywhere else a `data:` URL
/// could become a navigation target or an embedded document.
const DATA_URL_FILES: [&str; 3] = ["validateTree.ts", "icons.ts", "PluginFrame.tsx"];

/// Every policy violation in one source file, named by the rule it breaks.
fn policy_hits(file_name: &str, text: &str) -> Vec<String> {
    let mut hits: Vec<String> = FORBIDDEN_SINKS
        .iter()
        .chain(FORBIDDEN_URLS.iter())
        .filter(|token| text.contains(*token))
        .map(|token| (*token).to_owned())
        .collect();
    if text.contains("data:") && !DATA_URL_FILES.contains(&file_name) {
        hits.push("data: URL outside the image and icon files".to_owned());
    }
    hits
}

/// The scanner is itself tested on known-bad source, so a scanner that matches nothing cannot pass.
#[test]
fn the_scanner_flags_srcdoc_script_urls_and_data_urls_outside_images() {
    let srcdoc = policy_hits("PluginTree.tsx", r#"<iframe srcdoc="<b>x</b>" />"#);
    assert!(srcdoc.contains(&"srcdoc".to_owned()), "{srcdoc:?}");
    let script = policy_hits("PluginTree.tsx", r#"const href = "javascript:alert(1)";"#);
    assert!(script.contains(&"javascript:".to_owned()), "{script:?}");
    let data = policy_hits(
        "PluginTree.tsx",
        r#"const href = "data:text/html,<b>x</b>";"#,
    );
    assert!(
        !data.is_empty(),
        "a data: URL outside the image files passed"
    );
    assert!(policy_hits("validateTree.ts", r#"const DATA = /^data:image\//;"#).is_empty());
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn is_source_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let is_ts = name.ends_with(".ts") || name.ends_with(".tsx");
    is_ts && !name.contains(".test.") && !name.ends_with(".d.ts")
}

fn sources_under(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
    {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            sources_under(&path, out);
        } else if is_source_file(&path) {
            out.push(path);
        }
    }
}

#[test]
fn plugin_ui_and_plugin_slots_have_no_html_sink() {
    let root = repo_root();
    let dirs = [
        root.join("packages/desktop-ui/src/plugin-ui"),
        root.join("apps/desktop/src/plugins"),
        root.join("apps/desktop/src/plugin-slots"),
    ];
    let mut files = Vec::new();
    for dir in &dirs {
        sources_under(dir, &mut files);
    }
    assert!(
        files.len() >= 5,
        "the scan found too few plugin UI sources ({}); the paths moved?",
        files.len()
    );

    let mut hits = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).expect("read source");
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        for hit in policy_hits(name, &text) {
            hits.push(format!("{}: {hit}", file.display()));
        }
    }
    assert!(hits.is_empty(), "HTML sinks in plugin UI: {hits:#?}");
}
