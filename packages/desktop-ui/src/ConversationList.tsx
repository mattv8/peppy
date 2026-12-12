import type { KeyboardEvent, MouseEvent, ReactElement } from "react";
import { memo, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Archive, ArchiveRestore, Ellipsis, ExternalLink, Loader, Pencil, Pin, PinOff, ShieldAlert, ShieldCheck, Trash2, Undo2, Users } from "lucide-react";
import { UPDATE_PAUSED_DESCRIPTION } from "./updatePausedCopy";
import { ConversationRowMenu, CONVERSATION_ROW_MENU_ID, type ConversationRowMenuAction, type ConversationRowMenuAnchor, type ConversationRowMenuDismissal, type ConversationRowMenuEntry, type ConversationRowMenuItem } from "./ConversationRowMenu";
import { ContactAvatar } from "./ContactAvatar";
import { NetworkGlyph } from "./network-icons";
import { conversationAvatar, type AvatarIdentity } from "./avatar";
import type { ConversationFolder } from "./bridge-contracts";

export type ConversationRenameMode = "me" | "everyone";
export type ConversationRenameStatus = {
  state: "sending" | "not_done" | "unknown";
  message: string;
};
export type Conversation = {
  id: string;
  name: string;
  /** Set for a network conversation (synced by a connector); absent for carrier conversations. */
  source?: { kind: "network"; network: string; accountId: string; label: string };
  /** Display-only identity, seeded from raw addresses. */
  avatar?: AvatarIdentity;
  preview: string;
  unread: number;
  status?: string;
  recipientlessDraft?: boolean;
  draftOnly?: boolean;
  pinned?: boolean;
  folder?: ConversationFolder;
  folderReason?: "marked" | "blocked";
  unblock?: "pending" | "failed";
  canUnblock?: boolean;
  /** Original contact(s) or shared group name (used for avatar seeding, placeholder, and accessible title). */
  originalName?: string;
  /** True when a personal nickname ("Rename for me") is active. */
  hasNickname?: boolean;
  /** True for a live RCS group (shows both "Rename for everyone" and "Rename for me"). */
  isLiveRcsGroup?: boolean;
  /** True when "Rename for everyone" is currently actionable. */
  canRenameForEveryone?: boolean;
  /** Reason shown in menu note when "Rename for everyone" is disabled on a live RCS group. */
  renameEveryoneUnavailableReason?: string;
  /** Pending / refused / unknown status for an in-flight or failed rename. */
  renameStatus?: ConversationRenameStatus;
};
/** The inline rename in progress. The caller owns it, so a list update never commits or cancels it. */
export type ConversationRenameDraft = {
  id: string;
  mode: ConversationRenameMode;
  value: string;
  placeholder: string;
  hint: string;
  nicknameNote?: string;
  error?: string;
  /** Defaults to 100 characters. */
  maxLength?: number;
};
export type ConversationRenameLabels = {
  renameMe?: string;
  renameEveryone?: string;
  useOriginalName?: string;
  charsLeft?(count: number): string;
  meInputLabel?(original: string): string;
  everyoneInputLabel?(original?: string): string;
};
export type PopoutMode = "bubble" | "window";
export function isPopoutMode(value: unknown): value is PopoutMode {
  return value === "bubble" || value === "window";
}

const ROW_MENU_WAIT_REASON = "Waiting for the last change to save.";
const RENAME_DEFAULT_MAX_LENGTH = 100;
const RENAME_COUNT_THRESHOLD = 80;
const RENAME_EVERYONE_UNAVAILABLE_FALLBACK = "Rename for everyone is unavailable right now.";
type FolderActionKind = "archive" | "restore" | "spam" | "notSpam";
type ResolvedRenameLabels = {
  renameMe: string;
  renameEveryone: string;
  useOriginalName: string;
  charsLeft(count: number): string;
  meInputLabel(original: string): string;
  everyoneInputLabel(original?: string): string;
};
const PIN_ITEM: ConversationRowMenuItem = { action: "pin", label: "Pin", Icon: Pin, opensDialog: false, slot: "pin" };
const UNPIN_ITEM: ConversationRowMenuItem = { action: "unpin", label: "Unpin", Icon: PinOff, opensDialog: false, slot: "pin" };
const FOLDER_MENU_ITEMS: Record<FolderActionKind, ConversationRowMenuItem> = {
  archive: { action: "archive", label: "Archive…", Icon: Archive, opensDialog: true },
  restore: { action: "restore", label: "Move to Inbox", Icon: ArchiveRestore, opensDialog: false },
  spam: { action: "spam", label: "Mark as spam…", Icon: ShieldAlert, opensDialog: true },
  notSpam: { action: "not-spam", label: "Not spam", Icon: ShieldCheck, opensDialog: false },
};
/** Not spam on a number blocked on the phone also unblocks it there, so it asks first. */
const BLOCKED_NOT_SPAM_ITEM: ConversationRowMenuItem = { ...FOLDER_MENU_ITEMS.notSpam, label: "Not spam…", opensDialog: true };
const FOLDER_TARGETS: Partial<Record<ConversationRowMenuAction, ConversationFolder>> = { archive: "archived", restore: "inbox", spam: "spam", "not-spam": "inbox" };

const DEFAULT_RENAME_LABELS: ResolvedRenameLabels = {
  renameMe: "Rename for me",
  renameEveryone: "Rename for everyone",
  useOriginalName: "Use original name",
  charsLeft: (count) => `${count} left`,
  meInputLabel: (original) => `Your name for ${original}`,
  everyoneInputLabel: (original) => (original ? `Group name for ${original}` : "Group name for everyone"),
};

