import { useEffect, useRef, useState } from "react";
import { UPDATE_PAUSED_DESCRIPTION, type ConversationRenameDraft, type ConversationRenameLabels, type ConversationRenameMode } from "@peppy/desktop-ui";
import type { GroupNameChangeReason, GroupNameChangeView } from "@peppy/desktop-ui/bridge-contracts";
import type { ContactResolutionMap, ConversationView, DesktopBridge, DesktopSnapshot } from "../bridge/bridge";
import { errorCode, errorText } from "../bridge/bridgeErrors";
import { peppyCopy } from "../generated/peppyCopy";
import { displayAddressName } from "../messages/MessageList";
import { fillCopy } from "./groupCopy";
import { GROUP_NAME_MAX_LENGTH, displayGroupName } from "./groupName";
import { groupNameChangeReasonText, groupNameChangeUnavailableText, groupNameTransitionAnnouncement, isNewPendingGroupNameRow, normalizeConversationInput, type PendingGroupNameRequest } from "./groupNameChangeCopy";
import { groupMembers } from "./groupState";
import { groupTitle } from "./groupTitle";
import type { Announcement } from "./useMemberChangeAnnouncements";

type FallbackDisplay = (conversation: ConversationView) => { name: string };
type RenameDraftState = { id: string; mode: ConversationRenameMode; value: string; error?: string };
type GroupNameChangeResult = Awaited<ReturnType<DesktopBridge["request_group_name_change"]>>;
type RenameWatch = { change?: GroupNameChangeView; name?: string };

const EMPTY_ANNOUNCEMENT: Announcement = { text: "", sequence: 0 };

/** The name a conversation had before any personal nickname: the shared group name for a group, else the contacts. */
export function conversationOriginalName(conversation: ConversationView, resolution: ContactResolutionMap, fallbackDisplay: FallbackDisplay): string {
  if (conversation.group) {
    return groupTitle({ name: conversation.group.name, memberNames: groupMembers(conversation).map((part) => displayAddressName(part, resolution)) });
  }
  return fallbackDisplay(conversation).name;
}

export function conversationDisplayName(conversation: ConversationView, resolution: ContactResolutionMap, fallbackDisplay: FallbackDisplay): string {
  return conversation.nickname || conversationOriginalName(conversation, resolution, fallbackDisplay);
}

export function renameUnavailableReasonFor(conversation: ConversationView, writesPaused: boolean, groupLinkUnhealthy: boolean): string | undefined {
  const group = conversation.group;
  if (group?.state !== "live") return undefined;
  if (writesPaused) return UPDATE_PAUSED_DESCRIPTION;
  if (group.nameChangeUnavailableReason) return groupNameChangeUnavailableText(group.nameChangeUnavailableReason);
  if (!group.canChangeName) return peppyCopy.conversation_rename_unavailable_update;
  if (groupLinkUnhealthy) return peppyCopy.conversation_rename_unavailable_offline;
  return undefined;
}

/** The refusal the native core gives a name change to this conversation now; undefined when the change may be sent. */
function groupNameChangeRefusal(conversation: ConversationView | undefined, writesPaused: boolean, groupLinkUnhealthy: boolean): GroupNameChangeReason | undefined {
  const group = conversation?.group;
  if (group?.state !== "live" || writesPaused) return "group_unavailable";
  const unavailable = group.nameChangeUnavailableReason;
  if (unavailable === "busy") return "busy";
  if (unavailable === "offline") return "link_unavailable";
  if (unavailable || !group.canChangeName) return "group_unavailable";
  if (groupLinkUnhealthy) return "link_unavailable";
  return undefined;
}

export const CONVERSATION_RENAME_LABELS: ConversationRenameLabels = {
  renameMe: peppyCopy.conversation_rename_me,
  renameEveryone: peppyCopy.conversation_rename_everyone,
  useOriginalName: peppyCopy.conversation_use_original_name,
  charsLeft: (count) => fillCopy(peppyCopy.conversation_rename_chars_left, { count }),
  meInputLabel: (original) => `Your name for ${original}`,
  everyoneInputLabel: (original) => (original ? `Group name for ${original}` : "Group name for everyone"),
};

