use peppy_plugin_api::*;
use std::{env, fs, path::Path};
use ts_rs::TS;

/// `Json` is referenced by `#[ts(type = "Json")]` fields and is not a Rust-generated declaration.
const JSON_DECLARATION: &str =
    "export type Json = null | boolean | number | string | Json[] | { [key in string]: Json };";

/// Adds `export` before the declaration's own `type` line, after any leading `/** ... */` doc
/// comments, so text inside a comment is never mistaken for the declaration.
fn export(declaration: String) -> String {
    let start = declaration_start(&declaration);
    if declaration[start..].starts_with("type ") {
        format!("{}export {}", &declaration[..start], &declaration[start..])
    } else {
        declaration
    }
}

/// Byte offset of the first line after any leading doc comments and whitespace.
fn declaration_start(declaration: &str) -> usize {
    let mut rest = declaration;
    while let Some(comment) = rest.trim_start().strip_prefix("/**") {
        let Some(end) = comment.find("*/") else {
            break;
        };
        rest = &comment[end + 2..];
    }
    declaration.len() - rest.trim_start().len()
}

fn contracts() -> String {
    let config = ts_rs::Config::new();
    let declarations = [
        SurfaceKind::decl(&config),
        SurfaceRef::decl(&config),
        HostErrorCode::decl(&config),
        HostError::decl(&config),
        ConversationSourceKind::decl(&config),
        ConversationSource::decl(&config),
        PluginConversation::decl(&config),
        MessageDirection::decl(&config),
        PluginAttachment::decl(&config),
        PluginMessage::decl(&config),
        PluginContactPhone::decl(&config),
        PluginContactEmail::decl(&config),
        PluginContact::decl(&config),
        MediaType::decl(&config),
        PluginMedia::decl(&config),
        ContextCurrentResult::decl(&config),
        ConversationsListArgs::decl(&config),
        ConversationsListResult::decl(&config),
        MessagesPageArgs::decl(&config),
        MessagesPageResult::decl(&config),
        ContactsSearchArgs::decl(&config),
        ContactsSearchResult::decl(&config),
        MediaReadArgs::decl(&config),
        StorageKeyArgs::decl(&config),
        StorageSetArgs::decl(&config),
        StorageValueResult::decl(&config),
        StorageKeysResult::decl(&config),
        // Keep the existing empty-object contract; ts-rs 12 changed its default key type.
        StorageEmptyResult::decl(&config).replace("Record<symbol, never>", "Record<string, never>"),
        FetchMethod::decl(&config),
        FetchRequest::decl(&config),
        FetchResponse::decl(&config),
        RuleSet::decl(&config),
        Rule::decl(&config),
        Trigger::decl(&config),
        Action::decl(&config),
        Condition::decl(&config),
        Weekday::decl(&config),
        RuleTransport::decl(&config),
        PhoneGateway::decl(&config),
        PhoneGatewaysResult::decl(&config),
        PhoneRulesGetArgs::decl(&config),
        PhoneRulesStatus::decl(&config),
        PhoneRulesGetResult::decl(&config),
        PhoneRulesSetArgs::decl(&config),
        PhoneRulesClearArgs::decl(&config),
        PhoneRulesWriteResult::decl(&config),
        PhoneMatchesPageArgs::decl(&config),
        PhoneMatch::decl(&config),
        PhoneMatchesPageResult::decl(&config),
        IconName::decl(&config),
        Permission::decl(&config),
        Contribution::decl(&config),
        ConversationTabContribution::decl(&config),
        SettingsContribution::decl(&config),
        Contributions::decl(&config),
        PluginManifest::decl(&config),
        Tone::decl(&config),
        Gap::decl(&config),
        RowAlign::decl(&config),
        ColumnAlign::decl(&config),
        ButtonVariant::decl(&config),
        UiTree::decl(&config),
        UiNode::decl(&config),
        ListItemBadge::decl(&config),
        ListItem::decl(&config),
        TableColumn::decl(&config),
        TableRow::decl(&config),
        KeyValueItem::decl(&config),
        SelectOption::decl(&config),
        InputValue::decl(&config),
        UiEvent::decl(&config),
        Theme::decl(&config),
        RenderContext::decl(&config),
        NoticeTone::decl(&config),
        AttachMediaType::decl(&config),
        ActionResult::decl(&config),
        StopReason::decl(&config),
        PluginErrorCode::decl(&config),
        PluginSurfaceRequest::decl(&config),
        PluginActionRequest::decl(&config),
        PluginRenderResult::decl(&config),
        PluginActionResult::decl(&config),
        PluginState::decl(&config),
        PermissionDelta::decl(&config),
        InstallWarning::decl(&config),
        InstallKind::decl(&config),
        InstallCurrent::decl(&config),
        InstallLink::decl(&config),
        InstallPreview::decl(&config),
        PluginSource::decl(&config),
        PluginUpdate::decl(&config),
        PluginSummary::decl(&config),
    ];
    let body: Vec<String> = declarations.into_iter().map(export).collect();
    format!(
        "// Generated by ts-rs; do not edit.\n\n{JSON_DECLARATION}\n\n{}\n",
        body.join("\n")
    )
}

fn main() {
    let check = env::args().skip(1).any(|arg| arg == "--check");
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("packages/generated/src/plugins.ts");
    let expected = contracts();
    if check {
        assert_eq!(
            fs::read_to_string(&path).unwrap_or_default(),
            expected,
            "generated plugin contracts are stale; rerun generate-plugin-contracts"
        );
    } else {
        fs::write(path, expected).expect("write generated plugin contracts");
    }
}
