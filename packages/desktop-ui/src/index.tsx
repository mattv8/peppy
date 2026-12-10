import { UPDATE_PAUSED_DESCRIPTION } from "./updatePausedCopy";
import { NetworkGlyph } from "./network-icons";
import { ConversationRowMenu, CONVERSATION_ROW_MENU_ID, type ConversationRowMenuAction, type ConversationRowMenuAnchor, type ConversationRowMenuDismissal, type ConversationRowMenuEntry, type ConversationRowMenuItem } from "./ConversationRowMenu";
import type { ClipboardEvent, KeyboardEvent, MouseEvent, PointerEvent, ReactElement, ReactNode, Ref, RefObject } from "react";
import { createContext, memo, useCallback, useContext, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import {
  Archive,
  ArchiveRestore,
  Check,
  Bell,
  Clock,
  Ellipsis,
  ExternalLink,
  GripVertical,
  Info,
  Loader,
  LoaderCircle,
  Maximize2,
  MessageCircle,
  MessageSquarePlus,
  Minus,
  Paperclip,
  PanelLeft,
  Pin,
  PinOff,
  SendHorizontal,
  Settings,
  ShieldAlert,
  ShieldCheck,
  Smartphone,
  Square,
  SquarePen,
  Trash2,
  User,
  Users,
  X,
} from "lucide-react";
import {
  formatPhoneInput,
  formatPhoneNumber,
  normalizePhoneNumber,
} from "./phone";
import { conversationAvatar, seedKey, type AvatarIdentity } from "./avatar";
import { ContactAvatar } from "./ContactAvatar";
import { ComposerAttachmentTray, type Attachment, type AttachmentLayout } from "./ComposerAttachmentTray";
import {
  MAX_COMPOSER_ATTACHMENTS,
  MAX_COMPOSER_ATTACHMENT_SIZE_LABEL,
  extractComposerPaste,
} from "./composerPaste";
import type { DraftAttachmentState } from "./bridge-contracts";
import { formatComposerReason, InlineStatus, type InlineStatusItem, type InlineStatusLabels } from "./InlineStatus";
export { ActionMenu } from "./ActionMenu";
export type { ActionMenuAnchor, ActionMenuDismissal, ActionMenuEntry, ActionMenuItem, ActionMenuProps } from "./ActionMenu";
export { ComposerAttachmentTray, type Attachment, type AttachmentLayout } from "./ComposerAttachmentTray";
export {
  MAX_COMPOSER_ATTACHMENTS,
  MAX_COMPOSER_ATTACHMENT_BYTES,
  MAX_COMPOSER_ATTACHMENT_SIZE_LABEL,
  extractComposerPaste,
  type ComposerPaste,
  type ComposerPasteRejection,
} from "./composerPaste";
export type { DraftAttachmentState };
export { BusyIndicator } from "./BusyIndicator";
export { ReplyChip, type ReplyChipProps } from "./ReplyChip";
export { formatComposerReason, InlineStatus, type InlineStatusAction, type InlineStatusItem, type InlineStatusLabels, type InlineStatusTone } from "./InlineStatus";
import type { ConversationFolder } from "./bridge-contracts";
export { TonePicker, TONE_PRESETS, type TonePickerProps } from "./TonePicker";
export { ToneOverridesProvider, incomingToneSeed, toneIndex, toneStyle, useToneOverrides, useToneStyle, type ToneOverrides } from "./tone";
export { OmniSearch, type OmniNotificationHit, type OmniNotificationResults, type OmniSearchProps, type OmniSearchScope, type OmniTextSegment } from "./OmniSearch";
export { ResizeHandle, type ResizeHandleProps } from "./ResizeHandle";
export { SyncProgress, SHOW_DELAY_MS, snapshotCounts, updateCounts, type SyncProgressProps } from "./SyncProgress";
export { canonicalCount } from "./canonicalCount";
export { errorCode, errorMessage } from "./errorCode";
export { UPDATE_ANNOUNCEMENT, UPDATE_COMPLETE_ANNOUNCEMENT, UPDATE_COMPLETE_TITLE, UPDATE_COMPOSER_DETAIL, UPDATE_COMPOSER_MESSAGE, UPDATE_CONTACTS_NOTE, UPDATE_DETAIL, UPDATE_ERROR, UPDATE_LABEL, UPDATE_NOTIFICATION_NOTE, UPDATE_PAUSED_DESCRIPTION, UPDATE_REPLY_REASON, UPDATE_SEND_FAILURE, UPDATE_SEND_REASON, UPDATE_STATUS_TERM, UPDATE_TITLE } from "./updatePausedCopy";
export { AttachmentStorageSettings, attachmentStorageRemovalText, type AttachmentStorageCopy, type AttachmentStorageSettingsProps, type StoragePurchaseProps, type StoragePurchaseState } from "./AttachmentStorageSettings";
export { BillingElsewhereNotice, type BillingElsewhereCopy, type BillingElsewhereNoticeProps, type BillingElsewhereVariant } from "./BillingElsewhereNotice";
export { StorePlanOptions, type StorePlanOptionsCopy, type StorePlanOptionsProps, type StorePlanState } from "./StorePlanOptions";
export { AgentBrandIcon, type AgentBrandIconProps, type AgentBrandId } from "./AgentBrandIcon";
export { Modal, type ModalProps } from "./Modal";
export { installOverlayScrollbars, OVERLAY_SCROLL_HIDE_DELAY } from "./overlayScroll";
export {
  canonicalRecipientAddress,
  formatPhoneInput,
  formatPhoneNumber,
  isValidPhoneNumber,
  normalizePhoneNumber,
} from "./phone";
import "./styles.css";
import "./avatar-palette.generated.css";
export { CircleCheck, Eye, EyeOff, Pencil, RefreshCw, Send, SmilePlus, Timer } from "lucide-react";
export { NetworkGlyph } from "./network-icons";
// ux.md §0 plugin and connector icons.
export { Database, Globe, List, MessageSquareText, Puzzle, Settings } from "lucide-react";
export { ContactAvatar } from "./ContactAvatar";
export {
  AVATAR_PALETTE_SIZE,
  contactSeed,
  conversationAvatar,
  initials,
  paletteIndex,
  seedKey,
  type AvatarIdentity,
  type AvatarKind,
} from "./avatar";
export {
  formatDateTime,
  formatElapsedShort,
  formatRelativeTime,
  isoDateTime,
  toDate,
  type DateTimeFormatOptions,
  type DateTimeInput,
} from "./datetime";
export {
  Archive,
  ArchiveRestore,
  Bell,
  BellOff,
  Check,
  CheckCheck,
  CheckCircle,
  CircleAlert,
  CircleHelp,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Clock,
  Copy,
  Download,
  ExternalLink,
  FileText,
  Ellipsis,
  CircleX,
  FlaskConical,
  History,
  Image,
  Info,
  ImageDown,
  ImageOff,
  Layers,
  Link,
  ListFilter,
  Loader2,
  Lock,
  LockKeyhole,
  LockOpen,
  Palette,
  MessageSquare,
  MessageSquarePlus,
  Minus,
  Plus,
  Radio,
  PhoneOff,
  Reply,
  RotateCw,
  Search,
  ShieldAlert,
  ShieldCheck,
  Smartphone,
  SquarePen,
  Trash2,
  TriangleAlert,
  User,
  UserMinus,
  UserPlus,
  Users,
  WifiOff,
  X,
} from "lucide-react";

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

export type StatusTone = "neutral" | "ok" | "warning" | "error";
export type PanelStatus = { tone: StatusTone; summary: string; details: ReactNode };
export type NavigationView = "conversations" | "notifications" | "settings" | "contacts";
export type NavigationTarget = NavigationView | `plugin:${string}`;
export type NavigationItem = { id: string; label: string; icon: ReactNode; badge?: number };
/** The More button for plugin views that do not fit the navigation. Only this id is non-plugin. */
export type NavigationOverflowTarget = "plugin-overflow";
export type NavigationExtraItem = Omit<NavigationItem, "id"> & { id: `plugin:${string}` | NavigationOverflowTarget };
export type NavigationPosition = "side-rail" | "title-bar";
export type PopoutMode = "bubble" | "window";

export function isNavigationPosition(value: unknown): value is NavigationPosition {
  return value === "side-rail" || value === "title-bar";
}

export function isPopoutMode(value: unknown): value is PopoutMode {
  return value === "bubble" || value === "window";
}

export function StatusPopover({ tone, summary, children }: { tone: StatusTone; summary: string; children?: ReactNode }): ReactElement {
  const panelId = `status-panel-${useId()}`;
  const wrapperRef = useRef<HTMLDivElement>(null);
  const hoverTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const suppressReopenRef = useRef(false);
  const announcedSummaryRef = useRef(summary);
  const [open, setOpen] = useState(false);
  const [pinned, setPinned] = useState(false);
  const [announcedSummary, setAnnouncedSummary] = useState(summary);
  const clearHoverTimer = () => {
    if (hoverTimerRef.current !== null) clearTimeout(hoverTimerRef.current);
    hoverTimerRef.current = null;
  };
  const dismiss = () => {
    clearHoverTimer();
    suppressReopenRef.current = true;
    setPinned(false);
    setOpen(false);
  };
  useEffect(() => () => clearHoverTimer(), []);
  useEffect(() => {
    if (!open && summary !== announcedSummaryRef.current) {
      announcedSummaryRef.current = summary;
      setAnnouncedSummary(summary);
    }
  }, [open, summary]);
  useEffect(() => {
    if (!open) return;
    const onDocumentPointerDown = (event: globalThis.PointerEvent) => {
      if (event.target instanceof Node && !wrapperRef.current?.contains(event.target)) dismiss();
    };
    const onDocumentKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") dismiss();
    };
    document.addEventListener("pointerdown", onDocumentPointerDown);
    document.addEventListener("keydown", onDocumentKeyDown);
    return () => {
      document.removeEventListener("pointerdown", onDocumentPointerDown);
      document.removeEventListener("keydown", onDocumentKeyDown);
    };
  }, [open]);
  const openAfterHoverDelay = () => {
    clearHoverTimer();
    suppressReopenRef.current = false;
    hoverTimerRef.current = setTimeout(() => {
      hoverTimerRef.current = null;
      if (!suppressReopenRef.current) setOpen(true);
    }, 120);
  };
  const closeAfterHoverDelay = () => {
    if (pinned) return;
    clearHoverTimer();
    hoverTimerRef.current = setTimeout(() => {
      hoverTimerRef.current = null;
      if (!pinned) setOpen(false);
    }, 200);
  };
  return <div
    ref={wrapperRef}
    data-status-popover
    onPointerEnter={openAfterHoverDelay}
    onPointerLeave={closeAfterHoverDelay}
    onFocusCapture={(event) => {
      if (event.relatedTarget instanceof Node && wrapperRef.current?.contains(event.relatedTarget)) return;
      clearHoverTimer();
      suppressReopenRef.current = false;
      setOpen(true);
    }}
    onBlurCapture={(event) => {
      if (pinned || (event.relatedTarget instanceof Node && wrapperRef.current?.contains(event.relatedTarget))) return;
      dismiss();
    }}
  >
    <button type="button" data-status-trigger data-status-tone={tone} aria-label={`Status: ${summary}`} aria-controls={panelId} aria-expanded={open} onClick={() => {
      clearHoverTimer();
      if (pinned) dismiss();
      else {
        suppressReopenRef.current = false;
        setPinned(true);
        setOpen(true);
      }
    }}>
      <span className="connection-dot" aria-hidden />
    </button>
    <div id={panelId} data-status-panel role="region" aria-label="Status details" hidden={!open}>{children}</div>
    <span data-status-announcement className="sr-only" role="status">{announcedSummary}</span>
  </div>;
}

