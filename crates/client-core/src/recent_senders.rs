use std::collections::{HashMap, HashSet};

use crate::{Client, ConversationId, Error, conversation_match};
use rusqlite::params;

const RECENT_SENDERS_SQL: &str = "SELECT json_extract(m.payload,'$.direction'),json_extract(m.payload,'$.sender_address') FROM messages m WHERE m.effective_conversation_id=?1 AND NOT EXISTS(SELECT 1 FROM send_cancellations c WHERE c.message_id=m.id AND c.state='confirmed') AND NOT EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id=m.id) ORDER BY m.sort_at_ms DESC,m.local_order DESC LIMIT 200";

/// Current members and their recent incoming activity, retaining roster address spellings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupMemberActivity {
    pub members: Vec<String>,
    pub recent_senders: Vec<String>,
}

fn canonical_members(members: &[String], region: &str) -> (Vec<String>, HashMap<String, usize>) {
    let mut by_canonical = HashMap::new();
    let mut unique_members = Vec::new();
    for member in members {
        if member.trim().is_empty() {
            continue;
        }
        let canonical = conversation_match::canonical_address(member, Some(region));
        if let std::collections::hash_map::Entry::Vacant(entry) = by_canonical.entry(canonical) {
            entry.insert(unique_members.len());
            unique_members.push(member.clone());
        }
    }
    (unique_members, by_canonical)
}

impl Client {
    /// Distinct members in input order, preserving the first spelling.
    pub fn distinct_group_members(&self, members: &[String]) -> Result<Vec<String>, Error> {
        let store = self.lock()?;
        let region = conversation_match::identity_region(&store.conn)?;
        Ok(canonical_members(members, &region).0)
    }

    pub fn group_member_activity(
        &self,
        conversation_id: ConversationId,
        members: &[String],
    ) -> Result<GroupMemberActivity, Error> {
        let store = self.lock()?;
        let region = conversation_match::identity_region(&store.conn)?;
        let (unique_members, by_canonical) = canonical_members(members, &region);
        let mut statement = store.conn.prepare(RECENT_SENDERS_SQL)?;
        let rows = statement.query_map(params![conversation_id.to_string()], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        })?;
        let mut canonical_cache = HashMap::new();
        let mut seen = HashSet::new();
        let mut recent_senders = Vec::new();
        for row in rows {
            let (direction, sender) = row?;
            let Some(sender) = sender.filter(|sender| !sender.trim().is_empty()) else {
                continue;
            };
            if direction.as_deref() != Some("incoming") {
                continue;
            }
            let canonical = canonical_cache
                .entry(sender.clone())
                .or_insert_with(|| conversation_match::canonical_address(&sender, Some(&region)));
            if let Some(&index) = by_canonical.get(canonical)
                && seen.insert(index)
            {
                recent_senders.push(unique_members[index].clone());
            }
        }
        Ok(GroupMemberActivity {
            members: unique_members,
            recent_senders,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::RECENT_SENDERS_SQL;
    use crate::{Client, ClientConfig, ConversationId, DatabaseKey, DeviceId, VaultId};
    use rusqlite::{StatementStatus, params};

    fn client() -> (tempfile::TempDir, Client) {
        let dir = tempfile::TempDir::new().unwrap();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("activity.db"),
                vault_id: VaultId::new(),
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[31; 32]).unwrap(),
        )
        .unwrap();
        (dir, client)
    }

    #[test]
    fn recent_senders_follow_visible_window_and_effective_identity() {
        let (_dir, client) = client();
        let conversation = ConversationId::new();
        let source = ConversationId::new();
        {
            let store = client.lock().unwrap();
            for (i, direction, sender) in [
                (1, "incoming", Some("other")),
                (2, "incoming", Some("+14155552671")),
                (3, "incoming", None),
                (4, "incoming", Some("  ")),
                (5, "incoming", Some("unknown")),
                (6, "outgoing", Some("other")),
                (7, "incoming", Some("(415) 555-2671")),
            ] {
                let payload = serde_json::json!({"direction":direction,"sender_address":sender});
                store.conn.execute(
                    "INSERT INTO messages(id,conversation_id,effective_conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES(?,?,?,?,?,?,0,10)",
                    params![format!("m{i}"), source.to_string(), conversation.to_string(), "device", i, payload.to_string()],
                ).unwrap();
            }
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,effective_conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES('m8',?,?,'device',8,?,0,10)",
                params![conversation.to_string(), source.to_string(), r#"{"direction":"incoming","sender_address":"elsewhere"}"#],
            ).unwrap();
        }
        let members = vec![
            "other".into(),
            "(415) 555-2671".into(),
            "+14155552671".into(),
            "elsewhere".into(),
            " ".into(),
        ];
        let activity = client
            .group_member_activity(conversation, &members)
            .unwrap();
        assert_eq!(
            activity.members,
            vec!["other", "(415) 555-2671", "elsewhere"]
        );
        assert_eq!(activity.recent_senders, vec!["(415) 555-2671", "other"]);
    }

