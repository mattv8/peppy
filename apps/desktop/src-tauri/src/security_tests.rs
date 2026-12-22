//! Regression tests for the DU security review (reports/DU-security-review.md).
use crate::{
    credentials::{parse_credential, tests::credential_json, tests::TOKEN},
    secure_store::{MemoryStore, SecretStore},
    session::Session,
    sync::{self, classify, next_backoff, Failure, MediaOutcome, STABLE_CONNECTION},
    tests::{fixture_at, gateway, input, noop, open, queued_since, routed, Fixture, PHRASE},
    AppState, PreparedPublicCopy,
};
use axum::{
    extract::{Path as AxumPath, Query},
    http::{HeaderMap, StatusCode, Uri},
    routing::{get, post},
    Json, Router,
};
use peppy_client_core::{
    Cursor, Envelope, IncomingSms, RawSnapshotRecord, SnapshotManifestEntry, SnapshotPurpose,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU16, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

const TOKEN2: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

struct CountingStore {
    inner: MemoryStore,
    gets: AtomicUsize,
}

impl SecretStore for CountingStore {
    fn get(
        &self,
        account: &str,
    ) -> crate::error::BridgeResult<Option<zeroize::Zeroizing<Vec<u8>>>> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get(account)
    }

    fn set(&self, account: &str, secret: &[u8]) -> crate::error::BridgeResult<()> {
        self.inner.set(account, secret)
    }
}

struct FailingStore;

impl SecretStore for FailingStore {
    fn get(
        &self,
        _account: &str,
    ) -> crate::error::BridgeResult<Option<zeroize::Zeroizing<Vec<u8>>>> {
        Err(crate::error::BridgeError::new(
            "secure-store-unavailable",
            "unavailable",
        ))
    }

    fn set(&self, _account: &str, _secret: &[u8]) -> crate::error::BridgeResult<()> {
        Err(crate::error::BridgeError::new(
            "secure-store-unavailable",
            "unavailable",
        ))
    }
}

#[tokio::test]
async fn cached_native_session_does_not_reread_the_store() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(CountingStore {
        inner: MemoryStore::default(),
        gets: AtomicUsize::new(0),
    });
    let vault = uuid::Uuid::new_v4().to_string();
    let device = uuid::Uuid::new_v4().to_string();
    let state = AppState::new(root.path().to_path_buf(), store.clone(), noop());
    crate::activate_import(
        &state,
        credential("http://127.0.0.1:9", &vault, &device, TOKEN),
    )
    .await
    .unwrap();
    let before = store.gets.load(Ordering::SeqCst);
    assert!(state.session().await.unwrap().is_some());
    assert_eq!(store.gets.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn snapshot_loading_propagates_secure_store_errors() {
    let root = tempfile::tempdir().unwrap();
    let binding = crate::credentials::Binding {
        origin: "https://example.test".into(),
        vault_id: uuid::Uuid::new_v4().to_string(),
        device_id: uuid::Uuid::new_v4().to_string(),
    };
    let state = AppState::new(root.path().to_path_buf(), Arc::new(FailingStore), noop());
    state
        .update_config(|config| {
            config.select_origin(&binding.origin);
            config.remember(&binding);
            config.active = Some(binding);
        })
        .unwrap();

    assert_eq!(
        crate::snapshot_session(&state)
            .await
            .err()
            .expect("expected store error")
            .code,
        "secure-store-unavailable"
    );
}

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{address}")
}

// ---- 1. Per-window app-command ACL -------------------------------------------------------

fn permission_entries(json: &str) -> Vec<Value> {
    let value: Value = serde_json::from_str(json).unwrap();
    value["permissions"].as_array().unwrap().clone()
}

// A capability entry is either a bare identifier or a scoped object carrying `identifier`
// and `allow`. Anything else fails closed: a malformed entry is never dropped from the ACL.
fn permission_id(entry: &Value) -> String {
    match entry {
        Value::String(id) => id.clone(),
        Value::Object(scoped) => scoped
            .get("identifier")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("scoped permission lacks a string identifier: {entry}"))
            .to_owned(),
        other => panic!("unsupported permission entry: {other}"),
    }
}

fn permissions(json: &str) -> HashSet<String> {
    permission_entries(json).iter().map(permission_id).collect()
}

#[test]
fn windows_can_listen_but_not_emit_tauri_events() {
    for json in [
        include_str!("../capabilities/default.json"),
        include_str!("../capabilities/composer.json"),
        include_str!("../capabilities/media.json"),
    ] {
        let grants = permissions(json);
        assert!(grants.contains("core:event:allow-listen"));
        assert!(grants.contains("core:event:allow-unlisten"));
        assert!(!grants.contains("core:event:default"));
        assert!(!grants.contains("core:event:allow-emit"));
        assert!(!grants.contains("core:event:allow-emit-to"));
    }
}

#[test]
fn main_window_has_exactly_the_privacy_opener() {
    let main_json = include_str!("../capabilities/default.json");
    let manifest: Value = serde_json::from_str(main_json).unwrap();
    assert_eq!(manifest["windows"], json!(["main"]));
    let openers: Vec<Value> = permission_entries(main_json)
        .into_iter()
        .filter(|entry| permission_id(entry).starts_with("opener:"))
        .collect();
    assert_eq!(
        openers,
        [json!({
            "identifier": "opener:allow-open-url",
            "allow": [{"url": "https://peppy.pro/privacy"}]
        })]
    );
    let composer_json = include_str!("../capabilities/composer.json");
    let composer_manifest: Value = serde_json::from_str(composer_json).unwrap();
    assert_eq!(composer_manifest["windows"], json!(["composer-*"]));
    let composer = permissions(composer_json);
    assert!(
        composer.iter().all(|id| !id.starts_with("opener:")),
        "composer windows must not open URLs"
    );
}

fn declared_commands() -> Vec<String> {
    let build = include_str!("../build.rs");
    let list = &build[build.find("const COMMANDS").unwrap()..build.find("];").unwrap()];
    list.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

fn registered_commands() -> Vec<String> {
    let registered = include_str!("lib.rs");
    let macro_start = registered.find("macro_rules! command_handler").unwrap();
    let macro_end = registered[macro_start..]
        .find("] };")
        .map(|end| macro_start + end)
        .unwrap();
    let invocation_start = registered.rfind("command_handler!(").unwrap();
    let invocation_end = registered[invocation_start..]
        .find(");")
        .map(|end| invocation_start + end)
        .unwrap();

    [
        &registered[macro_start..macro_end],
        &registered[invocation_start..invocation_end],
    ]
    .into_iter()
    .flat_map(|source| source.lines())
    .filter_map(|line| {
        let command = line.trim().strip_suffix(',')?;
        (!command.starts_with('$')).then(|| command.rsplit("::").next().unwrap().to_owned())
    })
    .collect()
}

fn allow(command: &str) -> String {
    format!("allow-{}", command.replace('_', "-"))
}

#[derive(Debug, PartialEq, Eq)]
enum CommandWindowRisk {
    Main,
    MainAndComposer,
    MainComposerAndMedia,
    Composer,
}

#[test]
fn raw_pasted_attachment_invoke_is_allowed_only_from_main_and_composer_windows() {
    let command = "prepare_pasted_attachment";
    let permission = allow(command);
    let main = permissions(include_str!("../capabilities/default.json"));
    let composer = permissions(include_str!("../capabilities/composer.json"));
    let media = permissions(include_str!("../capabilities/media.json"));

    assert_eq!(
        command_window_risk(command),
        CommandWindowRisk::MainAndComposer
    );
    assert!(main.contains(&permission));
    assert!(composer.contains(&permission));
    assert!(!media.contains(&permission));
}

/// Explicit window-risk registry. New commands default to main-only, the least-privileged window.
fn command_window_risk(command: &str) -> CommandWindowRisk {
    if [
        "media_page",
        "media_page_around",
        "media_page_newer",
        "open_media",
        "load_media",
        "close_media",
        "save_attachment",
        "copy_attachment_image",
    ]
    .contains(&command)
    {
        CommandWindowRisk::MainComposerAndMedia
    } else if ["close_composer", "close_head_panel", "open_media_viewer"].contains(&command) {
        CommandWindowRisk::Composer
    } else if ["resolve_draft_conflict", "acknowledge_draft_notice"].contains(&command) {
        // Their handlers resolve the draft's conversation and enforce the composer scope.
        CommandWindowRisk::MainAndComposer
    } else if command == "report_update_activity" || crate::COMPOSER_COMMANDS.contains(&command) {
        CommandWindowRisk::MainAndComposer
    } else {
        CommandWindowRisk::Main
    }
}

#[test]
fn command_risk_registry_classifies_every_declared_command_and_its_window_acl() {
    let main = permissions(include_str!("../capabilities/default.json"));
    let composer = permissions(include_str!("../capabilities/composer.json"));
    let media = permissions(include_str!("../capabilities/media.json"));

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities");
    for entry in std::fs::read_dir(dir).expect("read capabilities") {
        let path = entry.expect("capability entry").path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let text = std::fs::read_to_string(&path).expect("read capability");
            let value: Value = serde_json::from_str(&text).expect("parse capability");
            if value["windows"] != json!(["main"]) {
                for grant in permissions(&text) {
                    assert!(
                        !grant.contains('*') || grant.starts_with("core:"),
                        "{} grants wildcard {grant} outside main",
                        path.display()
                    );
                }
            }
        }
    }

    for command in declared_commands() {
        let permission = allow(&command);
        match command_window_risk(&command) {
            CommandWindowRisk::Main => {
                assert!(main.contains(&permission), "main lacks {command}");
                assert!(
                    !composer.contains(&permission),
                    "composer can call {command}"
                );
                assert!(!media.contains(&permission), "media can call {command}");
            }
            CommandWindowRisk::MainAndComposer => {
                assert!(main.contains(&permission), "main lacks {command}");
                assert!(composer.contains(&permission), "composer lacks {command}");
                assert!(!media.contains(&permission), "media can call {command}");
            }
            CommandWindowRisk::MainComposerAndMedia => {
                assert!(main.contains(&permission), "main lacks {command}");
                assert!(composer.contains(&permission), "composer lacks {command}");
                assert!(media.contains(&permission), "media lacks {command}");
            }
            CommandWindowRisk::Composer => {
                assert!(!main.contains(&permission), "main can call {command}");
                assert!(composer.contains(&permission), "composer lacks {command}");
                assert!(!media.contains(&permission), "media can call {command}");
            }
        }
    }
}