export function ConnectionDot({ state, label, serverUnreachable = false }: { state: string; label: string; serverUnreachable?: boolean }): ReactElement {
  return <span role="status" aria-label={label} title={label} data-connection-state={state} data-server-unreachable={serverUnreachable || undefined}>
    <span className="connection-dot" aria-hidden />
  </span>;
}

export type RecipientChip = { id: string; label: string; avatarUrl?: string; avatarSeed?: string; avatarName?: string };
/** A contact phone offered while typing; `id` is the phone address that becomes the recipient. */
export type RecipientSuggestion = { id: string; rowId?: string; label: string; detail?: string; avatarUrl?: string; avatarSeed?: string; avatarName?: string };
export type RecipientPosition = { x: number; y: number };
const RecipientSuggestionsContext = createContext<RefObject<(() => boolean) | null> | null>(null);
export type RecipientChipInputProps = {
  recipients: RecipientChip[];
  onCommit(ids: string[]): void;
  searchContacts?(query: string): Promise<RecipientSuggestion[]>;
  onSuggestionChosen?(suggestion: RecipientSuggestion): void;
  onPendingChange?(pending: boolean): void;
  hint?: string;
  inputLabel?: string;
  placeholder?: string;
  emptyPlaceholder?: string;
  listLabel?: string;
  chipsId?: string;
  hintId?: string;
  errorId?: string;
  id?: string;
  inputRef?: Ref<HTMLInputElement>;
  /** The text input's id, so an owning form's <label for> can name it. */
  inputId?: string;
  /** Names the text input by another element (its id), in place of the inputLabel text. */
  inputLabelledBy?: string;
  /** Marks the input invalid for an owning form's field error (aria-invalid). */
  invalid?: boolean;
  /** Extra description ids for the input, appended after the hint and error ids. */
  describedBy?: string;
  /** Shows the hint as visible muted text instead of screen-reader-only text. */
  hintVisible?: boolean;
  /** "standalone" draws its own bordered field; "inline" (default) is the composer's recipient rail. */
  variant?: "inline" | "standalone";
  maxRecipients?: number;
  onLimit?(): void;
  /** Each change discards the field's uncommitted text and suppresses blur-commit until the field is focused or typed in again. */
  discardSignal?: number;
};

type RecipientSuggestionRow = { suggestion: RecipientSuggestion; rowId: string };

function recipientSuggestionRows(suggestions: RecipientSuggestion[]): RecipientSuggestionRow[] {
  const occurrences = new Map<string, number>();
  return suggestions.map((suggestion) => {
    const content = suggestion.rowId ?? JSON.stringify([
      suggestion.id,
      suggestion.label,
      suggestion.detail ?? "",
      suggestion.avatarUrl ?? "",
      suggestion.avatarSeed ?? "",
      suggestion.avatarName ?? "",
    ]);
    const occurrence = occurrences.get(content) ?? 0;
    occurrences.set(content, occurrence + 1);
    return { suggestion, rowId: occurrence ? `${content}:${occurrence}` : content };
  });
}

function recipientSuggestionOptionId(listId: string, rowId: string): string {
  return `${listId}-recipient-${encodeURIComponent(rowId)}`;
}

export function isRecipientPosition(value: unknown): value is RecipientPosition {
  return typeof value === "object" && value !== null
    && Number.isFinite((value as RecipientPosition).x) && (value as RecipientPosition).x >= 0
    && Number.isFinite((value as RecipientPosition).y) && (value as RecipientPosition).y >= 0;
}

function recipientLabel(label: string): string {
  return normalizePhoneNumber(label) ? formatPhoneNumber(label) : label;
}

function selectionForDigitCount(value: string, digits: number): number {
  if (!digits) return 0;
  let seen = 0;
  for (let index = 0; index < value.length; index += 1) {
    if (/\d/.test(value[index])) seen += 1;
    if (seen === digits) return index + 1;
  }
  return value.length;
}