function renameDraftView(draft: RenameDraftState, target: ConversationView, originalName: string): ConversationRenameDraft {
  const base = { id: draft.id, mode: draft.mode, value: draft.value, error: draft.error, maxLength: GROUP_NAME_MAX_LENGTH };
  if (draft.mode === "me") {
    return { ...base, placeholder: originalName, hint: peppyCopy.conversation_rename_me_hint };
  }
  return {
    ...base,
    placeholder: peppyCopy.conversation_rename_everyone_placeholder,
    hint: peppyCopy.conversation_rename_everyone_hint,
    nicknameNote: target.nickname ? fillCopy(peppyCopy.conversation_rename_everyone_nickname_note, { nickname: target.nickname }) : undefined,
  };
}

export type UseConversationRenameOptions = {
  bridge: DesktopBridge;
  snapshotRef: { current: DesktopSnapshot | null };
  snapshot: DesktopSnapshot | null;
  unlocked: boolean;
  appLocked: boolean;
  /** Changes when the signed-in session changes; any open edit or pending announcement state is dropped. */
  sessionScopeId: string | undefined;
  writesPaused: boolean;
  groupLinkUnhealthy: boolean;
  /** The conversation whose group details dialog is open; that dialog announces its own name changes. */
  groupDetailsConversationId?: string;
  mountedRef: { current: boolean };
  refresh(): Promise<void>;
  reportRefresh(prefix: string): (error: unknown) => void;
  setNotice(message: string, severity?: "error" | "warning"): void;
  originalNameOf(conversation: ConversationView): string;
};

