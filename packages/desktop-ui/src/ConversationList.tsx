import type { MouseEvent, ReactElement } from "react";
import { memo, useCallback, useLayoutEffect, useRef, useState } from "react";
import { Archive, ArchiveRestore, Ellipsis, ExternalLink, Loader, Pin, PinOff, ShieldAlert, ShieldCheck, Trash2 } from "lucide-react";
import { UPDATE_PAUSED_DESCRIPTION } from "./updatePausedCopy";
import { ConversationRowMenu, CONVERSATION_ROW_MENU_ID, type ConversationRowMenuAction, type ConversationRowMenuAnchor, type ConversationRowMenuDismissal, type ConversationRowMenuEntry, type ConversationRowMenuItem } from "./ConversationRowMenu";
import { ContactAvatar } from "./ContactAvatar";
import { NetworkGlyph } from "./network-icons";
import { conversationAvatar, type AvatarIdentity } from "./avatar";
import type { ConversationFolder } from "./bridge-contracts";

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
};
export type PopoutMode = "bubble" | "window";
export function isPopoutMode(value: unknown): value is PopoutMode {
  return value === "bubble" || value === "window";
}

const ROW_MENU_WAIT_REASON = "Waiting for the last change to save.";
type FolderActionKind = "archive" | "restore" | "spam" | "notSpam";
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

function hasConversationRowMenu(c: Conversation, canTogglePin: boolean, canChangeFolder: boolean): boolean {
  return canPinRow(c, canTogglePin) || canChangeRowFolder(c, canChangeFolder);
}

/** The row's pin and folder actions in menu order. Empty means no ⋯ and no right-click menu. */
function conversationRowMenuEntries(c: Conversation, canTogglePin: boolean, canChangeFolder: boolean): ConversationRowMenuEntry[] {
  const folder = c.folder ?? "inbox";
  const pinItems: ConversationRowMenuItem[] = canPinRow(c, canTogglePin) ? [c.pinned ? UNPIN_ITEM : PIN_ITEM] : [];
  const folderItems: ConversationRowMenuItem[] = canChangeRowFolder(c, canChangeFolder)
    ? folderActionsFor(folder).map((kind) => (kind === "notSpam" && c.folderReason === "blocked" ? BLOCKED_NOT_SPAM_ITEM : FOLDER_MENU_ITEMS[kind]))
    : [];
  return pinItems.length && folderItems.length ? [...pinItems, "separator" as const, ...folderItems] : [...pinItems, ...folderItems];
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
  hasMenu: boolean;
  hasDeleteDraft: boolean;
  canPopout: boolean;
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
    prev.hasMenu === next.hasMenu &&
    prev.hasDeleteDraft === next.hasDeleteDraft &&
    prev.canPopout === next.canPopout &&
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
    areConversationsEqual(prev.conversation, next.conversation)
  );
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
  hasMenu,
  hasDeleteDraft,
  canPopout,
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
}: ConversationRowProps): ReactElement {
  const keepVisible = isSelected || menuOpen || isConfirming || isDeleteConfirmation || isDeleting || isPinPending || isFolderPending;
  const resolvedDeleteWarningId = deleteWarningId ?? `delete-draft-warning-${c.id}`;
  const setMoreRef = useCallback(
    (element: HTMLButtonElement | null) => {
      onMoreButtonRef(c.id, element);
    },
    [c.id, onMoreButtonRef],
  );

  return (
    <li>
      <div
        className={`conversation-row ${isSelected ? "selected" : ""}`}
        data-conversation-row={c.id}
        data-row-menu={menuOpen ? "open" : isConfirming ? "confirming" : undefined}
        data-row-keep-visible={keepVisible ? "true" : undefined}
        onMouseDown={hasMenu ? preventSecondaryMouseDown : undefined}
        onContextMenu={hasMenu ? (event) => {
          event.preventDefault();
          if (isConfirming) return;
          const fromTouch = (event.nativeEvent as { pointerType?: string }).pointerType === "touch";
          onOpenMenuFromContext(c.id, fromTouch ? undefined : { x: event.clientX, y: event.clientY });
        } : undefined}
        onKeyDown={hasMenu ? (event) => {
          if (!isMenuKey(event) || menuOpen || isConfirming) return;
          event.preventDefault();
          onOpenMenu(c.id);
        } : undefined}
      >
        <button
          type="button"
          data-conversation-id={c.id}
          className="conversation-select"
          aria-current={isSelected ? "location" : undefined}
          aria-keyshortcuts={hasMenu ? "Shift+F10" : undefined}
          onClick={() => onSelect(c.id)}
        >
          <ContactAvatar {...(c.avatar ?? conversationAvatar({ id: c.id, name: c.name }))} size={36} className="avatar" />
          <span className="conversation-copy">
            <b title={c.name} className={isDeleteConfirmation ? "sr-only" : undefined}>{isPinPending
              ? <span className="conversation-pin-marker" data-conversation-pending="pin" role="img" aria-label="Saving pin"><Loader className="busy-indicator-icon" data-motion="live" size={12} aria-hidden /></span>
              : c.pinned && !c.draftOnly && <span className="conversation-pin-marker" role="img" aria-label="Pinned" title="Pinned"><Pin size={12} aria-hidden /></span>}{c.source && <span className="conversation-network-marker" data-network-marker={c.source.network} role="img" aria-label={c.source.label} title={c.source.label}><NetworkGlyph network={c.source.network} /></span>}{c.name}</b>
            {isDeleteConfirmation ? (
              <small id={resolvedDeleteWarningId} className="conversation-delete-warning" role="status">Deleting this draft permanently removes its text and attachments.</small>
            ) : <small>{c.preview}</small>}
          </span>
          {c.unread > 0 && (
            <span aria-label={`${c.unread} unread messages`} className="unread">
              <span aria-hidden>{c.unread}</span>
            </span>
          )}
        </button>
        {(hasMenu || canPopout || hasDeleteDraft || isFolderPending) && <div data-conversation-actions>
          {isFolderPending && <span className="conversation-pending" data-conversation-pending="folder" role="img" aria-label={`Saving change to ${c.name}`}><Loader className="busy-indicator-icon" data-motion="live" size={15} aria-hidden /></span>}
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

  const canTogglePin = Boolean(onTogglePin);
  const canChangeFolder = Boolean(onRequestFolderChange);
  const hasPopoutHandler = Boolean(onPopout);
  const hasDeleteHandler = Boolean(onDelete);
  const menuConversation = openMenu ? conversations.find((c) => c.id === openMenu.id) : undefined;
  const menuEntries = menuConversation ? conversationRowMenuEntries(menuConversation, canTogglePin, canChangeFolder) : [];
  const menuShown = Boolean(openMenu?.trigger.isConnected && menuEntries.length);
  const unavailableReason = actionsPaused
    ? UPDATE_PAUSED_DESCRIPTION
    : pendingPinId !== undefined || pendingFolderId !== undefined ? ROW_MENU_WAIT_REASON : undefined;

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
            const hasMenu = hasConversationRowMenu(c, canTogglePin, canChangeFolder);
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
                hasMenu={hasMenu}
                hasDeleteDraft={Boolean(c.recipientlessDraft && c.draftOnly && hasDeleteHandler)}
                // Network conversations have no popout (ux.md §9 feature matrix: floating heads are not offered).
                canPopout={hasPopoutHandler && !c.source}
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