export function RecipientChipInput({
  recipients,
  onCommit,
  searchContacts,
  onSuggestionChosen,
  onPendingChange,
  hint,
  inputLabel = "Recipients",
  placeholder = "Add",
  emptyPlaceholder = "Add phone number",
  listLabel = "Recipient list",
  chipsId,
  hintId,
  errorId,
  id,
  inputRef: externalInputRef,
  inputId,
  inputLabelledBy,
  invalid = false,
  describedBy,
  hintVisible = false,
  variant = "inline",
  maxRecipients,
  onLimit,
  discardSignal = 0,
}: RecipientChipInputProps): ReactElement {
  const inputRef = useRef<HTMLInputElement>(null);
  // A discarded token must not come back on the focus move that follows a close: blur-commit waits for the next focus or keystroke.
  const suppressBlurCommitRef = useRef(false);
  const chipsRef = useRef<HTMLUListElement>(null);
  const pendingFocusRef = useRef<{ target: string } | null>(null);
  const dismissSuggestionsRef = useContext(RecipientSuggestionsContext);
  const generatedId = useId();
  const resolvedChipsId = chipsId ?? `${generatedId}-recipient-chips`;
  const resolvedHintId = hintId ?? `${generatedId}-recipient-hint`;
  const resolvedErrorId = errorId ?? `${generatedId}-recipient-error`;
  const [value, setValue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const pendingSelectionRef = useRef<number | null>(null);
  const skipBlurCommitRef = useRef(false);
  const [suggestions, setSuggestions] = useState<RecipientSuggestion[]>([]);
  const [activeSuggestion, setActiveSuggestion] = useState(0);
  const searchSeqRef = useRef(0);
  const suggestionListId = useId();
  const suggestionRows = recipientSuggestionRows(suggestions);
  useLayoutEffect(() => {
    if (!dismissSuggestionsRef) return;
    dismissSuggestionsRef.current = () => {
      if (!suggestions.length) return false;
      searchSeqRef.current += 1;
      setSuggestions([]);
      return true;
    };
    return () => { dismissSuggestionsRef.current = null; };
  }, [dismissSuggestionsRef, suggestions]);
  const recipientIds = recipients.map((recipient) => recipient.id).join("\n");
  const chosenRecipientIds = new Set(recipients.map((recipient) => recipient.id));
  const searchRef = useRef(searchContacts);
  searchRef.current = searchContacts;
  const canSearch = Boolean(searchContacts);
  const setInputRef = (node: HTMLInputElement | null) => {
    inputRef.current = node;
    if (typeof externalInputRef === "function") externalInputRef(node);
    else if (externalInputRef) externalInputRef.current = node;
  };

  useEffect(() => {
    const query = value.trim();
    const request = ++searchSeqRef.current;
    const search = searchRef.current;
    if (!canSearch || !search || !query) {
      setSuggestions([]);
      return;
    }
    const timer = setTimeout(() => {
      void search(query)
        .then((found) => {
          if (request !== searchSeqRef.current) return;
          const chosen = new Set(recipientIds.split("\n"));
          setSuggestions(found.filter((item) => !chosen.has(item.id)).slice(0, 20));
          setActiveSuggestion(0);
        })
        .catch(() => {
          if (request === searchSeqRef.current) setSuggestions([]);
        });
    }, 120);
    return () => clearTimeout(timer);
  }, [canSearch, value, recipientIds]);

  useEffect(() => {
    onPendingChange?.(Boolean(value));
  }, [onPendingChange, value]);
  useLayoutEffect(() => {
    const selection = pendingSelectionRef.current;
    if (selection === null || !inputRef.current) return;
    inputRef.current.setSelectionRange(selection, selection);
    pendingSelectionRef.current = null;
  }, [value]);
  useLayoutEffect(() => {
    const request = pendingFocusRef.current;
    if (!request) return;
    pendingFocusRef.current = null;
    const { target } = request;
    if (target === "input") {
      if (!inputRef.current) return;
      inputRef.current.focus();
    } else {
      const chip = Array.from(chipsRef.current?.querySelectorAll<HTMLElement>("[data-recipient-id]") ?? []).find((item) => item.dataset.recipientId === target);
      const button = chip?.querySelector<HTMLButtonElement>("[data-recipient-remove]");
      if (!button) return;
      button.focus();
    }
  });
  const requestFocus = (target: string) => {
    const request = { target };
    pendingFocusRef.current = request;
    queueMicrotask(() => {
      if (pendingFocusRef.current === request) pendingFocusRef.current = null;
    });
  };

  const chooseSuggestion = (suggestion: RecipientSuggestion) => {
    if (!chosenRecipientIds.has(suggestion.id) && maxRecipients !== undefined && recipients.length >= maxRecipients) {
      onLimit?.();
      return;
    }
    searchSeqRef.current += 1;
    setSuggestions([]);
    onSuggestionChosen?.(suggestion);
    if (!chosenRecipientIds.has(suggestion.id)) {
      if (inputRef.current === document.activeElement && maxRecipients !== undefined && recipients.length + 1 >= maxRecipients) requestFocus(suggestion.id);
      onCommit([...recipients.map((recipient) => recipient.id), suggestion.id]);
    }
    setError(null);
    setValue("");
    inputRef.current?.focus();
  };
  const commitTokens = (text: string, keepTrailing = false, fromBlur = false) => {
    const pieces = text.split(/[,;\n]/);
    const trailing = keepTrailing && !/[,;\n]$/.test(text) ? pieces.pop() ?? "" : "";
    if (trailing && /[^\d\s().+-]/.test(trailing)) {
      setError("Enter a complete phone number.");
      setValue(text);
      return;
    }
    const newIds = pieces.map((piece) => piece.trim()).filter(Boolean);
    const normalized = newIds.map(normalizePhoneNumber);
    if (normalized.some((recipientId) => !recipientId)) {
      setError("Enter a complete phone number.");
      setValue(text);
      return;
    }
    const existingIds = recipients.map((recipient) => recipient.id);
    const seen = new Set(existingIds.map((recipientId) => normalizePhoneNumber(recipientId) ?? recipientId));
    const newIdsToAppend = (normalized as string[]).filter((recipientId) => {
      if (seen.has(recipientId)) return false;
      seen.add(recipientId);
      return true;
    });
    const next = [...existingIds, ...newIdsToAppend];
    const trailingId = trailing.trim() ? normalizePhoneNumber(trailing.trim()) : null;
    if (maxRecipients !== undefined && next.length + (trailingId && !seen.has(trailingId) ? 1 : 0) > maxRecipients) {
      onLimit?.();
      setValue(text);
      return;
    }
    if (next.length !== recipients.length || next.some((recipientId, index) => recipientId !== recipients[index]?.id)) {
      if (!fromBlur && inputRef.current === document.activeElement && maxRecipients !== undefined && next.length >= maxRecipients && newIdsToAppend.length) requestFocus(newIdsToAppend[newIdsToAppend.length - 1]);
      onCommit(next);
    }
    setError(null);
    setValue(maxRecipients !== undefined && next.length >= maxRecipients ? "" : trailing.trim());
  };
  const updateValue = (nextValue: string, selectionStart: number | null, composing = false) => {
    if (composing) {
      setValue(nextValue);
      return;
    }
    const formatted = formatPhoneInput(nextValue);
    if (formatted !== nextValue && selectionStart !== null) {
      pendingSelectionRef.current = selectionForDigitCount(formatted, (nextValue.slice(0, selectionStart).match(/\d/g) ?? []).length);
    }
    setError(null);
    setValue(formatted);
  };

  useLayoutEffect(() => {
    if (!discardSignal) return;
    suppressBlurCommitRef.current = true;
    setValue("");
    setError(null);
  }, [discardSignal]);

  const rootClass = ["recipient-chip-input", variant === "standalone" ? "recipient-chip-input--standalone" : undefined].filter(Boolean).join(" ");
  const describedByIds = [resolvedHintId, error ? resolvedErrorId : undefined, describedBy].filter(Boolean).join(" ");

  const input = <input
      ref={setInputRef}
      id={inputId}
      aria-labelledby={inputLabelledBy}
      aria-label={inputLabel}
      aria-controls={suggestionRows.length ? suggestionListId : undefined}
      aria-activedescendant={suggestionRows.length ? recipientSuggestionOptionId(suggestionListId, suggestionRows[Math.min(activeSuggestion, suggestionRows.length - 1)].rowId) : undefined}
      aria-autocomplete={searchContacts ? "list" : undefined}
      aria-describedby={describedByIds}
      aria-invalid={error || invalid ? "true" : undefined}
      autoComplete="tel"
      inputMode="tel"
      placeholder={recipients.length ? placeholder : emptyPlaceholder}
      value={value}
      onChange={(event) => {
        suppressBlurCommitRef.current = false;
        updateValue(event.target.value, event.target.selectionStart, (event.nativeEvent as InputEvent).isComposing);
      }}
      onFocus={() => { suppressBlurCommitRef.current = false; }}
      onKeyDown={(event) => {
        if (event.nativeEvent.isComposing) return;
        if (suggestions.length && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
          event.preventDefault();
          setActiveSuggestion((current) => event.key === "ArrowDown" ? Math.min(current + 1, suggestions.length - 1) : Math.max(current - 1, 0));
        } else if (suggestions.length && event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          searchSeqRef.current += 1;
          setSuggestions([]);
        } else if (event.key === "Escape" && event.currentTarget.closest('[data-closable="true"]')) {
          setValue("");
          setError(null);
        } else if (event.key === "Enter" && suggestions.length && !normalizePhoneNumber(value)) {
          event.preventDefault();
          chooseSuggestion(suggestions[Math.min(activeSuggestion, suggestions.length - 1)]);
        } else if (event.key === "Enter") {
          event.preventDefault();
          commitTokens(value);
        } else if (event.key === "," || event.key === ";") {
          event.preventDefault();
          commitTokens(`${value}${event.key}`);
        } else if (event.key === "Backspace" && !value && recipients.length) {
          onCommit(recipients.slice(0, -1).map((recipient) => recipient.id));
        } else if (event.key === "Backspace" && event.currentTarget.selectionStart === event.currentTarget.selectionEnd && event.currentTarget.selectionStart && !/\d/.test(value[event.currentTarget.selectionStart - 1])) {
          let digitIndex = event.currentTarget.selectionStart - 1;
          while (digitIndex >= 0 && !/\d/.test(value[digitIndex])) digitIndex -= 1;
          if (digitIndex >= 0) {
            event.preventDefault();
            updateValue(`${value.slice(0, digitIndex)}${value.slice(digitIndex + 1)}`, digitIndex);
          }
        }
      }}
      onBlur={(event) => {
        if (suppressBlurCommitRef.current) return;
        const nextTarget = event.relatedTarget as HTMLElement | null;
        if (suggestions.length && !normalizePhoneNumber(value) && /[^\d\s().+-]/.test(value)) return;
        if (event.currentTarget.closest('[data-recipient-closing="true"]') || skipBlurCommitRef.current || nextTarget?.matches("[data-recipient-remove], #recipient-panel-close")) {
          skipBlurCommitRef.current = false;
          return;
        }
        commitTokens(value, false, true);
      }}
      onPaste={(event) => {
        // A paste is the user editing the field: it lifts a discard's blur-suppression even when it does not go through onChange.
        suppressBlurCommitRef.current = false;
        const pasted = event.clipboardData.getData("text");
        if (!/[,;\n]/.test(pasted)) return;
        event.preventDefault();
        commitTokens(`${value}${pasted}`, true);
      }}
    />;

  return <div className={rootClass} id={id} data-recipient-chip-input>
    <ul ref={chipsRef} id={resolvedChipsId} aria-label={listLabel} role={variant === "inline" ? "list" : undefined}>
      {recipients.map((recipient) => <li key={recipient.id} data-recipient-id={recipient.id} className="recipient-chip" role={variant === "inline" ? "listitem" : undefined}>
        <ContactAvatar seed={recipient.avatarSeed ?? seedKey(recipient.id)} photoDataUrl={recipient.avatarUrl} name={recipient.avatarName} size={18} className="recipient-avatar" />
        <span className="recipient-chip-label">{recipientLabel(recipient.label)}</span>
        <button type="button" data-recipient-remove aria-label={`Remove ${recipientLabel(recipient.label)}`} title={`Remove ${recipientLabel(recipient.label)}`} onPointerDown={() => { skipBlurCommitRef.current = true; }} onClick={() => {
          if (maxRecipients !== undefined && recipients.length >= maxRecipients && recipients.length - 1 < maxRecipients) requestFocus("input");
          onCommit(recipients.filter((item) => item.id !== recipient.id).map((item) => item.id));
          inputRef.current?.focus();
          skipBlurCommitRef.current = false;
        }}><X size={12} aria-hidden /></button>
      </li>)}
    </ul>
    {(maxRecipients === undefined || recipients.length < maxRecipients) && input}
    {suggestionRows.length > 0 && <ul id={suggestionListId} role="listbox" aria-label="Contact suggestions" className="recipient-suggestions" data-recipient-suggestions>
      {suggestionRows.map(({ suggestion, rowId }, index) => <li key={rowId} id={recipientSuggestionOptionId(suggestionListId, rowId)} role="option" aria-selected={index === activeSuggestion} data-suggestion-address={suggestion.id} onMouseDown={(event) => {
        event.preventDefault();
        chooseSuggestion(suggestion);
      }}>
        <ContactAvatar seed={suggestion.avatarSeed ?? seedKey(suggestion.id)} photoDataUrl={suggestion.avatarUrl} name={suggestion.avatarName} size={18} className="recipient-avatar" />
        <span className="recipient-suggestion-copy"><b>{suggestion.label}</b>{suggestion.detail && <small>{suggestion.detail}</small>}</span>
      </li>)}
    </ul>}
    <span id={resolvedHintId} className={hintVisible ? "recipient-chip-hint" : "sr-only"}>{hint}</span>
    {error && <span id={resolvedErrorId} className="recipient-error" role="alert">{error}</span>}
  </div>;
}

/** Escape from the rail's grip, close control, or its recipient input closes it; a chip's remove button or any other control does not. */
function railEscapeOwner(element: Element): boolean {
  if (element.closest('[data-rail-escape="ignore"]')) return false;
  if (element.closest("#recipient-panel-grip, #recipient-panel-close")) return true;
  return element instanceof HTMLInputElement && element.closest("[data-recipient-chip-input]") !== null;
}

export function RecipientPanel({
  recipients,
  onCommit,
  position,
  onPositionChange,
  hint,
  bottomOffset = 8,
  onPendingChange,
  searchContacts,
  onSuggestionChosen,
  nameField,
  stageStatus,
  onBottomClearanceChange,
  onClose,
  closeLabel = "Close recipients panel",
  hintVisible,
  inputRef: externalInputRef,
  discardSignal = 0,
}: {
  recipients: RecipientChip[];
  onCommit(ids: string[]): void;
  position: RecipientPosition | null;
  onPositionChange(position: RecipientPosition): void;
  hint?: string;
  bottomOffset?: number;
  onPendingChange?(pending: boolean): void;
  /** Contact discovery: phone numbers (not contact IDs) matching a name or digits. */
  searchContacts?(query: string): Promise<RecipientSuggestion[]>;
  onSuggestionChosen?(suggestion: RecipientSuggestion): void;
  /** Optional row under the recipient chips, such as the group name field. */
  nameField?: ReactNode;
  /** Optional status shown in the open stage area beside the panel, such as history loading. */
  stageStatus?: ReactNode;
  /** Reports how many pixels the panel covers at the bottom of its boundary, or 0 when it sits in the upper half. */
  onBottomClearanceChange?(pixels: number): void;
  onClose?(): void;
  closeLabel?: string;
  hintVisible?: boolean;
  inputRef?: RefObject<HTMLInputElement | null>;
  /** The host changes this when a close starts: the field's uncommitted text is discarded, and its blur does not commit it. */
  discardSignal?: number;
}) {
  const inputRef = useRef<HTMLInputElement>(null);
  // The rail's own close (its button or Escape) discards the field before it asks the host to close.
  const [closeDiscards, setCloseDiscards] = useState(0);
  const dismissSuggestionsRef = useRef<(() => boolean) | null>(null);
  const panelRef = useRef<HTMLElement>(null);
  const statusRef = useRef<HTMLDivElement>(null);
  const boundaryRef = useRef<HTMLElement>(null);
  const [dimensions, setDimensions] = useState({ boundaryWidth: 0, boundaryHeight: 0, panelWidth: 0, panelHeight: 0 });
  const [statusHeight, setStatusHeight] = useState<number | null>(null);
  const [livePosition, setLivePosition] = useState<RecipientPosition | null>(null);
  const [dragging, setDragging] = useState(false);
  const latestCommittedPositionRef = useRef<RecipientPosition | null>(null);
  const lastBottomClearanceRef = useRef<number | null>(null);
  const controlledPositionRef = useRef<RecipientPosition | null>(null);
  const dragRef = useRef<{
    pointerId: number;
    startX: number;
    startY: number;
    startPosition: RecipientPosition;
    clientX: number;
    clientY: number;
  } | null>(null);

  const boundaryForPanel = (panel = panelRef.current) => panel?.closest<HTMLElement>("#recipient-rail-layer")
    ?? panel?.closest<HTMLElement>("#conversation-stage");
  const measure = () => {
    const panel = panelRef.current;
    const boundary = boundaryForPanel(panel);
    if (!panel || !boundary) return;
    boundaryRef.current = boundary;
    const boundaryRect = boundary.getBoundingClientRect();
    const panelRect = panel.getBoundingClientRect();
    const status = statusRef.current;
    if (status) {
      const height = status.getBoundingClientRect().height;
      if (Number.isFinite(height)) setStatusHeight(height);
    }
    const next = {
      boundaryWidth: boundaryRect.width,
      boundaryHeight: boundaryRect.height,
      panelWidth: panelRect.width,
      panelHeight: panelRect.height,
    };
    if (Object.values(next).every(Number.isFinite)) {
      setDimensions((current) => Object.keys(next).every((key) => current[key as keyof typeof current] === next[key as keyof typeof next]) ? current : next);
    }
  };
  useLayoutEffect(() => {
    measure();
    window.addEventListener("resize", measure);
    const boundary = boundaryRef.current;
    const panel = panelRef.current;
    if (!boundary || !panel || typeof ResizeObserver === "undefined") return () => window.removeEventListener("resize", measure);
    const observer = new ResizeObserver(measure);
    observer.observe(boundary);
    observer.observe(panel);
    if (statusRef.current) observer.observe(statusRef.current);
    return () => {
      window.removeEventListener("resize", measure);
      observer.disconnect();
    };
  }, [bottomOffset, recipients.length, Boolean(stageStatus)]);

  const hasBounds = (current = dimensions) => current.boundaryWidth > 0 && current.boundaryHeight > 0 && current.panelWidth > 0 && current.panelHeight > 0;
  const clamp = (candidate: RecipientPosition, current = dimensions): RecipientPosition => !hasBounds(current) ? candidate : {
    x: Math.min(Math.max(candidate.x, 0), Math.max(current.boundaryWidth - current.panelWidth, 0)),
    y: Math.min(Math.max(candidate.y, 0), Math.max(current.boundaryHeight - current.panelHeight, 0)),
  };
  const defaultPosition = hasBounds()
    ? clamp({ x: 12, y: dimensions.boundaryHeight - bottomOffset - dimensions.panelHeight })
    : { x: 12, y: 0 };
  if (position && (position.x !== controlledPositionRef.current?.x || position.y !== controlledPositionRef.current?.y)) {
    controlledPositionRef.current = { ...position };
    latestCommittedPositionRef.current = { ...position };
  }
  const displayedPosition = clamp(livePosition ?? position ?? defaultPosition);
  useLayoutEffect(() => {
    if (!hasBounds() || !onBottomClearanceChange) return;
    const clearance = displayedPosition.y + dimensions.panelHeight / 2 > dimensions.boundaryHeight / 2
      ? Math.round(dimensions.boundaryHeight - displayedPosition.y)
      : 0;
    if (lastBottomClearanceRef.current === clearance) return;
    lastBottomClearanceRef.current = clearance;
    onBottomClearanceChange(clearance);
  }, [dimensions, displayedPosition.y, onBottomClearanceChange]);
  const gapAbove = displayedPosition.y;
  const gapBelow = Math.max(dimensions.boundaryHeight - displayedPosition.y - dimensions.panelHeight, 0);
  const useBelow = gapBelow > gapAbove;
  const largestGap = useBelow ? gapBelow : gapAbove;
  const statusMeasured = hasBounds() && statusHeight !== null;
  const statusTop = useBelow ? displayedPosition.y + dimensions.panelHeight + gapBelow / 2 : gapAbove / 2;
  const currentBounds = () => {
    const panel = panelRef.current;
    const boundary = boundaryForPanel(panel);
    if (!panel || !boundary) return dimensions;
    boundaryRef.current = boundary;
    const boundaryRect = boundary.getBoundingClientRect();
    const panelRect = panel.getBoundingClientRect();
    return boundaryRect.width > 0 && boundaryRect.height > 0 && panelRect.width > 0 && panelRect.height > 0
      ? { boundaryWidth: boundaryRect.width, boundaryHeight: boundaryRect.height, panelWidth: panelRect.width, panelHeight: panelRect.height }
      : dimensions;
  };

  const onGripPointerDown = (event: PointerEvent<HTMLButtonElement>) => {
    if (event.button && event.button !== 0) return;
    const panel = panelRef.current;
    const boundary = boundaryForPanel(panel);
    if (!panel || !boundary) return;
    boundaryRef.current = boundary;
    event.currentTarget.setPointerCapture?.(event.pointerId);
    dragRef.current = {
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      startPosition: displayedPosition,
      clientX: event.clientX,
      clientY: event.clientY,
    };
    setDragging(true);
  };
  const onGripPointerMove = (event: PointerEvent<HTMLButtonElement>) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== event.pointerId) return;
    drag.clientX = event.clientX;
    drag.clientY = event.clientY;
    setLivePosition(clamp({ x: drag.startPosition.x + event.clientX - drag.startX, y: drag.startPosition.y + event.clientY - drag.startY }, currentBounds()));
  };
  const finishDrag = (event: PointerEvent<HTMLButtonElement>, cancelled = false) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== event.pointerId) return;
    drag.clientX = event.clientX;
    drag.clientY = event.clientY;
    const next = clamp({ x: drag.startPosition.x + drag.clientX - drag.startX, y: drag.startPosition.y + drag.clientY - drag.startY }, currentBounds());
    event.currentTarget.releasePointerCapture?.(event.pointerId);
    dragRef.current = null;
    setDragging(false);
    setLivePosition(null);
    if (!cancelled && (next.x !== drag.startPosition.x || next.y !== drag.startPosition.y)) {
      latestCommittedPositionRef.current = next;
      onPositionChange(next);
    }
  };
  const gripKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    const amount = event.shiftKey ? 32 : 8;
    const delta = event.key === "ArrowUp" ? { x: 0, y: -amount }
      : event.key === "ArrowDown" ? { x: 0, y: amount }
      : event.key === "ArrowLeft" ? { x: -amount, y: 0 }
      : event.key === "ArrowRight" ? { x: amount, y: 0 }
      : null;
    if (!delta) return;
    event.preventDefault();
    const base = latestCommittedPositionRef.current ?? displayedPosition;
    const next = clamp({ x: base.x + delta.x, y: base.y + delta.y }, currentBounds());
    latestCommittedPositionRef.current = next;
    onPositionChange(next);
  };

  return <>
    {stageStatus && <div id="recipient-stage-status" ref={statusRef} data-fits={statusMeasured && largestGap < statusHeight ? "false" : undefined} style={{ top: statusMeasured ? statusTop : "50%" }}>{stageStatus}</div>}
    <RecipientSuggestionsContext.Provider value={dismissSuggestionsRef}><section
      id="draft-recipients"
      ref={panelRef}
      aria-label="Message recipients"
      data-dragging={dragging ? "true" : undefined}
      data-closable={onClose ? "true" : undefined}
      onKeyDown={(event) => {
        if (event.key !== "Escape" || event.nativeEvent.isComposing || event.defaultPrevented) return;
        /* Only the grip, the recipient input and the close button close the rail; a field the host marks data-rail-escape="ignore" (such as the group name) keeps its own Escape. */
        if (!(event.target instanceof Element) || !railEscapeOwner(event.target)) return;
        if (dismissSuggestionsRef.current?.()) {
          event.preventDefault();
          event.stopPropagation();
          return;
        }
        if (!onClose) return;
        event.preventDefault();
        event.stopPropagation();
        setCloseDiscards(count => count + 1);
        event.currentTarget.dataset.recipientClosing = "true";
        try { onClose(); } finally { delete event.currentTarget.dataset.recipientClosing; }
      }}
      style={{ left: displayedPosition.x, top: displayedPosition.y }}
    >
      <button
        id="recipient-panel-grip"
        type="button"
        aria-label="Move recipients panel"
        title="Move recipients panel"
        onPointerDown={onGripPointerDown}
        onPointerMove={onGripPointerMove}
        onPointerUp={finishDrag}
        onPointerCancel={(event) => finishDrag(event, true)}
        onKeyDown={gripKeyDown}
      >
        <GripVertical size={14} aria-hidden />
        <span className="sr-only">Use arrow keys to move recipients; hold Shift to move further.</span>
      </button>
      <span className="recipient-label" aria-hidden>To</span>
      <RecipientChipInput
        recipients={recipients}
        onCommit={onCommit}
        discardSignal={discardSignal + closeDiscards}
        searchContacts={searchContacts}
        onSuggestionChosen={onSuggestionChosen}
        onPendingChange={onPendingChange}
        hint={hint}
        placeholder="Add another"
        emptyPlaceholder="Name or phone number"
        chipsId="recipient-chips"
        hintId="draft-recipients-hint"
        errorId="draft-recipients-error"
        inputRef={externalInputRef ?? inputRef}
        hintVisible={hintVisible}
      />
      {nameField}
      {onClose && <button id="recipient-panel-close" type="button" aria-label={closeLabel} title={closeLabel} onMouseDown={(event) => event.preventDefault()} onClick={(event) => {
        setCloseDiscards(count => count + 1);
        const panel = event.currentTarget.closest<HTMLElement>("#draft-recipients");
        if (panel) panel.dataset.recipientClosing = "true";
        try { onClose(); } finally { if (panel) delete panel.dataset.recipientClosing; }
      }}><X size={14} aria-hidden /></button>}
    </section></RecipientSuggestionsContext.Provider>
  </>;
}