export function useConversationRename({
  bridge,
  snapshotRef,
  snapshot,
  unlocked,
  appLocked,
  sessionScopeId,
  writesPaused,
  groupLinkUnhealthy,
  groupDetailsConversationId,
  mountedRef,
  refresh,
  reportRefresh,
  setNotice,
  originalNameOf,
}: UseConversationRenameOptions) {
  const activeSession = unlocked && !appLocked;
  const [renameDraft, setRenameDraft] = useState<RenameDraftState | null>(null);
  const [pendingRenameId, setPendingRenameId] = useState<string | null>(null);
  const [statusAnnouncement, setStatusAnnouncement] = useState<Announcement>(EMPTY_ANNOUNCEMENT);
  const [alertAnnouncement, setAlertAnnouncement] = useState<Announcement>(EMPTY_ANNOUNCEMENT);
  const watchRef = useRef(new Map<string, RenameWatch>());
  const inFlightGroupNameIdsRef = useRef(new Set<string>());
  /** The name change each conversation's request asked for, until a snapshot shows it in flight or settled. */
  const pendingGroupNameRequestsRef = useRef(new Map<string, PendingGroupNameRequest>());
  const [pendingGroupNameRequests, setPendingGroupNameRequests] = useState<Readonly<Record<string, PendingGroupNameRequest>>>({});
  const announceStatus = (text: string) => setStatusAnnouncement((current) => ({ text, sequence: current.sequence + 1 }));
  const announceAlert = (text: string) => setAlertAnnouncement((current) => ({ text, sequence: current.sequence + 1 }));

  const syncPendingGroupNameRequests = () => {
    if (mountedRef.current) setPendingGroupNameRequests(Object.fromEntries(pendingGroupNameRequestsRef.current));
  };
  const setPendingRequest = (id: string, request: PendingGroupNameRequest) => {
    pendingGroupNameRequestsRef.current.set(id, request);
    syncPendingGroupNameRequests();
  };
  const deletePendingRequest = (id: string) => {
    if (pendingGroupNameRequestsRef.current.delete(id)) syncPendingGroupNameRequests();
  };
  const clearPendingRequests = () => {
    if (pendingGroupNameRequestsRef.current.size === 0) return;
    pendingGroupNameRequestsRef.current.clear();
    syncPendingGroupNameRequests();
  };

  // The draft is controlled state here, so a list refresh keeps it; it closes only when its target can no longer take it.
  useEffect(() => {
    if (!renameDraft) return;
    const target = snapshot?.conversations.find((conversation) => conversation.id === renameDraft.id);
    const editable = Boolean(target && !target.draftOnly) && (renameDraft.mode === "me" || target?.group?.state === "live");
    if (!activeSession || writesPaused || !editable) setRenameDraft(null);
  }, [renameDraft, snapshot?.conversations, activeSession, writesPaused]);

  // A lock or a session switch drops any open edit, pending announcement, transition history, and in-flight guard.
  useEffect(() => {
    setRenameDraft(null);
    setStatusAnnouncement((current) => (current.text ? { text: "", sequence: current.sequence + 1 } : current));
    setAlertAnnouncement((current) => (current.text ? { text: "", sequence: current.sequence + 1 } : current));
    watchRef.current.clear();
    inFlightGroupNameIdsRef.current.clear();
    clearPendingRequests();
  }, [activeSession, sessionScopeId]);

  useEffect(() => {
    if (!activeSession) return;
    const prior = watchRef.current;
    const next = new Map<string, RenameWatch>();
    for (const conversation of snapshot?.conversations ?? []) {
      const previous = prior.get(conversation.id);
      const change = conversation.group?.nameChange;
      const pending = pendingGroupNameRequestsRef.current.get(conversation.id);
      const currentName = displayGroupName(conversation.group?.name);
      next.set(conversation.id, { change, name: currentName });
      // A snapshot that shows this request's row hands the transitions to its state; one that shows the requested name with no new row has consumed the request.
      // An older row the request left behind keeps it pending until the retry's own row or its completion lands.
      // A `sending` row keeps the request pending, so its priorRequestId is still known when the row settles back to the older one.
      const newRow = isNewPendingGroupNameRow(change, pending);
      const newTerminalRow = newRow && change?.state !== "sending";
      const settledBackToAbsentOrPrior = Boolean(pending && (!change || change.requestId === pending.priorRequestId) && previous && (previous.change?.state === "sending" || (currentName === pending.name && currentName !== previous.name)));
      if (newTerminalRow || settledBackToAbsentOrPrior) deletePendingRequest(conversation.id);
      if (!previous || conversation.id === groupDetailsConversationId) continue;
      const announcement = groupNameTransitionAnnouncement(previous.change, change, conversation.group?.name, conversation.nickname, previous.name, pending);
      if (!announcement) continue;
      if (announcement.kind === "alert") announceAlert(announcement.text);
      else announceStatus(announcement.text);
    }
    watchRef.current = next;
  }, [snapshot?.conversations, activeSession]);

  const renameActionsBlocked = () => !activeSession || writesPaused || pendingRenameId !== null;

  const reportLocalFailure = (error: unknown) => {
    const paused = errorCode(error) === "update-in-progress";
    setNotice(`${peppyCopy.conversation_rename_failed_local}: ${errorText(error)}`, paused ? "warning" : "error");
    if (paused) void refresh().catch(reportRefresh(""));
  };

  /** The refusal for a name change to this conversation right now, from the latest snapshot and this hook's in-flight requests. */
  const groupNameRefusalFor = (conversationId: string) => {
    const conversation = snapshotRef.current?.conversations.find((item) => item.id === conversationId);
    const reason = groupNameChangeRefusal(conversation, writesPaused, groupLinkUnhealthy)
      ?? (inFlightGroupNameIdsRef.current.has(conversationId) ? "busy" : undefined);
    if (!reason) return undefined;
    const unavailableText = conversation && renameUnavailableReasonFor(conversation, writesPaused, groupLinkUnhealthy);
    return { reason, text: unavailableText || groupNameChangeReasonText(reason) };
  };

  const requestGroupNameChange = async (conversationId: string, name: string): Promise<GroupNameChangeResult> => {
    const refusal = groupNameRefusalFor(conversationId);
    if (refusal) return { accepted: false, reason: refusal.reason };
    inFlightGroupNameIdsRef.current.add(conversationId);
    const priorRequestId = snapshotRef.current?.conversations.find((item) => item.id === conversationId)?.group?.nameChange?.requestId;
    setPendingRequest(conversationId, { name, priorRequestId });
    try {
      const result = await bridge.request_group_name_change({ conversationId, name });
      const pending = pendingGroupNameRequestsRef.current.get(conversationId);
      // A refused request changes nothing, so it must not announce a completion later.
      if (!result.accepted) deletePendingRequest(conversationId);
      else if (pending) setPendingRequest(conversationId, { ...pending, requestId: result.requestId });
      return result;
    } catch (error) {
      deletePendingRequest(conversationId);
      throw error;
    } finally {
      try {
        await refresh().catch(reportRefresh(""));
      } finally {
        inFlightGroupNameIdsRef.current.delete(conversationId);
      }
    }
  };

  const dismissGroupNameChange = (requestId: string) => {
    return bridge.dismiss_group_name_change(requestId).catch(() => undefined).then(() => refresh()).catch(reportRefresh(""));
  };

  const clearConversationNickname = async (id: string, options?: { silent?: boolean }): Promise<boolean> => {
    if (renameActionsBlocked()) return false;
    setPendingRenameId(id);
    try {
      await bridge.set_conversation_nickname(id, null);
      await refresh();
      if (!options?.silent) announceStatus(peppyCopy.conversation_rename_cleared_announce);
      return true;
    } catch (error) {
      if (!options?.silent) reportLocalFailure(error);
      return false;
    } finally {
      if (mountedRef.current) setPendingRenameId(null);
    }
  };

  const startRename = (id: string, mode: ConversationRenameMode) => {
    if (renameActionsBlocked()) return;
    const conversation = snapshotRef.current?.conversations.find((item) => item.id === id);
    if (!conversation || conversation.draftOnly) return;
    if (mode === "me") {
      setRenameDraft({ id, mode, value: conversation.nickname ?? originalNameOf(conversation) });
      return;
    }
    if (conversation.group?.state !== "live" || renameUnavailableReasonFor(conversation, writesPaused, groupLinkUnhealthy)) return;
    setRenameDraft({ id, mode, value: displayGroupName(conversation.group.name) ?? "" });
  };

  const onRenameDraftChange = (value: string) => {
    setRenameDraft((current) => (current ? { ...current, value, error: undefined } : current));
  };

  const commitMeRename = async (conversation: ConversationView, value: string) => {
    const normalized = normalizeConversationInput(value);
    setRenameDraft(null);
    if (!normalized || normalized === normalizeConversationInput(originalNameOf(conversation))) {
      if (conversation.nickname) await clearConversationNickname(conversation.id);
      return;
    }
    if (normalized === conversation.nickname) return;
    setPendingRenameId(conversation.id);
    try {
      await bridge.set_conversation_nickname(conversation.id, normalized);
      await refresh();
      announceStatus(peppyCopy.conversation_rename_saved_announce);
    } catch (error) {
      reportLocalFailure(error);
    } finally {
      if (mountedRef.current) setPendingRenameId(null);
    }
  };

  const commitEveryoneRename = async (conversation: ConversationView, value: string) => {
    const normalized = normalizeConversationInput(value);
    if (!normalized) {
      setRenameDraft((current) => (current ? { ...current, error: peppyCopy.conversation_rename_everyone_empty_error } : current));
      return;
    }
    if (normalized === displayGroupName(conversation.group?.name)) {
      setRenameDraft(null);
      return;
    }
    const refusal = groupNameRefusalFor(conversation.id);
    if (refusal) {
      setRenameDraft((current) => (current ? { ...current, error: refusal.text } : current));
      return;
    }
    setRenameDraft(null);
    setPendingRenameId(conversation.id);
    try {
      const result = await requestGroupNameChange(conversation.id, normalized);
      if (result.accepted) return;
      const detail = groupNameChangeReasonText(result.reason);
      setNotice(`${peppyCopy.conversation_rename_failed_everyone}: ${detail}`, "error");
      announceAlert(`${peppyCopy.conversation_rename_failed_everyone}. ${detail}`);
    } catch (error) {
      const paused = errorCode(error) === "update-in-progress";
      setNotice(`${peppyCopy.conversation_rename_failed_everyone}: ${errorText(error)}`, paused ? "warning" : "error");
    } finally {
      if (mountedRef.current) setPendingRenameId(null);
    }
  };

  const commitRename = async () => {
    const draft = renameDraft;
    if (!draft) return;
    const conversation = snapshotRef.current?.conversations.find((item) => item.id === draft.id);
    if (!conversation) {
      setRenameDraft(null);
      return;
    }
    if (draft.mode === "me") await commitMeRename(conversation, draft.value);
    else await commitEveryoneRename(conversation, draft.value);
  };

  const cancelRename = (_reason: "escape" | "outside") => {
    const mode = renameDraft?.mode;
    setRenameDraft(null);
    if (mode === "everyone") announceStatus(peppyCopy.conversation_rename_cancelled_everyone_announce);
  };

  const target = renameDraft ? snapshot?.conversations.find((conversation) => conversation.id === renameDraft.id) : undefined;
  const editingRename = renameDraft && target ? renameDraftView(renameDraft, target, originalNameOf(target)) : undefined;

  return {
    editingRename,
    pendingRenameId,
    statusAnnouncement: activeSession ? statusAnnouncement : EMPTY_ANNOUNCEMENT,
    alertAnnouncement: activeSession ? alertAnnouncement : EMPTY_ANNOUNCEMENT,
    startRename,
    onRenameDraftChange,
    commitRename,
    cancelRename,
    clearConversationNickname,
    requestGroupNameChange,
    dismissGroupNameChange,
    pendingGroupNameRequestFor: (id: string) => pendingGroupNameRequests[id],
  };
}
