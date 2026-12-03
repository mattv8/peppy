use std::collections::HashSet;

pub(crate) struct GroupMember {
    pub address: String,
    pub display_name: String,
}

pub(crate) fn clean(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .filter(|c| !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn ellipsize(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_owned();
    }
    let mut prefix: String = value.chars().take(limit - 1).collect();
    while prefix.ends_with(|c: char| {
        c.is_whitespace() || matches!(c, ',' | '-' | '–' | '\u{200c}' | '\u{200d}')
    }) {
        prefix.pop();
    }
    prefix.push('…');
    prefix
}

pub(crate) fn has_group_name(name: Option<&str>) -> bool {
    name.is_some_and(|name| !clean(name).is_empty())
}

pub(crate) fn base_label(value: &str) -> String {
    let cleaned = clean(value);
    if cleaned.is_empty() {
        "conversation".into()
    } else {
        ellipsize(&cleaned, 72)
    }
}

pub(crate) fn group_label(
    name: Option<&str>,
    members: &[GroupMember],
    recent_senders: &[String],
) -> String {
    if has_group_name(name) {
        return ellipsize(&clean(name.unwrap_or_default()), 60);
    }

    let mut seen = HashSet::new();
    let members: Vec<_> = members
        .iter()
        .filter(|member| !member.address.trim().is_empty() && seen.insert(member.address.as_str()))
        .collect();
    let display_name = |member: &GroupMember| {
        let name = clean(&member.display_name);
        if name.is_empty() {
            clean(&member.address)
        } else {
            name
        }
    };
    let mut selected = Vec::new();
    for address in recent_senders {
        if let Some(member) = members.iter().find(|member| member.address == *address) {
            if !selected
                .iter()
                .any(|item: &&GroupMember| item.address == member.address)
            {
                selected.push(*member);
            }
        }
        if selected.len() == 2 {
            break;
        }
    }
    let mut remaining: Vec<_> = members
        .iter()
        .copied()
        .filter(|member| !selected.iter().any(|item| item.address == member.address))
        .collect();
    remaining.sort_by(|a, b| {
        display_name(a)
            .to_lowercase()
            .cmp(&display_name(b).to_lowercase())
            .then_with(|| a.address.cmp(&b.address))
    });
    selected.extend(remaining.into_iter().take(2 - selected.len()));
    if selected.is_empty() {
        return "conversation".into();
    }
    let mut label = selected
        .iter()
        .map(|member| ellipsize(&display_name(member), 24))
        .collect::<Vec<_>>()
        .join(", ");
    let others = members.len() - selected.len();
    if others > 0 {
        label.push_str(&format!(
            " (and {others} {})",
            if others == 1 { "other" } else { "others" }
        ));
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(address: &str, display_name: &str) -> GroupMember {
        GroupMember {
            address: address.into(),
            display_name: display_name.into(),
        }
    }

    #[test]
    fn ranks_exact_members_and_counts_distinct_addresses() {
        let members = vec![
            member("a", "Alice"),
            member("b", "Brian"),
            member("c", "Cathy"),
            member("c", "Duplicate"),
            member(" ", "Blank"),
        ];
        assert_eq!(
            group_label(None, &members, &["c".into(), "b".into(), "c".into()]),
            "Cathy, Brian (and 1 other)"
        );
        assert_eq!(group_label(None, &members[..2], &[]), "Alice, Brian");
        assert_eq!(group_label(None, &[], &[]), "conversation");
        assert_eq!(
            group_label(None, &members, &[" c".into()]),
            "Alice, Brian (and 1 other)"
        );
    }

    #[test]
    fn normalizes_and_bounds_titles_and_member_names() {
        assert!(!has_group_name(Some("\u{202e} \n")));
        assert_eq!(group_label(Some("  A\n& B\u{202e} "), &[], &[]), "A & B");
        assert_eq!(
            group_label(Some(&"x".repeat(61)), &[], &[]),
            format!("{}…", "x".repeat(59))
        );
        assert_eq!(
            group_label(None, &[member("a", &"x".repeat(25))], &[]),
            format!("{}…", "x".repeat(23))
        );
        assert_eq!(base_label(&"x".repeat(73)), format!("{}…", "x".repeat(71)));
        assert_eq!(base_label(" a\u{200f}\n b "), "a b");
        assert_eq!(
            group_label(
                None,
                &[member("a", &format!("{}\u{200d}zz", "x".repeat(22)))],
                &[]
            ),
            format!("{}…", "x".repeat(22))
        );
    }

    #[test]
    fn ellipsis_drops_trailing_separators_and_joiners() {
        assert_eq!(
            group_label(
                None,
                &[member("a", "Christopher Montgomery-Wellington")],
                &[]
            ),
            "Christopher Montgomery…"
        );
        for separator in [',', '-', '–', '\u{200c}', '\u{200d}', ' '] {
            assert_eq!(ellipsize(&format!("abc{separator}xyz"), 5), "abc…");
        }
    }

    #[test]
    fn alphabetical_fallback_and_plural_count() {
        let members = vec![
            member("d", "Zoe"),
            member("b", "amy"),
            member("a", "Amy"),
            member("c", "Bob"),
        ];
        assert_eq!(group_label(None, &members, &[]), "Amy, amy (and 2 others)");
        assert_eq!(
            group_label(None, &[member("a", ""), member("b", "Bee")], &[]),
            "a, Bee"
        );
    }
}