    #[test]
    fn cancelled_rows_do_not_consume_the_window_but_outgoing_rows_do() {
        let (_dir, client) = client();
        let conversation = ConversationId::new();
        {
            let store = client.lock().unwrap();
            for i in 0..=201 {
                let direction = if i == 0 || i == 201 {
                    "incoming"
                } else {
                    "outgoing"
                };
                let sender = if i == 0 { "old" } else { "new" };
                let payload = serde_json::json!({"direction":direction,"sender_address":sender});
                store.conn.execute(
                    "INSERT INTO messages(id,conversation_id,effective_conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES(?,?,?,?,?,?,0,?)",
                    params![format!("m{i}"), conversation.to_string(), conversation.to_string(), "device", i, payload.to_string(), i],
                ).unwrap();
            }
            store.conn.execute("INSERT INTO send_cancellations(message_id,command_id,target_gateway_id,state) VALUES('m201','command','device','confirmed')", []).unwrap();
        }
        let members = vec!["old".into(), "new".into()];
        assert!(
            client
                .group_member_activity(conversation, &members)
                .unwrap()
                .recent_senders
                .is_empty()
        );
        {
            let store = client.lock().unwrap();
            store.conn.execute("INSERT INTO send_cancellations(message_id,command_id,target_gateway_id,state) VALUES('m200','command2','device','confirmed')", []).unwrap();
        }
        assert_eq!(
            client
                .group_member_activity(conversation, &members)
                .unwrap()
                .recent_senders,
            vec!["old"]
        );
    }

    #[test]
    fn recent_senders_use_contact_book_region() {
        let (_dir, client) = client();
        let conversation = ConversationId::new();
        {
            let store = client.lock().unwrap();
            store.conn.execute("INSERT INTO contact_books(id,owner_device_id,generation,state,body) VALUES('book','owner',1,'active','{\"region\":\"GB\"}')", []).unwrap();
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,effective_conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES('m',?,?, 'device',1,?,0,1)",
                params![conversation.to_string(), conversation.to_string(), r#"{"direction":"incoming","sender_address":"+442079460018"}"#],
            ).unwrap();
        }
        let activity = client
            .group_member_activity(conversation, &["020 7946 0018".into()])
            .unwrap();
        assert_eq!(activity.recent_senders, vec!["020 7946 0018"]);
        assert_eq!(
            client
                .distinct_group_members(&[
                    "02079460018".into(),
                    "+442079460018".into(),
                    "+442079460019".into(),
                ])
                .unwrap(),
            vec!["02079460018", "+442079460019"]
        );
    }

    #[test]
    fn recent_senders_query_uses_sort_index_with_bounded_work() {
        let (_dir, client) = client();
        let conversation = ConversationId::new();
        let store = client.lock().unwrap();
        for i in 0..4000 {
            store.conn.execute(
                "INSERT INTO messages(id,conversation_id,effective_conversation_id,source_device_id,source_sequence,payload,seen,sort_at_ms) VALUES(?,?,?,?,?,'{}',0,?)",
                params![format!("m{i}"), conversation.to_string(), conversation.to_string(), "device", i, i],
            ).unwrap();
        }
        let plan = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {RECENT_SENDERS_SQL}"))
            .unwrap()
            .query_map(params![conversation.to_string()], |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains("messages_effective_sort")
                || plan.contains("messages_conversation_summary_cover"),
            "{plan}"
        );
        let mut statement = store.conn.prepare(RECENT_SENDERS_SQL).unwrap();
        let rows = statement
            .query_map(params![conversation.to_string()], |_| Ok(()))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(rows.len(), 200);
        let steps = statement.get_status(StatementStatus::VmStep);
        assert!(steps < 10_000, "query used {steps} VM steps");
    }
}
