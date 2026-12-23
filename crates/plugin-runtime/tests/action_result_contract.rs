//! Action-result contract parity: runs every `action` case from the shared
//! `packages/contracts/fixtures/plugin-invalid.json` boundary through `validate_action_result`,
//! and covers the accept/reject matrix the contract (and `packages/plugin-sdk/src/validate.ts`)
//! requires for notice/insert/copy text.
//!
//! Mirrors the TS-side parity test in `packages/plugin-sdk/src/fixtures.test.ts`; the manifest/tree
//! cases live in `crates/plugin-api/tests/fixtures_contract.rs` because those validators do.

use peppy_plugin_api::{ActionResult, NoticeTone};
use peppy_plugin_runtime::validate_action_result;
use serde_json::Value;

const MIN_ACTION_CASES: usize = 9;

fn invalid_fixture() -> Value {
    let text = include_str!("../../../packages/contracts/fixtures/plugin-invalid.json");
    serde_json::from_str(text).expect("fixture is JSON")
}

/// Every `action` case in the shared fixture must be rejected by the runtime validator.
#[test]
fn shared_action_cases_are_rejected() {
    let fixture = invalid_fixture();
    let cases = fixture["cases"].as_array().expect("cases array");
    let action_cases: Vec<&Value> = cases
        .iter()
        .filter(|case| case["target"].as_str() == Some("action"))
        .collect();
    assert!(
        action_cases.len() >= MIN_ACTION_CASES,
        "expected at least {MIN_ACTION_CASES} action cases, found {}",
        action_cases.len()
    );
    for case in &action_cases {
        let name = case["name"].as_str().expect("case name");
        let result: ActionResult =
            serde_json::from_value(case["value"].clone()).unwrap_or_else(|error| {
                panic!("{name}: fixture value is not a valid ActionResult: {error}")
            });
        assert!(
            validate_action_result(&result).is_err(),
            "{name}: invalid action result was accepted"
        );
    }
}

#[test]
fn none_render_attach_and_open_keep_their_existing_behaviour() {
    assert!(validate_action_result(&ActionResult::None {}).is_ok());

    let tree = serde_json::from_value::<peppy_plugin_api::UiTree>(serde_json::json!({
        "version": 1,
        "root": { "type": "text", "text": "ok" }
    }))
    .expect("tree parses");
    assert!(validate_action_result(&ActionResult::Render { tree }).is_ok());

    assert!(
        validate_action_result(&ActionResult::Open {
            conversation_id: "c1".to_owned()
        })
        .is_ok()
    );
}

#[test]
fn notice_accepts_non_empty_control_free_text_within_the_limit() {
    assert!(
        validate_action_result(&ActionResult::Notice {
            tone: NoticeTone::Info,
            text: "x".to_owned(),
        })
        .is_ok()
    );
    assert!(
        validate_action_result(&ActionResult::Notice {
            tone: NoticeTone::Error,
            text: "Saved.".to_owned(),
        })
        .is_ok()
    );
    // Unicode (non-control) characters count as characters and are accepted up to the cap.
    assert!(
        validate_action_result(&ActionResult::Notice {
            tone: NoticeTone::Warning,
            text: "é".repeat(280),
        })
        .is_ok()
    );
}

#[test]
fn notice_rejects_empty_text() {
    assert!(
        validate_action_result(&ActionResult::Notice {
            tone: NoticeTone::Info,
            text: String::new(),
        })
        .is_err()
    );
}

#[test]
fn notice_rejects_text_over_280_characters() {
    assert!(
        validate_action_result(&ActionResult::Notice {
            tone: NoticeTone::Info,
            text: "x".repeat(281),
        })
        .is_err()
    );
}

#[test]
fn notice_rejects_every_control_character_including_tab_and_newline() {
    for sample in [
        "\u{0}", "\u{7}", "\u{8}", "\t", "\n", "\u{b}", "\u{c}", "\r", "\u{1b}", "\u{7f}", "\u{9f}",
    ] {
        let text = format!("a{sample}b");
        let result = ActionResult::Notice {
            tone: NoticeTone::Info,
            text,
        };
        assert!(
            validate_action_result(&result).is_err(),
            "notice with control char U+{:04X} was accepted",
            sample.chars().next().unwrap() as u32
        );
    }
}

#[test]
fn insert_and_copy_accept_tab_and_newline_within_the_limit() {
    for text in [
        "Hello".to_owned(),
        "line1\nline2".to_owned(),
        "a\tb".to_owned(),
        "\t\n\t\n".to_owned(),
        "x".repeat(4_000),
    ] {
        let text = text.to_owned();
        assert!(
            validate_action_result(&ActionResult::Insert { text: text.clone() }).is_ok(),
            "insert rejected a valid body"
        );
        assert!(
            validate_action_result(&ActionResult::Copy { text }).is_ok(),
            "copy rejected a valid body"
        );
    }
}

#[test]
fn insert_and_copy_reject_text_over_4000_characters() {
    for result in [
        ActionResult::Insert {
            text: "x".repeat(4_001),
        },
        ActionResult::Copy {
            text: "x".repeat(4_001),
        },
    ] {
        assert!(
            validate_action_result(&result).is_err(),
            "{result:?} over the cap accepted"
        );
    }
}

#[test]
fn insert_and_copy_reject_control_characters_other_than_tab_and_newline() {
    for sample in [
        "\u{0}", "\u{7}", "\u{8}", "\u{b}", "\u{c}", "\r", "\u{1b}", "\u{7f}", "\u{9f}",
    ] {
        let text = format!("a{sample}b");
        assert!(
            validate_action_result(&ActionResult::Insert { text: text.clone() }).is_err(),
            "insert accepted control char U+{:04X}",
            sample.chars().next().unwrap() as u32
        );
        assert!(
            validate_action_result(&ActionResult::Copy { text }).is_err(),
            "copy accepted control char U+{:04X}",
            sample.chars().next().unwrap() as u32
        );
    }
}