#[test]
fn app_acl_restricts_composer_windows_to_conversation_operations() {
    let commands = declared_commands();
    let registered = include_str!("lib.rs");
    let hosted = include_str!("hosted/mod.rs");
    let login_item = include_str!("login_item.rs");
    let purchases = include_str!("purchases.rs");
    let enrollment = include_str!("enrollment.rs");
    let computer_enrollment = include_str!("enrollment/computer.rs");
    let enrollment_owner = include_str!("enrollment/owner.rs");
    let enrollment_phone = include_str!("enrollment/phone.rs");
    let enrollment_promote = include_str!("enrollment/promote.rs");
    let enrollment_secrets = include_str!("enrollment/secrets.rs");
    let enrollment_view = include_str!("enrollment/view.rs");
    let commands_app_lock = include_str!("commands/app_lock.rs");
    let commands_compose = include_str!("commands/compose.rs");
    let commands_contacts = include_str!("commands/contacts.rs");
    let commands_media = include_str!("commands/media.rs");
    let mcp = include_str!("mcp.rs");
    let connectors = include_str!("connectors.rs");
    let history_search = include_str!("search_history.rs");
    let notification_activation = include_str!("notification_activation.rs");
    let notification_quick_reply = include_str!("notification_activation/quick_reply.rs");
    let live_typing = include_str!("live_typing.rs");
    let emoji_picker = include_str!("emoji_picker.rs");
    let diagnostics = include_str!("diagnostics.rs");
    let plugin_commands = include_str!("plugins/commands.rs");
    for command in &commands {
        assert!(
            registered.contains(&format!("enrollment::{command},"))
                || registered.contains(&format!("enrollment::computer::{command},"))
                || !command.starts_with("enrollment_"),
            "{command} is declared but not registered in generate_handler"
        );
        assert!(
            registered.contains(&format!("fn {command}("))
                || [
                    hosted,
                    login_item,
                    purchases,
                    enrollment,
                    computer_enrollment,
                    enrollment_owner,
                    enrollment_phone,
                    enrollment_promote,
                    enrollment_secrets,
                    enrollment_view,
                    commands_app_lock,
                    commands_compose,
                    commands_contacts,
                    commands_media,
                    mcp,
                    connectors,
                    history_search,
                    notification_activation,
                    notification_quick_reply,
                    live_typing,
                    emoji_picker,
                    diagnostics,
                    plugin_commands,
                ]
                .iter()
                .any(|source| {
                    source.contains(&format!("pub async fn {command}("))
                        || source.contains(&format!("pub fn {command}("))
                        || source.contains(&format!("pub(crate) async fn {command}("))
                        || source.contains(&format!("pub(crate) fn {command}("))
                }),
            "{command} declared in the app manifest but not defined"
        );
    }

    let composer = permissions(include_str!("../capabilities/composer.json"));
    let media = permissions(include_str!("../capabilities/media.json"));
    let main = permissions(include_str!("../capabilities/default.json"));
    for command in registered_commands() {
        assert!(
            commands.contains(&command),
            "{command} is registered but absent from the app manifest"
        );
        assert!(
            main.contains(&allow(&command))
                || composer.contains(&allow(&command))
                || media.contains(&allow(&command)),
            "{command} is registered but absent from every capability"
        );
    }
    assert!(commands.contains(&"load_history".to_owned()));
    assert!(registered.contains("fn load_history("));
    let handler = &registered[registered.find("tauri::generate_handler![").unwrap()..];
    assert!(handler.contains("\n        load_history,"));
    for command in [
        "peek_notification_activation",
        "ack_notification_activation",
    ] {
        assert!(commands.contains(&command.to_owned()));
        assert!(handler.contains(&format!("notification_activation::{command},")));
        assert!(main.contains(&allow(command)));
        assert!(!composer.contains(&allow(command)));
        assert!(!crate::COMPOSER_COMMANDS.contains(&command));
        let definition = notification_activation
            .split(&format!("pub async fn {command}("))
            .nth(1)
            .unwrap()
            .split("\n}")
            .next()
            .unwrap();
        assert!(definition.contains("window: tauri::WebviewWindow"));
        assert!(definition.contains("crate::require_main(window.label())?;"));
    }
    let main_manifest: Value =
        serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
    let composer_manifest: Value =
        serde_json::from_str(include_str!("../capabilities/composer.json")).unwrap();
    let media_manifest: Value =
        serde_json::from_str(include_str!("../capabilities/media.json")).unwrap();
    assert_eq!(main_manifest["windows"], json!(["main"]));
    assert_eq!(composer_manifest["windows"], json!(["composer-*"]));
    assert_eq!(media_manifest["windows"], json!(["media-*"]));
    assert!(crate::COMPOSER_COMMANDS.contains(&"load_history"));
    assert!(main.contains("allow-load-history"));
    assert!(composer.contains("allow-load-history"));
    assert!(composer.contains("allow-open-media-viewer"));
    assert!(!main.contains("allow-open-media-viewer"));
    assert!(!media.contains("allow-open-media-viewer"));
    assert!(!composer.contains("allow-load-message-window"));
    assert!(main.contains("allow-load-message-window"));
    assert!(!crate::COMPOSER_COMMANDS.contains(&"load_message_window"));
    for command in [
        "get_history_search",
        "start_history_search",
        "cancel_history_search",
    ] {
        assert!(commands.contains(&command.to_owned()));
        assert!(handler.contains(&format!("\n        search_history::{command},")));
        assert!(main.contains(&allow(command)));
        assert!(!composer.contains(&allow(command)));
    }
    for command in [
        "request_attachment_download",
        "media_page",
        "open_media",
        "load_media",
        "hydrate_media_preview",
        "copy_attachment_image",
        "close_media",
    ] {
        assert!(commands.contains(&command.to_owned()));
        assert!(handler.contains(&format!("\n        {command},")));
        assert!(crate::COMPOSER_COMMANDS.contains(&command));
        assert!(main.contains(&allow(command)));
        assert!(composer.contains(&allow(command)));
    }
    for command in [
        "mark_all_read",
        "set_conversation_pinned",
        "set_conversation_nickname",
        "request_sender_unblock",
        "set_conversation_folder",
        "set_conversation_tone",
    ] {
        assert!(commands.contains(&command.to_owned()));
        assert!(handler.contains(&format!("\n        {command},")));
        assert!(main.contains(&allow(command)));
        assert!(!composer.contains(&allow(command)));
    }
    for command in [
        "enrollment_begin_vault_request",
        "enrollment_vault_request_status",
        "enrollment_create_vault",
        "enrollment_rotate_phone",
        "enrollment_cancel_phone",
        "reveal_vault_secret",
        "enrollment_start_over",
    ] {
        assert!(registered.contains(&format!("enrollment::{command},")));
        assert!(commands.contains(&command.to_owned()));
        assert!(main.contains(&allow(command)));
    }
    let app_permissions = |set: &HashSet<String>| {
        set.iter()
            .filter(|p| !p.contains(':'))
            .cloned()
            .collect::<HashSet<_>>()
    };
    let expected: HashSet<String> = crate::COMPOSER_COMMANDS
        .iter()
        .map(|command| allow(command))
        .chain(std::iter::once("allow-report-update-activity".into()))
        .collect();
    assert!(expected.contains("allow-close-head-panel"));
    assert_eq!(app_permissions(&composer), expected);
    let expected_media: HashSet<String> = [
        "media_page",
        "media_page_around",
        "media_page_newer",
        "open_media",
        "load_media",
        "close_media",
        "save_attachment",
        "copy_attachment_image",
    ]
    .into_iter()
    .map(allow)
    .collect();
    assert_eq!(app_permissions(&media), expected_media);
    assert_eq!(
        media
            .iter()
            .filter(|permission| permission.contains(':'))
            .cloned()
            .collect::<HashSet<_>>(),
        HashSet::from([
            "core:event:allow-listen".into(),
            "core:event:allow-unlisten".into(),
            "core:window:allow-close".into(),
            "core:window:allow-start-dragging".into(),
        ])
    );
    for forbidden in [
        "publish_attachment",
        "load_state",
        "load_history",
        "save_draft",
        "begin_compose_intent",
        "end_compose_intent",
        "request_group_member_change",
        "dismiss_group_member_change",
        "request_group_name_change",
        "dismiss_group_name_change",
        "send_draft",
        "mark_seen",
        "pick_attachments",
        "open_composer",
        "close_composer",
        "close_head_panel",
        "open_media_viewer",
        "resolve_draft_conflict",
        "acknowledge_draft_notice",
    ] {
        assert!(
            !media.contains(&allow(forbidden)),
            "media can call {forbidden}"
        );
    }
    for main_only in [
        "configure_server",
        "unlock_sync",
        "publish_attachment",
        "discard_draft",
        "begin_compose_intent",
        "request_group_member_change",
        "dismiss_group_member_change",
        "request_group_name_change",
        "dismiss_group_name_change",
        "open_composer",
        "set_start_at_login",
        "startup_status",
        "set_open_in_background",
        "open_login_items",
        "get_notification_sound",
        "set_notification_sound",
        "get_notification_persistence",
        "set_notification_persistence",
        "popout_conversation",
        "hide_head",
        "mark_all_read",
        "get_history_search",
        "start_history_search",
        "cancel_history_search",
        "set_conversation_pinned",
        "set_conversation_nickname",
        "request_sender_unblock",
        "set_conversation_folder",
        "set_conversation_tone",
        "hosted_account",
        "hosted_sign_in",
        "hosted_sign_out",
        "hosted_open_billing",
        "hosted_provision",
        "hosted_delete_account",
        "hosted_deletion_status",
        "hosted_cancel_account_deletion",
        "purchase_options",
        "store_products",
        "store_purchase",
        "store_restore",
        "open_store_subscriptions",
        "open_play_subscriptions",
        "billing_summary",
        "check_for_updates",
        "restart_for_update",
        "set_automatic_updates",
        "defer_update",
    ] {
        assert!(
            !composer.contains(&allow(main_only)),
            "composer can call {main_only}"
        );
        assert!(main.contains(&allow(main_only)), "main lacks {main_only}");
    }
    for command in commands.iter().filter(|c| {
        **c != "close_composer" && **c != "close_head_panel" && **c != "open_media_viewer"
    }) {
        assert!(
            main.contains(&allow(command)),
            "main window cannot call {command}"
        );
    }
    for command in ["hosted_deletion_status", "hosted_cancel_account_deletion"] {
        assert!(!media.contains(&allow(command)), "media can call {command}");
    }
    // Composer windows cannot minimize/maximize the main shell either.
    assert!(!composer.contains("core:window:allow-minimize"));
    assert!(!main.contains("allow-close-head-panel"));
}

#[test]
fn device_management_commands_are_registered_for_the_main_window_only() {
    let commands = declared_commands();
    let registered = include_str!("lib.rs");
    let main = permissions(include_str!("../capabilities/default.json"));
    let composer = permissions(include_str!("../capabilities/composer.json"));
    for command in [
        "list_devices",
        "revoke_device",
        "rename_device",
        "request_contact_sync",
        "get_contact_sync_request",
    ] {
        assert!(
            commands.contains(&command.to_owned()),
            "{command} is not declared"
        );
        assert!(
            registered.contains(&format!("\n        {command},")),
            "{command} is not registered"
        );
        assert!(main.contains(&allow(command)), "main lacks {command}");
        assert!(
            !composer.contains(&allow(command)),
            "composer can call {command}"
        );
    }
}

#[test]
fn mcp_management_commands_are_main_window_only() {
    let commands = declared_commands();
    let registered = include_str!("lib.rs");
    let mcp = include_str!("mcp.rs");
    let main = permissions(include_str!("../capabilities/default.json"));
    let composer = permissions(include_str!("../capabilities/composer.json"));
    let media = permissions(include_str!("../capabilities/media.json"));

    for command in [
        "mcp_status",
        "mcp_enable",
        "mcp_grants",
        "mcp_revoke_grant",
        "webhooks_list",
        "webhook_create",
        "webhook_update",
        "webhook_delete",
        "webhook_reveal_secret",
        "webhook_rotate_secret",
        "webhook_test",
        "mcp_authorization",
        "mcp_approve_authorization",
        "mcp_deny_authorization",
    ] {
        assert!(
            commands.contains(&command.to_owned()),
            "{command} is not declared"
        );
        assert!(
            registered.contains(&format!("mcp::{command},")),
            "{command} is not registered"
        );
        assert!(main.contains(&allow(command)), "main lacks {command}");
        assert!(
            !composer.contains(&allow(command)),
            "composer can call {command}"
        );
        assert!(!media.contains(&allow(command)), "media can call {command}");
        let definition = mcp
            .split(&format!("pub async fn {command}("))
            .nth(1)
            .unwrap()
            .split("\n}")
            .next()
            .unwrap();
        assert!(definition.contains("crate::require_main(window.label())?;"));
    }
}

