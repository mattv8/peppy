use crate::BrowserEngine;
use base64::{Engine, engine::general_purpose::STANDARD};
use peppy_plugin_runtime::BrowserStep;

// Public signed fixture with a runtime-compatible guest; the test key was discarded.
const KEY: &str = "-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEff/645QBrry6uu8mLhwlJULcBg+7\nlQqCAhyTqrfwcdyIg/CsjwHEoXpCG1G9cyXsQRxYzCjBymWSOpjn5FNs5Q==\n-----END PUBLIC KEY-----\n";
const SIGNATURE: &str = "MEYCIQDaBLilZV/KK617XdLTtzZ5bDF5h0Yw6TxGCAC7GyYilQIhAJr7sUDD5UMn9npKRZyJTIe3ZP+pOg0Y9VZiye5Tw2vx";
const ZIP: &str = "UEsDBBQAAAAIADhQhl3JiEq4gAAAALIAAAARAAAAcGVwcHktcGx1Z2luLmpzb241jjEKwzAMRe+i2Zhk9Q26dOxSMjipKCqRZWw3DRjfPVbbTOK/hz6/Aj3AwSJscfccV7RBCmYwEDxjV9d/3DBlktDJaAc7dOIj3U44GmBPavXYl35ETExZfQZ3nwxIoiedYZFQEs1vbXcVNsKPmvobRGGWvXcUKquuuHxzm1o7AFBLAwQUAAAACAA4UIZdtYnJR00AAABaAAAABwAAAG1haW4uanMrSC0oqNQrSk3PLC5JLdKoLstMLS+2qs7MS8qvsKouSs1LAYoml1RoAtklpUV5CgVgDaWZeiVFqakaCF5qRYmGUn62kqamdS0QaFoDAFBLAQIUAxQAAAAIADhQhl3JiEq4gAAAALIAAAARAAAAAAAAAAAAAACAAQAAAABwZXBweS1wbHVnaW4uanNvblBLAQIUAxQAAAAIADhQhl21iclHTQAAAFoAAAAHAAAAAAAAAAAAAACAAa8AAABtYWluLmpzUEsFBgAAAAACAAIAdAAAACEBAAAAAA==";

fn archive() -> Vec<u8> {
    STANDARD.decode(ZIP).unwrap()
}

#[test]
fn exact_candidate_initializes_once_and_retired_instances_cannot_return() {
    let mut engine = BrowserEngine::default();
    let candidate = engine.stage(&archive(), KEY, SIGNATURE).unwrap();
    assert_eq!(candidate.manifest.id, "com.example.notes");
    assert!(engine.activate("wrong", &candidate.digest, 7, 1).is_err());
    assert!(engine.activate(&candidate.signer, "wrong", 7, 1).is_err());
    assert!(matches!(
        engine
            .activate(&candidate.signer, &candidate.digest, 7, 1)
            .unwrap(),
        BrowserStep::Initialized(_)
    ));
    assert!(engine.active_mut(7, 1).is_some());
    assert!(engine.active_mut(7, 2).is_none());
    assert!(engine.active_mut(8, 1).is_none());
    assert!(
        engine
            .activate(&candidate.signer, &candidate.digest, 8, 1)
            .is_err()
    );
    assert!(engine.stage(&archive(), KEY, SIGNATURE).is_err());
    engine.retire();
    assert!(engine.active_mut(7, 1).is_none());
    let candidate = engine.stage(&archive(), KEY, SIGNATURE).unwrap();
    assert!(
        engine
            .activate(&candidate.signer, &candidate.digest, 7, 2)
            .is_err()
    );
    assert!(matches!(
        engine
            .activate(&candidate.signer, &candidate.digest, 8, 2)
            .unwrap(),
        BrowserStep::Initialized(_)
    ));
}