const GSM_BASIC_CHARACTERS = new Set(
  "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞ\u001bÆæßÉ " +
    "!\"#¤%&'()*+,-./0123456789:;<=>?¡" +
    "ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§¿" +
    "abcdefghijklmnopqrstuvwxyzäöñüà",
);
const GSM_EXTENSION_CHARACTERS = new Set("^{}\\[~]|€\f");

function smsCounter(text: string): string | null {
  if (!text) return null;
  const characters = Array.from(text);
  const gsm7 = characters.every(
    (character) => GSM_BASIC_CHARACTERS.has(character) || GSM_EXTENSION_CHARACTERS.has(character),
  );
  const single = gsm7 ? 160 : 70;
  const multi = gsm7 ? 153 : 67;
  const units = gsm7
    ? characters.reduce(
        (total, character) => total + (GSM_EXTENSION_CHARACTERS.has(character) ? 2 : 1),
        0,
      )
    : text.length;
  if (units < Math.floor(single * 0.85)) return null;
  if (units <= single) return `${units}/${single}`;
  const segments = Math.ceil(units / multi);
  const remaining = segments * multi - units;
  return `${segments} SMS · ${remaining} left`;
}

function formatPasteRejections(rejections: { name: string; reason: "type" | "size" | "limit" }[], maxAttachments: number): string[] {
  const copy = {
    type: "Use PNG, JPEG, GIF or WebP.",
    size: `Images can be up to ${MAX_COMPOSER_ATTACHMENT_SIZE_LABEL}.`,
    limit: `Up to ${maxAttachments} images per message.`,
  } as const;
  return rejections.map((rejection) => `Couldn't add ${rejection.name}. ${copy[rejection.reason]}`);
}

