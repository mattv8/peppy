//! UiTree schema fuzz (spec §6 "UiTree"): deterministic mutations of a valid tree must never
//! panic, must never gain an unknown field, and must never validate once they break a cap.

use peppy_plugin_api::{validate_tree, UiTree};
use serde_json::{json, Value};

/// A small deterministic generator, so every run sees the same mutations.
struct Xorshift(u64);

impl Xorshift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

fn base_tree() -> Value {
    json!({
        "version": 1,
        "root": {"type": "stack", "gap": "medium", "children": [
            {"type": "heading", "level": 2, "text": "Notes"},
            {"type": "text", "text": "Hello there"},
            {"type": "row", "align": "between", "wrap": true, "children": [
                {"type": "badge", "text": "New", "tone": "info"},
                {"type": "button", "id": "save", "label": "Save", "variant": "primary"}
            ]},
            {"type": "list", "items": [{"id": "a", "title": "A", "actionId": "open", "badge": {"text": "1"}}]},
            {"type": "divider"}
        ]}
    })
}

/// Every object and array node in the value, as a path of keys and indexes.
fn containers(value: &Value, path: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    match value {
        Value::Object(map) => {
            out.push(path.clone());
            for (key, child) in map {
                path.push(key.clone());
                containers(child, path, out);
                path.pop();
            }
        }
        Value::Array(items) => {
            out.push(path.clone());
            for (index, child) in items.iter().enumerate() {
                path.push(index.to_string());
                containers(child, path, out);
                path.pop();
            }
        }
        _ => {}
    }
}

fn node_at_mut<'a>(value: &'a mut Value, path: &[String]) -> Option<&'a mut Value> {
    path.iter().try_fold(value, |current, key| match current {
        Value::Object(map) => map.get_mut(key),
        Value::Array(items) => key
            .parse::<usize>()
            .ok()
            .and_then(|index| items.get_mut(index)),
        _ => None,
    })
}

/// Parses and validates; a value that does not even deserialize is refused.
fn accepted(value: Value) -> bool {
    serde_json::from_value::<UiTree>(value).is_ok_and(|tree| validate_tree(&tree).is_ok())
}

#[test]
fn the_base_tree_is_valid() {
    assert!(accepted(base_tree()));
}

#[test]
fn an_unknown_field_on_any_node_is_never_accepted() {
    let mut rng = Xorshift(0x9E37_79B9_7F4A_7C15);
    let mut paths = Vec::new();
    containers(&base_tree(), &mut Vec::new(), &mut paths);
    for round in 0..600 {
        let mut tree = base_tree();
        let path = &paths[rng.below(paths.len())];
        let node = node_at_mut(&mut tree, path).expect("path exists");
        if let Value::Object(map) = node {
            map.insert(
                format!("script{round}"),
                json!("<img src=x onerror=alert(1)>"),
            );
        } else {
            continue;
        }
        assert!(
            !accepted(tree),
            "round {round}: a node with an unknown field validated"
        );
    }
}

#[test]
fn random_text_and_control_characters_never_panic_and_control_characters_are_refused() {
    let mut rng = Xorshift(0xD1B5_4A32_D192_ED03);
    for round in 0..400 {
        let mut tree = base_tree();
        let length = 1 + rng.below(64);
        let text: String = (0..length)
            .map(|_| char::from_u32((rng.next() % 0x2FF) as u32).unwrap_or('?'))
            .collect();
        tree["root"]["children"][1]["text"] = json!(text.clone());
        let has_bad_control = text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t');
        let ok = accepted(tree);
        if has_bad_control {
            assert!(
                !ok,
                "round {round}: a control character validated: {text:?}"
            );
        }
    }
}

#[test]
fn nesting_past_depth_twelve_and_trees_past_256_kib_are_refused() {
    let mut deep = json!({"type": "divider"});
    for _ in 0..12 {
        deep = json!({"type": "stack", "children": [deep]});
    }
    assert!(!accepted(json!({"version": 1, "root": deep})));

    let big = "x".repeat(4000);
    let children: Vec<Value> = (0..80)
        .map(|_| json!({"type": "text", "text": big.clone()}))
        .collect();
    assert!(!accepted(json!({
        "version": 1,
        "root": {"type": "stack", "children": children}
    })));
}

#[test]
fn a_tree_cannot_declare_a_version_or_root_it_does_not_own() {
    let mut tree = base_tree();
    tree["version"] = json!(2);
    assert!(!accepted(tree));

    let mut tree = base_tree();
    tree["html"] = json!("<b>x</b>");
    assert!(!accepted(tree));
}