#[test]
fn failed_staging_clears_previous_candidate() {
    let mut engine = BrowserEngine::default();
    for (bytes, key, signature) in [
        (vec![0; 32 * 1024 * 1024 + 1], KEY, SIGNATURE),
        (archive(), KEY, ""),
        (archive(), "bad key", SIGNATURE),
        (
            {
                let mut bytes = archive();
                bytes[0] ^= 1;
                bytes
            },
            KEY,
            SIGNATURE,
        ),
    ] {
        let candidate = engine.stage(&archive(), KEY, SIGNATURE).unwrap();
        assert!(engine.stage(&bytes, key, signature).is_err());
        assert!(
            engine
                .activate(&candidate.signer, &candidate.digest, 7, 1)
                .is_err()
        );
    }
}

#[test]
fn retirement_discards_staged_candidate() {
    let mut engine = BrowserEngine::default();
    let candidate = engine.stage(&archive(), KEY, SIGNATURE).unwrap();
    engine.retire();
    assert!(
        engine
            .activate(&candidate.signer, &candidate.digest, 7, 1)
            .is_err()
    );
}

#[test]
fn dispatch_enforces_stage_and_identity_contract() {
    use serde_json::{Value, json};
    let mut engine = BrowserEngine::default();
    let call = |engine: &mut BrowserEngine, control: Value, bytes: &[u8]| -> Value {
        serde_json::from_slice(&engine.dispatch(&serde_json::to_vec(&control).unwrap(), bytes))
            .unwrap()
    };
    let staged = call(
        &mut engine,
        json!({"op":"stage","key":KEY,"signature":SIGNATURE}),
        &archive(),
    );
    assert_eq!(staged["value"]["kind"], "staged");
    let identity = json!({"op":"activate","signer":staged["value"]["signer"],"digest":staged["value"]["digest"],"instance":"1","generation":"1"});
    assert_eq!(
        call(
            &mut engine,
            json!({"op":"activate","signer":staged["value"]["signer"],"digest":staged["value"]["digest"],"instance":"01","generation":"1"}),
            &[]
        )["error"]["code"],
        "invalid_request"
    );
    assert_eq!(
        call(&mut engine, identity.clone(), &[])["value"]["kind"],
        "initialized"
    );
    assert_eq!(
        call(
            &mut engine,
            json!({"op":"stage","key":null,"signature":SIGNATURE}),
            &archive()
        )["error"]["code"],
        "invalid_request"
    );
    assert!(engine.active_mut(1, 1).is_some());
    assert_eq!(
        call(
            &mut engine,
            json!({"op":"retire","instance":"2","generation":"1"}),
            &[]
        )["error"]["code"],
        "stale"
    );
    assert_eq!(
        call(
            &mut engine,
            json!({"op":"retire","instance":"1","generation":"1"}),
            &[]
        )["value"]["kind"],
        "retired"
    );
    assert_eq!(
        call(&mut engine, identity, &[])["error"]["code"],
        "candidate_mismatch"
    );
}

