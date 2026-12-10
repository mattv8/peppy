//! Deterministic avatar identities shared by desktop surfaces.

use std::collections::BTreeSet;

pub const PALETTE_SIZE: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvatarKind {
    Person,
    Group,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationAvatar {
    pub seed: String,
    pub kind: AvatarKind,
}

/// Normalizes an address into a stable avatar seed key.
pub fn seed_key(address: &str) -> String {
    let trimmed = collapse_ascii_whitespace(address);
    if trimmed.is_empty() {
        return trimmed;
    }

    if is_phone_like(&trimmed) {
        let digits: String = trimmed.chars().filter(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return trimmed;
        }
        if digits.len() >= 7 {
            if trimmed.starts_with('+') {
                return format!("+{digits}");
            }
            if digits.len() == 10 {
                return format!("+1{digits}");
            }
            if digits.len() == 11 && digits.starts_with('1') {
                return format!("+{digits}");
            }
        }
        return digits;
    }

    trimmed.to_ascii_lowercase()
}

pub fn fnv1a32(value: &str) -> u32 {
    value.as_bytes().iter().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
}

pub fn palette_index(seed: &str) -> usize {
    (fnv1a32(seed) as usize) % PALETTE_SIZE
}

pub fn conversation_avatar(
    id: &str,
    name: &str,
    participants: Option<&[String]>,
    recipientless: bool,
) -> ConversationAvatar {
    if recipientless {
        return person_avatar(id);
    }

    let addresses: Vec<&str> = participants
        .filter(|participants| !participants.is_empty())
        .map(|participants| participants.iter().map(String::as_str).collect())
        .unwrap_or_else(|| name.split(", ").collect());
    let keys: BTreeSet<String> = addresses
        .into_iter()
        .map(seed_key)
        .filter(|key| !key.is_empty())
        .collect();

    match keys.len() {
        0 => person_avatar(id),
        1 => ConversationAvatar {
            seed: keys.into_iter().next().expect("one seed key"),
            kind: AvatarKind::Person,
        },
        _ => ConversationAvatar {
            seed: format!("group:{}", keys.into_iter().collect::<Vec<_>>().join(",")),
            kind: AvatarKind::Group,
        },
    }
}

pub fn contact_seed<'a>(phones: impl IntoIterator<Item = &'a str>, contact_id: &str) -> String {
    phones
        .into_iter()
        .map(seed_key)
        .find(|key| !key.is_empty())
        .unwrap_or_else(|| format!("contact:{contact_id}"))
}

pub fn initials(name: &str, max: usize) -> String {
    name.split_whitespace()
        .filter_map(|word| {
            word.chars()
                .next()
                .filter(|character| character.is_alphabetic())
        })
        .flat_map(char::to_uppercase)
        .take(max)
        .collect()
}

fn collapse_ascii_whitespace(value: &str) -> String {
    let mut result = String::new();
    let mut pending_space = false;

    for character in value.chars() {
        if matches!(character, ' ' | '\t' | '\n' | '\r') {
            pending_space = !result.is_empty();
        } else {
            if pending_space {
                result.push(' ');
                pending_space = false;
            }
            result.push(character);
        }
    }

    result
}

fn is_phone_like(value: &str) -> bool {
    let value = value.strip_prefix('+').unwrap_or(value);
    !value.is_empty()
        && value.chars().all(|character| {
            character.is_ascii_digit() || matches!(character, ' ' | '(' | ')' | '.' | '-')
        })
}

fn person_avatar(id: &str) -> ConversationAvatar {
    ConversationAvatar {
        seed: format!("conversation:{id}"),
        kind: AvatarKind::Person,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct AvatarVectors {
        seeds: Vec<(String, String, String, usize)>,
        conversations: Vec<(ConversationInput, String, String, usize)>,
        initials: Vec<(String, usize, String)>,
    }

    #[derive(Deserialize)]
    struct ConversationInput {
        id: String,
        name: String,
        participants: Option<Vec<String>>,
        #[serde(default)]
        recipientless: bool,
    }

    fn vectors() -> AvatarVectors {
        serde_json::from_str(include_str!(
            "../../../packages/contracts/fixtures/avatar-vectors.json"
        ))
        .expect("valid avatar vectors")
    }

    #[test]
    fn conversation_vector_rejects_invalid_recipientless_type() {
        assert!(
            serde_json::from_str::<ConversationInput>(
                r#"{"id":"c","name":"name","recipientless":0}"#
            )
            .is_err()
        );
    }

    #[test]
    fn seed_keys_hashes_and_palette_indexes_match_contract_vectors() {
        let vectors = vectors();
        for (input, expected_key, hash, expected_index) in vectors.seeds {
            let expected_hash = u32::from_str_radix(&hash, 16).unwrap();
            let key = seed_key(&input);
            assert_eq!(key, expected_key, "seed key for {input:?}");
            assert_eq!(palette_index(&key), expected_index, "index for {input:?}");
            assert_eq!(fnv1a32(&key), expected_hash, "hash for {input:?}");
        }
        assert_eq!(seed_key(""), "");
        assert_eq!(fnv1a32(""), 0x811c_9dc5);
        assert_eq!(fnv1a32("a"), 0xe40c_292c);
    }

    #[test]
    fn conversation_avatars_match_contract_vectors() {
        let vectors = vectors();
        for (input, seed, kind, index) in vectors.conversations {
            let kind = match kind.as_str() {
                "person" => AvatarKind::Person,
                "group" => AvatarKind::Group,
                other => panic!("unknown avatar kind: {other}"),
            };
            let avatar = conversation_avatar(
                &input.id,
                &input.name,
                input.participants.as_deref(),
                input.recipientless,
            );
            assert_eq!(
                avatar,
                ConversationAvatar {
                    seed: seed.into(),
                    kind
                }
            );
            assert_eq!(palette_index(&avatar.seed), index);
        }
    }

    #[test]
    fn contact_seed_uses_first_non_empty_phone_key_or_contact_id() {
        assert_eq!(
            contact_seed(["", " (801) 555-1234 "], "contact-1"),
            "+18015551234"
        );
        assert_eq!(contact_seed(["", " \t"], "contact-1"), "contact:contact-1");
    }

    #[test]
    fn initials_match_contract_vectors() {
        let vectors = vectors();
        for (name, max, expected) in vectors.initials {
            assert_eq!(initials(&name, max), expected, "initials for {name:?}");
        }
    }
}
