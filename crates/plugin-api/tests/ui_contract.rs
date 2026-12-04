use peppy_plugin_api::{UiEvent, UiTree, validate_tree};
use serde_json::{Value, json};

/// Wraps one node in a stack root and reports whether the tree parses and validates.
fn node_accepted(node: Value) -> bool {
    tree_accepted(json!({"version": 1, "root": {"type": "stack", "children": [node]}}))
}

fn tree_accepted(value: Value) -> bool {
    serde_json::from_value::<UiTree>(value).is_ok_and(|tree| validate_tree(&tree).is_ok())
}

fn text(value: &str) -> Value {
    json!({"type": "text", "text": value})
}

#[test]
fn valid_tree_round_trips_and_validates() {
    let input = json!({
        "version": 1,
        "root": {"type": "stack", "gap": "medium", "children": [
            {"type": "heading", "level": 2, "text": "Notes"},
            {"type": "row", "align": "between", "wrap": true, "children": [
                {"type": "badge", "text": "New", "tone": "info"},
                {"type": "button", "id": "save", "label": "Save", "variant": "primary"}
            ]},
            {"type": "list", "items": [{"id": "a", "title": "A", "actionId": "open", "badge": {"text": "1"}}]},
            {"type": "divider"}
        ]}
    });
    let parsed: UiTree = serde_json::from_value(input.clone()).unwrap();
    assert!(validate_tree(&parsed).is_ok());
    assert_eq!(serde_json::to_value(parsed).unwrap(), input);
}

#[test]
fn unknown_node_types_and_fields_are_rejected() {
    assert!(!node_accepted(json!({"type": "iframe", "src": "x"})));
    assert!(!node_accepted(
        json!({"type": "text", "text": "a", "html": "<b>"})
    ));
    assert!(!node_accepted(json!({"type": "divider", "extra": true})));
    assert!(!tree_accepted(
        json!({"version": 2, "root": {"type": "divider"}})
    ));
}

#[test]
fn node_count_is_at_most_2000() {
    let with_nodes = |count: usize| {
        let children: Vec<Value> = (0..count - 1).map(|_| json!({"type": "divider"})).collect();
        tree_accepted(json!({"version": 1, "root": {"type": "stack", "children": children}}))
    };
    assert!(with_nodes(2000));
    assert!(!with_nodes(2001));
}

fn nested(levels: usize) -> Value {
    let mut node = text("leaf");
    for _ in 1..levels {
        node = json!({"type": "stack", "children": [node]});
    }
    json!({"version": 1, "root": node})
}

#[test]
fn depth_is_at_most_12_with_the_root_at_depth_one() {
    assert!(tree_accepted(nested(12)));
    assert!(!tree_accepted(nested(13)));
}

#[test]
fn serialized_tree_is_at_most_256_kib() {
    let big = |count: usize| {
        let children: Vec<Value> = (0..count).map(|_| text(&"x".repeat(4000))).collect();
        tree_accepted(json!({"version": 1, "root": {"type": "stack", "children": children}}))
    };
    assert!(big(64));
    assert!(!big(66));
}

/// Builds a valid tree whose serialized size is exactly `target` bytes, filling with 4000-character
/// text nodes and ending with one shorter text node.
fn tree_of_bytes(target: usize) -> Value {
    let wrap =
        |children: &[Value]| json!({"version": 1, "root": {"type": "stack", "children": children}});
    let size = |children: &[Value]| serde_json::to_vec(&wrap(children)).unwrap().len();
    let mut children: Vec<Value> = Vec::new();
    loop {
        let current = size(&children);
        if current == target {
            return wrap(&children);
        }
        let mut with_empty = children.clone();
        with_empty.push(text(""));
        let overhead = size(&with_empty) - current;
        let room = target - current - overhead;
        children.push(text(&"x".repeat(room.min(4000))));
    }
}

