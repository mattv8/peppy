//! Output checks the runtime applies before a result leaves the sandbox. Surface rules (such as
//! `insert` only for composer actions) belong to the broker.

use peppy_plugin_api::{ActionResult, validate_tree};

const MAX_TEXT_CHARS: usize = 4_000;
const MAX_NOTICE_CHARS: usize = 280;
const MAX_NAME_BYTES: usize = 255;
const MAX_ATTACHMENT_BYTES: usize = 1024 * 1024;
const MAX_ID_BYTES: usize = 255;

/// Checks an `ActionResult` returned by a guest handler against the contract's limits.
pub fn validate_action_result(result: &ActionResult) -> Result<(), String> {
    match result {
        ActionResult::None {} => Ok(()),
        ActionResult::Render { tree } => validate_tree(tree),
        ActionResult::Insert { text } | ActionResult::Copy { text } => {
            within_chars(text, MAX_TEXT_CHARS, "text")
        }
        ActionResult::Notice { text, .. } => within_chars(text, MAX_NOTICE_CHARS, "notice text"),
        ActionResult::Attach {
            name, bytes_base64, ..
        } => {
            validate_basename(name)?;
            validate_base64(bytes_base64)
        }
        ActionResult::Open { conversation_id } => {
            if conversation_id.is_empty() || conversation_id.len() > MAX_ID_BYTES {
                return Err("open target is not a valid conversation id".to_owned());
            }
            Ok(())
        }
    }
}

fn within_chars(text: &str, limit: usize, label: &str) -> Result<(), String> {
    if text.chars().count() > limit {
        return Err(format!("{label} exceeds {limit} characters"));
    }
    Ok(())
}

fn validate_basename(name: &str) -> Result<(), String> {
    let invalid = name.is_empty()
        || name.len() > MAX_NAME_BYTES
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '\0'])
        || name.chars().any(char::is_control);
    if invalid {
        return Err("attachment name must be a plain basename".to_owned());
    }
    Ok(())
}

/// Accepts standard base64 whose decoded size fits the attachment limit. Decoding is left to the
/// broker; this check rejects only the size and the alphabet.
fn validate_base64(encoded: &str) -> Result<(), String> {
    let padding = encoded
        .bytes()
        .rev()
        .take_while(|byte| *byte == b'=')
        .count();
    let body = encoded.len() - padding;
    let alphabet_ok = encoded
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/' || byte == b'=');
    if !alphabet_ok || padding > 2 || !encoded.len().is_multiple_of(4) {
        return Err("attachment bytes are not base64".to_owned());
    }
    if body * 3 / 4 > MAX_ATTACHMENT_BYTES {
        return Err("attachment exceeds 1 MiB".to_owned());
    }
    Ok(())
}
