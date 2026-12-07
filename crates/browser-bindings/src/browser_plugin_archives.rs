use crate::{BrowserCore, Failure, core, invalid};
use peppy_client_core::browser_plugin_archives::SigningEvidence;
use peppy_plugin_signature::{PEPPY_PUBLISHER_KEY_PEM, PublisherKey};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    slot: String,
    plugin_id: String,
    sha256: String,
    signing: SigningInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SigningInput {
    signature: String,
    signer: String,
    #[serde(deserialize_with = "Option::deserialize")]
    publisher_key: Option<String>,
}

fn publisher_key_for(official: bool, key: Option<&str>) -> Result<&str, Failure> {
    match (official, key) {
        (true, None) => Ok(PEPPY_PUBLISHER_KEY_PEM),
        (false, Some(key)) => Ok(key),
        _ => Err(invalid()),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpenInput {
    slot: String,
    install_id: String,
    object_id: String,
}

impl BrowserCore {
    /// The future private broker must verify ZIP structure and signature before calling this.
    /// Production paths are serialized worker-owned MEMFS slots; tests use disposable directories.
    pub(super) fn store_plugin_archive(&self, args: Value) -> Result<Value, Failure> {
        let input: Input = serde_json::from_value(args).map_err(|_| invalid())?;
        if input.sha256.len() != 64
            || !input
                .sha256
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return Err(invalid());
        }
        let mut digest = [0u8; 32];
        let (pairs, _) = input.sha256.as_bytes().as_chunks::<2>();
        for (i, pair) in pairs.iter().enumerate() {
            let nibble = |value: u8| {
                if value <= b'9' {
                    value - b'0'
                } else {
                    value - b'a' + 10
                }
            };
            digest[i] = nibble(pair[0]) * 16 + nibble(pair[1]);
        }
        let official = input.plugin_id == "pro.peppy.whatsapp";
        let key_pem = publisher_key_for(official, input.signing.publisher_key.as_deref())?;
        let publisher = PublisherKey::from_pem(key_pem).map_err(|_| invalid())?;
        if publisher.fingerprint() != input.signing.signer
            || publisher
                .verify_digest(&digest, &input.signing.signature)
                .is_err()
        {
            return Err(invalid());
        }
        let signing = SigningEvidence {
            signature: input.signing.signature,
            signer: input.signing.signer,
            publisher_key: if official {
                None
            } else {
                Some(publisher.canonical_pem().map_err(|_| invalid())?)
            },
        };
        let slot = Uuid::parse_str(&input.slot).map_err(|_| invalid())?;
        if slot.to_string() != input.slot {
            return Err(invalid());
        }
        let source_dir = self.root.join("plugin-archive-input");
        let output_dir = self.root.join("plugin-archive-output");
        for dir in [&source_dir, &output_dir] {
            if !fs::symlink_metadata(dir)
                .map_err(|_| invalid())?
                .file_type()
                .is_dir()
            {
                return Err(invalid());
            }
        }
        let source = source_dir.join(format!("{slot}.zip"));
        let output = output_dir.join(format!("{slot}.ppss"));
        let receipt = self
            .client()?
            .store_browser_plugin_archive(
                &source,
                &output,
                &input.plugin_id,
                &input.sha256,
                &signing,
            )
            .map_err(core)?;
        Ok(
            json!({"installId": receipt.install_id.to_string(), "objectId": receipt.object_id.to_string(),
            "ciphertextBytes": receipt.ciphertext_bytes, "retainedIds": receipt.retained_ids.iter().map(ToString::to_string).collect::<Vec<_>>() }),
        )
    }

    pub(super) fn open_plugin_archive(&self, args: Value) -> Result<Value, Failure> {
        let input: OpenInput = serde_json::from_value(args).map_err(|_| invalid())?;
        let parse_id = |value: &str| {
            let id = Uuid::parse_str(value).map_err(|_| invalid())?;
            if id.to_string() != value {
                return Err(invalid());
            }
            Ok(id)
        };
        let slot = parse_id(&input.slot)?;
        let install_id = parse_id(&input.install_id)?;
        let object_id = parse_id(&input.object_id)?;
        let source_dir = self.root.join("plugin-archive-sealed-input");
        let output_dir = self.root.join("plugin-archive-checked-output");
        for dir in [&source_dir, &output_dir] {
            if !fs::symlink_metadata(dir)
                .map_err(|_| invalid())?
                .file_type()
                .is_dir()
            {
                return Err(invalid());
            }
        }
        let source = source_dir.join(format!("{slot}.ppss"));
        let output = output_dir.join(format!("{slot}.zip"));
        let receipt = self
            .client()?
            .open_browser_plugin_archive(&source, &output, install_id, object_id)
            .map_err(core)?;
        Ok(
            json!({"plaintextBytes": receipt.plaintext_bytes, "sha256": receipt.sha256,
            "pluginId":receipt.plugin_id, "signing":{"signature":receipt.signing.signature,
            "signer":receipt.signing.signer,"publisherKey":receipt.signing.publisher_key}}),
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::*;
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    const KEY: &str = "-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE2yWWMrSwd/iBd1jH+8QkEbZLwbEq\nKpj5fI2Xfp/XHm3X/cbqfvfiTo1aZSUXbPfK4b9C1LVgW8Pn8XWvbnpVqg==\n-----END PUBLIC KEY-----\n";
    const SIGNATURE: &str = "MEUCICKkC0mpKLTyh84gZnUKNf0jBa9yPwnWhq0pATv3YzE2AiEA1WEbAsJJykP7QwcT5IqxeaC9gCHSlkYZv0MyBbBI4S0=";
    const DIGEST: &str = "bb89a7a88af7421a36103453b2231c9b2321030ef907ad416108cff9d0a06ab2";
    const ZIP: &[u8] = include_bytes!("../../plugin-signature/tests/vector.zip");

    #[test]
    fn publisher_key_selector_requires_exact_official_wire_shape() {
        assert!(super::publisher_key_for(true, None).is_ok());
        assert!(
            super::publisher_key_for(true, Some(peppy_plugin_signature::PEPPY_PUBLISHER_KEY_PEM))
                .is_err()
        );
        assert!(super::publisher_key_for(false, Some(KEY)).is_ok());
        assert!(super::publisher_key_for(false, None).is_err());
        assert!(
            serde_json::from_value::<super::Input>(json!({
                "slot":"00000000-0000-0000-0000-000000000000", "pluginId":"pro.peppy.whatsapp",
                "sha256":"0".repeat(64), "signing":{"signature":"x","signer":"0".repeat(64)}
            }))
            .is_err()
        );
    }

    #[test]
    fn worker_stores_archive_with_private_receipt() {
        let root = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        let vault = VaultId::new();
        let device = DeviceId::new();
        let dispatch = |core: &mut BrowserCore, command: &str, args: Value| -> Value {
            serde_json::from_str(
                &core.dispatch(&json!({"command": command, "args": args}).to_string()),
            )
            .unwrap()
        };
        assert_eq!(
            dispatch(
                &mut core,
                "open",
                json!({"vaultId":vault,"deviceId":device,"databaseKey":vec![7;32],"origin":"https://peppy.test/","deviceRole":"device"})
            )["ok"],
            true
        );
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        assert_eq!(
            dispatch(
                &mut core,
                "unlock",
                json!({"profile":profile,"header":header,"passphrase":"passphrase"})
            )["ok"],
            true
        );
        let slot = uuid::Uuid::new_v4().to_string();
        let signing = json!({"signature":SIGNATURE,"signer":peppy_plugin_signature::PublisherKey::from_pem(KEY).unwrap().fingerprint(),"publisherKey":KEY});
        std::fs::create_dir(root.path().join("plugin-archive-input")).unwrap();
        std::fs::create_dir(root.path().join("plugin-archive-output")).unwrap();
        std::fs::write(
            root.path()
                .join("plugin-archive-input")
                .join(format!("{slot}.zip")),
            ZIP,
        )
        .unwrap();
        let unsigned = dispatch(
            &mut core,
            "_worker_store_plugin_archive",
            json!({
                "slot":slot,"pluginId":"com.example.test",
                "sha256":DIGEST
            }),
        );
        assert_eq!(unsigned["ok"], false, "unsigned archives must be refused");
        for (plugin_id, proof) in [
            (
                "com.example.test",
                json!({"signature":SIGNATURE,"signer":"0".repeat(64),"publisherKey":KEY}),
            ),
            (
                "com.example.test",
                json!({"signature":"AAAA","signer":signing["signer"],"publisherKey":KEY}),
            ),
            (
                "com.example.test",
                json!({"signature":SIGNATURE,"signer":signing["signer"],"publisherKey":peppy_plugin_signature::PEPPY_PUBLISHER_KEY_PEM}),
            ),
            ("pro.peppy.whatsapp", signing.clone()),
            (
                "com.example.test",
                json!({"signature":SIGNATURE,"signer":signing["signer"],"publisherKey":null}),
            ),
            (
                "pro.peppy.whatsapp",
                json!({"signature":SIGNATURE,"signer":signing["signer"],"publisherKey":null}),
            ),
        ] {
            let rejected = dispatch(
                &mut core,
                "_worker_store_plugin_archive",
                json!({
                    "slot":slot,"pluginId":plugin_id,"sha256":DIGEST,"signing":proof
                }),
            );
            assert_eq!(rejected["ok"], false, "{rejected}");
            assert!(
                !root
                    .path()
                    .join("plugin-archive-output")
                    .join(format!("{slot}.ppss"))
                    .exists()
            );
        }
        let result = dispatch(
            &mut core,
            "_worker_store_plugin_archive",
            json!({"slot":slot,"pluginId":"com.example.test","sha256":DIGEST,"signing":signing}),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert!(result["value"]["objectId"].is_string());
        assert_eq!(result["value"]["retainedIds"], json!([]));
        let second_slot = uuid::Uuid::new_v4().to_string();
        std::fs::write(
            root.path()
                .join("plugin-archive-input")
                .join(format!("{second_slot}.zip")),
            ZIP,
        )
        .unwrap();
        let second = dispatch(
            &mut core,
            "_worker_store_plugin_archive",
            json!({
                "slot": second_slot, "pluginId": "com.example.test",
                "sha256": DIGEST, "signing":signing
            }),
        );
        assert_eq!(second["ok"], true, "{second}");
        assert_eq!(
            second["value"]["retainedIds"],
            json!([result["value"]["objectId"]])
        );
        assert_ne!(second["value"]["objectId"], result["value"]["objectId"]);
        let output = root
            .path()
            .join("plugin-archive-output")
            .join(format!("{slot}.ppss"));
        assert!(output.is_file());
        let open_slot = uuid::Uuid::new_v4().to_string();
        let sealed_dir = root.path().join("plugin-archive-sealed-input");
        let checked_dir = root.path().join("plugin-archive-checked-output");
        std::fs::create_dir(&sealed_dir).unwrap();
        std::fs::create_dir(&checked_dir).unwrap();
        std::fs::copy(&output, sealed_dir.join(format!("{open_slot}.ppss"))).unwrap();
        let opened = dispatch(
            &mut core,
            "_worker_open_plugin_archive",
            json!({
                "slot": open_slot, "installId": result["value"]["installId"],
                "objectId": result["value"]["objectId"]
            }),
        );
        assert_eq!(opened["ok"], true, "{opened}");
        assert_eq!(opened["value"]["plaintextBytes"], ZIP.len());
        assert_eq!(opened["value"]["pluginId"], "com.example.test");
        assert_eq!(opened["value"]["signing"], signing);
        assert_eq!(opened["value"]["sha256"], DIGEST);
        assert_eq!(
            std::fs::read(checked_dir.join(format!("{open_slot}.zip"))).unwrap(),
            ZIP
        );
        let cipher = std::fs::read(&output).unwrap();
        for (index, bad) in [
            {
                let mut value = cipher.clone();
                value[35] ^= 1;
                value
            },
            cipher[..cipher.len() - 1].to_vec(),
            {
                let mut value = cipher.clone();
                value.push(0);
                value
            },
        ]
        .into_iter()
        .enumerate()
        {
            let bad_slot = uuid::Uuid::new_v4().to_string();
            std::fs::write(sealed_dir.join(format!("{bad_slot}.ppss")), bad).unwrap();
            let rejected = dispatch(
                &mut core,
                "_worker_open_plugin_archive",
                json!({
                    "slot":bad_slot, "installId":result["value"]["installId"], "objectId":result["value"]["objectId"]
                }),
            );
            assert_eq!(rejected["ok"], false, "bad case {index}: {rejected}");
            assert!(!checked_dir.join(format!("{bad_slot}.zip")).exists());
        }
        let wrong_slot = uuid::Uuid::new_v4().to_string();
        std::fs::copy(&output, sealed_dir.join(format!("{wrong_slot}.ppss"))).unwrap();
        let wrong_pair = dispatch(
            &mut core,
            "_worker_open_plugin_archive",
            json!({
                "slot":wrong_slot, "installId":second["value"]["installId"], "objectId":result["value"]["objectId"]
            }),
        );
        assert_eq!(wrong_pair["ok"], false);
        assert!(!checked_dir.join(format!("{wrong_slot}.zip")).exists());
        let occupied = checked_dir.join(format!("{wrong_slot}.zip"));
        std::fs::write(&occupied, b"untouched").unwrap();
        let collision = dispatch(
            &mut core,
            "_worker_open_plugin_archive",
            json!({
                "slot":wrong_slot, "installId":result["value"]["installId"], "objectId":result["value"]["objectId"]
            }),
        );
        assert_eq!(collision["ok"], false);
        assert_eq!(std::fs::read(occupied).unwrap(), b"untouched");
        let invalid_slot = dispatch(
            &mut core,
            "_worker_store_plugin_archive",
            json!({"slot":"../bad","pluginId":"com.example.test","sha256":DIGEST,"signing":signing}),
        );
        assert_eq!(invalid_slot["ok"], false);
        let missing = dispatch(
            &mut core,
            "_worker_store_plugin_archive",
            json!({"slot":uuid::Uuid::new_v4().to_string(),"pluginId":"com.example.test","sha256":DIGEST,"signing":signing}),
        );
        assert_eq!(missing["ok"], false);
        #[cfg(unix)]
        {
            let other = uuid::Uuid::new_v4().to_string();
            std::os::unix::fs::symlink(
                root.path()
                    .join("plugin-archive-input")
                    .join(format!("{slot}.zip")),
                root.path()
                    .join("plugin-archive-input")
                    .join(format!("{other}.zip")),
            )
            .unwrap();
            let symlink = dispatch(
                &mut core,
                "_worker_store_plugin_archive",
                json!({"slot":other,"pluginId":"com.example.test","sha256":DIGEST,"signing":signing}),
            );
            assert_eq!(symlink["ok"], false);
        }
    }
}
