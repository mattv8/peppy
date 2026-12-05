use crate::validation::{MAX_STRING, contrib_id, origin, relative_file, require, text};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "kebab-case")]
pub enum IconName {
    Puzzle,
    Inbox,
    MessageCircle,
    FileText,
    Languages,
    Sparkles,
    Bookmark,
    Star,
    Tag,
    Calendar,
    Clock,
    Search,
    List,
    Bell,
    User,
    Users,
    Phone,
    Link,
    Image,
    NotebookPen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub enum Permission {
    #[serde(rename = "conversations:list")]
    ConversationsList,
    #[serde(rename = "messages:read:open")]
    MessagesReadOpen,
    #[serde(rename = "messages:read:all")]
    MessagesReadAll,
    #[serde(rename = "contacts:read")]
    ContactsRead,
    #[serde(rename = "media:read")]
    MediaRead,
    #[serde(rename = "storage")]
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Contribution {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub icon: Option<IconName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConversationTabContribution {
    pub id: String,
    pub title: String,
    #[serde(
        default,
        deserialize_with = "deserialize_networks",
        skip_serializing_if = "Option::is_none"
    )]
    #[ts(optional)]
    pub networks: Option<Vec<String>>,
}

fn deserialize_networks<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsContribution {
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Contributions {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub views: Option<Vec<Contribution>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub conversation_tabs: Option<Vec<ConversationTabContribution>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message_actions: Option<Vec<Contribution>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub composer_actions: Option<Vec<Contribution>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub settings: Option<SettingsContribution>,
}

/// Parsed `peppy-plugin.json`. Run `validate_manifest` before use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[ts(type = "1")]
    pub api_version: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub homepage: Option<String>,
    pub main: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub icon: Option<String>,
    pub permissions: Vec<Permission>,
    pub origins: Vec<String>,
    pub contributes: Contributions,
}

/// Reverse-DNS id: at least two labels, 3–100 characters, each label `^[a-z0-9]([a-z0-9-]*[a-z0-9])?$`.
fn plugin_id(id: &str) -> bool {
    let labels: Vec<&str> = id.split('.').collect();
    text(id, 3, 100)
        && labels.len() >= 2
        && labels.iter().all(|label| {
            let bytes = label.as_bytes();
            !bytes.is_empty()
                && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
                && (bytes[bytes.len() - 1].is_ascii_lowercase()
                    || bytes[bytes.len() - 1].is_ascii_digit())
                && bytes
                    .iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        })
}

fn validate_contribution_list(
    items: &[Contribution],
    max_count: usize,
    max_title: usize,
) -> Result<(), String> {
    require(items.len() <= max_count, "too many contributions")?;
    let mut ids = HashSet::new();
    for item in items {
        require(contrib_id(&item.id), "invalid contribution id")?;
        require(
            text(&item.title, 1, max_title),
            "invalid contribution title",
        )?;
        require(ids.insert(item.id.as_str()), "duplicate contribution id")?;
    }
    Ok(())
}

/// Checks every manifest limit in spec §4 and `contracts-plugins.md` §1.
pub fn validate_manifest(manifest: &PluginManifest) -> Result<(), String> {
    require(plugin_id(&manifest.id), "invalid plugin id")?;
    require(text(&manifest.name, 1, 48), "invalid plugin name")?;
    require(text(&manifest.version, 1, MAX_STRING), "invalid version")?;
    require(
        semver::Version::parse(&manifest.version).is_ok_and(|v| v.build.is_empty()),
        "version must be semver without build metadata",
    )?;
    require(manifest.api_version == 1, "unsupported apiVersion")?;
    if let Some(description) = &manifest.description {
        require(text(description, 0, 280), "description too long")?;
    }
    if let Some(author) = &manifest.author {
        require(text(author, 0, 80), "author too long")?;
    }
    if let Some(homepage) = &manifest.homepage {
        require(
            text(homepage, 1, 200)
                && url::Url::parse(homepage)
                    .is_ok_and(|url| url.scheme() == "https" && url.host().is_some()),
            "homepage must be an https URL of at most 200 characters",
        )?;
    }
    require(
        relative_file(&manifest.main, &[".js"]),
        "main must be a package-relative .js file",
    )?;
    if let Some(icon) = &manifest.icon {
        require(
            relative_file(icon, &[".png", ".jpg", ".jpeg", ".webp"]),
            "icon must be a package-relative png, jpg, jpeg or webp file",
        )?;
    }
    let unique_permissions: HashSet<_> = manifest.permissions.iter().collect();
    require(
        unique_permissions.len() == manifest.permissions.len(),
        "duplicate permission",
    )?;
    require(manifest.origins.len() <= 8, "too many origins")?;
    require(
        manifest.origins.iter().all(|value| origin(value)),
        "invalid origin",
    )?;

    let contributes = &manifest.contributes;
    let mut total = 0;
    if let Some(views) = &contributes.views {
        validate_contribution_list(views, 3, 32)?;
        total += views.len();
    }
    if let Some(tabs) = &contributes.conversation_tabs {
        require(tabs.len() <= 3, "too many conversation tabs")?;
        let mut ids = HashSet::new();
        for tab in tabs {
            require(contrib_id(&tab.id), "invalid conversation tab id")?;
            require(text(&tab.title, 1, 24), "invalid conversation tab title")?;
            require(ids.insert(tab.id.as_str()), "duplicate conversation tab id")?;
            if let Some(networks) = &tab.networks {
                require((1..=8).contains(&networks.len()), "invalid network count")?;
                let mut unique = HashSet::new();
                for network in networks {
                    require(contrib_id(network), "invalid network id")?;
                    require(unique.insert(network), "duplicate network id")?;
                }
            }
        }
        total += tabs.len();
    }
    if let Some(actions) = &contributes.message_actions {
        validate_contribution_list(actions, 5, 40)?;
        total += actions.len();
    }
    if let Some(actions) = &contributes.composer_actions {
        validate_contribution_list(actions, 5, 40)?;
        total += actions.len();
    }
    if let Some(settings) = &contributes.settings {
        require(text(&settings.title, 1, 48), "invalid settings title")?;
        total += 1;
    }
    require(total > 0, "manifest contributes nothing")
}