const CONNECTOR_COMMANDS: &[&str] = &[
    "connectors_status",
    "connector_enable",
    "connector_disable",
    "connector_login_start",
    "connector_login_input",
    "connector_login_cancel",
    "connector_login_steps",
    "connector_accounts",
    "connector_logout",
];

#[test]
fn connector_commands_are_declared_registered_and_main_window_only() {
    let commands = declared_commands();
    let registered = include_str!("lib.rs");
    let connectors = include_str!("connectors.rs");
    let main = permissions(include_str!("../capabilities/default.json"));
    let composer = permissions(include_str!("../capabilities/composer.json"));
    let media = permissions(include_str!("../capabilities/media.json"));

    for command in CONNECTOR_COMMANDS {
        assert!(
            commands.contains(&command.to_string()),
            "{command} is not declared"
        );
        assert!(
            registered.contains(&format!("connectors::{command},")),
            "{command} is not registered"
        );
        assert!(main.contains(&allow(command)), "main lacks {command}");
        assert!(
            !composer.contains(&allow(command)),
            "composer can call {command}"
        );
        assert!(!media.contains(&allow(command)), "media can call {command}");
        let definition = connectors
            .split(&format!("pub async fn {command}("))
            .nth(1)
            .unwrap_or_else(|| panic!("{command} has no definition"))
            .split("\n}")
            .next()
            .unwrap();
        assert!(
            definition.contains("crate::require_main(window.label())?;"),
            "{command} is not main-window gated"
        );
    }
}

#[test]
fn connector_commands_are_not_on_the_locked_allowlist() {
    let lib = include_str!("lib.rs");
    let start = lib
        .find("let allowed = matches!(")
        .expect("locked allowlist");
    let end = start + lib[start..].find(");").expect("allowlist end");
    let allowlist = &lib[start..end];
    for command in CONNECTOR_COMMANDS {
        assert!(
            !allowlist.contains(&format!("\"{command}\"")),
            "{command} is callable while locked"
        );
    }
}

#[test]
fn compose_intent_and_group_member_commands_require_unlocked_admitted_session() {
    let lib = include_str!("lib.rs");
    let compose = include_str!("commands/compose.rs");
    let start = lib.find("let allowed = matches!(").unwrap();
    let end = start + lib[start..].find(");").unwrap();
    let allowlist = &lib[start..end];
    for command in [
        "begin_compose_intent",
        "end_compose_intent",
        "request_group_member_change",
        "dismiss_group_member_change",
        "request_group_name_change",
        "dismiss_group_name_change",
    ] {
        assert!(!allowlist.contains(&format!("\"{command}\"")));
        let definition = compose
            .split(&format!("async fn {command}("))
            .nth(1)
            .unwrap()
            .split("\n}")
            .next()
            .unwrap();
        assert!(definition.contains("admit_update_operation(&state)?"));
        assert!(definition.contains("require_session_admitted(&operation)"));
    }
}

#[test]
fn group_name_and_nickname_commands_require_main_and_an_unlocked_admitted_session() {
    let lib = include_str!("lib.rs");
    let compose = include_str!("commands/compose.rs");
    let start = lib.find("let allowed = matches!(").unwrap();
    let end = start + lib[start..].find(");").unwrap();
    let allowlist = &lib[start..end];
    for (source, command) in [
        (compose, "request_group_name_change"),
        (compose, "dismiss_group_name_change"),
        (lib, "set_conversation_nickname"),
    ] {
        assert!(!allowlist.contains(&format!("\"{command}\"")));
        let definition = source
            .split(&format!("async fn {command}("))
            .nth(1)
            .unwrap()
            .split("\n}")
            .next()
            .unwrap();
        assert!(definition.contains("require_main(window.label())?"));
        assert!(definition.contains("admit_update_operation(&state)?"));
        assert!(definition.contains("require_session_admitted(&operation)"));
    }
}

#[test]
fn devices_revoke_refuses_the_connector_device() {
    let lib = include_str!("lib.rs");
    let definition = lib
        .split("async fn revoke_device(")
        .nth(1)
        .unwrap()
        .split("\n}")
        .next()
        .unwrap();
    let refusal = definition
        .find("connectors::refuse_connector_device(")
        .expect("revoke_device checks the connector device");
    let revoke = definition
        .find("devices::revoke(")
        .expect("revoke_device revokes");
    assert!(
        refusal < revoke,
        "the connector refusal must precede the revoke"
    );
}

#[test]
fn runtime_window_checks_back_the_acl() {
    assert!(crate::require_main("main").is_ok());
    assert_eq!(
        crate::require_main("composer-any").unwrap_err().code,
        "window-context"
    );
}

#[tokio::test]
async fn draft_notice_commands_enforce_the_composer_draft_conversation_scope() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let state = AppState::new(
        fixture.dir.path().to_path_buf(),
        Arc::new(MemoryStore::default()),
        noop(),
    );
    let own = session.client.recipientless_compose_draft().unwrap();
    let other = session.client.create_compose_draft(None).unwrap();
    let composer = format!("composer-{}", own.conversation_id);

    assert!(
        crate::require_draft_notice_window_scope(&state, "main", &session, own.draft_id,)
            .await
            .is_ok()
    );
    assert!(
        crate::require_draft_notice_window_scope(&state, &composer, &session, own.draft_id,)
            .await
            .is_ok()
    );
    for label in [&composer[..], "media-forged-0"] {
        let error =
            crate::require_draft_notice_window_scope(&state, label, &session, other.draft_id)
                .await
                .unwrap_err();
        assert_eq!(error.code, "window-context");
    }
}

#[test]
fn notification_persistence_commands_require_the_main_window_at_runtime() {
    let registered = include_str!("lib.rs");
    for command in [
        "get_notification_persistence",
        "set_notification_persistence",
    ] {
        let definition = registered
            .split(&format!("fn {command}("))
            .nth(1)
            .unwrap()
            .split("\n}")
            .next()
            .unwrap();
        assert!(definition.contains("window: tauri::WebviewWindow"));
        assert!(definition.contains("require_main(window.label())?;"));
    }
}

#[test]
fn dismiss_notifications_requires_the_main_window_and_an_admitted_session() {
    let definition = include_str!("lib.rs")
        .split("async fn dismiss_notifications(")
        .nth(1)
        .unwrap()
        .split("\n}")
        .next()
        .unwrap();
    assert!(definition.contains("window: tauri::WebviewWindow"));
    assert!(definition.contains("let operation = admit_update_operation(&state)?;"));
    assert!(definition.contains("require_main(window.label())?;"));
    assert!(definition.contains("state.require_session_admitted(&operation)"));
}

#[test]
fn mark_all_read_requires_a_visible_focused_main_window() {
    assert!(crate::require_mark_all_read_window("main", true, false, true).is_ok());
    assert_eq!(
        crate::require_mark_all_read_window("composer-any", true, false, true)
            .unwrap_err()
            .code,
        "window-context"
    );
    for (visible, minimized, focused) in [
        (false, false, true),
        (true, true, true),
        (true, false, false),
    ] {
        assert_eq!(
            crate::require_mark_all_read_window("main", visible, minimized, focused)
                .unwrap_err()
                .code,
            "window-not-visible"
        );
    }
}

#[test]
fn tray_mark_all_read_gate_is_fail_closed_and_ipc_keeps_its_guards() {
    let source = include_str!("lib.rs");
    let command = source
        .split("async fn mark_all_read(")
        .nth(1)
        .unwrap()
        .split("#[tauri::command]")
        .next()
        .unwrap();
    assert!(command.contains("require_mark_all_read_window("));
    assert!(command.contains("admit_update_operation(&state)"));
}