#[test]
fn tree_at_exactly_256_kib_is_accepted() {
    let value = tree_of_bytes(256 * 1024);
    let tree: UiTree = serde_json::from_value(value).unwrap();
    assert_eq!(serde_json::to_vec(&tree).unwrap().len(), 256 * 1024);
    assert!(validate_tree(&tree).is_ok());
}

#[test]
fn tree_one_byte_over_256_kib_is_rejected() {
    let value = tree_of_bytes(256 * 1024 + 1);
    let tree: UiTree = serde_json::from_value(value).unwrap();
    assert_eq!(serde_json::to_vec(&tree).unwrap().len(), 256 * 1024 + 1);
    assert!(validate_tree(&tree).is_err());
}

#[test]
fn multibyte_text_counts_characters_not_bytes() {
    let accepted = node_accepted(text(&"é".repeat(4000)));
    assert!(accepted);
    assert!(!node_accepted(text(&"é".repeat(4001))));
    assert!(node_accepted(
        json!({"type": "button", "id": "b", "label": "界".repeat(40)})
    ));
    assert!(!node_accepted(
        json!({"type": "button", "id": "b", "label": "界".repeat(41)})
    ));
}

#[test]
fn titles_labels_and_texts_must_be_non_empty() {
    assert!(node_accepted(
        json!({"type": "heading", "level": 2, "text": "H"})
    ));
    assert!(!node_accepted(
        json!({"type": "heading", "level": 2, "text": ""})
    ));
    assert!(node_accepted(json!({"type": "badge", "text": "B"})));
    assert!(!node_accepted(json!({"type": "badge", "text": ""})));
    assert!(node_accepted(
        json!({"type": "button", "id": "b", "label": "B"})
    ));
    assert!(!node_accepted(
        json!({"type": "button", "id": "b", "label": ""})
    ));
    assert!(node_accepted(
        json!({"type": "link", "url": "https://example.com", "label": "L"})
    ));
    assert!(!node_accepted(
        json!({"type": "link", "url": "https://example.com", "label": ""})
    ));
    assert!(node_accepted(
        json!({"type": "form", "id": "f", "submitLabel": "S", "children": []})
    ));
    assert!(!node_accepted(
        json!({"type": "form", "id": "f", "submitLabel": "", "children": []})
    ));
    assert!(node_accepted(
        json!({"type": "switch", "id": "s", "label": "L", "checked": false})
    ));
    assert!(!node_accepted(
        json!({"type": "switch", "id": "s", "label": "", "checked": false})
    ));
    assert!(node_accepted(
        json!({"type": "keyValue", "items": [{"label": "L", "value": ""}]})
    ));
    assert!(!node_accepted(
        json!({"type": "keyValue", "items": [{"label": "", "value": "V"}]})
    ));
    assert!(node_accepted(
        json!({"type": "list", "items": [{"id": "a", "title": "A"}]})
    ));
    assert!(!node_accepted(
        json!({"type": "list", "items": [{"id": "a", "title": ""}]})
    ));
    assert!(node_accepted(
        json!({"type": "table", "columns": [{"id": "c", "label": "L"}], "rows": []})
    ));
    assert!(!node_accepted(
        json!({"type": "table", "columns": [{"id": "c", "label": ""}], "rows": []})
    ));
    assert!(node_accepted(json!({"type": "text", "text": ""})));
}

#[test]
fn select_option_values_are_unique_and_the_value_must_be_an_option() {
    let select = |options: Value, value: Option<&str>| {
        let mut node = json!({"type": "select", "id": "s", "label": "L", "options": options});
        if let Some(value) = value {
            node["value"] = json!(value);
        }
        node_accepted(node)
    };
    let options = json!([{"value": "a", "label": "A"}, {"value": "b", "label": "B"}]);
    assert!(select(options.clone(), None));
    assert!(select(options.clone(), Some("b")));
    assert!(!select(options.clone(), Some("c")));
    let duplicate = json!([{"value": "a", "label": "A"}, {"value": "a", "label": "B"}]);
    assert!(!select(duplicate, None));
    let max = json!([{"value": "v".repeat(120), "label": "A"}]);
    assert!(select(max.clone(), Some(&"v".repeat(120))));
    let over = json!([{"value": "v".repeat(121), "label": "A"}]);
    assert!(!select(over, None));
}

