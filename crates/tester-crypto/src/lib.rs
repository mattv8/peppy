//! Small browser-worker crypto boundary for vault-bound tester envelopes.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use peppy_crypto::{
    CryptoError, EncryptedEnvelope, KeyPurpose, PurposeKey,
    beta_seats::{BetaSeatContext, BetaSeatKeypair, open_email, seal_email},
    decrypt, derive_purpose_key, derive_root_key, encrypt, profile_fingerprint_bytes,
    verify_vault_check_header,
};
use peppy_hosted_api::tester_admin_v2::{ALGORITHM, CiphertextV2, VERSION, VaultBindingV2};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_PLAINTEXT_BYTES: usize = 4096;
const MAX_SESSIONS: usize = 8;
const AAD_PREFIX: &[u8] = b"peppy-tester-vault-v2\0";

struct Session {
    binding: VaultBindingV2,
    fingerprint_bytes: [u8; 32],
    key: Box<PurposeKey>,
    beta_keypair: BetaSeatKeypair,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.binding.profile_fingerprint.zeroize();
        self.fingerprint_bytes.zeroize();
    }
}
#[derive(Default)]
pub struct TesterCryptoWorker {
    sessions: HashMap<Uuid, Session>,
}

/// Serialized `value` JSON of a successful command, or a complete failure envelope.
type Reply = Result<Zeroizing<String>, String>;