function resolveRenameLabels(labels: ConversationRenameLabels = {}): ResolvedRenameLabels {
  return {
    renameMe: labels.renameMe ?? DEFAULT_RENAME_LABELS.renameMe,
    renameEveryone: labels.renameEveryone ?? DEFAULT_RENAME_LABELS.renameEveryone,
    useOriginalName: labels.useOriginalName ?? DEFAULT_RENAME_LABELS.useOriginalName,
    charsLeft: labels.charsLeft ?? DEFAULT_RENAME_LABELS.charsLeft,
    meInputLabel: labels.meInputLabel ?? DEFAULT_RENAME_LABELS.meInputLabel,
    everyoneInputLabel: labels.everyoneInputLabel ?? DEFAULT_RENAME_LABELS.everyoneInputLabel,
  };
}

/** Caps the draft by code points, so an emoji counts once, matching the "left" counter. */
function limitByCodePoints(value: string, limit: number): string {
  const chars = Array.from(value);
  return chars.length > limit ? chars.slice(0, limit).join("") : value;
}

function folderActionsFor(folder: ConversationFolder): FolderActionKind[] {
  if (folder === "spam") return ["notSpam"];
  return folder === "archived" ? ["restore", "spam"] : ["archive", "spam"];
}

function canPinRow(c: Conversation, canTogglePin: boolean): boolean {
  return canTogglePin && !c.draftOnly && (c.folder ?? "inbox") !== "spam";
}

function canChangeRowFolder(c: Conversation, canChangeFolder: boolean): boolean {
  return canChangeFolder && !c.draftOnly;
}

function canRenameRow(c: Conversation, canRename: boolean): boolean {
  return canRename && !c.draftOnly;
}

function hasConversationRowMenu(c: Conversation, canTogglePin: boolean, canChangeFolder: boolean, canRename: boolean): boolean {
  return canPinRow(c, canTogglePin) || canChangeRowFolder(c, canChangeFolder) || canRenameRow(c, canRename);
}

/** Rename for everyone (live RCS group) first, then Rename for me, then Use original name once a nickname exists. */
function renameMenuItems(c: Conversation, labels: ResolvedRenameLabels, canClearNickname: boolean): ConversationRowMenuItem[] {
  const renameMe: ConversationRowMenuItem = { action: "rename-me", label: labels.renameMe, Icon: Pencil, opensDialog: false };
  const items: ConversationRowMenuItem[] = [];
  if (c.isLiveRcsGroup) {
    const everyoneReady = Boolean(c.canRenameForEveryone) && !c.renameEveryoneUnavailableReason;
    items.push({
      action: "rename-everyone",
      label: labels.renameEveryone,
      Icon: Users,
      opensDialog: false,
      disabledReason: everyoneReady ? undefined : c.renameEveryoneUnavailableReason ?? RENAME_EVERYONE_UNAVAILABLE_FALLBACK,
    });
  }
  items.push(renameMe);
  if (c.hasNickname && canClearNickname) items.push({ action: "clear-nickname", label: labels.useOriginalName, Icon: Undo2, opensDialog: false });
  return items;
}

/** Joins non-empty groups with one separator between each pair. */
function joinMenuGroups(groups: ConversationRowMenuItem[][]): ConversationRowMenuEntry[] {
  return groups
    .filter((group) => group.length > 0)
    .flatMap((group, index): ConversationRowMenuEntry[] => (index === 0 ? group : ["separator" as const, ...group]));
}

function folderMenuItems(c: Conversation, canChangeFolder: boolean): ConversationRowMenuItem[] {
  if (!canChangeRowFolder(c, canChangeFolder)) return [];
  const folder = c.folder ?? "inbox";
  return folderActionsFor(folder).map((kind) => (kind === "notSpam" && c.folderReason === "blocked" ? BLOCKED_NOT_SPAM_ITEM : FOLDER_MENU_ITEMS[kind]));
}

/** The row's pin, rename and folder actions in menu order. Empty means no ⋯ and no right-click menu. */
function conversationRowMenuEntries(c: Conversation, canTogglePin: boolean, canChangeFolder: boolean, canRename: boolean, canClearNickname: boolean, labels: ResolvedRenameLabels): ConversationRowMenuEntry[] {
  const pinItems: ConversationRowMenuItem[] = canPinRow(c, canTogglePin) ? [c.pinned ? UNPIN_ITEM : PIN_ITEM] : [];
  const renameItems = canRenameRow(c, canRename) ? renameMenuItems(c, labels, canClearNickname) : [];
  return joinMenuGroups([pinItems, renameItems, folderMenuItems(c, canChangeFolder)]);
}

type OpenRowMenu = {
  id: string;
  trigger: HTMLButtonElement;
  anchor: ConversationRowMenuAnchor;
  /** Opened by a mouse right-click: closing hands focus back to where it was instead of to the ⋯. */
  fromPointer: boolean;
  previousFocus: Element | null;
  focusLast: boolean;
};

const isMenuKey = (event: { key: string; shiftKey: boolean }) => event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey);

const SECONDARY_MOUSE_BUTTON = 2;

const preventSecondaryMouseDown = (event: MouseEvent<HTMLDivElement>): void => {
  if (event.button === SECONDARY_MOUSE_BUTTON) event.preventDefault();
};