#[test]
fn list_action_ids_may_repeat_in_one_list_but_not_clash_with_nodes_or_other_lists() {
    let item = |id: &str, action: &str| json!({"id": id, "title": "T", "actionId": action});
    let list = |items: Vec<Value>| json!({"type": "list", "items": items});
    assert!(node_accepted(json!({"type": "stack", "children": [
        list(vec![item("a", "open"), item("b", "open")])
    ]})));
    assert!(!node_accepted(json!({"type": "stack", "children": [
        list(vec![item("a", "open")]),
        list(vec![item("b", "open")])
    ]})));
    assert!(!node_accepted(json!({"type": "stack", "children": [
        list(vec![item("a", "save")]),
        {"type": "button", "id": "save", "label": "Save"}
    ]})));
    assert!(!node_accepted(json!({"type": "stack", "children": [
        {"type": "textInput", "id": "name", "label": "Name"},
        list(vec![item("a", "name")])
    ]})));
    assert!(node_accepted(json!({"type": "stack", "children": [
        list(vec![item("a", "open")]),
        {"type": "button", "id": "save", "label": "Save"}
    ]})));
}

#[test]
fn forms_cannot_nest() {
    let form = |children: Value| json!({"type": "form", "id": "f", "submitLabel": "Send", "children": children});
    assert!(node_accepted(form(
        json!([{"type": "textInput", "id": "a", "label": "A"}])
    )));
    assert!(!node_accepted(form(json!([form(json!([]))]))));
}

#[test]
fn node_ids_are_unique_and_match_the_pattern() {
    let button = |id: &str| json!({"type": "button", "id": id, "label": "B"});
    assert!(node_accepted(
        json!({"type": "stack", "children": [button("a"), button("b")]})
    ));
    assert!(!node_accepted(
        json!({"type": "stack", "children": [button("a"), button("a")]})
    ));
    assert!(node_accepted(button(&"a".repeat(64))));
    assert!(!node_accepted(button(&"a".repeat(65))));
    assert!(!node_accepted(button("a b")));
    assert!(!node_accepted(button("")));
}

#[test]
fn text_allows_newlines_and_tabs_but_no_other_control_characters() {
    assert!(node_accepted(text("line\none\tcol")));
    assert!(!node_accepted(text("bell\u{7}")));
    assert!(!node_accepted(
        json!({"type": "button", "id": "b", "label": "bad\nlabel"})
    ));
}

#[test]
fn text_is_at_most_4000_characters() {
    assert!(node_accepted(text(&"x".repeat(4000))));
    assert!(!node_accepted(text(&"x".repeat(4001))));
}

#[test]
fn heading_level_is_two_or_three() {
    assert!(node_accepted(
        json!({"type": "heading", "level": 2, "text": "H"})
    ));
    assert!(node_accepted(
        json!({"type": "heading", "level": 3, "text": "H"})
    ));
    assert!(!node_accepted(
        json!({"type": "heading", "level": 1, "text": "H"})
    ));
    assert!(!node_accepted(
        json!({"type": "heading", "level": 4, "text": "H"})
    ));
}

#[test]
fn list_allows_500_items_and_titles_of_120_characters() {
    let items = |count: usize, title: usize| -> Vec<Value> {
        (0..count)
            .map(|i| json!({"id": format!("i{i}"), "title": "t".repeat(title)}))
            .collect()
    };
    assert!(node_accepted(
        json!({"type": "list", "items": items(500, 120)})
    ));
    assert!(!node_accepted(
        json!({"type": "list", "items": items(501, 120)})
    ));
    assert!(!node_accepted(
        json!({"type": "list", "items": items(1, 121)})
    ));
}

