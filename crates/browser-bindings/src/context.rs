//! Worker-only application of authenticated server roster and capability responses.
use super::*;
use peppy_desktop_api::gateways::{self, CapabilitiesResponse, DevicesResponse};

const MAX_CONTEXT_ROWS: usize = 1_000;
const MAX_CONNECTION_CHARS: usize = 32;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerContextInput {
    connection: String,
    devices: Option<Value>,
    capabilities: Option<Value>,
    #[serde(default)]
    owner_promotion_supported: Option<bool>,
    #[serde(default)]
    outbox_rejected: bool,
    #[serde(default)]
    snapshot_too_large: bool,
    /// The scheduler's verdict for its last pull: the response reached the server head and every
    /// row through it is applied. Absent or false means not current (fail closed).
    #[serde(default)]
    sync_current: bool,
}

impl BrowserCore {
    /// Whether the last server status was a live connection.
    pub(crate) fn server_connected(&self) -> bool {
        self.context.connection.as_deref() == Some("connected")
    }

    /// Host-trusted sync currency for contact book deletion; renderer context never sets it.
    pub(crate) fn sync_current(&self) -> bool {
        self.server_connected() && self.context.sync_current
    }

    /// Applies raw authenticated server responses only after the browser identity is verified in
    /// the roster. This is intentionally not renderer-routable.
    pub(crate) fn context_command(&mut self, command: &str, args: Value) -> Result<Value, Failure> {
        match command {
            "_worker_apply_server_context" => self.apply_server_context(args),
            _ => Err(unknown_command()),
        }
    }