/** Measures the resting title box into the row's custom properties, so the input sits exactly where the title text was. */
function measureRenameBox(row: HTMLElement, title: HTMLElement, name: HTMLElement): void {
  const rowBox = row.getBoundingClientRect();
  const titleBox = title.getBoundingClientRect();
  const nameBox = name.getBoundingClientRect();
  row.style.setProperty("--rename-inline-start", `${nameBox.left - rowBox.left}px`);
  row.style.setProperty("--rename-block-start", `${titleBox.top - rowBox.top}px`);
  row.style.setProperty("--rename-block-size", `${titleBox.height}px`);
}

function areAvatarIdentitiesEqual(left?: AvatarIdentity, right?: AvatarIdentity): boolean {
  if (left === right) return true;
  if (!left || !right) return false;
  return (
    left.seed === right.seed &&
    left.kind === right.kind &&
    left.photoDataUrl === right.photoDataUrl &&
    left.name === right.name
  );
}

function areConversationSourcesEqual(left: Conversation["source"], right: Conversation["source"]): boolean {
  if (left === right) return true;
  if (!left || !right) return false;
  return (
    left.kind === right.kind &&
    left.network === right.network &&
    left.accountId === right.accountId &&
    left.label === right.label
  );
}

function areRenameStatusesEqual(left?: ConversationRenameStatus, right?: ConversationRenameStatus): boolean {
  if (left === right) return true;
  if (!left || !right) return false;
  return left.state === right.state && left.message === right.message;
}

function areConversationsEqual(left: Conversation, right: Conversation): boolean {
  if (left === right) return true;
  return (
    left.id === right.id &&
    left.name === right.name &&
    left.preview === right.preview &&
    left.unread === right.unread &&
    left.status === right.status &&
    left.recipientlessDraft === right.recipientlessDraft &&
    left.draftOnly === right.draftOnly &&
    left.pinned === right.pinned &&
    left.folder === right.folder &&
    left.folderReason === right.folderReason &&
    left.unblock === right.unblock &&
    left.canUnblock === right.canUnblock &&
    left.originalName === right.originalName &&
    left.hasNickname === right.hasNickname &&
    left.isLiveRcsGroup === right.isLiveRcsGroup &&
    left.canRenameForEveryone === right.canRenameForEveryone &&
    left.renameEveryoneUnavailableReason === right.renameEveryoneUnavailableReason &&
    areRenameStatusesEqual(left.renameStatus, right.renameStatus) &&
    areAvatarIdentitiesEqual(left.avatar, right.avatar) &&
    areConversationSourcesEqual(left.source, right.source)
  );
}

type RowMoreClick = {
  id: string;
  trigger: HTMLButtonElement;
  menuOpen: boolean;
  isConfirming: boolean;
};

type MenuFocusTarget = "first" | "last";

type RowMenuOpenRequest = {
  id: string;
  pointer?: { x: number; y: number };
  focusTarget?: MenuFocusTarget;
};

type ConversationRowProps = {
  conversation: Conversation;
  isSelected: boolean;
  menuOpen: boolean;
  isConfirming: boolean;
  isDeleteConfirmation: boolean;
  isDeleting: boolean;
  isPinPending: boolean;
  isFolderPending: boolean;
  isRenamePending: boolean;
  hasMenu: boolean;
  hasDeleteDraft: boolean;
  canPopout: boolean;
  canRename: boolean;
  /** Only the row being renamed receives the draft, so other rows stay memoized while typing. */
  rename?: ConversationRenameDraft;
  renameLabels?: ResolvedRenameLabels;
  deleteWarningId?: string;
  popoutMode: PopoutMode;
  onSelect(id: string): void;
  onPopout(id: string): void;
  onDelete(id: string): void;
  onCancelDelete(): void;
  onMoreButtonRef(id: string, element: HTMLButtonElement | null): void;
  onMoreClick(click: RowMoreClick): void;
  onOpenMenu(id: string, focusTarget?: MenuFocusTarget): void;
  onOpenMenuFromContext(id: string, pointer?: { x: number; y: number }): void;
  onStartRename(id: string, mode: ConversationRenameMode): void;
  onRenameDraftChange(value: string): void;
  onCommitRename(): void;
  onCancelRename(reason: "escape" | "outside"): void;
};

function areConversationRowPropsEqual(prev: ConversationRowProps, next: ConversationRowProps): boolean {
  return (
    prev.isSelected === next.isSelected &&
    prev.menuOpen === next.menuOpen &&
    prev.isConfirming === next.isConfirming &&
    prev.isDeleteConfirmation === next.isDeleteConfirmation &&
    prev.isDeleting === next.isDeleting &&
    prev.isPinPending === next.isPinPending &&
    prev.isFolderPending === next.isFolderPending &&
    prev.isRenamePending === next.isRenamePending &&
    prev.hasMenu === next.hasMenu &&
    prev.hasDeleteDraft === next.hasDeleteDraft &&
    prev.canPopout === next.canPopout &&
    prev.canRename === next.canRename &&
    prev.rename === next.rename &&
    prev.renameLabels === next.renameLabels &&
    prev.deleteWarningId === next.deleteWarningId &&
    prev.popoutMode === next.popoutMode &&
    prev.onSelect === next.onSelect &&
    prev.onPopout === next.onPopout &&
    prev.onDelete === next.onDelete &&
    prev.onCancelDelete === next.onCancelDelete &&
    prev.onMoreButtonRef === next.onMoreButtonRef &&
    prev.onMoreClick === next.onMoreClick &&
    prev.onOpenMenu === next.onOpenMenu &&
    prev.onOpenMenuFromContext === next.onOpenMenuFromContext &&
    prev.onStartRename === next.onStartRename &&
    prev.onRenameDraftChange === next.onRenameDraftChange &&
    prev.onCommitRename === next.onCommitRename &&
    prev.onCancelRename === next.onCancelRename &&
    areConversationsEqual(prev.conversation, next.conversation)
  );
}