#[test]
fn rejected_archive_command_discards_candidate_without_retiring_guest() {
    use serde_json::{Value, json};
    let mut engine = BrowserEngine::default();
    let call = |engine: &mut BrowserEngine, control: Value, bytes: &[u8]| -> Value {
        serde_json::from_slice(&engine.dispatch(&serde_json::to_vec(&control).unwrap(), bytes))
            .unwrap()
    };
    let staged = call(
        &mut engine,
        json!({"op":"stage","key":KEY,"signature":SIGNATURE}),
        &archive(),
    );
    assert_eq!(
        call(&mut engine, json!({"op":"discard_stage","extra":true}), &[])["error"]["code"],
        "invalid_request"
    );
    assert_eq!(
        call(
            &mut engine,
            json!({"op":"activate","signer":staged["value"]["signer"],"digest":staged["value"]["digest"],"instance":"1","generation":"1"}),
            &[]
        )["error"]["code"],
        "candidate_mismatch"
    );
    let staged = call(
        &mut engine,
        json!({"op":"stage","key":KEY,"signature":SIGNATURE}),
        &archive(),
    );
    assert_eq!(
        call(&mut engine, json!({"op":"discard_stage"}), &archive())["error"]["code"],
        "invalid_request"
    );
    assert_eq!(
        call(
            &mut engine,
            json!({"op":"activate","signer":staged["value"]["signer"],"digest":staged["value"]["digest"],"instance":"1","generation":"1"}),
            &[]
        )["error"]["code"],
        "candidate_mismatch"
    );
    let staged = call(
        &mut engine,
        json!({"op":"stage","key":KEY,"signature":SIGNATURE}),
        &archive(),
    );
    assert_eq!(
        call(
            &mut engine,
            json!({"op":"activate","signer":staged["value"]["signer"],"digest":staged["value"]["digest"],"instance":"1","generation":"1"}),
            &[]
        )["value"]["kind"],
        "initialized"
    );
    for (control, bytes) in [
        (json!({"op":"discard_stage","extra":true}), &[][..]),
        (json!({"op":"discard_stage"}), &archive()[..]),
    ] {
        assert_eq!(
            call(&mut engine, control, bytes)["error"]["code"],
            "invalid_request"
        );
        assert!(engine.active_mut(1, 1).is_some());
        assert_eq!(
            call(
                &mut engine,
                json!({"op":"render","instance":"1","generation":"1","context":{"surface":{"kind":"view","id":"inbox"},"locale":"en","theme":"light"}}),
                &[]
            )["value"]["result"]["status"],
            "ok"
        );
    }
}