    fn apply_server_context(&mut self, args: Value) -> Result<Value, Failure> {
        let input: ServerContextInput = serde_json::from_value(args).map_err(|_| invalid())?;
        if input.connection.chars().count() > MAX_CONNECTION_CHARS
            || !matches!(
                input.connection.as_str(),
                "connected" | "offline" | "error" | "revoked" | "key-mismatch"
            )
        {
            return Err(invalid());
        }
        // A status-only update keeps cached gateway presentation but clears roster trust unless offline.
        // A roster, when present, is validated only for a connected or degraded connection.
        let has_roster = input.devices.is_some() || input.capabilities.is_some();
        let applies_roster =
            has_roster && (input.connection == "connected" || input.connection == "error");
        let sync_current = input.sync_current && input.connection == "connected";
        if !applies_roster {
            if has_roster {
                return Err(invalid());
            }
            self.context.connection = Some(input.connection);
            if matches!(
                self.context.connection.as_deref(),
                Some("connected" | "error")
            ) && let Some(supported) = input.owner_promotion_supported
            {
                self.context.owner_promotion_supported = supported;
            }
            self.context.snapshot_too_large = input.snapshot_too_large;
            self.context.sync_current = sync_current;
            if !matches!(self.context.connection.as_deref(), Some("offline")) {
                self.drop_verified_roster();
            }
            return Ok(
                json!({"connection": self.context.connection, "deviceRole": self.context.device_role, "gateways": self.context.gateways}),
            );
        }
        let devices: DevicesResponse =
            serde_json::from_value(input.devices.ok_or_else(invalid)?).map_err(|_| invalid())?;
        let capabilities: CapabilitiesResponse =
            serde_json::from_value(input.capabilities.ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
        if devices.devices.len() > MAX_CONTEXT_ROWS
            || capabilities.capabilities.len() > MAX_CONTEXT_ROWS
        {
            return Err(invalid());
        }
        let device_id = self.own_context_device_id()?;
        let Some(role) = gateways::extract_device_role(&devices, &device_id) else {
            self.drop_verified_roster();
            return Err(Failure::new(
                "device-revoked",
                "This browser device is no longer active.",
            ));
        };
        if !matches!(role.as_str(), "owner" | "device" | "gateway") {
            return Err(invalid());
        }
        let views = gateways::gateway_views(&devices, &capabilities);
        self.context.verified_gateways = views
            .iter()
            .filter_map(|gateway| gateway.id.parse().ok())
            .collect();
        self.context.verified_online_gateways = views
            .iter()
            .filter(|gateway| gateway.online)
            .filter_map(|gateway| gateway.id.parse().ok())
            .collect();
        self.context.connection = Some(input.connection);
        if let Some(supported) = input.owner_promotion_supported {
            self.context.owner_promotion_supported = supported;
        }
        self.context.outbox_rejected = input.outbox_rejected;
        self.context.snapshot_too_large = input.snapshot_too_large;
        self.context.sync_current = sync_current;
        self.context.device_role = Some(role.clone());
        self.context.gateways = Some(views.clone());
        self.context.revoked_device_ids = devices
            .devices
            .iter()
            .filter(|device| device.revoked)
            .map(|device| device.device_id.clone())
            .collect();
        self.context.rcs_live_roster = devices
            .devices
            .iter()
            .filter(|device| !device.revoked)
            .filter_map(|device| device.device_id.parse().ok())
            .collect();
        self.context.rcs_roster_validated = true;
        self.gateways_known = true;
        serde_json::to_value(
            json!({"connection": self.context.connection, "deviceRole": role, "gateways": views}),
        )
        .map_err(|_| core(CoreError::Database))
    }

    /// Every path that stops trusting the roster must clear both the flag and the device list.
    fn drop_verified_roster(&mut self) {
        self.context.rcs_roster_validated = false;
        self.context.rcs_live_roster.clear();
        self.context.verified_gateways.clear();
        self.context.verified_online_gateways.clear();
    }

    fn own_context_device_id(&self) -> Result<String, Failure> {
        // `DeviceId` is held by the core owner, never supplied by a renderer or HTTP response.
        self.device_id
            .as_ref()
            .map(ToString::to_string)
            .ok_or_else(unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_crypto::{create_vault_check_header, derive_root_key};

    fn response(core: &mut BrowserCore, command: &str, args: Value) -> Value {
        let response: Value = serde_json::from_str(
            &core.dispatch(&json!({"command": command, "args": args}).to_string()),
        )
        .unwrap();
        assert_eq!(response["ok"], true, "{response}");
        response["value"].clone()
    }

    fn error(core: &mut BrowserCore, args: Value) -> Value {
        let response: Value = serde_json::from_str(&core.dispatch(
            &json!({"command": "_worker_apply_server_context", "args": args}).to_string(),
        ))
        .unwrap();
        assert_eq!(response["ok"], false, "{response}");
        response["error"].clone()
    }

    fn unlocked_core() -> (tempfile::TempDir, BrowserCore, DeviceId) {
        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_owned());
        response(
            &mut core,
            "open",
            json!({"vaultId": vault, "deviceId": device, "databaseKey": vec![7; 32], "origin": "https://peppy.test/", "deviceRole": "device"}),
        );
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        response(
            &mut core,
            "unlock",
            json!({"profile": profile, "header": header, "passphrase": "passphrase"}),
        );
        crate::test_support::settle_setup_capability(
            core.client().unwrap(),
            &profile,
            "passphrase",
        );
        (root, core, device)
    }

    fn context(devices: Value, capabilities: Value) -> Value {
        json!({"connection": "connected", "devices": devices, "capabilities": capabilities})
    }

    fn error_context(devices: Value, capabilities: Value) -> Value {
        json!({"connection": "error", "devices": devices, "capabilities": capabilities})
    }

    fn apply_status(core: &mut BrowserCore, connection: &str, sync_current: Option<bool>) {
        let mut args = json!({"connection": connection});
        if let Some(sync_current) = sync_current {
            args["syncCurrent"] = json!(sync_current);
        }
        response(core, "_worker_apply_server_context", args);
    }

    #[test]
    fn sync_currency_is_set_only_by_a_connected_worker_status() {
        let (_root, mut core, _device) = unlocked_core();
        assert!(!core.sync_current(), "no status yet is not current");

        apply_status(&mut core, "connected", Some(true));
        assert!(core.sync_current());

        // A later status without the verdict (e.g. an offline refresh) clears it: fail closed.
        apply_status(&mut core, "connected", None);
        assert!(!core.sync_current());

        apply_status(&mut core, "connected", Some(true));
        apply_status(&mut core, "offline", Some(true));
        assert!(!core.sync_current(), "offline is never current");
        assert!(!core.server_connected());
    }

    #[test]
    fn degraded_context_validates_and_refreshes_the_roster() {
        let (_root, mut core, device) = unlocked_core();
        let gateway = DeviceId::new();

        let applied = response(
            &mut core,
            "_worker_apply_server_context",
            error_context(
                json!({"devices":[
                    {"device_id":device,"role":"device","revoked":false},
                    {"device_id":gateway,"role":"gateway","revoked":false}
                ]}),
                json!({"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[]}}]}),
            ),
        );

        assert_eq!(applied["connection"], "error");
        assert_eq!(applied["gateways"][0]["id"], gateway.to_string());
        assert!(core.context.rcs_roster_validated);
        assert_eq!(
            response(&mut core, "snapshot", json!({}))["connection"]["state"],
            "error"
        );
    }

    #[test]
    fn status_only_refusal_restores_connected_after_a_failed_roster_and_an_offline_poll() {
        let (_root, mut core, device) = unlocked_core();
        let gateway = DeviceId::new();
        let refused = |connection: &str| json!({"connection": connection, "devices": null, "capabilities": null, "snapshotTooLarge": true});
        // The first roster refresh never succeeded, so the connected status arrives without a roster.
        response(
            &mut core,
            "_worker_apply_server_context",
            refused("connected"),
        );
        let state = response(&mut core, "snapshot", json!({}));
        assert_eq!(state["connection"]["state"], "connected");
        assert_eq!(state["connection"]["errorCode"], "snapshot-too-large");

        // A later roster is verified, then an offline poll updates the status only.
        response(
            &mut core,
            "_worker_apply_server_context",
            context(
                json!({"devices":[
                    {"device_id":device,"role":"device","revoked":false},
                    {"device_id":gateway,"role":"gateway","revoked":false}
                ]}),
                json!({"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[]}}]}),
            ),
        );
        response(
            &mut core,
            "_worker_apply_server_context",
            json!({"connection": "offline", "devices": null, "capabilities": null}),
        );
        assert_eq!(
            response(&mut core, "snapshot", json!({}))["connection"]["state"],
            "offline"
        );

        // The gated poll restores connected + snapshot-too-large while keeping the verified roster.
        response(
            &mut core,
            "_worker_apply_server_context",
            refused("connected"),
        );
        let restored = response(&mut core, "snapshot", json!({}));
        assert_eq!(restored["connection"]["state"], "connected");
        assert_eq!(restored["connection"]["errorCode"], "snapshot-too-large");
        assert_eq!(core.context.gateways.as_ref().map(Vec::len), Some(1));
    }

    #[test]
    fn degraded_context_rejects_an_unverified_roster() {
        let (_root, mut core, device) = unlocked_core();

        let result = error(
            &mut core,
            error_context(
                json!({"devices":[{"device_id":device,"role":"invalid","revoked":false}]}),
                json!({"capabilities":[]}),
            ),
        );

        assert_eq!(result["code"], "invalid-request");
        assert!(!core.context.rcs_roster_validated);
    }

    #[test]
    fn malformed_capabilities_are_rejected_without_context_update() {
        let (_root, mut core, device) = unlocked_core();
        let result = error(
            &mut core,
            context(
                json!({"devices":[{"device_id":device,"role":"device","revoked":false}]}),
                json!({"capabilities":"invalid"}),
            ),
        );
        assert_eq!(result["code"], "invalid-request");
        assert!(core.context.gateways.is_none());
    }

    #[test]
    fn missing_or_revoked_self_is_rejected() {
        let (_root, mut core, device) = unlocked_core();
        for devices in [
            json!({"devices":[]}),
            json!({"devices":[{"device_id":device,"role":"device","revoked":true}]}),
        ] {
            let result = error(&mut core, context(devices, json!({"capabilities":[]})));
            assert_eq!(result["code"], "device-revoked");
            assert!(core.context.gateways.is_none());
            assert!(!core.context.rcs_roster_validated);
        }
    }

    #[test]
    fn send_again_is_a_registered_command_that_refuses_an_unknown_message() {
        let (_root, mut core, _device) = unlocked_core();
        let response: Value = serde_json::from_str(
            &core.dispatch(
                &json!({"command": "send_again", "args": {
                    "messageId": DeviceId::new().to_string(),
                    "gatewayId": DeviceId::new().to_string(),
                    "simId": "sim-1"
                }})
                .to_string(),
            ),
        )
        .unwrap();

        assert_eq!(response["ok"], false, "{response}");
        assert_eq!(response["error"]["code"], "invalid-request");
    }

    #[test]
    fn valid_gateway_context_enables_a_real_draft_send() {
        let (_root, mut core, device) = unlocked_core();
        let gateway = DeviceId::new();
        let applied = response(
            &mut core,
            "_worker_apply_server_context",
            context(
                json!({"devices":[
                    {"device_id":device,"role":"device","revoked":false},
                    {"device_id":gateway,"role":"gateway","revoked":false}
                ]}),
                json!({"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available","mms":"available","mms_content_version":2}]}}]}),
            ),
        );
        assert_eq!(applied["deviceRole"], "device");
        assert_eq!(applied["gateways"][0]["online"], false);
        assert!(applied.to_string().contains("sim-1"));
        let draft = response(
            &mut core,
            "save_draft",
            json!({"id":"","conversationId":"","text":"hello","recipientIds":["+15555550100"],"attachmentIds":[],"gatewayId":gateway,"simId":"sim-1","expectedRevision":"0"}),
        );
        let sent = response(
            &mut core,
            "send_draft",
            json!({"id":draft["id"],"conversationId":draft["conversationId"],"text":draft["text"],"recipientIds":draft["recipientIds"],"attachmentIds":draft["attachmentIds"],"gatewayId":gateway,"simId":"sim-1","expectedRevision":draft["revision"]}),
        );
        assert_eq!(sent["status"], "queued-local");
        assert_eq!(core.client().unwrap().pending_outbox().unwrap().len(), 1);
    }

    #[test]
    fn mobile_owner_without_capabilities_is_an_unavailable_gateway() {
        let (_root, mut core, device) = unlocked_core();

        let applied = response(
            &mut core,
            "_worker_apply_server_context",
            context(
                json!({"devices":[{"device_id":device,"role":"owner","kind":"ios","revoked":false}]}),
                json!({"capabilities":[]}),
            ),
        );

        assert_eq!(applied["gateways"].as_array().unwrap().len(), 1);
        assert_eq!(applied["gateways"][0]["id"], device.to_string());
        assert_eq!(applied["gateways"][0]["supportsSms"], false);
        assert_eq!(applied["gateways"][0]["supportsMms"], false);
    }

    #[test]
    fn offline_context_preserves_the_last_valid_gateway_set() {
        let (_root, mut core, device) = unlocked_core();
        let gateway = DeviceId::new();
        response(
            &mut core,
            "_worker_apply_server_context",
            context(
                json!({"devices":[{"device_id":device,"role":"device","revoked":false},{"device_id":gateway,"role":"gateway","revoked":false}]}),
                json!({"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available","mms":"available","mms_content_version":2}]}}]}),
            ),
        );
        let offline = response(
            &mut core,
            "_worker_apply_server_context",
            json!({"connection":"offline","devices":null,"capabilities":null}),
        );
        assert_eq!(offline["connection"], "offline");
        assert_eq!(offline["gateways"][0]["id"], gateway.to_string());
    }

    #[test]
    fn unavailable_contexts_preserve_gateways_without_revalidating_the_roster() {
        let (_root, mut core, device) = unlocked_core();
        let gateway = DeviceId::new();
        response(
            &mut core,
            "_worker_apply_server_context",
            context(
                json!({"devices":[
                    {"device_id":device,"role":"device","revoked":false},
                    {"device_id":gateway,"role":"gateway","revoked":false}
                ]}),
                json!({"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available","mms":"available","mms_content_version":2}]}}]}),
            ),
        );

        for connection in ["offline", "revoked", "key-mismatch", "error"] {
            let applied = response(
                &mut core,
                "_worker_apply_server_context",
                json!({"connection":connection,"devices":null,"capabilities":null}),
            );
            assert_eq!(applied["connection"], connection);
            assert_eq!(applied["gateways"][0]["id"], gateway.to_string());
        }
    }

    #[test]
    fn snapshots_expose_the_exact_connection_state_and_error_code() {
        let (_root, mut core, _device) = unlocked_core();
        let snapshot = |core: &mut BrowserCore| response(core, "snapshot", json!({}));
        assert_eq!(
            snapshot(&mut core)["connection"],
            json!({"state":"offline", "origin":"https://peppy.test", "errorCode":"connecting"})
        );

        for (context, expected) in [
            ("offline", json!({"state":"offline", "errorCode":"offline"})),
            ("revoked", json!({"state":"error", "errorCode":"revoked"})),
            (
                "key-mismatch",
                json!({"state":"error", "errorCode":"key-mismatch"}),
            ),
            ("error", json!({"state":"error", "errorCode":null})),
        ] {
            response(
                &mut core,
                "_worker_apply_server_context",
                json!({"connection":context,"devices":null,"capabilities":null}),
            );
            let connection = snapshot(&mut core)["connection"].clone();
            assert_eq!(connection["state"], expected["state"]);
            assert_eq!(connection["errorCode"], expected["errorCode"]);
        }
    }

    #[test]
    fn outbox_rejection_is_visible_only_on_a_connected_context() {
        let (_root, mut core, device) = unlocked_core();
        let connected = |rejected: Value| {
            let mut args = context(
                json!({"devices":[{"device_id":device,"role":"device","revoked":false}]}),
                json!({"capabilities":[]}),
            );
            args["outboxRejected"] = rejected;
            args
        };
        let snapshot =
            |core: &mut BrowserCore| response(core, "snapshot", json!({}))["connection"].clone();

        response(
            &mut core,
            "_worker_apply_server_context",
            connected(json!(true)),
        );
        assert_eq!(
            snapshot(&mut core),
            json!({"state":"connected", "origin":"https://peppy.test", "errorCode":"outbox-rejected"})
        );

        response(
            &mut core,
            "_worker_apply_server_context",
            connected(json!(false)),
        );
        assert_eq!(snapshot(&mut core)["errorCode"], json!(null));

        response(
            &mut core,
            "_worker_apply_server_context",
            connected(json!(true)),
        );
        response(
            &mut core,
            "_worker_apply_server_context",
            json!({"connection":"offline","devices":null,"capabilities":null,"outboxRejected":true}),
        );
        assert_eq!(snapshot(&mut core)["state"], "offline");
        assert_eq!(snapshot(&mut core)["errorCode"], "offline");

        response(
            &mut core,
            "_worker_apply_server_context",
            json!({"connection":"error","devices":null,"capabilities":null}),
        );
        assert_eq!(snapshot(&mut core)["errorCode"], json!(null));

        let rejected = error(&mut core, connected(json!("yes")));
        assert_eq!(rejected["code"], "invalid-request");
    }

    #[test]
    fn gateway_presence_is_unknown_until_a_verified_roster_and_survives_offline() {
        let (_root, mut core, device) = unlocked_core();
        assert_eq!(
            response(&mut core, "_worker_enrollment_gateway_presence", json!({})),
            json!({})
        );

        response(
            &mut core,
            "_worker_apply_server_context",
            context(
                json!({"devices":[{"device_id":device,"role":"device","revoked":false}]}),
                json!({"capabilities":[]}),
            ),
        );
        assert_eq!(
            response(&mut core, "_worker_enrollment_gateway_presence", json!({})),
            json!({"hasGateway":false})
        );

        let gateway = DeviceId::new();
        response(
            &mut core,
            "_worker_apply_server_context",
            context(
                json!({"devices":[
                    {"device_id":device,"role":"device","revoked":false},
                    {"device_id":gateway,"role":"gateway","revoked":false}
                ]}),
                json!({"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[]}}]}),
            ),
        );
        assert_eq!(
            response(&mut core, "_worker_enrollment_gateway_presence", json!({})),
            json!({"hasGateway":true})
        );
        response(
            &mut core,
            "_worker_apply_server_context",
            json!({"connection":"offline","devices":null,"capabilities":null}),
        );
        assert_eq!(
            response(&mut core, "_worker_enrollment_gateway_presence", json!({})),
            json!({"hasGateway":true})
        );

        let public: Value = serde_json::from_str(
            &core.dispatch(r#"{"command":"enrollment_gateway_presence","args":{}}"#),
        )
        .unwrap();
        assert_eq!(public["error"]["code"], "unknown-command");
        response(&mut core, "close", json!({}));
        assert_eq!(
            response(&mut core, "_worker_enrollment_gateway_presence", json!({})),
            json!({})
        );
    }
}