function RenameHint({ draft, labels }: { draft: ConversationRenameDraft; labels: ResolvedRenameLabels }): ReactElement {
  const maxLength = draft.maxLength ?? RENAME_DEFAULT_MAX_LENGTH;
  const length = Array.from(draft.value).length;
  const count = length >= RENAME_COUNT_THRESHOLD ? <span data-rename-count>{labels.charsLeft(maxLength - length)}</span> : null;
  if (draft.error) {
    return <small id="conversation-rename-hint" data-rename-hint-mode={draft.mode} data-rename-error="true" role="alert"><span>{draft.error}</span>{count}</small>;
  }
  return <small id="conversation-rename-hint" data-rename-hint-mode={draft.mode}>
    {draft.mode === "everyone" ? <Users size={12} aria-hidden /> : <Pencil size={12} aria-hidden />}
    <span>{draft.hint}</span>
    {draft.mode === "everyone" && draft.nicknameNote && <span data-rename-nickname-note>{draft.nicknameNote}</span>}
    {count}
  </small>;
}

function ConversationRowInner({
  conversation: c,
  isSelected,
  menuOpen,
  isConfirming,
  isDeleteConfirmation,
  isDeleting,
  isPinPending,
  isFolderPending,
  isRenamePending,
  hasMenu,
  hasDeleteDraft,
  canPopout,
  canRename,
  rename,
  renameLabels,
  deleteWarningId,
  popoutMode,
  onSelect,
  onPopout,
  onDelete,
  onCancelDelete,
  onMoreButtonRef,
  onMoreClick,
  onOpenMenu,
  onOpenMenuFromContext,
  onStartRename,
  onRenameDraftChange,
  onCommitRename,
  onCancelRename,
}: ConversationRowProps): ReactElement {
  const isRenaming = rename !== undefined;
  const keepVisible = isSelected || menuOpen || isConfirming || isDeleteConfirmation || isDeleting || isPinPending || isFolderPending || isRenamePending || isRenaming;
  const resolvedDeleteWarningId = deleteWarningId ?? `delete-draft-warning-${c.id}`;
  const originalName = c.originalName ?? c.name;
  const nicknamed = Boolean(c.hasNickname && c.originalName && c.originalName !== c.name);
  const renameKey = rename ? `${rename.id}\n${rename.mode}` : undefined;
  const rowRef = useRef<HTMLDivElement>(null);
  const selectRef = useRef<HTMLButtonElement>(null);
  const titleRef = useRef<HTMLElement>(null);
  const nameRef = useRef<HTMLSpanElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const focusedRenameKeyRef = useRef<string | undefined>(undefined);
  const wasRenamingRef = useRef(false);
  // Only Escape and commit hand focus back to the row; an outside press leaves focus where the user put it.
  const restoreFocusRef = useRef(false);
  // Set by an outside press on the select button, so that press's click does not select the row.
  const ignoreSelectClickRef = useRef(false);
  // Tears down the window listeners and timer of that one press, so a press with no click cannot swallow a later click.
  const gestureCleanupRef = useRef<(() => void) | null>(null);
  const setMoreRef = useCallback(
    (element: HTMLButtonElement | null) => {
      onMoreButtonRef(c.id, element);
    },
    [c.id, onMoreButtonRef],
  );
  const clearIgnoreSelectGesture = useCallback(() => {
    gestureCleanupRef.current?.();
    gestureCleanupRef.current = null;
    ignoreSelectClickRef.current = false;
  }, []);
  const startIgnoreSelectGesture = useCallback((initiatingPointerId: number) => {
    clearIgnoreSelectGesture();
    ignoreSelectClickRef.current = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const removeListeners = () => {
      window.removeEventListener("pointercancel", onPointerCancel, true);
      window.removeEventListener("pointerup", onPointerUp, true);
    };
    // A pointerup ends the press; its click, if any, follows in the same gesture, so the timer clears the flag only after that.
    // Other pointers (for example a second touch finger lifting) must not clear the flag before the cancelling press's click lands.
    function onPointerUp(upEvent: PointerEvent) {
      if (upEvent.pointerId !== initiatingPointerId) return;
      removeListeners();
      timer = setTimeout(clearIgnoreSelectGesture, 0);
    }
    function onPointerCancel(cancelEvent: PointerEvent) {
      if (cancelEvent.pointerId !== initiatingPointerId) return;
      clearIgnoreSelectGesture();
    }
    window.addEventListener("pointercancel", onPointerCancel, true);
    window.addEventListener("pointerup", onPointerUp, true);
    gestureCleanupRef.current = () => {
      removeListeners();
      clearTimeout(timer);
    };
  }, [clearIgnoreSelectGesture]);
  useEffect(() => () => gestureCleanupRef.current?.(), []);

  // Runs after every render while renaming, so the box follows title changes. Focus and select-all happen only on entering a (id, mode).
  useLayoutEffect(() => {
    if (!renameKey) {
      focusedRenameKeyRef.current = undefined;
      // The input unmounted with focus on it; hand focus back to the row so keyboard users keep their place.
      if (wasRenamingRef.current && restoreFocusRef.current && (!document.activeElement || document.activeElement === document.body)) selectRef.current?.focus({ preventScroll: true });
      wasRenamingRef.current = false;
      restoreFocusRef.current = false;
      return;
    }
    wasRenamingRef.current = true;
    if (rowRef.current && titleRef.current && nameRef.current) measureRenameBox(rowRef.current, titleRef.current, nameRef.current);
    const input = inputRef.current;
    if (input && focusedRenameKeyRef.current !== renameKey) {
      focusedRenameKeyRef.current = renameKey;
      input.focus({ preventScroll: true });
      input.select();
    }
  });

  useEffect(() => {
    const row = rowRef.current;
    const title = titleRef.current;
    const name = nameRef.current;
    if (!renameKey || !row || !title || !name || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => measureRenameBox(row, title, name));
    observer.observe(row);
    return () => observer.disconnect();
  }, [renameKey]);

  // A deliberate press anywhere outside the rename input cancels in both modes, including presses on this row's own controls.
  useEffect(() => {
    if (renameKey) clearIgnoreSelectGesture();
    if (!renameKey) return;
    const onPointerDown = (event: PointerEvent) => {
      if (event.target instanceof Node && inputRef.current?.contains(event.target)) return;
      // The cancelling press on the select button must not also select the row when its click lands.
      if (event.target instanceof Node && selectRef.current?.contains(event.target)) startIgnoreSelectGesture(event.pointerId);
      restoreFocusRef.current = false;
      onCancelRename("outside");
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    return () => document.removeEventListener("pointerdown", onPointerDown, true);
  }, [renameKey, onCancelRename, clearIgnoreSelectGesture, startIgnoreSelectGesture]);

  const handleRenameKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "Enter") {
      if (event.nativeEvent.isComposing || event.keyCode === 229) return;
      event.preventDefault();
      event.stopPropagation();
      restoreFocusRef.current = true;
      onCommitRename();
      return;
    }
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      restoreFocusRef.current = true;
      onCancelRename("escape");
    }
  };

  return (
    <li>
      <div
        ref={rowRef}
        className={`conversation-row ${isSelected ? "selected" : ""}`}
        data-conversation-row={c.id}
        data-row-menu={menuOpen ? "open" : isConfirming ? "confirming" : undefined}
        data-row-keep-visible={keepVisible ? "true" : undefined}
        data-row-rename={rename?.mode}
        onMouseDown={hasMenu && !isRenaming ? preventSecondaryMouseDown : undefined}
        onContextMenu={hasMenu && !isRenaming ? (event) => {
          event.preventDefault();
          if (isConfirming) return;
          const fromTouch = (event.nativeEvent as { pointerType?: string }).pointerType === "touch";
          onOpenMenuFromContext(c.id, fromTouch ? undefined : { x: event.clientX, y: event.clientY });
        } : undefined}
        onKeyDown={(event) => {
          // Keys typed in the rename input bubble here; they must not open the menu or start another rename.
          if (isRenaming) {
            // Shift+Tab can leave focus on the row, so Escape still cancels from there.
            if (event.key === "Escape") {
              event.preventDefault();
              event.stopPropagation();
              restoreFocusRef.current = true;
              onCancelRename("escape");
            }
            return;
          }
          if (isConfirming) return;
          if (canRename && event.key === "F2") {
            event.preventDefault();
            onStartRename(c.id, "me");
            return;
          }
          if (!hasMenu || !isMenuKey(event) || menuOpen) return;
          event.preventDefault();
          onOpenMenu(c.id);
        }}
      >
        <button
          ref={selectRef}
          type="button"
          data-conversation-id={c.id}
          className="conversation-select"
          aria-current={isSelected ? "location" : undefined}
          aria-keyshortcuts={hasMenu ? "Shift+F10" : undefined}
          onClick={() => {
            if (ignoreSelectClickRef.current) {
              clearIgnoreSelectGesture();
              return;
            }
            if (!isRenaming) onSelect(c.id);
          }}
        >
          <ContactAvatar {...(c.avatar ?? conversationAvatar({ id: c.id, name: originalName }))} size={36} className="avatar" />
          <span className="conversation-copy">
            <b ref={titleRef} title={nicknamed ? `${c.name}, ${c.originalName}` : c.name} className={isDeleteConfirmation ? "sr-only" : undefined}>{isPinPending
              ? <span className="conversation-pin-marker" data-conversation-pending="pin" role="img" aria-label="Saving pin"><Loader className="busy-indicator-icon" data-motion="live" size={12} aria-hidden /></span>
              : c.pinned && !c.draftOnly && <span className="conversation-pin-marker" role="img" aria-label="Pinned" title="Pinned"><Pin size={12} aria-hidden /></span>}{c.source && <span className="conversation-network-marker" data-network-marker={c.source.network} role="img" aria-label={c.source.label} title={c.source.label}><NetworkGlyph network={c.source.network} /></span>}<span data-conversation-name ref={nameRef}>{c.name}</span>{nicknamed && <span className="sr-only">{`, ${c.originalName}`}</span>}</b>
            {isDeleteConfirmation ? (
              <small id={resolvedDeleteWarningId} className="conversation-delete-warning" role="status">Deleting this draft permanently removes its text and attachments.</small>
            ) : rename && renameLabels ? <RenameHint draft={rename} labels={renameLabels} />
            : c.renameStatus ? <small data-conversation-rename-status={c.renameStatus.state}>{c.renameStatus.message}</small>
            : <small>{c.preview}</small>}
          </span>
          {c.unread > 0 && (
            <span aria-label={`${c.unread} unread messages`} className="unread">
              <span aria-hidden>{c.unread}</span>
            </span>
          )}
        </button>
        {rename && renameLabels && <input
          id="conversation-rename-input"
          ref={inputRef}
          type="text"
          className="conversation-rename-input"
          data-rename-for={c.id}
          data-rename-mode={rename.mode}
          value={rename.value}
          placeholder={rename.placeholder}
          aria-label={rename.mode === "everyone" ? renameLabels.everyoneInputLabel(c.originalName) : renameLabels.meInputLabel(originalName)}
          aria-describedby="conversation-rename-hint"
          aria-invalid={rename.error ? true : undefined}
          autoComplete="off"
          spellCheck={false}
          enterKeyHint="done"
          onChange={(event) => onRenameDraftChange(limitByCodePoints(event.currentTarget.value, rename.maxLength ?? RENAME_DEFAULT_MAX_LENGTH))}
          onKeyDown={handleRenameKeyDown}
        />}
        {(hasMenu || canPopout || hasDeleteDraft || isFolderPending || isRenamePending) && <div data-conversation-actions>
          {isFolderPending && <span className="conversation-pending" data-conversation-pending="folder" role="img" aria-label={`Saving change to ${c.name}`}><Loader className="busy-indicator-icon" data-motion="live" size={15} aria-hidden /></span>}
          {isRenamePending && <span className="conversation-pending" data-conversation-pending="rename" role="img" aria-label={`Saving name for ${c.name}`}><Loader className="busy-indicator-icon" data-motion="live" size={15} aria-hidden /></span>}
          {hasMenu && <button
            type="button"
            ref={setMoreRef}
            className="conversation-more"
            data-more-conversation-id={c.id}
            aria-label={`More actions for ${c.name}`}
            title="More actions"
            aria-haspopup="menu"
            aria-expanded={menuOpen}
            aria-controls={menuOpen ? CONVERSATION_ROW_MENU_ID : undefined}
            onClick={(event) => onMoreClick({ id: c.id, trigger: event.currentTarget, menuOpen, isConfirming })}
            onKeyDown={(event) => {
              if (menuOpen || isConfirming || (event.key !== "ArrowDown" && event.key !== "ArrowUp")) return;
              event.preventDefault();
              onOpenMenu(c.id, event.key === "ArrowUp" ? "last" : "first");
            }}
          ><Ellipsis size={15} aria-hidden /></button>}
          {hasDeleteDraft && <button
            type="button"
            className={`conversation-delete ${isDeleteConfirmation ? "confirming" : ""}`}
            data-delete-conversation-id={c.id}
            aria-describedby={isDeleteConfirmation ? resolvedDeleteWarningId : undefined}
            aria-label={`${isDeleteConfirmation ? "Confirm delete draft" : "Delete draft"} for ${c.name}`}
            title={isDeleteConfirmation ? "Confirm delete draft" : "Delete draft"}
            disabled={isDeleting}
            onBlur={() => isDeleteConfirmation && onCancelDelete()}
            onKeyDown={(event) => {
              if (event.key !== "Escape" || !isDeleteConfirmation) return;
              event.preventDefault();
              event.stopPropagation();
              onCancelDelete();
            }}
            onClick={(event) => {
              event.currentTarget.focus();
              onDelete(c.id);
            }}
          >
            {isDeleting ? <Loader className="busy-indicator-icon" data-motion="live" size={15} aria-hidden /> : <Trash2 size={16} aria-hidden />}
          </button>}
          {canPopout && <button type="button" className="conversation-popout" data-popout-conversation-id={c.id} aria-label={popoutMode === "bubble" ? "Open as chat bubble" : "Open in new window"} title={`Open ${c.name} ${popoutMode === "bubble" ? "as chat bubble" : "in new window"}`} onClick={() => onPopout(c.id)}><ExternalLink size={15} aria-hidden /></button>}
        </div>}
      </div>
    </li>
  );
}

