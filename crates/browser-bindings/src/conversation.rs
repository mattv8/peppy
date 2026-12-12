use super::*;

pub(super) fn handles(command: &str) -> bool {
    matches!(
        command,
        "set_conversation_pinned"
            | "set_conversation_nickname"
            | "request_sender_unblock"
            | "set_conversation_folder"
            | "set_conversation_tone"
    )
}

impl BrowserCore {
    pub(super) fn conversation_command(
        &mut self,
        command: &str,
        args: Value,
    ) -> Result<Value, Failure> {
        match command {
            "set_conversation_pinned" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Input {
                    conversation_id: String,
                    pinned: bool,
                }
                let input: Input = serde_json::from_value(args).map_err(|_| invalid())?;
                let conversation_id =
                    ConversationId::from_str(&input.conversation_id).map_err(|_| invalid())?;
                self.client()?
                    .set_conversation_pinned(conversation_id, input.pinned)
                    .map_err(core)?;
            }
            "set_conversation_nickname" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct SetNicknameInput {
                    conversation_id: String,
                    nickname: Option<String>,
                }
                let input: SetNicknameInput =
                    serde_json::from_value(args).map_err(|_| invalid())?;
                dto::group_name_change::set_conversation_nickname(
                    self.client()?,
                    &input.conversation_id,
                    input.nickname,
                )
                .map_err(compose_failure)?;
            }
            "request_sender_unblock" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Input {
                    conversation_id: String,
                }
                let input: Input = serde_json::from_value(args).map_err(|_| invalid())?;
                let conversation_id =
                    ConversationId::from_str(&input.conversation_id).map_err(|_| invalid())?;
                self.client()?
                    .request_sender_unblock(conversation_id)
                    .map_err(core)?;
            }
            "set_conversation_folder" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Input {
                    conversation_id: String,
                    folder: ConversationFolder,
                }
                let input: Input = serde_json::from_value(args).map_err(|_| invalid())?;
                let conversation_id =
                    ConversationId::from_str(&input.conversation_id).map_err(|_| invalid())?;
                self.client()?
                    .set_conversation_folder(conversation_id, input.folder)
                    .map_err(core)?;
            }
            "set_conversation_tone" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Input {
                    seed: String,
                    palette_index: Option<u8>,
                }
                let input: Input = serde_json::from_value(args).map_err(|_| invalid())?;
                self.client()?
                    .set_conversation_tone(&input.seed, input.palette_index)
                    .map_err(core)?;
            }
            _ => return Err(unknown_command()),
        }
        Ok(json!({}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_client_core::IncomingSms;
    use peppy_crypto::{create_vault_check_header, derive_root_key};

    fn response(core: &mut BrowserCore, command: &str, args: Value) -> Value {
        serde_json::from_str(&core.dispatch(&json!({"command": command, "args": args}).to_string()))
            .unwrap()
    }

    #[test]
    fn exposes_only_the_conversation_commands() {
        assert!(handles("set_conversation_pinned"));
        assert!(handles("set_conversation_nickname"));
        assert!(handles("request_sender_unblock"));
        assert!(handles("set_conversation_folder"));
        assert!(handles("set_conversation_tone"));
        assert!(!handles("set_conversation_pin"));
    }

    #[test]
    fn pin_mutation_rejects_locked_sessions_and_projects_the_core_pin_state() {
        let directory = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let mut core = BrowserCore::new(directory.path().to_owned());
        response(
            &mut core,
            "open",
            json!({"vaultId": vault, "deviceId": device, "databaseKey": vec![1; 32], "origin": "https://peppy.test", "deviceRole": "device"}),
        );
        assert!(
            response(&mut core, "snapshot", json!({}))["value"]
                .get("toneOverrides")
                .is_none()
        );
        let conversation = ConversationId::new();
        assert_eq!(
            response(
                &mut core,
                "set_conversation_pinned",
                json!({"conversationId": conversation, "pinned": true}),
            )["error"]["code"],
            "locked"
        );

        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("browser fixture", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        assert_eq!(
            response(
                &mut core,
                "unlock",
                json!({"profile": profile, "header": header, "passphrase": "browser fixture"}),
            )["ok"],
            true
        );
        core.client()
            .unwrap()
            .capture_incoming(IncomingSms {
                conversation_id: Some(conversation),
                sender_address: "+15555550100".into(),
                body: "hello".into(),
                provider_message_id: Some("conversation-pin".into()),
                imported: false,
            })
            .unwrap();

        assert_eq!(
            response(
                &mut core,
                "set_conversation_pinned",
                json!({"conversationId": conversation, "pinned": true}),
            )["ok"],
            true
        );
        assert_eq!(
            response(&mut core, "snapshot", json!({}))["value"]["conversations"][0]["pinned"],
            true
        );
        assert_eq!(
            response(
                &mut core,
                "set_conversation_folder",
                json!({"conversationId": conversation, "folder": "archived"}),
            )["ok"],
            true
        );
        assert_eq!(
            response(&mut core, "snapshot", json!({}))["value"]["conversations"][0]["folder"],
            "archived"
        );
        assert_eq!(
            response(
                &mut core,
                "set_conversation_tone",
                json!({"seed": "contact:+15555550100", "paletteIndex": 60}),
            )["ok"],
            true
        );
        assert_eq!(
            response(&mut core, "snapshot", json!({}))["value"]["toneOverrides"],
            json!({"contact:+15555550100": 60})
        );
    }

    #[test]
    fn nickname_mutation_sets_and_clears_without_touching_the_original_name() {
        let directory = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let mut core = BrowserCore::new(directory.path().to_owned());
        response(
            &mut core,
            "open",
            json!({"vaultId": vault, "deviceId": DeviceId::new(), "databaseKey": vec![1; 32], "origin": "https://peppy.test", "deviceRole": "device"}),
        );
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("browser fixture", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        assert_eq!(
            response(
                &mut core,
                "unlock",
                json!({"profile": profile, "header": header, "passphrase": "browser fixture"}),
            )["ok"],
            true
        );
        let conversation = ConversationId::new();
        core.client()
            .unwrap()
            .capture_incoming(IncomingSms {
                conversation_id: Some(conversation),
                sender_address: "+15555550100".into(),
                body: "hello".into(),
                provider_message_id: Some("conversation-nickname".into()),
                imported: false,
            })
            .unwrap();

        assert_eq!(
            response(
                &mut core,
                "set_conversation_nickname",
                json!({"conversationId": conversation, "nickname": "Mom"}),
            )["ok"],
            true
        );
        let snapshot = response(&mut core, "snapshot", json!({}))["value"].clone();
        assert_eq!(snapshot["conversations"][0]["nickname"], "Mom");
        assert_eq!(
            snapshot["conversations"][0]["name"],
            "+15555550100".to_string()
        );

        assert_eq!(
            response(
                &mut core,
                "set_conversation_nickname",
                json!({"conversationId": conversation, "nickname": null}),
            )["ok"],
            true
        );
        let snapshot = response(&mut core, "snapshot", json!({}))["value"].clone();
        assert!(snapshot["conversations"][0].get("nickname").is_none());
        assert_eq!(
            snapshot["conversations"][0]["name"],
            "+15555550100".to_string()
        );
    }

    #[test]
    fn nickname_mutation_rejects_invalid_conversation_ids() {
        let directory = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let mut core = BrowserCore::new(directory.path().to_owned());
        response(
            &mut core,
            "open",
            json!({"vaultId": vault, "deviceId": DeviceId::new(), "databaseKey": vec![1; 32], "origin": "https://peppy.test", "deviceRole": "device"}),
        );
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("browser fixture", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        response(
            &mut core,
            "unlock",
            json!({"profile": profile, "header": header, "passphrase": "browser fixture"}),
        );

        let response = response(
            &mut core,
            "set_conversation_nickname",
            json!({"conversationId": "not-a-conversation", "nickname": "Mom"}),
        );

        assert_eq!(response["error"]["code"], "invalid-request");
    }

    #[test]
    fn tone_mutation_rejects_invalid_json_palette_indexes_without_wrapping() {
        let directory = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(directory.path().to_owned());

        let response = response(
            &mut core,
            "set_conversation_tone",
            json!({"seed": "contact:+15555550100", "paletteIndex": 256}),
        );

        assert_eq!(response["error"]["code"], "invalid-request");
    }

    #[test]
    fn folder_mutation_rejects_invalid_folder_values() {
        let directory = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(directory.path().to_owned());

        let response = response(
            &mut core,
            "set_conversation_folder",
            json!({"conversationId": ConversationId::new(), "folder": "deleted"}),
        );

        assert_eq!(response["error"]["code"], "invalid-request");
    }

    #[test]
    fn unblock_mutation_accepts_the_camel_case_conversation_id() {
        let directory = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(directory.path().to_owned());

        let response = response(
            &mut core,
            "request_sender_unblock",
            json!({"conversationId": ConversationId::new()}),
        );

        assert_eq!(response["error"]["code"], "credentials-required");
    }
}
