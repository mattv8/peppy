//! Desktop view of RCS group conversations: the group projection, its notices, and the refusal
//! payload attached to a refused group send. Canonical addresses only; no Google identifiers.
use peppy_client_core::{
    Client, ConversationId, Error, GroupLinkState, GroupNameChangeState, GroupNotice,
    GroupNoticeKind, GroupView as CoreGroupView, OwnGroupNameChange,
};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum GroupState {
    Unlinked,
    Proving,
    Live,
    Paused,
    Withdrawn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum GroupNoticeKindView {
    Renamed,
    Added,
    Removed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum GroupNameChangeUnavailableReason {
    Paused,
    NeedsPhoneUpdate,
    Offline,
    Busy,
}

#[derive(Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct GroupView {
    /// Omitted when the group has no name; an empty name is never sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub name: Option<String>,
    /// Other members, canonical E.164, without the user's own addresses.
    pub members: Vec<String>,
    pub state: GroupState,
    /// Decimal `u64`; the composer echoes it back as `expectedMemberRevision`.
    pub member_revision: String,
    pub can_create: bool,
    pub create_needs_confirmation: bool,
    pub can_change_members: bool,
    pub member_changes: Vec<GroupMemberChangeView>,
    pub member_change_settling: bool,
    pub can_change_name: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub name_change_unavailable_reason: Option<GroupNameChangeUnavailableReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub name_change: Option<GroupNameChangeView>,
    pub notices: Vec<GroupNoticeView>,
}

#[derive(Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct GroupNameChangeView {
    pub request_id: String,
    pub name: String,
    #[ts(type = "\"sending\" | \"not_done\" | \"unknown\"")]
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(
        optional,
        type = "\"expired\" | \"group_unavailable\" | \"link_unavailable\" | \"rejected\" | \"busy\""
    )]
    pub reason: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct GroupMemberChangeView {
    pub request_id: String,
    #[ts(type = "\"add\" | \"remove\"")]
    pub action: String,
    pub member: String,
    #[ts(type = "\"sending\" | \"not_done\" | \"unknown\"")]
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(
        optional,
        type = "\"expired\" | \"members_changed\" | \"already_member\" | \"not_member\" | \"group_unavailable\" | \"link_unavailable\" | \"rejected\" | \"busy\""
    )]
    pub reason: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct GroupNoticeView {
    pub kind: GroupNoticeKindView,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub member: Option<String>,
    /// Decimal epoch milliseconds.
    pub at_ms: String,
}

/// Members and revision a refused group send reports, so the composer can show the new list.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRefusalView {
    pub members: Vec<String>,
    pub member_revision: String,
}

/// Group projection for a conversation; `None` when it is not a group.
pub fn conversation_group_view(
    client: &Client,
    conversation_id: ConversationId,
) -> Result<Option<GroupView>, Error> {
    let Some(view) = client.group_view(conversation_id)? else {
        return Ok(None);
    };
    let notices = client.group_notices(conversation_id)?;
    Ok(Some(group_view(view, &notices)))
}

fn group_view(view: CoreGroupView, notices: &[GroupNotice]) -> GroupView {
    let (can_change_name, name_change_unavailable_reason) = name_change_gate(&view);
    GroupView {
        name: view.name.filter(|name| !name.is_empty()),
        members: view.members,
        state: group_state_label(view.state),
        member_revision: view.member_revision.to_string(),
        can_create: view.can_create,
        create_needs_confirmation: view.create_needs_confirmation,
        can_change_members: view.can_change_members,
        can_change_name,
        name_change_unavailable_reason,
        name_change: view.name_change.as_ref().map(name_change_view),
        // Core already projects only the active states (`group_member_change.rs`); pass them through.
        member_changes: view
            .member_changes
            .into_iter()
            .map(|change| GroupMemberChangeView {
                request_id: change.request_id.to_string(),
                action: change.action.as_wire().to_owned(),
                member: change.member,
                state: change.state.as_wire().to_owned(),
                reason: change.refusal.map(|reason| reason.as_wire().to_owned()),
            })
            .collect(),
        member_change_settling: view.member_change_settling,
        notices: notices.iter().filter_map(notice_view).collect(),
    }
}

/// Core-level rename gate: whether this user can rename the shared group, and why not.
fn name_change_gate(view: &CoreGroupView) -> (bool, Option<GroupNameChangeUnavailableReason>) {
    match view.state {
        GroupLinkState::Live if !view.can_change_name => (
            false,
            Some(GroupNameChangeUnavailableReason::NeedsPhoneUpdate),
        ),
        GroupLinkState::Live
            if view.name_change_fenced
                || view
                    .name_change
                    .as_ref()
                    .is_some_and(|change| change.state == GroupNameChangeState::Sending) =>
        {
            (false, Some(GroupNameChangeUnavailableReason::Busy))
        }
        GroupLinkState::Live => (true, None),
        GroupLinkState::Paused => (false, Some(GroupNameChangeUnavailableReason::Paused)),
        GroupLinkState::Unlinked | GroupLinkState::Proving | GroupLinkState::Withdrawn => {
            (false, None)
        }
    }
}