const ConversationRow = memo(ConversationRowInner, areConversationRowPropsEqual);

export type ConversationListProps = {
  conversations: Conversation[];
  selectedId: string;
  onSelect(id: string): void;
  onPopout?(id: string): void;
  onDelete?(id: string): void;
  /** Requests the desired durable pin state for an established conversation. */
  onTogglePin?(id: string, pinned: boolean): void;
  actionsPaused?: boolean;
  onCancelDelete?(): void;
  deleteConfirmationId?: string;
  deletingId?: string;
  deleteWarningId?: string;
  pendingPinId?: string;
  /** Requests a folder change. `trigger` is the row's ⋯ button, which anchors any confirmation the caller opens. */
  onRequestFolderChange?(id: string, folder: ConversationFolder, trigger: HTMLButtonElement): void;
  pendingFolderId?: string;
  /** The row whose archive, spam or unblock confirmation hangs off its ⋯. */
  confirmingFolderId?: string;
  /** Closes that confirmation when its ⋯ is pressed again, like Cancel. */
  onDismissConfirmation?(): void;
  /** Inline rename in progress, owned by the caller. Only its row shows the input. */
  editingRename?: ConversationRenameDraft;
  /** The row whose rename is being saved; its ⋯ stays visible with a spinner. */
  pendingRenameId?: string;
  /** Starts a rename from the row menu or F2. Rename for me is "me", Rename for everyone is "everyone". */
  onStartRename?(id: string, mode: ConversationRenameMode): void;
  /** Clears a personal nickname ("Use original name"). */
  onClearNickname?(id: string): void;
  onRenameDraftChange?(value: string): void;
  onCommitRename?(): void;
  /** Escape cancels; a press outside the renaming row cancels too, in both modes. Focus loss never cancels. */
  onCancelRename?(reason: "escape" | "outside"): void;
  renameLabels?: ConversationRenameLabels;
  /** Shown when the list has no rows. */
  emptyLabel?: string;
  loading?: boolean;
  popoutMode?: PopoutMode;
};