#[derive(Deserialize)]
struct Request<'a> {
    command: String,
    #[serde(default, borrow)]
    args: Option<&'a serde_json::value::RawValue>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UnlockRequest {
    passphrase: SecretString,
    binding: VaultBindingV2,
    vault_check_header: peppy_hosted_api::tester_admin_v2::VaultCheckHeaderV2,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EncryptRequest {
    handle: Uuid,
    registry_id: Uuid,
    entry_id: Uuid,
    key_id: Uuid,
    plaintext: SecretString,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DecryptRequest {
    handle: Uuid,
    registry_id: Uuid,
    entry_id: Uuid,
    key_id: Uuid,
    ciphertext: CiphertextV2,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CloseRequest {
    handle: Uuid,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BetaPublicKeyRequest {
    handle: Uuid,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BetaOpenRequest {
    handle: Uuid,
    program_id: Uuid,
    seat_id: Uuid,
    sealed_email: SecretString,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BetaResealRequest {
    from_handle: Uuid,
    to_handle: Uuid,
    program_id: Uuid,
    seat_id: Uuid,
    sealed_email: SecretString,
}
#[derive(Serialize)]
struct Failure {
    code: &'static str,
    message: &'static str,
}
/// Borrowed so that decrypted text is serialized without an intermediate `Value` copy.
#[derive(Serialize)]
struct PlaintextValue<'a> {
    plaintext: &'a str,
}
struct SecretString(Zeroizing<String>);
impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|value| Self(Zeroizing::new(value)))
    }
}
impl SecretString {
    fn as_str(&self) -> &str {
        &self.0
    }
}

fn failure(code: &'static str, message: &'static str) -> String {
    json!({"ok":false,"error":Failure { code, message }}).to_string()
}
fn parse_args<T: DeserializeOwned>(
    args: Option<&serde_json::value::RawValue>,
) -> Result<T, String> {
    serde_json::from_str(
        args.ok_or_else(|| failure("invalid-request", "The request is invalid."))?
            .get(),
    )
    .map_err(|_| failure("invalid-request", "The request is invalid."))
}
fn value_reply(value: Value) -> Zeroizing<String> {
    Zeroizing::new(value.to_string())
}
fn plaintext_reply(plaintext: &str) -> Zeroizing<String> {
    Zeroizing::new(
        serde_json::to_string(&PlaintextValue { plaintext }).expect("plaintext serializes"),
    )
}
fn crypto_failure(error: CryptoError) -> String {
    match error {
        CryptoError::AuthenticationFailed => failure(
            "authentication-failed",
            "The encrypted tester entry does not match this vault context.",
        ),
        _ => failure(
            "unlock-failed",
            "The vault phrase did not unlock this vault.",
        ),
    }
}

impl TesterCryptoWorker {
    pub fn dispatch(&mut self, input: &str) -> String {
        let mut output = self.dispatch_zeroizing(input);
        std::mem::take(&mut *output)
    }
    fn dispatch_zeroizing(&mut self, input: &str) -> Zeroizing<String> {
        match self.respond(input) {
            Ok(value) => Zeroizing::new(format!(r#"{{"ok":true,"value":{}}}"#, value.as_str())),
            Err(error) => Zeroizing::new(error),
        }
    }
    fn respond(&mut self, input: &str) -> Reply {
        if input.len() > MAX_REQUEST_BYTES {
            return Err(failure("invalid-request", "The request is invalid."));
        }
        let request: Request<'_> = serde_json::from_str(input)
            .map_err(|_| failure("invalid-request", "The request is invalid."))?;
        match request.command.as_str() {
            "unlock" => self.unlock(request.args),
            "encrypt" => self.encrypt(request.args),
            "decrypt" => self.decrypt(request.args),
            "betaPublicKey" => self.beta_public_key(request.args),
            "betaOpen" => self.beta_open(request.args),
            "betaReseal" => self.beta_reseal(request.args),
            "close" => self.close(request.args),
            _ => Err(failure("invalid-request", "The request is invalid.")),
        }
    }
    fn unlock(&mut self, args: Option<&serde_json::value::RawValue>) -> Reply {
        let request: UnlockRequest = parse_args(args)?;
        let profile: peppy_crypto::KeyProfile = request.binding.profile.clone().into();
        let header: peppy_crypto::VaultCheckHeader = request.vault_check_header.into();
        if request.binding.vault_id != profile.vault_id
            || request.binding.key_epoch != profile.key_epoch
            || request.binding.profile_fingerprint
                != profile.fingerprint().map_err(crypto_failure)?
            || header.profile != profile
        {
            return Err(failure(
                "unlock-failed",
                "The vault context is inconsistent.",
            ));
        }
        let root =
            derive_root_key(request.passphrase.as_str(), &profile).map_err(crypto_failure)?;
        verify_vault_check_header(&root, &profile, &header).map_err(|_| {
            failure(
                "unlock-failed",
                "The vault phrase did not unlock this vault.",
            )
        })?;
        if self.sessions.len() >= MAX_SESSIONS {
            return Err(failure(
                "locked",
                "Close an existing vault session before unlocking another.",
            ));
        }
        let fingerprint_bytes = profile_fingerprint_bytes(&profile).map_err(crypto_failure)?;
        let key = Box::new(
            derive_purpose_key(&root, &profile, KeyPurpose::TesterRegistry)
                .map_err(crypto_failure)?,
        );
        let beta_purpose_key =
            derive_purpose_key(&root, &profile, KeyPurpose::BetaSeats).map_err(crypto_failure)?;
        let beta_keypair =
            BetaSeatKeypair::from_purpose_key(&beta_purpose_key).map_err(crypto_failure)?;
        let handle = Uuid::new_v4();
        self.sessions.insert(
            handle,
            Session {
                binding: request.binding,
                fingerprint_bytes,
                key,
                beta_keypair,
            },
        );
        Ok(value_reply(json!({"handle":handle})))
    }
    fn encrypt(&self, args: Option<&serde_json::value::RawValue>) -> Reply {
        let request: EncryptRequest = parse_args(args)?;
        let session = self
            .sessions
            .get(&request.handle)
            .ok_or_else(|| failure("locked", "Unlock the vault before encrypting testers."))?;
        if request.plaintext.as_str().len() > MAX_PLAINTEXT_BYTES {
            return Err(failure("invalid-request", "The tester entry is too large."));
        }
        let envelope = encrypt(
            &session.key,
            &aad(
                &session.binding,
                &session.fingerprint_bytes,
                request.registry_id,
                request.entry_id,
                request.key_id,
            ),
            request.plaintext.as_str().as_bytes(),
        )
        .map_err(crypto_failure)?;
        Ok(value_reply(
            serde_json::to_value(ciphertext(request.key_id, envelope))
                .expect("ciphertext serializes"),
        ))
    }
    fn decrypt(&self, args: Option<&serde_json::value::RawValue>) -> Reply {
        let request: DecryptRequest = parse_args(args)?;
        if request.ciphertext.key_id != request.key_id {
            return Err(failure(
                "authentication-failed",
                "The encrypted tester entry does not match this registry.",
            ));
        }
        let session = self
            .sessions
            .get(&request.handle)
            .ok_or_else(|| failure("locked", "Unlock the vault before decrypting testers."))?;
        let plaintext = Zeroizing::new(
            decrypt(
                &session.key,
                &aad(
                    &session.binding,
                    &session.fingerprint_bytes,
                    request.registry_id,
                    request.entry_id,
                    request.key_id,
                ),
                &envelope(&request.ciphertext)?,
            )
            .map_err(crypto_failure)?,
        );
        let text = std::str::from_utf8(&plaintext).map_err(|_| {
            failure(
                "authentication-failed",
                "The encrypted tester entry is invalid.",
            )
        })?;
        Ok(plaintext_reply(text))
    }
    fn close(&mut self, args: Option<&serde_json::value::RawValue>) -> Reply {
        let request: CloseRequest = parse_args(args)?;
        if let Some(mut session) = self.sessions.remove(&request.handle) {
            session.key.zeroize();
        }
        Ok(value_reply(json!({})))
    }
    fn beta_public_key(&self, args: Option<&serde_json::value::RawValue>) -> Reply {
        let request: BetaPublicKeyRequest = parse_args(args)?;
        let session = self
            .sessions
            .get(&request.handle)
            .ok_or_else(|| failure("locked", "Unlock the vault before using beta seats."))?;
        Ok(value_reply(
            json!({"publicKey":URL_SAFE_NO_PAD.encode(session.beta_keypair.public_key())}),
        ))
    }
    fn beta_open(&self, args: Option<&serde_json::value::RawValue>) -> Reply {
        let request: BetaOpenRequest = parse_args(args)?;
        let sealed = decode_sealed_email(request.sealed_email.as_str())?;
        let session = self
            .sessions
            .get(&request.handle)
            .ok_or_else(|| failure("locked", "Unlock the vault before using beta seats."))?;
        let plaintext = open_email(
            &session.beta_keypair,
            &BetaSeatContext {
                program_id: request.program_id,
                seat_id: request.seat_id,
            },
            &sealed,
        )
        .map_err(beta_failure)?;
        Ok(plaintext_reply(plaintext.as_str()))
    }
    fn beta_reseal(&self, args: Option<&serde_json::value::RawValue>) -> Reply {
        let request: BetaResealRequest = parse_args(args)?;
        let sealed = decode_sealed_email(request.sealed_email.as_str())?;
        let from_session = self
            .sessions
            .get(&request.from_handle)
            .ok_or_else(|| failure("locked", "Unlock the vault before using beta seats."))?;
        let context = BetaSeatContext {
            program_id: request.program_id,
            seat_id: request.seat_id,
        };
        let plaintext =
            open_email(&from_session.beta_keypair, &context, &sealed).map_err(beta_failure)?;
        let to_session = self
            .sessions
            .get(&request.to_handle)
            .ok_or_else(|| failure("locked", "Unlock the vault before using beta seats."))?;
        let sealed = seal_email(
            &to_session.beta_keypair.public_key(),
            &context,
            plaintext.as_str(),
        )
        .map_err(beta_failure)?;
        Ok(value_reply(
            json!({"sealedEmail":URL_SAFE_NO_PAD.encode(sealed)}),
        ))
    }
}

fn beta_failure(error: CryptoError) -> String {
    match error {
        CryptoError::AuthenticationFailed => failure(
            "authentication-failed",
            "The encrypted beta-seat email does not match this vault context.",
        ),
        _ => failure("invalid-request", "The beta-seat request is invalid."),
    }
}

fn decode_sealed_email(value: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| failure("invalid-request", "The beta-seat email is invalid."))
}
fn aad(
    binding: &VaultBindingV2,
    fingerprint: &[u8; 32],
    registry_id: Uuid,
    entry_id: Uuid,
    key_id: Uuid,
) -> Vec<u8> {
    let mut result = Vec::with_capacity(AAD_PREFIX.len() + 16 * 4 + 32 + 4);
    result.extend_from_slice(AAD_PREFIX);
    result.extend_from_slice(binding.account_id.as_bytes());
    result.extend_from_slice(registry_id.as_bytes());
    result.extend_from_slice(entry_id.as_bytes());
    result.extend_from_slice(key_id.as_bytes());
    result.extend_from_slice(fingerprint);
    result.extend_from_slice(&binding.key_epoch.to_be_bytes());
    result
}
fn ciphertext(key_id: Uuid, value: EncryptedEnvelope) -> CiphertextV2 {
    CiphertextV2 {
        version: VERSION,
        algorithm: ALGORITHM.into(),
        key_id,
        nonce: URL_SAFE_NO_PAD.encode(value.nonce),
        ciphertext: URL_SAFE_NO_PAD.encode(value.ciphertext),
    }
}
fn envelope(value: &CiphertextV2) -> Result<EncryptedEnvelope, String> {
    if value.version != VERSION || value.algorithm != ALGORITHM {
        return Err(failure(
            "invalid-request",
            "The encrypted tester entry is invalid.",
        ));
    }
    let nonce = URL_SAFE_NO_PAD
        .decode(&value.nonce)
        .map_err(|_| failure("invalid-request", "The encrypted tester entry is invalid."))?;
    let ciphertext = URL_SAFE_NO_PAD
        .decode(&value.ciphertext)
        .map_err(|_| failure("invalid-request", "The encrypted tester entry is invalid."))?;
    let nonce: [u8; 24] = nonce
        .try_into()
        .map_err(|_| failure("invalid-request", "The encrypted tester entry is invalid."))?;
    (ciphertext.len() >= 16 && ciphertext.len() <= MAX_PLAINTEXT_BYTES + 16)
        .then_some(EncryptedEnvelope { nonce, ciphertext })
        .ok_or_else(|| failure("invalid-request", "The encrypted tester entry is invalid."))
}

static WORKER: OnceLock<Mutex<TesterCryptoWorker>> = OnceLock::new();
#[unsafe(no_mangle)]
pub extern "C" fn peppy_tester_crypto_alloc(length: usize) -> *mut u8 {
    if length > MAX_REQUEST_BYTES {
        return std::ptr::null_mut();
    }
    let mut bytes = vec![0; length];
    let pointer = bytes.as_mut_ptr();
    std::mem::forget(bytes);
    pointer
}
#[unsafe(no_mangle)]
/// Dispatches a UTF-8 request and returns an owned NUL-terminated response.
///
/// # Safety
/// `request` must point to a live, readable allocation of exactly `length` bytes
/// for this call, with no mutable alias while it is read. It may originate from
/// `peppy_tester_crypto_alloc`; callers retain ownership and must release such a
/// request with `peppy_tester_crypto_free_request` exactly once. The returned
/// pointer is owned by this function and must be released exactly once with
/// `peppy_tester_crypto_free_response`.
pub unsafe extern "C" fn peppy_tester_crypto_dispatch(
    request: *const u8,
    length: usize,
) -> *mut u8 {
    let mut output = std::panic::catch_unwind(|| {
        if request.is_null() || length > MAX_REQUEST_BYTES {
            return Zeroizing::new(failure("invalid-request", "The request is invalid."));
        }
        let bytes = unsafe { std::slice::from_raw_parts(request, length) };
        let request = std::str::from_utf8(bytes).unwrap_or("");
        WORKER
            .get_or_init(|| Mutex::new(TesterCryptoWorker::default()))
            .lock()
            .map_or_else(
                |_| Zeroizing::new(failure("locked", "The worker is unavailable.")),
                |mut worker| worker.dispatch_zeroizing(request),
            )
    })
    .unwrap_or_else(|_| Zeroizing::new(failure("locked", "The worker is unavailable.")));
    // Move the response bytes out so the CString owns (and later zeroizes) them.
    std::ffi::CString::new(std::mem::take(&mut *output))
        .map_or(std::ptr::null_mut(), std::ffi::CString::into_raw)
        .cast()
}
#[unsafe(no_mangle)]
/// Zeroizes and releases a request allocation created by `peppy_tester_crypto_alloc`.
///
/// # Safety
/// `request` must be the live, uniquely owned allocation returned by
/// `peppy_tester_crypto_alloc` for exactly `length` bytes. It must not be used
/// during or after this call and must not have been freed previously.
pub unsafe extern "C" fn peppy_tester_crypto_free_request(request: *mut u8, length: usize) {
    if !request.is_null() && length <= MAX_REQUEST_BYTES {
        let mut bytes = unsafe { Vec::from_raw_parts(request, length, length) };
        bytes.zeroize();
    }
}
#[unsafe(no_mangle)]
/// Zeroizes and releases a response returned by `peppy_tester_crypto_dispatch`.
///
/// # Safety
/// `response` must be a live pointer returned by `peppy_tester_crypto_dispatch`,
/// still uniquely owned by the caller. It must not be used during or after this
/// call and must not have been freed previously.
pub unsafe extern "C" fn peppy_tester_crypto_free_response(response: *mut u8) {
    if !response.is_null() {
        let mut bytes =
            unsafe { std::ffi::CString::from_raw(response.cast()) }.into_bytes_with_nul();
        bytes.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_crypto::{KeyProfile, create_vault_check_header};
    fn fixture() -> (
        VaultBindingV2,
        peppy_hosted_api::tester_admin_v2::VaultCheckHeaderV2,
    ) {
        let profile = KeyProfile::new(Uuid::new_v4(), 7).unwrap();
        let root = derive_root_key("café", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let binding = VaultBindingV2 {
            account_id: Uuid::new_v4(),
            vault_id: profile.vault_id,
            profile_fingerprint: profile.fingerprint().unwrap(),
            key_epoch: profile.key_epoch,
            profile: profile.into(),
        };
        (binding, header.into())
    }
    fn unlock(
        worker: &mut TesterCryptoWorker,
        binding: &VaultBindingV2,
        header: &peppy_hosted_api::tester_admin_v2::VaultCheckHeaderV2,
    ) -> Uuid {
        let response: Value = serde_json::from_str(&worker.dispatch(&json!({"command":"unlock","args":{"passphrase":"café","binding":binding,"vaultCheckHeader":header}}).to_string())).unwrap();
        serde_json::from_value(response["value"]["handle"].clone()).unwrap()
    }
    #[test]
    fn unicode_roundtrip_and_wrong_phrase() {
        let (binding, header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let bad: Value = serde_json::from_str(&worker.dispatch(&json!({"command":"unlock","args":{"passphrase":"wrong","binding":binding,"vaultCheckHeader":header}}).to_string())).unwrap();
        assert_eq!(bad["error"]["code"], "unlock-failed");
        let handle = unlock(&mut worker, &binding, &header);
        let registry = Uuid::new_v4();
        let entry = Uuid::new_v4();
        let key_id = Uuid::new_v4();
        let encrypted: Value = serde_json::from_str(&worker.dispatch(&json!({"command":"encrypt","args":{"handle":handle,"registryId":registry,"entryId":entry,"keyId":key_id,"plaintext":"a@éxample.test"}}).to_string())).unwrap();
        let decrypted: Value = serde_json::from_str(&worker.dispatch(&json!({"command":"decrypt","args":{"handle":handle,"registryId":registry,"entryId":entry,"keyId":key_id,"ciphertext":encrypted["value"]}}).to_string())).unwrap();
        assert_eq!(decrypted["value"]["plaintext"], "a@éxample.test");
    }
    #[test]
    fn ciphertext_cannot_replay_across_entries_or_accounts() {
        let (binding, header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let handle = unlock(&mut worker, &binding, &header);
        let registry = Uuid::new_v4();
        let entry = Uuid::new_v4();
        let key_id = Uuid::new_v4();
        let encrypted: Value = serde_json::from_str(&worker.dispatch(&json!({"command":"encrypt","args":{"handle":handle,"registryId":registry,"entryId":entry,"keyId":key_id,"plaintext":"tester@example.test"}}).to_string())).unwrap();
        for changed_entry in [Uuid::new_v4(), entry] {
            let mut other = binding.clone();
            if changed_entry == entry {
                other.account_id = Uuid::new_v4();
            }
            let other_profile: KeyProfile = other.profile.clone().into();
            let root = derive_root_key("café", &other_profile).unwrap();
            let other_header = create_vault_check_header(&root, other_profile)
                .unwrap()
                .into();
            let other_handle = unlock(&mut worker, &other, &other_header);
            let result: Value = serde_json::from_str(&worker.dispatch(&json!({"command":"decrypt","args":{"handle":other_handle,"registryId":registry,"entryId":changed_entry,"keyId":key_id,"ciphertext":encrypted["value"]}}).to_string())).unwrap();
            assert_eq!(result["error"]["code"], "authentication-failed");
        }
    }

    #[test]
    fn aad_matches_the_canonical_context_vector() {
        let profile = KeyProfile {
            crypto_suite: 1,
            salt: [7; 16],
            vault_id: Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap(),
            key_epoch: 9,
        };
        let fingerprint = profile_fingerprint_bytes(&profile).unwrap();
        let binding = VaultBindingV2 {
            account_id: Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap(),
            vault_id: profile.vault_id,
            profile_fingerprint: profile.fingerprint().unwrap(),
            key_epoch: profile.key_epoch,
            profile: profile.into(),
        };
        let actual = aad(
            &binding,
            &fingerprint,
            Uuid::parse_str("33333333-3333-3333-3333-333333333333").unwrap(),
            Uuid::parse_str("44444444-4444-4444-4444-444444444444").unwrap(),
            Uuid::parse_str("55555555-5555-5555-5555-555555555555").unwrap(),
        );
        assert_eq!(
            hex::encode(actual),
            "70657070792d7465737465722d7661756c742d763200222222222222222222222222222222223333333333333333333333333333333344444444444444444444444444444444555555555555555555555555555555551c0196d5cf53ba1d8abb470de26c1a91a280cbff8250d826ad5b6bd98511263c00000009"
        );
    }

    #[test]
    fn close_is_idempotent_and_oversized_requests_fail_closed() {
        let (binding, header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let handle = unlock(&mut worker, &binding, &header);
        for _ in 0..2 {
            let response: Value = serde_json::from_str(
                &worker.dispatch(&json!({"command":"close","args":{"handle":handle}}).to_string()),
            )
            .unwrap();
            assert!(response["ok"].as_bool().unwrap());
        }
        let mut request = json!({"command":"close","args":{"handle":handle}}).to_string();
        request.push_str(&" ".repeat(MAX_REQUEST_BYTES - request.len()));
        let response: Value = serde_json::from_str(&worker.dispatch(&request)).unwrap();
        assert!(response["ok"].as_bool().unwrap());
        request.push(' ');
        let response: Value = serde_json::from_str(&worker.dispatch(&request)).unwrap();
        assert_eq!(response["error"]["code"], "invalid-request");
    }

    #[test]
    fn beta_public_key_and_open_bind_the_seat_context() {
        let (binding, header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let handle = unlock(&mut worker, &binding, &header);
        let public: Value = serde_json::from_str(
            &worker
                .dispatch(&json!({"command":"betaPublicKey","args":{"handle":handle}}).to_string()),
        )
        .unwrap();
        let public_key: [u8; 32] = URL_SAFE_NO_PAD
            .decode(public["value"]["publicKey"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let program_id = Uuid::new_v4();
        let seat_id = Uuid::new_v4();
        let sealed = seal_email(
            &public_key,
            &BetaSeatContext {
                program_id,
                seat_id,
            },
            "person@example.test",
        )
        .unwrap();
        let response: Value = serde_json::from_str(
            &worker
                .dispatch(&json!({"command":"betaOpen","args":{"handle":handle,"programId":program_id,"seatId":seat_id,"sealedEmail":URL_SAFE_NO_PAD.encode(&sealed)}}).to_string()),
        )
        .unwrap();
        assert_eq!(response["value"]["plaintext"], "person@example.test");

        let wrong_context: Value = serde_json::from_str(
            &worker
                .dispatch(&json!({"command":"betaOpen","args":{"handle":handle,"programId":Uuid::new_v4(),"seatId":seat_id,"sealedEmail":URL_SAFE_NO_PAD.encode(&sealed)}}).to_string()),
        )
        .unwrap();
        assert_eq!(wrong_context["error"]["code"], "authentication-failed");
    }

    #[test]
    fn beta_commands_reject_closed_handles() {
        let (binding, header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let handle = unlock(&mut worker, &binding, &header);
        worker.dispatch(&json!({"command":"close","args":{"handle":handle}}).to_string());
        let response: Value = serde_json::from_str(
            &worker
                .dispatch(&json!({"command":"betaPublicKey","args":{"handle":handle}}).to_string()),
        )
        .unwrap();
        assert_eq!(response["error"]["code"], "locked");
    }

    fn dispatch_value(worker: &mut TesterCryptoWorker, request: Value) -> Value {
        serde_json::from_str(&worker.dispatch(&request.to_string())).unwrap()
    }

    fn beta_public_key_bytes(worker: &mut TesterCryptoWorker, handle: Uuid) -> [u8; 32] {
        let public = dispatch_value(
            worker,
            json!({"command":"betaPublicKey","args":{"handle":handle}}),
        );
        URL_SAFE_NO_PAD
            .decode(public["value"]["publicKey"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap()
    }

    fn seal_for_handle(
        worker: &mut TesterCryptoWorker,
        handle: Uuid,
        context: &BetaSeatContext,
        email: &str,
    ) -> String {
        let public_key = beta_public_key_bytes(worker, handle);
        URL_SAFE_NO_PAD.encode(seal_email(&public_key, context, email).unwrap())
    }

    #[test]
    fn beta_reseal_opens_only_with_the_destination_handle() {
        let (from_binding, from_header) = fixture();
        let (to_binding, to_header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let from_handle = unlock(&mut worker, &from_binding, &from_header);
        let to_handle = unlock(&mut worker, &to_binding, &to_header);
        let context = BetaSeatContext {
            program_id: Uuid::new_v4(),
            seat_id: Uuid::new_v4(),
        };
        let sealed = seal_for_handle(&mut worker, from_handle, &context, "person@example.test");
        let resealed = dispatch_value(
            &mut worker,
            json!({"command":"betaReseal","args":{"fromHandle":from_handle,"toHandle":to_handle,"programId":context.program_id,"seatId":context.seat_id,"sealedEmail":sealed}}),
        );
        let resealed_email = resealed["value"]["sealedEmail"].as_str().unwrap();

        let opened_by_destination = dispatch_value(
            &mut worker,
            json!({"command":"betaOpen","args":{"handle":to_handle,"programId":context.program_id,"seatId":context.seat_id,"sealedEmail":resealed_email}}),
        );
        assert_eq!(
            opened_by_destination["value"]["plaintext"],
            "person@example.test"
        );

        let opened_by_source = dispatch_value(
            &mut worker,
            json!({"command":"betaOpen","args":{"handle":from_handle,"programId":context.program_id,"seatId":context.seat_id,"sealedEmail":resealed_email}}),
        );
        assert_eq!(opened_by_source["error"]["code"], "authentication-failed");
    }

    #[test]
    fn beta_reseal_and_open_reject_a_wrong_seat_or_program() {
        let (from_binding, from_header) = fixture();
        let (to_binding, to_header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let from_handle = unlock(&mut worker, &from_binding, &from_header);
        let to_handle = unlock(&mut worker, &to_binding, &to_header);
        let context = BetaSeatContext {
            program_id: Uuid::new_v4(),
            seat_id: Uuid::new_v4(),
        };
        let sealed = seal_for_handle(&mut worker, from_handle, &context, "person@example.test");
        let wrong_ids = [
            (Uuid::new_v4(), context.seat_id),
            (context.program_id, Uuid::new_v4()),
        ];
        for (program_id, seat_id) in wrong_ids {
            let reseal = dispatch_value(
                &mut worker,
                json!({"command":"betaReseal","args":{"fromHandle":from_handle,"toHandle":to_handle,"programId":program_id,"seatId":seat_id,"sealedEmail":sealed}}),
            );
            assert_eq!(reseal["error"]["code"], "authentication-failed");

            let open = dispatch_value(
                &mut worker,
                json!({"command":"betaOpen","args":{"handle":from_handle,"programId":program_id,"seatId":seat_id,"sealedEmail":sealed}}),
            );
            assert_eq!(open["error"]["code"], "authentication-failed");
        }
    }

    #[test]
    fn beta_sealed_values_fail_closed_on_malformed_or_out_of_bounds_input() {
        let (binding, header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let handle = unlock(&mut worker, &binding, &header);
        let context = BetaSeatContext {
            program_id: Uuid::new_v4(),
            seat_id: Uuid::new_v4(),
        };
        let cases = [
            ("!!!not-base64!!!".to_owned(), "invalid-request"),
            (URL_SAFE_NO_PAD.encode([0_u8; 10]), "authentication-failed"),
            (
                URL_SAFE_NO_PAD.encode([0_u8; 1024]),
                "authentication-failed",
            ),
        ];
        for (sealed, code) in cases {
            let open = dispatch_value(
                &mut worker,
                json!({"command":"betaOpen","args":{"handle":handle,"programId":context.program_id,"seatId":context.seat_id,"sealedEmail":sealed}}),
            );
            assert_eq!(open["error"]["code"], code);

            let reseal = dispatch_value(
                &mut worker,
                json!({"command":"betaReseal","args":{"fromHandle":handle,"toHandle":handle,"programId":context.program_id,"seatId":context.seat_id,"sealedEmail":sealed}}),
            );
            assert_eq!(reseal["error"]["code"], code);
        }
    }

    #[test]
    fn beta_reseal_reports_locked_for_a_closed_source_or_destination() {
        let (from_binding, from_header) = fixture();
        let (to_binding, to_header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let from_handle = unlock(&mut worker, &from_binding, &from_header);
        let to_handle = unlock(&mut worker, &to_binding, &to_header);
        let context = BetaSeatContext {
            program_id: Uuid::new_v4(),
            seat_id: Uuid::new_v4(),
        };
        let sealed = seal_for_handle(&mut worker, from_handle, &context, "person@example.test");

        dispatch_value(
            &mut worker,
            json!({"command":"close","args":{"handle":from_handle}}),
        );
        let closed_source = dispatch_value(
            &mut worker,
            json!({"command":"betaReseal","args":{"fromHandle":from_handle,"toHandle":to_handle,"programId":context.program_id,"seatId":context.seat_id,"sealedEmail":sealed}}),
        );
        assert_eq!(closed_source["error"]["code"], "locked");

        let from_handle = unlock(&mut worker, &from_binding, &from_header);
        let sealed = seal_for_handle(&mut worker, from_handle, &context, "person@example.test");
        dispatch_value(
            &mut worker,
            json!({"command":"close","args":{"handle":to_handle}}),
        );
        let closed_destination = dispatch_value(
            &mut worker,
            json!({"command":"betaReseal","args":{"fromHandle":from_handle,"toHandle":to_handle,"programId":context.program_id,"seatId":context.seat_id,"sealedEmail":sealed}}),
        );
        assert_eq!(closed_destination["error"]["code"], "locked");
    }

    #[test]
    fn beta_reseal_response_contains_only_the_sealed_email() {
        let (from_binding, from_header) = fixture();
        let (to_binding, to_header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let from_handle = unlock(&mut worker, &from_binding, &from_header);
        let to_handle = unlock(&mut worker, &to_binding, &to_header);
        let context = BetaSeatContext {
            program_id: Uuid::new_v4(),
            seat_id: Uuid::new_v4(),
        };
        let sealed = seal_for_handle(&mut worker, from_handle, &context, "person@example.test");
        let resealed = dispatch_value(
            &mut worker,
            json!({"command":"betaReseal","args":{"fromHandle":from_handle,"toHandle":to_handle,"programId":context.program_id,"seatId":context.seat_id,"sealedEmail":sealed}}),
        );
        let fields: Vec<&String> = resealed["value"].as_object().unwrap().keys().collect();
        assert_eq!(fields, vec!["sealedEmail"]);
    }

    fn encrypt_entry(
        worker: &mut TesterCryptoWorker,
        handle: Uuid,
        ids: (Uuid, Uuid, Uuid),
        plaintext: &str,
    ) -> Value {
        let (registry_id, entry_id, key_id) = ids;
        dispatch_value(
            worker,
            json!({"command":"encrypt","args":{"handle":handle,"registryId":registry_id,"entryId":entry_id,"keyId":key_id,"plaintext":plaintext}}),
        )
    }

    #[test]
    fn close_response_uses_the_exact_wire_shape() {
        let (binding, header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let handle = unlock(&mut worker, &binding, &header);
        let closed =
            worker.dispatch(&json!({"command":"close","args":{"handle":handle}}).to_string());
        assert_eq!(closed.as_str(), r#"{"ok":true,"value":{}}"#);
    }

    #[test]
    fn ninth_unlock_is_rejected_until_a_session_closes() {
        let (binding, header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let handles: Vec<Uuid> = (0..MAX_SESSIONS)
            .map(|_| unlock(&mut worker, &binding, &header))
            .collect();
        let rejected = dispatch_value(
            &mut worker,
            json!({"command":"unlock","args":{"passphrase":"café","binding":binding,"vaultCheckHeader":header}}),
        );
        assert_eq!(rejected["error"]["code"], "locked");

        dispatch_value(
            &mut worker,
            json!({"command":"close","args":{"handle":handles[0]}}),
        );
        unlock(&mut worker, &binding, &header);
    }

    #[test]
    fn encrypt_enforces_the_plaintext_bound() {
        let (binding, header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let handle = unlock(&mut worker, &binding, &header);
        let ids = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());

        let at_limit = encrypt_entry(&mut worker, handle, ids, &"x".repeat(MAX_PLAINTEXT_BYTES));
        assert!(at_limit["ok"].as_bool().unwrap());

        let over_limit = encrypt_entry(
            &mut worker,
            handle,
            ids,
            &"x".repeat(MAX_PLAINTEXT_BYTES + 1),
        );
        assert_eq!(over_limit["error"]["code"], "invalid-request");
        assert_eq!(
            over_limit["error"]["message"],
            "The tester entry is too large."
        );
    }

    #[test]
    fn decrypt_rejects_out_of_bounds_ciphertext_lengths() {
        let (binding, header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let handle = unlock(&mut worker, &binding, &header);
        let ids = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let encrypted =
            encrypt_entry(&mut worker, handle, ids, "tester@example.test")["value"].clone();
        let decrypt_with_length = |worker: &mut TesterCryptoWorker, length: usize| {
            let mut ciphertext = encrypted.clone();
            ciphertext["ciphertext"] = json!(URL_SAFE_NO_PAD.encode(vec![0_u8; length]));
            dispatch_value(
                worker,
                json!({"command":"decrypt","args":{"handle":handle,"registryId":ids.0,"entryId":ids.1,"keyId":ids.2,"ciphertext":ciphertext}}),
            )
        };

        for length in [0, 15, MAX_PLAINTEXT_BYTES + 17] {
            let response = decrypt_with_length(&mut worker, length);
            assert_eq!(response["error"]["code"], "invalid-request");
            assert_eq!(
                response["error"]["message"],
                "The encrypted tester entry is invalid."
            );
        }
        for length in [16, MAX_PLAINTEXT_BYTES + 16] {
            let response = decrypt_with_length(&mut worker, length);
            assert_ne!(response["error"]["code"], "invalid-request");
        }
    }

    #[test]
    fn decrypt_rejects_a_key_id_that_differs_from_the_ciphertext() {
        let (binding, header) = fixture();
        let mut worker = TesterCryptoWorker::default();
        let handle = unlock(&mut worker, &binding, &header);
        let ids = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let encrypted = encrypt_entry(&mut worker, handle, ids, "tester@example.test");

        let response = dispatch_value(
            &mut worker,
            json!({"command":"decrypt","args":{"handle":handle,"registryId":ids.0,"entryId":ids.1,"keyId":Uuid::new_v4(),"ciphertext":encrypted["value"]}}),
        );
        assert_eq!(response["error"]["code"], "authentication-failed");
        assert_eq!(
            response["error"]["message"],
            "The encrypted tester entry does not match this registry."
        );
    }

    #[test]
    fn unlock_rejects_inconsistent_vault_bindings() {
        let (binding, header) = fixture();
        let (other_binding, other_header) = fixture();
        let mut mismatched_vault = binding.clone();
        mismatched_vault.vault_id = Uuid::new_v4();
        let mut mismatched_epoch = binding.clone();
        mismatched_epoch.key_epoch = mismatched_epoch.key_epoch.wrapping_add(1);
        let mut mismatched_fingerprint = binding.clone();
        mismatched_fingerprint.profile_fingerprint = other_binding.profile_fingerprint.clone();
        let mut mismatched_profile = binding.clone();
        mismatched_profile.profile = other_binding.profile.clone();
        let cases = [
            (mismatched_vault, header.clone()),
            (mismatched_epoch, header.clone()),
            (mismatched_fingerprint, header.clone()),
            (mismatched_profile, header.clone()),
            (binding.clone(), other_header),
        ];

        let mut worker = TesterCryptoWorker::default();
        for (candidate, candidate_header) in cases {
            let response = dispatch_value(
                &mut worker,
                json!({"command":"unlock","args":{"passphrase":"café","binding":candidate,"vaultCheckHeader":candidate_header}}),
            );
            assert_eq!(response["error"]["code"], "unlock-failed");
            assert_eq!(
                response["error"]["message"],
                "The vault context is inconsistent."
            );
        }
    }

    /// Copies `request` into an FFI allocation, dispatches it, and returns the response text.
    fn ffi_dispatch_text(request: &[u8]) -> String {
        let request_pointer = peppy_tester_crypto_alloc(request.len());
        assert!(!request_pointer.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(request.as_ptr(), request_pointer, request.len());
            let response = peppy_tester_crypto_dispatch(request_pointer, request.len());
            peppy_tester_crypto_free_request(request_pointer, request.len());
            take_ffi_response(response)
        }
    }
    /// Reads and frees a response returned by `peppy_tester_crypto_dispatch`.
    fn take_ffi_response(response: *mut u8) -> String {
        assert!(!response.is_null());
        let text = unsafe { std::ffi::CStr::from_ptr(response.cast()) }
            .to_str()
            .unwrap()
            .to_owned();
        unsafe { peppy_tester_crypto_free_response(response) };
        text
    }
    fn ffi_dispatch_value(request: Value) -> Value {
        serde_json::from_str(&ffi_dispatch_text(request.to_string().as_bytes())).unwrap()
    }

    #[test]
    fn ffi_alloc_enforces_the_request_bound() {
        assert!(peppy_tester_crypto_alloc(MAX_REQUEST_BYTES + 1).is_null());
        let at_bound = peppy_tester_crypto_alloc(MAX_REQUEST_BYTES);
        assert!(!at_bound.is_null());
        unsafe { peppy_tester_crypto_free_request(at_bound, MAX_REQUEST_BYTES) };
    }

    #[test]
    fn ffi_zero_length_alloc_and_free_are_valid() {
        let pointer = peppy_tester_crypto_alloc(0);
        assert!(!pointer.is_null());
        unsafe { peppy_tester_crypto_free_request(pointer, 0) };
    }

    #[test]
    fn ffi_null_pointers_are_no_ops_or_fail_closed() {
        let response = unsafe { peppy_tester_crypto_dispatch(std::ptr::null(), 0) };
        let value: Value = serde_json::from_str(&take_ffi_response(response)).unwrap();
        assert_eq!(value["error"]["code"], "invalid-request");

        unsafe {
            peppy_tester_crypto_free_request(std::ptr::null_mut(), 0);
            peppy_tester_crypto_free_request(std::ptr::null_mut(), 16);
            peppy_tester_crypto_free_response(std::ptr::null_mut());
        }
    }

    #[test]
    fn ffi_invalid_utf8_fails_closed() {
        let value: Value = serde_json::from_str(&ffi_dispatch_text(&[0xff, 0xfe, 0xfd])).unwrap();
        assert_eq!(value["error"]["code"], "invalid-request");
    }

    #[test]
    fn ffi_dispatch_rejects_requests_over_the_bound_without_reading_them() {
        let oversized = vec![b' '; MAX_REQUEST_BYTES + 1];
        let response = unsafe { peppy_tester_crypto_dispatch(oversized.as_ptr(), oversized.len()) };
        let value: Value = serde_json::from_str(&take_ffi_response(response)).unwrap();
        assert_eq!(value["error"]["code"], "invalid-request");
    }

    #[test]
    fn ffi_dispatch_round_trips_a_session_lifecycle() {
        let (binding, header) = fixture();
        let unlocked = ffi_dispatch_value(
            json!({"command":"unlock","args":{"passphrase":"café","binding":binding,"vaultCheckHeader":header}}),
        );
        let handle = unlocked["value"]["handle"].clone();
        let closed = ffi_dispatch_value(json!({"command":"close","args":{"handle":handle}}));
        assert!(closed["ok"].as_bool().unwrap());
        let unknown = ffi_dispatch_value(json!({"command":"unknown"}));
        assert_eq!(unknown["error"]["code"], "invalid-request");
    }

    #[test]
    fn rust_dispatch_preserves_owned_string_return_signature() {
        let mut worker = TesterCryptoWorker::default();
        let response: String = worker.dispatch(r#"{"command":"unknown"}"#);
        let value: Value = serde_json::from_str(&response).unwrap();
        assert_eq!(value["error"]["code"], "invalid-request");
    }
}