export function detectPlatform(): "macos" | "windows" | "linux" {
  if (typeof navigator === "undefined") return "linux";
  const source = navigator.platform ?? navigator.userAgent;
  return /Mac/.test(source) ? "macos" : /Win/.test(source) ? "windows" : "linux";
}

const logoUrl = new URL("./assets/peppy-logo-coral.svg", import.meta.url).href;

export function AppTitlebar({
  onMinimize,
  onMaximize,
  onClose,
  platform,
  nativeWindowControls = false,
  isComposer = false,
  title,
  status,
  onToggleSidebar,
  sidebarExpanded,
  sidebarControls,
  sidebarLabel = "Toggle conversation list",
  onNewMessage,
  newMessageDisabled = false,
  navigation,
  search,
  viewSwitch,
  actions,
  accountUrl,
}: {
  onMinimize?(): void;
  onMaximize?(): void;
  onClose?(): void;
  platform?: "macos" | "windows" | "linux";
  nativeWindowControls?: boolean;
  isComposer?: boolean;
  title?: string;
  status?: ReactNode;
  onToggleSidebar?(): void;
  sidebarExpanded?: boolean;
  sidebarControls?: string;
  sidebarLabel?: string;
  onNewMessage?(): void;
  newMessageDisabled?: boolean;
  navigation?: ReactNode;
  search?: ReactNode;
  viewSwitch?: ReactNode;
  actions?: ReactNode;
  /** Hosted account website. The host decides when to pass it; the composer never shows it. */
  accountUrl?: string;
}) {
  const titlebarRef = useRef<HTMLElement>(null);
  const macos = (platform ?? detectPlatform()) === "macos";
  const hasSearch = Boolean(search);
  const renderedNavigation = !isComposer && navigation;
  useLayoutEffect(() => {
    const titlebar = titlebarRef.current;
    if (isComposer || !hasSearch || !titlebar || typeof ResizeObserver === "undefined") return;
    const previousHeight = titlebar.style.getPropertyValue("--peppy-active-titlebar-height");
    const updateHeight = () => {
      const height = `${titlebar.getBoundingClientRect().height}px`;
      if (titlebar.style.getPropertyValue("--peppy-active-titlebar-height") !== height) {
        titlebar.style.setProperty("--peppy-active-titlebar-height", height);
      }
    };
    const observer = new ResizeObserver(updateHeight);
    observer.observe(titlebar);
    updateHeight();
    return () => {
      observer.disconnect();
      if (previousHeight) titlebar.style.setProperty("--peppy-active-titlebar-height", previousHeight);
      else titlebar.style.removeProperty("--peppy-active-titlebar-height");
    };
  }, [hasSearch, isComposer]);
  return (
    <header
      id="desktop-titlebar"
      ref={titlebarRef}
      className="titlebar"
      data-tauri-drag-region
      role="banner"
      aria-label="Peppy title bar"
      data-composer={isComposer || undefined}
      data-navigation-placement={renderedNavigation ? (macos ? "trailing" : "leading") : undefined}
    >
      {!macos && renderedNavigation}
      {macos && nativeWindowControls ? <div
        id="window-controls"
        className="window-controls window-controls-macos"
        data-native-window-controls
        aria-hidden="true"
        data-tauri-drag-region
      /> : macos && (onClose || onMinimize || onMaximize) && <div
        id="window-controls"
        className="window-controls window-controls-macos"
        role="toolbar"
        aria-label="Window controls"
      >
        {onClose && <button
          className="traffic-light traffic-light-close"
          aria-label={isComposer ? "Close composer" : "Close window"}
          title={isComposer ? "Close composer" : "Close window"}
          onClick={onClose}
        >
          <X size={10} strokeWidth={1.75} aria-hidden />
        </button>}
        {onMinimize && <button
          className="traffic-light traffic-light-minimize"
          aria-label="Minimize window"
          title="Minimize window"
          onClick={onMinimize}
          disabled={isComposer}
          aria-hidden={isComposer || undefined}
          tabIndex={isComposer ? -1 : undefined}
        ><Minus size={10} strokeWidth={1.75} aria-hidden /></button>}
        {onMaximize && <button
          className="traffic-light traffic-light-maximize"
          aria-label="Maximize window"
          title="Maximize window"
          onClick={onMaximize}
          disabled={isComposer}
          aria-hidden={isComposer || undefined}
          tabIndex={isComposer ? -1 : undefined}
        ><Maximize2 size={10} strokeWidth={2} aria-hidden /></button>}
      </div>}
      {!isComposer && (onToggleSidebar || onNewMessage || actions) && <div id="titlebar-actions" role="toolbar" aria-label="Conversation controls">
        {onToggleSidebar && <button
          type="button"
          data-action="toggle-sidebar"
          aria-label={sidebarLabel}
          title={sidebarLabel}
          aria-expanded={sidebarExpanded}
          aria-controls={sidebarControls}
          onClick={onToggleSidebar}
        ><PanelLeft size={16} strokeWidth={1.75} aria-hidden /></button>}
        {onNewMessage && <button
          type="button"
          data-action="new-message"
          aria-label="New conversation"
          title="New conversation"
          disabled={newMessageDisabled}
          onClick={onNewMessage}
        ><MessageSquarePlus size={16} strokeWidth={1.75} aria-hidden /></button>}
        {actions}
      </div>}
      <span className="titlebar-product" aria-hidden>
        <img src={logoUrl} alt="" draggable={false} />
      </span>
      {!isComposer && search}
      {(!search || isComposer) && <strong className="titlebar-wordmark" data-tauri-drag-region>
        {isComposer ? (
          <b className="titlebar-conversation-title">
            {title ?? "Compose message"}
          </b>
        ) : "Peppy"}
      </strong>}
      <div className="titlebar-spacer" data-tauri-drag-region />
      {isComposer && viewSwitch && <div id="titlebar-view-switch" className="titlebar-view-switch">{viewSwitch}</div>}
      {status && <div id="titlebar-status" className="titlebar-status">{status}</div>}
      {!isComposer && accountUrl && <a
        id="titlebar-account-link"
        href={accountUrl}
        target="_blank"
        rel="noopener noreferrer"
        title="Manage your account"
      >
        <User size={16} strokeWidth={1.75} aria-hidden />
        <span className="titlebar-account-label">Account</span>
        <span className="sr-only"> (opens in a new tab)</span>
        <ExternalLink className="titlebar-account-external" size={12} strokeWidth={1.75} aria-hidden />
      </a>}
      {!macos && (onClose || (!isComposer && (onMinimize || onMaximize))) && <div
        id="window-controls"
        className="window-controls window-controls-windows"
        role="toolbar"
        aria-label="Window controls"
      >
        {!isComposer && (
          <>
            {onMinimize && <button
              aria-label="Minimize window"
              title="Minimize window"
              onClick={onMinimize}
            >
              <Minus size={10} strokeWidth={1.75} aria-hidden />
            </button>}
            {onMaximize && <button
              id="window-maximize"
              aria-label="Maximize window"
              title="Maximize window"
              onClick={onMaximize}
            >
              <Square size={10} strokeWidth={1.75} aria-hidden />
            </button>}
          </>
        )}
        {onClose && <button
          aria-label={isComposer ? "Close composer" : "Close window"}
          title={isComposer ? "Close composer" : "Close window"}
          onClick={onClose}
          className="close-button"
        >
          <X size={10} strokeWidth={1.75} aria-hidden />
        </button>}
      </div>}
      {macos && renderedNavigation}
    </header>
  );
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

export const COMPOSER_TEXTAREA_ID = "composer-textarea";
export function mapSelectionThroughEdit(oldText: string, newText: string, position: number): number {
  if (!oldText) return newText.length;
  if (position >= oldText.length) return newText.length;

  let prefixLength = 0;
  while (prefixLength < oldText.length && prefixLength < newText.length && oldText[prefixLength] === newText[prefixLength]) prefixLength += 1;

  let suffixLength = 0;
  while (
    suffixLength < oldText.length - prefixLength &&
    suffixLength < newText.length - prefixLength &&
    oldText[oldText.length - 1 - suffixLength] === newText[newText.length - 1 - suffixLength]
  ) suffixLength += 1;

  const mappedPosition = position <= prefixLength
    ? position
    : position >= oldText.length - suffixLength
      ? newText.length - (oldText.length - position)
      : prefixLength;
  const boundedPosition = Math.max(0, Math.min(mappedPosition, newText.length));
  return boundedPosition > 0 && boundedPosition < newText.length && isSurrogatePair(newText, boundedPosition - 1, boundedPosition)
    ? boundedPosition - 1
    : boundedPosition;
}

function isSurrogatePair(text: string, highIndex: number, lowIndex: number): boolean {
  const high = text.charCodeAt(highIndex);
  const low = text.charCodeAt(lowIndex);
  return high >= 0xd800 && high <= 0xdbff && low >= 0xdc00 && low <= 0xdfff;
}

export function Composer({
  draft,
  attachments,
  sendSupported,
  readOnly = false,
  onDraftChange,
  onSend,
  status,
  onAddAttachment,
  attachTitle = "Add attachment",
  onRemoveAttachment,
  unavailableReason,
  gatewaySlot,
  toolbarActionsSlot,
  inlineStatusSlot,
  statusTrailingSlot,
  statusLabels,
  bannerSlot,
  statusItems,
  composerName,
  placeholder,
  composerUserSized = false,
  maxAutoGrowHeight = 176,
  hideSmsCounter = false,
  typingSendState = "idle",
  platform,
  attachmentLayout = "tiles",
  attachmentHeaderDetail,
  draftKey,
  draftIdentity,
  onPasteImages,
  onRetryAttachment,
  maxAttachments = MAX_COMPOSER_ATTACHMENTS,
  replySlot,
  counterPrefix = "",
  onEscapeWhenEmpty,
}: {
  draft: string;
  attachments: Attachment[];
  sendSupported: boolean;
  /** Blocks editing and sending while the textarea stays focusable. */
  readOnly?: boolean;
  onDraftChange(value: string): void;
  onSend(): void;
  status?: string;
  onAddAttachment?(): void;
  /** Attach button title; say why it is off when the conversation takes no attachments. */
  attachTitle?: string;
  onRemoveAttachment?(id: string): void;
  unavailableReason?: string;
  gatewaySlot?: ReactNode;
  /** Plugin composer action buttons, drawn after Add attachment. They never send. */
  toolbarActionsSlot?: ReactNode;
  inlineStatusSlot?: ReactNode;
  statusTrailingSlot?: ReactNode;
  statusLabels?: InlineStatusLabels;
  bannerSlot?: ReactNode;
  statusItems?: InlineStatusItem[];
  composerName?: string;
  placeholder?: string;
  composerUserSized?: boolean;
  /** CSS max-height: 176px remains the hard ceiling (8 lines); this can only lower auto-grow. */
  maxAutoGrowHeight?: number;
  hideSmsCounter?: boolean;
  typingSendState?: "idle" | "active" | "suppressed";
  platform?: "macos" | "windows" | "linux";
  attachmentLayout?: AttachmentLayout;
  attachmentHeaderDetail?: ReactNode;
  /** Raw draft key used by callers that do not provide a stable logical identity. */
  draftKey?: string;
  /** Stable logical draft identity; remains unchanged when a first save rekeys `draftKey`. */
  draftIdentity?: string;
  onPasteImages?(files: File[]): void;
  onRetryAttachment?(id: string): void;
  maxAttachments?: number;
  /** Rendered above the input row, inside the composer field (the reply chip). */
  replySlot?: ReactNode;
  /** Text counted ahead of the draft for the SMS counter only; send readiness ignores it. */
  counterPrefix?: string;
  /** Escape in an empty textarea calls this, without any text to clear. */
  onEscapeWhenEmpty?(): void;
}) {
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const pasteRejectionCountRef = useRef(0);
  const pastedCaretRef = useRef<{ draft: string; position: number } | null>(null);
  const previousDraftRef = useRef(draft);
  const logicalDraftIdentity = draftIdentity ?? draftKey;
  const previousDraftIdentityRef = useRef(logicalDraftIdentity);
  const localDraftRef = useRef<string | null>(null);
  const compositionValueRef = useRef<string | null>(null);
  const compositionHasLocalEditRef = useRef(false);
  const pendingSelectionRef = useRef<{ draft: string; start: number; end: number } | null>(null);
  const [isComposing, setIsComposing] = useState(false);
  const [pasteRejection, setPasteRejection] = useState<{ message: string; details: string[]; key: number } | null>(null);
  const hasContent = Boolean(draft.trim()) || attachments.length > 0;
  const canSend = sendSupported && !readOnly && hasContent;
  const counter = !attachments.length ? smsCounter(counterPrefix + draft) : null;
  const fallbackShown = !sendSupported && !gatewaySlot && !inlineStatusSlot && !statusTrailingSlot && !statusItems?.length;
  const ownStatusItems: InlineStatusItem[] = [
    ...(pasteRejection ? [{
      key: `paste-rejected-${pasteRejection.key}`,
      tone: "error" as const,
      message: pasteRejection.message,
      detailItems: pasteRejection.details.length > 1 ? pasteRejection.details : undefined,
      role: "alert" as const,
    }] : []),
    ...(status ? [{ key: "composer-status", tone: "info" as const, message: status }] : []),
    ...(fallbackShown ? [{
      key: "unavailable-hint",
      tone: "warning" as const,
      id: "unavailable-hint",
      message: unavailableReason ? formatComposerReason(unavailableReason) : "Phone is offline. Check it and try again.",
    }] : []),
  ];
  const mergedStatusItems = [...(statusItems ?? []), ...ownStatusItems];
  if (logicalDraftIdentity !== previousDraftIdentityRef.current) {
    previousDraftIdentityRef.current = logicalDraftIdentity;
    previousDraftRef.current = draft;
    localDraftRef.current = null;
    compositionValueRef.current = null;
    compositionHasLocalEditRef.current = false;
    pendingSelectionRef.current = null;
    pastedCaretRef.current = null;
    setPasteRejection(null);
  }
  if (
    draft !== previousDraftRef.current &&
    localDraftRef.current !== draft &&
    pastedCaretRef.current?.draft !== draft &&
    !isComposing &&
    textareaRef.current
  ) {
    pendingSelectionRef.current = {
      draft: previousDraftRef.current,
      start: textareaRef.current.selectionStart,
      end: textareaRef.current.selectionEnd,
    };
  }
  useEffect(() => {
    const textarea = textareaRef.current;
    if (!textarea || composerUserSized) return;
    textarea.style.height = "0";
    textarea.style.height = `${Math.min(textarea.scrollHeight, maxAutoGrowHeight)}px`;
  }, [composerUserSized, draft, maxAutoGrowHeight]);
  useLayoutEffect(() => {
    const pastedCaret = pastedCaretRef.current;
    if (!pastedCaret || pastedCaret.draft !== draft) return;
    const textarea = textareaRef.current;
    if (textarea && document.activeElement === textarea) textarea.setSelectionRange(pastedCaret.position, pastedCaret.position);
    pastedCaretRef.current = null;
  }, [draft]);
  useLayoutEffect(() => {
    if (isComposing && draft !== previousDraftRef.current) {
      compositionValueRef.current ??= textareaRef.current?.value ?? previousDraftRef.current;
    }
    const pendingSelection = pendingSelectionRef.current;
    if (!isComposing && pendingSelection && pendingSelection.draft !== draft) {
      const textarea = textareaRef.current;
      if (textarea && document.activeElement === textarea) {
        textarea.setSelectionRange(
          mapSelectionThroughEdit(pendingSelection.draft, draft, pendingSelection.start),
          mapSelectionThroughEdit(pendingSelection.draft, draft, pendingSelection.end),
        );
      }
    }
    pendingSelectionRef.current = null;
    previousDraftRef.current = draft;
    if (localDraftRef.current === draft) localDraftRef.current = null;
  }, [draft, isComposing]);
  const keydown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === "Escape" && onEscapeWhenEmpty && !event.currentTarget.value && !event.nativeEvent.isComposing) {
      event.preventDefault();
      onEscapeWhenEmpty();
      return;
    }
    if (
      event.key === "Enter" &&
      !event.shiftKey &&
      !event.nativeEvent.isComposing
    ) {
      event.preventDefault();
      if (canSend) onSend();
    }
  };
  const pasteImages = (event: ClipboardEvent<HTMLTextAreaElement | HTMLUListElement>) => {
    if (readOnly || !onPasteImages) return;
    const pasted = extractComposerPaste(event.clipboardData, maxAttachments - attachments.length);
    if (!pasted.images.length && !pasted.rejected.length) return;
    event.preventDefault();
    if (pasted.text) {
      const textarea = textareaRef.current;
      const selectionStart = textarea?.selectionStart ?? draft.length;
      const selectionEnd = textarea?.selectionEnd ?? draft.length;
      const nextDraft = `${draft.slice(0, selectionStart)}${pasted.text}${draft.slice(selectionEnd)}`;
      pastedCaretRef.current = { draft: nextDraft, position: selectionStart + pasted.text.length };
      onDraftChange(nextDraft);
    }
    if (pasted.images.length) onPasteImages(pasted.images);
    const details = formatPasteRejections(pasted.rejected, maxAttachments);
    const sharedReason = pasted.rejected.every((rejection) => rejection.reason === pasted.rejected[0]?.reason);
    setPasteRejection(details.length ? {
      key: ++pasteRejectionCountRef.current,
      message: details.length === 1 ? details[0] : sharedReason ? `Couldn't add ${pasted.rejected.length} images. ${details[0]?.replace(/^Couldn't add .*?\. /, "")}` : `Couldn't add ${pasted.rejected.length} images.`,
      details,
    } : null);
  };
  return (
    <section
      id="shared-composer"
      className="composer"
      aria-label="Message composer"
      data-typing-send={typingSendState}
    >
      <div id="composer-field">
        <div id="composer-banner-row" hidden={!bannerSlot}>
          {bannerSlot}
        </div>
        <ComposerAttachmentTray key={logicalDraftIdentity} attachments={attachments} layout={attachmentLayout} attachmentHeaderDetail={attachmentHeaderDetail} onRemoveAttachment={onRemoveAttachment} onRetryAttachment={onRetryAttachment} onPaste={pasteImages} onFocusTextarea={() => textareaRef.current?.focus()} />
        {replySlot}
        <div id="composer-input-row">
        <label htmlFor="composer-textarea" className="sr-only">
          Message
        </label>
        <textarea
          ref={textareaRef}
          id={COMPOSER_TEXTAREA_ID}
          aria-label="Message"
          aria-describedby={replySlot ? "composer-reply-chip" : undefined}
          value={isComposing ? compositionValueRef.current ?? draft : draft}
          readOnly={readOnly}
          onChange={(e) => {
            if (!readOnly) {
              setPasteRejection(null);
              localDraftRef.current = e.target.value;
              if (isComposing) {
                compositionValueRef.current = e.target.value;
                compositionHasLocalEditRef.current = true;
              }
              onDraftChange(e.target.value);
            }
          }}
          onCompositionStart={(event) => {
            compositionValueRef.current = event.currentTarget.value;
            compositionHasLocalEditRef.current = false;
            setIsComposing(true);
          }}
          onCompositionEnd={(event) => {
            const localValue = event.currentTarget.value;
            if (compositionHasLocalEditRef.current) {
              localDraftRef.current = localValue;
              pendingSelectionRef.current = null;
              if (draft !== localValue) onDraftChange(localValue);
            } else if (draft !== localValue) {
              pendingSelectionRef.current = {
                draft: localValue,
                start: event.currentTarget.selectionStart,
                end: event.currentTarget.selectionEnd,
              };
            }
            compositionValueRef.current = null;
            compositionHasLocalEditRef.current = false;
            setIsComposing(false);
          }}
          onKeyDown={keydown}
          onPaste={pasteImages}
          placeholder={
            placeholder ??
            (composerName ? `Message ${composerName}` : "Type a message")
          }
          rows={1}
        />
      </div>
        <div id="composer-toolbar">
        <button
          type="button"
          aria-label="Add attachment"
          title={attachTitle}
          onClick={onAddAttachment}
          disabled={!onAddAttachment}
        >
          <Paperclip size={16} aria-hidden />
        </button>
        {toolbarActionsSlot}
        {gatewaySlot}
        {(inlineStatusSlot || mergedStatusItems.length > 0 || statusTrailingSlot) && <div id="composer-inline-status">{inlineStatusSlot}{mergedStatusItems.length > 0 && <InlineStatus items={mergedStatusItems} idPrefix="composer-status" labels={statusLabels} />}{statusTrailingSlot}</div>}
        <div id="composer-toolbar-spacer" className="composer-toolbar-spacer" aria-hidden="true" />
        {!hideSmsCounter && counter && (
          <span id="sms-counter" aria-live="polite" aria-label="SMS character count">
            {counter}
          </span>
        )}
        <span id="shift-enter-hint" className="composer-hint" aria-hidden>
          {platform === "macos" ? "⇧↵ new line" : "Shift+Enter new line"}
        </span>
        <button
          className="send-button"
          aria-label="Send"
          aria-describedby={!sendSupported ? "unavailable-hint" : undefined}
          title={unavailableReason}
          onClick={onSend}
          disabled={!canSend}
        >
          <SendHorizontal size={18} aria-hidden />
        </button>
        </div>
      </div>
    </section>
  );
}