fn name_change_view(change: &OwnGroupNameChange) -> GroupNameChangeView {
    GroupNameChangeView {
        request_id: change.request_id.to_string(),
        name: change.name.clone(),
        state: change.state.as_wire().to_owned(),
        reason: change.refusal.map(|reason| reason.as_wire().to_owned()),
    }
}

/// Applies host-known write-pause and gateway-online state to a live RCS group's rename gate.
/// Precedence: paused > needs_phone_update > offline > busy.
pub fn apply_group_name_change_host_state(
    group: &mut GroupView,
    writes_paused: bool,
    owner_gateway_online: Option<bool>,
) {
    if group.state != GroupState::Live {
        return;
    }
    if writes_paused {
        group.can_change_name = false;
        group.name_change_unavailable_reason = Some(GroupNameChangeUnavailableReason::Paused);
    } else if group.name_change_unavailable_reason
        == Some(GroupNameChangeUnavailableReason::NeedsPhoneUpdate)
    {
        group.can_change_name = false;
    } else if owner_gateway_online == Some(false) {
        group.can_change_name = false;
        group.name_change_unavailable_reason = Some(GroupNameChangeUnavailableReason::Offline);
    }
}

pub fn group_state_label(state: GroupLinkState) -> GroupState {
    match state {
        GroupLinkState::Unlinked => GroupState::Unlinked,
        GroupLinkState::Proving => GroupState::Proving,
        GroupLinkState::Live => GroupState::Live,
        GroupLinkState::Paused => GroupState::Paused,
        GroupLinkState::Withdrawn => GroupState::Withdrawn,
    }
}

/// One notice per member change. A member notice without its member is dropped, never guessed.
fn notice_view(notice: &GroupNotice) -> Option<GroupNoticeView> {
    let kind = match notice.kind {
        GroupNoticeKind::Renamed => GroupNoticeKindView::Renamed,
        GroupNoticeKind::Added if notice.member.is_some() => GroupNoticeKindView::Added,
        GroupNoticeKind::Removed if notice.member.is_some() => GroupNoticeKindView::Removed,
        GroupNoticeKind::Added | GroupNoticeKind::Removed => return None,
    };
    let is_member_notice = kind != GroupNoticeKindView::Renamed;
    Some(GroupNoticeView {
        kind,
        name: notice.name.clone().filter(|name| !name.is_empty()),
        member: notice.member.clone().filter(|_| is_member_notice),
        at_ms: u64::try_from(notice.at_ms).unwrap_or(0).to_string(),
    })
}