#[tokio::test]
async fn tray_execute_checks_lock_update_and_session_generation() {
    use crate::tray_mark_all_read::{execute, Outcome};
    let fixture = fixture_at("http://127.0.0.1:9");
    let state = AppState::new(
        fixture.dir.path().to_path_buf(),
        Arc::new(MemoryStore::default()),
        noop(),
    );
    let check = || Arc::new(|| true) as Arc<dyn Fn() -> bool + Send + Sync>;
    state
        .app_lock_storage_available
        .store(true, Ordering::Release);
    state.app_locked.store(false, Ordering::Release);
    state.app_lock_checking.store(true, Ordering::Release);
    assert!(matches!(
        execute(&state, "old", check()).await,
        Outcome::Locked
    ));
    state.app_lock_checking.store(false, Ordering::Release);
    state
        .app_lock_storage_available
        .store(false, Ordering::Release);
    assert!(matches!(
        execute(&state, "old", check()).await,
        Outcome::Locked
    ));
    state
        .app_lock_storage_available
        .store(true, Ordering::Release);
    state.app_locked.store(true, Ordering::Release);
    assert!(matches!(
        execute(&state, "old", check()).await,
        Outcome::Locked
    ));
    state.app_locked.store(false, Ordering::Release);
    assert!(matches!(
        execute(&state, "old", check()).await,
        Outcome::Locked
    ));
    let reservation = state.update_safety.reserve_now().unwrap();
    assert!(matches!(
        execute(&state, "old", check()).await,
        Outcome::Busy
    ));
    drop(reservation);

    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    crate::tests::unlock(&session, &fixture);
    let id = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550100".into(),
            body: "unread".into(),
            provider_message_id: Some("stale-tray".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    state
        .update_config(|config| {
            config.select_origin(&fixture.binding.origin);
            config.remember(&fixture.binding);
            config.active = Some(fixture.binding.clone());
        })
        .unwrap();
    *state.session.lock().await = Some(session.clone());
    assert!(matches!(
        execute(&state, "old", check()).await,
        Outcome::Stale
    ));
    assert_eq!(session.client.unread_count(id).unwrap(), 1);
}

#[test]
fn external_url_validation_accepts_only_safe_http_destinations() {
    for value in [
        "https://example.com/path",
        "http://localhost:8080",
        "www.example.com",
        "https://[::1]/",
    ] {
        assert!(crate::validate_external_url(value).is_ok(), "{value}");
    }
    for value in [
        "javascript:alert(1)",
        "https://user@example.com",
        "https://@example.com",
        "https://example.com\n",
        "https://exa\u{200b}mple.com",
        "https://example\\.com",
        "https://example.com:",
        "https://0x7f.0.0.1",
        "https://example.com\u{e0001}",
        "cursor://anysphere.cursor-deeplink/other",
        "cursor://anysphere.cursor-deeplink/mcp/install",
        "cursor://anysphere.cursor-deeplink/mcp/install?",
        "cursor://anysphere.cursor-deeplink/mcp/install? ",
        "cursor://evil/mcp/install?x",
        "cursor://user@anysphere.cursor-deeplink/mcp/install?x",
        "cursor://anysphere.cursor-deeplink:443/mcp/install?x",
        "cursor://anysphere.cursor-deeplink/mcp/install?x#frag",
        "vscode://anysphere.cursor-deeplink/mcp/install?x",
    ] {
        assert_eq!(
            crate::validate_external_url(value).unwrap_err().code,
            "invalid-request",
            "{value}"
        );
    }
}

#[test]
fn external_url_validation_accepts_cursor_mcp_install_deeplink() {
    assert!(crate::validate_external_url(
        "cursor://anysphere.cursor-deeplink/mcp/install?name=peppy&config=abc"
    )
    .is_ok());
}

#[test]
fn webview_navigation_allows_trusted_origins_with_any_route() {
    let dev_url = url::Url::parse("http://localhost:1420/base").unwrap();
    for value in [
        "tauri://localhost/index.html?window=composer&conversationId=abc",
        "tauri://localhost/reload/path?cache=2#message",
        "http://tauri.localhost/index.html?window=composer&conversationId=abc",
        "http://tauri.localhost/reload/path?cache=2#message",
    ] {
        assert!(
            crate::allows_app_navigation(&url::Url::parse(value).unwrap(), Some(&dev_url)),
            "{value}"
        );
    }
    if cfg!(debug_assertions) {
        for value in [
            "http://localhost:1420/index.html?window=composer&conversationId=abc",
            "http://localhost:1420/reload/path?cache=2#message",
        ] {
            assert!(
                crate::allows_app_navigation(&url::Url::parse(value).unwrap(), Some(&dev_url)),
                "{value}"
            );
        }
        let secure_dev_url = url::Url::parse("https://dev.peppy.test:4443/root").unwrap();
        assert!(crate::allows_app_navigation(
            &url::Url::parse("https://dev.peppy.test:4443/index.html?window=composer").unwrap(),
            Some(&secure_dev_url),
        ));
    }
}

#[test]
fn webview_navigation_denies_untrusted_origins_and_credentials() {
    let dev_url = url::Url::parse("http://localhost:1420").unwrap();
    for value in [
        "https://example.com",
        "http://tauri.localhost.evil.test/index.html",
        "http://localhost:1421/index.html",
        "http://user@tauri.localhost/index.html",
        "http://user@localhost:1420/index.html",
    ] {
        assert!(
            !crate::allows_app_navigation(&url::Url::parse(value).unwrap(), Some(&dev_url)),
            "{value}"
        );
    }
}

#[test]
fn app_acl_cannot_create_windows_or_webviews() {
    for manifest in [
        include_str!("../capabilities/default.json"),
        include_str!("../capabilities/composer.json"),
    ] {
        let granted = permissions(manifest);
        for denied in [
            "core:window:allow-create",
            "core:webview:allow-create",
            "core:webview:allow-create-webview",
            "core:webview:allow-create-webview-window",
        ] {
            assert!(!granted.contains(denied), "unexpected capability: {denied}");
        }
    }
}

#[tokio::test]
async fn search_index_ready_latch_prevents_reentry_and_notifies_only_on_transition() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let notifications = Arc::new(AtomicUsize::new(0));
    let notifier_count = notifications.clone();
    let session = Arc::new(
        crate::session::open_session(
            fixture.dir.path(),
            &fixture.store,
            &fixture.binding,
            &[],
            Arc::new(move || {
                notifier_count.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .unwrap(),
    );

    assert!(crate::claim_search_index_driver(&session));
    let action = crate::observe_search_index_state(
        &session,
        None,
        peppy_client_core::SearchIndexState::Ready,
    );
    let gate = crate::update_safety::SafetyGate::default();
    assert!(!crate::complete_search_index_batch(&session, gate.enter().unwrap(), action).await);
    session.index_driver_running.store(false, Ordering::Release);
    assert_eq!(notifications.load(Ordering::SeqCst), 0);
    assert!(!crate::claim_search_index_driver(&session));
    assert!(!crate::claim_search_index_driver(&session));

    let fixture = fixture_at("http://127.0.0.1:9");
    let notifications = Arc::new(AtomicUsize::new(0));
    let notifier_count = notifications.clone();
    let session = Arc::new(
        crate::session::open_session(
            fixture.dir.path(),
            &fixture.store,
            &fixture.binding,
            &[],
            Arc::new(move || {
                notifier_count.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .unwrap(),
    );
    assert_eq!(
        crate::observe_search_index_state(
            &session,
            None,
            peppy_client_core::SearchIndexState::Indexing,
        ),
        crate::SearchIndexDriverAction::Wait
    );
    // The transition state belongs to the session, so a transient worker restart cannot lose it.
    session.index_driver_running.store(false, Ordering::Release);
    assert!(crate::claim_search_index_driver(&session));
    let action = crate::observe_search_index_state(
        &session,
        None,
        peppy_client_core::SearchIndexState::Ready,
    );
    assert!(!crate::complete_search_index_batch(&session, gate.enter().unwrap(), action).await);
    assert_eq!(notifications.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn search_index_first_batch_ready_notifies_only_after_initial_indexing() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let notifications = Arc::new(AtomicUsize::new(0));
    let notifier_count = notifications.clone();
    let session = Arc::new(
        crate::session::open_session(
            fixture.dir.path(),
            &fixture.store,
            &fixture.binding,
            &[],
            Arc::new(move || {
                notifier_count.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .unwrap(),
    );
    let gate = crate::update_safety::SafetyGate::default();

    let action = crate::observe_search_index_state(
        &session,
        Some(peppy_client_core::SearchIndexState::Indexing),
        peppy_client_core::SearchIndexState::Ready,
    );
    assert!(!crate::complete_search_index_batch(&session, gate.enter().unwrap(), action).await);
    assert_eq!(notifications.load(Ordering::SeqCst), 1);

    let action = crate::observe_search_index_state(
        &session,
        None,
        peppy_client_core::SearchIndexState::Ready,
    );
    assert!(!crate::complete_search_index_batch(&session, gate.enter().unwrap(), action).await);
    assert_eq!(notifications.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn search_index_wait_releases_update_admission_and_honors_cancellation() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let gate = crate::update_safety::SafetyGate::default();
    let operation = gate.enter().unwrap();
    let waiting_session = session.clone();
    let waiter = tokio::spawn(async move {
        crate::complete_search_index_batch(
            &waiting_session,
            operation,
            crate::SearchIndexDriverAction::Wait,
        )
        .await
    });

    tokio::task::yield_now().await;
    let restart = gate
        .reserve_now()
        .expect("the completed batch must release update admission before its wait");
    drop(restart);
    session.cancel.cancel();
    assert!(
        !waiter.await.unwrap(),
        "cancellation must prevent the next batch"
    );
}

// ---- 2. Serialized import, token rotation and session cancellation -----------------------

fn credential(
    origin: &str,
    vault: &str,
    device: &str,
    token: &str,
) -> Arc<crate::credentials::ImportedCredential> {
    Arc::new(parse_credential(&credential_json(origin, vault, device, token)).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn token_rotation_replaces_and_cancels_the_session_and_keeps_the_key() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryStore::default());
    let state = AppState::new(root.path().to_path_buf(), store.clone(), noop());
    let (vault, device) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let origin = "http://127.0.0.1:9";
    // Two concurrent first imports of the same device serialize: one key, one session.
    let (a, b) = tokio::join!(
        crate::activate_import(&state, credential(origin, &vault, &device, TOKEN)),
        crate::activate_import(&state, credential(origin, &vault, &device, TOKEN)),
    );
    a.unwrap();
    b.unwrap();
    let first = state.session().await.unwrap().unwrap();
    let key = store
        .get(&first.binding.db_key_account())
        .unwrap()
        .unwrap()
        .to_vec();
    first
        .client
        .save_compose_draft(
            first.client.create_compose_draft(None).unwrap().draft_id,
            0,
            Default::default(),
        )
        .unwrap();

    let head_generation = state.head_generation.lock().unwrap().current();
    crate::activate_import(&state, credential(origin, &vault, &device, TOKEN2))
        .await
        .unwrap();
    assert_eq!(
        state.head_generation.lock().unwrap().current(),
        head_generation,
        "same-binding restart preserves head topology generation"
    );
    let second = state.session().await.unwrap().unwrap();
    assert!(
        !Arc::ptr_eq(&first, &second),
        "a rotated token gets a fresh session"
    );
    assert!(
        first.cancel.is_cancelled(),
        "the old session's networking is cancelled"
    );
    assert_eq!(second.api.bearer(), TOKEN2);
    assert_eq!(
        store
            .get(&second.binding.db_key_account())
            .unwrap()
            .unwrap()
            .to_vec(),
        key,
        "database key preserved"
    );
    assert_eq!(
        second.client.compose_drafts().unwrap().len(),
        1,
        "database still readable"
    );

    // Switching origin deactivates (and cancels) the session without deleting anything.
    state
        .update_config(|config| config.select_origin("https://other.test"))
        .unwrap();
    assert!(state.session().await.unwrap().is_none());
    assert!(second.cancel.is_cancelled());
    state
        .update_config(|config| config.select_origin(origin))
        .unwrap();
    let restored = state.session().await.unwrap().unwrap();
    assert_eq!(restored.binding, second.binding);
    assert_eq!(restored.client.compose_drafts().unwrap().len(), 1);
    // A credential for another origin is refused while this server is configured.
    let foreign = crate::activate_import(
        &state,
        credential(
            "https://elsewhere.test",
            &vault,
            &uuid::Uuid::new_v4().to_string(),
            TOKEN,
        ),
    )
    .await;
    assert_eq!(foreign.unwrap_err().code, "origin-binding");
    // The full import path refuses before any network request (otherwise this would be `offline`).
    let network_path = crate::verify_and_activate_test_credential(
        &state,
        credential(
            "https://elsewhere.invalid",
            &vault,
            &uuid::Uuid::new_v4().to_string(),
            TOKEN,
        ),
    )
    .await;
    assert_eq!(network_path.unwrap_err().code, "origin-binding");
    state.close_session().await;
    assert!(restored.cancel.is_cancelled());
}

// ---- 3. Impossible snapshot cuts are abandoned -------------------------------------------

async fn snapshot_mock(stale_reply: &'static str) -> (String, Arc<AtomicUsize>) {
    let stale_hits = Arc::new(AtomicUsize::new(0));
    let hits = stale_hits.clone();
    let router = Router::new()
        .route("/v1/snapshot", get(|| async { Json(json!({"snapshot_version":1,"high_water_cursor":"2","record_count":"2","max_page_size":200})) }))
        .route(
            "/v1/snapshot/records",
            get(move |Query(query): Query<HashMap<String, String>>| {
                let hits = hits.clone();
                async move {
                    if query.get("high_water").map(String::as_str) == Some("5") {
                        hits.fetch_add(1, Ordering::SeqCst);
                        return if stale_reply == "409" {
                            (StatusCode::CONFLICT, Json(json!({"code":"resync_required","reason":"cursor_ahead"})))
                        } else {
                            (StatusCode::OK, Json(json!({"high_water_cursor":"5","records":[],"next_after":null})))
                        };
                    }
                    let after: u64 = query.get("after").and_then(|a| a.parse().ok()).unwrap_or(0);
                    let records: Vec<Value> = (1..=2u64).filter(|c| *c > after).map(|c| json!({"cursor":c.to_string(),"envelope":{"malformed":c}})).collect();
                    (StatusCode::OK, Json(json!({"high_water_cursor":"2","records":records,"next_after":null})))
                }
            }),
        );
    (serve(router).await, stale_hits)
}

async fn stale_cut_is_restarted(stale_reply: &'static str) {
    let (origin, stale_hits) = snapshot_mock(stale_reply).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open(&f, &f.binding, &[]));
    session
        .client
        .unlock(&f.profile, &f.header, PHRASE)
        .unwrap();
    // A persisted, partially staged cut (H=5) that the server can no longer serve.
    let stale = session
        .client
        .begin_snapshot(Cursor(5), 5, SnapshotPurpose::Resync)
        .unwrap();
    let raw = |c: u64| RawSnapshotRecord {
        cursor: Cursor(c),
        envelope_json: format!("{{\"malformed\":{c}}}").into_bytes(),
    };
    session
        .client
        .append_snapshot_raw_page(stale.generation, &[raw(1), raw(2)])
        .unwrap();

    sync::snapshot_resync(&session).await.unwrap();
    assert_eq!(
        stale_hits.load(Ordering::SeqCst),
        1,
        "the impossible cut is tried once, then abandoned"
    );
    assert_eq!(
        *session.abandoned_snapshot.lock().unwrap(),
        Some(stale.generation)
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(2));
    assert_eq!(
        session.client.quarantined().unwrap().len(),
        2,
        "raw malformed records reach core quarantine"
    );
    assert!(!session.client.restore_guarded().unwrap());
    // A later resync never resumes the abandoned generation.
    sync::snapshot_resync(&session).await.unwrap();
    assert_eq!(stale_hits.load(Ordering::SeqCst), 1);
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_cut_rejected_by_server_is_abandoned_and_restarted() {
    stale_cut_is_restarted("409").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_cut_that_ends_early_is_abandoned_and_restarted() {
    stale_cut_is_restarted("empty").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_snapshot_downloads_reported_missing_records() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen_manifest = requests.clone();
    let seen_records = requests.clone();
    let router = Router::new()
        .route(
            "/v1/snapshot",
            get(|| async {
                Json(json!({
                    "snapshot_version": 1,
                    "high_water_cursor": "2",
                    "record_count": "2",
                    "manifest_supported": true,
                    "max_manifest_page_size": 5000,
                }))
            }),
        )
        .route(
            "/v1/snapshot/manifest",
            get(move |Query(query): Query<HashMap<String, String>>| {
                let seen = seen_manifest.clone();
                async move {
                    seen.lock().unwrap().push(format!(
                        "manifest after={} limit={}",
                        query["after"], query["limit"]
                    ));
                    Json(json!({
                        "entries": [
                            {"cursor":"1","digest":"0000000000000000000000000000000000000000000000000000000000000000","flags":0},
                            {"cursor":"2","digest":"0000000000000000000000000000000000000000000000000000000000000000","flags":0},
                        ],
                    }))
                }
            }),
        )
        .route(
            "/v1/snapshot/records",
            get(move |Query(query): Query<HashMap<String, String>>| {
                let seen = seen_records.clone();
                async move {
                    seen.lock().unwrap().push(format!(
                        "records after={} limit={}",
                        query["after"], query["limit"]
                    ));
                    Json(json!({
                        "records": [
                            {"cursor":"1","envelope":{"malformed":1}},
                            {"cursor":"2","envelope":{"malformed":2}},
                        ],
                    }))
                }
            }),
        );
    let origin = serve(router).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open(&f, &f.binding, &[]));
    session
        .client
        .unlock(&f.profile, &f.header, PHRASE)
        .unwrap();

    sync::snapshot_resync(&session).await.unwrap();

    assert_eq!(
        *requests.lock().unwrap(),
        ["manifest after=0 limit=5000", "records after=0 limit=2"]
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(2));
    assert!(session.client.snapshot_progress().unwrap().is_none());
    session.cancel.cancel();
}

/// A record the manifest mock holds: its cursor, the envelope it serves and its manifest digest.
#[derive(Clone)]
struct MockRecord {
    cursor: u64,
    envelope: Value,
    digest: String,
}

/// Answers one snapshot request: its request count from zero, the query and the mock's log.
type SnapshotReply = Arc<
    dyn Fn(usize, &HashMap<String, String>, &[MockRecord]) -> (StatusCode, Value) + Send + Sync,
>;

fn mock_records(envelopes: &[Envelope]) -> Vec<MockRecord> {
    envelopes
        .iter()
        .enumerate()
        .map(|(n, envelope)| MockRecord {
            cursor: n as u64 + 1,
            envelope: serde_json::to_value(envelope).unwrap(),
            digest: envelope
                .wire_digest()
                .unwrap()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        })
        .collect()
}

/// Envelopes this session's vault seals; each is captured and acknowledged so the outbox stays empty.
fn sealed_envelopes(session: &Session, count: usize) -> Vec<Envelope> {
    (0..count)
        .map(|n| {
            session
                .client
                .capture_incoming(IncomingSms {
                    conversation_id: None,
                    sender_address: "+15555550100".into(),
                    body: format!("resync {n}"),
                    provider_message_id: Some(format!("resync-{n}")),
                    imported: false,
                })
                .unwrap();
            let envelope = session.client.pending_outbox_batch(1).unwrap().remove(0);
            session.client.ack_outbox(envelope.envelope_id).unwrap();
            envelope
        })
        .collect()
}

fn open_unlocked(f: &Fixture) -> Session {
    let session = open(f, &f.binding, &[]);
    session
        .client
        .unlock(&f.profile, &f.header, PHRASE)
        .unwrap();
    session
}

/// The records of `log` after the query's `after` cursor, at most its `limit`, as a server pages them.
fn page_of<'a>(query: &HashMap<String, String>, log: &'a [MockRecord]) -> Vec<&'a MockRecord> {
    let after: u64 = query["after"].parse().unwrap();
    let limit: usize = query["limit"].parse().unwrap();
    log.iter()
        .filter(|record| record.cursor > after)
        .take(limit)
        .collect()
}

fn honest_manifest(
    _: usize,
    query: &HashMap<String, String>,
    log: &[MockRecord],
) -> (StatusCode, Value) {
    let entries: Vec<Value> = page_of(query, log)
        .into_iter()
        .map(|r| json!({"cursor": r.cursor.to_string(), "digest": r.digest, "flags": 0}))
        .collect();
    (StatusCode::OK, json!({"entries": entries}))
}

fn honest_records(
    _: usize,
    query: &HashMap<String, String>,
    log: &[MockRecord],
) -> (StatusCode, Value) {
    records_page(page_of(query, log))
}

fn records_page(records: Vec<&MockRecord>) -> (StatusCode, Value) {
    let records: Vec<Value> = records
        .into_iter()
        .map(|r| json!({"cursor": r.cursor.to_string(), "envelope": r.envelope}))
        .collect();
    (StatusCode::OK, json!({"records": records}))
}

fn not_found(_: usize, _: &HashMap<String, String>, _: &[MockRecord]) -> (StatusCode, Value) {
    (StatusCode::NOT_FOUND, json!({"code": "not_found"}))
}

fn conflict(_: usize, _: &HashMap<String, String>, _: &[MockRecord]) -> (StatusCode, Value) {
    (
        StatusCode::CONFLICT,
        json!({"code": "resync_required", "reason": "cursor_ahead"}),
    )
}

/// Serves the snapshot described by `log` (filled in once the session exists). `/v1/snapshot`
/// advertises the manifest when `advertised`. Manifest and records requests are answered by
/// `manifest` and `records`, each receiving its own request count from zero. Every request is
/// recorded as its path and query.
async fn resync_mock(
    log: Arc<Mutex<Vec<MockRecord>>>,
    advertised: bool,
    manifest: SnapshotReply,
    records: SnapshotReply,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (start_log, start_seen) = (log.clone(), requests.clone());
    let (manifest_log, manifest_seen) = (log.clone(), requests.clone());
    let (records_log, records_seen) = (log, requests.clone());
    let manifest_hits = Arc::new(AtomicUsize::new(0));
    let records_hits = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route(
            "/v1/snapshot",
            get(move |uri: Uri| {
                let (log, seen) = (start_log.clone(), start_seen.clone());
                async move {
                    seen.lock().unwrap().push(uri.to_string());
                    let log = log.lock().unwrap();
                    let mut start = json!({
                        "snapshot_version": 1,
                        "high_water_cursor": log.last().map_or(0, |r| r.cursor).to_string(),
                        "record_count": log.len().to_string(),
                    });
                    if advertised {
                        start["manifest_supported"] = json!(true);
                        start["max_manifest_page_size"] = json!(5000);
                    }
                    Json(start)
                }
            }),
        )
        .route(
            "/v1/snapshot/manifest",
            get(
                move |uri: Uri, Query(query): Query<HashMap<String, String>>| {
                    let (log, seen, hits, reply) = (
                        manifest_log.clone(),
                        manifest_seen.clone(),
                        manifest_hits.clone(),
                        manifest.clone(),
                    );
                    async move {
                        seen.lock().unwrap().push(uri.to_string());
                        let n = hits.fetch_add(1, Ordering::SeqCst);
                        let log = log.lock().unwrap().clone();
                        let (status, body) = reply(n, &query, &log);
                        (status, Json(body))
                    }
                },
            ),
        )
        .route(
            "/v1/snapshot/records",
            get(
                move |uri: Uri, Query(query): Query<HashMap<String, String>>| {
                    let (log, seen, hits, reply) = (
                        records_log.clone(),
                        records_seen.clone(),
                        records_hits.clone(),
                        records.clone(),
                    );
                    async move {
                        seen.lock().unwrap().push(uri.to_string());
                        let n = hits.fetch_add(1, Ordering::SeqCst);
                        let log = log.lock().unwrap().clone();
                        let (status, body) = reply(n, &query, &log);
                        (status, Json(body))
                    }
                },
            ),
        );
    (serve(router).await, requests)
}

/// A snapshot whose manifest and records are both answered honestly from the log.
async fn manifest_mock(
    log: Arc<Mutex<Vec<MockRecord>>>,
    advertised: bool,
    manifest: SnapshotReply,
) -> (String, Arc<Mutex<Vec<String>>>) {
    resync_mock(log, advertised, manifest, Arc::new(honest_records)).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_resync_downloads_only_the_records_the_journal_cannot_verify() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (origin, requests) = manifest_mock(log.clone(), true, Arc::new(honest_manifest)).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));
    let envelopes = sealed_envelopes(&session, 3);
    // Cursors 1 and 3 are journaled; cursor 2 is missing locally.
    session.client.ingest(&envelopes[0], Cursor(1)).unwrap();
    session.client.ingest(&envelopes[2], Cursor(3)).unwrap();
    *log.lock().unwrap() = mock_records(&envelopes);

    sync::snapshot_resync(&session).await.unwrap();

    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot",
            "/v1/snapshot/manifest?high_water=3&after=0&limit=5000",
            "/v1/snapshot/records?high_water=3&after=1&limit=1",
            "/v1/snapshot/manifest?high_water=3&after=2&limit=5000",
        ]
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(3));
    assert!(session.client.snapshot_progress().unwrap().is_none());
    assert!(session.client.quarantined().unwrap().is_empty());
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_resync_notifies_during_record_staging() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let notifications = Arc::new(AtomicUsize::new(0));
    let page_two_notifications = Arc::new(AtomicUsize::new(usize::MAX));
    let observed = page_two_notifications.clone();
    let counter = notifications.clone();
    let records: SnapshotReply = Arc::new(move |n, query, log| {
        if n == 1 {
            observed.store(counter.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        records_page(page_of(query, log).into_iter().take(1).collect())
    });
    let (origin, requests) = resync_mock(log.clone(), false, Arc::new(not_found), records).await;
    let f = fixture_at(&origin);
    let counter = notifications.clone();
    let session = Arc::new(
        crate::session::open_session(
            f.dir.path(),
            &f.store,
            &f.binding,
            &[],
            Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .unwrap(),
    );
    session
        .client
        .unlock(&f.profile, &f.header, PHRASE)
        .unwrap();
    crate::tests::finish_decoder_recovery(&session);
    *log.lock().unwrap() = mock_records(&sealed_envelopes(&session, 3));
    notifications.store(0, Ordering::SeqCst);

    sync::snapshot_resync(&session).await.unwrap();
    assert_eq!(requests.lock().unwrap().len(), 4, "three record pages");
    assert!(
        page_two_notifications.load(Ordering::SeqCst) > 0,
        "no refresh notification was sent before snapshot record page 2"
    );
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_without_manifest_support_keeps_the_full_import() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (origin, requests) = manifest_mock(log.clone(), false, Arc::new(not_found)).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));
    let envelopes = sealed_envelopes(&session, 3);
    *log.lock().unwrap() = mock_records(&envelopes);

    sync::snapshot_resync(&session).await.unwrap();

    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot",
            "/v1/snapshot/records?high_water=3&after=0&limit=200",
        ]
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(3));
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_resync_conflict_restarts_from_a_fresh_snapshot_start() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let reply: SnapshotReply = Arc::new(
        |n: usize, query: &HashMap<String, String>, log: &[MockRecord]| {
            if n == 0 {
                (
                    StatusCode::CONFLICT,
                    json!({"code": "resync_required", "reason": "cursor_ahead"}),
                )
            } else {
                honest_manifest(n, query, log)
            }
        },
    );
    let (origin, requests) = manifest_mock(log.clone(), true, reply).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));
    let envelopes = sealed_envelopes(&session, 2);
    *log.lock().unwrap() = mock_records(&envelopes);

    sync::snapshot_resync(&session).await.unwrap();

    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot",
            "/v1/snapshot/manifest?high_water=2&after=0&limit=5000",
            "/v1/snapshot",
            "/v1/snapshot/manifest?high_water=2&after=0&limit=5000",
            "/v1/snapshot/records?high_water=2&after=0&limit=2",
        ]
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(2));
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn undecodable_manifest_entries_fail_the_cut_without_publishing() {
    let cases = [
        (
            "non-hex digest",
            json!({"cursor": "1", "digest": format!("g{}", "0".repeat(63)), "flags": 0}),
        ),
        (
            "uppercase digest",
            json!({"cursor": "1", "digest": format!("A{}", "0".repeat(63)), "flags": 0}),
        ),
        (
            "short digest",
            json!({"cursor": "1", "digest": "0".repeat(62), "flags": 0}),
        ),
        (
            "flags 4",
            json!({"cursor": "1", "digest": "0".repeat(64), "flags": 4}),
        ),
        (
            "non-numeric cursor",
            json!({"cursor": "one", "digest": "0".repeat(64), "flags": 0}),
        ),
        (
            "signed cursor",
            json!({"cursor": "+1", "digest": "0".repeat(64), "flags": 0}),
        ),
    ];
    for (label, entry) in cases {
        let log = Arc::new(Mutex::new(Vec::new()));
        let page = json!({"entries": [entry]});
        let reply: SnapshotReply = Arc::new(
            move |_: usize, _: &HashMap<String, String>, _: &[MockRecord]| {
                (StatusCode::OK, page.clone())
            },
        );
        let (origin, requests) = manifest_mock(log.clone(), true, reply).await;
        let f = fixture_at(&origin);
        let session = Arc::new(open_unlocked(&f));
        let envelopes = sealed_envelopes(&session, 1);
        *log.lock().unwrap() = mock_records(&envelopes);

        let error = sync::snapshot_resync(&session).await.unwrap_err();

        assert_eq!(error.code, "resync-required", "{label}");
        assert!(
            requests
                .lock()
                .unwrap()
                .iter()
                .all(|r| !r.contains("/records")),
            "{label}: no record is downloaded"
        );
        assert_eq!(
            session.client.receive_cursor().unwrap(),
            Cursor(0),
            "{label}"
        );
        let staged = session
            .client
            .snapshot_progress()
            .unwrap()
            .expect("the cut stays staged, unpublished");
        assert_eq!(staged.received_records, 0, "{label}");
        session.cancel.cancel();
    }
}

/// Leaves a manifest generation (high water 3) with cursor 1 journaled and verified, the state a
/// session keeps when it closes in the middle of a manifest import.
fn stage_manifest_generation(session: &Session, envelopes: &[Envelope]) {
    session.client.ingest(&envelopes[0], Cursor(1)).unwrap();
    let progress = session
        .client
        .begin_snapshot_with_manifest(Cursor(3), 3, None)
        .unwrap();
    let entry = SnapshotManifestEntry {
        cursor: Cursor(1),
        digest: envelopes[0].wire_digest().unwrap(),
        has_compaction: false,
        has_origin_tag: false,
    };
    session
        .client
        .append_snapshot_manifest(progress.generation, &[entry])
        .unwrap();
}

/// Stages a manifest generation, closes that session and reopens the same vault. The returned
/// fixture owns the database directory and must outlive the session.
async fn resume_staged_manifest(
    manifest: SnapshotReply,
) -> (Fixture, Arc<Session>, Arc<Mutex<Vec<String>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (origin, requests) = manifest_mock(log.clone(), true, manifest).await;
    let f = fixture_at(&origin);
    let first = Arc::new(open_unlocked(&f));
    let envelopes = sealed_envelopes(&first, 3);
    *log.lock().unwrap() = mock_records(&envelopes);
    stage_manifest_generation(&first, &envelopes);
    first.cancel.cancel();
    drop(first);
    let session = Arc::new(open_unlocked(&f));
    (f, session, requests)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn staged_manifest_generation_resumes_from_its_last_cursor() {
    let (_fixture, session, requests) = resume_staged_manifest(Arc::new(honest_manifest)).await;

    sync::snapshot_resync(&session).await.unwrap();

    assert_eq!(
        *requests.lock().unwrap(),
        [
            // A resumed generation has no start response at hand: the core's page constant applies.
            "/v1/snapshot/manifest?high_water=3&after=1&limit=5000",
            "/v1/snapshot/records?high_water=3&after=1&limit=2",
        ]
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(3));
    assert!(session.client.snapshot_progress().unwrap().is_none());
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resumed_manifest_generation_that_meets_a_404_finishes_with_the_full_import() {
    let (_fixture, session, requests) = resume_staged_manifest(Arc::new(not_found)).await;

    sync::snapshot_resync(&session).await.unwrap();

    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot/manifest?high_water=3&after=1&limit=5000",
            "/v1/snapshot",
            "/v1/snapshot/records?high_water=3&after=0&limit=200",
        ]
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(3));
    assert!(session.client.snapshot_progress().unwrap().is_none());
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_manifest_page_with_nothing_missing_fails_each_attempt() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let reply: SnapshotReply =
        Arc::new(|_: usize, _: &HashMap<String, String>, _: &[MockRecord]| {
            (StatusCode::OK, json!({"entries": []}))
        });
    let (origin, requests) = manifest_mock(log.clone(), true, reply).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));
    let envelopes = sealed_envelopes(&session, 2);
    *log.lock().unwrap() = mock_records(&envelopes);

    let error = sync::snapshot_resync(&session).await.unwrap_err();

    assert_eq!(error.code, "resync-required");
    let manifest = "/v1/snapshot/manifest?high_water=2&after=0&limit=5000";
    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot",
            manifest,
            "/v1/snapshot",
            manifest,
            "/v1/snapshot",
            manifest,
        ],
        "three bounded attempts, each restarted from a fresh start, none downloads records"
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(0));
    session.cancel.cancel();
}