export function ConversationList({
  conversations,
  selectedId,
  onSelect,
  onPopout,
  onDelete,
  onTogglePin,
  actionsPaused = false,
  onCancelDelete,
  deleteConfirmationId,
  deletingId,
  deleteWarningId,
  pendingPinId,
  onRequestFolderChange,
  pendingFolderId,
  confirmingFolderId,
  onDismissConfirmation,
  editingRename,
  pendingRenameId,
  onStartRename,
  onClearNickname,
  onRenameDraftChange,
  onCommitRename,
  onCancelRename,
  renameLabels,
  emptyLabel = "No conversations yet",
  loading = false,
  popoutMode = "bubble",
}: ConversationListProps): ReactElement {
  const [openMenu, setOpenMenu] = useState<OpenRowMenu>();
  const openMenuIdRef = useRef<string | undefined>(undefined);
  const moreButtons = useRef(new Map<string, HTMLButtonElement>());
  const onSelectRef = useRef(onSelect);
  onSelectRef.current = onSelect;
  const onPopoutRef = useRef(onPopout);
  onPopoutRef.current = onPopout;
  const onDeleteRef = useRef(onDelete);
  onDeleteRef.current = onDelete;
  const onCancelDeleteRef = useRef(onCancelDelete);
  onCancelDeleteRef.current = onCancelDelete;
  const onDismissConfirmationRef = useRef(onDismissConfirmation);
  onDismissConfirmationRef.current = onDismissConfirmation;
  const renameCallbacksRef = useRef({ onStartRename, onClearNickname, onRenameDraftChange, onCommitRename, onCancelRename });
  renameCallbacksRef.current = { onStartRename, onClearNickname, onRenameDraftChange, onCommitRename, onCancelRename };

  const canTogglePin = Boolean(onTogglePin);
  const canChangeFolder = Boolean(onRequestFolderChange);
  const canRename = Boolean(onStartRename);
  const canClearNickname = Boolean(onClearNickname);
  const hasPopoutHandler = Boolean(onPopout);
  const hasDeleteHandler = Boolean(onDelete);
  const labels = resolveRenameLabels(renameLabels);
  const menuConversation = openMenu ? conversations.find((c) => c.id === openMenu.id) : undefined;
  const menuEntries = menuConversation ? conversationRowMenuEntries(menuConversation, canTogglePin, canChangeFolder, canRename, canClearNickname, labels) : [];
  const menuShown = Boolean(openMenu?.trigger.isConnected && menuEntries.length);
  const unavailableReason = actionsPaused
    ? UPDATE_PAUSED_DESCRIPTION
    : pendingPinId !== undefined || pendingFolderId !== undefined || pendingRenameId !== undefined ? ROW_MENU_WAIT_REASON : undefined;

  const closeRowMenu = useCallback(() => {
    openMenuIdRef.current = undefined;
    setOpenMenu(undefined);
  }, []);

  // Close when the row leaves the list or loses its actions (vault lock, app lock, session change).
  useLayoutEffect(() => {
    if (openMenu && !menuShown) closeRowMenu();
  }, [closeRowMenu, openMenu, menuShown]);

  const openRowMenu = useCallback(({ id, pointer, focusTarget = "first" }: RowMenuOpenRequest) => {
    const trigger = moreButtons.current.get(id);
    if (!trigger) return;
    openMenuIdRef.current = id;
    setOpenMenu({
      id,
      trigger,
      anchor: pointer ? { kind: "point", ...pointer } : { kind: "button", element: trigger },
      fromPointer: Boolean(pointer),
      previousFocus: document.activeElement,
      focusLast: focusTarget === "last",
    });
  }, []);

  const handleSelect = useCallback((id: string) => {
    onSelectRef.current(id);
  }, []);

  const handlePopout = useCallback((id: string) => {
    onPopoutRef.current?.(id);
  }, []);

  const handleDelete = useCallback((id: string) => {
    onDeleteRef.current?.(id);
  }, []);

  const handleCancelDelete = useCallback(() => {
    onCancelDeleteRef.current?.();
  }, []);

  const handleStartRename = useCallback((id: string, mode: ConversationRenameMode) => {
    renameCallbacksRef.current.onStartRename?.(id, mode);
  }, []);

  const handleRenameDraftChange = useCallback((value: string) => {
    renameCallbacksRef.current.onRenameDraftChange?.(value);
  }, []);

  const handleCommitRename = useCallback(() => {
    renameCallbacksRef.current.onCommitRename?.();
  }, []);

  const handleCancelRename = useCallback((reason: "escape" | "outside") => {
    renameCallbacksRef.current.onCancelRename?.(reason);
  }, []);

  const handleMoreButtonRef = useCallback((id: string, element: HTMLButtonElement | null) => {
    if (element) moreButtons.current.set(id, element);
    else moreButtons.current.delete(id);
  }, []);

  const handleMoreClick = useCallback(({ id, trigger, menuOpen: rowMenuOpen, isConfirming: rowIsConfirming }: RowMoreClick) => {
    if (rowMenuOpen || openMenuIdRef.current === id) {
      closeRowMenu();
      trigger.focus();
      return;
    }
    if (rowIsConfirming && onDismissConfirmationRef.current) {
      onDismissConfirmationRef.current();
      trigger.focus();
      return;
    }
    openRowMenu({ id });
  }, [closeRowMenu, openRowMenu]);

  const handleOpenMenu = useCallback((id: string, focusTarget: MenuFocusTarget = "first") => {
    if (openMenuIdRef.current === id) return;
    openRowMenu({ id, focusTarget });
  }, [openRowMenu]);

  const handleOpenMenuFromContext = useCallback((id: string, pointer?: { x: number; y: number }) => {
    // Shift+F10 and the ContextMenu key fire contextmenu after their keydown already opened the menu.
    if (openMenuIdRef.current === id) return;
    openRowMenu({ id, pointer });
  }, [openRowMenu]);

  const focusAfterMenu = (menu: OpenRowMenu) => {
    const previous = menu.previousFocus;
    const target = menu.fromPointer && previous instanceof HTMLElement && previous.isConnected && previous !== document.body ? previous : menu.trigger;
    target.focus();
  };
  const dismissMenu = (reason: ConversationRowMenuDismissal) => {
    if (!openMenu) return;
    closeRowMenu();
    if (reason === "escape") focusAfterMenu(openMenu);
    if (reason === "tab") openMenu.trigger.focus();
  };
  // Focus moves before the action runs, so App's pin focus restore sees the ⋯ as the origin.
  const chooseMenuItem = (item: ConversationRowMenuItem) => {
    if (!openMenu) return;
    closeRowMenu();
    focusAfterMenu(openMenu);
    if (item.action === "pin" || item.action === "unpin") {
      onTogglePin?.(openMenu.id, item.action === "pin");
      return;
    }
    if (item.action === "rename-me" || item.action === "rename-everyone") {
      handleStartRename(openMenu.id, item.action === "rename-everyone" ? "everyone" : "me");
      return;
    }
    if (item.action === "clear-nickname") {
      onClearNickname?.(openMenu.id);
      return;
    }
    const folder = FOLDER_TARGETS[item.action];
    if (folder) onRequestFolderChange?.(openMenu.id, folder, openMenu.trigger);
  };

  return (
    <nav id="conversation-list" aria-label="Conversations" aria-busy={loading}>
      <ul id="conversation-list-rows" role="list">
        {loading ? (
          <li className="sidebar-empty">Loading conversations…</li>
        ) : conversations.length ? (
          conversations.map((c) => {
            const isDeleteConfirmation = deleteConfirmationId === c.id;
            const hasMenu = hasConversationRowMenu(c, canTogglePin, canChangeFolder, canRename);
            const isRenaming = editingRename?.id === c.id;
            return (
              <ConversationRow
                key={c.id}
                conversation={c}
                isSelected={selectedId === c.id}
                menuOpen={menuShown && openMenu?.id === c.id}
                isConfirming={hasMenu && confirmingFolderId === c.id}
                isDeleteConfirmation={isDeleteConfirmation}
                isDeleting={deletingId === c.id}
                isPinPending={pendingPinId === c.id}
                isFolderPending={pendingFolderId === c.id}
                isRenamePending={pendingRenameId === c.id || c.renameStatus?.state === "sending"}
                hasMenu={hasMenu}
                hasDeleteDraft={Boolean(c.recipientlessDraft && c.draftOnly && hasDeleteHandler)}
                // Network conversations have no popout (ux.md §9 feature matrix: floating heads are not offered).
                canPopout={hasPopoutHandler && !c.source}
                canRename={canRenameRow(c, canRename)}
                rename={isRenaming ? editingRename : undefined}
                renameLabels={isRenaming ? labels : undefined}
                deleteWarningId={isDeleteConfirmation ? deleteWarningId : undefined}
                popoutMode={popoutMode}
                onSelect={handleSelect}
                onPopout={handlePopout}
                onDelete={handleDelete}
                onCancelDelete={handleCancelDelete}
                onMoreButtonRef={handleMoreButtonRef}
                onMoreClick={handleMoreClick}
                onOpenMenu={handleOpenMenu}
                onOpenMenuFromContext={handleOpenMenuFromContext}
                onStartRename={handleStartRename}
                onRenameDraftChange={handleRenameDraftChange}
                onCommitRename={handleCommitRename}
                onCancelRename={handleCancelRename}
              />
            );
          })
        ) : (
          <li className="sidebar-empty">{emptyLabel}</li>
        )}
      </ul>
      {menuShown && openMenu && menuConversation && <ConversationRowMenu
        conversationId={menuConversation.id}
        conversationName={menuConversation.name}
        entries={menuEntries}
        anchor={openMenu.anchor}
        trigger={openMenu.trigger}
        unavailableReason={unavailableReason}
        focusLast={openMenu.focusLast}
        onSelect={chooseMenuItem}
        onDismiss={dismissMenu}
      />}
    </nav>
  );
}