/// Refusal payload for a group send refused with `members_changed`: the current list and revision.
pub fn group_refusal_view(
    client: &Client,
    conversation_id: ConversationId,
) -> Result<Option<GroupRefusalView>, Error> {
    Ok(client
        .group_view(conversation_id)?
        .map(|view| GroupRefusalView {
            members: view.members,
            member_revision: view.member_revision.to_string(),
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_client_core::{GroupNameChangeRefusal, GroupNameChangeState};
    use serde_json::json;

    fn core_view(name: Option<&str>, state: GroupLinkState) -> CoreGroupView {
        CoreGroupView {
            name: name.map(str::to_owned),
            members: vec!["+15551230001".into(), "+15551230002".into()],
            state,
            member_revision: 18_446_744_073_709_551_615,
            can_create: false,
            create_needs_confirmation: true,
            can_change_members: false,
            member_changes: vec![],
            member_change_settling: false,
            can_change_name: true,
            name_change_fenced: false,
            name_change: None,
        }
    }

    fn own_name_change(
        state: GroupNameChangeState,
        refusal: Option<GroupNameChangeRefusal>,
    ) -> OwnGroupNameChange {
        OwnGroupNameChange {
            request_id: uuid::Uuid::new_v4().to_string().parse().unwrap(),
            name: "Renamed".into(),
            state,
            refusal,
        }
    }

    fn notice(kind: GroupNoticeKind, name: Option<&str>, member: Option<&str>) -> GroupNotice {
        GroupNotice {
            kind,
            name: name.map(str::to_owned),
            member: member.map(str::to_owned),
            at_ms: 1_730_000_000_000,
        }
    }

    #[test]
    fn group_view_serializes_camel_case_with_decimal_revision() {
        let value = serde_json::to_value(group_view(
            core_view(Some("Weekend"), GroupLinkState::Live),
            &[],
        ))
        .unwrap();

        assert_eq!(
            value,
            json!({
                "name": "Weekend",
                "members": ["+15551230001", "+15551230002"],
                "state": "live",
                "memberRevision": "18446744073709551615",
                "canCreate": false,
                "createNeedsConfirmation": true,
                "canChangeMembers": false,
                "memberChanges": [],
                "memberChangeSettling": false,
                "canChangeName": true,
                "notices": [],
            })
        );
    }

    #[test]
    fn member_changes_pass_through_in_order_with_optional_reason() {
        use peppy_client_core::{
            GroupMemberChangeAction as Action, GroupMemberChangeRefusal as Refusal,
            GroupMemberChangeState as State, OwnGroupMemberChange,
        };
        let mut view = core_view(None, GroupLinkState::Live);
        let id = ConversationId::new().to_string();
        // Rows as core already projects them: only the active states, in order.
        view.member_changes = [
            (Action::Add, "+15551230002", State::Sending, None),
            (
                Action::Remove,
                "+15551230003",
                State::NotDone,
                Some(Refusal::Busy),
            ),
            (Action::Add, "+15551230004", State::Unknown, None),
        ]
        .into_iter()
        .map(|(action, member, state, refusal)| OwnGroupMemberChange {
            request_id: id.parse().unwrap(),
            action,
            member: member.into(),
            state,
            refusal,
        })
        .collect();
        assert_eq!(
            serde_json::to_value(group_view(view, &[])).unwrap()["memberChanges"],
            json!([
                {"requestId": id, "action": "add", "member": "+15551230002", "state": "sending"},
                {"requestId": id, "action": "remove", "member": "+15551230003", "state": "not_done", "reason": "busy"},
                {"requestId": id, "action": "add", "member": "+15551230004", "state": "unknown"}
            ])
        );
    }

    #[test]
    fn name_change_gate_follows_link_state_and_precedence() {
        let project = |view: CoreGroupView| {
            let group = group_view(view, &[]);
            (group.can_change_name, group.name_change_unavailable_reason)
        };
        assert_eq!(
            project(core_view(Some("A"), GroupLinkState::Live)),
            (true, None)
        );

        let mut needs_update = core_view(Some("A"), GroupLinkState::Live);
        needs_update.can_change_name = false;
        assert_eq!(
            project(needs_update),
            (
                false,
                Some(GroupNameChangeUnavailableReason::NeedsPhoneUpdate)
            )
        );

        let mut fenced = core_view(Some("A"), GroupLinkState::Live);
        fenced.name_change_fenced = true;
        assert_eq!(
            project(fenced),
            (false, Some(GroupNameChangeUnavailableReason::Busy))
        );

        let mut sending = core_view(Some("A"), GroupLinkState::Live);
        sending.name_change = Some(own_name_change(GroupNameChangeState::Sending, None));
        assert_eq!(
            project(sending),
            (false, Some(GroupNameChangeUnavailableReason::Busy))
        );

        assert_eq!(
            project(core_view(Some("A"), GroupLinkState::Paused)),
            (false, Some(GroupNameChangeUnavailableReason::Paused))
        );
        for state in [
            GroupLinkState::Unlinked,
            GroupLinkState::Proving,
            GroupLinkState::Withdrawn,
        ] {
            assert_eq!(project(core_view(Some("A"), state)), (false, None));
        }
    }

    #[test]
    fn name_change_view_maps_sending_not_done_and_unknown() {
        let mut view = core_view(Some("A"), GroupLinkState::Live);
        view.name_change = Some(own_name_change(GroupNameChangeState::Sending, None));
        let sending = serde_json::to_value(group_view(view, &[])).unwrap();
        assert_eq!(sending["nameChange"]["state"], "sending");
        assert_eq!(sending["nameChange"]["name"], "Renamed");
        assert!(sending["nameChange"].get("reason").is_none());

        let mut view = core_view(Some("A"), GroupLinkState::Live);
        view.name_change = Some(own_name_change(
            GroupNameChangeState::NotDone,
            Some(GroupNameChangeRefusal::Rejected),
        ));
        let not_done = serde_json::to_value(group_view(view, &[])).unwrap();
        assert_eq!(not_done["nameChange"]["state"], "not_done");
        assert_eq!(not_done["nameChange"]["reason"], "rejected");

        let mut view = core_view(Some("A"), GroupLinkState::Live);
        view.name_change = Some(own_name_change(GroupNameChangeState::Unknown, None));
        let unknown = serde_json::to_value(group_view(view, &[])).unwrap();
        assert_eq!(unknown["nameChange"]["state"], "unknown");
        assert!(unknown.get("nameChangeUnavailableReason").is_none());
    }

    #[test]
    fn host_state_precedence_paused_then_phone_update_then_offline() {
        let live = |can_change_name: bool, reason: Option<GroupNameChangeUnavailableReason>| {
            let mut group = group_view(core_view(Some("A"), GroupLinkState::Live), &[]);
            group.can_change_name = can_change_name;
            group.name_change_unavailable_reason = reason;
            group
        };

        let mut group = live(true, None);
        apply_group_name_change_host_state(&mut group, false, Some(true));
        assert!(group.can_change_name);
        assert_eq!(group.name_change_unavailable_reason, None);

        let mut group = live(true, None);
        apply_group_name_change_host_state(&mut group, false, Some(false));
        assert!(!group.can_change_name);
        assert_eq!(
            group.name_change_unavailable_reason,
            Some(GroupNameChangeUnavailableReason::Offline)
        );

        let mut group = live(
            false,
            Some(GroupNameChangeUnavailableReason::NeedsPhoneUpdate),
        );
        apply_group_name_change_host_state(&mut group, false, Some(false));
        assert_eq!(
            group.name_change_unavailable_reason,
            Some(GroupNameChangeUnavailableReason::NeedsPhoneUpdate)
        );

        let mut group = live(
            false,
            Some(GroupNameChangeUnavailableReason::NeedsPhoneUpdate),
        );
        apply_group_name_change_host_state(&mut group, true, None);
        assert_eq!(
            group.name_change_unavailable_reason,
            Some(GroupNameChangeUnavailableReason::Paused)
        );

        let mut group = live(true, None);
        apply_group_name_change_host_state(&mut group, true, Some(false));
        assert!(!group.can_change_name);
        assert_eq!(
            group.name_change_unavailable_reason,
            Some(GroupNameChangeUnavailableReason::Paused)
        );

        let mut group = group_view(core_view(Some("A"), GroupLinkState::Paused), &[]);
        apply_group_name_change_host_state(&mut group, false, Some(false));
        assert_eq!(
            group.name_change_unavailable_reason,
            Some(GroupNameChangeUnavailableReason::Paused)
        );
    }

    #[test]
    fn unnamed_and_empty_names_are_omitted() {
        let unnamed =
            serde_json::to_value(group_view(core_view(None, GroupLinkState::Paused), &[])).unwrap();
        let empty = serde_json::to_value(group_view(
            core_view(Some(""), GroupLinkState::Unlinked),
            &[],
        ))
        .unwrap();

        assert!(unnamed.get("name").is_none());
        assert!(empty.get("name").is_none());
        assert_eq!(unnamed["state"], "paused");
        assert_eq!(empty["state"], "unlinked");
    }

    #[test]
    fn every_link_state_has_the_contract_label() {
        let labels: Vec<_> = [
            GroupLinkState::Unlinked,
            GroupLinkState::Proving,
            GroupLinkState::Live,
            GroupLinkState::Paused,
            GroupLinkState::Withdrawn,
        ]
        .into_iter()
        .map(group_state_label)
        .collect();

        assert_eq!(
            labels,
            [
                GroupState::Unlinked,
                GroupState::Proving,
                GroupState::Live,
                GroupState::Paused,
                GroupState::Withdrawn
            ]
        );
    }

    #[test]
    fn notices_map_kinds_and_drop_member_notices_without_a_member() {
        let notices = [
            notice(GroupNoticeKind::Renamed, Some("New name"), None),
            notice(GroupNoticeKind::Renamed, None, None),
            notice(GroupNoticeKind::Added, None, Some("+15551230003")),
            notice(GroupNoticeKind::Removed, None, Some("+15551230004")),
            notice(GroupNoticeKind::Added, None, None),
        ];
        let value = serde_json::to_value(group_view(
            core_view(Some("Weekend"), GroupLinkState::Live),
            &notices,
        ))
        .unwrap();

        assert_eq!(
            value["notices"],
            json!([
                { "kind": "renamed", "name": "New name", "atMs": "1730000000000" },
                { "kind": "renamed", "atMs": "1730000000000" },
                { "kind": "added", "member": "+15551230003", "atMs": "1730000000000" },
                { "kind": "removed", "member": "+15551230004", "atMs": "1730000000000" },
            ])
        );
    }

    #[test]
    fn renamed_notice_never_carries_a_member() {
        let value = notice_view(&notice(
            GroupNoticeKind::Renamed,
            Some("Name"),
            Some("+15551230009"),
        ))
        .unwrap();

        assert_eq!(value.kind, GroupNoticeKindView::Renamed);
        assert_eq!(value.member, None);
    }

    #[test]
    fn refusal_view_serializes_the_current_roster() {
        let value = serde_json::to_value(GroupRefusalView {
            members: vec!["+15551230001".into()],
            member_revision: "7".into(),
        })
        .unwrap();

        assert_eq!(
            value,
            json!({ "members": ["+15551230001"], "memberRevision": "7" })
        );
    }
}