/// The session's cancel token, filled in once the session exists so a mock reply can cancel it.
type CancelHandle = Arc<Mutex<Option<tokio_util::sync::CancellationToken>>>;

fn cancel_session(handle: &CancelHandle) {
    if let Some(token) = handle.lock().unwrap().as_ref() {
        token.cancel();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_a_full_import_returns_without_finishing() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let cancel: CancelHandle = Arc::new(Mutex::new(None));
    let reply_cancel = cancel.clone();
    // One record per page; cancelled while serving the first page, which is still staged.
    let records: SnapshotReply = Arc::new(
        move |n: usize, query: &HashMap<String, String>, log: &[MockRecord]| {
            if n == 0 {
                cancel_session(&reply_cancel);
            }
            records_page(page_of(query, log).into_iter().take(1).collect())
        },
    );
    let (origin, requests) = resync_mock(log.clone(), false, Arc::new(not_found), records).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));
    *cancel.lock().unwrap() = Some(session.cancel.clone());
    let envelopes = sealed_envelopes(&session, 3);
    *log.lock().unwrap() = mock_records(&envelopes);

    sync::snapshot_resync(&session).await.unwrap();

    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot",
            "/v1/snapshot/records?high_water=3&after=0&limit=200",
        ],
        "no request follows the cancelled page"
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(0));
    let staged = session
        .client
        .snapshot_progress()
        .unwrap()
        .expect("the cut stays staged and resumable");
    assert_eq!(staged.received_records, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_a_manifest_import_returns_before_any_records_request() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let cancel: CancelHandle = Arc::new(Mutex::new(None));
    let reply_cancel = cancel.clone();
    let manifest: SnapshotReply = Arc::new(
        move |n: usize, query: &HashMap<String, String>, log: &[MockRecord]| {
            if n == 0 {
                cancel_session(&reply_cancel);
            }
            honest_manifest(n, query, log)
        },
    );
    let (origin, requests) = manifest_mock(log.clone(), true, manifest).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));
    *cancel.lock().unwrap() = Some(session.cancel.clone());
    let envelopes = sealed_envelopes(&session, 2);
    *log.lock().unwrap() = mock_records(&envelopes);

    sync::snapshot_resync(&session).await.unwrap();

    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot",
            "/v1/snapshot/manifest?high_water=2&after=0&limit=5000",
        ],
        "the missing run is not downloaded once cancelled"
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(0));
    let staged = session
        .client
        .snapshot_progress()
        .unwrap()
        .expect("the cut stays staged and resumable");
    assert_eq!(staged.received_records, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_fallback_to_the_full_import_does_not_spend_an_attempt() {
    let log = Arc::new(Mutex::new(Vec::new()));
    // The first two full-import pages are refused with a 409: each restarts the cut, and the
    // third attempt completes.
    let records: SnapshotReply = Arc::new(
        |n: usize, query: &HashMap<String, String>, log: &[MockRecord]| {
            if n < 2 {
                conflict(n, query, log)
            } else {
                honest_records(n, query, log)
            }
        },
    );
    let (origin, requests) = resync_mock(log.clone(), true, Arc::new(not_found), records).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));
    let envelopes = sealed_envelopes(&session, 3);
    *log.lock().unwrap() = mock_records(&envelopes);

    sync::snapshot_resync(&session).await.unwrap();

    let manifest = "/v1/snapshot/manifest?high_water=3&after=0&limit=5000";
    let records = "/v1/snapshot/records?high_water=3&after=0&limit=200";
    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot",
            manifest,
            "/v1/snapshot",
            records,
            "/v1/snapshot",
            records,
            "/v1/snapshot",
            records,
        ]
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(3));
    assert!(session.client.snapshot_progress().unwrap().is_none());
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn records_conflict_inside_a_manifest_cut_restarts_from_a_fresh_snapshot_start() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let records: SnapshotReply = Arc::new(
        |n: usize, query: &HashMap<String, String>, log: &[MockRecord]| {
            if n == 0 {
                conflict(n, query, log)
            } else {
                honest_records(n, query, log)
            }
        },
    );
    let (origin, requests) =
        resync_mock(log.clone(), true, Arc::new(honest_manifest), records).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));
    let envelopes = sealed_envelopes(&session, 2);
    *log.lock().unwrap() = mock_records(&envelopes);

    sync::snapshot_resync(&session).await.unwrap();

    let manifest = "/v1/snapshot/manifest?high_water=2&after=0&limit=5000";
    let records = "/v1/snapshot/records?high_water=2&after=0&limit=2";
    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot",
            manifest,
            records,
            "/v1/snapshot",
            manifest,
            records,
        ]
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(2));
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn records_beyond_the_requested_limit_are_authoritative_records_of_the_cut() {
    let log = Arc::new(Mutex::new(Vec::new()));
    // The manifest reports only the first two missing records; the records route ignores `limit`
    // and returns all three.
    let manifest: SnapshotReply = Arc::new(
        |_: usize, _: &HashMap<String, String>, log: &[MockRecord]| {
            let entries: Vec<Value> = log
                .iter()
                .take(2)
                .map(|r| json!({"cursor": r.cursor.to_string(), "digest": r.digest, "flags": 0}))
                .collect();
            (StatusCode::OK, json!({"entries": entries}))
        },
    );
    let records: SnapshotReply = Arc::new(
        |_: usize, _: &HashMap<String, String>, log: &[MockRecord]| {
            records_page(log.iter().collect())
        },
    );
    let (origin, requests) = resync_mock(log.clone(), true, manifest, records).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));
    let envelopes = sealed_envelopes(&session, 3);
    *log.lock().unwrap() = mock_records(&envelopes);

    sync::snapshot_resync(&session).await.unwrap();

    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot",
            "/v1/snapshot/manifest?high_water=3&after=0&limit=5000",
            "/v1/snapshot/records?high_water=3&after=0&limit=2",
        ]
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(3));
    assert!(session.client.snapshot_progress().unwrap().is_none());
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_page_beyond_the_core_entry_bound_fails_each_attempt() {
    // 5,001 entries exceed the core's manifest page bound: each attempt is refused and restarted.
    let log: Vec<MockRecord> = (1..=5001u64)
        .map(|cursor| MockRecord {
            cursor,
            envelope: Value::Null,
            digest: "0".repeat(64),
        })
        .collect();
    let log = Arc::new(Mutex::new(log));
    let manifest: SnapshotReply = Arc::new(
        |_: usize, _: &HashMap<String, String>, log: &[MockRecord]| {
            let entries: Vec<Value> = log
                .iter()
                .map(|r| json!({"cursor": r.cursor.to_string(), "digest": r.digest, "flags": 0}))
                .collect();
            (StatusCode::OK, json!({"entries": entries}))
        },
    );
    let (origin, requests) =
        resync_mock(log.clone(), true, manifest, Arc::new(honest_records)).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));

    let error = sync::snapshot_resync(&session).await.unwrap_err();

    assert_eq!(error.code, "resync-required");
    let manifest = "/v1/snapshot/manifest?high_water=5001&after=0&limit=5000";
    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot",
            manifest,
            "/v1/snapshot",
            manifest,
            "/v1/snapshot",
            manifest
        ],
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(0));
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn records_not_found_inside_a_manifest_cut_is_a_hard_error() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (origin, requests) = resync_mock(
        log.clone(),
        true,
        Arc::new(honest_manifest),
        Arc::new(not_found),
    )
    .await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));
    let envelopes = sealed_envelopes(&session, 2);
    *log.lock().unwrap() = mock_records(&envelopes);

    let error = sync::snapshot_resync(&session).await.unwrap_err();

    assert_ne!(error.code, "resync-required");
    assert_eq!(
        *requests.lock().unwrap(),
        [
            "/v1/snapshot",
            "/v1/snapshot/manifest?high_water=2&after=0&limit=5000",
            "/v1/snapshot/records?high_water=2&after=0&limit=2",
        ],
        "a records 404 neither restarts the cut nor falls back to the full import"
    );
    session.cancel.cancel();
}