#[test]
fn dispatch_storage_continuation_fences_replay_expiry_and_retirement() {
    use serde_json::{Value, json};
    use std::{thread, time::Duration};
    const STORAGE_KEY: &str = "-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEwMpHVlc0xuNzEpKsI7HjXniO7wvI\n5gVbUL2i1GuI4qfKbk1dB8FTM4tp0fAxlC8UlK4cJjWO4VxIoh7KTNiiTw==\n-----END PUBLIC KEY-----\n";
    const STORAGE_SIG: &str = "MEQCIEu5g1CET1BJSZpt4JcE9eVm6HZk1CnPUUvzbLMaJlJ4AiBeeCbRRy7dFzsESuDx57VVd1/edSQaLbWMlAemMvOh7g==";
    const STORAGE_ZIP: &str = "UEsDBBQAAAAIAJxQhl1X3elzhgAAALsAAAARAAAAcGVwcHktcGx1Z2luLmpzb241jjEOwjAMRe/iOYraNTdgYWRBHdJiVUZNHDmhVIpyd+ICk/Xfk+1fgR7gYOFg8fAhbWgjF8xgIPqAXV1/cUfJxLGT0Q526MQnuv3haCB4UqvDPnUjoQTK6jO4O+TC4leEyQALrXTSHhaORWh+6RtXYSd8q6nfZhRnPvqxQmXTOpczt6m1D1BLAwQUAAAACACcUIZd0J/ycV4AAAB3AAAABwAAAG1haW4uanNFi0sKgCAURbcSjnTiAmoZraDPRR6EyvOZhrT3JILO6NwDNyLGyzIcJQHrdhJKGhv5NdSxMfze6ybVdJfMfojvIZMVBvS/UEXPwuTdF5MEXhysg2iVjlCU6Ux3x0wPUEsBAhQDFAAAAAgAnFCGXVfd6XOGAAAAuwAAABEAAAAAAAAAAAAAAIABAAAAAHBlcHB5LXBsdWdpbi5qc29uUEsBAhQDFAAAAAgAnFCGXdCf8nFeAAAAdwAAAAcAAAAAAAAAAAAAAIABtQAAAG1haW4uanNQSwUGAAAAAAIAAgB0AAAAOAEAAAAA";
    let mut engine = BrowserEngine::default();
    let call = |engine: &mut BrowserEngine, control: Value, bytes: &[u8]| -> Value {
        serde_json::from_slice(&engine.dispatch(&serde_json::to_vec(&control).unwrap(), bytes))
            .unwrap()
    };
    let staged = call(
        &mut engine,
        json!({"op":"stage","key":STORAGE_KEY,"signature":STORAGE_SIG}),
        &STANDARD.decode(STORAGE_ZIP).unwrap(),
    );
    assert_eq!(
        call(
            &mut engine,
            json!({"op":"activate","signer":staged["value"]["signer"],"digest":staged["value"]["digest"],"instance":"1","generation":"2"}),
            &[]
        )["value"]["kind"],
        "initialized"
    );
    let render = json!({"op":"render","instance":"1","generation":"2","context":{"surface":{"kind":"view","id":"inbox"},"locale":"en","theme":"light"}});
    let suspended = call(&mut engine, render.clone(), &[]);
    assert_eq!(suspended["value"]["kind"], "storage_get");
    let nonce = suspended["value"]["nonce"].clone();
    assert_eq!(
        call(
            &mut engine,
            json!({"op":"resume_storage_get","instance":"1","generation":"2","nonce":nonce,"reply":{"kind":"denied","extra":true}}),
            &[]
        )["error"]["code"],
        "invalid_request"
    );
    let expiry = json!({"op":"expire_storage_get","instance":"1","generation":"2","nonce":nonce});
    assert_eq!(
        call(&mut engine, expiry.clone(), &[])["value"]["kind"],
        "storage_get"
    );
    assert_eq!(
        call(
            &mut engine,
            json!({"op":"resume_storage_get","instance":"1","generation":"3","nonce":nonce,"reply":{"kind":"value","value":"ok"}}),
            &[]
        )["error"]["code"],
        "stale"
    );
    assert_eq!(
        call(
            &mut engine,
            json!({"op":"resume_storage_get","instance":"1","generation":"2","nonce":nonce,"reply":{"kind":"value","value":"x".repeat(1_572_864)}}),
            &[]
        )["error"]["code"],
        "limit"
    );
    let reply = json!({"op":"resume_storage_get","instance":"1","generation":"2","nonce":nonce,"reply":{"kind":"value","value":"ok"}});
    assert_eq!(
        call(&mut engine, reply.clone(), &[])["value"]["kind"],
        "rendered"
    );
    assert_eq!(call(&mut engine, reply, &[])["error"]["code"], "stale");
    let suspended = call(&mut engine, render, &[]);
    let expiry = json!({"op":"expire_storage_get","instance":"1","generation":"2","nonce":suspended["value"]["nonce"]});
    thread::sleep(Duration::from_millis(2100));
    assert_eq!(
        call(&mut engine, expiry.clone(), &[])["value"]["kind"],
        "expired"
    );
    assert_eq!(call(&mut engine, expiry, &[])["error"]["code"], "stale");
}

#[test]
fn ffi_owns_and_bounds_buffers() {
    use crate::*;
    let control = br#"{"op":"discard_stage"}"#;
    let ptr = peppy_plugin_browser_prepare(control.len(), 0);
    assert!(!ptr.is_null());
    assert!(peppy_plugin_browser_archive_ptr().is_null());
    // SAFETY: prepare returned this writable buffer of exactly control.len() bytes.
    unsafe { std::ptr::copy_nonoverlapping(control.as_ptr(), ptr, control.len()) };
    let response = peppy_plugin_browser_dispatch();
    let len = peppy_plugin_browser_response_len();
    // SAFETY: the response pointer remains valid for response_len bytes until cleared.
    let response = unsafe { std::slice::from_raw_parts(response, len) };
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(response).unwrap()["value"]["kind"],
        "discarded"
    );
    peppy_plugin_browser_clear_buffers();
    assert_eq!(peppy_plugin_browser_response_len(), 0);
    assert!(peppy_plugin_browser_prepare(0, 0).is_null());
    assert!(peppy_plugin_browser_prepare(2 * 1024 * 1024 + 1, 0).is_null());
    assert!(peppy_plugin_browser_prepare(1, 32 * 1024 * 1024 + 1).is_null());
    assert!(peppy_plugin_browser_prepare(8 * 1024 + 1, 1).is_null());
}