export function NavButtons({
  orientation,
  activeView,
  onView,
  onToggleList,
  listCollapsed,
  threadListId,
  notificationUnread = 0,
  contactsPending = 0,
  extraItems = [],
}: {
  orientation: "rail" | "titlebar";
  activeView: NavigationTarget;
  onView(view: NavigationTarget | NavigationOverflowTarget): void;
  onToggleList?(): void;
  listCollapsed?: boolean;
  threadListId?: string;
  notificationUnread?: number;
  contactsPending?: number;
  extraItems?: NavigationExtraItem[];
}): ReactElement {
  const iconSize = orientation === "rail" ? 20 : 16;
  return <nav id={orientation === "titlebar" ? "titlebar-navigation" : undefined} aria-label="Main navigation" data-orientation={orientation}>
    <button
      data-rail-item="conversations"
      aria-label="Conversations"
      title="Conversations"
      aria-current={activeView === "conversations" ? "page" : undefined}
      aria-expanded={activeView === "conversations" ? !listCollapsed : undefined}
      aria-controls={activeView === "conversations" ? threadListId : undefined}
      onClick={() => activeView === "conversations" ? onToggleList?.() : onView("conversations")}
    >
      <MessageCircle size={iconSize} strokeWidth={1.75} aria-hidden />
    </button>
    <button data-rail-item="contacts" aria-label={contactsPending ? `Contacts, ${contactsPending} pending` : "Contacts"} title="Contacts" aria-current={activeView === "contacts" ? "page" : undefined} onClick={() => onView("contacts")}>
      <Users size={iconSize} strokeWidth={1.75} aria-hidden />
      {contactsPending > 0 && <span className="rail-notif-badge" aria-hidden>{contactsPending > 99 ? "99+" : contactsPending}</span>}
    </button>
    <button
      data-rail-item="notifications"
      aria-label={notificationUnread ? `Notifications, ${notificationUnread} unread` : "Notifications"}
      title="Notifications"
      aria-current={activeView === "notifications" ? "page" : undefined}
      onClick={() => onView("notifications")}
    >
      <Bell size={iconSize} strokeWidth={1.75} aria-hidden />
      {notificationUnread > 0 && <span className="rail-notif-badge" aria-hidden>{notificationUnread > 99 ? "99+" : notificationUnread}</span>}
    </button>
    {extraItems.map(item => <button key={item.id} data-rail-item={item.id} aria-label={item.label} title={item.label} aria-current={activeView === item.id ? "page" : undefined} onClick={() => onView(item.id)}>
      {item.icon}
      {item.badge !== undefined && item.badge > 0 && <span className="rail-notif-badge" aria-hidden>{item.badge > 99 ? "99+" : item.badge}</span>}
    </button>)}
    <button
      data-rail-item="settings"
      aria-label="Settings"
      title="Settings"
      aria-current={activeView === "settings" ? "page" : undefined}
      onClick={() => onView("settings")}
    >
      <Settings size={iconSize} strokeWidth={1.75} aria-hidden />
    </button>
  </nav>;
}

export function Panel({
  children,
  activeView,
  onView,
  status,
  onToggleList,
  listCollapsed,
  threadListId,
  notificationUnread = 0,
  contactsPending = 0,
  extraItems,
}: {
  children?: ReactNode;
  activeView: NavigationTarget;
  onView(view: NavigationTarget | NavigationOverflowTarget): void;
  status?: PanelStatus;
  onToggleList?(): void;
  listCollapsed?: boolean;
  threadListId?: string;
  notificationUnread?: number;
  contactsPending?: number;
  extraItems?: NavigationExtraItem[];
}) {
  return (
    <aside id="desktop-rail" aria-label="Navigation rail">
      <NavButtons
        orientation="rail"
        activeView={activeView}
        onView={onView}
        onToggleList={onToggleList}
        listCollapsed={listCollapsed}
        threadListId={threadListId}
        notificationUnread={notificationUnread}
        contactsPending={contactsPending}
        extraItems={extraItems}
      />
      <div className="rail-spacer" />
      {status && <StatusPopover tone={status.tone} summary={status.summary}>{status.details}</StatusPopover>}
      {children}
    </aside>
  );
}