// ---- 4. Media retry policy ----------------------------------------------------------------

#[test]
fn media_failures_are_classified() {
    use crate::net::NetError;
    let status = |status| Failure::Net(NetError::Status { status, code: None });
    assert_eq!(
        classify(&Failure::Net(NetError::Offline)),
        MediaOutcome::Fatal
    );
    assert_eq!(
        classify(&Failure::Net(NetError::Revoked)),
        MediaOutcome::Fatal
    );
    for transient in [408, 429, 500, 502, 503, 504] {
        assert_eq!(
            classify(&status(transient)),
            MediaOutcome::Retry,
            "{transient}"
        );
    }
    for permanent in [400, 403, 404, 413, 415, 422] {
        assert_eq!(
            classify(&status(permanent)),
            MediaOutcome::Permanent,
            "{permanent}"
        );
    }
    assert_eq!(
        classify(&Failure::Net(NetError::Invalid)),
        MediaOutcome::Permanent
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transient_media_errors_are_retried_and_not_cached() {
    let reply = Arc::new(AtomicU16::new(503));
    let reserves = Arc::new(AtomicUsize::new(0));
    let (r, n) = (reply.clone(), reserves.clone());
    let router = Router::new()
        .route(
            "/v1/attachments/reserve",
            post(move || {
                let (r, n) = (r.clone(), n.clone());
                async move {
                    n.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::from_u16(r.load(Ordering::SeqCst)).unwrap(),
                        Json(json!({"code":"busy"})),
                    )
                }
            }),
        )
        // The device's capability record is the first queued event (ADR A4); accept it so the outbox
        // reaches the attachment upload.
        .route("/v1/events", post(|| async { StatusCode::OK }));
    let origin = serve(router).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open(&f, &f.binding, &[]));
    session
        .client
        .unlock(&f.profile, &f.header, PHRASE)
        .unwrap();
    crate::attachment_retention::negotiate(&session)
        .await
        .unwrap();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    session.set_status(|s| {
        s.gateways = vec![gateway(&gateway_id, true, true)];
        s.gateways_known = true;
    });
    let png = f.dir.path().join("p.png");
    std::fs::write(&png, crate::media::tests::sample_png(8, 8)).unwrap();
    let picked = session.prepare_attachment(&png).unwrap();
    let mut draft = input("draft-new", "", "pic", &["+15555550100"], "0");
    draft.attachment_ids = vec![picked.id.clone()];
    let draft = session.save_draft(&draft).unwrap();
    assert!(
        session
            .send_draft(&routed(
                input(&draft.id, "", "", &[], &draft.revision),
                &gateway_id,
                "sim-1"
            ))
            .unwrap()
            .accepted
    );

    for status in [503, 429, 502] {
        reply.store(status, Ordering::SeqCst);
        sync::work_round(&session).await.unwrap();
        assert!(
            session.transfer_errors.lock().unwrap().is_empty(),
            "{status} must not be cached as permanent"
        );
        assert_eq!(
            session.status.lock().unwrap().work_error,
            Some("media-retry")
        );
        assert_eq!(session.client.pending_uploads().unwrap().len(), 1);
    }
    assert_eq!(reserves.load(Ordering::SeqCst), 3, "retried every round");
    reply.store(400, Ordering::SeqCst);
    sync::work_round(&session).await.unwrap();
    assert_eq!(
        session.transfer_errors.lock().unwrap().len(),
        1,
        "deterministic rejection is shown"
    );
    sync::work_round(&session).await.unwrap();
    assert_eq!(
        reserves.load(Ordering::SeqCst),
        4,
        "permanent failures are not hammered"
    );
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reserve_conflict_recovers_only_from_authenticated_duplicate_finalize_proof() {
    let finalized = Arc::new(AtomicUsize::new(0));
    let finalized_count = finalized.clone();
    let router = Router::new()
        .route(
            "/v1/attachments/reserve",
            post(|headers: HeaderMap| async move {
                assert_eq!(
                    headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok()),
                    Some(format!("Bearer {TOKEN}").as_str())
                );
                (
                    StatusCode::CONFLICT,
                    Json(json!({"code":"attachment_reservation_conflict"})),
                )
            }),
        )
        .route(
            "/v1/attachments/{id}/finalize",
            post(move |AxumPath(id): AxumPath<String>, headers: HeaderMap| {
                let finalized_count = finalized_count.clone();
                async move {
                    assert_eq!(
                        headers
                            .get("authorization")
                            .and_then(|value| value.to_str().ok()),
                        Some(format!("Bearer {TOKEN}").as_str())
                    );
                    finalized_count.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        Json(json!({"attachment_id":id,"duplicate":true})),
                    )
                }
            }),
        );
    let origin = serve(router).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open(&f, &f.binding, &[]));
    session
        .client
        .unlock(&f.profile, &f.header, PHRASE)
        .unwrap();
    let file = f.dir.path().join("expired-finalized.png");
    std::fs::write(&file, crate::media::tests::sample_png(8, 8)).unwrap();
    let attachment = session.prepare_attachment(&file).unwrap();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    session.set_status(|status| {
        status.gateways = vec![gateway(&gateway_id, true, true)];
        status.gateways_known = true;
    });
    let mut draft = input("draft-new", "", "upload", &["+15555550100"], "0");
    draft.attachment_ids = vec![attachment.id.clone()];
    let draft = session.save_draft(&draft).unwrap();
    session
        .send_draft(&routed(
            input(&draft.id, "", "", &[], &draft.revision),
            &gateway_id,
            "sim-1",
        ))
        .unwrap();
    let object = session.client.pending_uploads().unwrap().remove(0);

    assert!(sync::upload_one(&session, object).await.is_ok());

    assert_eq!(finalized.load(Ordering::SeqCst), 1);
    assert!(session.client.pending_uploads().unwrap().is_empty());
    assert!(session
        .client
        .attachment_info(attachment.id.parse().unwrap())
        .unwrap()
        .state
        .is_local());
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reserve_conflict_does_not_mark_upload_without_duplicate_finalize_proof() {
    let router = Router::new()
        .route(
            "/v1/attachments/reserve",
            post(|| async {
                (
                    StatusCode::CONFLICT,
                    Json(json!({"code":"attachment_reservation_conflict"})),
                )
            }),
        )
        .route(
            "/v1/attachments/{id}/finalize",
            post(|AxumPath(id): AxumPath<String>| async move {
                (
                    StatusCode::OK,
                    Json(json!({"attachment_id":id,"duplicate":false})),
                )
            }),
        );
    let origin = serve(router).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open(&f, &f.binding, &[]));
    session
        .client
        .unlock(&f.profile, &f.header, PHRASE)
        .unwrap();
    let file = f.dir.path().join("not-duplicate.png");
    std::fs::write(&file, crate::media::tests::sample_png(8, 8)).unwrap();
    let attachment = session.prepare_attachment(&file).unwrap();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    session.set_status(|status| {
        status.gateways = vec![gateway(&gateway_id, true, true)];
        status.gateways_known = true;
    });
    let mut draft = input("draft-new", "", "upload", &["+15555550100"], "0");
    draft.attachment_ids = vec![attachment.id];
    let draft = session.save_draft(&draft).unwrap();
    session
        .send_draft(&routed(
            input(&draft.id, "", "", &[], &draft.revision),
            &gateway_id,
            "sim-1",
        ))
        .unwrap();
    let object = session.client.pending_uploads().unwrap().remove(0);

    assert!(sync::upload_one(&session, object).await.is_err());
    assert_eq!(session.client.pending_uploads().unwrap().len(), 1);
    session.cancel.cancel();
}

