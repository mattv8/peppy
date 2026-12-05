//! Unit-test fixtures shared by this crate's suites.

use peppy_client_core::{Client, EnvelopePurpose};
use peppy_crypto::{
    EncryptedEnvelope, KeyProfile, KeyPurpose, decrypt, derive_purpose_key, derive_root_key,
};

/// Acknowledges only this device's setup capability envelope (`network_records_capability`,
/// published once per key epoch by unlock). Fixtures whose subject is not device negotiation call
/// it right after unlock. Identity is the authenticated kind of the sealed envelope, decrypted
/// with the fixture profile; at most one such envelope may exist.
pub(crate) fn settle_setup_capability(client: &Client, profile: &KeyProfile, passphrase: &str) {
    let root = derive_root_key(passphrase, profile).unwrap();
    let event = derive_purpose_key(&root, profile, KeyPurpose::Event).unwrap();
    let command = derive_purpose_key(&root, profile, KeyPurpose::Command).unwrap();
    let setup: Vec<_> = client
        .pending_outbox()
        .unwrap()
        .into_iter()
        .filter(|envelope| {
            if envelope.vault_id.0 != profile.vault_id || envelope.key_epoch != profile.key_epoch {
                return false;
            }
            let key = match envelope.purpose {
                EnvelopePurpose::Event => &event,
                EnvelopePurpose::Command => &command,
            };
            let (nonce, ciphertext) = envelope.ciphertext.split_at(24);
            let encrypted = EncryptedEnvelope {
                nonce: nonce.try_into().unwrap(),
                ciphertext: ciphertext.to_vec(),
            };
            let Ok(plaintext) = decrypt(key, &envelope.aad_bytes().unwrap(), &encrypted) else {
                return false;
            };
            serde_json::from_slice::<serde_json::Value>(&plaintext)
                .is_ok_and(|value| value["kind"] == "network_records_capability")
        })
        .collect();
    assert!(
        setup.len() <= 1,
        "expected at most one setup capability envelope: {setup:?}"
    );
    for envelope in setup {
        client.ack_outbox(envelope.envelope_id).unwrap();
    }
}
