use super::{Failure, core, invalid};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

pub(super) fn json_result(value: String) -> Result<Value, Failure> {
    serde_json::from_str(&value).map_err(|_| core(peppy_client_core::Error::Database))
}

pub(super) fn require_empty(args: Value) -> Result<(), Failure> {
    if args.as_object().is_some_and(|value| value.is_empty()) {
        Ok(())
    } else {
        Err(invalid())
    }
}

pub(super) fn deserialize_empty(args: Value) -> Result<(), Failure> {
    serde_json::from_value::<EmptyArgs>(args)
        .map(|_| ())
        .map_err(|_| invalid())
}

pub(super) fn deserialize_empty_raw(raw: &RawValue) -> Result<(), Failure> {
    serde_json::from_str::<EmptyArgs>(raw.get())
        .map(|_| ())
        .map_err(|_| invalid())
}

pub(super) fn empty_object_raw(raw: &RawValue) -> Result<(), Failure> {
    match serde_json::from_str::<serde_json::Map<String, Value>>(raw.get()) {
        Ok(value) if value.is_empty() => Ok(()),
        _ => Err(invalid()),
    }
}

pub(super) fn canonical_decimal(value: &str) -> Result<&str, Failure> {
    if value.is_empty()
        || (value.len() > 1 && value.starts_with('0'))
        || !value.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    Ok(value)
}

pub(super) fn canonical_u64(value: &str) -> Result<u64, Failure> {
    canonical_decimal(value)?.parse().map_err(|_| invalid())
}

pub(super) fn hex_digest_32(value: &str) -> Result<[u8; 32], Failure> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid());
    }
    let mut digest = [0; 32];
    let (pairs, []) = value.as_bytes().as_chunks::<2>() else {
        return Err(invalid());
    };
    for (index, pair) in pairs.iter().enumerate() {
        let high = (pair[0] as char).to_digit(16).ok_or_else(invalid)?;
        let low = (pair[1] as char).to_digit(16).ok_or_else(invalid)?;
        digest[index] = ((high << 4) | low) as u8;
    }
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_argument_helpers_preserve_their_distinct_serde_contracts() {
        for text in ["null", "{}", "[]", r#"{"extra":1}"#, "1", r#""""#] {
            let value: Value = serde_json::from_str(text).unwrap();
            let raw = RawValue::from_string(text.to_owned()).unwrap();
            assert_eq!(
                require_empty(value.clone()).is_ok(),
                value.as_object().is_some_and(|object| object.is_empty())
            );
            assert_eq!(
                deserialize_empty(value.clone()).is_ok(),
                serde_json::from_value::<EmptyArgs>(value).is_ok()
            );
            assert_eq!(
                deserialize_empty_raw(&raw).is_ok(),
                serde_json::from_str::<EmptyArgs>(text).is_ok()
            );
            assert_eq!(
                empty_object_raw(&raw).is_ok(),
                serde_json::from_str::<serde_json::Map<String, Value>>(text)
                    .is_ok_and(|object| object.is_empty())
            );
        }
    }
}