// ---- 5. Wake separation and stable backoff ------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_requests_wake_only_the_worker() {
    use std::future::Future;

    let f = fixture_at("http://127.0.0.1:9");
    let session: Arc<Session> = Arc::new(open(&f, &f.binding, &[]));
    let mut live = std::pin::pin!(sync::pause_live(&session, Duration::from_secs(30)));
    let mut worker = std::pin::pin!(sync::pause_worker(&session, Duration::from_secs(30)));
    std::future::poll_fn(|cx| {
        assert!(live.as_mut().poll(cx).is_pending());
        assert!(worker.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    session.request_work();
    assert!(tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("worker woke"));
    std::future::poll_fn(|cx| {
        assert!(
            live.as_mut().poll(cx).is_pending(),
            "a reconnect wait must not consume the worker's wake-up"
        );
        std::task::Poll::Ready(())
    })
    .await;
    session.reconnect_wake.notify_one();
    assert!(tokio::time::timeout(Duration::from_secs(2), live)
        .await
        .unwrap());
    // Cancellation ends both waits with `false`.
    let waiter = session.clone();
    let cancelled =
        tokio::spawn(async move { sync::pause_worker(&waiter, Duration::from_secs(30)).await });
    session.cancel.cancel();
    assert!(!tokio::time::timeout(Duration::from_secs(2), cancelled)
        .await
        .unwrap()
        .unwrap());
}

#[test]
fn reconnect_backoff_resets_only_after_a_stable_connection() {
    let mut backoff = Duration::from_secs(1);
    for _ in 0..10 {
        backoff = next_backoff(backoff, false);
    }
    assert_eq!(
        backoff,
        Duration::from_secs(60),
        "flapping connections back off to the cap"
    );
    assert_eq!(next_backoff(backoff, false), Duration::from_secs(60));
    assert_eq!(next_backoff(backoff, true), Duration::from_secs(1));
    assert!(STABLE_CONNECTION >= Duration::from_secs(30));
}

// ---- 6. Public-copy confirmation names the image ------------------------------------------

#[test]
fn public_copy_confirmation_names_the_exposed_image() {
    let prepared = PreparedPublicCopy {
        bytes: vec![0; 3000],
        name: "holidayphoto.jpg".into(),
        width: 640,
        height: 480,
    };
    let prompt = crate::public_copy_prompt("holiday photo\u{0007}.jpg", &prepared);
    assert!(prompt.contains("\"holiday photo.jpg\""), "{prompt}");
    assert!(
        prompt.contains("holidayphoto.jpg")
            && prompt.contains("640×480")
            && prompt.contains("3 KiB")
    );
    assert!(prompt.contains("SEPARATE, server-readable"));
    assert!(!prompt.contains('/'), "no local path in the prompt");
}

// ---- 7. Failed sends never strand the UI on a stale revision ------------------------------

#[test]
fn refused_sends_keep_the_revision_and_results_report_it() {
    let f = fixture_at("http://127.0.0.1:9");
    let session = open(&f, &f.binding, &[]);
    session
        .client
        .unlock(&f.profile, &f.header, PHRASE)
        .unwrap();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    session.set_status(|s| {
        s.gateways = vec![gateway(&gateway_id, true, false)];
        s.gateways_known = true;
    });
    let draft = session
        .save_draft(&input(
            "draft-new",
            "",
            "hi",
            &["+15555550100", "+15555550101"],
            "0",
        ))
        .unwrap();
    let id = draft.id.parse().unwrap();
    // Two recipients require capability-v2 MMS: refusal preserves the draft revision.
    let error = session
        .send_draft(&routed(
            input(&draft.id, "", "", &[], &draft.revision),
            &gateway_id,
            "sim-1",
        ))
        .unwrap_err();
    assert_eq!(error.code, "mms-unsupported");
    assert_eq!(
        session
            .client
            .compose_draft(id)
            .unwrap()
            .unwrap()
            .revision
            .to_string(),
        draft.revision
    );
    // A stale send reports the current revision so the UI can continue.
    let stale = session
        .send_draft(&routed(
            input(&draft.id, "", "", &[], "1"),
            &gateway_id,
            "sim-1",
        ))
        .unwrap_err();
    assert_eq!(
        (stale.code, stale.current_revision),
        ("stale-draft", Some(draft.revision.parse::<u64>().unwrap()))
    );
    assert!(serde_json::to_string(&stale)
        .unwrap()
        .contains("\"currentRevision\""));
    // A successful send (route persisted + atomic send) reports the stored revision.
    let fixed = session
        .save_draft(&input(
            &draft.id,
            "",
            "hi",
            &["+15555550100"],
            &draft.revision,
        ))
        .unwrap();
    let sent = session
        .send_draft(&routed(
            input(&fixed.id, "", "", &[], &fixed.revision),
            &gateway_id,
            "sim-1",
        ))
        .unwrap();
    assert_eq!(
        sent.revision,
        Some(
            session
                .client
                .compose_draft(id)
                .unwrap()
                .unwrap()
                .revision
                .to_string()
        )
    );
}

// ---- 8. A composer cannot send another conversation's draft --------------------------------

#[test]
fn send_rejects_a_draft_from_another_conversation_without_mutation() {
    let f = fixture_at("http://127.0.0.1:9");
    let session = open(&f, &f.binding, &[]);
    session
        .client
        .unlock(&f.profile, &f.header, PHRASE)
        .unwrap();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    session.set_status(|s| {
        s.gateways = vec![gateway(&gateway_id, true, false)];
        s.gateways_known = true;
    });
    let before = session.client.pending_outbox().unwrap();
    let victim = session
        .save_draft(&input("draft-new", "", "secret", &["+15555550100"], "0"))
        .unwrap();
    let own = session
        .save_draft(&input("draft-new", "", "mine", &["+15555550101"], "0"))
        .unwrap();
    assert_ne!(victim.conversation_id, own.conversation_id);
    // A request that names `own` but carries the other draft must not mutate it.
    let forged = routed(
        input(&victim.id, &own.conversation_id, "", &[], &victim.revision),
        &gateway_id,
        "sim-1",
    );
    assert_eq!(
        session.send_draft(&forged).unwrap_err().code,
        "invalid-draft"
    );
    let stored = session
        .client
        .compose_draft(victim.id.parse().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.revision.to_string(),
        victim.revision,
        "no revision bump"
    );
    assert_eq!(stored.text, "secret");
    assert!(stored.route.is_none(), "route not persisted");
    assert!(
        queued_since(&session.client, &before).is_empty(),
        "nothing queued"
    );
    // The legitimate send for the matching conversation still works.
    let ok = routed(
        input(&own.id, &own.conversation_id, "", &[], &own.revision),
        &gateway_id,
        "sim-1",
    );
    assert!(session.send_draft(&ok).unwrap().accepted);
}

#[test]
fn mcp_oauth_redirect_validation_allows_only_vetted_callback_schemes() {
    for value in [
        "vscode://callback.example/oauth/callback",
        "vscode-insiders://callback.example/oauth/callback",
        "cursor://anysphere.cursor-retrieval/oauth/callback",
        "windsurf://callback.example/oauth/callback",
        "jetbrains://callback.example/oauth/callback",
    ] {
        assert!(
            crate::validate_mcp_oauth_redirect_url(value).is_ok(),
            "{value}"
        );
    }
    for value in [
        "myapp://callback.example/oauth/callback",
        "vscode:callback",
        "vscode://user@callback.example/oauth/callback",
        "vscode://callback.example/oauth/callback#fragment",
        "vscode://callback.example/path\\other",
    ] {
        assert_eq!(
            crate::validate_mcp_oauth_redirect_url(value)
                .unwrap_err()
                .code,
            "invalid-request",
            "{value}"
        );
    }
    assert_eq!(
        crate::validate_external_url("vscode://callback.example/oauth/callback")
            .unwrap_err()
            .code,
        "invalid-request"
    );
}

/// A too-large refusal of a records or manifest append inside a repair import must mark the refusal
/// window itself: the notice shows, the repair is only deferred, and no further repair import starts
/// inside the window.
async fn refused_append_marks_the_window_and_defers_the_repair(kind: crate::sync::AppendKind) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (origin, requests) = manifest_mock(log.clone(), true, Arc::new(honest_manifest)).await;
    let f = fixture_at(&origin);
    let session = Arc::new(open_unlocked(&f));
    *log.lock().unwrap() = mock_records(&sealed_envelopes(&session, 2));
    session.client.request_contact_repair().unwrap();
    *session.refuse_snapshot_append.lock().unwrap() = Some(kind);
    session.set_status(|status| status.live = true);

    // The optional repair is deferred, not failed: the caller's round keeps going.
    sync::repair_if_required(&session).await.unwrap();

    let view = session
        .snapshot(None, None, crate::head(), None, Default::default())
        .unwrap()
        .0;
    assert_eq!(view.connection.state, "connected");
    assert_eq!(view.connection.error_code, Some("snapshot-too-large"));

    // Inside the window the repair is not attempted again, so the server sees no further import reads.
    let before = requests.lock().unwrap().len();
    sync::repair_if_required(&session).await.unwrap();
    assert_eq!(requests.lock().unwrap().len(), before);
    session.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_records_page_marks_the_window_and_defers_the_repair() {
    refused_append_marks_the_window_and_defers_the_repair(crate::sync::AppendKind::Records).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_manifest_page_marks_the_window_and_defers_the_repair() {
    refused_append_marks_the_window_and_defers_the_repair(crate::sync::AppendKind::Manifest).await;
}

/// Every plugin bridge command, as `build.rs` declares it.
const PLUGIN_COMMANDS: [&str; 8] = [
    "plugins_list",
    "plugin_pick_package",
    "plugin_install",
    "plugin_set_enabled",
    "plugin_reload",
    "plugin_remove",
    "plugin_render",
    "plugin_action",
];

#[test]
fn plugin_commands_refuse_non_main_windows_before_touching_state() {
    let source = include_str!("plugins/commands.rs");
    for command in PLUGIN_COMMANDS {
        let signature = source
            .split(&format!("pub async fn {command}("))
            .nth(1)
            .unwrap_or_else(|| panic!("{command} is not a command in plugins/commands.rs"));
        let body = &signature[signature.find(") -> ").unwrap()..];
        let body = body.split("\n}\n").next().unwrap();
        let guard = body
            .find("crate::require_main(window.label())?;")
            .unwrap_or_else(|| panic!("{command} lacks the main-window guard"));
        let first_state = body.find("state").unwrap_or(usize::MAX);
        assert!(
            guard < first_state,
            "{command} touches state before the window guard"
        );
    }
}

#[test]
fn plugin_commands_are_declared_registered_and_main_window_only() {
    let commands = declared_commands();
    let registered = include_str!("lib.rs");
    let main = permissions(include_str!("../capabilities/default.json"));
    let composer = permissions(include_str!("../capabilities/composer.json"));
    let media = permissions(include_str!("../capabilities/media.json"));
    for command in PLUGIN_COMMANDS {
        assert!(
            commands.contains(&command.to_owned()),
            "{command} is not declared"
        );
        assert!(
            registered.contains(&format!("plugins::commands::{command},")),
            "{command} is not registered"
        );
        assert!(main.contains(&allow(command)), "main lacks {command}");
        assert!(
            !composer.contains(&allow(command)),
            "composer can call {command}"
        );
        assert!(!media.contains(&allow(command)), "media can call {command}");
    }
}

#[test]
fn plugin_commands_are_not_on_the_locked_allowlist() {
    let lib = include_str!("lib.rs");
    let start = lib
        .find("let allowed = matches!(")
        .expect("locked allowlist");
    let end = start + lib[start..].find(");").expect("allowlist end");
    let allowlist = &lib[start..end];
    for command in PLUGIN_COMMANDS {
        assert!(
            !allowlist.contains(&format!("\"{command}\"")),
            "{command} is callable while locked"
        );
    }
}

#[tokio::test]
async fn plugin_commands_are_refused_while_app_locked() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let state = AppState::new(
        fixture.dir.path().to_path_buf(),
        Arc::new(MemoryStore::default()),
        noop(),
    );
    state.app_locked.store(true, Ordering::Release);
    let error = crate::plugins::commands::admit(&state)
        .err()
        .expect("locked");
    assert_eq!(error.code, "app-locked");
    state.app_locked.store(false, Ordering::Release);
    assert!(crate::plugins::commands::admit(&state).is_ok());
}

#[test]
fn plugin_commands_are_unsupported_in_app_store_builds() {
    use crate::distribution::Distribution;
    use crate::plugins::commands::check_admission;
    let error = check_admission(false, Distribution::AppStore)
        .expect_err("App Store builds refuse plugins");
    assert_eq!(error.code, "unsupported");
    assert!(check_admission(false, Distribution::Direct).is_ok());
}

/// Plugin message values reach the host only as `PluginSafeMessage`, so a raw `PluginMessage` does
/// not type-check at the data-source boundary. The signatures are checked at compile time: a change
/// to either one fails to build here. See the doc comment on `PluginSafeMessage`.
#[test]
fn plugin_message_boundary_carries_only_the_redacting_newtype() {
    use crate::plugins::{PluginDataSource, PluginSafeMessage};
    use peppy_plugin_api::HostError;
    let _message: fn(&dyn PluginDataSource, &str, &str) -> Result<PluginSafeMessage, HostError> =
        |data, conversation, message| data.message(conversation, message);
}