#[test]
fn list_trailing_and_badge_limits() {
    let with = |item: Value| node_accepted(json!({"type": "list", "items": [item]}));
    assert!(with(
        json!({"id": "a", "title": "A", "trailing": "t".repeat(40)})
    ));
    assert!(!with(
        json!({"id": "a", "title": "A", "trailing": "t".repeat(41)})
    ));
    assert!(with(
        json!({"id": "a", "title": "A", "badge": {"text": "b".repeat(40)}})
    ));
    assert!(!with(
        json!({"id": "a", "title": "A", "badge": {"text": "b".repeat(41)}})
    ));
    assert!(!with(
        json!({"id": "a", "title": "A", "actionId": "bad id"})
    ));
}

#[test]
fn table_columns_rows_and_cells_have_limits() {
    let columns = |count: usize| -> Vec<Value> {
        (0..count)
            .map(|i| json!({"id": format!("c{i}"), "label": "L"}))
            .collect()
    };
    let table = |columns: Vec<Value>, rows: Vec<Value>| json!({"type": "table", "columns": columns, "rows": rows});
    assert!(node_accepted(table(columns(1), vec![])));
    assert!(node_accepted(table(columns(12), vec![])));
    assert!(!node_accepted(table(columns(0), vec![])));
    assert!(!node_accepted(table(columns(13), vec![])));

    let rows = |count: usize, value: usize| -> Vec<Value> {
        (0..count)
            .map(|i| json!({"id": format!("r{i}"), "cells": {"c0": "v".repeat(value)}}))
            .collect()
    };
    assert!(node_accepted(table(columns(1), rows(500, 0))));
    assert!(!node_accepted(table(columns(1), rows(501, 0))));
    assert!(node_accepted(table(columns(1), rows(1, 4000))));
    assert!(!node_accepted(table(columns(1), rows(1, 4001))));
    assert!(!node_accepted(table(
        columns(1),
        vec![json!({"id": "r", "cells": {"missing": "x"}})]
    )));
    assert!(!node_accepted(table(
        columns(1),
        vec![
            json!({"id": "r", "cells": {}}),
            json!({"id": "r", "cells": {}})
        ]
    )));
}

#[test]
fn key_value_allows_100_items() {
    let items = |count: usize| -> Vec<Value> {
        (0..count)
            .map(|_| json!({"label": "L", "value": "V"}))
            .collect()
    };
    assert!(node_accepted(
        json!({"type": "keyValue", "items": items(100)})
    ));
    assert!(!node_accepted(
        json!({"type": "keyValue", "items": items(101)})
    ));
}

#[test]
fn badge_text_is_at_most_40_characters() {
    assert!(node_accepted(
        json!({"type": "badge", "text": "b".repeat(40)})
    ));
    assert!(!node_accepted(
        json!({"type": "badge", "text": "b".repeat(41)})
    ));
}

#[test]
fn button_label_is_at_most_40_characters() {
    assert!(node_accepted(
        json!({"type": "button", "id": "b", "label": "b".repeat(40)})
    ));
    assert!(!node_accepted(
        json!({"type": "button", "id": "b", "label": "b".repeat(41)})
    ));
}

#[test]
fn link_must_be_https_and_at_most_2048_characters() {
    let link = |url: &str| node_accepted(json!({"type": "link", "url": url, "label": "L"}));
    assert!(link("https://example.com/"));
    let max = format!("https://example.com/{}", "a".repeat(2048 - 20));
    assert_eq!(max.len(), 2048);
    assert!(link(&max));
    assert!(!link(&format!("{max}a")));
    assert!(!link("http://example.com/"));
    assert!(!link("javascript:alert(1)"));
    assert!(!node_accepted(
        json!({"type": "link", "url": "https://example.com", "label": "l".repeat(121)})
    ));
}

