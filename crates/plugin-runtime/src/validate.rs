//! Output checks the runtime applies before a result leaves the sandbox. Surface rules (such as
//! `insert` only for composer actions) belong to the broker.

use peppy_plugin_api::{ActionResult, validate_tree};

const MAX_TEXT_CHARS: usize = 4_000;
const MAX_NOTICE_CHARS: usize = 280;
const MIN_NOTICE_CHARS: usize = 1;
const MAX_NAME_BYTES: usize = 255;
const MAX_ATTACHMENT_BYTES: usize = 1024 * 1024;
const MAX_ID_BYTES: usize = 255;

/// Checks an `ActionResult` returned by a guest handler against the contract's limits.
///
/// The text rules mirror `packages/plugin-sdk/src/validate.ts` exactly: `notice` text is 1 to 280
/// characters with no control characters at all (including `\n` and `\t`); `insert` and `copy` text
/// is at most 4,000 characters and may contain only tab and newline among the control characters.
pub fn validate_action_result(result: &ActionResult) -> Result<(), String> {
    match result {
        ActionResult::None {} => Ok(()),
        ActionResult::Render { tree } => validate_tree(tree),
        ActionResult::Insert { text } | ActionResult::Copy { text } => {
            body_within_chars(text, MAX_TEXT_CHARS, "text")
        }
        ActionResult::Notice { text, .. } => notice_within_chars(text),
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

/// Notice text: 1 to `MAX_NOTICE_CHARS` characters with no control characters. Mirrors the
/// `notice` rule in `packages/plugin-sdk/src/validate.ts`, which sets `min: 1` (no `lineBreaks`),
/// so tab and newline are rejected here along with every other control character.
fn notice_within_chars(text: &str) -> Result<(), String> {
    let count = text.chars().count();
    if !(MIN_NOTICE_CHARS..=MAX_NOTICE_CHARS).contains(&count) {
        return Err(format!(
            "notice text must be {MIN_NOTICE_CHARS} to {MAX_NOTICE_CHARS} characters"
        ));
    }
    if text.chars().any(char::is_control) {
        return Err("notice text must not contain control characters".to_owned());
    }
    Ok(())
}

/// `insert`/`copy` text: at most `limit` characters, with no control characters other than tab
/// and newline. Mirrors the `lineBreaks: true` rule in `packages/plugin-sdk/src/validate.ts`.
fn body_within_chars(text: &str, limit: usize, label: &str) -> Result<(), String> {
    if text.chars().count() > limit {
        return Err(format!("{label} exceeds {limit} characters"));
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(format!(
            "{label} must not contain control characters other than tab and newline"
        ));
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
