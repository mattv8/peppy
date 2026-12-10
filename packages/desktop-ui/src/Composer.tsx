import type { ClipboardEvent, KeyboardEvent, ReactNode } from "react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Paperclip, SendHorizontal } from "lucide-react";
import { MAX_COMPOSER_ATTACHMENTS, MAX_COMPOSER_ATTACHMENT_SIZE_LABEL, extractComposerPaste } from "./composerPaste";
import { ComposerAttachmentTray, type Attachment, type AttachmentLayout } from "./ComposerAttachmentTray";
import { formatComposerReason, InlineStatus, type InlineStatusItem, type InlineStatusLabels } from "./InlineStatus";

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
          id="composer-attach-button"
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
          id="composer-send-button"
          type="button"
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