#[test]
fn text_input_limits() {
    let input = |extra: Value| {
        let mut node = json!({"type": "textInput", "id": "t", "label": "L"});
        for (key, value) in extra.as_object().unwrap() {
            node[key] = value.clone();
        }
        node_accepted(node)
    };
    assert!(input(json!({"value": "v".repeat(10_000)})));
    assert!(!input(json!({"value": "v".repeat(10_001)})));
    assert!(input(json!({"value": "line\nbreak", "multiline": true})));
    assert!(input(json!({"placeholder": "p".repeat(120)})));
    assert!(!input(json!({"placeholder": "p".repeat(121)})));
    assert!(input(json!({"maxLength": 1})));
    assert!(!input(json!({"maxLength": 0})));
    assert!(input(json!({"maxLength": 10_000})));
    assert!(!input(json!({"maxLength": 10_001})));
    assert!(!node_accepted(
        json!({"type": "textInput", "id": "t", "label": "l".repeat(121)})
    ));
}

#[test]
fn select_has_one_to_100_options() {
    let options = |count: usize| -> Vec<Value> {
        (0..count)
            .map(|i| json!({"value": format!("v{i}"), "label": "L"}))
            .collect()
    };
    let select = |options: Vec<Value>| {
        node_accepted(json!({"type": "select", "id": "s", "label": "L", "options": options}))
    };
    assert!(select(options(1)));
    assert!(select(options(100)));
    assert!(!select(options(0)));
    assert!(!select(options(101)));
    assert!(!node_accepted(
        json!({"type": "select", "id": "s", "label": "L", "options": [{"value": "v", "label": "L"}], "value": "v".repeat(121)})
    ));
}

#[test]
fn switch_description_is_at_most_280_characters() {
    let switch = |description: String| {
        node_accepted(
            json!({"type": "switch", "id": "s", "label": "L", "checked": true, "description": description}),
        )
    };
    assert!(switch("d".repeat(280)));
    assert!(!switch("d".repeat(281)));
}

#[test]
fn form_submit_label_is_at_most_40_characters() {
    let form = |label: String| {
        node_accepted(json!({"type": "form", "id": "f", "submitLabel": label, "children": []}))
    };
    assert!(form("s".repeat(40)));
    assert!(!form("s".repeat(41)));
}

#[test]
fn empty_title_is_at_most_120_characters() {
    assert!(node_accepted(
        json!({"type": "empty", "title": "t".repeat(120)})
    ));
    assert!(!node_accepted(
        json!({"type": "empty", "title": "t".repeat(121)})
    ));
    assert!(!node_accepted(json!({"type": "empty", "title": ""})));
}

#[test]
fn image_src_is_a_package_relative_raster_path_with_bounded_size() {
    let image = |extra: Value| {
        let mut node = json!({"type": "image", "src": "assets/icon.png", "alt": "Icon"});
        for (key, value) in extra.as_object().unwrap() {
            node[key] = value.clone();
        }
        node_accepted(node)
    };
    assert!(image(json!({})));
    assert!(image(json!({"width": 640, "height": 1})));
    assert!(!image(json!({"width": 641})));
    assert!(!image(json!({"height": 0})));
    assert!(!image(json!({"alt": "a".repeat(281)})));
    assert!(!image(json!({"src": "assets/anim.gif"})));
    assert!(!image(json!({"src": "../icon.png"})));
    assert!(!image(json!({"src": "https://example.com/icon.png"})));
}

#[test]
fn ui_events_parse_with_their_documented_shapes() {
    let click: UiEvent =
        serde_json::from_value(json!({"type": "click", "id": "open", "itemId": "a"})).unwrap();
    assert_eq!(
        serde_json::to_value(click).unwrap(),
        json!({"type": "click", "id": "open", "itemId": "a"})
    );
    let change: UiEvent =
        serde_json::from_value(json!({"type": "change", "id": "on", "value": true})).unwrap();
    assert_eq!(
        serde_json::to_value(change).unwrap(),
        json!({"type": "change", "id": "on", "value": true})
    );
    let submit: UiEvent = serde_json::from_value(
        json!({"type": "submit", "id": "f", "values": {"a": "x", "b": false}}),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(submit).unwrap(),
        json!({"type": "submit", "id": "f", "values": {"a": "x", "b": false}})
    );
    assert!(
        serde_json::from_value::<UiEvent>(json!({"type": "click", "id": "x", "extra": 1})).is_err()
    );
}
