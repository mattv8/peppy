use crate::validation::{MAX_STRING, body_text, https_url, node_id, relative_file, require, text};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use ts_rs::TS;

const MAX_NODES: usize = 2000;
const MAX_DEPTH: usize = 12;
const MAX_TREE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum Tone {
    Neutral,
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum Gap {
    #[serde(rename = "none")]
    NoGap,
    Small,
    Medium,
    Large,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum RowAlign {
    Start,
    Center,
    End,
    Between,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum ColumnAlign {
    Start,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum ButtonVariant {
    Primary,
    Secondary,
    Danger,
}

/// A plugin-produced UI tree. Run `validate_tree` before use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiTree {
    #[ts(type = "1")]
    pub version: u8,
    pub root: UiNode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type")]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub enum UiNode {
    #[serde(rename_all = "camelCase")]
    Stack {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        gap: Option<Gap>,
        children: Vec<UiNode>,
    },
    #[serde(rename_all = "camelCase")]
    Row {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        gap: Option<Gap>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        align: Option<RowAlign>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        wrap: Option<bool>,
        children: Vec<UiNode>,
    },
    #[serde(rename_all = "camelCase")]
    Heading {
        #[ts(type = "2 | 3")]
        level: u8,
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        tone: Option<Tone>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        muted: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        monospace: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    List {
        items: Vec<ListItem>,
    },
    #[serde(rename_all = "camelCase")]
    Table {
        columns: Vec<TableColumn>,
        rows: Vec<TableRow>,
    },
    #[serde(rename_all = "camelCase")]
    KeyValue {
        items: Vec<KeyValueItem>,
    },
    #[serde(rename_all = "camelCase")]
    Badge {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        tone: Option<Tone>,
    },
    #[serde(rename_all = "camelCase")]
    Button {
        id: String,
        label: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        variant: Option<ButtonVariant>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        disabled: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    Link {
        url: String,
        label: String,
    },
    #[serde(rename_all = "camelCase")]
    TextInput {
        id: String,
        label: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        value: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        placeholder: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        multiline: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        max_length: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    Select {
        id: String,
        label: String,
        options: Vec<SelectOption>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        value: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Switch {
        id: String,
        label: String,
        checked: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        description: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Form {
        id: String,
        submit_label: String,
        children: Vec<UiNode>,
    },
    Divider {},
    #[serde(rename_all = "camelCase")]
    Empty {
        title: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        text: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Image {
        src: String,
        alt: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        width: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        height: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListItemBadge {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tone: Option<Tone>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListItem {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub trailing: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub badge: Option<ListItemBadge>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub action_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TableColumn {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub align: Option<ColumnAlign>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TableRow {
    pub id: String,
    #[ts(type = "Record<string, string>")]
    pub cells: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeyValueItem {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
}

/// A form input value: text for `textInput`/`select`, a boolean for `switch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(untagged)]
pub enum InputValue {
    Text(String),
    Flag(bool),
}

/// Events the webview sends back for a plugin node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type")]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub enum UiEvent {
    #[serde(rename_all = "camelCase")]
    Click {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        item_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Change { id: String, value: InputValue },
    #[serde(rename_all = "camelCase")]
    Submit {
        id: String,
        #[ts(type = "Record<string, string | boolean>")]
        values: BTreeMap<String, InputValue>,
    },
}

/// Checks the tree limits in `contracts-plugins.md` §2: nodes, depth, serialized size, unique node
/// ids, no nested `form`, text rules and every per-field bound.
pub fn validate_tree(tree: &UiTree) -> Result<(), String> {
    require(tree.version == 1, "unsupported tree version")?;
    let size = serde_json::to_vec(tree)
        .map_err(|_| "tree cannot be serialized".to_owned())?
        .len();
    require(size <= MAX_TREE_BYTES, "tree exceeds 256 KiB")?;
    let mut walker = Walker::default();
    walker.node(&tree.root, 1, false)?;
    require(
        walker
            .action_lists
            .keys()
            .all(|action| !walker.ids.contains(action)),
        "list actionId equals a node id",
    )
}

#[derive(Default)]
struct Walker {
    nodes: usize,
    lists: usize,
    ids: HashSet<String>,
    /// Maps each list `actionId` to the one list that uses it.
    action_lists: HashMap<String, usize>,
}

impl Walker {
    fn children(&mut self, children: &[UiNode], depth: usize, in_form: bool) -> Result<(), String> {
        children
            .iter()
            .try_for_each(|child| self.node(child, depth + 1, in_form))
    }

    fn unique_id(&mut self, id: &str) -> Result<(), String> {
        require(node_id(id), "invalid node id")?;
        require(self.ids.insert(id.to_owned()), "duplicate node id")
    }

    fn node(&mut self, node: &UiNode, depth: usize, in_form: bool) -> Result<(), String> {
        self.nodes += 1;
        require(self.nodes <= MAX_NODES, "tree has too many nodes")?;
        require(depth <= MAX_DEPTH, "tree is nested too deeply")?;
        match node {
            UiNode::Stack { children, .. } | UiNode::Row { children, .. } => {
                self.children(children, depth, in_form)
            }
            UiNode::Heading { level, text } => {
                require(matches!(*level, 2 | 3), "heading level must be 2 or 3")?;
                require(body_text(text, 1, MAX_STRING), "invalid heading text")
            }
            UiNode::Text { text, .. } => require(body_text(text, 0, MAX_STRING), "invalid text"),
            UiNode::List { items } => {
                require(items.len() <= 500, "list has too many items")?;
                self.lists += 1;
                let list = self.lists;
                items.iter().try_for_each(|item| {
                    validate_list_item(item)?;
                    match &item.action_id {
                        Some(action) => {
                            let owner = self.action_lists.entry(action.clone()).or_insert(list);
                            require(*owner == list, "list actionId used by two lists")
                        }
                        None => Ok(()),
                    }
                })
            }
            UiNode::Table { columns, rows } => validate_table(columns, rows),
            UiNode::KeyValue { items } => {
                require(items.len() <= 100, "keyValue has too many items")?;
                require(
                    items
                        .iter()
                        .all(|item| text(&item.label, 1, 120) && text(&item.value, 0, MAX_STRING)),
                    "invalid keyValue item",
                )
            }
            UiNode::Badge { text, .. } => require(body_text(text, 1, 40), "invalid badge text"),
            UiNode::Button { id, label, .. } => {
                self.unique_id(id)?;
                require(text(label, 1, 40), "invalid button label")
            }
            UiNode::Link { url, label } => {
                require(
                    https_url(url, 2048),
                    "link must be https and at most 2,048 characters",
                )?;
                require(text(label, 1, 120), "invalid link label")
            }
            UiNode::TextInput {
                id,
                label,
                value,
                placeholder,
                max_length,
                ..
            } => {
                self.unique_id(id)?;
                require(text(label, 1, 120), "invalid textInput label")?;
                if let Some(value) = value {
                    require(body_text(value, 0, 10_000), "textInput value too long")?;
                }
                if let Some(placeholder) = placeholder {
                    require(text(placeholder, 0, 120), "invalid textInput placeholder")?;
                }
                if let Some(max_length) = max_length {
                    require(
                        (1..=10_000).contains(max_length),
                        "textInput maxLength out of range",
                    )?;
                }
                Ok(())
            }
            UiNode::Select {
                id,
                label,
                options,
                value,
            } => {
                self.unique_id(id)?;
                require(text(label, 1, 120), "invalid select label")?;
                require(
                    (1..=100).contains(&options.len()),
                    "select needs 1 to 100 options",
                )?;
                require(
                    options
                        .iter()
                        .all(|option| text(&option.value, 0, 120) && text(&option.label, 1, 120)),
                    "invalid select option",
                )?;
                let mut values = HashSet::new();
                for option in options {
                    require(
                        values.insert(option.value.as_str()),
                        "duplicate select option value",
                    )?;
                }
                if let Some(value) = value {
                    require(
                        values.contains(value.as_str()),
                        "select value is not an option",
                    )?;
                }
                Ok(())
            }
            UiNode::Switch {
                id,
                label,
                description,
                ..
            } => {
                self.unique_id(id)?;
                require(text(label, 1, 120), "invalid switch label")?;
                if let Some(description) = description {
                    require(text(description, 0, 280), "switch description too long")?;
                }
                Ok(())
            }
            UiNode::Form {
                id,
                submit_label,
                children,
            } => {
                require(!in_form, "form cannot be nested inside another form")?;
                self.unique_id(id)?;
                require(text(submit_label, 1, 40), "invalid form submitLabel")?;
                self.children(children, depth, true)
            }
            UiNode::Divider {} => Ok(()),
            UiNode::Empty { title, text: body } => {
                require(text(title, 1, 120), "invalid empty title")?;
                match body {
                    Some(body) => require(body_text(body, 0, MAX_STRING), "invalid empty text"),
                    None => Ok(()),
                }
            }
            UiNode::Image {
                src,
                alt,
                width,
                height,
            } => {
                require(
                    relative_file(src, &[".png", ".jpg", ".jpeg", ".webp"]),
                    "image src must be a package-relative png, jpg, jpeg or webp file",
                )?;
                require(text(alt, 0, 280), "image alt too long")?;
                for dimension in [width, height].into_iter().flatten() {
                    require(
                        (1..=640).contains(dimension),
                        "image dimension out of range",
                    )?;
                }
                Ok(())
            }
        }
    }
}

fn validate_list_item(item: &ListItem) -> Result<(), String> {
    require(text(&item.id, 1, 64), "invalid list item id")?;
    require(text(&item.title, 1, 120), "invalid list item title")?;
    if let Some(subtitle) = &item.subtitle {
        require(text(subtitle, 0, MAX_STRING), "list item subtitle too long")?;
    }
    if let Some(trailing) = &item.trailing {
        require(text(trailing, 0, 40), "list item trailing too long")?;
    }
    if let Some(badge) = &item.badge {
        require(body_text(&badge.text, 1, 40), "invalid list item badge")?;
    }
    if let Some(action_id) = &item.action_id {
        require(node_id(action_id), "invalid list item actionId")?;
    }
    Ok(())
}

fn validate_table(columns: &[TableColumn], rows: &[TableRow]) -> Result<(), String> {
    require(
        (1..=12).contains(&columns.len()),
        "table needs 1 to 12 columns",
    )?;
    let mut column_ids = HashSet::new();
    for column in columns {
        require(text(&column.id, 1, 32), "invalid table column id")?;
        require(text(&column.label, 1, 120), "invalid table column label")?;
        require(
            column_ids.insert(column.id.as_str()),
            "duplicate table column id",
        )?;
    }
    require(rows.len() <= 500, "table has too many rows")?;
    let mut row_ids = HashSet::new();
    for row in rows {
        require(text(&row.id, 1, 64), "invalid table row id")?;
        require(row_ids.insert(row.id.as_str()), "duplicate table row id")?;
        for (key, value) in &row.cells {
            require(
                column_ids.contains(key.as_str()),
                "table cell has no column",
            )?;
            require(text(value, 0, MAX_STRING), "table cell too long")?;
        }
    }
    Ok(())
}
